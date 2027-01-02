//! Dashed block surface management.
//!
//! Renders a configurable dashed border block as a separate floating layer surface
//! positioned to the left of the dock. The surface is created in init.rs
//! and this module handles per-frame rendering and commit.
//!
//! # Configuration
//!
//! Visual parameters are read from `DockConfig` fields prefixed with
//! `dashed_block_`; the keyboard layout and active network type come from the
//! live system-bar snapshot.
//! The block is shown only when `dashed_block_enabled` is true.

use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::Proxy;

use super::draw::RenderResources;
use crate::app::standalone_widgets::StandaloneWidget;
use crate::config::DockConfig;
use crate::models::SystemBarSnapshot;
use crate::types::DockInstance;

const BLUETOOTH_ICON_SVG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/svg/systray/bluetooth.svg"
));
const MONITOR_ICON_SVG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/svg/systray/cpu.svg"
));
const VOLUMES_ICON_SVG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/svg/systray/network-server.svg"
));
const DEVICES_ICON_SVG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/svg/devices/drive-multidisk.svg"
));
const NOTIFICATIONS_ICON_SVG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/svg/systray/notification-bell.svg"
));
const AUDIO_ICON_SVG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/svg/systray/audio-speaker-left-side.svg"
));
const NETWORK_WIRED_ICON_SVG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/svg/systray/network-wired.svg"
));
const NETWORK_WIRELESS_ICON_SVG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/svg/systray/network-wireless.svg"
));

fn network_icon_asset(network_is_wireless: bool) -> (&'static str, &'static [u8]) {
    if network_is_wireless {
        ("dashed-block:network-wireless", NETWORK_WIRELESS_ICON_SVG)
    } else {
        ("dashed-block:network-wired", NETWORK_WIRED_ICON_SVG)
    }
}

fn active_keyboard_layout(layout: &str) -> Option<&str> {
    let layout = layout.trim();
    (!layout.is_empty() && layout != "--").then_some(layout)
}

fn keyboard_flag_bounds(row_start_x: usize, icon_size: usize) -> (usize, usize) {
    let available_width = row_start_x.saturating_sub(8);
    let flag_width = available_width.min(icon_size);
    let flag_left = 4 + (available_width - flag_width) / 2;
    (flag_left, flag_width)
}

fn fitted_icon_size(block_width: usize, configured_size: usize, icon_gap: usize) -> usize {
    let maximum_size = block_width.saturating_sub(8 + 3 * icon_gap) / 4;
    configured_size.min(maximum_size.max(1)).max(1)
}

/// Draws the dashed block widget and commits the buffer.
///
/// The layer surface is pre-created during init; this function renders the
/// dashed border pattern with the current time, date, status icons, and keyboard
/// layout indicator, then attaches the buffer each frame. The network shortcut
/// reflects the active interface type from the system-bar snapshot.
///
/// # Parameters
///
/// - `dock` — dock instance containing the dashed block layer surface
/// - `pool` — shared memory buffer pool for allocating frame buffers
/// - `alpha` — global alpha multiplier (0.0 = fully transparent, 1.0 = fully opaque)
/// - `config` — dock configuration with all dashed_block_* settings
/// - `system_bar` — keyboard-layout and active network-type snapshot from the
///   background monitor
pub fn draw_dashed_block(
    dock: &mut DockInstance,
    resources: RenderResources<'_>,
    alpha: f32,
    config: &DockConfig,
    system_bar: &SystemBarSnapshot,
) {
    let RenderResources {
        qh,
        mut gpu_context,
        dmabuf_state,
        dmabuf_pool,
        ..
    } = resources;
    // Skip rendering if the dashed block is disabled in config
    if !config.dashed_block_enabled {
        return;
    }

    let block = match &mut dock.dashed_block_surface {
        Some(b) => b,
        None => return,
    };

    // Use configured dimensions, falling back to defaults for the surface size constants
    let block_width = config.dashed_block_width.max(1) as i32;
    let block_height = config.dashed_block_height.max(1) as i32;
    let scale = dock.scale_factor.max(0.25);
    let phys_width = (block_width as f64 * scale).round().max(1.0) as i32;
    let phys_height = (block_height as f64 * scale).round().max(1.0) as i32;
    let a = alpha.clamp(0.0, 1.0);
    let keyboard_layout = active_keyboard_layout(&system_bar.keyboard_layout);

    // Redraw when the fade, keyboard layout, or active network type changes.
    if a == dock.last_dashed_block_alpha
        && keyboard_layout == dock.last_dashed_block_keyboard_layout.as_deref()
        && system_bar.network_is_wireless == dock.last_dashed_block_network_is_wireless
    {
        return;
    }

    // Try GPU rendering via DMA-BUF first
    // FIX (v1.5.5): Use pooled DMABUF texture instead of allocating a new one.
    // The pool reuses textures across frames, eliminating per-frame Vulkan allocations.
    if let Some(ref mut renderer) = gpu_context {
        let mut draw_commands = Vec::with_capacity(8);

        // Render SVG icons as textures and add them as DrawCommand::Image
        let w = block_width as usize;
        let icon_gap = config.dashed_block_icon_gap as usize;
        let icon_size = fitted_icon_size(w, config.dashed_block_icon_size as usize, icon_gap);
        let row_gap = config.dashed_block_row_gap as usize;
        let row_width = icon_size * 3 + 2 * icon_gap;
        let icons_start_x = (w - row_width) / 2;
        let row_offset = config.dashed_block_row_offset as usize;
        let top_row_y = config.dashed_block_top_row_y as usize;
        let bottom_row_y = top_row_y + icon_size + row_gap;
        let row_start_x = icons_start_x + row_offset;

        let top_row_width = 4 * icon_size + 3 * icon_gap;
        let top_row_start_x = w.saturating_sub(top_row_width) / 2;

        // Helper to render SVG to RGBA pixels and upload as GPU texture
        let raster_icon_size = (icon_size as f64 * scale).round().max(1.0) as u32;
        let mut render_svg_to_texture =
            |key: &str, svg_data: &[u8], icon_size: u32| -> Option<wgpu_api::TextureId> {
                let cache_key = format!("{key}:{icon_size}");
                if let Some(texture) = renderer.cached_texture(&cache_key) {
                    return Some(texture);
                }
                use resvg::tiny_skia::{Pixmap, Transform};
                use resvg::usvg::Options;

                let tree = crate::parse_svg(svg_data, &Options::default()).ok()?;
                let mut pixmap = Pixmap::new(icon_size, icon_size)?;
                let transform = Transform::from_scale(
                    icon_size as f32 / tree.size().width(),
                    icon_size as f32 / tree.size().height(),
                );
                resvg::render(&tree, transform, &mut pixmap.as_mut());

                renderer.upload_texture_from_pixels_cached(
                    &cache_key,
                    pixmap.data(),
                    icon_size,
                    icon_size,
                )
            };

        // Top: Bluetooth | monitor | volumes | devices. Bottom: audio | network | notifications.
        if let Some(tex) = render_svg_to_texture(
            "dashed-block:bluetooth",
            BLUETOOTH_ICON_SVG,
            raster_icon_size,
        ) {
            draw_commands.push(wgpu_api::DrawCommand::Image {
                dest_rect: wgpu_api::Rect::new(
                    top_row_start_x as f32,
                    top_row_y as f32,
                    icon_size as f32,
                    icon_size as f32,
                ),
                texture: tex,
                source_uv: wgpu_api::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                },
                tint: wgpu_api::Color::rgba(1.0, 1.0, 1.0, a),
            });
        }
        if let Some(tex) =
            render_svg_to_texture("dashed-block:monitor", MONITOR_ICON_SVG, raster_icon_size)
        {
            draw_commands.push(wgpu_api::DrawCommand::Image {
                dest_rect: wgpu_api::Rect::new(
                    (top_row_start_x + icon_size + icon_gap) as f32,
                    top_row_y as f32,
                    icon_size as f32,
                    icon_size as f32,
                ),
                texture: tex,
                source_uv: wgpu_api::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                },
                tint: wgpu_api::Color::rgba(1.0, 1.0, 1.0, a),
            });
        }

        if let Some(tex) = render_svg_to_texture(
            "dashed-block:mounted-volumes",
            VOLUMES_ICON_SVG,
            raster_icon_size,
        ) {
            draw_commands.push(wgpu_api::DrawCommand::Image {
                dest_rect: wgpu_api::Rect::new(
                    (top_row_start_x + 2 * (icon_size + icon_gap)) as f32,
                    top_row_y as f32,
                    icon_size as f32,
                    icon_size as f32,
                ),
                texture: tex,
                source_uv: wgpu_api::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                },
                tint: wgpu_api::Color::rgba(1.0, 1.0, 1.0, a),
            });
        }
        if let Some(tex) = render_svg_to_texture(
            "dashed-block:connected-devices",
            DEVICES_ICON_SVG,
            raster_icon_size,
        ) {
            draw_commands.push(wgpu_api::DrawCommand::Image {
                dest_rect: wgpu_api::Rect::new(
                    (top_row_start_x + 3 * (icon_size + icon_gap)) as f32,
                    top_row_y as f32,
                    icon_size as f32,
                    icon_size as f32,
                ),
                texture: tex,
                source_uv: wgpu_api::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                },
                tint: wgpu_api::Color::rgba(1.0, 1.0, 1.0, a),
            });
        }

        // Bottom row: speaker | network.
        if let Some(tex) =
            render_svg_to_texture("dashed-block:speaker", AUDIO_ICON_SVG, raster_icon_size)
        {
            draw_commands.push(wgpu_api::DrawCommand::Image {
                dest_rect: wgpu_api::Rect::new(
                    row_start_x as f32,
                    bottom_row_y as f32,
                    icon_size as f32,
                    icon_size as f32,
                ),
                texture: tex,
                source_uv: wgpu_api::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                },
                tint: wgpu_api::Color::rgba(1.0, 1.0, 1.0, a),
            });
        }
        let (network_icon_key, network_icon_svg) =
            network_icon_asset(system_bar.network_is_wireless);
        if let Some(tex) =
            render_svg_to_texture(network_icon_key, network_icon_svg, raster_icon_size)
        {
            draw_commands.push(wgpu_api::DrawCommand::Image {
                dest_rect: wgpu_api::Rect::new(
                    (row_start_x + icon_size + icon_gap) as f32,
                    bottom_row_y as f32,
                    icon_size as f32,
                    icon_size as f32,
                ),
                texture: tex,
                source_uv: wgpu_api::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                },
                tint: wgpu_api::Color::rgba(1.0, 1.0, 1.0, a),
            });
        }
        if let Some(tex) = render_svg_to_texture(
            "dashed-block:notifications",
            NOTIFICATIONS_ICON_SVG,
            raster_icon_size,
        ) {
            draw_commands.push(wgpu_api::DrawCommand::Image {
                dest_rect: wgpu_api::Rect::new(
                    (row_start_x + 2 * (icon_size + icon_gap)) as f32,
                    bottom_row_y as f32,
                    icon_size as f32,
                    icon_size as f32,
                ),
                texture: tex,
                source_uv: wgpu_api::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                },
                tint: wgpu_api::Color::rgba(1.0, 1.0, 1.0, a),
            });
        }

        if let Some(kb_layout) = keyboard_layout {
            let (flag_left, flag_area_width) = keyboard_flag_bounds(row_start_x, icon_size);
            let flag_width = (flag_area_width as f64 * scale).round().max(1.0) as u32;
            let flag_height = (icon_size as f64 * scale).round().max(1.0) as u32;
            let flag_texture = if flag_area_width > 0 {
                super::side_bars::keyboard_flag_texture(
                    renderer,
                    kb_layout,
                    flag_width,
                    flag_height,
                )
            } else {
                None
            };

            if let Some(texture) = flag_texture {
                draw_commands.push(wgpu_api::DrawCommand::Image {
                    dest_rect: wgpu_api::Rect::new(
                        flag_left as f32,
                        bottom_row_y as f32,
                        flag_area_width as f32,
                        icon_size as f32,
                    ),
                    texture,
                    source_uv: wgpu_api::Rect {
                        x: 0.0,
                        y: 0.0,
                        width: 1.0,
                        height: 1.0,
                    },
                    tint: wgpu_api::Color::rgba(1.0, 1.0, 1.0, a),
                });
            } else {
                let text_color = DockConfig::parse_hex_color(&config.dashed_block_text_color);
                let text_col = wgpu_api::Color::rgba(
                    text_color.0 as f32 / 255.0,
                    text_color.1 as f32 / 255.0,
                    text_color.2 as f32 / 255.0,
                    a,
                );
                let kb_font_size = config.dashed_block_kb_font_size as f32;
                let kb_text_width = kb_layout.len().max(1) as f32 * kb_font_size * 0.6;
                let kb_text_x = row_start_x as f32 - kb_text_width - 4.0 - 4.0;
                let kb_text_y = bottom_row_y as f32 + icon_size as f32 / 2.0 + kb_font_size / 3.0
                    - 10.0
                    + config.dashed_block_kb_text_offset_y as f32;
                draw_commands.push(wgpu_api::DrawCommand::Text {
                    content: kb_layout.to_string(),
                    position: wgpu_api::Point::new(kb_text_x, kb_text_y),
                    font_size: kb_font_size,
                    color: text_col,
                    align: 0.0,
                });
            }
        }

        if let (Some(adapter), Some(device)) = (renderer.adapter(), renderer.device()) {
            if let Ok((texture, export_info, slot_handle)) = dmabuf_pool.acquire_texture(
                adapter,
                device,
                qh,
                dmabuf_state,
                phys_width as u32,
                phys_height as u32,
            ) {
                if renderer
                    .render_to_texture(
                        &texture,
                        phys_width as u32,
                        phys_height as u32,
                        scale as f32,
                        &draw_commands,
                    )
                    .is_ok()
                {
                    if let Ok(wl_buffer) =
                        crate::render::dmabuf_export::create_or_reuse_buffer_from_export(
                            dmabuf_pool,
                            slot_handle,
                            dmabuf_state,
                            qh,
                            &export_info,
                        )
                    {
                        match slot_handle {
                            Some((k, idx)) => dmabuf_pool.set_buffer_id(k, idx, wl_buffer.id()),
                            None => dmabuf_pool.set_fallback_buffer_id(
                                wl_buffer.id(),
                                (phys_width as u64) * (phys_height as u64) * 4,
                            ),
                        }
                        block
                            .surface
                            .wl_surface()
                            .set_buffer_scale(scale.round().max(1.0) as i32);
                        block.surface.wl_surface().attach(Some(&wl_buffer), 0, 0);
                        block
                            .surface
                            .wl_surface()
                            .damage_buffer(0, 0, phys_width, phys_height);
                        block.surface.wl_surface().commit();
                        dock.last_dashed_block_alpha = a;
                        dock.last_dashed_block_keyboard_layout = keyboard_layout.map(str::to_owned);
                        dock.last_dashed_block_network_is_wireless = system_bar.network_is_wireless;
                        return;
                    }
                }
            }
        }
    }

    // GPU-only: no CPU fallback
    tracing::warn!("GPU rendering failed for dashed block; skipping frame");
}

/// Returns the standalone widget represented by an icon at the given local point.
pub fn standalone_widget_icon_at(x: f64, y: f64, config: &DockConfig) -> Option<StandaloneWidget> {
    let icon_gap = config.dashed_block_icon_gap as i32;
    let icon_size = fitted_icon_size(
        config.dashed_block_width as usize,
        config.dashed_block_icon_size as usize,
        icon_gap.max(0) as usize,
    ) as i32;
    let row_gap = config.dashed_block_row_gap as i32;
    let row_width = 3 * icon_size + 2 * icon_gap;
    let icons_start_x = ((config.dashed_block_width as i32 - row_width).max(0)) / 2;
    let row_start_x = icons_start_x + config.dashed_block_row_offset as i32;
    let top_row_width = 4 * icon_size + 3 * icon_gap;
    let top_row_start_x = ((config.dashed_block_width as i32 - top_row_width).max(0)) / 2;
    let top_y = config.dashed_block_top_row_y as i32;
    let bottom_y = top_y + icon_size + row_gap;
    let (x, y) = (x.round() as i32, y.round() as i32);

    let (flag_left, flag_width) = keyboard_flag_bounds(row_start_x as usize, icon_size as usize);
    let flag_left = flag_left as i32;
    let flag_width = flag_width as i32;
    if flag_width > 0
        && (flag_left..flag_left + flag_width).contains(&x)
        && (bottom_y..bottom_y + icon_size).contains(&y)
    {
        return Some(StandaloneWidget::Keyboard);
    }

    for (row, top) in [top_y, bottom_y].into_iter().enumerate() {
        let columns = if row == 0 { 4 } else { 3 };
        for column in 0..columns {
            let row_start_x = if row == 0 {
                top_row_start_x
            } else {
                row_start_x
            };
            let left = row_start_x + column * (icon_size + icon_gap);
            if (left..left + icon_size).contains(&x) && (top..top + icon_size).contains(&y) {
                return Some(match (row, column) {
                    (0, 0) => StandaloneWidget::Bluetooth,
                    (0, 1) => StandaloneWidget::Monitor,
                    (0, 2) => StandaloneWidget::MountedVolumes,
                    (0, 3) => StandaloneWidget::ConnectedDevices,
                    (1, 0) => StandaloneWidget::AudioMixer,
                    (1, 1) => StandaloneWidget::Network,
                    (1, 2) => StandaloneWidget::Notifications,
                    _ => return None,
                });
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{
        active_keyboard_layout, keyboard_flag_bounds, network_icon_asset, standalone_widget_icon_at,
    };
    use crate::app::standalone_widgets::StandaloneWidget;
    use crate::config::DockConfig;
    use resvg::usvg::Options;

    #[test]
    fn dashed_block_shortcut_icons_are_valid_svg_assets() {
        for svg in [
            super::BLUETOOTH_ICON_SVG,
            super::MONITOR_ICON_SVG,
            super::VOLUMES_ICON_SVG,
            super::DEVICES_ICON_SVG,
            super::NOTIFICATIONS_ICON_SVG,
            super::AUDIO_ICON_SVG,
            super::NETWORK_WIRED_ICON_SVG,
            super::NETWORK_WIRELESS_ICON_SVG,
        ] {
            crate::parse_svg(svg, &Options::default()).expect("bundled shortcut SVG should parse");
        }
    }

    #[test]
    fn network_shortcut_uses_the_asset_for_the_active_link_type() {
        assert_eq!(network_icon_asset(false).1, super::NETWORK_WIRED_ICON_SVG);
        assert_eq!(network_icon_asset(true).1, super::NETWORK_WIRELESS_ICON_SVG);
    }

    #[test]
    fn dashed_block_flag_uses_the_active_keyboard_layout() {
        let layout = active_keyboard_layout(" US ");

        assert_eq!(layout, Some("US"));
        assert_eq!(
            layout
                .and_then(super::super::side_bars::keyboard_flag_asset_code)
                .as_deref(),
            Some("us")
        );
        assert_eq!(
            active_keyboard_layout("EN")
                .and_then(super::super::side_bars::keyboard_flag_asset_code)
                .as_deref(),
            Some("gb-eng")
        );
        assert_eq!(active_keyboard_layout("--"), None);
    }

    #[test]
    fn dashed_block_flag_matches_shortcut_icon_size_and_is_centered_in_its_slot() {
        let config = DockConfig::default();
        let icon_size = super::fitted_icon_size(
            config.dashed_block_width as usize,
            config.dashed_block_icon_size as usize,
            config.dashed_block_icon_gap as usize,
        );
        let row_width = 3 * icon_size + 2 * config.dashed_block_icon_gap as usize;
        let icons_start_x = (config.dashed_block_width as usize - row_width) / 2;
        let row_start_x = icons_start_x + config.dashed_block_row_offset as usize;

        let (flag_left, flag_width) = keyboard_flag_bounds(row_start_x, icon_size);
        assert_eq!(flag_width, icon_size.min(row_start_x.saturating_sub(8)));
        assert!(flag_left + flag_width <= row_start_x);
        assert_eq!(keyboard_flag_bounds(12, icon_size), (4, 4));
    }

    #[test]
    fn dashed_block_widget_icons_hit_test_to_their_binaries() {
        let config = DockConfig::default();
        let icon_size = super::fitted_icon_size(
            config.dashed_block_width as usize,
            config.dashed_block_icon_size as usize,
            config.dashed_block_icon_gap as usize,
        ) as f64;
        let gap = config.dashed_block_icon_gap as f64;
        let row_start_x =
            ((config.dashed_block_width as i32 - (3 * icon_size as i32 + 2 * gap as i32)).max(0)
                / 2
                + config.dashed_block_row_offset as i32) as f64;
        let top_row_start_x =
            ((config.dashed_block_width as i32 - (4 * icon_size as i32 + 3 * gap as i32)).max(0)
                / 2) as f64;
        let top_y = config.dashed_block_top_row_y as f64;
        let bottom_y = top_y + icon_size + config.dashed_block_row_gap as f64;
        let center = |left: f64, top: f64| (left + icon_size / 2.0, top + icon_size / 2.0);

        assert_eq!(
            standalone_widget_icon_at(
                center(top_row_start_x, top_y).0,
                center(top_row_start_x, top_y).1,
                &config
            ),
            Some(StandaloneWidget::Bluetooth)
        );
        assert_eq!(
            standalone_widget_icon_at(
                top_row_start_x + icon_size + gap + icon_size / 2.0,
                top_y + icon_size / 2.0,
                &config,
            ),
            Some(StandaloneWidget::Monitor)
        );
        assert_eq!(
            standalone_widget_icon_at(
                top_row_start_x + 2.0 * (icon_size + gap) + icon_size / 2.0,
                top_y + icon_size / 2.0,
                &config,
            ),
            Some(StandaloneWidget::MountedVolumes)
        );
        assert_eq!(
            standalone_widget_icon_at(
                top_row_start_x + 3.0 * (icon_size + gap) + icon_size / 2.0,
                top_y + icon_size / 2.0,
                &config,
            ),
            Some(StandaloneWidget::ConnectedDevices)
        );
        assert_eq!(
            standalone_widget_icon_at(
                4.0 + (row_start_x - 8.0) / 2.0,
                bottom_y + icon_size / 2.0,
                &config
            ),
            Some(StandaloneWidget::Keyboard)
        );
        assert_eq!(
            standalone_widget_icon_at(
                row_start_x + icon_size / 2.0,
                bottom_y + icon_size / 2.0,
                &config
            ),
            Some(StandaloneWidget::AudioMixer)
        );
        assert_eq!(
            standalone_widget_icon_at(
                row_start_x + icon_size + gap + icon_size / 2.0,
                bottom_y + icon_size / 2.0,
                &config,
            ),
            Some(StandaloneWidget::Network)
        );
        assert_eq!(
            standalone_widget_icon_at(
                row_start_x + 2.0 * (icon_size + gap) + icon_size / 2.0,
                bottom_y + icon_size / 2.0,
                &config,
            ),
            Some(StandaloneWidget::Notifications)
        );
        assert_eq!(standalone_widget_icon_at(0.0, 0.0, &config), None);
    }
}
