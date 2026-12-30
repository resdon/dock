//! Side bar components.
//!
//! Left tray (system tray icons) and bottom system bar (clock, keyboard, network).

use std::fs;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};

use wayland_client::Proxy;

use smithay_client_toolkit::{
    compositor::CompositorState, shell::WaylandSurface, shm::slot::SlotPool,
};
use wayland_client::QueueHandle;

use crate::models::SystemBarSnapshot;
use crate::state::AppState;
use crate::types::{DockInstance, PopupSurface};

use super::draw::RenderResources;

// Tray layout constants
pub const TRAY_ICON_SIZE: i32 = 24;
const TRAY_SPACING: i32 = 8;
const TRAY_PADDING_Y: i32 = 8;
const TRAY_BOX_WIDTH: i32 = 76;
const TRAY_HEIGHT: i32 = 72;
const TRAY_GAP: i32 = 6;
pub const SYSTEM_BAR_HEIGHT: i32 = 34;
const SYSTEM_BAR_MIN_WIDTH: i32 = 360;
const SYSTEM_BAR_TIME_GLYPH_WIDTH: f32 = 10.0;
const SIDE_BOX_GAP: i32 = 8;
const LEFT_TRAY_FAILURE_RENDERER: u8 = 1;
const LEFT_TRAY_FAILURE_ADAPTER: u8 = 2;
const LEFT_TRAY_FAILURE_TEXTURE: u8 = 3;
const LEFT_TRAY_FAILURE_GPU_RENDER: u8 = 4;
const LEFT_TRAY_FAILURE_BUFFER_EXPORT: u8 = 5;
const LEFT_TRAY_FAILURE_SHM_RENDER: u8 = 6;
static LAST_LEFT_TRAY_FAILURE_STAGE: AtomicU8 = AtomicU8::new(0);

fn report_left_tray_render_failure(
    stage: u8,
    operation: &'static str,
    error: &str,
    item_count: usize,
    physical_width: i32,
    physical_height: i32,
    alternate_path_succeeded: bool,
) {
    if LAST_LEFT_TRAY_FAILURE_STAGE.swap(stage, Ordering::Relaxed) != stage {
        tracing::warn!(
            subsystem = "tray",
            operation,
            error = %error,
            item_count,
            physical_width,
            physical_height,
            alternate_path_succeeded,
            "Left tray rendering path failed"
        );
    }
}

fn tray_logical_size(item_count: usize) -> (i32, i32) {
    if item_count == 0 {
        return (TRAY_BOX_WIDTH, TRAY_HEIGHT);
    }
    let rows = item_count.div_ceil(2);
    let content_height =
        rows as i32 * TRAY_ICON_SIZE + rows.saturating_sub(1) as i32 * TRAY_SPACING;
    let height = (content_height + TRAY_PADDING_Y * 2).max(TRAY_HEIGHT);
    (TRAY_BOX_WIDTH, height)
}

fn system_bar_time_text_width(time: &str, scale: f32) -> f32 {
    time.chars().count() as f32 * SYSTEM_BAR_TIME_GLYPH_WIDTH * scale
}

pub(crate) fn tray_bottom_in_dock(app_row_height: i32) -> i32 {
    (app_row_height - TRAY_HEIGHT) / 2 + TRAY_HEIGHT
}

fn tray_icon_position(index: usize, item_count: usize) -> Option<(i32, i32)> {
    if index >= item_count || item_count == 0 {
        return None;
    }
    let (width, height) = tray_logical_size(item_count);
    let rows = item_count.div_ceil(2);
    let row = index / 2;
    let first_index_in_row = row * 2;
    let items_in_row = (item_count - first_index_in_row).min(2) as i32;
    let row_width = items_in_row * TRAY_ICON_SIZE + items_in_row.saturating_sub(1) * TRAY_SPACING;
    let column = (index % 2) as i32;
    let x = (width - row_width) / 2 + column * (TRAY_ICON_SIZE + TRAY_SPACING);
    let content_height =
        rows as i32 * TRAY_ICON_SIZE + rows.saturating_sub(1) as i32 * TRAY_SPACING;
    let top = (height - content_height) / 2;
    let y = top + row as i32 * (TRAY_ICON_SIZE + TRAY_SPACING);
    Some((x, y))
}

fn tray_bar_position(
    dock_width: i32,
    item_count: usize,
    date_time_block_enabled: bool,
    date_time_block_gap: u32,
) -> (i32, i32) {
    let (_, height) = tray_logical_size(item_count);
    let app_row_height = crate::state::dock::DOCK_HEIGHT as i32;
    let bottom = tray_bottom_in_dock(app_row_height);
    let gap = if date_time_block_enabled {
        date_time_block_gap as i32
    } else {
        SIDE_BOX_GAP
    };
    (dock_width.max(0) + gap, bottom - height)
}

fn tray_parent_commit_required(surface_created: bool, position_changed: bool) -> bool {
    surface_created || position_changed
}

fn system_bar_logical_width(dock_width: i32) -> i32 {
    dock_width.max(SYSTEM_BAR_MIN_WIDTH)
}

fn system_bar_position(dock_width: i32) -> (i32, i32) {
    let strip_width = system_bar_logical_width(dock_width);
    (
        (dock_width - strip_width) / 2,
        crate::state::dock::DOCK_HEIGHT as i32 + TRAY_GAP,
    )
}

pub(super) fn keyboard_flag_asset_code(layout: &str) -> Option<String> {
    let layout = layout.trim().to_ascii_lowercase();
    if layout.is_empty()
        || !layout.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
        })
    {
        return None;
    }

    Some(match layout.as_str() {
        "en" | "eng" => "gb-eng".to_string(),
        "uk" => "gb".to_string(),
        "sco" => "gb-sct".to_string(),
        "wel" | "cym" => "gb-wls".to_string(),
        "nir" => "gb-nir".to_string(),
        _ => layout,
    })
}

pub(super) fn keyboard_flag_texture(
    renderer: &mut wgpu_api::Renderer,
    layout: &str,
    width: u32,
    height: u32,
) -> Option<wgpu_api::TextureId> {
    let asset_code = keyboard_flag_asset_code(layout)?;
    if width == 0 || height == 0 {
        return None;
    }

    let cache_key = format!("system-bar:keyboard-flag:{asset_code}:{width}x{height}");
    if let Some(texture) = renderer.cached_texture(&cache_key) {
        return Some(texture);
    }

    let filename = format!("{asset_code}.svg");
    let mut asset_paths = vec![PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("assets/svg/systray/flags")
        .join(&filename)];
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
    {
        asset_paths.push(data_home.join("dock/svg/systray/flags").join(&filename));
    }
    asset_paths.push(PathBuf::from("/usr/share/dock/svg/systray/flags").join(&filename));
    let asset_path = asset_paths.into_iter().find(|path| path.is_file())?;
    let svg_data = fs::read(asset_path).ok()?;

    use resvg::tiny_skia::{Pixmap, Transform};
    use resvg::usvg::{Options, Tree};

    let tree = Tree::from_data(&svg_data, &Options::default()).ok()?;
    let svg_size = tree.size();
    let scale = (width as f32 / svg_size.width()).min(height as f32 / svg_size.height());
    let rendered_width = svg_size.width() * scale;
    let rendered_height = svg_size.height() * scale;
    let transform = Transform::from_scale(scale, scale).post_translate(
        (width as f32 - rendered_width) / 2.0,
        (height as f32 - rendered_height) / 2.0,
    );
    let mut pixmap = Pixmap::new(width, height)?;
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    renderer.upload_texture_from_pixels_cached(&cache_key, pixmap.data(), width, height)
}

fn ensure_surface(
    slot: &mut Option<PopupSurface>,
    parent_surface: &wayland_client::protocol::wl_surface::WlSurface,
    qh: &QueueHandle<AppState>,
    compositor: &CompositorState,
    subcompositor: Option<&wayland_client::protocol::wl_subcompositor::WlSubcompositor>,
    app_id: &'static str,
) -> bool {
    if slot.is_some() {
        return true;
    }
    let Some(sc) = subcompositor else {
        tracing::warn!("Subcompositor not available; {} rendering degraded", app_id);
        return false;
    };
    let surface = compositor.create_surface(qh);
    let subsurface = sc.get_subsurface(&surface, parent_surface, qh, ());
    subsurface.set_desync();
    *slot = Some(PopupSurface {
        subsurface,
        surface,
        current_buffer: None,
        width: 0,
        height: 0,
        current_app_id: Some(app_id.into()),
        position: (0, 0),
        cached_content: Vec::new(),
        cached_phys_width: 0,
        cached_phys_height: 0,
        input_region_key: u64::MAX,
        // FIX (v1.5.5): Initialize last_content_hash to 0 for content-hash caching.
        last_content_hash: 0,
        last_texture_generation: std::collections::HashMap::new(),
    });
    true
}

fn set_interactive_region(
    bar: &mut PopupSurface,
    visible: bool,
    compositor: &CompositorState,
    qh: &QueueHandle<AppState>,
) {
    let key = if visible { 1 } else { 0 };
    if bar.input_region_key == key {
        return;
    }
    if visible {
        bar.surface.set_input_region(None);
    } else {
        let region = compositor.wl_compositor().create_region(qh, ());
        bar.surface.set_input_region(Some(&region));
        region.destroy();
    }
    bar.input_region_key = key;
}

/// StatusNotifierItem icons in an independent rounded box between the dock and
/// date/time block. It grows vertically in two-column rows as more SNI items arrive.
pub fn draw_left_tray_bar(
    dock: &mut DockInstance,
    resources: RenderResources<'_>,
    items: &[crate::models::TrayItem],
    config: &crate::config::DockConfig,
    visible: bool,
    alpha: f32,
) {
    let RenderResources {
        qh,
        slot_pool: pool,
        compositor_state: compositor,
        subcompositor,
        mut gpu_context,
        dmabuf_state,
        dmabuf_pool,
        ..
    } = resources;
    let parent_surface = dock.surface.wl_surface().clone();
    let surface_created = dock.tray_bar.is_none();
    if !ensure_surface(
        &mut dock.tray_bar,
        &parent_surface,
        qh,
        compositor,
        subcompositor,
        "left-status-tray",
    ) {
        return;
    }
    let (logical_width, logical_height) = tray_logical_size(items.len());
    let buffer_width = logical_width.max(1) as u32;
    let (x, y) = tray_bar_position(
        dock.width as i32,
        items.len(),
        config.date_time_block_enabled,
        config.date_time_block_gap_from_dock,
    );
    let scale = dock.scale_factor.max(0.25);
    let phys_width = (buffer_width as f64 * scale).round().max(1.0) as i32;
    let phys_height = (logical_height as f64 * scale).round().max(1.0) as i32;
    let bar = match dock.tray_bar.as_mut() {
        Some(bar) => bar,
        None => {
            tracing::warn!("Tray bar not initialized");
            return;
        }
    };
    let position_changed = bar.position != (x, y);
    bar.position = (x, y);
    bar.subsurface.set_position(x, y);
    if tray_parent_commit_required(surface_created, position_changed) {
        // Subsurface attachment and position are applied by the parent commit.
        // Commit here so the initial tray surface maps even when the main dock
        // buffer is otherwise reused and does not receive another frame.
        parent_surface.commit();
    }
    bar.width = buffer_width;
    bar.height = logical_height as u32;

    let interactive = visible && alpha > 0.0 && !items.is_empty();

    let shm_content_hash = tray_shm_content_hash(phys_width, phys_height, scale, items, alpha);
    if bar.current_buffer.is_some()
        && bar.cached_phys_width == phys_width
        && bar.cached_phys_height == phys_height
        && bar.last_content_hash == shm_content_hash
        && bar.input_region_key == u64::from(interactive)
    {
        if position_changed {
            bar.surface.commit();
        }
        return;
    }

    // The tray is a small, mostly static surface. Prefer the SHM path so its
    // visibility does not depend on GPU/DMA-BUF rendering succeeding.
    let shm_error = match render_left_tray_shm(
        bar,
        LeftTrayShmFrame {
            pool,
            qh,
            compositor,
            items,
            visible,
            alpha,
            scale,
            physical_width: phys_width,
            physical_height: phys_height,
        },
    ) {
        Ok(()) => {
            LAST_LEFT_TRAY_FAILURE_STAGE.store(0, Ordering::Relaxed);
            return;
        }
        Err(error) => error,
    };

    // GPU rendering path via wgpu-api DMA-BUF
    let gpu_result = {
        let mut draw_commands: Vec<wgpu_api::DrawCommand> = Vec::with_capacity(16);
        let scale_f32 = scale as f32;
        let width = phys_width as f32;
        let height = phys_height as f32;

        // Background rounded panel
        draw_commands.push(wgpu_api::DrawCommand::Rectangle {
            rect: wgpu_api::Rect {
                x: 0.0,
                y: 0.0,
                width,
                height,
            },
            color: wgpu_api::Color {
                r: 28.0 / 255.0,
                g: 27.0 / 255.0,
                b: 33.0 / 255.0,
                a: alpha * 0.96,
            },
            radius: 7.0 * scale_f32,
            stroke: None,
            stroke_width: 0.0,
        });

        // Tray icons as textured quads
        for (index, item) in items.iter().enumerate() {
            let (logical_x, logical_y) = tray_icon_position(index, items.len()).unwrap_or((0, 0));
            let phys_x = (logical_x as f64 * scale).round() as f32;
            let phys_y = (logical_y as f64 * scale).round() as f32;
            let icon_size = (TRAY_ICON_SIZE as f64 * scale).round().max(1.0) as f32;

            if let Some(icon) = &item.icon {
                if let Some(ref mut renderer) = gpu_context {
                    let cache_key = format!("tray-icon:{}", item.key);
                    if let Some(texture_id) = renderer.upload_texture_from_pixels_cached(
                        &cache_key,
                        &icon.rgba,
                        icon.width,
                        icon.height,
                    ) {
                        draw_commands.push(wgpu_api::DrawCommand::Image {
                            dest_rect: wgpu_api::Rect {
                                x: phys_x,
                                y: phys_y,
                                width: icon_size,
                                height: icon_size,
                            },
                            texture: texture_id,
                            source_uv: wgpu_api::Rect {
                                x: 0.0,
                                y: 0.0,
                                width: 1.0,
                                height: 1.0,
                            },
                            tint: wgpu_api::Color {
                                r: 1.0,
                                g: 1.0,
                                b: 1.0,
                                a: alpha,
                            },
                        });
                    }
                }
            }
        }

        let result: Result<(), (u8, &'static str, String)> = (|| {
            let Some(renderer) = gpu_context.as_deref_mut() else {
                return Err((
                    LEFT_TRAY_FAILURE_RENDERER,
                    "renderer",
                    "GPU renderer is unavailable".to_owned(),
                ));
            };
            let (Some(adapter), Some(device)) = (renderer.adapter(), renderer.device()) else {
                return Err((
                    LEFT_TRAY_FAILURE_ADAPTER,
                    "adapter_or_device",
                    "GPU adapter or device is unavailable".to_owned(),
                ));
            };
            let (texture, export_info, slot_handle) = dmabuf_pool
                .acquire_texture(
                    adapter,
                    device,
                    qh,
                    dmabuf_state,
                    phys_width as u32,
                    phys_height as u32,
                )
                .map_err(|error| {
                    (
                        LEFT_TRAY_FAILURE_TEXTURE,
                        "dmabuf_texture_acquisition",
                        error.to_string(),
                    )
                })?;
            renderer
                .render_to_texture(
                    &texture,
                    phys_width as u32,
                    phys_height as u32,
                    1.0,
                    &draw_commands,
                )
                .map_err(|error| (LEFT_TRAY_FAILURE_GPU_RENDER, "gpu_render_to_texture", error))?;
            let wl_buffer = crate::render::dmabuf_export::create_or_reuse_buffer_from_export(
                dmabuf_pool,
                slot_handle,
                dmabuf_state,
                qh,
                &export_info,
            )
            .map_err(|error| {
                (
                    LEFT_TRAY_FAILURE_BUFFER_EXPORT,
                    "wayland_dmabuf_buffer_export",
                    error.to_string(),
                )
            })?;
            match slot_handle {
                Some((key, index)) => dmabuf_pool.set_buffer_id(key, index, wl_buffer.id()),
                None => dmabuf_pool.set_fallback_buffer_id(
                    wl_buffer.id(),
                    (phys_width as u64) * (phys_height as u64) * 4,
                ),
            }
            let scale_i32 = scale.round().max(1.0) as i32;
            bar.surface.set_buffer_scale(scale_i32);
            bar.surface.attach(Some(&wl_buffer), 0, 0);
            bar.surface.damage_buffer(0, 0, phys_width, phys_height);
            set_interactive_region(bar, interactive, compositor, qh);
            bar.surface.commit();
            bar.current_buffer = None;
            Ok(())
        })();
        result
    };

    match gpu_result {
        Ok(()) => {
            bar.current_buffer = None;
            bar.cached_content.clear();
            bar.cached_phys_width = phys_width;
            bar.cached_phys_height = phys_height;
            bar.last_content_hash = 0;
            report_left_tray_render_failure(
                LEFT_TRAY_FAILURE_SHM_RENDER,
                "shm_primary_render",
                &shm_error,
                items.len(),
                phys_width,
                phys_height,
                true,
            );
        }
        Err((_stage, operation, error)) => {
            let combined_error =
                format!("SHM primary render failed: {shm_error}; GPU {operation} failed: {error}");
            report_left_tray_render_failure(
                LEFT_TRAY_FAILURE_SHM_RENDER,
                "shm_and_gpu_render",
                &combined_error,
                items.len(),
                phys_width,
                phys_height,
                false,
            )
        }
    }
}

struct LeftTrayShmFrame<'a> {
    pool: &'a mut SlotPool,
    qh: &'a QueueHandle<AppState>,
    compositor: &'a CompositorState,
    items: &'a [crate::models::TrayItem],
    visible: bool,
    alpha: f32,
    scale: f64,
    physical_width: i32,
    physical_height: i32,
}

fn render_left_tray_shm(bar: &mut PopupSurface, frame: LeftTrayShmFrame<'_>) -> Result<(), String> {
    let LeftTrayShmFrame {
        pool,
        qh,
        compositor,
        items,
        visible,
        alpha,
        scale,
        physical_width,
        physical_height,
    } = frame;
    let width = usize::try_from(physical_width).map_err(|error| error.to_string())?;
    let height = usize::try_from(physical_height).map_err(|error| error.to_string())?;
    let pixel_len = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| "tray SHM frame dimensions overflowed".to_owned())?;
    let content_hash = tray_shm_content_hash(physical_width, physical_height, scale, items, alpha);

    if bar.current_buffer.is_some()
        && bar.cached_phys_width == physical_width
        && bar.cached_phys_height == physical_height
        && bar.last_content_hash == content_hash
        && bar.input_region_key == u64::from(visible && alpha > 0.0 && !items.is_empty())
    {
        return Ok(());
    }

    bar.cached_content.resize(pixel_len, 0);
    bar.cached_content.fill(0);
    render_tray_shm_pixels(&mut bar.cached_content, width, height, scale, items, alpha);

    let stride = physical_width
        .checked_mul(4)
        .ok_or_else(|| "tray SHM frame stride overflowed".to_owned())?;
    let (buffer, canvas) = pool
        .create_buffer(
            physical_width,
            physical_height,
            stride,
            wayland_client::protocol::wl_shm::Format::Argb8888,
        )
        .map_err(|error| error.to_string())?;
    if canvas.len() < bar.cached_content.len() {
        return Err("tray SHM buffer canvas is smaller than the rendered frame".to_owned());
    }
    canvas[..bar.cached_content.len()].copy_from_slice(&bar.cached_content);

    bar.surface.set_buffer_scale(scale.round().max(1.0) as i32);
    buffer
        .attach_to(&bar.surface)
        .map_err(|error| error.to_string())?;
    bar.surface
        .damage_buffer(0, 0, physical_width, physical_height);
    set_interactive_region(
        bar,
        visible && alpha > 0.0 && !items.is_empty(),
        compositor,
        qh,
    );
    bar.surface.commit();
    bar.cached_phys_width = physical_width;
    bar.cached_phys_height = physical_height;
    bar.last_content_hash = content_hash;
    bar.current_buffer = Some(buffer);
    Ok(())
}

fn tray_shm_content_hash(
    physical_width: i32,
    physical_height: i32,
    scale: f64,
    items: &[crate::models::TrayItem],
    alpha: f32,
) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    physical_width.hash(&mut hasher);
    physical_height.hash(&mut hasher);
    scale.to_bits().hash(&mut hasher);
    alpha.to_bits().hash(&mut hasher);
    items.len().hash(&mut hasher);
    for item in items {
        if let Some(icon) = &item.icon {
            1u8.hash(&mut hasher);
            icon.width.hash(&mut hasher);
            icon.height.hash(&mut hasher);
            icon.rgba.hash(&mut hasher);
        } else {
            0u8.hash(&mut hasher);
        }
    }
    hasher.finish()
}

fn render_tray_shm_pixels(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    scale: f64,
    items: &[crate::models::TrayItem],
    alpha: f32,
) {
    let Some(required_len) = width.checked_mul(height).and_then(|n| n.checked_mul(4)) else {
        return;
    };
    if width == 0 || height == 0 || pixels.len() < required_len {
        return;
    }

    let radius = (7.0 * scale.max(0.25)) as f32;
    let corner_alpha = (alpha.clamp(0.0, 1.0) * 0.96 * 255.0).round() as u8;
    for y in 0..height {
        for x in 0..width {
            let nearest_x = (x as f32 + 0.5).clamp(radius, width as f32 - radius);
            let nearest_y = (y as f32 + 0.5).clamp(radius, height as f32 - radius);
            let dx = x as f32 + 0.5 - nearest_x;
            let dy = y as f32 + 0.5 - nearest_y;
            if dx * dx + dy * dy <= radius * radius {
                let offset = (y * width + x) * 4;
                pixels[offset..offset + 4].copy_from_slice(&[
                    premultiply(33, corner_alpha),
                    premultiply(27, corner_alpha),
                    premultiply(28, corner_alpha),
                    corner_alpha,
                ]);
            }
        }
    }

    for (index, item) in items.iter().enumerate() {
        let Some(icon) = item.icon.as_ref() else {
            continue;
        };
        let Some(source_len) = (icon.width as usize)
            .checked_mul(icon.height as usize)
            .and_then(|n| n.checked_mul(4))
        else {
            continue;
        };
        if icon.width == 0 || icon.height == 0 || icon.rgba.len() < source_len {
            continue;
        }
        let Some((logical_x, logical_y)) = tray_icon_position(index, items.len()) else {
            continue;
        };
        let icon_size = (TRAY_ICON_SIZE as f64 * scale).round().max(1.0) as usize;
        let dest_x = (logical_x as f64 * scale).round() as usize;
        let dest_y = (logical_y as f64 * scale).round() as usize;
        for y in 0..icon_size {
            let target_y = dest_y + y;
            if target_y >= height {
                break;
            }
            let source_y = y * icon.height as usize / icon_size;
            for x in 0..icon_size {
                let target_x = dest_x + x;
                if target_x >= width {
                    break;
                }
                let source_x = x * icon.width as usize / icon_size;
                let source = (source_y * icon.width as usize + source_x) * 4;
                let target = (target_y * width + target_x) * 4;
                blend_rgba_over_bgra(
                    &mut pixels[target..target + 4],
                    &icon.rgba[source..source + 4],
                    alpha,
                );
            }
        }
    }
}

fn premultiply(channel: u8, alpha: u8) -> u8 {
    ((channel as u16 * alpha as u16 + 127) / 255) as u8
}

fn blend_rgba_over_bgra(destination: &mut [u8], source: &[u8], opacity: f32) {
    let source_alpha = source[3] as f32 / 255.0 * opacity.clamp(0.0, 1.0);
    let inverse_alpha = 1.0 - source_alpha;
    let destination_alpha = destination[3] as f32 / 255.0;
    let output_alpha = source_alpha + destination_alpha * inverse_alpha;
    for (destination_channel, source_channel) in [2, 1, 0].into_iter().enumerate() {
        let output = source[source_channel] as f32 / 255.0 * source_alpha
            + destination[destination_channel] as f32 / 255.0 * inverse_alpha;
        destination[destination_channel] = (output.clamp(0.0, 1.0) * 255.0).round() as u8;
    }
    destination[3] = (output_alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
}

/// Keyboard layout, network rates and clock in a passive, always-opaque strip
/// directly under the dock row. It deliberately does not follow the dock fade;
/// its empty input region lets pointer input pass through to the desktop.
pub fn draw_bottom_system_bar(
    dock: &mut DockInstance,
    resources: RenderResources<'_>,
    snapshot: &SystemBarSnapshot,
    visible: bool,
    alpha: f32,
) {
    let RenderResources {
        qh,
        compositor_state: compositor,
        subcompositor,
        mut gpu_context,
        dmabuf_state,
        dmabuf_pool,
        ..
    } = resources;
    let parent_surface = dock.surface.wl_surface().clone();
    if !ensure_surface(
        &mut dock.system_status_bar,
        &parent_surface,
        qh,
        compositor,
        subcompositor,
        "bottom-system-status",
    ) {
        return;
    }
    let scale = dock.scale_factor.max(0.25);
    let logical_width = system_bar_logical_width(dock.width as i32).max(1) as u32;
    let phys_width = (logical_width as f64 * scale).round().max(1.0) as i32;
    let phys_height = (SYSTEM_BAR_HEIGHT as f64 * scale).round().max(1.0) as i32;
    let expected = phys_width as usize * phys_height as usize * 4;
    let (x, y) = system_bar_position(dock.width as i32);

    let bar = match dock.system_status_bar.as_mut() {
        Some(bar) => bar,
        None => {
            tracing::warn!("System status bar not initialized");
            return;
        }
    };
    bar.position = (x, y);
    bar.subsurface.set_position(x, y);
    bar.width = logical_width;
    bar.height = SYSTEM_BAR_HEIGHT as u32;
    bar.cached_content.resize(expected, 0);
    bar.cached_content.fill(0);
    bar.cached_phys_width = phys_width;
    bar.cached_phys_height = phys_height;

    // GPU rendering path via wgpu-api DMA-BUF
    let gpu_success = if !visible {
        false
    } else {
        let mut draw_commands: Vec<wgpu_api::DrawCommand> = Vec::with_capacity(16);
        let scale_f32 = scale as f32;
        let width = phys_width as f32;
        let height = phys_height as f32;

        // Background panel
        draw_commands.push(wgpu_api::DrawCommand::Rectangle {
            rect: wgpu_api::Rect {
                x: 0.0,
                y: 0.0,
                width,
                height,
            },
            color: wgpu_api::Color {
                r: 28.0 / 255.0,
                g: 27.0 / 255.0,
                b: 33.0 / 255.0,
                a: alpha * 0.92,
            },
            radius: 10.0 * scale_f32,
            stroke: None,
            stroke_width: 0.0,
        });

        // Keyboard layout badge
        let keyboard = if snapshot.keyboard_layout.is_empty() {
            "--"
        } else {
            &snapshot.keyboard_layout
        };
        let badge_x = 8.0 * scale_f32;
        let badge_y = (SYSTEM_BAR_HEIGHT as f32 - 20.0) / 2.0 * scale_f32;
        let badge_w = 34.0 * scale_f32;
        let badge_h = 20.0 * scale_f32;
        draw_commands.push(wgpu_api::DrawCommand::Rectangle {
            rect: wgpu_api::Rect {
                x: badge_x,
                y: badge_y,
                width: badge_w,
                height: badge_h,
            },
            color: wgpu_api::Color {
                r: 48.0 / 255.0,
                g: 46.0 / 255.0,
                b: 55.0 / 255.0,
                a: alpha,
            },
            radius: 4.0 * scale_f32,
            stroke: None,
            stroke_width: 0.0,
        });
        let baseline = (SYSTEM_BAR_HEIGHT as f32 / 2.0 + 4.0) * scale_f32;
        let flag_width = (badge_w - 6.0 * scale_f32).ceil().max(1.0) as u32;
        let flag_height = (badge_h - 4.0 * scale_f32).ceil().max(1.0) as u32;
        let flag_texture = gpu_context.as_deref_mut().and_then(|renderer| {
            keyboard_flag_texture(renderer, keyboard, flag_width, flag_height)
        });
        if let Some(texture) = flag_texture {
            let flag_width = flag_width as f32;
            let flag_height = flag_height as f32;
            draw_commands.push(wgpu_api::DrawCommand::Image {
                dest_rect: wgpu_api::Rect {
                    x: badge_x + (badge_w - flag_width) / 2.0,
                    y: badge_y + (badge_h - flag_height) / 2.0,
                    width: flag_width,
                    height: flag_height,
                },
                texture,
                source_uv: wgpu_api::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                },
                tint: wgpu_api::Color::rgba(1.0, 1.0, 1.0, alpha),
            });
        } else {
            let keyboard_text_x =
                badge_x + (badge_w - keyboard.len() as f32 * 6.0 * scale_f32) / 2.0;
            draw_commands.push(wgpu_api::DrawCommand::Text {
                position: wgpu_api::Point::new(keyboard_text_x, baseline),
                content: keyboard.to_string(),
                font_size: 11.0 * scale_f32,
                color: wgpu_api::Color {
                    r: 250.0 / 255.0,
                    g: 204.0 / 255.0,
                    b: 21.0 / 255.0,
                    a: alpha,
                },
                align: 0.0,
            });
        }

        // Network download text
        let download = if snapshot.download_rate.is_empty() {
            "0 B/s"
        } else {
            &snapshot.download_rate
        };
        let network_x = 58.0 * scale_f32;
        draw_commands.push(wgpu_api::DrawCommand::Text {
            position: wgpu_api::Point::new(network_x + 12.0 * scale_f32, baseline),
            content: download.to_string(),
            font_size: 11.0 * scale_f32,
            color: wgpu_api::Color {
                r: 224.0 / 255.0,
                g: 219.0 / 255.0,
                b: 201.0 / 255.0,
                a: alpha,
            },
            align: 0.0,
        });

        // Network upload text
        let upload = if snapshot.upload_rate.is_empty() {
            "0 B/s"
        } else {
            &snapshot.upload_rate
        };
        let upload_x = (58.0 + 76.0) * scale_f32;
        draw_commands.push(wgpu_api::DrawCommand::Text {
            position: wgpu_api::Point::new(upload_x + 12.0 * scale_f32, baseline),
            content: upload.to_string(),
            font_size: 11.0 * scale_f32,
            color: wgpu_api::Color {
                r: 224.0 / 255.0,
                g: 219.0 / 255.0,
                b: 201.0 / 255.0,
                a: alpha,
            },
            align: 0.0,
        });

        // Date and time text (right-aligned)
        let date = if snapshot.date.is_empty() {
            "--"
        } else {
            &snapshot.date
        };
        let time = if snapshot.time.is_empty() {
            "--:--"
        } else {
            &snapshot.time
        };
        let right_margin = 12.0 * scale_f32;
        let pair_gap = 8.0 * scale_f32;
        let time_est_width = system_bar_time_text_width(time, scale_f32);
        let date_est_width = date.len() as f32 * 7.0 * scale_f32;
        let time_x = width - right_margin - time_est_width;
        let date_x = time_x - pair_gap - date_est_width;

        // Date/time background panel
        let panel_x = (date_x - 7.0 * scale_f32).max(0.0);
        let panel_w = width - panel_x - right_margin;
        let panel_y = (SYSTEM_BAR_HEIGHT as f32 / 2.0 - 13.0) * scale_f32;
        let panel_h = 26.0 * scale_f32;
        draw_commands.push(wgpu_api::DrawCommand::Rectangle {
            rect: wgpu_api::Rect {
                x: panel_x,
                y: panel_y,
                width: panel_w,
                height: panel_h,
            },
            color: wgpu_api::Color {
                r: 250.0 / 255.0,
                g: 204.0 / 255.0,
                b: 21.0 / 255.0,
                a: alpha,
            },
            radius: 7.0 * scale_f32,
            stroke: None,
            stroke_width: 0.0,
        });

        // Date text
        draw_commands.push(wgpu_api::DrawCommand::Text {
            position: wgpu_api::Point::new(date_x, baseline),
            content: date.to_string(),
            font_size: 12.0 * scale_f32,
            color: wgpu_api::Color {
                r: 77.0 / 255.0,
                g: 57.0 / 255.0,
                b: 17.0 / 255.0,
                a: alpha,
            },
            align: 0.0,
        });

        // Time text
        draw_commands.push(wgpu_api::DrawCommand::Text {
            position: wgpu_api::Point::new(time_x, baseline),
            content: time.to_string(),
            font_size: 14.0 * scale_f32,
            color: wgpu_api::Color {
                r: 34.0 / 255.0,
                g: 30.0 / 255.0,
                b: 24.0 / 255.0,
                a: alpha,
            },
            align: 0.0,
        });

        // FIX (v1.5.5): Use pooled DMABUF texture
        if let Some(ref mut renderer) = gpu_context {
            if let (Some(adapter), Some(device)) = (renderer.adapter(), renderer.device()) {
                match dmabuf_pool.acquire_texture(
                    adapter,
                    device,
                    qh,
                    dmabuf_state,
                    phys_width as u32,
                    phys_height as u32,
                ) {
                    Ok((texture, export_info, slot_handle)) => {
                        if renderer
                            .render_to_texture(
                                &texture,
                                phys_width as u32,
                                phys_height as u32,
                                1.0,
                                &draw_commands,
                            )
                            .is_err()
                        {
                            false
                        } else {
                            match crate::render::dmabuf_export::create_or_reuse_buffer_from_export(
                                dmabuf_pool,
                                slot_handle,
                                dmabuf_state,
                                qh,
                                &export_info,
                            ) {
                                Ok(wl_buffer) => {
                                    match slot_handle {
                                        Some((k, idx)) => {
                                            dmabuf_pool.set_buffer_id(k, idx, wl_buffer.id())
                                        }
                                        None => dmabuf_pool.set_fallback_buffer_id(
                                            wl_buffer.id(),
                                            (phys_width as u64) * (phys_height as u64) * 4,
                                        ),
                                    }
                                    let scale_i32 = scale.round().max(1.0) as i32;
                                    bar.surface.set_buffer_scale(scale_i32);
                                    bar.surface.attach(Some(&wl_buffer), 0, 0);
                                    bar.surface.damage_buffer(0, 0, phys_width, phys_height);
                                    set_interactive_region(bar, false, compositor, qh);
                                    bar.surface.commit();
                                    bar.current_buffer = None;
                                    true
                                }
                                Err(_) => false,
                            }
                        }
                    }
                    Err(_) => false,
                }
            } else {
                false
            }
        } else {
            false
        }
    };

    // GPU-only: no CPU fallback
    if !gpu_success {
        tracing::warn!("GPU rendering failed for bottom system bar; skipping frame");
    }
}

#[cfg(test)]
mod tests {
    use super::{
        keyboard_flag_asset_code, render_tray_shm_pixels, system_bar_time_text_width,
        tray_bar_position, tray_icon_position, tray_logical_size, tray_parent_commit_required,
    };
    use crate::models::{TrayIcon, TrayItem, TrayStatus};

    fn tray_item_with_icon(rgba: Vec<u8>, width: u32, height: u32) -> TrayItem {
        TrayItem {
            key: "test-item".into(),
            service_name: "test.service".into(),
            object_path: "/test".into(),
            interface_name: "org.freedesktop.StatusNotifierItem".into(),
            id: "test-item".into(),
            title: "Test item".into(),
            category: "ApplicationStatus".into(),
            status: TrayStatus::Active,
            icon_name: String::new(),
            icon_theme_path: None,
            icon: Some(TrayIcon {
                rgba,
                width,
                height,
            }),
            tooltip: String::new(),
            item_is_menu: false,
            menu_path: None,
        }
    }

    #[test]
    fn empty_left_tray_keeps_visible_box_geometry() {
        assert_eq!(tray_logical_size(0), (76, 72));
        assert_eq!(tray_logical_size(1), (76, 72));
    }

    #[test]
    fn system_bar_clock_reserves_space_for_the_meridiem() {
        assert_eq!(system_bar_time_text_width("05:38 AM", 1.0), 80.0);
        assert_eq!(system_bar_time_text_width("05:38 PM", 2.0), 160.0);
    }

    #[test]
    fn tray_keeps_the_near_dock_position_when_date_time_is_disabled() {
        assert_eq!(tray_bar_position(420, 0, false, 4).0, 428);
    }

    #[test]
    fn tray_surface_creation_and_movement_commit_parent_state() {
        assert!(tray_parent_commit_required(true, false));
        assert!(tray_parent_commit_required(false, true));
        assert!(!tray_parent_commit_required(false, false));
    }

    #[test]
    fn empty_tray_shm_frame_still_draws_panel() {
        let mut pixels = vec![0; 76 * 72 * 4];

        render_tray_shm_pixels(&mut pixels, 76, 72, 1.0, &[], 1.0);

        let panel = (10 * 76 + 10) * 4;
        assert_eq!(&pixels[panel..panel + 4], &[32, 26, 27, 245]);
    }

    #[test]
    fn tray_shm_render_draws_panel_and_rgba_icon_as_premultiplied_bgra() {
        let items = [tray_item_with_icon(vec![255, 0, 0, 255], 1, 1)];
        let mut pixels = vec![0; 76 * 72 * 4];

        render_tray_shm_pixels(&mut pixels, 76, 72, 1.0, &items, 1.0);

        let panel = (10 * 76 + 10) * 4;
        assert_eq!(&pixels[panel..panel + 4], &[32, 26, 27, 245]);
        let (icon_x, icon_y) = tray_icon_position(0, 1).unwrap();
        let icon = (icon_y as usize * 76 + icon_x as usize) * 4;
        assert_eq!(&pixels[icon..icon + 4], &[0, 0, 255, 255]);
    }

    #[test]
    fn tray_shm_render_skips_malformed_icon_data_without_losing_panel() {
        let items = [tray_item_with_icon(vec![255, 0, 0], 2, 2)];
        let mut pixels = vec![0; 76 * 72 * 4];

        render_tray_shm_pixels(&mut pixels, 76, 72, 1.0, &items, 1.0);

        let (icon_x, icon_y) = tray_icon_position(0, 1).unwrap();
        let icon = (icon_y as usize * 76 + icon_x as usize) * 4;
        assert_eq!(&pixels[icon..icon + 4], &[32, 26, 27, 245]);
    }

    #[test]
    fn keyboard_layouts_resolve_to_matching_flag_assets() {
        assert_eq!(keyboard_flag_asset_code("US").as_deref(), Some("us"));
        assert_eq!(keyboard_flag_asset_code("gb").as_deref(), Some("gb"));
        assert_eq!(keyboard_flag_asset_code("ENG").as_deref(), Some("gb-eng"));
        assert_eq!(keyboard_flag_asset_code("EN").as_deref(), Some("gb-eng"));
        assert_eq!(keyboard_flag_asset_code("RU").as_deref(), Some("ru"));
        assert_eq!(keyboard_flag_asset_code("uk").as_deref(), Some("gb"));
    }

    #[test]
    fn keyboard_layout_flag_mapping_rejects_path_components() {
        assert_eq!(keyboard_flag_asset_code("../../us"), None);
        assert_eq!(keyboard_flag_asset_code(""), None);
    }
}
