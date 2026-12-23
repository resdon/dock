//! # Window List Popup
//!
//! Calculates popup dimensions, matches Wayland windows to PipeWire capture
//! streams, and provides the data for rendering the window list popup.
//!
//! ## Window-to-Stream Matching
//!
//! Each Wayland window is matched to a PipeWire capture stream so the popup
//! can show a live thumbnail. The matching strategy (in priority order):
//!
//! 1. **Persistent binding registry**: if the window ID has a bound stream
//!    index, use it directly (fastest, most reliable)
//! 2. **Window ID scan**: scan all streams for a matching `window_id` field
//! 3. **Title matching**: multi-strategy title comparison (exact, partial,
//!    prefix, word-based) as a last resort
//!
//! A `used_streams` set tracks already-assigned streams so two windows from
//! the same app don't both map to the same stream. This ensures each
//! PipeWire stream is assigned to at most one Wayland window.

use wayland_client::Proxy;

use smithay_client_toolkit::dmabuf::DmabufState;
use smithay_client_toolkit::{
    compositor::CompositorState, shell::WaylandSurface, shm::slot::SlotPool,
};
use wayland_client::QueueHandle;

use crate::config::DockConfig;
use crate::models::system::{AppId, WindowId};
use crate::services::pipewire_capture::PipewireCaptureService;
use crate::state::AppState;

/// PipeWire capture frame data for the window list popup.
///
/// **FIX (v1.5.5)**: Changed `rgba` from `Vec<u8>` to `Arc<[u8]>` so that
/// cloning `CaptureFrameData` clones a reference count instead of copying
/// the entire pixel array (~8MB for 1080p).
#[derive(Clone)]
pub struct CaptureFrameData {
    pub width: u32,
    pub height: u32,
    pub rgba: std::sync::Arc<[u8]>,
    pub original_width: u32,
    pub original_height: u32,
}
use crate::state::WindowState;
use crate::types::{DockInstance, PopupSurface, WindowListState};

use super::draw::DrawFrameData;

/// Renders the window list popup for a hovered dock icon.
///
/// Matches Wayland windows to PipeWire streams, calculates popup geometry,
/// and renders the capture frame with window rows below it. Windows are
/// sorted by title for stable ordering that matches the click handler.
///
/// # Arguments
/// * `dock` - Dock instance with popup surface
/// * `qh` - Wayland queue handle for creating surfaces
/// * `frame` - Draw frame data with running windows and config
/// * `pool` - Shared memory pool for buffer allocation
/// * `compositor_state` - Wayland compositor state
/// * `subcompositor` - Optional subcompositor for popup subsurface
/// * `font_manager` - Font manager for text rendering
/// * `interaction` - Current pointer interaction state
/// * `window_list_state` - Popup state (open/closed, target app)
/// * `pipewire_capture` - Optional PipeWire capture service for streams
pub fn draw_window_list_popup(
    dock: &mut DockInstance,
    qh: &QueueHandle<AppState>,
    frame: &DrawFrameData<'_>,
    _pool: &mut SlotPool,
    compositor_state: &CompositorState,
    subcompositor: Option<&wayland_client::protocol::wl_subcompositor::WlSubcompositor>,
    interaction: &crate::types::InteractionState,
    window_list_state: &WindowListState,
    pipewire_capture: Option<&std::sync::Arc<PipewireCaptureService>>,
    mut gpu_context: Option<&mut wgpu_api::Renderer>,
    dmabuf_state: &DmabufState,
    dmabuf_pool: &crate::render::dmabuf_export::DmabufPool,
) {
    let show_window_list = window_list_state.is_open;
    if show_window_list {
        if let Some(target_app_id) = &window_list_state.target_app_id {
            // Primary: use foreign_toplevel windows filtered by the hovered app's app_id.
            // These are the actual windows belonging to the app.
            let mut app_windows: Vec<&WindowState> = frame
                .running_by_app
                .get(target_app_id)
                .into_iter()
                .flatten()
                .filter_map(|id| frame.windows.get(&WindowId(id.clone())))
                .filter(|window| {
                    window.output_ids.is_empty()
                        || window
                            .output_ids
                            .iter()
                            .any(|output| &output.0 == frame.dock_output)
                })
                .collect();
            app_windows.sort_by(|a, b| a.title.cmp(&b.title));

            // Match foreign_toplevel windows to PipeWire streams.
            // Each window gets a (WindowState, pipewire_stream_index) pair.
            // Track which streams have already been matched so two windows from the
            // same app don't both map to the same stream.
            // Priority: match by stable WindowId first (bound at capture time),
            // then fall back to title matching for streams without a bound ID.
            let matched_windows: Vec<(WindowState, Option<usize>)> = if !app_windows.is_empty() {
                pipewire_capture
                    .map(|service| {
                        // Track which streams have already been assigned to prevent
                        // multiple windows from matching the same PipeWire stream.
                        let mut used_streams: Vec<usize> = Vec::new();

                        let mut matched: Vec<(WindowState, Option<usize>)> =
                            Vec::with_capacity(app_windows.len());
                        for w in &app_windows {
                            let window_id = w.id.0.protocol_id();
                            let stream_idx = if w.title.is_empty() {
                                None
                            } else {
                                // Primary: check persistent binding registry
                                // Once a stream is tied to a window, it stays tied
                                let bound = service.get_bound_stream(window_id);
                                if let Some(b) = bound {
                                    if !used_streams.contains(&b) {
                                        Some(b)
                                    } else {
                                        // Bound stream already used by another window —
                                        // do NOT fall back to title match. Showing another
                                        // stream's frame is worse than showing no frame.
                                        None
                                    }
                                } else {
                                    // No binding yet — try title match only as a last resort.
                                    // Title matching is fragile when multiple windows share
                                    // similar titles, so we only use it when there's no binding.
                                    // Pass window_id so bound streams belonging to other windows
                                    // are not stolen by title matching. Pass app_id so title
                                    // matching never assigns a stream from a different app.
                                    let app_id_str = w.app_id.as_ref().map(|a| a.0.clone());
                                    service.find_stream_by_title(&w.title, &used_streams, Some(window_id), &app_id_str)
                                }
                            };

                            // Mark this stream as used so the next window can't claim it
                            if let Some(idx) = stream_idx {
                                used_streams.push(idx);
                            }
                            matched.push(((*w).clone(), stream_idx));
                        }

                        // Third pass: if multiple windows share the same title and one has
                        // a stream, the others can share it ONLY if they belong to the same
                        // app (same app_id). This prevents pcmanfm from showing dock's frame
                        // just because both happen to have title "dock".
                        let title_to_stream: Vec<(String, Option<AppId>, usize)> = matched
                            .iter()
                            .filter_map(|e| {
                                if e.1.is_some() && !e.0.title.is_empty() {
                                    e.1.map(|idx| (e.0.title.clone(), e.0.app_id.clone(), idx))
                                } else {
                                    None
                                }
                            })
                            .collect();
                        for entry in matched.iter_mut() {
                            if entry.1.is_none() && !entry.0.title.is_empty() {
                                if let Some(idx) = title_to_stream
                                    .iter()
                                    .find(|(t, app_id, _)| *t == entry.0.title && *app_id == entry.0.app_id)
                                    .map(|(_, _, i)| *i)
                                {
                                    entry.1 = Some(idx);
                                }
                            }
                        }

                        // Sort by title so the popup row order is stable and matches
                        // the click handler in click.rs which also sorts by title.
                        matched.sort_by(|(a, _), (b, _)| a.title.cmp(&b.title));
                        matched
                    })
                    .unwrap_or_else(|| {
                        let mut m: Vec<(WindowState, Option<usize>)> =
                            app_windows.iter().map(|w| ((*w).clone(), None)).collect();
                        m.sort_by(|(a, _), (b, _)| a.title.cmp(&b.title));
                        m
                    })
            } else {
                Vec::new()
            };

            // Use matched foreign_toplevel windows if available, otherwise synthetic fallback.
            // Never fall back to showing all PipeWire streams — that would show unrelated windows.
            let use_matched = !matched_windows.is_empty();

            // Always show the popup if the app is in the dock
            if true {
                let total_apps = frame.apps_in_dock.len();
                let target_index = frame
                    .apps_in_dock
                    .iter()
                    .position(|id| id == target_app_id)
                    .unwrap_or(0);

                let scale = frame.dock_scale as f32;
                let icon_base_size = (frame.box_size as f32 * scale) as i32;
                let icon_spacing = (frame.spacing as f32 * scale) as i32;
                let total_icons_width = total_apps as i32 * icon_base_size
                    + (total_apps as i32 - 1).max(0) * icon_spacing;
                let start_x_offset = (frame.phys_width as i32 - total_icons_width) / 2;

                let anchor_x = if total_apps > 0 {
                    let pin_x =
                        start_x_offset + target_index as i32 * (icon_base_size + icon_spacing);
                    pin_x + icon_base_size / 2
                } else {
                    frame.phys_width as i32 / 2
                };
                let anchor_y = 0;

                // Build synthetic fallback when app has no foreign_toplevel windows
                let use_synthetic_fallback = !use_matched;
                let synthetic_windows: Vec<WindowState> = if use_synthetic_fallback {
                    let mut w = WindowState::new(crate::models::system::WindowId(
                        wayland_client::backend::ObjectId::null(),
                    ));
                    w.title = target_app_id
                        .split('-')
                        .map(|s| {
                            let mut c = s.chars();
                            match c.next() {
                                None => String::new(),
                                Some(ch) => ch.to_uppercase().to_string() + c.as_str(),
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    vec![w]
                } else {
                    Vec::new()
                };

                let item_count = if use_matched {
                    matched_windows.len() as i32
                } else {
                    synthetic_windows.len() as i32
                };
                // Use config values for popup dimensions
                let popup_width = frame.config.popup_width as i32;
                let popup_row_height = frame.config.popup_row_height as i32;
                let popup_frame_height = frame.config.popup_frame_height as i32;

                let total_phys_w = (popup_width as f32 * scale).round() as i32;
                let max_x = (frame.phys_width as i32 - total_phys_w).max(0);
                let menu_x = (anchor_x - total_phys_w / 2).clamp(0, max_x);
                let popup_x_logical = menu_x as f64 / frame.dock_scale;
                let anchor_y_logical = anchor_y as f64 / frame.dock_scale;
                let layout_row = hovered_row_for_popup(
                    interaction.pointer_position.x,
                    interaction.pointer_position.y,
                    popup_x_logical,
                    popup_width as f64,
                    anchor_y_logical,
                    popup_row_height as f64,
                    item_count as usize,
                );
                let layout_stream_idx = matched_windows
                    .get(layout_row)
                    .and_then(|(_, stream_idx)| *stream_idx);
                let frame_dimensions = layout_stream_idx.and_then(|stream_idx| {
                    pipewire_capture.and_then(|service| service.get_stream_dimensions(stream_idx))
                });
                let frame_logical_h = frame_height_for_dimensions(
                    popup_width,
                    frame.config.popup_frame_border as f32 * 2.0,
                    frame_dimensions,
                    popup_frame_height,
                );

                // Total popup height: frame + fixed row heights
                let total_logical_h = frame_logical_h + item_count * popup_row_height;
                let total_phys_h = (total_logical_h as f32 * scale).round() as i32;

                // Position the popup above the dock
                let menu_y = anchor_y - total_phys_h;

                let geom = crate::geometry::popup::SurfaceGeometry {
                    x: menu_x,
                    y: menu_y,
                    phys_width: total_phys_w,
                    phys_height: total_phys_h,
                    logical_width: popup_width,
                    logical_height: total_logical_h,
                };

                let scale_i32 = frame.dock_scale.round() as i32;

                if dock.window_list_popup.is_none() {
                    let Some(sc) = subcompositor else {
                        tracing::warn!("Subcompositor not available; popup rendering degraded");
                        return;
                    };
                    let surf = compositor_state.create_surface(qh);
                    let sub = sc.get_subsurface(&surf, dock.surface.wl_surface(), qh, ());
                    sub.set_desync();

                    dock.window_list_popup = Some(PopupSurface {
                        subsurface: sub,
                        surface: surf,
                        current_buffer: None,
                        width: 0,
                        height: 0,
                        current_app_id: Some(target_app_id.clone()),
                        position: (0, 0),
                        cached_content: Vec::new(),
                        cached_phys_width: 0,
                        cached_phys_height: 0,
                        input_region_key: 0,
                        // FIX (v1.5.5): Initialize last_content_hash to 0 so the first frame
                        // always renders. The hash will be updated after the first render.
                        last_content_hash: 0,
                        last_texture_generation: std::collections::HashMap::new(),
                    });
                }

                let Some(popup) = dock.window_list_popup.as_mut() else {
                    tracing::warn!("Window list popup not initialized");
                    return;
                };

                popup.current_app_id = Some(target_app_id.clone());

                let popup_x = (geom.x as f64 / frame.dock_scale).round() as i32;
                let popup_y = (geom.y as f64 / frame.dock_scale).round() as i32;
                popup.position = (popup_x, popup_y);
                popup.subsurface.set_position(popup_x, popup_y);

                popup.width = geom.logical_width as u32;
                popup.height = geom.logical_height as u32;

                if geom.phys_width > 0 && geom.phys_height > 0 {
                    // CPU rendering path — GPU path not yet integrated
                    // for the PipeWire capture frame, so use CPU (shm) which works correctly.
                    let popup_x_logical = geom.x as f64 / frame.dock_scale;
                    let popup_y_logical = geom.y as f64 / frame.dock_scale;
                    let local_ptr_x =
                        (interaction.pointer_position.x - popup_x_logical).round() as i32;
                    let local_ptr_y =
                        (interaction.pointer_position.y - popup_y_logical).round() as i32;

                    let item_count_usize = if use_matched {
                        matched_windows.len()
                    } else {
                        synthetic_windows.len()
                    };
                    // Frame area is at the top of the popup, rows below it.
                    // Row height from config.
                    let item_h = frame.config.popup_row_height as i32;
                    let rows_logical_h = item_count_usize as i32 * item_h;
                    let pointer_on_row = local_ptr_x >= 0
                        && local_ptr_x < geom.logical_width as i32
                        && local_ptr_y >= frame_logical_h
                        && local_ptr_y < frame_logical_h + rows_logical_h;
                    // Clamp the selection used for capture switching even outside a row.
                    let hovered_item = if local_ptr_x >= 0
                        && local_ptr_x < geom.logical_width as i32
                        && local_ptr_y >= frame_logical_h
                        && local_ptr_y < frame_logical_h + rows_logical_h
                    {
                        ((local_ptr_y - frame_logical_h) / item_h)
                            .clamp(0, item_count_usize.saturating_sub(1) as i32)
                    } else if local_ptr_y < frame_logical_h {
                        // Cursor is in the frame area — default to row 0
                        0
                    } else {
                        // Cursor is below the popup — clamp to last row
                        item_count_usize.saturating_sub(1) as i32
                    };
                    let close_size = (16.0 * frame.dock_scale as f32).round() as i32;
                    let close_x = geom.phys_width
                        - close_size
                        - (8.0 * frame.dock_scale as f32).round() as i32;
                    let _hovered_close = if hovered_item >= 0 {
                        let phys_item_h = (frame.config.popup_row_height as f32
                            * frame.dock_scale as f32)
                            .round() as i32;
                        let frame_phys_h =
                            (frame_logical_h as f32 * frame.dock_scale as f32).round() as i32;
                        let top = frame_phys_h + hovered_item * phys_item_h;
                        let close_y = top + (phys_item_h - close_size) / 2;
                        let px = (local_ptr_x as f32 * frame.dock_scale as f32).round() as i32;
                        let py = (local_ptr_y as f32 * frame.dock_scale as f32).round() as i32;
                        px >= close_x
                            && px < close_x + close_size
                            && py >= close_y
                            && py < close_y + close_size
                    } else {
                        false
                    };

                    // Determine the hovered window's stream index for PipeWire frame fetching.
                    // Use the stream index from matched_windows directly — do NOT use the
                    // shared active_row, which can be changed by the monitor between setting
                    // and fetching, causing the wrong stream's frame to be returned.
                    let hovered_stream_idx: Option<usize> =
                        if use_matched && (hovered_item as usize) < matched_windows.len() {
                            matched_windows[hovered_item as usize].1
                        } else {
                            None
                        };
                    if let Some(service) = pipewire_capture {
                        service.set_selected_stream(hovered_stream_idx);
                    }
                    let has_valid_stream = hovered_stream_idx.is_some();

                    // Resolve the preview content rectangle once in physical pixels. The
                    // PipeWire conversion limit and the renderer destination must use the same
                    // dimensions, including output scaling and the configured border.
                    let frame_border = frame.config.popup_frame_border as f32 * scale;
                    let frame_phys_h = frame_logical_h as f32 * scale;
                    let frame_rect =
                        preview_frame_rect(geom.phys_width as f32, frame_phys_h, frame_border);
                    let (target_frame_w, target_frame_h) = frame_target_dimensions(frame_rect);

                    // Capture frame data will be fetched below when rendering.
                    let mut capture_frame_data: Option<CaptureFrameData> = None;

                    // GPU rendering path: build draw commands and render via DMA-BUF
                    let windows: Vec<WindowState> = if use_matched {
                        matched_windows.iter().map(|(w, _)| w.clone()).collect()
                    } else {
                        synthetic_windows.clone()
                    };

                    // FIX (v1.5.5): Compute a content hash so we can skip rendering when nothing
                    // changed. The hash combines: window count, window titles, hovered item,
                    // pointer position, and the PipeWire capture generation counter.
                    //
                    // Before this fix, the popup rendered unconditionally every frame, rebuilding
                    // draw commands, replacing GPU textures, creating new DMABUF buffers, and
                    // committing the Wayland surface — even when the underlying window hadn't
                    // changed. This wasted CPU, GPU, and memory bandwidth.
                    //
                    // Including the pointer position ensures the highlight updates when the user
                    // moves the mouse, even if the hovered row and frame generation are unchanged.
                    // Without the pointer position, the highlight would freeze when the captured
                    // window was static and the generation counter did not increment.
                    let mut content_hash: u64 = windows.len() as u64;
                    for w in &windows {
                        for b in w.title.bytes() {
                            content_hash = content_hash.wrapping_mul(31).wrapping_add(b as u64);
                        }
                    }
                    content_hash = content_hash.wrapping_mul(37).wrapping_add(hovered_item as u64);

                    // FIX (v1.5.5): Include the rounded pointer position so that mouse movement
                    // within the popup always triggers a re-render. This prevents the highlight
                    // from freezing when the captured window is static and the generation counter
                    // does not increment.
                    //
                    // The pointer position is already rounded to i32 (local_ptr_x, local_ptr_y),
                    // so sub-pixel movements within the same pixel don't trigger renders.
                    content_hash = content_hash.wrapping_mul(43)
                        .wrapping_add(local_ptr_x as u64)
                        .wrapping_add((local_ptr_y as i64) as u64);

                    // FIX (v1.5.5): Include the PipeWire capture generation counter so we detect
                    // when the underlying window's content has changed, even if the title hasn't.
                    // The generation counter is incremented by the stream thread each time a new
                    // frame buffer arrives. When the generation matches the previous frame's
                    // generation, the content hash will match and rendering is skipped.
                    //
                    // If the generation is unavailable (mutex timeout), we force a re-render
                    // rather than risking a stale hash that skips rendering forever. This was
                    // the root cause of the "popup freezes" bug: when try_lock() failed, the
                    // generation read returned None, and without this fallback the popup would
                    // skip rendering on a stale hash indefinitely.
                    let (capture_generation, gen_available) = if let Some(stream_idx) = hovered_stream_idx {
                        if let Some(gen) = pipewire_capture
                            .and_then(|service| service.get_stream_generation(stream_idx))
                        {
                            (gen, true)
                        } else {
                            // Generation unavailable — force re-render
                            (0, false)
                        }
                    } else {
                        (0, true)
                    };
                    content_hash = content_hash.wrapping_mul(41).wrapping_add(capture_generation);

                    // FIX (v1.5.5): Skip rendering if the content hash matches the previous frame.
                    // This avoids rebuilding draw commands, replacing GPU textures, creating
                    // new DMABUF buffers, and committing the surface when nothing changed.
                    //
                    // But always render when the generation counter was unavailable, to avoid
                    // freezing the popup on a stale hash. This safeguard ensures the popup
                    // never freezes even under heavy mutex contention.
                    if gen_available && popup.last_content_hash == content_hash {
                        return;
                    }
                    // Do NOT commit last_content_hash here. It is committed only after
                    // a successful buffer attach + surface commit, so that a temporary
                    // buffer failure (allocation, copy, or attach) doesn't permanently
                    // freeze the popup on a stale hash. See the commit points below.

                    let _expected_len = geom.phys_width as usize * geom.phys_height as usize * 4;

                    // Build draw commands for the window list popup
                    let mut draw_commands: Vec<wgpu_api::DrawCommand> = Vec::with_capacity(32);
                    let config = frame.config;
                    let scale = frame.dock_scale as f32;
                    let width = geom.phys_width as f32;
                    let _height = geom.phys_height as f32;
                    let item_count = windows.len();

                    // Parse colors from config
                    let text_color = DockConfig::parse_hex_color(&config.popup_text_color);
                    let border_color = DockConfig::parse_hex_color(&config.popup_border_color);
                    let close_button_color =
                        DockConfig::parse_hex_color(&config.popup_close_button_color);

                    // Calculate frame and rows area
                    let rows_area_y = frame_phys_h;
                    let phys_item_h = config.popup_row_height as f32 * scale;

                    // FIX (v1.5.5): Draw window rows first, before the expensive PipeWire frame
                    // fetch. The dashed perimeter highlight must render immediately when switching
                    // hovered rows — it should not be delayed by frame mutex locks, RGBA
                    // conversion, or GPU texture upload.
                    //
                    // Before this fix, the PipeWire frame fetch ran before the window rows were
                    // drawn. When switching hovered rows, the highlight was delayed by the time
                    // it took to acquire mutex locks, convert the frame to RGBA, and upload the
                    // texture to the GPU — causing a visible 1-second lag on hover.
                    for (i, window) in windows.iter().enumerate() {
                        let item_top = rows_area_y + (i as f32 * phys_item_h);
                        let item_h = phys_item_h;

                        if pointer_on_row && i == hovered_item as usize {
                            let highlight_color = wgpu_api::Color {
                                r: border_color.0 as f32 / 255.0,
                                g: border_color.1 as f32 / 255.0,
                                b: border_color.2 as f32 / 255.0,
                                a: 1.0,
                            };
                            let thickness = scale.max(1.0);
                            let dash_length = (config.popup_dash_gap.max(1) as f32 * scale)
                                .round()
                                .max(1.0);
                            let dash_period = dash_length * 2.0;
                            let row_left = 1.0;
                            let row_right = (width - thickness - 1.0).max(row_left);
                            let top = item_top + 1.0;
                            let bottom = (item_top + item_h - thickness - 1.0).max(top);

                            let mut x = row_left;
                            while x <= row_right {
                                draw_commands.push(wgpu_api::DrawCommand::Rectangle {
                                    rect: wgpu_api::Rect {
                                        x,
                                        y: top,
                                        width: dash_length.min(row_right + thickness - x),
                                        height: thickness,
                                    },
                                    color: highlight_color,
                                    radius: 0.0,
                                    stroke: None,
                                    stroke_width: 0.0,
                                });
                                draw_commands.push(wgpu_api::DrawCommand::Rectangle {
                                    rect: wgpu_api::Rect {
                                        x,
                                        y: bottom,
                                        width: dash_length.min(row_right + thickness - x),
                                        height: thickness,
                                    },
                                    color: highlight_color,
                                    radius: 0.0,
                                    stroke: None,
                                    stroke_width: 0.0,
                                });
                                x += dash_period;
                            }

                            let mut y = top + thickness;
                            while y < bottom {
                                draw_commands.push(wgpu_api::DrawCommand::Rectangle {
                                    rect: wgpu_api::Rect {
                                        x: row_left,
                                        y,
                                        width: thickness,
                                        height: dash_length.min(bottom - y),
                                    },
                                    color: highlight_color,
                                    radius: 0.0,
                                    stroke: None,
                                    stroke_width: 0.0,
                                });
                                draw_commands.push(wgpu_api::DrawCommand::Rectangle {
                                    rect: wgpu_api::Rect {
                                        x: row_right,
                                        y,
                                        width: thickness,
                                        height: dash_length.min(bottom - y),
                                    },
                                    color: highlight_color,
                                    radius: 0.0,
                                    stroke: None,
                                    stroke_width: 0.0,
                                });
                                y += dash_period;
                            }
                        }

                        // Draw window title text (size controlled by config)
                        let window_list_font_size = config.popup_font_size as f32 * config.popup_window_list_text_scale * scale;
                        let text_y = item_top
                            + item_h / 2.0
                            + config.context_menu_text_offset_y as f32 * scale
                            + config.popup_window_list_text_offset_y as f32 * scale;
                        let text_x = config.popup_text_padding as f32 * scale;

                        // Truncate title so it doesn't overflow the close button
                        let truncate_len = config.popup_text_truncate as usize;
                        let title = if window.title.chars().count() > truncate_len {
                            format!(
                                "{}...",
                                window.title
                                    .chars()
                                    .take(truncate_len.saturating_sub(3))
                                    .collect::<String>()
                            )
                        } else {
                            window.title.clone()
                        };

                        draw_commands.push(wgpu_api::DrawCommand::Text {
                            position: wgpu_api::Point::new(text_x, text_y),
                            content: title,
                            font_size: window_list_font_size,
                            color: wgpu_api::Color {
                                r: text_color.0 as f32 / 255.0,
                                g: text_color.1 as f32 / 255.0,
                                b: text_color.2 as f32 / 255.0,
                                a: 1.0,
                            },
                            align: 0.0,
                        });

                        // Draw close button (X)
                        let close_btn_size = config.popup_close_button_size as f32 * scale;
                        let close_margin = config.popup_close_button_margin as f32 * scale;
                        let close_btn_x = width - close_btn_size - close_margin;
                        let close_btn_y = item_top + (item_h - close_btn_size) / 2.0;
                        draw_commands.push(wgpu_api::DrawCommand::Rectangle {
                            rect: wgpu_api::Rect {
                                x: close_btn_x,
                                y: close_btn_y,
                                width: close_btn_size,
                                height: close_btn_size,
                            },
                            color: wgpu_api::Color {
                                r: close_button_color.0 as f32 / 255.0,
                                g: close_button_color.1 as f32 / 255.0,
                                b: close_button_color.2 as f32 / 255.0,
                                a: 0.5,
                            },
                            radius: close_btn_size / 4.0,
                            stroke: None,
                            stroke_width: 0.0,
                        });
                    }

                    // Draw horizontal dashed separators between rows
                    let separator_color_f = wgpu_api::Color {
                        r: border_color.0 as f32 / 255.0,
                        g: border_color.1 as f32 / 255.0,
                        b: border_color.2 as f32 / 255.0,
                        a: 1.0,
                    };
                    let dash_len = config.popup_dash_gap.max(1) as f32;
                    let dash_period = dash_len * 2.0;
                    let line_thickness = scale.max(1.0);
                    for i in 1..item_count {
                        let line_y = rows_area_y + (i as f32 * phys_item_h);
                        let mut x = 0.0f32;
                        while x < width {
                            let seg_w = dash_len.min(width - x);
                            draw_commands.push(wgpu_api::DrawCommand::Rectangle {
                                rect: wgpu_api::Rect {
                                    x,
                                    y: line_y,
                                    width: seg_w,
                                    height: line_thickness,
                                },
                                color: separator_color_f,
                                radius: 0.0,
                                stroke: None,
                                stroke_width: 0.0,
                            });
                            x += dash_period;
                        }
                    }

                    // P0 FIX: Track whether texture upload actually succeeded.
                    // These variables are declared outside the renderer block so they're
                    // accessible at the content hash commit point below.
                    let mut generation_changed = false;
                    let mut texture_uploaded = false;

                    // FIX (v1.5.5): Draw PipeWire capture frame as a textured quad if available.
                    // Only fetch and upload a new GPU texture when the PipeWire generation counter
                    // has actually changed. The content hash includes the pointer position, so any
                    // mouse movement triggers a re-render — but the underlying frame hasn't changed,
                    // so we reuse the cached GPU texture instead of re-uploading it.
                    //
                    // Before this fix, `replace_cached_texture_from_pixels()` was called on every
                    // redraw, even when only the pointer position changed. This wasted GPU bandwidth
                    // uploading the same frame data repeatedly.
                    if let Some(ref mut renderer) = gpu_context {
                        // P2 FIX: Don't use `0` as a fallback cache identity. When `get_stream_node_id()`
                        // fails due to lock contention, different streams could share the same
                        // cache key (`window-list-capture:<output>:None`), causing cross-window
                        // texture reuse. Skip the cached texture path entirely when node_id
                        // is unavailable — the next frame will retry.
                        let node_id = hovered_stream_idx
                            .and_then(|idx| pipewire_capture.and_then(|s| s.get_stream_node_id(idx)));
                        let cache_key = node_id.map(|nid| format!(
                            "window-list-capture:{:?}:{}",
                            dock.output.id(),
                            nid
                        ));

                        // P2 FIX (generation sync): Read generation before frame retrieval.
                        // After the upload, read it again. Only acknowledge if both values
                        // match — otherwise PipeWire advanced the generation between our
                        // frame fetch and acknowledgment, and we'd skip the newer frame.
                        let gen_before = hovered_stream_idx
                            .and_then(|idx| pipewire_capture
                                .and_then(|service| service.get_stream_generation(idx)));

                        // FIX: Check if this is the first time we've seen this node_id.
                        // New streams start with generation=0, and unwrap_or(0) would make
                        // 0 != 0 false, causing the draw loop to skip the frame fetch entirely.
                        // When the node_id has no prior entry, always treat as changed so the
                        // first frame (even generation=0) gets fetched and uploaded.
                        generation_changed = if let Some(gen) = gen_before {
                            if let Some(nid) = node_id {
                                match popup.last_texture_generation.get(&nid) {
                                    Some(&last_gen) => gen != last_gen,
                                    None => {
                                        // First time seeing this node_id — always fetch.
                                        // This is critical for new streams where generation=0
                                        // would otherwise match the default and be skipped.
                                        true
                                    }
                                }
                            } else {
                                // node_id unavailable — assume changed to avoid stale texture
                                true
                            }
                        } else {
                            // Generation unavailable — assume changed to avoid stale texture
                            true
                        };

                        let texture_id = if !has_valid_stream {
                            // The hovered window has no PipeWire stream — remove any cached
                            // texture so we don't show another window's frame.
                            if let Some(ref ck) = cache_key {
                                renderer.remove_cached_texture(ck);
                            }
                            None
                        } else if generation_changed {
                            // Fetch the latest frame data and upload it, replacing any cached texture.
                            // Use the stream index from matched_windows directly — do NOT use
                            // active_row, which can be changed by the monitor between setting
                            // and fetching, causing the wrong stream's frame to be returned.
                            let mut bgfx_uploaded = false;
                            if let Some(service) = pipewire_capture.as_ref() {
                                let stream_idx = hovered_stream_idx.unwrap();
                                let (orig_w, orig_h) =
                                    service.get_stream_dimensions(stream_idx).unwrap_or((0, 0));
                                // Try raw BGRx upload — no CPU conversion needed.
                                // Upload at original resolution; the GPU stretches the texture
                                // to the destination rect. The BGRx path avoids CPU conversion
                                // entirely, which is the correct pattern for performance.
                                if let Some((w, h, bgrx)) = service.get_stream_frame_bgfx(stream_idx) {
                                    capture_frame_data = Some(CaptureFrameData {
                                        width: w,
                                        height: h,
                                        rgba: bgrx.clone(),
                                        original_width: w,
                                        original_height: h,
                                    });
                                    // Upload BGRx bytes directly — no CPU conversion
                                    if let Some(ref ck) = cache_key {
                                        if renderer.replace_cached_texture_from_bgfx(
                                            ck,
                                            &bgrx,
                                            w,
                                            h,
                                        ).is_some() {
                                            bgfx_uploaded = true;
                                        }
                                    }
                                } else {
                                    // Fall back to RGBA conversion for non-BGRx formats
                                    let frame_data = service
                                        .get_stream_frame(stream_idx, Some(target_frame_w), Some(target_frame_h))
                                        .map(|(w, h, rgba)| CaptureFrameData {
                                            width: w,
                                            height: h,
                                            rgba,
                                            original_width: orig_w,
                                            original_height: orig_h,
                                        });
                                    capture_frame_data = frame_data;
                                }
                            }
                            if !bgfx_uploaded {
                                // Fall back to RGBA upload path if BGRx upload didn't happen
                                if let Some(ref ck) = cache_key {
                                    capture_frame_data.as_ref().and_then(|fd| {
                                        renderer.replace_cached_texture_from_pixels(
                                            ck,
                                            &fd.rgba,
                                            fd.width,
                                            fd.height,
                                        )
                                    })
                                } else {
                                    None
                                }
                            } else {
                                // BGRx was uploaded — get the cached texture
                                cache_key.as_ref().and_then(|ck| renderer.cached_texture(ck))
                            }
                        } else {
                            // Reuse the existing cached texture — frame hasn't changed.
                            cache_key.as_ref().and_then(|ck| renderer.cached_texture(ck))
                        };
                        // FIX: Only acknowledge the generation after a successful upload.
                        // Don't require gen_before == gen_after — for active streams, PipeWire
                        // constantly advances the generation between our pre-read and post-read,
                        // so that check would almost always fail, preventing any acknowledgment.
                        // This causes last_texture_generation to never update, making
                        // generation_changed always true, which means the draw loop always tries
                        // to fetch a new frame. When try_lock() fails briefly, the fetch returns
                        // None and the frame freezes on a stale texture.
                        //
                        // The generation sync check was meant to prevent stale frame caching,
                        // but it causes the opposite problem: preventing ANY frame acknowledgment.
                        // Instead, acknowledge the current generation after a successful upload.
                        // The content hash (which includes the generation) ensures we don't skip
                        // rendering when new frames arrive.
                        if generation_changed {
                            let uploaded = texture_id.is_some();
                            if uploaded {
                                texture_uploaded = true;
                                if let Some(nid) = node_id {
                                    // Acknowledge the generation we read before the fetch.
                                    // Even if PipeWire advanced, we uploaded a valid frame
                                    // and should acknowledge it so the next comparison works.
                                    if let Some(gen) = gen_before {
                                        popup.last_texture_generation.insert(nid, gen);
                                    }
                                }
                            }
                            // If not uploaded, leave generation unacknowledged so the next
                            // frame retries. The content hash check below will also skip
                            // committing last_content_hash when capture_pending is true.
                        }
                        let (source_w, source_h) = capture_frame_data
                            .as_ref()
                            .map(|capture| (capture.original_width, capture.original_height))
                            .filter(|(width, height)| *width > 0 && *height > 0)
                            .or_else(|| {
                                hovered_stream_idx.and_then(|idx| {
                                    pipewire_capture
                                        .and_then(|service| service.get_stream_dimensions(idx))
                                })
                            })
                            .unwrap_or((0, 0));
                        let image_rect = aspect_fit_rect(frame_rect, source_w, source_h);
                        let image_fills_preview_block =
                            image_matches_preview_block(frame_rect, image_rect, 1.0);
                        if let Some(stream_idx) = hovered_stream_idx {
                            tracing::debug!(
                                target: "dock::app::window_list",
                                stream_idx,
                                source_frame_dimensions_px = ?(source_w, source_h),
                                fetched_frame_dimensions_px = ?capture_frame_data
                                    .as_ref()
                                    .map(|capture| (capture.width, capture.height)),
                                preview_target_dimensions_px = ?(target_frame_w, target_frame_h),
                                popup_surface_logical_px = ?(geom.logical_width, geom.logical_height),
                                popup_surface_physical_px = ?(geom.phys_width, geom.phys_height),
                                popup_frame_block_physical_px = ?(
                                    frame_rect.x,
                                    frame_rect.y,
                                    frame_rect.width,
                                    frame_rect.height,
                                ),
                                displayed_image_physical_px = ?(
                                    image_rect.x,
                                    image_rect.y,
                                    image_rect.width,
                                    image_rect.height,
                                ),
                                image_fills_preview_block,
                                texture_available = texture_id.is_some(),
                                "PipeWire window-list preview dimensions"
                            );
                            if !image_fills_preview_block && source_w > 0 && source_h > 0 {
                                tracing::warn!(
                                    target: "dock::app::window_list",
                                    stream_idx,
                                    source_frame_dimensions_px = ?(source_w, source_h),
                                    preview_block_physical_px = ?(
                                        frame_rect.width,
                                        frame_rect.height,
                                    ),
                                    displayed_image_physical_px = ?(
                                        image_rect.width,
                                        image_rect.height,
                                    ),
                                    "PipeWire frame aspect does not match its window-list preview block"
                                );
                            }
                        }
                        if let Some(texture_id) = texture_id {
                            draw_commands.push(wgpu_api::DrawCommand::Rectangle {
                                rect: frame_rect,
                                color: wgpu_api::Color {
                                    r: 0.0,
                                    g: 0.0,
                                    b: 0.0,
                                    a: 1.0,
                                },
                                radius: 0.0,
                                stroke: None,
                                stroke_width: 0.0,
                            });
                            draw_commands.push(wgpu_api::DrawCommand::Image {
                                dest_rect: image_rect,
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
                                    a: 1.0,
                                },
                            });
                        }
                    }

                    // FIX (v1.5.5): Use pooled DMABUF texture instead of allocating a new one each frame.
                    let gpu_success = if let Some(ref mut renderer) = gpu_context {
                        if let (Some(adapter), Some(device)) = (renderer.adapter(), renderer.device()) {
                            match dmabuf_pool.acquire_texture(
                                adapter, device, qh, dmabuf_state,
                                geom.phys_width as u32, geom.phys_height as u32,
                            ) {
                                Ok((texture, export_info, slot_handle)) => {
                                    if renderer.render_to_texture(
                                        &texture, geom.phys_width as u32, geom.phys_height as u32,
                                        1.0, &draw_commands,
                                    ).is_err() {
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
                                                let region =
                                                    compositor_state.wl_compositor().create_region(qh, ());
                                                region.add(0, 0, geom.logical_width, geom.logical_height);
                                                popup.surface.set_input_region(Some(&region));
                                                region.destroy();
// P0 FIX: Don't commit last_content_hash when capture is pending.
                                                // If the PipeWire texture upload failed, the next render should
                                                // retry — but if we commit the content hash, the early-return
                                                // check (line 496) will skip the next render entirely.
                                                let capture_pending = generation_changed && !texture_uploaded;
                                                popup.surface.commit();
                                                if !capture_pending {
                                                    popup.last_content_hash = content_hash;
                                                }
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
                        tracing::warn!("GPU rendering failed for window list popup; skipping frame");
                    }
                } else if let Some(popup) = dock.window_list_popup.take() {
                    popup.surface.attach(None, 0, 0);
                    popup.surface.commit();
                }
            } else if let Some(popup) = dock.window_list_popup.take() {
                popup.surface.attach(None, 0, 0);
                popup.surface.commit();
            }
        } else if let Some(popup) = dock.window_list_popup.take() {
            popup.surface.attach(None, 0, 0);
            popup.surface.commit();
        }
    } else if let Some(popup) = dock.window_list_popup.take() {
        popup.surface.attach(None, 0, 0);
        popup.surface.commit();
    }
}

fn aspect_fit_rect(
    container: wgpu_api::Rect,
    source_width: u32,
    source_height: u32,
) -> wgpu_api::Rect {
    if source_width == 0
        || source_height == 0
        || container.width <= 0.0
        || container.height <= 0.0
    {
        return container;
    }

    let scale = (container.width / source_width as f32)
        .min(container.height / source_height as f32);
    let width = source_width as f32 * scale;
    let height = source_height as f32 * scale;

    wgpu_api::Rect {
        x: container.x + (container.width - width) / 2.0,
        y: container.y + (container.height - height) / 2.0,
        width,
        height,
    }
}

fn preview_frame_rect(width: f32, height: f32, border: f32) -> wgpu_api::Rect {
    let border = border.max(0.0);
    wgpu_api::Rect {
        x: border,
        y: border,
        width: (width - border * 2.0).max(1.0),
        height: (height - border * 2.0).max(1.0),
    }
}

fn frame_target_dimensions(frame_rect: wgpu_api::Rect) -> (u32, u32) {
    (
        frame_rect.width.ceil().max(1.0) as u32,
        frame_rect.height.ceil().max(1.0) as u32,
    )
}

fn image_matches_preview_block(
    frame_rect: wgpu_api::Rect,
    image_rect: wgpu_api::Rect,
    tolerance_px: f32,
) -> bool {
    (frame_rect.width - image_rect.width).abs() <= tolerance_px
        && (frame_rect.height - image_rect.height).abs() <= tolerance_px
}

fn hovered_row_for_popup(
    pointer_x: f64,
    pointer_y: f64,
    popup_x: f64,
    popup_width: f64,
    anchor_y: f64,
    row_height: f64,
    item_count: usize,
) -> usize {
    if item_count == 0 || row_height <= 0.0 {
        return 0;
    }

    let last_row = item_count - 1;
    let rows_top = anchor_y - row_height * item_count as f64;
    let pointer_inside_x = pointer_x >= popup_x && pointer_x < popup_x + popup_width;

    if pointer_inside_x && pointer_y >= rows_top && pointer_y < anchor_y {
        (((pointer_y - rows_top) / row_height).floor() as usize).min(last_row)
    } else if pointer_y < rows_top {
        0
    } else {
        last_row
    }
}

fn frame_height_for_dimensions(
    popup_width: i32,
    border: f32,
    dimensions: Option<(u32, u32)>,
    fallback_height: i32,
) -> i32 {
    let Some((width, height)) = dimensions.filter(|(width, height)| *width > 0 && *height > 0)
    else {
        return fallback_height;
    };

    let frame_inner_width = (popup_width as f32 - border).max(1.0);
    let aspect = width as f32 / height as f32;
    (frame_inner_width / aspect + border).ceil() as i32
}

#[cfg(test)]
mod tests {
    use super::{
        aspect_fit_rect, frame_height_for_dimensions, frame_target_dimensions,
        hovered_row_for_popup, image_matches_preview_block, preview_frame_rect,
    };
    use wgpu_api::Rect;

    #[test]
    fn preview_fits_entire_source_without_cropping() {
        let fitted = aspect_fit_rect(
            Rect {
                x: 4.0,
                y: 8.0,
                width: 160.0,
                height: 90.0,
            },
            4,
            3,
        );

        assert_eq!(fitted.x, 24.0);
        assert_eq!(fitted.y, 8.0);
        assert_eq!(fitted.width, 120.0);
        assert_eq!(fitted.height, 90.0);
    }

    #[test]
    fn preview_uses_full_rectangle_when_source_dimensions_are_unknown() {
        let container = Rect {
            x: 4.0,
            y: 8.0,
            width: 160.0,
            height: 90.0,
        };

        assert_eq!(aspect_fit_rect(container, 0, 0), container);
    }

    #[test]
    fn hovered_popup_row_does_not_depend_on_preview_frame_height() {
        let row_height = 40.0;
        let item_count = 3;
        let anchor_y = 0.0;
        let rows_top = anchor_y - row_height * item_count as f64;
        let pointer_y = rows_top + row_height * 1.5;

        assert_eq!(
            hovered_row_for_popup(100.0, pointer_y, 0.0, 200.0, anchor_y, row_height, item_count),
            1
        );
    }

    #[test]
    fn preview_frame_height_uses_the_selected_stream_aspect_ratio() {
        let width = 420;
        let border = 8.0;
        let selected_dimensions = Some((1200, 900));
        let frame_height = frame_height_for_dimensions(width, border, selected_dimensions, 240);
        let container = Rect {
            x: 4.0,
            y: 8.0,
            width: width as f32 - border,
            height: frame_height as f32 - border,
        };

        assert_eq!(frame_height, 317);
        let fitted = aspect_fit_rect(container, 1200, 900);
        assert!((fitted.x - container.x).abs() < 0.01);
        assert!((fitted.y - container.y).abs() < 0.01);
        assert!((fitted.width - container.width).abs() < 0.01);
        assert!((fitted.height - container.height).abs() < 0.01);
    }

    #[test]
    fn preview_target_dimensions_use_physical_block_size_at_output_scale() {
        let logical_block = preview_frame_rect(320.0, 184.0, 4.0);
        let physical_block = preview_frame_rect(640.0, 368.0, 8.0);

        assert_eq!(frame_target_dimensions(logical_block), (312, 176));
        assert_eq!(frame_target_dimensions(physical_block), (624, 352));
    }

    #[test]
    fn preview_image_matches_block_when_block_uses_source_aspect_ratio() {
        let dimensions = Some((1920, 1080));
        let frame_height = frame_height_for_dimensions(320, 8.0, dimensions, 240);
        let block = preview_frame_rect(320.0, frame_height as f32, 4.0);
        let image = aspect_fit_rect(block, 1920, 1080);

        assert!(image_matches_preview_block(block, image, 1.0));
    }
}
