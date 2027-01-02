//! Dock app component.
//!
//! High-level dock component that coordinates icon layout and state.

use std::collections::HashMap;
use std::sync::Arc;

use crate::types::{DockInstance, DockState, PinItem};
use crate::Rect;
use smithay_client_toolkit::shell::WaylandSurface;

use super::draw::{DrawFrameData, RenderResources};

use crate::models::BadgeUpdate;

static GPU_BOUNCE_ANIMATIONS: std::sync::OnceLock<parking_lot::Mutex<HashMap<String, u32>>> =
    std::sync::OnceLock::new();
static GPU_CLICK_ANIMATIONS: std::sync::OnceLock<parking_lot::Mutex<HashMap<String, u32>>> =
    std::sync::OnceLock::new();
static GPU_MINIMIZE_ANIMATIONS: std::sync::OnceLock<parking_lot::Mutex<HashMap<String, u32>>> =
    std::sync::OnceLock::new();

pub fn has_active_gpu_animation() -> bool {
    GPU_BOUNCE_ANIMATIONS
        .get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
        .lock()
        .values()
        .any(|count| *count > 0)
        || GPU_CLICK_ANIMATIONS
            .get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
            .lock()
            .values()
            .any(|count| *count > 0)
        || GPU_MINIMIZE_ANIMATIONS
            .get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
            .lock()
            .values()
            .any(|count| *count > 0)
}

/// Decrement GPU animation counters by one frame and remove expired entries.
/// Call this each loop iteration so counters decay even when the GPU render
/// path is skipped by the frame scheduler. Without this, has_active_gpu_animation()
/// returns true forever, keeping animations_active true and preventing idle sleep.
/// **FIX (v1.5.5)**: Added to prevent ~1200 FPS spinning caused by stale GPU animation counters.
pub fn tick_gpu_animations() {
    if let Some(anims) = GPU_BOUNCE_ANIMATIONS.get() {
        anims.lock().retain(|_, c| {
            *c > 0 && {
                *c = c.saturating_sub(1);
                *c > 0
            }
        });
    }
    if let Some(anims) = GPU_CLICK_ANIMATIONS.get() {
        anims.lock().retain(|_, c| {
            *c > 0 && {
                *c = c.saturating_sub(1);
                *c > 0
            }
        });
    }
    if let Some(anims) = GPU_MINIMIZE_ANIMATIONS.get() {
        anims.lock().retain(|_, c| {
            *c > 0 && {
                *c = c.saturating_sub(1);
                *c > 0
            }
        });
    }
}

/// Per-frame application and interaction state needed to render the main dock row.
pub struct MainDockRenderState<'a> {
    /// Whether a manual override has hidden the dock.
    pub manually_hidden: bool,
    /// Opacity shared with the dock's side surfaces during auto-hide animation.
    pub visibility_alpha: f32,
    /// Decoded icon pixels, keyed by application identity.
    pub icon_cache: &'a HashMap<String, (Arc<[u8]>, u32)>,
    /// Badges currently associated with pinned applications.
    pub badges: &'a HashMap<String, BadgeUpdate>,
    /// Whether an icon drag is currently active.
    pub is_dragging: bool,
    /// Application identity currently being dragged, if any.
    pub dragged_app_id: Option<&'a String>,
    /// Current pointer and interaction state.
    pub interaction: &'a crate::types::InteractionState,
    /// Whether an animation requires a frame update.
    pub is_animating: bool,
    /// Integer output scale used for pixel-aligned drawing.
    pub scale_int: i32,
    /// Pending bounce animation target.
    pub bounce_app_id: Option<String>,
    /// Pending click animation target.
    pub click_app_id: Option<String>,
    /// Pending minimize animation target.
    pub minimize_app_id: Option<String>,
}

pub fn draw_main_dock(
    dock: &mut DockInstance,
    frame: &DrawFrameData<'_>,
    state: MainDockRenderState<'_>,
    resources: RenderResources<'_>,
) {
    let RenderResources {
        qh,
        gpu_context,
        dmabuf_state,
        dmabuf_pool,
        ..
    } = resources;
    let MainDockRenderState {
        manually_hidden,
        visibility_alpha,
        icon_cache,
        badges,
        is_dragging,
        dragged_app_id,
        interaction,
        is_animating,
        scale_int,
        bounce_app_id,
        click_app_id,
        minimize_app_id,
    } = state;
    let config = frame.config;
    let _cpu_scope =
        crate::services::cpu_profiler::scope(crate::services::cpu_profiler::Phase::MainDockDraw);
    let dock_scale = dock.scale_factor;
    let phys_width = frame.phys_width;
    let phys_height = frame.phys_height;
    let vertical = super::dock_layout::is_vertical(&config.anchor);
    let layout_width = if vertical { phys_height } else { phys_width };
    let layout_height = if vertical { phys_width } else { phys_height };

    // Build PinItem list from frame data
    let pins: Vec<PinItem> = frame
        .apps_in_dock
        .iter()
        .enumerate()
        .map(|(i, app_id)| {
            let icon_base_size = (frame.box_size as f64 * dock_scale).round() as usize;
            let icon_spacing = (frame.spacing as f64 * dock_scale).round() as usize;
            let total_icons = frame.apps_in_dock.len();
            let total_icons_width =
                total_icons * icon_base_size + (total_icons.saturating_sub(1)) * icon_spacing;
            let start_x_offset = (layout_width as usize).saturating_sub(total_icons_width) / 2;
            let x = start_x_offset + i * (icon_base_size + icon_spacing);
            let y = (layout_height as usize).saturating_sub(icon_base_size) / 2;
            let mut running_count = 0;
            let mut is_activated = false;
            if let Some(window_ids) = frame.running_by_app.get(app_id) {
                for id in window_ids {
                    if let Some(window) = frame
                        .windows
                        .get(&crate::models::system::WindowId(id.clone()))
                    {
                        if window.output_ids.is_empty()
                            || window
                                .output_ids
                                .iter()
                                .any(|output| &output.0 == frame.dock_output)
                        {
                            running_count += 1;
                            is_activated |= window.focused;
                        }
                    }
                }
            }
            let is_running = running_count > 0;

            PinItem {
                app_id: app_id.clone(),
                x: x as i32,
                y: y as i32,
                size: icon_base_size,
                scale_factor: dock_scale as f32,
                is_running,
                is_activated,
                running_count,
                badge_count: None,
            }
        })
        .collect();

    // Animations disabled — always fully visible
    let dock_state = DockState {
        pins,
        hovered_index: interaction.hovered_icon,
        current_visibility_alpha: 1.0,
        panel_rect: Rect {
            x: 0.0,
            y: 0.0,
            width: layout_width as f64,
            height: layout_height as f64,
        },
        fade: crate::graphics::fade::FadeAnimation::new(1.0, 1.0, 0.0),
    };

    dock.dock_state = Some(dock_state.clone());

    // Render the dock through wgpu-api and present via DMA-BUF zero-copy sharing
    // with the Wayland compositor.
    use wayland_client::Proxy;

    // Build draw commands from dock state for GPU rendering:
    // - Background: full dock rectangle with configurable color/border
    // - Icons: 48px base size, y=6px, 12px left padding, 8px spacing between items
    // - Running dashes: 32px span centered under each icon, y=58px, 2px height
    // - Hover highlight: dashed colored outline behind the hovered icon
    // Pre-allocate capacity for the fixed outline segments and per-icon content.
    let mut draw_commands: Vec<wgpu_api::DrawCommand> =
        Vec::with_capacity(dock_state.pins.len() * 6 + 33);

    // GPU rendering: upload icon textures, build draw commands, and render
    let gpu_rendered = if let Some(gpu_renderer) = gpu_context {
        // Trigger GPU animations
        if let Some(app_id) = bounce_app_id.as_ref() {
            if config.bounce_animation {
                let total_frames = (config.bounce_animation_duration * 60.0) as u32;
                let mut anims = GPU_BOUNCE_ANIMATIONS
                    .get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
                    .lock();
                anims.insert(app_id.clone(), total_frames);
            }
        }
        if let Some(app_id) = click_app_id.as_ref() {
            let total_frames = ((config.click_animation_up_duration
                + config.click_animation_down_duration)
                * 60.0) as u32;
            let mut anims = GPU_CLICK_ANIMATIONS
                .get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
                .lock();
            anims.insert(app_id.clone(), total_frames);
        }
        if let Some(app_id) = minimize_app_id.as_ref() {
            let total_frames = (config.minimize_animation_duration * 60.0) as u32;
            let mut anims = GPU_MINIMIZE_ANIMATIONS
                .get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
                .lock();
            anims.insert(app_id.clone(), total_frames);
        }

        // Upload icon textures from cache
        let mut icon_textures: HashMap<String, wgpu_api::TextureId> =
            HashMap::with_capacity(dock_state.pins.len());
        for pin in &dock_state.pins {
            if let Some((pixels, size)) = icon_cache.get(&pin.app_id) {
                let icon_size = *size;
                tracing::trace!(
                    "GPU upload {}: {}x{} pixels",
                    pin.app_id,
                    icon_size,
                    icon_size
                );
                let cache_key = format!("dock-icon:{}:{}x{}", pin.app_id, icon_size, icon_size);
                if let Some(texture_id) = gpu_renderer
                    .upload_texture_from_pixels_cached(&cache_key, pixels, icon_size, icon_size)
                {
                    icon_textures.insert(pin.app_id.clone(), texture_id);
                    tracing::trace!("  -> TextureId {}", texture_id.as_u64());
                } else {
                    tracing::warn!("  -> FAILED to upload texture for {}", pin.app_id);
                }
            } else {
                tracing::trace!("GPU cache miss for {}", pin.app_id);
            }
        }
        tracing::trace!(
            "GPU: {} textures uploaded, {} draw commands",
            icon_textures.len(),
            draw_commands.len()
        );

        // Scale factor to convert logical pixels to physical pixels.
        // The GPU render target is phys_width x phys_height (physical pixels),
        // so all layout coordinates must be scaled accordingly.
        let scale = dock_scale as f32;

        // Layout constants use logical pixels and are scaled to physical pixels
        // for GPU rendering.
        let icon_size = frame.box_size as f32;
        let icon_scale = icon_size / 48.0;
        let icon_size_px = icon_size * scale;
        let item_spacing = frame.spacing as f32 * scale;
        let icon_y = (frame.dock_height as f32 - icon_size) * 0.5 * scale;
        let padding_x = frame.spacing as f32 * 1.5 * scale;
        let dash_height: f32 = 2.0 * scale;
        let dash_y = running_indicator_virtual_y(
            &config.anchor,
            frame.dock_height as f32 * scale,
            dash_height,
        );
        let dash_span = icon_size * (2.0 / 3.0);
        let dash_base_x_offset = (icon_size - dash_span) * 0.5 * scale;
        let dash_gap = 3.0 * icon_scale * scale;
        let dash_configs: [(usize, f32, f32); 5] = std::array::from_fn(|index| {
            let count = index + 1;
            let gap = if count == 1 { 0.0 } else { dash_gap };
            (
                count,
                (dash_span * scale - (count - 1) as f32 * gap) / count as f32,
                gap,
            )
        });

        // Parse colors from config
        let bg_color = crate::config::DockConfig::parse_hex_color(&config.background_color);
        let border_color = crate::config::DockConfig::parse_hex_color(&config.border_color);
        let hover_color = crate::config::DockConfig::parse_hex_color(&config.hover_color);
        let focused_dash_color =
            crate::config::DockConfig::parse_hex_color(&config.dash_focused_color);
        let inactive_dash_color =
            crate::config::DockConfig::parse_hex_color(&config.dash_inactive_color);

        // Dock background: full rectangle with configurable color and alpha
        let bg_alpha = config.background_alpha; // 0.0-1.0 range
        draw_commands.push(wgpu_api::DrawCommand::Rectangle {
            rect: wgpu_api::Rect {
                x: 0.0,
                y: 0.0,
                width: layout_width as f32,
                height: layout_height as f32,
            },
            color: wgpu_api::Color {
                r: bg_color.0 as f32 / 255.0,
                g: bg_color.1 as f32 / 255.0,
                b: bg_color.2 as f32 / 255.0,
                a: bg_alpha,
            },
            radius: config.border_radius as f32 * scale,
            stroke: if config.border_alpha > 0.0 {
                Some(wgpu_api::Color {
                    r: border_color.0 as f32 / 255.0,
                    g: border_color.1 as f32 / 255.0,
                    b: border_color.2 as f32 / 255.0,
                    a: config.border_alpha,
                })
            } else {
                None
            },
            stroke_width: if config.border_alpha > 0.0 {
                1.0 * scale
            } else {
                0.0
            },
        });

        // Calculate the drag target slot index for the sliding animation.
        let item_slot_width = (frame.box_size as f32 + frame.spacing as f32) * scale;
        let padding_logical = frame.spacing as f32 * 1.5; // 12px logical padding
        let (gpu_drag_source_idx, gpu_drag_target_slot) = if is_dragging {
            if let Some(app_id) = dragged_app_id {
                let source_idx = dock_state.pins.iter().position(|p| p.app_id == *app_id);
                if let Some(si) = source_idx {
                    let cursor_x = interaction.pointer_position.x as f32 / scale; // convert to logical
                    let slot_x = cursor_x - padding_logical;
                    let target_slot =
                        (slot_x / (frame.box_size as f32 + frame.spacing as f32)).round() as i32;
                    let clamped = target_slot.max(0).min(dock_state.pins.len() as i32);
                    (si as i32, clamped)
                } else {
                    (-1, -1)
                }
            } else {
                (-1, -1)
            }
        } else {
            (-1, -1)
        };

        // Draw icons and running indicators using the dock's configured layout.
        for (i, pin) in dock_state.pins.iter().enumerate() {
            // FIX (v1.5.5): Skip the dragged icon — it will be drawn at the cursor
            // position below. Before this fix, the icon was rendered at both its
            // original dock slot and at the cursor position, creating a duplicate.
            // The dragged icon is rendered separately at the cursor position.
            if is_dragging && dragged_app_id.is_some_and(|id| *id == pin.app_id) {
                continue;
            }

            // Calculate horizontal offset for sliding animation during drag
            let offset_x = if is_dragging && gpu_drag_source_idx >= 0 {
                let idx = i as i32;
                if gpu_drag_target_slot > gpu_drag_source_idx {
                    // Target is to the right of source: shift icons between source+1 and target left
                    if idx > gpu_drag_source_idx && idx <= gpu_drag_target_slot {
                        -item_slot_width
                    } else {
                        0.0
                    }
                } else if gpu_drag_target_slot < gpu_drag_source_idx {
                    // Target is to the left of source: shift icons between target and source-1 right
                    if idx >= gpu_drag_target_slot && idx < gpu_drag_source_idx {
                        item_slot_width
                    } else {
                        0.0
                    }
                } else {
                    0.0
                }
            } else {
                0.0
            };

            // Icon position: 12px padding + index * (48 + 8), scaled to physical pixels
            let px = padding_x + i as f32 * (icon_size_px + item_spacing) + offset_x;
            let py = icon_y;
            let ps = icon_size_px;

            // Calculate animation scale for this icon. Lock each mutex once
            // and read/decrement in a single critical section per animation type.
            let anim_scale = {
                let mut bounce_anims = GPU_BOUNCE_ANIMATIONS
                    .get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
                    .lock();
                let bounce_counter = bounce_anims.get(&pin.app_id).copied().unwrap_or(0);
                if let Some(count) = bounce_anims.get_mut(&pin.app_id) {
                    *count = count.saturating_sub(1);
                }
                let bounce_scale = if bounce_counter > 0 && config.bounce_animation {
                    let total_bounce_frames = (config.bounce_animation_duration * 60.0) as u32;
                    if total_bounce_frames == 0 {
                        1.0f32
                    } else {
                        let elapsed = total_bounce_frames - bounce_counter;
                        let progress = elapsed as f32 / total_bounce_frames as f32;
                        let angle = progress * std::f32::consts::PI;
                        1.0 + angle.sin() * (config.bounce_animation_scale - 1.0)
                    }
                } else {
                    1.0f32
                };

                let mut click_anims = GPU_CLICK_ANIMATIONS
                    .get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
                    .lock();
                let click_counter = click_anims.get(&pin.app_id).copied().unwrap_or(0);
                if let Some(count) = click_anims.get_mut(&pin.app_id) {
                    *count = count.saturating_sub(1);
                }
                let click_scale = if click_counter > 0 {
                    let total_frames = ((config.click_animation_up_duration
                        + config.click_animation_down_duration)
                        * 60.0) as u32;
                    if total_frames == 0 {
                        1.0
                    } else {
                        let elapsed = total_frames - click_counter;
                        let progress = elapsed as f32 / total_frames as f32;
                        let angle = progress * std::f32::consts::PI;
                        1.0 + angle.sin() * (config.click_animation_scale - 1.0)
                    }
                } else {
                    1.0f32
                };

                let mut minimize_anims = GPU_MINIMIZE_ANIMATIONS
                    .get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
                    .lock();
                let minimize_counter = minimize_anims.get(&pin.app_id).copied().unwrap_or(0);
                if let Some(count) = minimize_anims.get_mut(&pin.app_id) {
                    *count = count.saturating_sub(1);
                }
                let minimize_scale = if minimize_counter > 0 {
                    let total_frames = (config.minimize_animation_duration * 60.0) as u32;
                    if total_frames == 0 {
                        1.0
                    } else {
                        let elapsed = total_frames - minimize_counter;
                        let progress = elapsed as f32 / total_frames as f32;
                        let angle = progress * std::f32::consts::PI;
                        1.0 - angle.sin() * (1.0 - config.minimize_animation_scale)
                    }
                } else {
                    1.0f32
                };

                if minimize_counter > 0 {
                    minimize_scale
                } else if click_counter > 0 {
                    click_scale
                } else {
                    bounce_scale
                }
            };

            // Apply animation scale — centered on base position
            let scaled_ps = ps * anim_scale;
            let icon_x = px + (ps - scaled_ps) / 2.0;
            let icon_y = py + (ps - scaled_ps) / 2.0;

            // Hover highlight: dashed colored outline behind the icon.
            if config.hover_highlight && dock_state.hovered_index == Some(i) {
                let thickness = (config.hover_border_thickness.max(1) as f32 * scale).max(1.0);
                let outline_offset = 2.0 * thickness;
                let outline_color = wgpu_api::Color {
                    r: hover_color.0 as f32 / 255.0,
                    g: hover_color.1 as f32 / 255.0,
                    b: hover_color.2 as f32 / 255.0,
                    a: 1.0,
                };
                let outline_x = icon_x - outline_offset;
                let outline_y = icon_y - outline_offset;
                let outline_width = scaled_ps + outline_offset * 2.0;
                let outline_height = scaled_ps + outline_offset * 2.0;
                append_dashed_hover_outline(
                    &mut draw_commands,
                    wgpu_api::Rect::new(outline_x, outline_y, outline_width, outline_height),
                    outline_color,
                    thickness,
                    (config.dash_segment_length.max(1) as f32 * scale).max(1.0),
                    config.dash_gap_length as f32 * scale,
                );
            }

            // Draw icon texture if available
            if let Some(texture_id) = icon_textures.get(&pin.app_id) {
                draw_commands.push(wgpu_api::DrawCommand::Image {
                    dest_rect: wgpu_api::Rect {
                        x: icon_x,
                        y: icon_y,
                        width: scaled_ps,
                        height: scaled_ps,
                    },
                    texture: *texture_id,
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
                        a: 1.0,
                    },
                });
            }

            // FIX (v1.5.5): Draw badge count on the icon if present.
            // Badges are Unity launcher notifications received via D-Bus.
            // Renders a small red circle with white text at the top-right corner.
            if let Some(badge) = badges.get(&pin.app_id) {
                if badge.count > 0 && badge.count_visible {
                    let badge_size = (scaled_ps * 0.35).max(12.0 * scale);
                    let badge_radius = badge_size / 2.0;
                    let badge_x = icon_x + scaled_ps - badge_radius;
                    let badge_y = icon_y - badge_radius * 0.5;
                    let badge_text_size = (badge_size * 0.7).max(8.0 * scale);

                    // Badge background: red circle
                    draw_commands.push(wgpu_api::DrawCommand::Rectangle {
                        rect: wgpu_api::Rect {
                            x: badge_x - badge_radius,
                            y: badge_y - badge_radius,
                            width: badge_size,
                            height: badge_size,
                        },
                        color: wgpu_api::Color {
                            r: 1.0,
                            g: 0.2,
                            b: 0.2,
                            a: 1.0,
                        },
                        radius: badge_radius,
                        stroke: None,
                        stroke_width: 0.0,
                    });

                    // Badge text: white count, centered
                    draw_commands.push(wgpu_api::DrawCommand::Text {
                        position: wgpu_api::Point {
                            x: badge_x,
                            y: badge_y + badge_text_size * 0.3,
                        },
                        content: badge.count.to_string(),
                        font_size: badge_text_size,
                        color: wgpu_api::Color {
                            r: 1.0,
                            g: 1.0,
                            b: 1.0,
                            a: 1.0,
                        },
                        align: 0.5,
                    });
                }
            }

            // Running indicator dashes use a 32px span centered under each icon.
            if pin.is_running {
                let window_count = pin.running_count.min(5);
                let config = dash_configs.get(window_count - 1);
                if let Some(&(count, dash_width, gap)) = config {
                    // Dash span is 32px centered within 48px icon: starts at px + 8*scale
                    let dash_base_x = px + dash_base_x_offset;
                    let (r, g, b) = if pin.is_activated {
                        (
                            focused_dash_color.0 as f32 / 255.0,
                            focused_dash_color.1 as f32 / 255.0,
                            focused_dash_color.2 as f32 / 255.0,
                        )
                    } else {
                        (
                            inactive_dash_color.0 as f32 / 255.0,
                            inactive_dash_color.1 as f32 / 255.0,
                            inactive_dash_color.2 as f32 / 255.0,
                        )
                    };
                    let a = 1.0;

                    for d in 0..count {
                        draw_commands.push(wgpu_api::DrawCommand::Rectangle {
                            rect: wgpu_api::Rect {
                                x: dash_base_x + d as f32 * (dash_width + gap),
                                y: dash_y,
                                width: dash_width,
                                height: dash_height,
                            },
                            color: wgpu_api::Color { r, g, b, a },
                            radius: 0.0,
                            stroke: None,
                            stroke_width: 0.0,
                        });
                    }
                }
            }
        }

        // FIX (v1.5.5): Draw the dragged icon ghost at the cursor position.
        // The ghost follows the pointer while dragging, centered on the cursor,
        // with window count dashes below it. The pointer position is in screen
        // coordinates relative to the dock surface, so scale it to physical pixels.
        //
        // Before this fix, the GPU path had no drag ghost at all — the icon simply
        // disappeared from its original position with nothing following the cursor.
        if is_dragging {
            if let Some(app_id) = dragged_app_id {
                if let Some(texture_id) = icon_textures.get(app_id) {
                    // Find the dragged item's properties for dashes
                    let dragged_pin = dock_state.pins.iter().find(|p| p.app_id == *app_id);
                    let ghost_size = icon_size_px;
                    let half = ghost_size / 2.0;

                    // Pointer position in dock-relative physical pixel coordinates.
                    // The pointer_position is in screen coordinates; the dock surface
                    // starts at (0,0) in its own coordinate space, so the pointer's
                    // dock-relative position is the pointer position itself, scaled.
                    let ptr_x = interaction.pointer_position.x as f32;
                    let ptr_y = interaction.pointer_position.y as f32;

                    // Center the ghost icon on the cursor
                    let ghost_x = ptr_x - half;
                    let ghost_y = ptr_y - half;

                    draw_commands.push(wgpu_api::DrawCommand::Image {
                        dest_rect: wgpu_api::Rect {
                            x: ghost_x,
                            y: ghost_y,
                            width: ghost_size,
                            height: ghost_size,
                        },
                        texture: *texture_id,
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
                            a: 1.0,
                        },
                    });

                    // Draw window count dashes below the ghost icon
                    if let Some(pin) = dragged_pin {
                        let wc = pin.running_count.min(5);
                        if wc >= 1 {
                            let dash_config = dash_configs.get(wc - 1);
                            if let Some(&(count, dash_width, gap)) = dash_config {
                                let (r, g, b) = if pin.is_activated {
                                    (
                                        focused_dash_color.0 as f32 / 255.0,
                                        focused_dash_color.1 as f32 / 255.0,
                                        focused_dash_color.2 as f32 / 255.0,
                                    )
                                } else {
                                    (
                                        inactive_dash_color.0 as f32 / 255.0,
                                        inactive_dash_color.1 as f32 / 255.0,
                                        inactive_dash_color.2 as f32 / 255.0,
                                    )
                                };
                                // Dashes are centered below the ghost icon
                                let dash_base_x = ghost_x + dash_base_x_offset;
                                let ghost_dash_y = ghost_y + ghost_size + 2.0 * scale;
                                for d in 0..count {
                                    draw_commands.push(wgpu_api::DrawCommand::Rectangle {
                                        rect: wgpu_api::Rect {
                                            x: dash_base_x + d as f32 * (dash_width + gap),
                                            y: ghost_dash_y,
                                            width: dash_width,
                                            height: dash_height,
                                        },
                                        color: wgpu_api::Color { r, g, b, a: 1.0 },
                                        radius: 0.0,
                                        stroke: None,
                                        stroke_width: 0.0,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        if manually_hidden {
            draw_commands.clear();
        }
        if vertical {
            transform_vertical_commands(&mut draw_commands, phys_width as f32);
        }
        if !manually_hidden {
            apply_visibility_opacity(&mut draw_commands, visibility_alpha);
        }

        tracing::trace!(
            "GPU render_to_dmabuf: {}x{} {} commands",
            phys_width,
            phys_height,
            draw_commands.len()
        );
        // FIX (v1.5.5): Use pooled DMABUF texture instead of allocating a new one each frame.
        // The pool reuses textures across frames, eliminating per-frame Vulkan allocations (~1-2ms).
        let gpu_success = if let (Some(adapter), Some(device)) =
            (gpu_renderer.adapter(), gpu_renderer.device())
        {
            match dmabuf_pool.acquire_texture(
                adapter,
                device,
                qh,
                dmabuf_state,
                phys_width,
                phys_height,
            ) {
                Ok((texture, export_info, slot_handle)) => {
                    // Track the buffer ID for release tracking
                    let _render_cpu = crate::services::cpu_profiler::scope(
                        crate::services::cpu_profiler::Phase::WgpuTextureRender,
                    );
                    if gpu_renderer
                        .render_to_texture(&texture, phys_width, phys_height, 1.0, &draw_commands)
                        .is_err()
                    {
                        tracing::warn!("GPU render_to_texture (pooled) failed");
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
                                // FIX (v1.5.5): Track buffer ID so the pool knows which slot to release
                                match slot_handle {
                                    Some((k, idx)) => {
                                        dmabuf_pool.set_buffer_id(k, idx, wl_buffer.id())
                                    }
                                    None => dmabuf_pool.set_fallback_buffer_id(
                                        wl_buffer.id(),
                                        (phys_width as u64) * (phys_height as u64) * 4,
                                    ),
                                }
                                // **FIX (v1.5.5)**: Mark that the first GPU buffer was committed
                                // so initial_dock_frame_due becomes false. Without this flag,
                                // current_buffer stays None (GPU path uses WlBuffer, not SHM Buffer),
                                // causing initial_dock_frame_due to be true every frame (~800 FPS).
                                dock.first_gpu_buffer_committed = true;
                                // Attach DMA-BUF buffer to Wayland surface
                                dock.surface.wl_surface().set_buffer_scale(scale_int.max(1));
                                dock.surface.wl_surface().attach(Some(&wl_buffer), 0, 0);
                                dock.surface.wl_surface().damage_buffer(
                                    0,
                                    0,
                                    phys_width as i32,
                                    phys_height as i32,
                                );
                                dock.surface.wl_surface().commit();
                                if is_animating {
                                    dock.surface
                                        .wl_surface()
                                        .frame(qh, dock.surface.wl_surface().clone());
                                }
                                true
                            }
                            Err(e) => {
                                tracing::warn!(
                                    "GPU dmabuf create_buffer_from_export failed: {:?}",
                                    e
                                );
                                false
                            }
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("GPU dmabuf_pool acquire_texture failed: {}", e);
                    false
                }
            }
        } else {
            tracing::warn!("GPU adapter or device not available");
            false
        };
        gpu_success
    } else {
        false
    };

    // GPU rendering is the only path — no CPU fallback.
    if !gpu_rendered {
        tracing::warn!("GPU rendering failed for main dock");
    }
}

fn transform_vertical_commands(commands: &mut [wgpu_api::DrawCommand], surface_width: f32) {
    let map_rect = |rect: wgpu_api::Rect| {
        let (x, y, width, height) = super::dock_layout::vertical_rect(
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            surface_width,
        );
        wgpu_api::Rect {
            x,
            y,
            width,
            height,
        }
    };
    let map_point = |point: wgpu_api::Point| {
        let (x, y) = super::dock_layout::vertical_point(point.x, point.y, surface_width);
        wgpu_api::Point { x, y }
    };

    for command in commands.iter_mut() {
        *command = match command.clone() {
            wgpu_api::DrawCommand::Rectangle {
                rect,
                color,
                radius,
                stroke,
                stroke_width,
            } => wgpu_api::DrawCommand::Rectangle {
                rect: map_rect(rect),
                color,
                radius,
                stroke,
                stroke_width,
            },
            wgpu_api::DrawCommand::Circle {
                center,
                radius,
                color,
                stroke,
                stroke_width,
            } => wgpu_api::DrawCommand::Circle {
                center: map_point(center),
                radius,
                color,
                stroke,
                stroke_width,
            },
            wgpu_api::DrawCommand::Image {
                dest_rect,
                texture,
                source_uv,
                tint,
            } => wgpu_api::DrawCommand::Image {
                dest_rect: map_rect(dest_rect),
                texture,
                source_uv,
                tint,
            },
            wgpu_api::DrawCommand::Text {
                position,
                content,
                font_size,
                color,
                align,
            } => wgpu_api::DrawCommand::Text {
                position: map_point(position),
                content,
                font_size,
                color,
                align,
            },
            wgpu_api::DrawCommand::TextWithFont {
                position,
                content,
                font_size,
                color,
                align,
                font_family,
            } => wgpu_api::DrawCommand::TextWithFont {
                position: map_point(position),
                content,
                font_size,
                color,
                align,
                font_family,
            },
            wgpu_api::DrawCommand::TextWithMaxWidth {
                position,
                content,
                font_size,
                color,
                align,
                font_family,
                max_width,
            } => wgpu_api::DrawCommand::TextWithMaxWidth {
                position: map_point(position),
                content,
                font_size,
                color,
                align,
                font_family,
                max_width,
            },
            wgpu_api::DrawCommand::PushClip { clip_rect } => wgpu_api::DrawCommand::PushClip {
                clip_rect: map_rect(clip_rect),
            },
            wgpu_api::DrawCommand::PopClip => wgpu_api::DrawCommand::PopClip,
            wgpu_api::DrawCommand::SetTransform { transform } => {
                wgpu_api::DrawCommand::SetTransform { transform }
            }
            wgpu_api::DrawCommand::SetOpacity { opacity } => {
                wgpu_api::DrawCommand::SetOpacity { opacity }
            }
            wgpu_api::DrawCommand::Video {
                dest_rect,
                texture,
                source_uv,
                tint,
            } => wgpu_api::DrawCommand::Video {
                dest_rect: map_rect(dest_rect),
                texture,
                source_uv,
                tint,
            },
        };
    }
}

fn apply_visibility_opacity(commands: &mut Vec<wgpu_api::DrawCommand>, opacity: f32) {
    let opacity = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    if opacity < 1.0 {
        commands.insert(0, wgpu_api::DrawCommand::SetOpacity { opacity });
    }
}

fn append_dashed_hover_outline(
    commands: &mut Vec<wgpu_api::DrawCommand>,
    rect: wgpu_api::Rect,
    color: wgpu_api::Color,
    thickness: f32,
    dash_length: f32,
    gap_length: f32,
) {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }

    let thickness = thickness
        .max(1.0)
        .min(rect.width * 0.5)
        .min(rect.height * 0.5);
    let dash_length = dash_length.max(thickness).max(1.0);
    let step = dash_length + gap_length.max(0.0);
    let right = rect.x + rect.width;
    let bottom = rect.y + rect.height;
    let mut x = rect.x;
    while x < right {
        let segment = dash_length.min(right - x);
        for y in [rect.y, bottom - thickness] {
            commands.push(wgpu_api::DrawCommand::Rectangle {
                rect: wgpu_api::Rect::new(x, y, segment, thickness),
                color,
                radius: 0.0,
                stroke: None,
                stroke_width: 0.0,
            });
        }
        x += step;
    }

    let mut y = rect.y + thickness;
    while y < bottom - thickness {
        let segment = dash_length.min(bottom - thickness - y);
        for x in [rect.x, right - thickness] {
            commands.push(wgpu_api::DrawCommand::Rectangle {
                rect: wgpu_api::Rect::new(x, y, thickness, segment),
                color,
                radius: 0.0,
                stroke: None,
                stroke_width: 0.0,
            });
        }
        y += step;
    }
}

fn running_indicator_virtual_y(
    anchor: &crate::config::DockAnchor,
    dock_height: f32,
    dash_height: f32,
) -> f32 {
    match anchor {
        crate::config::DockAnchor::Left => 0.0,
        crate::config::DockAnchor::Bottom
        | crate::config::DockAnchor::Top
        | crate::config::DockAnchor::Right => (dock_height - dash_height).max(0.0),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        append_dashed_hover_outline, apply_visibility_opacity, running_indicator_virtual_y,
    };
    use crate::app::dock_layout::vertical_rect;
    use crate::config::DockAnchor;
    use wgpu_api::DrawCommand;

    #[test]
    fn auto_hide_opacity_applies_to_the_main_dock_draw_commands() {
        let mut commands = vec![DrawCommand::Rectangle {
            rect: wgpu_api::Rect::new(0.0, 0.0, 10.0, 10.0),
            color: wgpu_api::Color::WHITE,
            radius: 0.0,
            stroke: None,
            stroke_width: 0.0,
        }];

        apply_visibility_opacity(&mut commands, 0.0);

        assert!(matches!(
            commands.first(),
            Some(DrawCommand::SetOpacity { opacity }) if *opacity == 0.0
        ));
        assert!(matches!(
            commands.get(1),
            Some(DrawCommand::Rectangle { .. })
        ));
    }

    #[test]
    fn fully_visible_dock_does_not_add_an_opacity_command() {
        let mut commands = Vec::new();

        apply_visibility_opacity(&mut commands, 1.0);

        assert!(commands.is_empty());
    }

    #[test]
    fn dock_hover_highlight_is_enabled_by_default() {
        assert!(crate::config::DockConfig::default().hover_highlight);
    }

    #[test]
    fn hovered_entry_outline_is_dashed_on_all_four_sides() {
        let mut commands = Vec::new();
        append_dashed_hover_outline(
            &mut commands,
            wgpu_api::Rect::new(0.0, 0.0, 20.0, 20.0),
            wgpu_api::Color::WHITE,
            2.0,
            5.0,
            5.0,
        );

        assert_eq!(commands.len(), 8);
        assert!(matches!(
            &commands[0],
            DrawCommand::Rectangle { rect, .. } if rect.x == 0.0 && rect.y == 0.0 && rect.width == 5.0
        ));
        assert!(matches!(
            &commands[2],
            DrawCommand::Rectangle { rect, .. } if rect.x == 10.0 && rect.y == 0.0 && rect.width == 5.0
        ));
        assert!(matches!(
            &commands[4],
            DrawCommand::Rectangle { rect, .. } if rect.x == 0.0 && rect.y == 2.0 && rect.height == 5.0
        ));
        assert!(matches!(
            &commands[5],
            DrawCommand::Rectangle { rect, .. } if rect.x == 18.0 && rect.y == 2.0 && rect.height == 5.0
        ));
    }

    #[test]
    fn left_dock_running_indicator_is_to_the_right_of_icons() {
        let cross_axis = 60.0;
        let dash_height = 2.0;
        let dash_y = running_indicator_virtual_y(&DockAnchor::Left, cross_axis, dash_height);
        let (indicator_x, _, indicator_width, _) =
            vertical_rect(0.0, dash_y, 32.0, dash_height, cross_axis);
        let (icon_x, _, icon_width, _) = vertical_rect(0.0, 6.0, 48.0, 48.0, cross_axis);

        assert!(
            indicator_x >= icon_x + icon_width,
            "indicator at x={indicator_x} should be right of icon ending at x={}",
            icon_x + icon_width
        );
        assert_eq!(indicator_width, dash_height);
    }
}
