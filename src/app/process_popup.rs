//! Process popup panel.
//!
//! Paginated list of top processes sorted by CPU or memory usage.
//! Renders via wgpu GPU using DrawCommands and DMA-BUF.

use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::Proxy;

use super::draw::{DrawFrameData, RenderResources};
use crate::models::{ProcessSnapshot, ProcessSort};
use crate::types::{DockInstance, PopupSurface};

// Layout constants for process popup
pub const PROCESS_POPUP_WIDTH: i32 = 200;
pub const PROCESS_POPUP_HEIGHT: i32 = 200;

// Widget bar layout constants
const BUTTON_SIZE: i32 = 28;
const BUTTON_XS: [i32; 4] = [7, 41, 7, 41];

fn widget_bar_position(
    dock_width: i32,
    tray_item_count: usize,
    _surface_height: i32,
) -> (i32, i32) {
    let tray_box_width = 76;
    let app_row_height = crate::state::dock::DOCK_HEIGHT as i32;
    let y = (app_row_height - 72) / 2;
    let tray_width = if tray_item_count == 0 {
        0
    } else {
        tray_box_width
    };
    (
        dock_width.max(0) + 8 + tray_width + if tray_width > 0 { 8 } else { 0 },
        y,
    )
}

fn button_center_x(index: usize) -> i32 {
    BUTTON_XS.get(index).copied().unwrap_or(0) + BUTTON_SIZE / 2
}

/// Open state and layout metadata for the process panel.
pub struct ProcessPopupState {
    /// Whether the panel is currently visible.
    pub is_open: bool,
    /// Sort order selected for the process list.
    pub sort: ProcessSort,
    /// Current page in the process list.
    pub page: usize,
    /// Number of tray items used when positioning the panel.
    pub tray_item_count: usize,
}

pub fn draw_process_popup(
    dock: &mut DockInstance,
    frame: &DrawFrameData<'_>,
    resources: RenderResources<'_>,
    snapshot: &ProcessSnapshot,
    state: ProcessPopupState,
) {
    let RenderResources {
        qh,
        compositor_state,
        subcompositor,
        mut gpu_context,
        dmabuf_state,
        dmabuf_pool,
        ..
    } = resources;
    let ProcessPopupState {
        is_open,
        sort,
        page,
        tray_item_count,
    } = state;
    if !is_open {
        if let Some(popup) = dock.process_popup.take() {
            popup.surface.attach(None, 0, 0);
            popup.surface.commit();
        }
        return;
    }
    let scale = dock.scale_factor.max(0.25);
    let phys_width = (PROCESS_POPUP_WIDTH as f64 * scale).round().max(1.0) as i32;
    let phys_height = (PROCESS_POPUP_HEIGHT as f64 * scale).round().max(1.0) as i32;
    let (bar_x, bar_y) = widget_bar_position(
        frame.dock_width as i32,
        tray_item_count,
        frame.surface_height as i32,
    );
    let anchor_x = ((bar_x + button_center_x(1)) as f64 * scale).round() as i32;
    let x = (anchor_x - phys_width / 2).max(0);
    let anchor_y = (bar_y as f64 * scale).round() as i32;
    let y = anchor_y - phys_height;
    let logical_x = (x as f64 / scale).round() as i32;
    let logical_y = (y as f64 / scale).round() as i32;

    if dock.process_popup.is_none() {
        let Some(sc) = subcompositor else {
            tracing::warn!("Subcompositor not available; process popup rendering degraded");
            return;
        };
        let surface = compositor_state.create_surface(qh);
        let subsurface = sc.get_subsurface(&surface, dock.surface.wl_surface(), qh, ());
        subsurface.set_desync();
        dock.process_popup = Some(PopupSurface {
            subsurface,
            surface,
            current_buffer: None,
            width: 0,
            height: 0,
            current_app_id: Some("process-panel".into()),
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
    let Some(popup) = dock.process_popup.as_mut() else {
        tracing::warn!("Process popup not initialized");
        return;
    };
    popup.position = (logical_x, logical_y);
    popup.subsurface.set_position(logical_x, logical_y);
    popup.width = PROCESS_POPUP_WIDTH as u32;
    popup.height = PROCESS_POPUP_HEIGHT as u32;

    // GPU rendering via wgpu-api using DrawCommands
    let mut draw_commands: Vec<wgpu_api::DrawCommand> = Vec::with_capacity(16);
    let scale_f32 = scale as f32;
    let width = phys_width as f32;
    let height = phys_height as f32;

    // Background panel
    draw_commands.push(wgpu_api::DrawCommand::Rectangle {
        rect: wgpu_api::Rect::new(0.0, 0.0, width, height),
        color: wgpu_api::Color {
            r: 45.0 / 255.0,
            g: 45.0 / 255.0,
            b: 56.0 / 255.0,
            a: 1.0,
        },
        radius: 14.0 * scale_f32,
        stroke: None,
        stroke_width: 0.0,
    });

    // Header: sort buttons
    let sort_label = match sort {
        ProcessSort::Cpu => "CPU %",
        ProcessSort::Memory => "MEM %",
    };
    draw_commands.push(wgpu_api::DrawCommand::Text {
        position: wgpu_api::Point::new(8.0 * scale_f32, 16.0 * scale_f32),
        content: "Processes".to_string(),
        font_size: 12.0 * scale_f32,
        color: wgpu_api::Color {
            r: 232.0 / 255.0,
            g: 229.0 / 255.0,
            b: 219.0 / 255.0,
            a: 1.0,
        },
        align: 0.0,
    });
    draw_commands.push(wgpu_api::DrawCommand::Text {
        position: wgpu_api::Point::new(120.0 * scale_f32, 16.0 * scale_f32),
        content: sort_label.to_string(),
        font_size: 8.0 * scale_f32,
        color: wgpu_api::Color {
            r: 250.0 / 255.0,
            g: 204.0 / 255.0,
            b: 21.0 / 255.0,
            a: 1.0,
        },
        align: 0.0,
    });

    // Separator
    draw_commands.push(wgpu_api::DrawCommand::Rectangle {
        rect: wgpu_api::Rect::new(0.0, 20.0 * scale_f32, width, 1.0 * scale_f32),
        color: wgpu_api::Color {
            r: 80.0 / 255.0,
            g: 80.0 / 255.0,
            b: 90.0 / 255.0,
            a: 1.0,
        },
        radius: 0.0,
        stroke: None,
        stroke_width: 0.0,
    });

    // Process rows
    let rows_per_page = 8;
    let start = page * rows_per_page;
    let end = (start + rows_per_page).min(snapshot.processes.len());
    for (i, proc) in snapshot.processes.iter().enumerate().take(end).skip(start) {
        let row_y = (24.0 + (i - start) as f32 * 20.0) * scale_f32;

        // Process name
        let name = proc.name.chars().take(16).collect::<String>()
            + if proc.name.chars().count() > 16 {
                "..."
            } else {
                ""
            };
        draw_commands.push(wgpu_api::DrawCommand::Text {
            position: wgpu_api::Point::new(8.0 * scale_f32, row_y),
            content: name,
            font_size: 9.0 * scale_f32,
            color: wgpu_api::Color {
                r: 232.0 / 255.0,
                g: 229.0 / 255.0,
                b: 219.0 / 255.0,
                a: 1.0,
            },
            align: 0.0,
        });
        // CPU%
        draw_commands.push(wgpu_api::DrawCommand::Text {
            position: wgpu_api::Point::new(100.0 * scale_f32, row_y),
            content: format!("{:.1}%", proc.cpu_percent),
            font_size: 8.0 * scale_f32,
            color: wgpu_api::Color {
                r: 250.0 / 255.0,
                g: 204.0 / 255.0,
                b: 21.0 / 255.0,
                a: 1.0,
            },
            align: 0.0,
        });
        // Memory%
        let mem_mb = proc.memory_bytes / 1024 / 1024;
        draw_commands.push(wgpu_api::DrawCommand::Text {
            position: wgpu_api::Point::new(140.0 * scale_f32, row_y),
            content: format!("{}MB", mem_mb),
            font_size: 8.0 * scale_f32,
            color: wgpu_api::Color {
                r: 160.0 / 255.0,
                g: 160.0 / 255.0,
                b: 170.0 / 255.0,
                a: 1.0,
            },
            align: 0.0,
        });
    }

    // Page navigation
    let total_pages = snapshot.processes.len().div_ceil(rows_per_page);
    if total_pages > 1 {
        let page_text = format!("{}/{}", page + 1, total_pages);
        draw_commands.push(wgpu_api::DrawCommand::Text {
            position: wgpu_api::Point::new(60.0 * scale_f32, height - 10.0 * scale_f32),
            content: page_text,
            font_size: 8.0 * scale_f32,
            color: wgpu_api::Color {
                r: 160.0 / 255.0,
                g: 160.0 / 255.0,
                b: 170.0 / 255.0,
                a: 1.0,
            },
            align: 0.5,
        });
    }

    // Render to GPU texture via DMA-BUF pool
    let gpu_success = if let Some(ref mut renderer) = gpu_context {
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
                                popup
                                    .surface
                                    .set_buffer_scale(scale.round().max(1.0) as i32);
                                popup.surface.attach(Some(&wl_buffer), 0, 0);
                                popup.surface.damage_buffer(0, 0, phys_width, phys_height);
                                let region = compositor_state.wl_compositor().create_region(qh, ());
                                region.add(0, 0, PROCESS_POPUP_WIDTH, PROCESS_POPUP_HEIGHT);
                                popup.surface.set_input_region(Some(&region));
                                region.destroy();
                                popup.surface.commit();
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

    if !gpu_success {
        tracing::warn!("GPU rendering failed for process popup; skipping frame");
    }
}

pub fn minimize_button_at(x: f64, y: f64) -> bool {
    let x = x.round() as i32;
    let y = y.round() as i32;
    (151..=173).contains(&x) && (4..=20).contains(&y)
}
pub fn page_delta_at(x: f64, y: f64) -> Option<i32> {
    let x = x.round() as i32;
    let y = y.round() as i32;
    if !(151..=173).contains(&x) || !(175..=191).contains(&y) {
        return None;
    }
    if (160..=173).contains(&x) {
        Some(1)
    } else {
        Some(-1)
    }
}
pub fn sort_at(x: f64, y: f64) -> Option<ProcessSort> {
    let x = x.round() as i32;
    let y = y.round() as i32;
    if !(8..=172).contains(&x) || !(4..=18).contains(&y) {
        return None;
    }
    if x <= 50 {
        Some(ProcessSort::Cpu)
    } else {
        Some(ProcessSort::Memory)
    }
}
