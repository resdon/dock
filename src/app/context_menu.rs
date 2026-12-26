//! Context menu rendering.
//!
//! Builds and renders the right-click context menu popup with items
//! for Launch, Focus, Unpin, and Quit actions.

use wayland_client::Proxy;

use smithay_client_toolkit::dmabuf::DmabufState;
use smithay_client_toolkit::{
    compositor::CompositorState, shell::WaylandSurface, shm::slot::SlotPool,
};
use wayland_client::QueueHandle;

use crate::config::DockConfig;
use crate::geometry::popup::{PopupGeometry, PopupType};
use crate::state::AppState;
use crate::types::{DockInstance, MenuItemType, MenuState, PopupSurface};

use super::draw::DrawFrameData;
use super::popup_layout::{
    context_menu_font_size, context_menu_rows, row_index_at_y, total_row_height,
};

fn context_menu_label_layout(
    item_top: f32,
    item_height: f32,
    requested_font_size: f32,
    requested_offset: f32,
    line_count: usize,
) -> (f32, f32) {
    let item_height = item_height.max(1.0);
    let max_font_size = (item_height / 1.2 - 0.01).max(1.0);
    let font_size = if requested_font_size.is_finite() {
        requested_font_size.max(1.0).min(max_font_size)
    } else {
        max_font_size
    };
    let min_offset = font_size - item_height / 2.0;
    let max_offset = item_height / 2.0 - font_size * 0.2;
    let offset = if requested_offset.is_finite() {
        requested_offset.clamp(min_offset, max_offset)
    } else {
        (min_offset + max_offset) / 2.0
    };

    let first_line_offset = line_count.saturating_sub(1) as f32 * font_size * 1.2 / 2.0;
    (
        font_size,
        item_top + item_height / 2.0 + offset - first_line_offset,
    )
}

pub fn draw_context_menu_popup(
    dock: &mut DockInstance,
    qh: &QueueHandle<AppState>,
    frame: &DrawFrameData<'_>,
    _pool: &mut SlotPool,
    compositor_state: &CompositorState,
    subcompositor: Option<&wayland_client::protocol::wl_subcompositor::WlSubcompositor>,
    menu_state: &MenuState,
    interaction: &crate::types::InteractionState,
    mut gpu_context: Option<&mut wgpu_api::Renderer>,
    dmabuf_state: &DmabufState,
    dmabuf_pool: &crate::render::dmabuf_export::DmabufPool,
) {
    let show_menu = !dock.menu_fade.is_fully_hidden() && !menu_state.items.is_empty();

    if show_menu {
        let total_apps = frame.apps_in_dock.len();

        // Copy the identifiers before mutably borrowing `context_menu_popup`.
        // Keeping an `as_ref()` borrow alive across `get_or_insert_with()` causes
        // E0502 and is unnecessary because these are small owned identifiers.
        let popup_owner = dock
            .context_menu_popup
            .as_ref()
            .and_then(|popup| popup.current_app_id.clone());
        let target_app_id = menu_state.target_app_id.clone().or(popup_owner);

        let target_index = target_app_id
            .as_ref()
            .and_then(|app_id| frame.apps_in_dock.iter().position(|id| id == app_id))
            .unwrap_or(0);

        let scale = frame.dock_scale as f32;
        let icon_base_size = (frame.box_size as f32 * scale) as i32;
        let icon_spacing = (frame.spacing as f32 * scale) as i32;
        let is_vertical = crate::app::dock_layout::is_vertical(&frame.config.anchor);
        let dock_axis_length = if is_vertical {
            frame.phys_height as i32
        } else {
            frame.phys_width as i32
        };
        let total_icons_width =
            total_apps as i32 * icon_base_size + (total_apps as i32 - 1).max(0) * icon_spacing;
        let start_x_offset = (dock_axis_length - total_icons_width) / 2;

        let (anchor_x, anchor_y) = if let Some((x, y)) = menu_state.anchor_override {
            (
                (x as f64 * frame.dock_scale).round() as i32,
                (y as f64 * frame.dock_scale).round() as i32,
            )
        } else {
            let anchor_axis = if total_apps > 0 {
                let pin_x = start_x_offset + target_index as i32 * (icon_base_size + icon_spacing);
                pin_x + icon_base_size / 2
            } else {
                dock_axis_length / 2
            };
            if is_vertical {
                (0, anchor_axis)
            } else {
                (anchor_axis, 0)
            }
        };

        let config = frame.config;
        let labels: Vec<&str> = menu_state
            .items
            .iter()
            .map(|item| item.label.as_str())
            .collect();
        let wrapped_rows = context_menu_rows(&labels, config);
        let rows_height = total_row_height(&wrapped_rows).max(1);
        let phys_dock_height = (frame.dock_height as f64 * frame.dock_scale).round() as i32;

        let geom = PopupGeometry::compute_bounds_for_anchor(
            PopupType::Custom {
                width: config.context_menu_width as i32,
                height: rows_height,
            },
            anchor_x,
            anchor_y,
            frame.phys_width as i32,
            phys_dock_height,
            1,
            frame.dock_scale as f32,
            &config.anchor,
        );

        let scale_i32 = frame.dock_scale.round() as i32;

        if dock.context_menu_popup.is_none() {
            let Some(sc) = subcompositor else {
                tracing::warn!("Subcompositor not available; context menu rendering degraded");
                return;
            };
            let surf = compositor_state.create_surface(qh);
            let sub = sc.get_subsurface(&surf, dock.surface.wl_surface(), qh, ());
            sub.set_desync();
            dock.context_menu_popup = Some(PopupSurface {
                subsurface: sub,
                surface: surf,
                current_buffer: None,
                width: 0,
                height: 0,
                current_app_id: None,
                position: (0, 0),
                cached_content: Vec::new(),
                cached_phys_width: 0,
                cached_phys_height: 0,
                input_region_key: 0,
                // FIX (v1.5.5): Initialize last_content_hash to 0 for content-hash caching.
                last_content_hash: 0,
                last_texture_generation: std::collections::HashMap::new(),
            });
        }
        let Some(popup) = dock.context_menu_popup.as_mut() else {
            tracing::warn!("Context menu popup not initialized");
            return;
        };

        if let Some(tray_key) = menu_state.target_tray_item.as_ref() {
            popup.current_app_id = Some(format!("tray:{tray_key}"));
        } else if let Some(app_id) = menu_state.target_app_id.clone() {
            popup.current_app_id = Some(app_id);
        }

        let popup_x = (geom.x as f64 / frame.dock_scale).round() as i32;
        let popup_y = (geom.y as f64 / frame.dock_scale).round() as i32;
        popup.position = (popup_x, popup_y);
        popup.subsurface.set_position(popup_x, popup_y);

        popup.width = geom.logical_width as u32;
        popup.height = geom.logical_height as u32;

        if geom.phys_width > 0 && geom.phys_height > 0 {
            // GPU rendering path: build draw commands and render via DMA-BUF
            let popup_x_logical = geom.x as f64 / frame.dock_scale;
            let popup_y_logical = geom.y as f64 / frame.dock_scale;
            let (pointer_x, pointer_y) = crate::app::dock_layout::pointer_to_surface(
                interaction.pointer_position.x as f32,
                interaction.pointer_position.y as f32,
                dock.width as f32,
                &frame.config.anchor,
            );
            let local_ptr_x = (pointer_x as f64 - popup_x_logical).round() as i32;
            let local_ptr_y = (pointer_y as f64 - popup_y_logical).round() as i32;
            let hovered_item = if local_ptr_x >= 0
                && local_ptr_x < geom.logical_width
                && local_ptr_y >= 0
                && local_ptr_y < geom.logical_height
            {
                row_index_at_y(local_ptr_y, &wrapped_rows).map_or(-1, |index| index as i32)
            } else {
                -1
            };

            // FIX (v1.5.5): Content-hash caching — skip rendering if menu content
            // and hover state haven't changed. The context menu is typically static
            // once opened, so this eliminates per-frame text shaping and GPU uploads.
            let mut content_hash: u64 = menu_state.items.len() as u64;
            for item in &menu_state.items {
                for b in item.label.bytes() {
                    content_hash = content_hash.wrapping_mul(31).wrapping_add(b as u64);
                }
                content_hash = content_hash
                    .wrapping_mul(37)
                    .wrapping_add(match &item.item_type {
                        MenuItemType::CloseApp => 1,
                        MenuItemType::LaunchNew => 2,
                        MenuItemType::Focus => 3,
                        MenuItemType::TogglePin => 4,
                        _ => 0,
                    } as u64);
            }
            content_hash = content_hash
                .wrapping_mul(43)
                .wrapping_add(hovered_item as u64)
                .wrapping_add(
                    popup
                        .current_app_id
                        .as_deref()
                        .map(|s| {
                            let mut h: u64 = 0;
                            for b in s.bytes() {
                                h = h.wrapping_mul(31).wrapping_add(b as u64);
                            }
                            h
                        })
                        .unwrap_or(0),
                );
            for byte in frame.config.context_menu_bg_color.bytes() {
                content_hash = content_hash.wrapping_mul(47).wrapping_add(byte as u64);
            }
            content_hash = content_hash
                .wrapping_mul(53)
                .wrapping_add(frame.config.context_menu_bg_alpha.to_bits() as u64);
            for value in [
                &frame.config.context_menu_text_color,
                &frame.config.context_menu_hover_border_color,
            ] {
                for byte in value.bytes() {
                    content_hash = content_hash.wrapping_mul(59).wrapping_add(byte as u64);
                }
            }
            for value in [
                frame.config.context_menu_width,
                frame.config.context_menu_row_height,
                frame.config.context_menu_text_padding,
                frame.config.context_menu_hover_border_thickness,
                frame.config.popup_font_size,
                frame.config.popup_dash_gap,
            ] {
                content_hash = content_hash.wrapping_mul(61).wrapping_add(value as u64);
            }
            content_hash = content_hash
                .wrapping_mul(67)
                .wrapping_add(frame.config.context_menu_text_scale.to_bits() as u64)
                .wrapping_add(frame.config.context_menu_text_offset_y as i64 as u64);

            if popup.last_content_hash == content_hash {
                return;
            }

            // Build draw commands for the context menu
            let mut draw_commands: Vec<wgpu_api::DrawCommand> = Vec::with_capacity(16);
            let popup_font_family = gpu_context
                .as_deref_mut()
                .and_then(super::popup_font::register);
            let scale = frame.dock_scale as f32;
            let width = geom.phys_width as f32;
            let height = geom.phys_height as f32;
            // Parse colors from config
            let text_color = DockConfig::parse_hex_color(&config.context_menu_text_color);
            let background_color = DockConfig::parse_hex_color(&config.context_menu_bg_color);
            let border_color = DockConfig::parse_hex_color(&config.context_menu_hover_border_color);
            let focus_color = DockConfig::parse_hex_color(&config.popup_focus_color);
            let unpin_color = DockConfig::parse_hex_color(&config.popup_unpin_color);
            let launch_color = DockConfig::parse_hex_color(&config.popup_launch_color);
            let quit_color = DockConfig::parse_hex_color(&config.popup_quit_color);

            draw_commands.push(wgpu_api::DrawCommand::Rectangle {
                rect: wgpu_api::Rect::new(0.0, 0.0, width, height),
                color: wgpu_api::Color {
                    r: background_color.0 as f32 / 255.0,
                    g: background_color.1 as f32 / 255.0,
                    b: background_color.2 as f32 / 255.0,
                    a: config.context_menu_bg_alpha,
                },
                radius: 0.0,
                stroke: None,
                stroke_width: 0.0,
            });

            let mut logical_row_top = 0;
            for (i, item) in menu_state.items.iter().enumerate() {
                let row = &wrapped_rows[i];
                let next_logical_row_top = logical_row_top + row.height;
                let item_top = (logical_row_top as f32 * scale).round();
                let next_item_top = (next_logical_row_top as f32 * scale).round();
                let item_h = next_item_top - item_top;

                // Draw border highlight on hovered row
                if hovered_item == i as i32 {
                    let color = wgpu_api::Color {
                        r: border_color.0 as f32 / 255.0,
                        g: border_color.1 as f32 / 255.0,
                        b: border_color.2 as f32 / 255.0,
                        a: 1.0,
                    };
                    let dash_size = (config.popup_dash_gap.max(1) as f32 * scale)
                        .round()
                        .max(1.0);
                    let dash_period = dash_size * 2.0;
                    let thickness =
                        (config.context_menu_hover_border_thickness as f32 * scale).max(1.0);

                    let mut x = 0.0;
                    while x < width {
                        let segment = dash_size.min(width - x);
                        for y in [item_top, item_top + item_h - thickness] {
                            draw_commands.push(wgpu_api::DrawCommand::Rectangle {
                                rect: wgpu_api::Rect::new(x, y, segment, thickness),
                                color,
                                radius: 0.0,
                                stroke: None,
                                stroke_width: 0.0,
                            });
                        }
                        x += dash_period;
                    }

                    let mut y = item_top + thickness;
                    while y < item_top + item_h - thickness {
                        let segment = dash_size.min(item_top + item_h - thickness - y);
                        for x in [0.0, (width - thickness).max(0.0)] {
                            draw_commands.push(wgpu_api::DrawCommand::Rectangle {
                                rect: wgpu_api::Rect::new(x, y, thickness, segment),
                                color,
                                radius: 0.0,
                                stroke: None,
                                stroke_width: 0.0,
                            });
                        }
                        y += dash_period;
                    }
                }

                // Text color based on menu item type
                let color = match &item.item_type {
                    MenuItemType::CloseApp => quit_color,
                    MenuItemType::LaunchNew => launch_color,
                    MenuItemType::Focus => focus_color,
                    MenuItemType::TogglePin => unpin_color,
                    _ => text_color,
                };

                // Keep the text line within its row even when a larger font is configured.
                let (font_size, text_y) = context_menu_label_layout(
                    item_top,
                    item_h,
                    context_menu_font_size(config) * scale,
                    config.context_menu_text_offset_y as f32 * scale,
                    row.line_count,
                );
                let text_x = config.context_menu_text_padding as f32 * scale;

                // Add text draw command (size controlled by config)
                draw_commands.push(super::popup_font::text_command(
                    wgpu_api::Point::new(text_x, text_y),
                    row.text.clone(),
                    font_size,
                    wgpu_api::Color {
                        r: color.0 as f32 / 255.0,
                        g: color.1 as f32 / 255.0,
                        b: color.2 as f32 / 255.0,
                        a: 1.0,
                    },
                    0.0,
                    popup_font_family,
                ));
                logical_row_top = next_logical_row_top;
            }

            // FIX (v1.5.5): Use pooled DMABUF texture
            let gpu_success = if let Some(ref mut renderer) = gpu_context {
                if let (Some(adapter), Some(device)) = (renderer.adapter(), renderer.device()) {
                    match dmabuf_pool.acquire_texture(
                        adapter,
                        device,
                        qh,
                        dmabuf_state,
                        geom.phys_width as u32,
                        geom.phys_height as u32,
                    ) {
                        Ok((texture, export_info, slot_handle)) => {
                            if renderer
                                .render_to_texture(
                                    &texture,
                                    geom.phys_width as u32,
                                    geom.phys_height as u32,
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
                                            Some((k, idx)) => dmabuf_pool.set_buffer_id(k, idx, wl_buffer.id()),
                                            None => dmabuf_pool.set_fallback_buffer_id(
                                                wl_buffer.id(),
                                                (geom.phys_width as u64) * (geom.phys_height as u64) * 4,
                                            ),
                                        }
                                        popup.surface.set_buffer_scale(scale_i32);
                                        popup.surface.attach(Some(&wl_buffer), 0, 0);
                                        popup.surface.damage_buffer(
                                            0, 0, geom.phys_width, geom.phys_height,
                                        );
                                        let region = compositor_state.wl_compositor().create_region(qh, ());
                                        region.add(0, 0, geom.logical_width, geom.logical_height);
                                        popup.surface.set_input_region(Some(&region));
                                        region.destroy();
                                        popup.surface.commit();
                                        // Commit hash only after successful GPU surface commit
                                        popup.last_content_hash = content_hash;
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
            };

            // GPU-only: no CPU fallback
            if !gpu_success {
                tracing::warn!("GPU rendering failed for context menu popup; skipping frame");
            }
        } else if let Some(popup) = dock.context_menu_popup.take() {
            popup.surface.attach(None, 0, 0);
            popup.surface.commit();
        }
    } else if let Some(popup) = dock.context_menu_popup.take() {
        popup.surface.attach(None, 0, 0);
        popup.surface.commit();
    }
}

#[cfg(test)]
mod tests {
    use super::context_menu_label_layout;

    #[test]
    fn steam_menu_labels_fit_each_row_with_default_and_large_fonts() {
        let row_height = 29.0;
        let labels = [
            "Focus",
            "New",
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
            "Unpin",
            "Quit Application",
        ];

        for (index, _label) in labels.iter().enumerate() {
            let item_top = index as f32 * row_height;
            for requested_font_size in [16.8, 38.4] {
                let (font_size, baseline) =
                    context_menu_label_layout(item_top, row_height, requested_font_size, 6.0, 1);
                let text_top = baseline - font_size;
                let text_bottom = text_top + font_size * 1.2;

                assert!(text_top >= item_top - 0.01);
                assert!(text_bottom <= item_top + row_height + 0.01);
                if requested_font_size == 16.8 {
                    assert!((font_size - requested_font_size).abs() < f32::EPSILON);
                } else {
                    assert!(font_size < requested_font_size);
                }
            }
        }
    }

    #[test]
    fn three_line_context_menu_labels_fit_inside_their_row() {
        let line_count = 3;
        let font_size = 16.8;
        let row_height = (line_count as f32 * font_size * 1.2 + 4.0).ceil();
        let item_top = 12.0;
        let (font_size, first_line_baseline) =
            context_menu_label_layout(item_top, row_height, font_size, 6.0, line_count);
        let text_top = first_line_baseline - font_size;
        let text_bottom = text_top + line_count as f32 * font_size * 1.2;

        assert!(text_top >= item_top);
        assert!(text_bottom <= item_top + row_height);
    }
}
