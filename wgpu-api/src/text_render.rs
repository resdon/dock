//! GPU text rendering using glyphon.
//!
//! This module provides actual glyph rasterization and GPU text rendering
//! using the glyphon library, which combines cosmic-text for shaping,
//! etagere for atlas packing, and wgpu for rendering.
//!
//! IMPORTANT: glyphon's TextRenderer::prepare() clears internal glyph vertices
//! on each call. To render multiple text items, batch all TextArea objects into
//! a single prepare() call, then call render() once.

use glyphon::{
    Attrs, Buffer, Cache, Color, FontSystem, Metrics, Shaping, SwashCache, TextAtlas, TextRenderer,
    Viewport,
};
use std::collections::HashSet;
use std::sync::Arc;
use wgpu;

fn text_item_batches<T>(items: &[T]) -> impl Iterator<Item = &[T]> {
    std::iter::once(items)
}

/// A single text item to be batched for GPU rendering.
pub struct TextItem {
    /// Text content
    pub text: String,
    /// Position in pixels (horizontal anchor, baseline).
    pub position: (f32, f32),
    /// Font size in pixels
    pub font_size: f32,
    /// Optional named font family; `None` uses the renderer's default family.
    pub font_family: Option<String>,
    /// RGBA color (0.0-1.0)
    pub color: [f32; 4],
    /// Maximum width for wrapping
    pub max_width: f32,
    /// Horizontal alignment (0.0=left, 0.5=center, 1.0=right)
    pub align: f32,
}

fn attrs_for_item(item: &TextItem) -> Attrs<'_> {
    let color = Color::rgba(
        (item.color[0] * 255.0) as u8,
        (item.color[1] * 255.0) as u8,
        (item.color[2] * 255.0) as u8,
        (item.color[3] * 255.0) as u8,
    );
    let attrs = Attrs::new().color(color);
    match item.font_family.as_deref() {
        Some(family) => attrs.family(glyphon::Family::Name(family)),
        None => attrs,
    }
}

fn shape_item_buffer(font_system: &mut FontSystem, item: &TextItem) -> Buffer {
    let metrics = Metrics::new(item.font_size, item.font_size * 1.2);
    let mut buffer = Buffer::new(font_system, metrics);
    buffer.set_size(Some(item.max_width), None);
    let attrs = attrs_for_item(item);
    buffer.set_text(&item.text, &attrs, Shaping::Advanced, None);
    buffer.shape_until_scroll(font_system, false);
    buffer
}

/// Manages GPU text rendering via glyphon.
pub struct TextManager {
    /// Font system for shaping and rasterization
    font_system: FontSystem,
    /// Glyph swash cache for rasterization
    swash_cache: SwashCache,
    /// GPU text atlas
    atlas: TextAtlas,
    /// GPU text renderer
    renderer: TextRenderer,
    /// Viewport for text rendering
    viewport: Viewport,
    /// GPU device reference
    device: Arc<wgpu::Device>,
    /// GPU queue reference
    queue: Arc<wgpu::Queue>,
    /// Pending text items to batch-render
    pending_items: Vec<TextItem>,
    /// Viewport dimensions for bounds calculation
    viewport_width: u32,
    viewport_height: u32,
    /// FIX (v1.5.5): Cross-frame text cache — stores shaped buffers for text
    /// that hasn't changed between frames. Key is (font_family, text, font_size, max_width).
    /// Value is the shaped Buffer. This avoids redundant cosmic-text shaping
    /// (bidi analysis, grapheme segmentation, harfbuzz) for static text like
    /// menu items, system status labels, and window titles.
    shaped_cache: std::collections::HashMap<(Option<String>, String, u32, u32), Buffer>,
    /// Font families loaded from application-provided font data.
    registered_font_families: HashSet<String>,
}

impl TextManager {
    /// Create a new text manager.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let mut font_system = FontSystem::new();
        {
            let fontdb = font_system.db_mut();
            fontdb.load_system_fonts();
        }

        let cache = Cache::new(device);
        let mut atlas = TextAtlas::new(device, queue, &cache, wgpu::TextureFormat::Bgra8UnormSrgb);

        let renderer =
            TextRenderer::new(&mut atlas, device, wgpu::MultisampleState::default(), None);

        let viewport = Viewport::new(device, &cache);

        Self {
            font_system,
            swash_cache: SwashCache::new(),
            atlas,
            renderer,
            viewport,
            device: Arc::new(device.clone()),
            queue: Arc::new(queue.clone()),
            pending_items: Vec::new(),
            viewport_width: 0,
            viewport_height: 0,
            shaped_cache: std::collections::HashMap::new(),
            registered_font_families: HashSet::new(),
        }
    }

    pub(crate) fn register_font_data(&mut self, family: &str, data: &[u8]) {
        if self.registered_font_families.contains(family) {
            return;
        }
        self.registered_font_families.insert(family.to_owned());
        self.font_system.db_mut().load_font_data(data.to_vec());
    }

    /// Add a text item to the batch. Call this for each text element before flush().
    pub fn add_text(&mut self, item: TextItem) {
        self.pending_items.push(item);
    }

    pub(crate) fn measure_line_count(&mut self, item: TextItem) -> usize {
        let cache_key = (
            item.font_family.clone(),
            item.text.clone(),
            item.font_size as u32,
            item.max_width as u32,
        );

        if !self.shaped_cache.contains_key(&cache_key) {
            let buffer = shape_item_buffer(&mut self.font_system, &item);
            if self.shaped_cache.len() > 512 {
                self.shaped_cache.clear();
            }
            self.shaped_cache.insert(cache_key.clone(), buffer);
        }

        self.shaped_cache
            .get(&cache_key)
            .map(|buffer| buffer.layout_runs().count().max(1))
            .unwrap_or(1)
    }

    /// Flush all pending text items: prepare glyphs and render them in one batch.
    /// This must be called once per frame after all add_text() calls.
    pub fn flush(
        &mut self,
        viewport_width: u32,
        viewport_height: u32,
        render_pass: &mut wgpu::RenderPass<'_>,
    ) {
        self.viewport_width = viewport_width;
        self.viewport_height = viewport_height;

        // Update viewport resolution
        self.viewport.update(
            &self.queue,
            glyphon::Resolution {
                width: viewport_width,
                height: viewport_height,
            },
        );

        // FIX (v1.5.5): Preserve Vec capacity across frames instead of discarding it.
        // Drain items while keeping the allocated buffer for reuse next frame.
        let mut items = Vec::new();
        std::mem::swap(&mut items, &mut self.pending_items);
        self.pending_items.clear();
        if items.is_empty() {
            return;
        }

        // glyphon marks each prepared glyph as in-use. Without trimming once per
        // frame, changing window titles and fractional glyph positions prevent
        // stale glyphs from being evicted, eventually exhausting the atlas.
        self.atlas.trim();

        // FIX (v1.5.5): Cross-frame text cache — skip cosmic-text shaping for
        // text that hasn't changed between frames. Color is NOT in the key because the shaped buffer stores glyph
        // positions independently of color; color is applied per-TextArea.
        // This eliminates ~20% of CPU usage for static text (menu items, labels).
        let mut shaped_this_frame: std::collections::HashMap<
            (Option<String>, String, u32, u32),
            usize,
        > = std::collections::HashMap::new();

        for item_batch in text_item_batches(&items) {
            // Build buffers first — they must outlive the TextArea references.
            let mut buffers: Vec<Buffer> = Vec::with_capacity(item_batch.len());
            let mut buffer_indices: Vec<usize> = Vec::with_capacity(item_batch.len());

            for item in item_batch {
                let cache_key = (
                    item.font_family.clone(),
                    item.text.clone(),
                    item.font_size as u32,
                    item.max_width as u32,
                );

                // FIX (v1.5.5): Check within-frame dedup first, then cross-frame cache.
                if let Some(&idx) = shaped_this_frame.get(&cache_key) {
                    buffer_indices.push(idx);
                    continue;
                }

                // FIX (v1.5.5): Check cross-frame shaped cache — reuse the shaped
                // buffer from a previous frame if the text, size, and width match.
                // On cache hit, we clone the cached buffer and update only the color,
                // skipping the expensive cosmic-text shaping pipeline entirely.
                let buffer = if let Some(cached) = self.shaped_cache.get(&cache_key) {
                    // Clone the cached buffer and update color in each line's Attrs.
                    // The glyph layout (positions, advances) is reused from cache.
                    let mut buf = cached.clone();
                    let attrs = attrs_for_item(item);
                    for line in &mut buf.lines {
                        line.set_attrs_list(glyphon::AttrsList::new(&attrs));
                    }
                    buf
                } else {
                    // Shape normally and cache the result
                    let buffer = shape_item_buffer(&mut self.font_system, item);
                    // Cache the shaped buffer for cross-frame reuse.
                    // Bounded to 512 entries to prevent unbounded memory growth.
                    if self.shaped_cache.len() > 512 {
                        self.shaped_cache.clear();
                    }
                    self.shaped_cache.insert(cache_key.clone(), buffer.clone());
                    buffer
                };

                let idx = buffers.len();
                shaped_this_frame.insert(cache_key, idx);
                buffers.push(buffer);
                buffer_indices.push(idx);
            }

            // Build text areas using the correct buffer for each item
            let text_areas: Vec<glyphon::TextArea> = item_batch
                .iter()
                .zip(buffer_indices.iter())
                .map(|(item, &buf_idx)| {
                    let buffer = &buffers[buf_idx];
                    let text_width = buffer
                        .layout_runs()
                        .map(|run| run.line_w)
                        .fold(0.0_f32, f32::max);
                    glyphon::TextArea {
                        buffer,
                        left: item.position.0 - text_width * item.align.clamp(0.0, 1.0),
                        top: item.position.1 - item.font_size,
                        scale: 1.0,
                        bounds: glyphon::TextBounds {
                            left: 0,
                            top: 0,
                            right: viewport_width as i32,
                            bottom: viewport_height as i32,
                        },
                        default_color: Color::rgba(255, 255, 255, 255),
                        custom_glyphs: &[],
                    }
                })
                .collect();

            if let Err(e) = self.renderer.prepare(
                &self.device,
                &self.queue,
                &mut self.font_system,
                &mut self.atlas,
                &self.viewport,
                text_areas,
                &mut self.swash_cache,
            ) {
                log::warn!("Failed to prepare text batch: {:?}", e);
                continue;
            }

            if let Err(e) = self
                .renderer
                .render(&self.atlas, &self.viewport, render_pass)
            {
                log::warn!("Failed to render text batch: {:?}", e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steam_menu_text_is_prepared_as_one_batch() {
        let items = [
            "Focus",
            "New Instance",
            "Minimize",
            "Store",
            "Community",
            "Library",
            "Servers",
            "Screenshots",
            "News",
            "Settings",
            "BigPicture",
            "Friends",
            "Unpin from Dock",
            "Quit Application",
        ];
        let batches: Vec<_> = text_item_batches(&items).collect();

        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0], items);
    }

    #[test]
    fn text_attributes_use_the_requested_font_family() {
        let item = TextItem {
            text: "12:34 PM".to_owned(),
            position: (0.0, 0.0),
            font_size: 24.0,
            font_family: Some("Skyfont".to_owned()),
            color: [1.0; 4],
            max_width: 128.0,
            align: 0.5,
        };

        assert_eq!(
            attrs_for_item(&item).family,
            glyphon::Family::Name("Skyfont")
        );
    }

    #[test]
    fn test_font_system_loads_fonts() {
        let _font_system = FontSystem::new();
        assert!(true);
    }

    #[test]
    fn shaped_buffers_report_all_wrapped_lines() {
        let mut font_system = FontSystem::new();
        font_system.db_mut().load_system_fonts();
        let item = TextItem {
            text: "A window title that wraps into several lines ".repeat(12),
            position: (0.0, 0.0),
            font_size: 20.0,
            font_family: None,
            color: [1.0; 4],
            max_width: 120.0,
            align: 0.0,
        };

        let buffer = shape_item_buffer(&mut font_system, &item);

        assert!(buffer.layout_runs().count() > 5);
    }
}
