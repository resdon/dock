//! Renderer — the core GPU rendering engine.
//!
//! The Renderer manages the wgpu device, queue, pipelines, and caches.
//! It is the entry point for creating surfaces, textures, and rendering frames.
//! All wgpu internals are hidden from application code.

use std::collections::{HashMap, HashSet};

use crate::backend::{GpuBackend, GpuResourceStats};
use crate::color::Color;
use crate::command::FrameCallback;
use crate::geometry::{Rect, Size};
use crate::image::Image;
use crate::render::{DrawCommand, FrameState, RenderError, RenderPassInfo, RenderTarget};
use crate::scene::{Node, NodeContent, Scene};
use crate::surface::{Surface, SurfaceConfig, SurfaceId};
use crate::texture::{Texture, TextureConfig, TextureId};
use crate::transform::Transform;

fn rgba_to_bgra(pixels: &[u8]) -> Vec<u8> {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|rgba| [rgba[2], rgba[1], rgba[0], rgba[3]])
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrawSpan {
    Solid {
        start: usize,
        vertex_count: usize,
    },
    Sdf {
        start: usize,
        vertex_count: usize,
    },
    Textured {
        texture_id: TextureId,
        start: usize,
        vertex_count: usize,
    },
}

fn append_draw_span(spans: &mut Vec<DrawSpan>, span: DrawSpan) {
    if let Some(last) = spans.last_mut() {
        match (last, span) {
            (
                DrawSpan::Solid {
                    start,
                    vertex_count,
                },
                DrawSpan::Solid {
                    start: next_start,
                    vertex_count: next_count,
                },
            ) if *start + *vertex_count == next_start => {
                *vertex_count += next_count;
                return;
            }
            (
                DrawSpan::Sdf {
                    start,
                    vertex_count,
                },
                DrawSpan::Sdf {
                    start: next_start,
                    vertex_count: next_count,
                },
            ) if *start + *vertex_count == next_start => {
                *vertex_count += next_count;
                return;
            }
            (
                DrawSpan::Textured {
                    texture_id,
                    start,
                    vertex_count,
                },
                DrawSpan::Textured {
                    texture_id: next_texture_id,
                    start: next_start,
                    vertex_count: next_count,
                },
            ) if *texture_id == next_texture_id && *start + *vertex_count == next_start => {
                *vertex_count += next_count;
                return;
            }
            _ => {}
        }
    }
    spans.push(span);
}

const SDF_ANTIALIAS_PADDING: f32 = 1.5;

#[derive(Clone, Copy)]
struct SdfShapeStyle {
    radius: f32,
    fill_color: [f32; 4],
    stroke: Option<([f32; 4], f32)>,
}

#[derive(Clone, Copy)]
struct SdfTarget {
    coordinate_scale: f32,
    surface_width: f32,
    surface_height: f32,
}

fn append_sdf_shape(
    vertices: &mut Vec<crate::backend::SdfVertex>,
    rect: Rect,
    style: SdfShapeStyle,
    target: SdfTarget,
) -> bool {
    if ![
        rect.x,
        rect.y,
        rect.width,
        rect.height,
        target.coordinate_scale,
        target.surface_width,
        target.surface_height,
    ]
    .into_iter()
    .all(f32::is_finite)
        || rect.width <= 0.0
        || rect.height <= 0.0
        || target.coordinate_scale <= 0.0
        || target.surface_width <= 0.0
        || target.surface_height <= 0.0
    {
        return false;
    }

    let half_size = [
        rect.width * target.coordinate_scale * 0.5,
        rect.height * target.coordinate_scale * 0.5,
    ];
    let center = [
        (rect.x + rect.width * 0.5) * target.coordinate_scale,
        (rect.y + rect.height * 0.5) * target.coordinate_scale,
    ];
    if !half_size.into_iter().chain(center).all(f32::is_finite) {
        return false;
    }

    let max_radius = half_size[0].min(half_size[1]);
    let radius = if style.radius.is_finite() {
        (style.radius.max(0.0) * target.coordinate_scale).min(max_radius)
    } else {
        0.0
    };
    let (stroke_color, stroke_width) = match style.stroke {
        Some((color, width)) if width.is_finite() && width > 0.0 => {
            (color, (width * target.coordinate_scale).min(max_radius))
        }
        _ => (style.fill_color, 0.0),
    };

    let left = center[0] - half_size[0] - SDF_ANTIALIAS_PADDING;
    let top = center[1] - half_size[1] - SDF_ANTIALIAS_PADDING;
    let right = center[0] + half_size[0] + SDF_ANTIALIAS_PADDING;
    let bottom = center[1] + half_size[1] + SDF_ANTIALIAS_PADDING;
    if ![left, top, right, bottom].into_iter().all(f32::is_finite) {
        return false;
    }
    let to_x = |x: f32| (x / target.surface_width) * 2.0 - 1.0;
    let to_y = |y: f32| 1.0 - (y / target.surface_height) * 2.0;
    let quad = [
        (
            [left, top],
            [
                -half_size[0] - SDF_ANTIALIAS_PADDING,
                -half_size[1] - SDF_ANTIALIAS_PADDING,
            ],
        ),
        (
            [right, top],
            [
                half_size[0] + SDF_ANTIALIAS_PADDING,
                -half_size[1] - SDF_ANTIALIAS_PADDING,
            ],
        ),
        (
            [left, bottom],
            [
                -half_size[0] - SDF_ANTIALIAS_PADDING,
                half_size[1] + SDF_ANTIALIAS_PADDING,
            ],
        ),
        (
            [right, bottom],
            [
                half_size[0] + SDF_ANTIALIAS_PADDING,
                half_size[1] + SDF_ANTIALIAS_PADDING,
            ],
        ),
    ];
    let vertices_for_quad = [quad[0], quad[1], quad[2], quad[2], quad[1], quad[3]];
    vertices.extend(vertices_for_quad.map(|(position, local_position)| {
        crate::backend::SdfVertex::new(
            [to_x(position[0]), to_y(position[1])],
            local_position,
            half_size,
            radius,
            stroke_width,
            style.fill_color,
            stroke_color,
        )
    }));
    true
}

/// GPU backend to use.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum RendererBackend {
    /// Automatically select the best available backend.
    #[default]
    Auto,
    /// Vulkan (Linux, Windows).
    Vulkan,
    /// Metal (macOS, iOS).
    Metal,
    /// DirectX 12 (Windows).
    Dx12,
    /// OpenGL (fallback).
    Gl,
    /// WebGPU (browsers).
    WebGpu,
    /// Null backend (no GPU, for testing).
    Null,
}

/// Configuration for creating a Renderer.
#[derive(Debug, Clone)]
pub struct RendererConfig {
    /// GPU backend to use.
    pub backend: RendererBackend,
    /// Power preference (high performance or low power).
    pub power_preference: PowerPreference,
    /// Whether to enable device loss detection.
    pub detect_lost_devices: bool,
    /// Maximum texture size supported.
    pub max_texture_size: u32,
    /// Whether to enable timeline semaphores (Vulkan).
    pub timeline_semaphores: bool,
}

impl RendererConfig {
    /// Create a new config with default values.
    pub fn new() -> Self {
        Self {
            backend: RendererBackend::default(),
            power_preference: PowerPreference::HighPerformance,
            detect_lost_devices: true,
            max_texture_size: 8192,
            timeline_semaphores: true,
        }
    }

    /// Set the backend.
    pub fn with_backend(mut self, backend: RendererBackend) -> Self {
        self.backend = backend;
        self
    }

    /// Set the power preference.
    pub fn with_power_preference(mut self, preference: PowerPreference) -> Self {
        self.power_preference = preference;
        self
    }
}

impl Default for RendererConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// Power preference for GPU adapter selection.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum PowerPreference {
    /// Prefer a high-performance GPU (e.g., discrete GPU).
    #[default]
    HighPerformance,
    /// Prefer a low-power GPU (e.g., integrated GPU).
    LowPower,
}

/// Statistics about the renderer.
#[derive(Debug, Clone)]
pub struct RendererStats {
    /// Number of surfaces.
    pub surface_count: usize,
    /// Number of textures.
    pub texture_count: usize,
    /// Number of frames rendered.
    pub frame_count: u64,
    /// GPU adapter name.
    pub adapter_name: String,
    /// GPU device description.
    pub device_description: String,
}

/// The main rendering engine.
///
/// Manages the GPU device, queue, pipelines, and caches.
/// Application code interacts with the Renderer to create surfaces,
/// upload textures, and render frames.
pub struct Renderer {
    /// Renderer configuration.
    config: RendererConfig,
    /// Next surface ID counter.
    next_surface_id: u64,
    /// Next texture ID counter.
    next_texture_id: u64,
    /// Registered surfaces.
    surfaces: HashMap<SurfaceId, Surface>,
    /// Registered textures.
    textures: HashMap<TextureId, Texture>,
    /// Frame counter.
    frame_count: u64,
    /// GPU adapter name (set after initialization).
    adapter_name: String,
    /// GPU device description.
    device_description: String,
    /// Optional GPU backend (None when running without a GPU).
    #[allow(dead_code)]
    gpu_backend: Option<GpuBackend>,
    /// GPU text renderer sharing this renderer's device and queue.
    /// Lazily initialized on first use to avoid loading all system fonts at startup.
    /// Font loading is deferred until a GPU text command needs it.
    text_manager: Option<crate::text_render::TextManager>,
    /// Current frame state (set during begin_frame/end_frame).
    frame_state: Option<FrameState>,
    /// Stable keys for textures that should persist across frames.
    cached_texture_ids: HashMap<String, TextureId>,
}

impl Renderer {
    /// Lazily initialize the GPU text manager on first use.
    ///
    /// Defers loading system fonts until a GPU text command needs rendering,
    /// saving startup memory when the renderer has no text to draw.
    fn get_or_init_text_manager(&mut self) {
        if self.device_lost_reason().is_some() {
            return;
        }
        if self.text_manager.is_none() {
            if let Some(backend) = &self.gpu_backend {
                self.text_manager = Some(crate::text_render::TextManager::new(
                    backend.device(),
                    backend.queue(),
                ));
                log::debug!("Lazy initialized TextManager for GPU text rendering");
            }
        }
    }

    /// Registers application-provided font data for named-family text commands.
    ///
    /// # Ownership
    /// The renderer copies the font data into its text system and retains it for
    /// the lifetime of the renderer. Re-registering the same family is ignored.
    pub fn register_font_data(&mut self, family: &str, data: &[u8]) {
        self.get_or_init_text_manager();
        if let Some(text_manager) = self.text_manager.as_mut() {
            text_manager.register_font_data(family, data);
        }
    }

    /// Return the number of shaped text lines for the given font and width.
    ///
    /// This uses the same shaping cache and line-wrap behavior as text draw
    /// commands.
    ///
    /// # Coordinate Space
    /// `font_size` and `max_width` must use the same coordinate space and scale
    /// as the corresponding text draw command.
    ///
    /// # Return
    /// Returns `None` when no GPU text renderer is available; otherwise returns
    /// at least one shaped line.
    pub fn measure_text_line_count(
        &mut self,
        text: &str,
        font_size: f32,
        font_family: Option<&str>,
        max_width: f32,
    ) -> Option<usize> {
        self.get_or_init_text_manager();
        let text_manager = self.text_manager.as_mut()?;
        Some(
            text_manager.measure_line_count(crate::text_render::TextItem {
                text: text.to_owned(),
                position: (0.0, 0.0),
                font_size,
                font_family: font_family.map(str::to_owned),
                color: [1.0; 4],
                max_width,
                align: 0.0,
            }),
        )
    }

    /// Create a new Renderer with default configuration.
    ///
    /// This is an async operation that initializes the GPU device.
    /// Returns an error if no GPU adapter is available.
    pub async fn new() -> Result<Self, String> {
        Self::with_config(RendererConfig::default()).await
    }

    /// Create a new Renderer with the given configuration.
    pub async fn with_config(config: RendererConfig) -> Result<Self, String> {
        // Try to initialize the GPU backend
        let mut gpu_backend = None;

        if config.backend != RendererBackend::Null {
            match GpuBackend::new_with_device_loss_detection(
                config.backend,
                config.power_preference,
                config.detect_lost_devices,
            )
            .await
            {
                Ok(backend) => {
                    gpu_backend = Some(backend);
                }
                Err(e) => {
                    log::warn!(
                        "Failed to initialize GPU backend: {}. Running in stub mode.",
                        e
                    );
                }
            }
        }

        // FIX (v1.5.5): Defer TextManager creation until first use.
        // Loading all system fonts (~6-10 MB PSS) at startup wastes memory when
        // no GPU text is being rendered. See lazy getter `get_or_init_text_manager`.
        let (adapter_name, device_description) = if gpu_backend.is_some() {
            ("GPU Backend".to_string(), "wgpu Device".to_string())
        } else {
            ("Stub Adapter".to_string(), "Stub Device".to_string())
        };

        Ok(Self {
            next_surface_id: 1,
            next_texture_id: 1,
            surfaces: HashMap::new(),
            textures: HashMap::new(),
            frame_count: 0,
            adapter_name,
            device_description,
            config,
            gpu_backend,
            text_manager: None,
            frame_state: None,
            cached_texture_ids: HashMap::new(),
        })
    }

    /// Create a new surface with the given dimensions.
    pub async fn create_surface(&mut self, width: u32, height: u32) -> Result<SurfaceId, String> {
        self.create_surface_with_config(SurfaceConfig::new(width, height))
            .await
    }

    /// Create a new surface with the given configuration.
    pub async fn create_surface_with_config(
        &mut self,
        config: SurfaceConfig,
    ) -> Result<SurfaceId, String> {
        let id = SurfaceId::new(self.next_surface_id);
        self.next_surface_id += 1;

        let surface = Surface::new(id, config);
        self.surfaces.insert(id, surface);

        Ok(id)
    }

    /// Get a surface by ID.
    pub fn get_surface(&self, id: SurfaceId) -> Option<&Surface> {
        self.surfaces.get(&id)
    }

    /// Get a mutable reference to a surface.
    pub fn get_surface_mut(&mut self, id: SurfaceId) -> Option<&mut Surface> {
        self.surfaces.get_mut(&id)
    }

    /// Remove and destroy a surface, freeing associated resources.
    ///
    /// FIX (v1.5.5): Calls `backend.remove_surface()` so the backend's wgpu Surface
    /// and surface config are also released. Previously only the renderer's surface
    /// map was cleared, leaking backend GPU resources.
    pub fn destroy_surface(&mut self, id: SurfaceId) {
        self.surfaces.remove(&id);
        if let Some(backend) = &mut self.gpu_backend {
            backend.remove_surface(id);
        }
    }

    /// Remove a surface (alias for destroy_surface).
    pub fn remove_surface(&mut self, id: SurfaceId) {
        self.destroy_surface(id);
    }

    /// Create a texture with the given configuration.
    pub fn create_texture(&mut self, config: TextureConfig) -> TextureId {
        let id = TextureId::new(self.next_texture_id);
        self.next_texture_id += 1;

        let texture = Texture::new(id, config);
        self.textures.insert(id, texture);

        id
    }

    /// Create a texture from an Image.
    pub fn create_texture_from_image(&mut self, image: &Image) -> TextureId {
        let id = self.create_texture(TextureConfig::new(image.width(), image.height()));
        if let Some(texture) = self.textures.get_mut(&id) {
            texture.mark_uploaded();
        }
        id
    }

    /// Get a texture by ID.
    pub fn get_texture(&self, id: TextureId) -> Option<&Texture> {
        self.textures.get(&id)
    }

    /// Remove a texture.
    pub fn remove_texture(&mut self, id: TextureId) {
        self.textures.remove(&id);
        self.cached_texture_ids
            .retain(|_, cached_id| *cached_id != id);
        if let Some(backend) = &mut self.gpu_backend {
            backend.remove_texture(id);
        }
    }

    /// Return a previously uploaded texture associated with a stable asset key.
    pub fn cached_texture(&self, key: &str) -> Option<TextureId> {
        self.cached_texture_ids.get(key).copied()
    }

    /// Upload pixels once and reuse the texture for subsequent calls with the same key.
    ///
    /// Call [`remove_cached_texture`](Self::remove_cached_texture) if the asset
    /// associated with `key` changes.
    pub fn upload_texture_from_pixels_cached(
        &mut self,
        key: &str,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Option<TextureId> {
        if let Some(id) = self.cached_texture(key) {
            return Some(id);
        }

        let id = self.upload_texture_from_pixels(pixels, width, height)?;
        self.cached_texture_ids.insert(key.to_owned(), id);
        Some(id)
    }

    /// Replace the cached texture for a key with newly uploaded pixels.
    ///
    /// Use this for changing content such as video frames; static assets should
    /// use [`upload_texture_from_pixels_cached`](Self::upload_texture_from_pixels_cached).
    pub fn replace_cached_texture_from_pixels(
        &mut self,
        key: &str,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Option<TextureId> {
        self.remove_cached_texture(key);
        self.upload_texture_from_pixels_cached(key, pixels, width, height)
    }

    /// Remove a cached texture by its stable asset key.
    pub fn remove_cached_texture(&mut self, key: &str) {
        if let Some(id) = self.cached_texture_ids.remove(key) {
            self.remove_texture(id);
        }
    }

    /// Upload icon texture from raw RGBA pixel data.
    ///
    /// This creates a GPU texture, registers it with the backend, and uploads
    /// the pixel data. The returned TextureId can be used in DrawCommand::Image.
    /// The texture format is BGRA to match the DMA-BUF surface format.
    ///
    /// # Arguments
    /// * `pixels` - Raw RGBA pixel data (4 bytes per pixel), converted to BGRA
    /// * `width` - Texture width in pixels
    /// * `height` - Texture height in pixels
    ///
    /// # Returns
    /// A TextureId that can be used in draw commands, or None if the GPU backend is unavailable
    /// or its device has been lost.
    pub fn upload_texture_from_pixels(
        &mut self,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Option<TextureId> {
        if self.device_lost_reason().is_some() {
            return None;
        }
        let backend = self.gpu_backend.as_mut()?;

        let id = TextureId::new(self.next_texture_id);
        self.next_texture_id += 1;

        // Convert RGBA to BGRA to match the DMA-BUF surface format (Bgra8UnormSrgb)
        let bgra_pixels = rgba_to_bgra(pixels);

        // Create texture config with BGRA format to match the surface
        let config = TextureConfig::new(width, height)
            .with_format(crate::texture::TextureFormat::Bgra8UnormSrgb)
            .with_usage(crate::texture::TextureUsage::upload_and_sample());

        // Register with GPU backend
        if !backend.register_texture(id, config.clone()) {
            return None;
        }

        // Upload BGRA pixel data
        backend.upload_texture_data(id, &bgra_pixels, width, height);
        if backend.device_lost_reason().is_some() {
            backend.remove_texture(id);
            return None;
        }

        // Track in renderer's texture map
        let texture = Texture::new(id, config);
        self.textures.insert(id, texture);

        Some(id)
    }

    /// **FIX (v1.5.5)**: Upload BGRA/BGRx bytes directly to GPU without any CPU
    /// conversion. This eliminates two redundant CPU conversions per frame:
    /// the BGRx→RGBA channel swap in convert_to_rgba() and the RGBA→BGRA swap
    /// in rgba_to_bgra(). BGRx bytes are uploaded as Bgra8UnormSrgb where the
    /// shader samples them as BGRA. Since BGRx has the same byte layout as BGRA
    /// (B=0, G=1, R=2, X/A=3), no conversion is needed.
    ///
    /// The GPU fragment shader reorders channels at sample time:
    /// `vec4(c.b, c.g, c.r, 1.0)` produces correct RGBA output.
    ///
    /// # Arguments
    /// * `pixels` - Raw BGRA or BGRx pixel data (4 bytes per pixel, BGR order)
    /// * `width` - Texture width in pixels
    /// * `height` - Texture height in pixels
    ///
    /// # Returns
    /// A TextureId that can be used in draw commands, or None if the GPU backend is unavailable
    /// or its device has been lost.
    pub fn upload_bgfx_texture_from_pixels(
        &mut self,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Option<TextureId> {
        if self.device_lost_reason().is_some() {
            return None;
        }
        let backend = self.gpu_backend.as_mut()?;

        let id = TextureId::new(self.next_texture_id);
        self.next_texture_id += 1;

        // Create texture config with BGRA format — BGRx bytes match BGRA layout
        let config = TextureConfig::new(width, height)
            .with_format(crate::texture::TextureFormat::Bgra8UnormSrgb)
            .with_usage(crate::texture::TextureUsage::upload_and_sample());

        // Register with GPU backend
        if !backend.register_texture(id, config.clone()) {
            return None;
        }

        // Upload BGRx bytes directly — no CPU conversion needed
        backend.upload_texture_data(id, pixels, width, height);
        if backend.device_lost_reason().is_some() {
            backend.remove_texture(id);
            return None;
        }

        // Track in renderer's texture map
        let texture = Texture::new(id, config);
        self.textures.insert(id, texture);

        Some(id)
    }

    /// **FIX (v1.5.5)**: Replace the cached texture with raw BGRA/BGRx bytes
    /// directly, skipping all CPU-side channel conversions. Used for PipeWire
    /// capture frames where the source is already BGRx.
    pub fn replace_cached_texture_from_bgfx(
        &mut self,
        key: &str,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Option<TextureId> {
        self.remove_cached_texture(key);
        if let Some(id) = self.upload_bgfx_texture_from_pixels(pixels, width, height) {
            self.cached_texture_ids.insert(key.to_owned(), id);
            Some(id)
        } else {
            None
        }
    }

    /// Render a frame to the given surface.
    ///
    /// The callback receives a CommandBuffer that the application uses
    /// to describe what to render. The Renderer then compiles and submits
    /// the GPU commands.
    pub async fn render_frame<F>(
        &mut self,
        _surface_id: SurfaceId,
        _callback: F,
    ) -> Result<(), String>
    where
        F: FrameCallback,
    {
        // In a real implementation, this would:
        // 1. Acquire a frame from the surface
        // 2. Create a render pass
        // 3. Execute the callback to record commands
        // 4. Submit the command buffer to the GPU queue
        // 5. Present the frame

        self.frame_count += 1;
        Ok(())
    }

    /// Render a frame to the given surface using a closure.
    pub async fn with_frame<F>(&mut self, surface_id: SurfaceId, callback: F) -> Result<(), String>
    where
        F: FnOnce(&mut crate::command::CommandBuffer),
    {
        self.render_frame(surface_id, callback).await
    }

    /// Resize a surface.
    pub fn resize_surface(&mut self, id: SurfaceId, width: u32, height: u32) {
        if let Some(surface) = self.surfaces.get_mut(&id) {
            surface.resize(width, height);
        }
    }

    /// Get renderer statistics.
    pub fn stats(&self) -> RendererStats {
        RendererStats {
            surface_count: self.surfaces.len(),
            texture_count: self.textures.len(),
            frame_count: self.frame_count,
            adapter_name: self.adapter_name.clone(),
            device_description: self.device_description.clone(),
        }
    }

    /// Return a snapshot of backend GPU resource lifecycle counters.
    ///
    /// Returns `None` when the renderer is running in stub mode without a GPU.
    pub fn gpu_resource_stats(&self) -> Option<GpuResourceStats> {
        self.gpu_backend.as_ref().map(GpuBackend::resource_stats)
    }

    /// Return the most recently reported GPU device-loss reason, if any.
    pub fn device_lost_reason(&self) -> Option<String> {
        self.gpu_backend
            .as_ref()
            .and_then(GpuBackend::device_lost_reason)
    }

    /// Get the configuration.
    pub fn config(&self) -> &RendererConfig {
        &self.config
    }

    /// Check if the renderer is initialized.
    pub fn is_initialized(&self) -> bool {
        !self.adapter_name.is_empty()
    }

    /// Check if the GPU backend is available.
    pub fn is_gpu_available(&self) -> bool {
        self.gpu_backend.is_some()
    }

    /// Get a reference to the wgpu device.
    ///
    /// Returns None if the GPU backend is not initialized.
    pub fn device(&self) -> Option<&wgpu::Device> {
        self.gpu_backend.as_ref().map(|b| b.device())
    }

    /// Get a reference to the wgpu queue.
    ///
    /// Returns None if the GPU backend is not initialized.
    pub fn queue(&self) -> Option<&wgpu::Queue> {
        self.gpu_backend.as_ref().map(|b| b.queue())
    }

    /// Get a reference to the wgpu adapter.
    ///
    /// Returns None if the GPU backend is not initialized.
    pub fn adapter(&self) -> Option<&wgpu::Adapter> {
        self.gpu_backend.as_ref().map(|b| b.adapter())
    }

    /// Register a Wayland surface with the renderer for GPU presentation.
    ///
    /// This creates a wgpu Surface from raw Wayland display and surface pointers,
    /// then registers it with the GPU backend. This is the key integration point
    /// for headless Wayland rendering — it allows the dock to render via GPU
    /// instead of CPU software rendering.
    ///
    /// # Safety
    /// The display and surface pointers must be valid for the lifetime of the surface.
    /// The caller is responsible for ensuring the Wayland connection is active.
    pub unsafe fn register_wayland_surface(
        &mut self,
        surface_id: SurfaceId,
        width: u32,
        height: u32,
        display: *mut std::ffi::c_void,
        surface: *mut std::ffi::c_void,
    ) -> Result<(), String> {
        if let Some(reason) = self.device_lost_reason() {
            return Err(format!("GPU device lost: {reason}"));
        }
        let backend = self
            .gpu_backend
            .as_mut()
            .ok_or_else(|| "GPU backend not initialized".to_string())?;

        // Create wgpu Surface from raw Wayland pointers
        let wgpu_surface = backend.create_wayland_surface(display, surface)?;

        // Register the surface with the backend
        let config = SurfaceConfig::new(width, height);
        if !backend.register_surface_from_handle(surface_id, config.clone(), wgpu_surface) {
            let reason = backend
                .device_lost_reason()
                .unwrap_or_else(|| "device loss during surface registration".to_string());
            return Err(format!("GPU device lost: {reason}"));
        }

        // Track the surface in the renderer's surface map
        let surf = Surface::new(surface_id, config);
        self.surfaces.insert(surface_id, surf);

        Ok(())
    }

    /// Resize a registered Wayland surface.
    pub fn resize_wayland_surface(&mut self, surface_id: SurfaceId, width: u32, height: u32) {
        if let Some(backend) = &mut self.gpu_backend {
            backend.resize_surface(surface_id, width, height);
        }
        if let Some(surface) = self.surfaces.get_mut(&surface_id) {
            surface.config.width = width;
            surface.config.height = height;
        }
    }

    /// Remove a registered Wayland surface.
    pub fn remove_wayland_surface(&mut self, surface_id: SurfaceId) {
        if let Some(backend) = &mut self.gpu_backend {
            backend.remove_surface(surface_id);
        }
        self.surfaces.remove(&surface_id);
    }

    /// Get the number of surfaces.
    pub fn surface_count(&self) -> usize {
        self.surfaces.len()
    }

    /// Get the number of textures.
    pub fn texture_count(&self) -> usize {
        self.textures.len()
    }

    /// Get the frame count.
    pub fn frame_count(&self) -> u64 {
        self.frame_count
    }

    /// Clear all surfaces and textures, releasing backend GPU resources.
    ///
    /// FIX (v1.5.5): Clears backend GPU textures, texture views, bind groups,
    /// and surfaces so that `clear()` actually releases GPU memory. Also clears
    /// `cached_texture_ids` so stale cache entries are removed.
    pub fn clear(&mut self) {
        // Collect IDs to clear before mutating the backend
        let surface_ids: Vec<SurfaceId> = self.surfaces.keys().copied().collect();
        let texture_ids: Vec<TextureId> = self.textures.keys().copied().collect();

        if let Some(backend) = &mut self.gpu_backend {
            for sid in surface_ids {
                backend.remove_surface(sid);
            }
            for tid in texture_ids {
                backend.remove_texture(tid);
            }
        }

        self.surfaces.clear();
        self.textures.clear();
        self.cached_texture_ids.clear();
    }

    // -----------------------------------------------------------------------
    // Frame rendering API
    // -----------------------------------------------------------------------

    /// Begin a new frame for the given surface.
    ///
    /// This prepares the renderer for drawing: it creates a frame state,
    /// clears the draw command buffer, and resets the transform and clip stacks.
    ///
    /// # Errors
    /// Returns `RenderError::SurfaceNotFound` if the surface does not exist.
    pub fn begin_frame(&mut self, surface_id: SurfaceId) -> Result<(), RenderError> {
        if self.device_lost_reason().is_some() {
            return Err(RenderError::DeviceLost);
        }

        // Check if a frame is already in progress
        if self.frame_state.is_some() {
            return Err(RenderError::Other(
                "begin_frame called without end_frame".to_string(),
            ));
        }

        // Verify surface exists
        let surface = self
            .surfaces
            .get(&surface_id)
            .ok_or(RenderError::SurfaceNotFound(surface_id))?;

        let size = Size::new(surface.config.width as f32, surface.config.height as f32);
        let scale_factor = surface.config.scale_factor;

        self.frame_count += 1;
        self.frame_state = Some(FrameState::new(
            surface_id,
            size,
            scale_factor,
            self.frame_count,
        ));

        Ok(())
    }

    /// Render a scene graph, producing draw commands.
    ///
    /// Traverses the scene, collects visible nodes, resolves transforms and
    /// clipping, and accumulates draw commands in the current frame state.
    ///
    /// Must be called between `begin_frame()` and `end_frame()`.
    ///
    /// # Errors
    /// Returns `RenderError::Other` if `begin_frame` was not called first.
    pub fn render_scene(&mut self, scene: &Scene) -> Result<RenderPassInfo, RenderError> {
        let frame_number = self
            .frame_state
            .as_ref()
            .ok_or_else(|| {
                RenderError::Other("render_scene called without begin_frame".to_string())
            })?
            .frame_number();

        let mut visible_count = 0;
        let mut clip_count = 0;
        let mut textures_used = HashSet::new();
        let mut draw_commands = Vec::new();

        // Traverse visible nodes in the scene — collect data without borrowing self
        scene.traverse_visible(|node| {
            // Resolve the node's transform
            let transform = Self::resolve_transform(node);

            // Handle clipping from groups
            let clip_rect = if let NodeContent::Group(group) = &node.content {
                if group.clip_to_bounds {
                    Some(node.style.bounding_rect())
                } else {
                    group.clip.as_ref().map(|c| *c)
                }
            } else {
                None
            };

            // Generate draw command for this node
            let cmd = self.node_to_draw_command(node, &mut textures_used);

            visible_count += 1;
            clip_count += if clip_rect.is_some() { 1 } else { 0 };
            draw_commands.push((transform, clip_rect, cmd));
        });

        // Now apply accumulated changes to frame_state
        let frame_state = self.frame_state.as_mut().ok_or_else(|| {
            RenderError::Other("render_scene called without begin_frame".to_string())
        })?;

        for (transform, clip_rect, cmd) in draw_commands {
            if !frame_state.is_visible() {
                break;
            }

            frame_state.push_transform(transform);

            // Apply opacity from node (already baked into the command)
            // The opacity tracking is done per-node in the traversal

            if let Some(clip) = clip_rect {
                frame_state.push_clip(clip);
                frame_state
                    .draw_commands_mut()
                    .push(DrawCommand::PushClip { clip_rect: clip });
            }

            if let Some(command) = cmd {
                frame_state.draw_commands_mut().push(command);
            }
        }

        let draw_command_count = frame_state.draw_command_count();
        let texture_count = textures_used.len();

        Ok(RenderPassInfo::new(
            visible_count,
            draw_command_count,
            texture_count,
            clip_count,
            frame_number,
        ))
    }

    /// Resolve a node's local transform from its style.
    fn resolve_transform(node: &Node) -> Transform {
        let mut t = Transform::new();

        // Translation
        t = t.compose(&Transform::translate(
            node.style.position.x,
            node.style.position.y,
        ));

        // Rotation (around anchor point, degrees → radians)
        if node.style.rotation != 0.0 {
            let anchor_x = node.style.anchor.x * node.style.size.width;
            let anchor_y = node.style.anchor.y * node.style.size.height;
            let radians = node.style.rotation.to_radians();
            t = t.compose(&Transform::translate(anchor_x, anchor_y));
            t = t.compose(&Transform::rotate(radians));
            t = t.compose(&Transform::translate(-anchor_x, -anchor_y));
        }

        // Scale
        if node.style.scale.x != 1.0 || node.style.scale.y != 1.0 {
            t = t.compose(&Transform::scale(node.style.scale.x, node.style.scale.y));
        }

        t
    }

    /// Convert a node to a draw command (static, no self borrow).
    fn node_to_draw_command(
        &self,
        node: &Node,
        textures_used: &mut HashSet<TextureId>,
    ) -> Option<DrawCommand> {
        match &node.content {
            NodeContent::Rectangle(rect) => {
                let rect_rect = node.style.bounding_rect();
                Some(DrawCommand::Rectangle {
                    rect: rect_rect,
                    color: rect.color,
                    radius: rect.radius,
                    stroke: rect.stroke,
                    stroke_width: rect.stroke_width,
                })
            }
            NodeContent::Image(img) => {
                textures_used.insert(img.texture);
                let dest_rect = node.style.bounding_rect();
                let source_uv = img
                    .source_rect
                    .unwrap_or_else(|| Rect::new(0.0, 0.0, 1.0, 1.0));
                Some(DrawCommand::Image {
                    dest_rect,
                    texture: img.texture,
                    source_uv,
                    tint: img.tint,
                })
            }
            NodeContent::Text(text) => {
                let position = node.style.position;
                let align = match text.alignment {
                    crate::text::TextAlign::Left => 0.0,
                    crate::text::TextAlign::Center => 0.5,
                    crate::text::TextAlign::Right | crate::text::TextAlign::Justified => 1.0,
                };
                Some(DrawCommand::Text {
                    position,
                    content: text.content.clone(),
                    font_size: text.font_size,
                    color: text.color,
                    align,
                })
            }
            NodeContent::Group(group) => {
                // Render group background if present
                if let Some(ref brush) = group.background {
                    let rect_rect = node.style.bounding_rect();
                    let color = match brush {
                        crate::brush::Brush::Solid(c) => *c,
                        _ => Color::WHITE,
                    };
                    Some(DrawCommand::Rectangle {
                        rect: rect_rect,
                        color,
                        radius: group.corner_radius.top_left,
                        stroke: None,
                        stroke_width: 0.0,
                    })
                } else {
                    None
                }
            }
            NodeContent::Video(video) => {
                // Video nodes are rendered as textured quads.
                // The actual texture is resolved at render time from the
                // VideoManager — here we record the stream ID for later.
                let dest_rect = node.style.bounding_rect();
                // Use a placeholder texture; the real texture is resolved
                // when the frame is uploaded via upload_video_frame()
                let cache_key = format!("video-stream:{}", video.stream_id.as_u64());
                let placeholder = self
                    .cached_texture_ids
                    .get(&cache_key)
                    .copied()
                    .unwrap_or_else(|| TextureId::new(video.stream_id.as_u64()));
                textures_used.insert(placeholder);
                Some(DrawCommand::Video {
                    dest_rect,
                    texture: placeholder,
                    source_uv: video
                        .source_rect
                        .unwrap_or_else(|| Rect::new(0.0, 0.0, 1.0, 1.0)),
                    tint: video.tint,
                })
            }
        }
    }

    /// End the current frame and submit the draw commands.
    ///
    /// This finalizes the frame: submits GPU commands and presents the frame
    /// if the target is a presentable surface.
    ///
    /// # Errors
    /// Returns `RenderError::Other` if `begin_frame` was not called first.
    pub fn end_frame(&mut self) -> Result<RenderPassInfo, RenderError> {
        let frame_state = self.frame_state.take().ok_or_else(|| {
            RenderError::Other("end_frame called without begin_frame".to_string())
        })?;

        if self.device_lost_reason().is_some() {
            return Err(RenderError::DeviceLost);
        }

        let info = RenderPassInfo::new(
            0,
            frame_state.draw_command_count(),
            0,
            frame_state.clip_count(),
            frame_state.frame_number(),
        );

        // Submit GPU commands if we have a backend and draw commands
        self.get_or_init_text_manager();
        if let Some(backend) = &mut self.gpu_backend {
            if let Err(e) =
                Self::submit_frame_impl(backend, self.text_manager.as_mut(), &frame_state)
            {
                if backend.device_lost_reason().is_some() {
                    return Err(RenderError::DeviceLost);
                }
                log::warn!("Failed to submit GPU frame: {}", e);
            }
        }

        Ok(info)
    }

    /// Submit a frame's draw commands to the GPU.
    ///
    /// Converts screen-space draw commands to clip-space vertices,
    /// encodes a render pass, submits to the queue, and presents.
    fn submit_frame_impl(
        backend: &mut GpuBackend,
        text_manager: Option<&mut crate::text_render::TextManager>,
        frame_state: &FrameState,
    ) -> Result<(), String> {
        let surface_id = frame_state
            .surface_id()
            .ok_or_else(|| "No surface ID in frame state".to_string())?;

        // Acquire surface frame
        let surface_texture = backend
            .acquire_surface_frame(surface_id)
            .ok_or_else(|| "Failed to acquire surface frame".to_string())?;

        let width = frame_state.surface_size().width;
        let height = frame_state.surface_size().height;
        Self::prepare_texture_bind_groups(backend, frame_state.draw_commands());

        // Create command encoder
        let mut encoder =
            backend
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("Frame Encoder"),
                });

        // Begin render pass
        {
            let mut render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Frame Render Pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &surface_texture
                        .texture
                        .create_view(&wgpu::TextureViewDescriptor::default()),
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            // Draw each command
            Self::draw_commands_to_gpu_impl(
                &mut render_pass,
                backend,
                frame_state.draw_commands(),
                width,
                height,
                1.0,
                text_manager,
            );
        }

        // Submit command buffer
        backend.queue().submit(std::iter::once(encoder.finish()));

        // Present the frame
        backend.queue().present(surface_texture);

        Ok(())
    }

    /// Render draw commands to a DMA-BUF texture for Wayland presentation.
    ///
    /// This creates a DMA-BUF exportable texture, renders the provided draw
    /// commands to it, and returns the export info for creating a Wayland wl_buffer.
    /// Unlike the surface-based rendering path, this works for headless Wayland
    /// where wgpu surface presentation doesn't reach the compositor.
    ///
    /// # Arguments
    /// * `width` - Texture width in physical pixels.
    /// * `height` - Texture height in physical pixels.
    /// * `commands` - Draw commands to render (bypasses the scene graph).
    ///
    /// # Returns
    /// The DMA-BUF export info containing file descriptors, offsets, and strides
    /// for creating a Wayland buffer, along with the width and height.
    pub fn render_to_dmabuf(
        &mut self,
        width: u32,
        height: u32,
        commands: &[crate::render::DrawCommand],
    ) -> Result<crate::backend::DmabufExportInfo, String> {
        self.render_to_dmabuf_scaled(width, height, 1.0, commands)
    }

    /// Render logical-pixel commands to a physical-pixel DMA-BUF target.
    ///
    /// # Coordinate Space
    /// `commands` use logical pixels; `width` and `height` use physical pixels.
    /// `scale_factor` converts command geometry and text into physical pixels.
    pub fn render_to_dmabuf_scaled(
        &mut self,
        width: u32,
        height: u32,
        scale_factor: f32,
        commands: &[crate::render::DrawCommand],
    ) -> Result<crate::backend::DmabufExportInfo, String> {
        if let Some(reason) = self.device_lost_reason() {
            return Err(format!("GPU device lost: {reason}"));
        }
        self.get_or_init_text_manager();
        let backend = self
            .gpu_backend
            .as_mut()
            .ok_or_else(|| "GPU backend not available for DMA-BUF rendering".to_string())?;

        // Create a DMA-BUF exportable texture
        let (texture, export_info) = backend.create_dmabuf_texture(width, height)?;

        let width_f = width as f32;
        let height_f = height as f32;
        Self::prepare_texture_bind_groups(backend, commands);

        // Create command encoder
        let mut encoder =
            backend
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("DMA-BUF Frame Encoder"),
                });

        // Begin render pass on the DMA-BUF texture
        {
            let texture_view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let mut render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("DMA-BUF Render Pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &texture_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            // Render draw commands directly (bypasses scene graph)
            Self::draw_commands_to_gpu_impl(
                &mut render_pass,
                backend,
                commands,
                width_f,
                height_f,
                scale_factor,
                self.text_manager.as_mut(),
            );
        }

        // Submit command buffer
        backend.queue().submit(std::iter::once(encoder.finish()));

        Ok(export_info)
    }

    /// FIX (v1.5.5): Render draw commands to an existing texture (for DMABUF pool integration).
    ///
    /// Instead of creating a new texture, this renders to a texture provided by the caller.
    /// The caller is responsible for texture lifetime management. This enables the DMABUF
    /// pool to reuse textures across frames, eliminating per-frame Vulkan allocations.
    ///
    /// # Arguments
    /// * `texture` - Pre-allocated texture to render to.
    /// * `width` - Texture width in physical pixels.
    /// * `height` - Texture height in physical pixels.
    /// * `scale_factor` - Coordinate scale factor (logical to physical pixels).
    /// * `commands` - Draw commands to render.
    pub fn render_to_texture(
        &mut self,
        texture: &wgpu::Texture,
        width: u32,
        height: u32,
        scale_factor: f32,
        commands: &[crate::render::DrawCommand],
    ) -> Result<(), String> {
        if let Some(reason) = self.device_lost_reason() {
            return Err(format!("GPU device lost: {reason}"));
        }
        self.get_or_init_text_manager();
        let backend = self
            .gpu_backend
            .as_mut()
            .ok_or_else(|| "GPU backend not available for DMA-BUF rendering".to_string())?;

        let width_f = width as f32;
        let height_f = height as f32;
        Self::prepare_texture_bind_groups(backend, commands);

        // Create command encoder
        let mut encoder =
            backend
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("DMA-BUF Frame Encoder (pooled)"),
                });

        // Begin render pass on the provided texture
        {
            let texture_view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let mut render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("DMA-BUF Render Pass (pooled)"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &texture_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });

            // Render draw commands directly (bypasses scene graph)
            Self::draw_commands_to_gpu_impl(
                &mut render_pass,
                backend,
                commands,
                width_f,
                height_f,
                scale_factor,
                self.text_manager.as_mut(),
            );
        }

        // Submit command buffer
        backend.queue().submit(std::iter::once(encoder.finish()));

        Ok(())
    }

    fn prepare_texture_bind_groups(
        backend: &mut GpuBackend,
        commands: &[crate::render::DrawCommand],
    ) {
        for command in commands {
            let texture = match command {
                crate::render::DrawCommand::Image { texture, .. }
                | crate::render::DrawCommand::Video { texture, .. } => Some(*texture),
                _ => None,
            };
            if let Some(texture) = texture {
                let _ = backend.texture_bind_group(texture);
            }
        }
    }

    /// Convert draw commands to GPU draw calls using persistent vertex buffers.
    ///
    /// FIX (v1.5.5): Replaces per-command GPU buffer allocation with persistent
    /// vertex buffers. All solid quads are batched into one upload, and all
    /// textured quads are grouped by texture and batched per texture. This reduces
    /// GPU buffer allocations from ~3,750/sec to ~2/sec at 75 FPS with 50 primitives.
    fn draw_commands_to_gpu_impl(
        render_pass: &mut wgpu::RenderPass<'_>,
        backend: &mut GpuBackend,
        commands: &[crate::render::DrawCommand],
        width: f32,
        height: f32,
        coordinate_scale: f32,
        mut text_manager: Option<&mut crate::text_render::TextManager>,
    ) {
        // Convert screen coordinates to clip space:
        // x_clip = (x_screen / width) * 2.0 - 1.0
        // y_clip = (y_screen / height) * 2.0 - 1.0
        // Note: Y is flipped because clip space has Y up, screen has Y down
        let to_x = |x: f32| (x / width) * 2.0 - 1.0;
        let to_y = |y: f32| 1.0 - (y / height) * 2.0;

        // FIX (v1.5.5): Collect vertices into batched vectors instead of
        // creating a GPU buffer per primitive.
        let mut solid_vertices: Vec<crate::backend::SolidVertex> =
            Vec::with_capacity(commands.len().saturating_mul(6));
        let mut sdf_vertices: Vec<crate::backend::SdfVertex> =
            Vec::with_capacity(commands.len().saturating_mul(6));
        let mut textured_vertices: Vec<crate::backend::TexturedVertex> =
            Vec::with_capacity(commands.len().saturating_mul(6));
        let mut draw_spans = Vec::with_capacity(commands.len());

        for cmd in commands {
            match cmd {
                crate::render::DrawCommand::Rectangle {
                    rect,
                    color,
                    radius,
                    stroke,
                    stroke_width,
                } => {
                    let c = [color.r, color.g, color.b, color.a];
                    let stroke = stroke
                        .filter(|_| stroke_width.is_finite() && *stroke_width > 0.0)
                        .map(|stroke_color| {
                            (
                                [
                                    stroke_color.r,
                                    stroke_color.g,
                                    stroke_color.b,
                                    stroke_color.a,
                                ],
                                *stroke_width,
                            )
                        });
                    if (radius.is_finite() && *radius > 0.0) || stroke.is_some() {
                        let start = sdf_vertices.len();
                        if append_sdf_shape(
                            &mut sdf_vertices,
                            *rect,
                            SdfShapeStyle {
                                radius: *radius,
                                fill_color: c,
                                stroke,
                            },
                            SdfTarget {
                                coordinate_scale,
                                surface_width: width,
                                surface_height: height,
                            },
                        ) {
                            append_draw_span(
                                &mut draw_spans,
                                DrawSpan::Sdf {
                                    start,
                                    vertex_count: sdf_vertices.len() - start,
                                },
                            );
                        }
                    } else {
                        let start = solid_vertices.len();
                        let x0 = to_x(rect.x * coordinate_scale);
                        let y0 = to_y(rect.y * coordinate_scale);
                        let x1 = to_x((rect.x + rect.width) * coordinate_scale);
                        let y1 = to_y((rect.y + rect.height) * coordinate_scale);
                        let quad = crate::backend::SolidVertex::quad(x0, y0, x1 - x0, y1 - y0, c);
                        solid_vertices.extend_from_slice(&quad);
                        append_draw_span(
                            &mut draw_spans,
                            DrawSpan::Solid {
                                start,
                                vertex_count: quad.len(),
                            },
                        );
                    }
                }
                crate::render::DrawCommand::Circle {
                    center,
                    radius,
                    color,
                    stroke,
                    stroke_width,
                } => {
                    if !radius.is_finite() || *radius <= 0.0 {
                        continue;
                    }
                    let rect = Rect::new(
                        center.x - radius,
                        center.y - radius,
                        radius * 2.0,
                        radius * 2.0,
                    );
                    let fill_color = [color.r, color.g, color.b, color.a];
                    let stroke = stroke
                        .filter(|_| stroke_width.is_finite() && *stroke_width > 0.0)
                        .map(|stroke_color| {
                            (
                                [
                                    stroke_color.r,
                                    stroke_color.g,
                                    stroke_color.b,
                                    stroke_color.a,
                                ],
                                *stroke_width,
                            )
                        });
                    let start = sdf_vertices.len();
                    if append_sdf_shape(
                        &mut sdf_vertices,
                        rect,
                        SdfShapeStyle {
                            radius: *radius,
                            fill_color,
                            stroke,
                        },
                        SdfTarget {
                            coordinate_scale,
                            surface_width: width,
                            surface_height: height,
                        },
                    ) {
                        append_draw_span(
                            &mut draw_spans,
                            DrawSpan::Sdf {
                                start,
                                vertex_count: sdf_vertices.len() - start,
                            },
                        );
                    }
                }
                crate::render::DrawCommand::Image {
                    dest_rect,
                    texture,
                    source_uv,
                    tint,
                } => {
                    let x0 = to_x(dest_rect.x * coordinate_scale);
                    let y0 = to_y(dest_rect.y * coordinate_scale);
                    let x1 = to_x((dest_rect.x + dest_rect.width) * coordinate_scale);
                    let y1 = to_y((dest_rect.y + dest_rect.height) * coordinate_scale);
                    let c = [tint.r, tint.g, tint.b, tint.a];
                    let uv = [
                        source_uv.x,
                        source_uv.y,
                        source_uv.x + source_uv.width,
                        source_uv.y + source_uv.height,
                    ];
                    let quad =
                        crate::backend::TexturedVertex::quad(x0, y0, x1 - x0, y1 - y0, uv, c);
                    let start = textured_vertices.len();
                    textured_vertices.extend_from_slice(&quad);
                    append_draw_span(
                        &mut draw_spans,
                        DrawSpan::Textured {
                            texture_id: *texture,
                            start,
                            vertex_count: quad.len(),
                        },
                    );
                }
                crate::render::DrawCommand::Text {
                    position,
                    content,
                    font_size,
                    color,
                    align,
                } => {
                    if let Some(tm) = text_manager.as_deref_mut() {
                        tm.add_text(crate::text_render::TextItem {
                            text: content.clone(),
                            position: (
                                position.x * coordinate_scale,
                                position.y * coordinate_scale,
                            ),
                            font_size: *font_size * coordinate_scale,
                            font_family: None,
                            color: [color.r, color.g, color.b, color.a],
                            max_width: width,
                            align: *align,
                        });
                    }
                }
                crate::render::DrawCommand::TextWithFont {
                    position,
                    content,
                    font_size,
                    color,
                    align,
                    font_family,
                } => {
                    if let Some(tm) = text_manager.as_deref_mut() {
                        tm.add_text(crate::text_render::TextItem {
                            text: content.clone(),
                            position: (
                                position.x * coordinate_scale,
                                position.y * coordinate_scale,
                            ),
                            font_size: *font_size * coordinate_scale,
                            font_family: Some(font_family.clone()),
                            color: [color.r, color.g, color.b, color.a],
                            max_width: width,
                            align: *align,
                        });
                    }
                }
                crate::render::DrawCommand::TextWithMaxWidth {
                    position,
                    content,
                    font_size,
                    color,
                    align,
                    font_family,
                    max_width,
                } => {
                    if let Some(tm) = text_manager.as_deref_mut() {
                        tm.add_text(crate::text_render::TextItem {
                            text: content.clone(),
                            position: (
                                position.x * coordinate_scale,
                                position.y * coordinate_scale,
                            ),
                            font_size: *font_size * coordinate_scale,
                            font_family: font_family.clone(),
                            color: [color.r, color.g, color.b, color.a],
                            max_width: *max_width * coordinate_scale,
                            align: *align,
                        });
                    }
                }
                crate::render::DrawCommand::Video {
                    dest_rect,
                    texture,
                    source_uv,
                    tint,
                } => {
                    let x0 = to_x(dest_rect.x * coordinate_scale);
                    let y0 = to_y(dest_rect.y * coordinate_scale);
                    let x1 = to_x((dest_rect.x + dest_rect.width) * coordinate_scale);
                    let y1 = to_y((dest_rect.y + dest_rect.height) * coordinate_scale);
                    let c = [tint.r, tint.g, tint.b, tint.a];
                    let uv = [
                        source_uv.x,
                        source_uv.y,
                        source_uv.x + source_uv.width,
                        source_uv.y + source_uv.height,
                    ];
                    let quad =
                        crate::backend::TexturedVertex::quad(x0, y0, x1 - x0, y1 - y0, uv, c);
                    let start = textured_vertices.len();
                    textured_vertices.extend_from_slice(&quad);
                    append_draw_span(
                        &mut draw_spans,
                        DrawSpan::Textured {
                            texture_id: *texture,
                            start,
                            vertex_count: quad.len(),
                        },
                    );
                }
                // State-changing commands are handled implicitly
                crate::render::DrawCommand::PushClip { .. }
                | crate::render::DrawCommand::PopClip
                | crate::render::DrawCommand::SetTransform { .. }
                | crate::render::DrawCommand::SetOpacity { .. } => {}
            }
        }

        // Upload each primitive type once, then issue compatible adjacent draw spans
        // in command order so later overlays remain visible above textured images.
        if !solid_vertices.is_empty() {
            backend.ensure_solid_vertex_buffer(solid_vertices.len() as u32);
            if let Some(buffer) = backend.solid_vertex_buffer() {
                backend
                    .queue()
                    .write_buffer(buffer, 0, bytemuck::cast_slice(&solid_vertices));
            }
        }
        if !sdf_vertices.is_empty() {
            backend.ensure_sdf_vertex_buffer(sdf_vertices.len() as u32);
            if let Some(buffer) = backend.sdf_vertex_buffer() {
                backend
                    .queue()
                    .write_buffer(buffer, 0, bytemuck::cast_slice(&sdf_vertices));
            }
        }
        if !textured_vertices.is_empty() {
            backend.ensure_textured_vertex_buffer(textured_vertices.len() as u32);
            if let Some(buffer) = backend.textured_vertex_buffer() {
                backend
                    .queue()
                    .write_buffer(buffer, 0, bytemuck::cast_slice(&textured_vertices));
            }
        }

        for span in draw_spans {
            match span {
                DrawSpan::Solid {
                    start,
                    vertex_count,
                } => {
                    let Some(pipeline) = backend.solid_pipeline() else {
                        continue;
                    };
                    let Some(buffer) = backend.solid_vertex_buffer() else {
                        continue;
                    };
                    render_pass.set_pipeline(pipeline);
                    if let Some(bind_group) = backend.uniform_bind_group() {
                        render_pass.set_bind_group(0, bind_group, &[]);
                    }
                    let vertex_size = std::mem::size_of::<crate::backend::SolidVertex>() as u64;
                    let start_bytes = start as u64 * vertex_size;
                    let end_bytes = (start as u64 + vertex_count as u64) * vertex_size;
                    render_pass.set_vertex_buffer(0, buffer.slice(start_bytes..end_bytes));
                    render_pass.draw(0..vertex_count as u32, 0..1);
                }
                DrawSpan::Sdf {
                    start,
                    vertex_count,
                } => {
                    let Some(pipeline) = backend.sdf_pipeline() else {
                        continue;
                    };
                    let Some(buffer) = backend.sdf_vertex_buffer() else {
                        continue;
                    };
                    render_pass.set_pipeline(pipeline);
                    if let Some(bind_group) = backend.uniform_bind_group() {
                        render_pass.set_bind_group(0, bind_group, &[]);
                    }
                    let vertex_size = std::mem::size_of::<crate::backend::SdfVertex>() as u64;
                    let start_bytes = start as u64 * vertex_size;
                    let end_bytes = (start as u64 + vertex_count as u64) * vertex_size;
                    render_pass.set_vertex_buffer(0, buffer.slice(start_bytes..end_bytes));
                    render_pass.draw(0..vertex_count as u32, 0..1);
                }
                DrawSpan::Textured {
                    texture_id,
                    start,
                    vertex_count,
                } => {
                    let Some(pipeline) = backend.textured_pipeline() else {
                        continue;
                    };
                    let Some(buffer) = backend.textured_vertex_buffer() else {
                        continue;
                    };
                    let Some(bind_group) = backend.get_texture_bind_group(texture_id) else {
                        continue;
                    };
                    render_pass.set_pipeline(pipeline);
                    render_pass.set_bind_group(0, bind_group, &[]);
                    let vertex_size = std::mem::size_of::<crate::backend::TexturedVertex>() as u64;
                    let start_bytes = start as u64 * vertex_size;
                    let end_bytes = (start as u64 + vertex_count as u64) * vertex_size;
                    render_pass.set_vertex_buffer(0, buffer.slice(start_bytes..end_bytes));
                    render_pass.draw(0..vertex_count as u32, 0..1);
                }
            }
        }

        if let Some(text_manager) = text_manager {
            text_manager.flush(width as u32, height as u32, render_pass);
        }
    }

    /// Render a scene to the given target in a single call.
    ///
    /// This is a convenience method that combines `begin_frame`, `render_scene`
    /// and `end_frame`. It is more flexible than making every target behave
    /// like a window, as it supports offscreen textures and buffers.
    ///
    /// # Errors
    /// Returns `RenderError` if the target is invalid or rendering fails.
    pub async fn render(
        &mut self,
        target: RenderTarget,
        scene: &Scene,
    ) -> Result<RenderPassInfo, RenderError> {
        match &target {
            RenderTarget::Surface(surface_id) => {
                self.begin_frame(*surface_id)?;
            }
            RenderTarget::Texture(texture_id) => {
                // Verify texture exists
                if !self.textures.contains_key(texture_id) {
                    return Err(RenderError::TextureNotFound(*texture_id));
                }
                // For texture targets, use a dummy surface state
                self.frame_count += 1;
                self.frame_state = Some(FrameState::new(
                    SurfaceId::new(0),
                    Size::new(256.0, 256.0),
                    1.0,
                    self.frame_count,
                ));
            }
            RenderTarget::Offscreen { size, scale_factor } => {
                self.frame_count += 1;
                self.frame_state = Some(FrameState::new(
                    SurfaceId::new(0),
                    *size,
                    *scale_factor,
                    self.frame_count,
                ));
            }
        }

        let pass_info = self.render_scene(scene)?;
        let _end_info = self.end_frame()?;

        // Return the more detailed pass_info from render_scene
        Ok(pass_info)
    }

    /// Get the current frame state (if a frame is in progress).
    pub fn current_frame_state(&self) -> Option<&FrameState> {
        self.frame_state.as_ref()
    }

    /// Get the current mutable frame state (if a frame is in progress).
    pub fn current_frame_state_mut(&mut self) -> Option<&mut FrameState> {
        self.frame_state.as_mut()
    }

    // -----------------------------------------------------------------------
    // Video integration
    // -----------------------------------------------------------------------

    /// Upload a video frame to a GPU texture.
    ///
    /// FIX (v1.5.5): Format-aware upload — avoids unnecessary intermediate
    /// copies. For BGRx/BGRA input (most common PipeWire formats), uploads
    /// directly without conversion. For RGBA input, converts once to BGRA.
    /// Previously the code always did frame.to_rgba() then rgba_to_bgra(),
    /// creating 2 temporary copies per frame (~16 MB for 1080p).
    ///
    /// The returned `VideoTexture` handle can be used for rendering.
    ///
    /// # Errors
    /// Returns `RenderError` if the frame format is unsupported or
    /// the texture allocation fails.
    pub fn upload_video_frame(
        &mut self,
        stream_id: crate::video::StreamId,
        frame: &crate::video::VideoFrame,
    ) -> Result<crate::video::VideoTexture, RenderError> {
        if self.device_lost_reason().is_some() {
            return Err(RenderError::DeviceLost);
        }
        // FIX (v1.5.5): Get BGRA data directly from the frame format.
        // BGRx and BGRA can be uploaded directly; RGBA needs one conversion.
        let bgra_data = match frame.format {
            crate::video::VideoFormat::BGRx | crate::video::VideoFormat::Bgra => {
                // BGRx/BGRA matches the BGRA texture format — no conversion needed.
                // For BGRx, the padding byte is treated as alpha, which is fine.
                frame.data.clone()
            }
            crate::video::VideoFormat::Rgba => {
                // RGBA → BGRA: one conversion, no intermediate copy.
                rgba_to_bgra(&frame.data)
            }
            crate::video::VideoFormat::Rgb => {
                // RGB → BGRA: reorder channels and add alpha.
                let size = (frame.width * frame.height * 4) as usize;
                let mut out = Vec::with_capacity(size);
                for chunk in frame.data.as_chunks::<3>().0 {
                    out.push(chunk[2]); // B
                    out.push(chunk[1]); // G
                    out.push(chunk[0]); // R
                    out.push(255); // A
                }
                out
            }
            _ => {
                // Fallback: try the generic to_rgba() path for other formats.
                let rgba_data = frame.to_rgba().ok_or_else(|| {
                    RenderError::Other(format!("Unsupported video format: {:?}", frame.format))
                })?;
                rgba_to_bgra(&rgba_data)
            }
        };

        // Allocate a renderer-managed ID once per stream so IDs cannot collide
        // with ordinary textures and successive frames replace the same texture.
        let cache_key = format!("video-stream:{}", stream_id.as_u64());
        let texture_id = if let Some(id) = self.cached_texture_ids.get(&cache_key) {
            *id
        } else {
            let id = TextureId::new(self.next_texture_id);
            self.next_texture_id += 1;
            self.cached_texture_ids.insert(cache_key, id);
            id
        };
        let config = TextureConfig::new(frame.width, frame.height)
            .with_format(crate::texture::TextureFormat::Bgra8UnormSrgb)
            .with_usage(crate::texture::TextureUsage::upload_and_sample());

        let needs_registration = self.textures.get(&texture_id).is_none_or(|texture| {
            texture.width() != frame.width || texture.height() != frame.height
        });
        if let Some(backend) = self.gpu_backend.as_mut() {
            if needs_registration && !backend.register_texture(texture_id, config.clone()) {
                return Err(RenderError::DeviceLost);
            }
            backend.upload_texture_data(texture_id, &bgra_data, frame.width, frame.height);
            if backend.device_lost_reason().is_some() {
                if needs_registration {
                    backend.remove_texture(texture_id);
                }
                return Err(RenderError::DeviceLost);
            }
        }

        if needs_registration {
            let mut texture = Texture::new(texture_id, config);
            texture.uploaded = true;
            self.textures.insert(texture_id, texture);
        }

        Ok(crate::video::VideoTexture::new(
            texture_id,
            frame.width as f32,
            frame.height as f32,
            frame.timestamp,
        ))
    }

    /// Draw a video frame into the scene.
    ///
    /// This adds a video node to the scene at the given destination rectangle.
    /// The video texture is resolved from the `VideoManager` at render time.
    pub fn draw_video(
        &mut self,
        scene: &mut crate::scene::Scene,
        video: crate::video::VideoTexture,
        destination: Rect,
    ) {
        use crate::geometry::NodeId;
        use crate::scene::{Node, NodeContent, NodeStyle};

        let node_id = NodeId::new(video.texture.as_u64());

        // Remove existing video node with the same ID if present
        scene.remove_node(node_id);

        let mut style = NodeStyle::new();
        style.position = crate::geometry::Point::new(destination.x, destination.y);
        style.size = crate::geometry::Size::new(destination.width, destination.height);

        let mut node = Node::new(
            node_id,
            NodeContent::Video(
                crate::video::VideoNode::new(crate::video::StreamId::new(video.texture.as_u64()))
                    .with_tint(Color::WHITE),
            ),
        );
        node.style = style;

        scene.add_node(node);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Point;

    #[test]
    fn rgba_upload_conversion_matches_bgra_texture_format() {
        assert_eq!(rgba_to_bgra(&[10, 20, 30, 40]), vec![30, 20, 10, 40]);
    }

    #[test]
    fn draw_spans_keep_solid_overlays_after_textured_images() {
        let texture_id = TextureId::new(7);
        let mut spans = Vec::new();

        append_draw_span(
            &mut spans,
            DrawSpan::Solid {
                start: 0,
                vertex_count: 6,
            },
        );
        append_draw_span(
            &mut spans,
            DrawSpan::Solid {
                start: 6,
                vertex_count: 6,
            },
        );
        append_draw_span(
            &mut spans,
            DrawSpan::Textured {
                texture_id,
                start: 0,
                vertex_count: 6,
            },
        );
        append_draw_span(
            &mut spans,
            DrawSpan::Solid {
                start: 12,
                vertex_count: 6,
            },
        );

        assert_eq!(
            spans,
            vec![
                DrawSpan::Solid {
                    start: 0,
                    vertex_count: 12,
                },
                DrawSpan::Textured {
                    texture_id,
                    start: 0,
                    vertex_count: 6,
                },
                DrawSpan::Solid {
                    start: 12,
                    vertex_count: 6,
                },
            ]
        );
    }

    #[test]
    fn sdf_spans_coalesce_without_reordering_other_draws() {
        let texture_id = TextureId::new(11);
        let mut spans = Vec::new();
        append_draw_span(
            &mut spans,
            DrawSpan::Solid {
                start: 0,
                vertex_count: 6,
            },
        );
        append_draw_span(
            &mut spans,
            DrawSpan::Sdf {
                start: 0,
                vertex_count: 6,
            },
        );
        append_draw_span(
            &mut spans,
            DrawSpan::Sdf {
                start: 6,
                vertex_count: 6,
            },
        );
        append_draw_span(
            &mut spans,
            DrawSpan::Textured {
                texture_id,
                start: 0,
                vertex_count: 6,
            },
        );
        append_draw_span(
            &mut spans,
            DrawSpan::Solid {
                start: 6,
                vertex_count: 6,
            },
        );

        assert_eq!(
            spans,
            vec![
                DrawSpan::Solid {
                    start: 0,
                    vertex_count: 6,
                },
                DrawSpan::Sdf {
                    start: 0,
                    vertex_count: 12,
                },
                DrawSpan::Textured {
                    texture_id,
                    start: 0,
                    vertex_count: 6,
                },
                DrawSpan::Solid {
                    start: 6,
                    vertex_count: 6,
                },
            ]
        );
    }

    #[test]
    fn sdf_shapes_use_padded_quads_and_clamp_radius_and_stroke() {
        let mut vertices = Vec::new();
        assert!(append_sdf_shape(
            &mut vertices,
            Rect::new(4.0, 8.0, 80.0, 40.0),
            SdfShapeStyle {
                radius: 50.0,
                fill_color: [1.0, 0.0, 0.0, 1.0],
                stroke: Some(([0.0, 0.0, 1.0, 1.0], 100.0)),
            },
            SdfTarget {
                coordinate_scale: 1.0,
                surface_width: 200.0,
                surface_height: 100.0,
            },
        ));

        assert_eq!(vertices.len(), 6);
        assert_eq!(vertices[0].local_position, [-41.5, -21.5]);
        assert_eq!(vertices[0].half_size, [40.0, 20.0]);
        assert_eq!(vertices[0].radius, 20.0);
        assert_eq!(vertices[0].stroke_width, 20.0);
        assert_eq!(vertices[0].fill_color, [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(vertices[0].stroke_color, [0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn sdf_shape_builder_rejects_non_finite_or_empty_geometry() {
        let mut vertices = Vec::new();
        assert!(!append_sdf_shape(
            &mut vertices,
            Rect::new(0.0, 0.0, f32::NAN, 10.0),
            SdfShapeStyle {
                radius: 2.0,
                fill_color: [1.0; 4],
                stroke: None,
            },
            SdfTarget {
                coordinate_scale: 1.0,
                surface_width: 100.0,
                surface_height: 100.0,
            },
        ));
        assert!(!append_sdf_shape(
            &mut vertices,
            Rect::new(0.0, 0.0, 0.0, 10.0),
            SdfShapeStyle {
                radius: 2.0,
                fill_color: [1.0; 4],
                stroke: None,
            },
            SdfTarget {
                coordinate_scale: 1.0,
                surface_width: 100.0,
                surface_height: 100.0,
            },
        ));
        assert!(vertices.is_empty());
    }

    #[test]
    fn test_renderer_config() {
        let config = RendererConfig::new()
            .with_backend(RendererBackend::Vulkan)
            .with_power_preference(PowerPreference::LowPower);
        assert_eq!(config.backend, RendererBackend::Vulkan);
        assert_eq!(config.power_preference, PowerPreference::LowPower);
    }

    #[tokio::test]
    async fn test_renderer_creation() {
        let renderer = Renderer::new().await.unwrap();
        assert!(renderer.is_initialized());
        assert_eq!(renderer.surface_count(), 0);
    }

    #[tokio::test]
    async fn test_surface_creation() {
        let mut renderer = Renderer::new().await.unwrap();
        let surface_id = renderer.create_surface(800, 600).await.unwrap();
        assert_eq!(renderer.surface_count(), 1);
        assert!(renderer.get_surface(surface_id).is_some());
    }

    #[tokio::test]
    async fn repeated_logical_surface_recreation_leaves_no_stale_entries() {
        let config = RendererConfig {
            backend: RendererBackend::Null,
            ..RendererConfig::default()
        };
        let mut renderer = Renderer::with_config(config).await.unwrap();

        for _ in 0..128 {
            let surface_id = renderer.create_surface(1920, 1080).await.unwrap();
            assert_eq!(renderer.surface_count(), 1);
            renderer.destroy_surface(surface_id);
            assert_eq!(renderer.surface_count(), 0);
        }

        assert!(renderer.gpu_resource_stats().is_none());
    }

    #[tokio::test]
    async fn texture_uploads_fail_after_gpu_device_loss() {
        let config = RendererConfig {
            backend: RendererBackend::Vulkan,
            ..RendererConfig::default()
        };
        let mut renderer = Renderer::with_config(config).await.unwrap();
        if renderer.device().is_none() {
            eprintln!("Skipping device-loss upload assertions: no GPU device available");
            return;
        }

        let existing_texture = renderer
            .upload_texture_from_pixels(&[0, 0, 0, 255], 1, 1)
            .expect("GPU texture should upload before device loss");
        let surface_id = renderer.create_surface(1, 1).await.unwrap();
        assert_eq!(renderer.gpu_resource_stats().unwrap().live_textures, 1);

        renderer.device().unwrap().destroy();
        let _ = renderer.device().unwrap().poll(wgpu::PollType::Poll);

        assert!(renderer.device_lost_reason().is_some());
        assert!(matches!(
            renderer.begin_frame(surface_id),
            Err(RenderError::DeviceLost)
        ));
        assert!(renderer.render_to_dmabuf(1, 1, &[]).is_err());
        assert!(renderer
            .upload_texture_from_pixels(&[0, 0, 0, 255], 1, 1)
            .is_none());
        assert!(renderer
            .upload_bgfx_texture_from_pixels(&[0, 0, 0, 255], 1, 1)
            .is_none());
        assert_eq!(renderer.texture_count(), 1);
        let stats = renderer.gpu_resource_stats().unwrap();
        assert_eq!(stats.texture_allocations, 1);
        assert_eq!(stats.live_textures, 1);

        renderer.remove_texture(existing_texture);
        assert_eq!(renderer.texture_count(), 0);
        assert_eq!(renderer.gpu_resource_stats().unwrap().live_textures, 0);
    }

    #[test]
    fn test_texture_creation() {
        let mut renderer = Renderer {
            config: RendererConfig::default(),
            next_surface_id: 1,
            next_texture_id: 1,
            surfaces: HashMap::new(),
            textures: HashMap::new(),
            frame_count: 0,
            adapter_name: "Test".to_string(),
            device_description: "Test".to_string(),
            gpu_backend: None,
            text_manager: None,
            frame_state: None,
            cached_texture_ids: HashMap::new(),
        };
        let texture_id = renderer.create_texture(TextureConfig::new(256, 256));
        assert_eq!(renderer.texture_count(), 1);
        assert!(renderer.get_texture(texture_id).is_some());
    }

    #[test]
    fn test_begin_frame_without_surface() {
        let mut renderer = Renderer {
            config: RendererConfig::default(),
            next_surface_id: 1,
            next_texture_id: 1,
            surfaces: HashMap::new(),
            textures: HashMap::new(),
            frame_count: 0,
            adapter_name: "Test".to_string(),
            device_description: "Test".to_string(),
            gpu_backend: None,
            text_manager: None,
            frame_state: None,
            cached_texture_ids: HashMap::new(),
        };
        let result = renderer.begin_frame(SurfaceId::new(999));
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            RenderError::SurfaceNotFound(_)
        ));
    }

    #[test]
    fn test_begin_frame_success() {
        let mut renderer = Renderer {
            config: RendererConfig::default(),
            next_surface_id: 1,
            next_texture_id: 1,
            surfaces: HashMap::new(),
            textures: HashMap::new(),
            frame_count: 0,
            adapter_name: "Test".to_string(),
            device_description: "Test".to_string(),
            gpu_backend: None,
            text_manager: None,
            frame_state: None,
            cached_texture_ids: HashMap::new(),
        };
        let surface_id = SurfaceId::new(1);
        let surface = crate::surface::Surface::new(surface_id, SurfaceConfig::new(800, 600));
        renderer.surfaces.insert(surface_id, surface);

        assert!(renderer.begin_frame(surface_id).is_ok());
        assert!(renderer.current_frame_state().is_some());
    }

    #[test]
    fn test_double_begin_frame() {
        let mut renderer = Renderer {
            config: RendererConfig::default(),
            next_surface_id: 1,
            next_texture_id: 1,
            surfaces: HashMap::new(),
            textures: HashMap::new(),
            frame_count: 0,
            adapter_name: "Test".to_string(),
            device_description: "Test".to_string(),
            gpu_backend: None,
            text_manager: None,
            frame_state: None,
            cached_texture_ids: HashMap::new(),
        };
        let surface_id = SurfaceId::new(1);
        let surface = crate::surface::Surface::new(surface_id, SurfaceConfig::new(800, 600));
        renderer.surfaces.insert(surface_id, surface);

        renderer.begin_frame(surface_id).unwrap();
        let result = renderer.begin_frame(surface_id);
        assert!(result.is_err());
    }

    #[test]
    fn test_render_scene_without_begin_frame() {
        let mut renderer = Renderer {
            config: RendererConfig::default(),
            next_surface_id: 1,
            next_texture_id: 1,
            surfaces: HashMap::new(),
            textures: HashMap::new(),
            frame_count: 0,
            adapter_name: "Test".to_string(),
            device_description: "Test".to_string(),
            gpu_backend: None,
            text_manager: None,
            frame_state: None,
            cached_texture_ids: HashMap::new(),
        };
        let scene = Scene::new();
        let result = renderer.render_scene(&scene);
        assert!(result.is_err());
    }

    #[test]
    fn test_end_frame_without_begin_frame() {
        let mut renderer = Renderer {
            config: RendererConfig::default(),
            next_surface_id: 1,
            next_texture_id: 1,
            surfaces: HashMap::new(),
            textures: HashMap::new(),
            frame_count: 0,
            adapter_name: "Test".to_string(),
            device_description: "Test".to_string(),
            gpu_backend: None,
            text_manager: None,
            frame_state: None,
            cached_texture_ids: HashMap::new(),
        };
        let result = renderer.end_frame();
        assert!(result.is_err());
    }

    #[test]
    fn test_begin_render_end_frame() {
        let mut renderer = Renderer {
            config: RendererConfig::default(),
            next_surface_id: 1,
            next_texture_id: 1,
            surfaces: HashMap::new(),
            textures: HashMap::new(),
            frame_count: 0,
            adapter_name: "Test".to_string(),
            device_description: "Test".to_string(),
            gpu_backend: None,
            text_manager: None,
            frame_state: None,
            cached_texture_ids: HashMap::new(),
        };
        let surface_id = SurfaceId::new(1);
        let surface = crate::surface::Surface::new(surface_id, SurfaceConfig::new(800, 600));
        renderer.surfaces.insert(surface_id, surface);

        // Build a scene with a rectangle
        let mut scene = Scene::new();
        let rect_id = scene.create_rectangle(Color::RED);
        if let Some(node) = scene.get_mut(rect_id) {
            node.style.position = Point::new(10.0, 20.0);
            node.style.size = Size::new(100.0, 50.0);
        }

        renderer.begin_frame(surface_id).unwrap();
        let pass_info = renderer.render_scene(&scene).unwrap();
        assert_eq!(pass_info.visible_node_count, 1);
        assert_eq!(pass_info.draw_command_count, 1);

        let end_info = renderer.end_frame().unwrap();
        assert_eq!(end_info.draw_command_count, 1);

        // Frame state should be cleared
        assert!(renderer.current_frame_state().is_none());
    }

    #[test]
    fn test_render_scene_with_multiple_nodes() {
        let mut renderer = Renderer {
            config: RendererConfig::default(),
            next_surface_id: 1,
            next_texture_id: 1,
            surfaces: HashMap::new(),
            textures: HashMap::new(),
            frame_count: 0,
            adapter_name: "Test".to_string(),
            device_description: "Test".to_string(),
            gpu_backend: None,
            text_manager: None,
            frame_state: None,
            cached_texture_ids: HashMap::new(),
        };
        let surface_id = SurfaceId::new(1);
        let surface = crate::surface::Surface::new(surface_id, SurfaceConfig::new(800, 600));
        renderer.surfaces.insert(surface_id, surface);

        let mut scene = Scene::new();
        scene.create_rectangle(Color::RED);
        scene.create_rectangle(Color::BLUE);
        scene.create_text("Hello", 12.0, Color::BLACK);

        renderer.begin_frame(surface_id).unwrap();
        let pass_info = renderer.render_scene(&scene).unwrap();
        assert_eq!(pass_info.visible_node_count, 3);
        assert_eq!(pass_info.draw_command_count, 3);
        renderer.end_frame().unwrap();
    }

    #[test]
    fn test_render_scene_skips_invisible() {
        let mut renderer = Renderer {
            config: RendererConfig::default(),
            next_surface_id: 1,
            next_texture_id: 1,
            surfaces: HashMap::new(),
            textures: HashMap::new(),
            frame_count: 0,
            adapter_name: "Test".to_string(),
            device_description: "Test".to_string(),
            gpu_backend: None,
            text_manager: None,
            frame_state: None,
            cached_texture_ids: HashMap::new(),
        };
        let surface_id = SurfaceId::new(1);
        let surface = crate::surface::Surface::new(surface_id, SurfaceConfig::new(800, 600));
        renderer.surfaces.insert(surface_id, surface);

        let mut scene = Scene::new();
        let _visible = scene.create_rectangle(Color::RED);
        let hidden = scene.create_rectangle(Color::BLUE);
        if let Some(node) = scene.get_mut(hidden) {
            node.style.visible = false;
        }

        renderer.begin_frame(surface_id).unwrap();
        let pass_info = renderer.render_scene(&scene).unwrap();
        assert_eq!(pass_info.visible_node_count, 1);
        assert_eq!(pass_info.draw_command_count, 1);
        renderer.end_frame().unwrap();
    }

    #[tokio::test]
    async fn test_render_to_surface_target() {
        let mut renderer = Renderer::new().await.unwrap();
        let surface_id = renderer.create_surface(800, 600).await.unwrap();

        let mut scene = Scene::new();
        scene.create_rectangle(Color::GREEN);

        let target = RenderTarget::surface(surface_id);
        let info = renderer.render(target, &scene).await.unwrap();
        assert_eq!(info.visible_node_count, 1);
        assert_eq!(info.draw_command_count, 1);
    }

    #[tokio::test]
    async fn test_render_to_offscreen_target() {
        let mut renderer = Renderer::new().await.unwrap();

        let mut scene = Scene::new();
        scene.create_rectangle(Color::YELLOW);

        let target = RenderTarget::offscreen(Size::new(400.0, 300.0), 2.0);
        let info = renderer.render(target, &scene).await.unwrap();
        assert_eq!(info.visible_node_count, 1);
    }

    #[tokio::test]
    async fn test_render_to_missing_texture_target() {
        let mut renderer = Renderer::new().await.unwrap();

        let scene = Scene::new();
        let target = RenderTarget::texture(TextureId::new(999));
        let result = renderer.render(target, &scene).await;
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            RenderError::TextureNotFound(_)
        ));
    }

    #[test]
    fn test_frame_state_draw_commands() {
        let mut renderer = Renderer {
            config: RendererConfig::default(),
            next_surface_id: 1,
            next_texture_id: 1,
            surfaces: HashMap::new(),
            textures: HashMap::new(),
            frame_count: 0,
            adapter_name: "Test".to_string(),
            device_description: "Test".to_string(),
            gpu_backend: None,
            text_manager: None,
            frame_state: None,
            cached_texture_ids: HashMap::new(),
        };
        let surface_id = SurfaceId::new(1);
        let surface = crate::surface::Surface::new(surface_id, SurfaceConfig::new(800, 600));
        renderer.surfaces.insert(surface_id, surface);

        let mut scene = Scene::new();
        let rect_id = scene.create_rectangle(Color::RED);
        if let Some(node) = scene.get_mut(rect_id) {
            node.style.position = Point::new(10.0, 20.0);
            node.style.size = Size::new(100.0, 50.0);
        }

        renderer.begin_frame(surface_id).unwrap();
        renderer.render_scene(&scene).unwrap();

        let frame = renderer.current_frame_state().unwrap();
        let commands = frame.draw_commands();
        assert_eq!(commands.len(), 1);
        assert!(matches!(commands[0], DrawCommand::Rectangle { .. }));
    }
}
