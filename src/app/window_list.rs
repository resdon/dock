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

use smithay_client_toolkit::shell::WaylandSurface;

use crate::config::{DockConfig, PopupBorderStyle};
use crate::models::system::{AppId, WindowId};
use crate::models::{AudioSnapshot, AudioStream, MAX_STREAM_VOLUME};
use crate::services::browser_tabs::{BrowserTab, BrowserTabsBridge};
use crate::services::pipewire_capture::PipewireCaptureService;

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

use super::draw::{DrawFrameData, RenderResources};
use super::popup_layout::{
    include_shaped_line_count, row_index_at_y, total_row_height, window_list_font_size,
    window_list_rows, window_list_text_width, WrappedPopupRow,
};

const WINDOW_LIST_AUDIO_CONTROL_HEIGHT: i32 = 24;
const WINDOW_LIST_AUDIO_TRACK_HEIGHT: f32 = 4.0;
const WINDOW_LIST_AUDIO_LABEL_WIDTH: f32 = 38.0;
const WINDOW_LIST_AUDIO_MUTE_ICON_SIZE: f32 = 16.0;
const WINDOW_LIST_AUDIO_MUTE_ICON_GAP: f32 = 8.0;
const WINDOW_LIST_AUDIO_MUTE_TEXTURE: &str = "window-list-audio-unmuted";
const WINDOW_LIST_AUDIO_MUTED_TEXTURE: &str = "window-list-audio-muted";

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
    frame: &DrawFrameData<'_>,
    resources: RenderResources<'_>,
    interaction: &crate::types::InteractionState,
    window_list_state: &WindowListState,
    pipewire_capture: Option<&std::sync::Arc<PipewireCaptureService>>,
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
            let browser_tabs = browser_tabs_for_app(frame.browser_tabs, target_app_id);
            let has_browser_tabs = !browser_tabs.is_empty();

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
                                    service.find_stream_by_title(
                                        &w.title,
                                        &used_streams,
                                        Some(window_id),
                                        &app_id_str,
                                    )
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
                                    .find(|(t, app_id, _)| {
                                        *t == entry.0.title && *app_id == entry.0.app_id
                                    })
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
                let is_vertical = crate::app::dock_layout::is_vertical(&frame.config.anchor);
                let dock_axis_length = if is_vertical {
                    frame.phys_height as i32
                } else {
                    frame.phys_width as i32
                };
                let total_icons_width = total_apps as i32 * icon_base_size
                    + (total_apps as i32 - 1).max(0) * icon_spacing;
                let start_x_offset = (dock_axis_length - total_icons_width) / 2;

                let anchor_axis = if total_apps > 0 {
                    let pin_x =
                        start_x_offset + target_index as i32 * (icon_base_size + icon_spacing);
                    pin_x + icon_base_size / 2
                } else {
                    dock_axis_length / 2
                };
                let (anchor_x, anchor_y) = if is_vertical {
                    (0, anchor_axis)
                } else {
                    (anchor_axis, 0)
                };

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

                // Use config values for popup dimensions
                let popup_width = frame.config.popup_width as i32;
                let browser_tab_titles: Vec<String> = browser_tabs
                    .iter()
                    .map(|tab| browser_tab_row_title(&tab.title, tab.active))
                    .collect();
                let row_titles: Vec<&str> = if has_browser_tabs {
                    browser_tab_titles.iter().map(String::as_str).collect()
                } else if use_matched {
                    matched_windows
                        .iter()
                        .map(|(window, _)| window.title.as_str())
                        .collect()
                } else {
                    synthetic_windows
                        .iter()
                        .map(|window| window.title.as_str())
                        .collect()
                };
                let row_process_ids: Vec<Option<u32>> = if has_browser_tabs {
                    vec![None; row_titles.len()]
                } else if use_matched {
                    matched_windows
                        .iter()
                        .map(|(window, _)| window.process_id.map(|process_id| process_id.0))
                        .collect()
                } else if app_windows.len() == 1 {
                    vec![app_windows[0].process_id.map(|process_id| process_id.0)]
                } else {
                    vec![None; row_titles.len()]
                };
                let popup_font_family = gpu_context
                    .as_deref_mut()
                    .and_then(super::popup_font::register);
                let row_audio_streams = if has_browser_tabs {
                    vec![Vec::new(); row_titles.len()]
                } else {
                    audio_streams_for_windows(
                        frame.audio_snapshot,
                        target_app_id,
                        &row_titles,
                        &row_process_ids,
                    )
                };
                let audio_control_counts: Vec<usize> = if has_browser_tabs {
                    vec![1; row_titles.len()]
                } else {
                    row_audio_streams.iter().map(Vec::len).collect()
                };
                let has_audio_controls = audio_control_counts.iter().any(|count| *count > 0);
                let (audio_unmuted_icon, audio_muted_icon) = if has_audio_controls {
                    ensure_audio_mute_textures(gpu_context.as_deref_mut())
                } else {
                    (None, None)
                };
                let popup_rows = window_list_rows_for_display_with_audio_counts(
                    &row_titles,
                    frame.config,
                    scale,
                    &audio_control_counts,
                    gpu_context.as_deref_mut(),
                );
                let rows_logical_h = total_row_height(&popup_rows);

                let total_phys_w = (popup_width as f32 * scale).round() as i32;
                let max_x = (frame.phys_width as i32 - total_phys_w).max(0);
                let menu_x = match frame.config.anchor {
                    crate::config::DockAnchor::Left => frame.phys_width as i32,
                    crate::config::DockAnchor::Right => -total_phys_w,
                    crate::config::DockAnchor::Top | crate::config::DockAnchor::Bottom => {
                        (anchor_x - total_phys_w / 2).clamp(0, max_x)
                    }
                };
                let popup_x_logical = menu_x as f64 / frame.dock_scale;
                let anchor_y_logical = anchor_y as f64 / frame.dock_scale;
                let (pointer_x, pointer_y) = crate::app::dock_layout::pointer_to_surface(
                    interaction.pointer_position.x as f32,
                    interaction.pointer_position.y as f32,
                    dock.width as f32,
                    &frame.config.anchor,
                );
                let layout_row = hovered_row_for_popup(
                    pointer_x as f64,
                    pointer_y as f64,
                    popup_x_logical,
                    popup_width as f64,
                    anchor_y_logical,
                    &popup_rows,
                );
                let layout_stream_idx = if has_browser_tabs {
                    matched_windows
                        .iter()
                        .find_map(|(_, stream_idx)| *stream_idx)
                } else {
                    matched_windows
                        .get(layout_row)
                        .and_then(|(_, stream_idx)| *stream_idx)
                };
                let layout_node_id = layout_stream_idx.and_then(|stream_idx| {
                    pipewire_capture.and_then(|service| service.get_stream_node_id(stream_idx))
                });
                let active_frame_dimensions = layout_stream_idx.and_then(|stream_idx| {
                    pipewire_capture
                        .and_then(|service| service.get_stream_active_frame_dimensions(stream_idx))
                });
                let last_captured_dimensions = layout_stream_idx.and_then(|stream_idx| {
                    pipewire_capture
                        .and_then(|service| service.get_stream_frame_dimensions(stream_idx))
                });
                let cached_texture_exists = layout_node_id.is_some_and(|node_id| {
                    let cache_key = format!("window-list-capture:{:?}:{node_id}", dock.output.id());
                    gpu_context.as_ref().is_some_and(|renderer| {
                        cached_preview_texture_id(renderer, &cache_key).is_some()
                    })
                });
                // Negotiated dimensions alone must not create a placeholder. Use
                // retained dimensions only if a matching uploaded texture exists.
                let frame_dimensions = preview_dimensions(
                    active_frame_dimensions,
                    last_captured_dimensions,
                    cached_texture_exists,
                );
                let frame_logical_h = frame_height_for_dimensions(
                    popup_width,
                    frame.config.popup_frame_border as f32 * 2.0,
                    frame_dimensions,
                )
                .min(frame.config.popup_frame_height as i32);

                // Total popup height: capture frame plus text-sized rows.
                let total_logical_h = frame_logical_h + rows_logical_h;
                let total_phys_h = (total_logical_h as f32 * scale).round() as i32;

                let menu_y = match frame.config.anchor {
                    crate::config::DockAnchor::Bottom => anchor_y - total_phys_h,
                    crate::config::DockAnchor::Top => frame.phys_height as i32,
                    crate::config::DockAnchor::Left | crate::config::DockAnchor::Right => {
                        anchor_y - total_phys_h / 2
                    }
                };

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
                        if should_log_window_list_warning("subcompositor-unavailable", true, 0) {
                            tracing::warn!("Subcompositor not available; popup rendering degraded");
                        }
                        return;
                    };
                    should_log_window_list_warning("subcompositor-unavailable", false, 0);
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

                should_log_window_list_warning("popup-not-initialized", false, 0);
                let Some(popup) = dock.window_list_popup.as_mut() else {
                    if should_log_window_list_warning("popup-not-initialized", true, 0) {
                        tracing::warn!("Window list popup not initialized");
                    }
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
                    let (pointer_x, pointer_y) = crate::app::dock_layout::pointer_to_surface(
                        interaction.pointer_position.x as f32,
                        interaction.pointer_position.y as f32,
                        dock.width as f32,
                        &frame.config.anchor,
                    );
                    let local_ptr_x = (pointer_x as f64 - popup_x_logical).round() as i32;
                    let local_ptr_y = (pointer_y as f64 - popup_y_logical).round() as i32;

                    // Frame area is at the top of the popup, rows below it.
                    let item_count_usize = popup_rows.len();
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
                        row_index_at_y(local_ptr_y - frame_logical_h, &popup_rows)
                            .map_or(0, |index| index as i32)
                    } else if local_ptr_y < frame_logical_h {
                        // Cursor is in the frame area — default to row 0
                        0
                    } else {
                        // Cursor is below the popup — clamp to last row
                        item_count_usize.saturating_sub(1) as i32
                    };
                    let close_size = (frame.config.popup_close_button_size as f32
                        * frame.dock_scale as f32)
                        .round() as i32;
                    let close_margin = (frame.config.popup_close_button_margin as f32
                        * frame.dock_scale as f32)
                        .round() as i32;
                    let close_x = geom.phys_width - close_size - close_margin;
                    let frame_close_button = preview_close_button_rect(
                        geom.phys_width as f32,
                        (frame_logical_h as f32 * frame.dock_scale as f32).round(),
                        close_size as f32,
                        close_margin as f32,
                    );
                    let pointer_phys_x = (local_ptr_x as f32 * frame.dock_scale as f32).round();
                    let pointer_phys_y = (local_ptr_y as f32 * frame.dock_scale as f32).round();
                    let hovered_frame_close = frame_close_button.is_some_and(|rect| {
                        preview_close_button_contains(rect, pointer_phys_x, pointer_phys_y)
                    });
                    let hovered_close = if hovered_item >= 0 {
                        let frame_phys_h =
                            (frame_logical_h as f32 * frame.dock_scale as f32).round() as i32;
                        let logical_row_top: i32 = popup_rows
                            .iter()
                            .take(hovered_item as usize)
                            .map(|row| row.height)
                            .sum();
                        let logical_row_bottom =
                            logical_row_top + popup_rows[hovered_item as usize].height;
                        let top = frame_phys_h
                            + (logical_row_top as f32 * frame.dock_scale as f32).round() as i32;
                        let bottom = frame_phys_h
                            + (logical_row_bottom as f32 * frame.dock_scale as f32).round() as i32;
                        let close_y = top + (bottom - top - close_size) / 2;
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
                    let hovered_stream_idx: Option<usize> = if has_browser_tabs {
                        matched_windows
                            .iter()
                            .find_map(|(_, stream_idx)| *stream_idx)
                    } else if use_matched && (hovered_item as usize) < matched_windows.len() {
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
                    for (index, title) in row_titles.iter().enumerate() {
                        for byte in title.bytes() {
                            content_hash = content_hash.wrapping_mul(41).wrapping_add(byte as u64);
                        }
                        content_hash = content_hash.wrapping_mul(41).wrapping_add(
                            row_process_ids
                                .get(index)
                                .copied()
                                .flatten()
                                .unwrap_or_default() as u64,
                        );
                        if let Some(tab) = browser_tabs.get(index) {
                            content_hash = browser_tab_render_hash(content_hash, tab);
                        }
                    }
                    for stream in frame.audio_snapshot.streams.iter().filter(|stream| {
                        !has_browser_tabs && audio_stream_matches_application(stream, target_app_id)
                    }) {
                        content_hash = content_hash
                            .wrapping_mul(33)
                            .wrapping_add(stream.id as u64)
                            .wrapping_add(stream.volume.to_bits() as u64)
                            .wrapping_add(stream.muted as u64);
                        for byte in stream
                            .name
                            .bytes()
                            .chain(stream.application_id.as_deref().unwrap_or_default().bytes())
                            .chain(stream.window_title.as_deref().unwrap_or_default().bytes())
                        {
                            content_hash = content_hash.wrapping_mul(37).wrapping_add(byte as u64);
                        }
                        content_hash = content_hash
                            .wrapping_mul(37)
                            .wrapping_add(stream.process_id.unwrap_or_default() as u64);
                    }
                    content_hash = content_hash
                        .wrapping_mul(37)
                        .wrapping_add(hovered_item as u64);

                    // FIX (v1.5.5): Include the rounded pointer position so that mouse movement
                    // within the popup always triggers a re-render. This prevents the highlight
                    // from freezing when the captured window is static and the generation counter
                    // does not increment.
                    //
                    // The pointer position is already rounded to i32 (local_ptr_x, local_ptr_y),
                    // so sub-pixel movements within the same pixel don't trigger renders.
                    content_hash = content_hash
                        .wrapping_mul(43)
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
                    let (capture_generation, gen_available) =
                        if let Some(stream_idx) = hovered_stream_idx {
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
                    content_hash = content_hash
                        .wrapping_mul(41)
                        .wrapping_add(capture_generation);
                    content_hash = content_hash.wrapping_mul(43).wrapping_add(
                        frame_dimensions.map_or(0, |(width, height)| {
                            (u64::from(width) << 32) | u64::from(height)
                        }),
                    );
                    for byte in frame.config.popup_bg_color.bytes() {
                        content_hash = content_hash.wrapping_mul(43).wrapping_add(byte as u64);
                    }
                    content_hash = content_hash
                        .wrapping_mul(47)
                        .wrapping_add(frame.config.popup_bg_alpha.to_bits() as u64);
                    for color in [
                        &frame.config.popup_text_color,
                        &frame.config.popup_border_color,
                        &frame.config.popup_hover_border_color,
                        &frame.config.popup_close_button_color,
                        &frame.config.popup_close_button_hover_color,
                        &frame.config.popup_frame_bg_color,
                    ] {
                        for byte in color.bytes() {
                            content_hash = content_hash.wrapping_mul(47).wrapping_add(byte as u64);
                        }
                    }
                    for value in [
                        frame.config.popup_frame_height,
                        frame.config.popup_width,
                        frame.config.popup_row_height,
                        frame.config.popup_font_size,
                        frame.config.popup_row_padding,
                        frame.config.popup_text_padding,
                        frame.config.popup_text_truncate,
                        frame.config.popup_dash_gap,
                        frame.config.popup_frame_border,
                        frame.config.popup_close_button_size,
                        frame.config.popup_close_button_margin,
                        frame.config.popup_close_button_radius,
                        frame.config.popup_border_thickness,
                        frame.config.popup_hover_border_thickness,
                        frame.config.popup_hover_border_inset,
                    ] {
                        content_hash = content_hash.wrapping_mul(53).wrapping_add(value as u64);
                    }
                    content_hash = content_hash
                        .wrapping_mul(59)
                        .wrapping_add(frame.config.popup_close_button_alpha.to_bits() as u64)
                        .wrapping_add(frame.config.popup_frame_bg_alpha.to_bits() as u64)
                        .wrapping_add(frame.config.popup_window_list_text_scale.to_bits() as u64)
                        .wrapping_add(frame.config.popup_window_list_text_offset_y as i64 as u64)
                        .wrapping_add(match &frame.config.popup_border_style {
                            PopupBorderStyle::Full => 1,
                            PopupBorderStyle::Dashes => 2,
                            PopupBorderStyle::None => 3,
                        });

                    // FIX (v1.5.5): Skip rendering if the content hash matches the previous frame.
                    // This avoids rebuilding draw commands, replacing GPU textures, creating
                    // new DMABUF buffers, and committing the surface when nothing changed.
                    //
                    // But always render when the generation counter was unavailable, to avoid
                    // freezing the popup on a stale hash. This safeguard ensures the popup
                    // never freezes even under heavy mutex contention.
                    if gen_available && popup.last_content_hash == content_hash {
                        if crate::diagnostics::pipewire_debug_enabled() {
                            let hovered_title = row_titles.get(hovered_item as usize).copied();
                            let signature = pipewire_preview_debug_signature(
                                &[
                                    hovered_item as i64 as u64,
                                    layout_row as u64,
                                    layout_stream_idx.map_or(u64::MAX, |index| index as u64),
                                    hovered_stream_idx.map_or(u64::MAX, |index| index as u64),
                                    frame_dimensions
                                        .map_or(0, |(w, h)| (u64::from(w) << 32) | u64::from(h)),
                                    frame_logical_h as u64,
                                    geom.phys_width as u64,
                                    geom.phys_height as u64,
                                    has_valid_stream as u64,
                                    0,
                                ],
                                target_app_id,
                                hovered_title,
                                "unchanged",
                            );
                            if should_log_pipewire_preview_debug("skipped", signature) {
                                crate::diagnostics::pipewire_debug(format_args!(
                                    "window-list preview skipped unchanged app_id={} window={hovered_title:?} hovered_row={hovered_item} layout_row={layout_row} layout_stream={layout_stream_idx:?} hovered_stream={hovered_stream_idx:?} captured_dimensions={frame_dimensions:?} preview_block_logical={}x{} popup_surface_physical={}x{} generation={capture_generation} generation_available={gen_available} content_hash={content_hash:016x}",
                                    target_app_id,
                                    geom.logical_width,
                                    frame_logical_h,
                                    geom.phys_width,
                                    geom.phys_height
                                ));
                            }
                        }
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
                    let height = geom.phys_height as f32;
                    let item_count = popup_rows.len();

                    // Parse colors from config
                    let background_color = DockConfig::parse_hex_color(&config.popup_bg_color);
                    let text_color = DockConfig::parse_hex_color(&config.popup_text_color);
                    let border_color = DockConfig::parse_hex_color(&config.popup_border_color);
                    let frame_background_color =
                        DockConfig::parse_hex_color(&config.popup_frame_bg_color);
                    let hover_border_color =
                        DockConfig::parse_hex_color(&config.popup_hover_border_color);
                    let close_button_color =
                        DockConfig::parse_hex_color(&config.popup_close_button_color);
                    let close_button_hover_color =
                        DockConfig::parse_hex_color(&config.popup_close_button_hover_color);

                    draw_commands.push(wgpu_api::DrawCommand::Rectangle {
                        rect: wgpu_api::Rect::new(0.0, 0.0, width, height),
                        color: wgpu_api::Color {
                            r: background_color.0 as f32 / 255.0,
                            g: background_color.1 as f32 / 255.0,
                            b: background_color.2 as f32 / 255.0,
                            a: config.popup_bg_alpha,
                        },
                        radius: 0.0,
                        stroke: None,
                        stroke_width: 0.0,
                    });

                    // Calculate frame and rows area
                    let rows_area_y = frame_phys_h;
                    let mut logical_row_top = 0;

                    // FIX (v1.5.5): Draw window rows first, before the expensive PipeWire frame
                    // fetch. The dashed perimeter highlight must render immediately when switching
                    // hovered rows — it should not be delayed by frame mutex locks, RGBA
                    // conversion, or GPU texture upload.
                    //
                    // Before this fix, the PipeWire frame fetch ran before the window rows were
                    // drawn. When switching hovered rows, the highlight was delayed by the time
                    // it took to acquire mutex locks, convert the frame to RGBA, and upload the
                    // texture to the GPU — causing a visible 1-second lag on hover.
                    for (i, row) in popup_rows.iter().take(item_count).enumerate() {
                        let logical_row_bottom = logical_row_top + row.height;
                        let item_top = rows_area_y + (logical_row_top as f32 * scale).round();
                        let item_bottom = rows_area_y + (logical_row_bottom as f32 * scale).round();
                        let item_h = item_bottom - item_top;
                        let audio_control_count = audio_control_counts.get(i).copied().unwrap_or(0);

                        if pointer_on_row && i == hovered_item as usize {
                            let highlight_color = wgpu_api::Color {
                                r: hover_border_color.0 as f32 / 255.0,
                                g: hover_border_color.1 as f32 / 255.0,
                                b: hover_border_color.2 as f32 / 255.0,
                                a: 1.0,
                            };
                            let thickness =
                                (config.popup_hover_border_thickness as f32 * scale).max(1.0);
                            let dash_length = (config.popup_dash_gap.max(1) as f32 * scale)
                                .round()
                                .max(1.0);
                            let dash_period = dash_length * 2.0;
                            let inset = config.popup_hover_border_inset as f32 * scale;
                            let row_left = inset;
                            let row_right = (width - thickness - inset).max(row_left);
                            let top = item_top + inset;
                            let bottom = (item_top + item_h - thickness - inset).max(top);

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
                        let text_font_size = window_list_font_size(config) * scale;
                        let text_area_height = item_h
                            - audio_control_count as f32
                                * WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f32
                                * scale;
                        let single_line_y = item_top
                            + text_area_height / 2.0
                            + config.popup_window_list_text_offset_y as f32 * scale;
                        let text_y = single_line_y
                            - (row.line_count.saturating_sub(1) as f32 * text_font_size * 1.2
                                / 2.0);
                        let text_x = config.popup_text_padding as f32 * scale;

                        draw_commands.push(window_list_title_text_command(
                            wgpu_api::Point::new(text_x, text_y),
                            row.text.clone(),
                            text_font_size,
                            wgpu_api::Color {
                                r: text_color.0 as f32 / 255.0,
                                g: text_color.1 as f32 / 255.0,
                                b: text_color.2 as f32 / 255.0,
                                a: 1.0,
                            },
                            0.0,
                            popup_font_family,
                        ));

                        if !has_browser_tabs {
                            for (control_index, stream) in
                                row_audio_streams.get(i).into_iter().flatten().enumerate()
                            {
                                let controls_below =
                                    audio_control_count.saturating_sub(control_index + 1);
                                let control_bottom = item_bottom
                                    - controls_below as f32
                                        * WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f32
                                        * scale;
                                append_window_list_audio_control(
                                    &mut draw_commands,
                                    stream,
                                    AudioControlStyle {
                                        config,
                                        popup_width: width,
                                        item_bottom: control_bottom,
                                        scale,
                                        text_color,
                                        font_family: popup_font_family,
                                        unmuted_icon: audio_unmuted_icon,
                                        muted_icon: audio_muted_icon,
                                    },
                                    control_index,
                                    audio_control_count,
                                );
                            }
                        }
                        if let Some(tab) = browser_tabs.get(i) {
                            append_browser_tab_audio_control(
                                &mut draw_commands,
                                tab,
                                AudioControlStyle {
                                    config,
                                    popup_width: width,
                                    item_bottom,
                                    scale,
                                    text_color,
                                    font_family: popup_font_family,
                                    unmuted_icon: audio_unmuted_icon,
                                    muted_icon: audio_muted_icon,
                                },
                            );
                        }

                        // Draw the close button.
                        let close_btn_size =
                            (config.popup_close_button_size as f32 * scale).round();
                        let close_margin =
                            (config.popup_close_button_margin as f32 * scale).round();
                        let close_btn_x = width - close_btn_size - close_margin;
                        let close_btn_y = item_top + (item_h - close_btn_size) / 2.0;
                        let close_btn_radius = (config.popup_close_button_radius as f32 * scale)
                            .min(close_btn_size / 2.0);
                        let close_is_hovered = hovered_close && i == hovered_item as usize;
                        let close_color = if close_is_hovered {
                            close_button_hover_color
                        } else {
                            close_button_color
                        };
                        draw_commands.push(wgpu_api::DrawCommand::Rectangle {
                            rect: wgpu_api::Rect {
                                x: close_btn_x,
                                y: close_btn_y,
                                width: close_btn_size,
                                height: close_btn_size,
                            },
                            color: wgpu_api::Color {
                                r: close_color.0 as f32 / 255.0,
                                g: close_color.1 as f32 / 255.0,
                                b: close_color.2 as f32 / 255.0,
                                a: config.popup_close_button_alpha,
                            },
                            radius: close_btn_radius,
                            stroke: None,
                            stroke_width: 0.0,
                        });
                        logical_row_top = logical_row_bottom;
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
                    let mut logical_separator_y = 0;
                    for row in popup_rows.iter().take(item_count.saturating_sub(1)) {
                        logical_separator_y += row.height;
                        let line_y = rows_area_y + (logical_separator_y as f32 * scale).round();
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
                    let mut texture_needs_upload = false;
                    let mut texture_uploaded = false;
                    let mut frame_upload_path = "not_attempted";

                    // Draw PipeWire capture frames as textured quads. Fetch a new frame when its
                    // generation changes or the renderer no longer has the cached texture. Pointer
                    // movement alone reuses a valid cached texture instead of re-uploading it.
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
                        let node_id = hovered_stream_idx.and_then(|idx| {
                            pipewire_capture.and_then(|s| s.get_stream_node_id(idx))
                        });
                        let cache_key = node_id.map(|nid| {
                            format!("window-list-capture:{:?}:{}", dock.output.id(), nid)
                        });

                        // P2 FIX (generation sync): Read generation before frame retrieval.
                        // After the upload, read it again. Only acknowledge if both values
                        // match — otherwise PipeWire advanced the generation between our
                        // frame fetch and acknowledgment, and we'd skip the newer frame.
                        let gen_before = hovered_stream_idx.and_then(|idx| {
                            pipewire_capture.and_then(|service| service.get_stream_generation(idx))
                        });

                        // FIX: Check if this is the first time we've seen this node_id.
                        // New streams start with generation=0, and unwrap_or(0) would make
                        // 0 != 0 false, causing the draw loop to skip the frame fetch entirely.
                        // When the node_id has no prior entry, always treat as changed so the
                        // first frame (even generation=0) gets fetched and uploaded.
                        let generation_changed = if let Some(gen) = gen_before {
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
                        let last_uploaded_generation = node_id
                            .and_then(|nid| popup.last_texture_generation.get(&nid).copied());

                        let cached_texture_exists = cache_key
                            .as_deref()
                            .is_some_and(|key| cached_preview_texture_id(renderer, key).is_some());
                        texture_needs_upload =
                            should_upload_preview_frame(generation_changed, cached_texture_exists);

                        let texture_id = if !has_valid_stream {
                            // The hovered window has no PipeWire stream — remove any cached
                            // texture so we don't show another window's frame.
                            if let Some(ref ck) = cache_key {
                                renderer.remove_cached_texture(ck);
                            }
                            None
                        } else if texture_needs_upload {
                            // Fetch the latest frame data and upload it, replacing any cached texture.
                            // Use the stream index from matched_windows directly — do NOT use
                            // active_row, which can be changed by the monitor between setting
                            // and fetching, causing the wrong stream's frame to be returned.
                            let mut bgfx_uploaded = false;
                            if let Some(service) = pipewire_capture.as_ref() {
                                let stream_idx = hovered_stream_idx.unwrap();
                                frame_upload_path = "BGRx fetch";
                                let (orig_w, orig_h) =
                                    service.get_stream_dimensions(stream_idx).unwrap_or((0, 0));
                                // Try raw BGRx upload — no CPU conversion needed.
                                // Upload at original resolution; the GPU stretches the texture
                                // to the destination rect. The BGRx path avoids CPU conversion
                                // entirely, which is the correct pattern for performance.
                                if let Some((w, h, bgrx)) =
                                    service.get_stream_frame_bgfx(stream_idx)
                                {
                                    capture_frame_data = Some(CaptureFrameData {
                                        width: w,
                                        height: h,
                                        rgba: bgrx.clone(),
                                        original_width: w,
                                        original_height: h,
                                    });
                                    // Upload BGRx bytes directly — no CPU conversion
                                    if let Some(ref ck) = cache_key {
                                        if renderer
                                            .replace_cached_texture_from_bgfx(ck, &bgrx, w, h)
                                            .is_some()
                                        {
                                            bgfx_uploaded = true;
                                        }
                                    }
                                } else {
                                    // Fall back to RGBA conversion for non-BGRx formats
                                    frame_upload_path = "RGBA fetch";
                                    let frame_data = service
                                        .get_stream_frame(
                                            stream_idx,
                                            Some(target_frame_w),
                                            Some(target_frame_h),
                                        )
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
                                frame_upload_path = if capture_frame_data.is_some() {
                                    "RGBA upload"
                                } else {
                                    "no frame data"
                                };
                                if let Some(ref ck) = cache_key {
                                    capture_frame_data.as_ref().and_then(|fd| {
                                        renderer.replace_cached_texture_from_pixels(
                                            ck, &fd.rgba, fd.width, fd.height,
                                        )
                                    })
                                } else {
                                    None
                                }
                            } else {
                                // BGRx was uploaded — get the cached texture
                                cache_key
                                    .as_ref()
                                    .and_then(|ck| renderer.cached_texture(ck))
                            }
                        } else {
                            // Reuse the existing cached texture — frame hasn't changed.
                            cache_key
                                .as_ref()
                                .and_then(|ck| renderer.cached_texture(ck))
                        };
                        let texture_id = if has_valid_stream {
                            select_preview_texture(
                                texture_id,
                                cache_key
                                    .as_deref()
                                    .and_then(|key| cached_preview_texture_id(renderer, key)),
                            )
                        } else {
                            texture_id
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
                        if texture_needs_upload {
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
                                    pipewire_capture.and_then(|service| {
                                        service.get_stream_frame_dimensions(idx)
                                    })
                                })
                            })
                            .unwrap_or((0, 0));
                        let image_rect = aspect_fit_rect(frame_rect, source_w, source_h);
                        let image_fills_preview_block =
                            image_matches_preview_block(frame_rect, image_rect, 1.0);
                        let preview_texture_drawable =
                            preview_texture_is_drawable(texture_id.is_some(), frame_rect);
                        if crate::diagnostics::pipewire_debug_enabled() {
                            let hovered_title = row_titles.get(hovered_item as usize).copied();
                            let fetched_dimensions = capture_frame_data
                                .as_ref()
                                .map(|capture| (capture.width, capture.height));
                            let signature = pipewire_preview_debug_signature(
                                &[
                                    hovered_item as i64 as u64,
                                    layout_row as u64,
                                    layout_stream_idx.map_or(u64::MAX, |index| index as u64),
                                    hovered_stream_idx.map_or(u64::MAX, |index| index as u64),
                                    node_id.map_or(u64::MAX, u64::from),
                                    frame_dimensions
                                        .map_or(0, |(w, h)| (u64::from(w) << 32) | u64::from(h)),
                                    u64::from(source_w) << 32 | u64::from(source_h),
                                    u64::from(target_frame_w) << 32 | u64::from(target_frame_h),
                                    frame_rect.width.to_bits() as u64,
                                    frame_rect.height.to_bits() as u64,
                                    image_rect.width.to_bits() as u64,
                                    image_rect.height.to_bits() as u64,
                                    cached_texture_exists as u64,
                                    texture_id.is_some() as u64,
                                    preview_texture_drawable as u64,
                                    image_fills_preview_block as u64,
                                ],
                                target_app_id,
                                hovered_title,
                                frame_upload_path,
                            );
                            if should_log_pipewire_preview_debug("preview", signature) {
                                crate::diagnostics::pipewire_debug(format_args!(
                                    "window-list preview app_id={} window={hovered_title:?} hovered_row={hovered_item} layout_row={layout_row} layout_stream={layout_stream_idx:?} hovered_stream={hovered_stream_idx:?} node_id={node_id:?} captured_dimensions={frame_dimensions:?} source_dimensions={}x{} fetched_dimensions={fetched_dimensions:?} target_dimensions={}x{} popup_logical={}x{} popup_physical={}x{} block_physical=({:.1},{:.1},{:.1},{:.1}) image_physical=({:.1},{:.1},{:.1},{:.1}) generation={gen_before:?} previous_uploaded_generation={last_uploaded_generation:?} generation_changed={generation_changed} cache_key={cache_key:?} cached_texture_exists={cached_texture_exists} upload_needed={texture_needs_upload} upload_path={frame_upload_path} texture_available={} texture_drawable={preview_texture_drawable} texture_id={texture_id:?} texture_uploaded={texture_uploaded} aspect_matches={image_fills_preview_block}",
                                    target_app_id,
                                    source_w,
                                    source_h,
                                    target_frame_w,
                                    target_frame_h,
                                    geom.logical_width,
                                    geom.logical_height,
                                    geom.phys_width,
                                    geom.phys_height,
                                    frame_rect.x,
                                    frame_rect.y,
                                    frame_rect.width,
                                    frame_rect.height,
                                    image_rect.x,
                                    image_rect.y,
                                    image_rect.width,
                                    image_rect.height,
                                    texture_id.is_some()
                                ));
                            }
                        }
                        if let Some(stream_idx) = hovered_stream_idx {
                            let aspect_mismatch = should_warn_preview_aspect_mismatch(
                                source_w,
                                source_h,
                                image_rect,
                                preview_texture_drawable,
                            );
                            if should_log_preview_aspect_mismatch(
                                stream_idx,
                                aspect_mismatch,
                                source_w,
                                source_h,
                                image_rect,
                            ) {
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
                                    source_aspect_ratio = source_w as f64 / source_h as f64,
                                    displayed_aspect_ratio = image_rect.width as f64
                                        / image_rect.height as f64,
                                    "PipeWire frame aspect differs from the displayed window-list preview"
                                );
                            }
                        }
                        if preview_texture_drawable {
                            if let Some(texture_id) = texture_id {
                                draw_commands.push(wgpu_api::DrawCommand::Rectangle {
                                    rect: frame_rect,
                                    color: wgpu_api::Color {
                                        r: frame_background_color.0 as f32 / 255.0,
                                        g: frame_background_color.1 as f32 / 255.0,
                                        b: frame_background_color.2 as f32 / 255.0,
                                        a: config.popup_frame_bg_alpha,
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
                                if let Some(close_rect) = frame_close_button {
                                    let close_color = if hovered_frame_close {
                                        close_button_hover_color
                                    } else {
                                        close_button_color
                                    };
                                    let close_radius = (config.popup_close_button_radius as f32
                                        * scale)
                                        .min(close_rect.width / 2.0);
                                    draw_commands.push(wgpu_api::DrawCommand::Rectangle {
                                        rect: close_rect,
                                        color: wgpu_api::Color {
                                            r: close_color.0 as f32 / 255.0,
                                            g: close_color.1 as f32 / 255.0,
                                            b: close_color.2 as f32 / 255.0,
                                            a: config.popup_close_button_alpha,
                                        },
                                        radius: close_radius,
                                        stroke: None,
                                        stroke_width: 0.0,
                                    });
                                }
                            }
                        }
                    }

                    append_popup_border(
                        &mut draw_commands,
                        width,
                        height,
                        &config.popup_border_style,
                        border_color,
                        config.popup_border_thickness as f32 * scale,
                        config.popup_dash_gap as f32 * scale,
                    );

                    // FIX (v1.5.5): Use pooled DMABUF texture instead of allocating a new one each frame.
                    let mut gpu_failure_stage = "not_started";
                    let mut gpu_failure_detail = None;
                    let gpu_success = if let Some(ref mut renderer) = gpu_context {
                        if let (Some(adapter), Some(device)) =
                            (renderer.adapter(), renderer.device())
                        {
                            match dmabuf_pool.acquire_texture(
                                adapter,
                                device,
                                qh,
                                dmabuf_state,
                                geom.phys_width as u32,
                                geom.phys_height as u32,
                            ) {
                                Ok((texture, export_info, slot_handle)) => {
                                    if let Err(error) = renderer.render_to_texture(
                                        &texture,
                                        geom.phys_width as u32,
                                        geom.phys_height as u32,
                                        1.0,
                                        &draw_commands,
                                    ) {
                                        gpu_failure_stage = "render_to_texture";
                                        gpu_failure_detail = Some(format!("{error:?}"));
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
                                                let capture_pending =
                                                    texture_needs_upload && !texture_uploaded;
                                                popup.surface.commit();
                                                if !capture_pending {
                                                    popup.last_content_hash = content_hash;
                                                }
                                                true
                                            }
                                            Err(error) => {
                                                gpu_failure_stage = "wayland_buffer_export";
                                                gpu_failure_detail = Some(format!("{error:?}"));
                                                false
                                            }
                                        }
                                    }
                                }
                                Err(error) => {
                                    gpu_failure_stage = "dmabuf_texture_acquire";
                                    gpu_failure_detail = Some(format!("{error:?}"));
                                    false
                                }
                            }
                        } else {
                            gpu_failure_stage = "renderer_adapter_or_device_unavailable";
                            false
                        }
                    } else {
                        gpu_failure_stage = "renderer_unavailable";
                        false
                    };
                    if gpu_success {
                        gpu_failure_stage = "committed";
                    }

                    if crate::diagnostics::pipewire_debug_enabled() {
                        let signature = pipewire_preview_debug_signature(
                            &[
                                hovered_stream_idx.map_or(u64::MAX, |index| index as u64),
                                frame_dimensions
                                    .map_or(0, |(w, h)| (u64::from(w) << 32) | u64::from(h)),
                                geom.phys_width as u64,
                                geom.phys_height as u64,
                                gpu_success as u64,
                            ],
                            target_app_id,
                            None,
                            gpu_failure_stage,
                        );
                        if should_log_pipewire_preview_debug("surface", signature) {
                            crate::diagnostics::pipewire_debug(format_args!(
                                "window-list popup surface committed={} hovered_stream={hovered_stream_idx:?} captured_dimensions={frame_dimensions:?} surface_physical={}x{} render_stage={} render_error={gpu_failure_detail:?} texture_upload_needed={texture_needs_upload} texture_uploaded={texture_uploaded}",
                                gpu_success,
                                geom.phys_width,
                                geom.phys_height,
                                gpu_failure_stage
                            ));
                        }
                    }

                    // GPU-only: no CPU fallback
                    if gpu_success {
                        should_log_window_list_warning("gpu-render-failed", false, 0);
                    } else {
                        let failure_signature = pipewire_preview_debug_signature(
                            &[
                                hovered_stream_idx.map_or(u64::MAX, |index| index as u64),
                                frame_dimensions
                                    .map_or(0, |(w, h)| (u64::from(w) << 32) | u64::from(h)),
                                geom.phys_width as u64,
                                geom.phys_height as u64,
                            ],
                            target_app_id,
                            gpu_failure_detail.as_deref(),
                            gpu_failure_stage,
                        );
                        if should_log_window_list_warning(
                            "gpu-render-failed",
                            true,
                            failure_signature,
                        ) {
                            tracing::warn!(
                                stage = gpu_failure_stage,
                                error = ?gpu_failure_detail,
                                "GPU rendering failed for window list popup; skipping frame"
                            );
                        }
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
    if source_width == 0 || source_height == 0 || container.width <= 0.0 || container.height <= 0.0
    {
        return container;
    }

    let scale =
        (container.width / source_width as f32).min(container.height / source_height as f32);
    let width = source_width as f32 * scale;
    let height = source_height as f32 * scale;

    wgpu_api::Rect {
        x: container.x + (container.width - width) / 2.0,
        y: container.y + (container.height - height) / 2.0,
        width,
        height,
    }
}

pub(crate) fn preview_close_button_rect(
    width: f32,
    frame_height: f32,
    size: f32,
    margin: f32,
) -> Option<wgpu_api::Rect> {
    let width = width.max(0.0);
    let frame_height = frame_height.max(0.0);
    let margin = margin.max(0.0);
    let size = size
        .max(0.0)
        .min((width - margin * 2.0).max(0.0))
        .min((frame_height - margin * 2.0).max(0.0));
    if size < 1.0 {
        return None;
    }

    Some(wgpu_api::Rect {
        x: width - margin - size,
        y: margin,
        width: size,
        height: size,
    })
}

pub(crate) fn preview_close_button_contains(rect: wgpu_api::Rect, x: f32, y: f32) -> bool {
    x >= rect.x && x < rect.x + rect.width && y >= rect.y && y < rect.y + rect.height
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

fn append_popup_border(
    commands: &mut Vec<wgpu_api::DrawCommand>,
    width: f32,
    height: f32,
    style: &PopupBorderStyle,
    color: (u8, u8, u8),
    thickness: f32,
    dash_length: f32,
) {
    if matches!(style, PopupBorderStyle::None) || width <= 0.0 || height <= 0.0 {
        return;
    }

    let thickness = thickness.max(1.0).min(width.min(height) / 2.0);
    let color = wgpu_api::Color {
        r: color.0 as f32 / 255.0,
        g: color.1 as f32 / 255.0,
        b: color.2 as f32 / 255.0,
        a: 1.0,
    };
    let mut push_rect = |rect| {
        commands.push(wgpu_api::DrawCommand::Rectangle {
            rect,
            color,
            radius: 0.0,
            stroke: None,
            stroke_width: 0.0,
        });
    };

    match style {
        PopupBorderStyle::None => {}
        PopupBorderStyle::Full => {
            push_rect(wgpu_api::Rect::new(0.0, 0.0, width, thickness));
            push_rect(wgpu_api::Rect::new(
                0.0,
                height - thickness,
                width,
                thickness,
            ));
            push_rect(wgpu_api::Rect::new(
                0.0,
                thickness,
                thickness,
                height - 2.0 * thickness,
            ));
            push_rect(wgpu_api::Rect::new(
                width - thickness,
                thickness,
                thickness,
                height - 2.0 * thickness,
            ));
        }
        PopupBorderStyle::Dashes => {
            let dash_length = dash_length.max(1.0);
            let dash_period = dash_length * 2.0;
            let mut x = 0.0;
            while x < width {
                let segment = dash_length.min(width - x);
                push_rect(wgpu_api::Rect::new(x, 0.0, segment, thickness));
                push_rect(wgpu_api::Rect::new(
                    x,
                    height - thickness,
                    segment,
                    thickness,
                ));
                x += dash_period;
            }
            let mut y = thickness;
            while y < height - thickness {
                let segment = dash_length.min(height - thickness - y);
                push_rect(wgpu_api::Rect::new(0.0, y, thickness, segment));
                push_rect(wgpu_api::Rect::new(
                    width - thickness,
                    y,
                    thickness,
                    segment,
                ));
                y += dash_period;
            }
        }
    }
}

fn frame_target_dimensions(frame_rect: wgpu_api::Rect) -> (u32, u32) {
    (
        frame_rect.width.ceil().max(1.0) as u32,
        frame_rect.height.ceil().max(1.0) as u32,
    )
}

fn pipewire_preview_debug_signature(
    values: &[u64],
    app_id: &str,
    title: Option<&str>,
    phase: &str,
) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    values.hash(&mut hasher);
    app_id.hash(&mut hasher);
    title.hash(&mut hasher);
    phase.hash(&mut hasher);
    hasher.finish()
}

fn should_log_pipewire_preview_debug(category: &'static str, signature: u64) -> bool {
    static LAST_LOGS: std::sync::OnceLock<
        parking_lot::Mutex<std::collections::HashMap<&'static str, (std::time::Instant, u64)>>,
    > = std::sync::OnceLock::new();
    let mut last_logs = LAST_LOGS
        .get_or_init(|| parking_lot::Mutex::new(std::collections::HashMap::new()))
        .lock();
    let now = std::time::Instant::now();
    let should_log = last_logs
        .get(category)
        .is_none_or(|(last_time, last_signature)| {
            *last_signature != signature
                || now.duration_since(*last_time) >= std::time::Duration::from_secs(2)
        });
    if should_log {
        last_logs.insert(category, (now, signature));
    }
    should_log
}

fn image_matches_preview_block(
    frame_rect: wgpu_api::Rect,
    image_rect: wgpu_api::Rect,
    tolerance_px: f32,
) -> bool {
    (frame_rect.width - image_rect.width).abs() <= tolerance_px
        && (frame_rect.height - image_rect.height).abs() <= tolerance_px
}

fn window_list_title_text_command(
    position: wgpu_api::Point,
    content: String,
    font_size: f32,
    color: wgpu_api::Color,
    align: f32,
    font_family: Option<&str>,
) -> wgpu_api::DrawCommand {
    super::popup_font::text_command(position, content, font_size, color, align, font_family)
}

fn should_warn_preview_aspect_mismatch(
    source_width: u32,
    source_height: u32,
    image_rect: wgpu_api::Rect,
    texture_drawable: bool,
) -> bool {
    if !texture_drawable
        || source_width == 0
        || source_height == 0
        || !image_rect.width.is_finite()
        || !image_rect.height.is_finite()
        || image_rect.width <= 0.0
        || image_rect.height <= 0.0
    {
        return false;
    }

    let source_aspect = f64::from(source_width) / f64::from(source_height);
    let displayed_aspect = f64::from(image_rect.width) / f64::from(image_rect.height);
    (source_aspect - displayed_aspect).abs() / source_aspect > 0.01
}

fn should_log_preview_aspect_mismatch(
    stream_idx: usize,
    has_mismatch: bool,
    source_width: u32,
    source_height: u32,
    image_rect: wgpu_api::Rect,
) -> bool {
    static LAST_WARNINGS: std::sync::OnceLock<
        parking_lot::Mutex<std::collections::HashMap<usize, u64>>,
    > = std::sync::OnceLock::new();

    if !has_mismatch {
        if let Some(last_warnings) = LAST_WARNINGS.get() {
            last_warnings.lock().remove(&stream_idx);
        }
        return false;
    }

    let mut last_warnings = LAST_WARNINGS
        .get_or_init(|| parking_lot::Mutex::new(std::collections::HashMap::new()))
        .lock();
    let signature = pipewire_preview_debug_signature(
        &[
            u64::from(source_width),
            u64::from(source_height),
            u64::from(image_rect.width.to_bits()),
            u64::from(image_rect.height.to_bits()),
        ],
        "",
        None,
        "aspect-mismatch",
    );
    if !last_warnings.contains_key(&stream_idx) && last_warnings.len() >= 128 {
        last_warnings.clear();
    }
    last_warnings.insert(stream_idx, signature) != Some(signature)
}

fn should_log_window_list_warning(
    category: &'static str,
    condition_active: bool,
    signature: u64,
) -> bool {
    static ACTIVE_WARNINGS: std::sync::OnceLock<
        parking_lot::Mutex<std::collections::HashMap<&'static str, u64>>,
    > = std::sync::OnceLock::new();

    if !condition_active {
        if let Some(active_warnings) = ACTIVE_WARNINGS.get() {
            active_warnings.lock().remove(category);
        }
        return false;
    }

    let mut active_warnings = ACTIVE_WARNINGS
        .get_or_init(|| parking_lot::Mutex::new(std::collections::HashMap::new()))
        .lock();
    if !active_warnings.contains_key(category) && active_warnings.len() >= 32 {
        active_warnings.clear();
    }
    active_warnings.insert(category, signature) != Some(signature)
}

fn preview_texture_is_drawable(texture_available: bool, frame_rect: wgpu_api::Rect) -> bool {
    texture_available && frame_rect.width > 1.0 && frame_rect.height > 1.0
}

fn hovered_row_for_popup(
    pointer_x: f64,
    pointer_y: f64,
    popup_x: f64,
    popup_width: f64,
    anchor_y: f64,
    rows: &[WrappedPopupRow],
) -> usize {
    if rows.is_empty() {
        return 0;
    }

    let last_row = rows.len() - 1;
    let rows_top = anchor_y - total_row_height(rows) as f64;
    let pointer_inside_x = pointer_x >= popup_x && pointer_x < popup_x + popup_width;

    if pointer_inside_x && pointer_y >= rows_top && pointer_y < anchor_y {
        row_index_at_y((pointer_y - rows_top).floor() as i32, rows).unwrap_or(last_row)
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
) -> i32 {
    let Some((width, height)) = dimensions.filter(|(width, height)| *width > 0 && *height > 0)
    else {
        return 0;
    };

    let frame_inner_width = (popup_width as f32 - border).max(1.0);
    let aspect = width as f32 / height as f32;
    (frame_inner_width / aspect + border).ceil() as i32
}

fn should_upload_preview_frame(generation_changed: bool, cached_texture_exists: bool) -> bool {
    generation_changed || !cached_texture_exists
}

fn cached_preview_texture_id(
    renderer: &wgpu_api::Renderer,
    key: &str,
) -> Option<wgpu_api::TextureId> {
    let texture_id = renderer.cached_texture(key)?;
    renderer.get_texture(texture_id).map(|_| texture_id)
}

fn select_preview_texture(
    uploaded_texture: Option<wgpu_api::TextureId>,
    cached_texture: Option<wgpu_api::TextureId>,
) -> Option<wgpu_api::TextureId> {
    uploaded_texture.or(cached_texture)
}

fn preview_dimensions(
    active_frame_dimensions: Option<(u32, u32)>,
    last_captured_dimensions: Option<(u32, u32)>,
    cached_texture_exists: bool,
) -> Option<(u32, u32)> {
    let is_valid = |dimensions: (u32, u32)| dimensions.0 > 0 && dimensions.1 > 0;
    active_frame_dimensions
        .filter(|dimensions| is_valid(*dimensions))
        .or_else(|| {
            cached_texture_exists
                .then_some(last_captured_dimensions)
                .flatten()
                .filter(|dimensions| is_valid(*dimensions))
        })
}

fn app_identity_keys(identity: &str) -> Vec<String> {
    let identity = identity.trim().trim_end_matches(".desktop");
    let components: Vec<&str> = identity
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|component| !component.is_empty())
        .collect();
    let mut keys: Vec<String> = (0..components.len())
        .map(|index| components[index..].join("").to_ascii_lowercase())
        .collect();
    keys.extend(
        components
            .into_iter()
            .map(|component| component.to_ascii_lowercase()),
    );
    keys
}

fn application_identities_match(left: &str, right: &str) -> bool {
    let left_keys = app_identity_keys(left);
    let right_keys = app_identity_keys(right);
    left_keys
        .iter()
        .any(|left_key| right_keys.iter().any(|right_key| left_key == right_key))
}

fn audio_stream_matches_application(stream: &AudioStream, app_id: &str) -> bool {
    stream
        .application_id
        .as_deref()
        .is_some_and(|application_id| application_identities_match(application_id, app_id))
        || application_identities_match(&stream.name, app_id)
}

pub(crate) fn audio_streams_for_windows<'a>(
    snapshot: &'a AudioSnapshot,
    app_id: &str,
    row_titles: &[&str],
    row_process_ids: &[Option<u32>],
) -> Vec<Vec<&'a AudioStream>> {
    let mut streams_by_window = vec![Vec::new(); row_titles.len()];
    for stream in snapshot
        .streams
        .iter()
        .filter(|stream| audio_stream_matches_application(stream, app_id))
    {
        let title_match = stream.window_title.as_deref().and_then(|title| {
            let mut matching_rows = row_titles
                .iter()
                .enumerate()
                .filter(|(_, row_title)| **row_title == title)
                .map(|(index, _)| index);
            let index = matching_rows.next()?;
            matching_rows.next().is_none().then_some(index)
        });
        let process_match = stream.process_id.and_then(|process_id| {
            let mut matching_rows = row_process_ids
                .iter()
                .take(row_titles.len())
                .enumerate()
                .filter(|(_, row_process_id)| **row_process_id == Some(process_id))
                .map(|(index, _)| index);
            let index = matching_rows.next()?;
            matching_rows.next().is_none().then_some(index)
        });
        let process_fallback = stream.process_id.and_then(|process_id| {
            row_process_ids
                .iter()
                .take(row_titles.len())
                .enumerate()
                .filter(|(_, row_process_id)| **row_process_id == Some(process_id))
                .min_by_key(|(index, _)| streams_by_window[*index].len())
                .map(|(index, _)| index)
        });
        let app_level_fallback = streams_by_window
            .iter()
            .enumerate()
            .min_by_key(|(_, streams)| streams.len())
            .map(|(index, _)| index);
        let row_index = title_match
            .or(process_match)
            .or(process_fallback)
            .or(app_level_fallback)
            .or_else(|| (row_titles.len() == 1).then_some(0));
        if let Some(row_index) = row_index {
            streams_by_window[row_index].push(stream);
        }
    }
    streams_by_window
}

fn audio_mute_icon_path(filename: &str) -> Option<std::path::PathBuf> {
    if std::path::Path::new(filename).file_name()?.to_str()? != filename {
        return None;
    }
    crate::find_dock_data_file(format!("svg/systray/audio-widget/{filename}"))
}

fn ensure_audio_mute_textures(
    renderer: Option<&mut wgpu_api::Renderer>,
) -> (Option<wgpu_api::TextureId>, Option<wgpu_api::TextureId>) {
    let Some(renderer) = renderer else {
        return (None, None);
    };
    let mut texture_for = |key: &str, filename: &str| {
        if let Some(texture) = cached_preview_texture_id(renderer, key) {
            return Some(texture);
        }
        let path = audio_mute_icon_path(filename)?;
        let (width, height, pixels) = crate::terminal_graphics::load_image_raw_rgba(&path, 24)?;
        renderer.upload_texture_from_pixels_cached(key, &pixels, width, height)
    };
    (
        texture_for(
            WINDOW_LIST_AUDIO_MUTE_TEXTURE,
            "audio-speaker-left-side.svg",
        ),
        texture_for(WINDOW_LIST_AUDIO_MUTED_TEXTURE, "audio-speaker-muted.svg"),
    )
}

pub(crate) fn browser_tabs_for_app(
    bridge: Option<&BrowserTabsBridge>,
    app_id: &str,
) -> Vec<BrowserTab> {
    bridge
        .map(|bridge| bridge.tabs_for_app(app_id).into_iter().cloned().collect())
        .unwrap_or_default()
}

pub(crate) fn browser_tab_render_hash(mut hash: u64, tab: &BrowserTab) -> u64 {
    hash = hash.wrapping_mul(43).wrapping_add(
        tab.volume
            .map_or(u64::MAX, |volume| volume.to_bits() as u64),
    );
    for flag in [tab.volume_supported, tab.audible, tab.active, tab.muted] {
        hash = hash.wrapping_mul(43).wrapping_add(flag as u64);
    }
    hash
}

pub(crate) fn browser_tab_row_title(title: &str, active: bool) -> String {
    format!("{}{}", if active { "  * " } else { "    " }, title)
}

pub(crate) fn window_list_rows_for_display(
    row_titles: &[&str],
    config: &DockConfig,
    scale: f32,
    audio_control_count: usize,
    renderer: Option<&mut wgpu_api::Renderer>,
) -> Vec<WrappedPopupRow> {
    let audio_control_counts = vec![audio_control_count; row_titles.len()];
    window_list_rows_for_display_with_audio_counts(
        row_titles,
        config,
        scale,
        &audio_control_counts,
        renderer,
    )
}

pub(crate) fn window_list_rows_for_display_with_audio_counts(
    row_titles: &[&str],
    config: &DockConfig,
    scale: f32,
    audio_control_counts: &[usize],
    renderer: Option<&mut wgpu_api::Renderer>,
) -> Vec<WrappedPopupRow> {
    let mut rows = window_list_rows(row_titles, config);
    if let Some(renderer) = renderer {
        let font_family = super::popup_font::register(renderer);
        let font_size = window_list_font_size(config) * scale;
        let text_width = window_list_text_width(config) * scale;
        for (row, title) in rows.iter_mut().zip(row_titles) {
            if let Some(line_count) =
                renderer.measure_text_line_count(title, font_size, font_family, text_width)
            {
                include_shaped_line_count(
                    row,
                    line_count,
                    window_list_font_size(config),
                    config.popup_row_padding as f32,
                    title,
                    config.popup_row_height as i32,
                );
            }
        }
    }
    reserve_audio_control_space_per_row(&mut rows, audio_control_counts);
    rows
}

fn reserve_audio_control_space_per_row(rows: &mut [WrappedPopupRow], control_counts: &[usize]) {
    for (index, row) in rows.iter_mut().enumerate() {
        let extra_height = control_counts
            .get(index)
            .copied()
            .unwrap_or_default()
            .saturating_mul(WINDOW_LIST_AUDIO_CONTROL_HEIGHT as usize)
            .min(i32::MAX as usize) as i32;
        row.height = row.height.saturating_add(extra_height);
    }
}

fn slider_control_bounds(width: f32, config: &DockConfig) -> ((f32, f32), (f32, f32)) {
    let right = (width
        - config.popup_close_button_size as f32
        - config.popup_close_button_margin as f32
        - 8.0)
        .max(1.0);
    let mute_left = (right - WINDOW_LIST_AUDIO_MUTE_ICON_SIZE - 4.0).max(1.0);
    let mute_right = (mute_left + WINDOW_LIST_AUDIO_MUTE_ICON_SIZE).min(right);
    let track_right = (mute_left - WINDOW_LIST_AUDIO_MUTE_ICON_GAP).max(1.0);
    let track_left = (config.popup_text_padding as f32 + WINDOW_LIST_AUDIO_LABEL_WIDTH)
        .min((track_right - 1.0).max(0.0));
    (
        (track_left, track_right.max(track_left + 1.0)),
        (mute_left, mute_right),
    )
}

fn browser_tab_slider_track_bounds(width: f32, config: &DockConfig) -> (f32, f32) {
    slider_control_bounds(width, config).0
}

fn audio_stream_track_bounds(width: f32, config: &DockConfig) -> (f32, f32) {
    slider_control_bounds(width, config).0
}

fn audio_mute_icon_bounds(width: f32, config: &DockConfig) -> (f32, f32) {
    slider_control_bounds(width, config).1
}

pub(crate) fn browser_tab_mute_icon_bounds(width: f32, config: &DockConfig) -> (f32, f32) {
    audio_mute_icon_bounds(width, config)
}

pub(crate) struct PopupRowPointerContext<'a> {
    pub(crate) row_titles: &'a [&'a str],
    pub(crate) row_process_ids: &'a [Option<u32>],
    pub(crate) config: &'a DockConfig,
    pub(crate) scale: f32,
    pub(crate) popup_width: f32,
    pub(crate) popup_height: f32,
    pub(crate) local_pointer: (f64, f64),
    pub(crate) renderer: Option<&'a mut wgpu_api::Renderer>,
}

pub(crate) fn audio_stream_slider_for_pointer(
    snapshot: &AudioSnapshot,
    app_id: &str,
    context: PopupRowPointerContext<'_>,
) -> Option<u32> {
    let PopupRowPointerContext {
        row_titles,
        row_process_ids,
        config,
        scale,
        popup_width,
        popup_height,
        local_pointer: (local_x, local_y),
        renderer,
    } = context;
    let streams_by_window =
        audio_streams_for_windows(snapshot, app_id, row_titles, row_process_ids);
    let audio_control_counts: Vec<usize> = streams_by_window.iter().map(Vec::len).collect();
    if audio_control_counts.iter().all(|count| *count == 0) {
        return None;
    }
    let rows = window_list_rows_for_display_with_audio_counts(
        row_titles,
        config,
        scale,
        &audio_control_counts,
        renderer,
    );
    let rows_top = popup_height.floor() as i32 - total_row_height(&rows);
    let row_index = row_index_at_y(local_y.floor() as i32 - rows_top, &rows)?;
    let row_top = rows_top
        + rows
            .iter()
            .take(row_index)
            .map(|row| row.height)
            .sum::<i32>();
    let row_streams = streams_by_window.get(row_index)?;
    let control_count = row_streams.len();
    let controls_top = row_top + rows[row_index].height
        - (control_count as i32).saturating_mul(WINDOW_LIST_AUDIO_CONTROL_HEIGHT);
    let control_offset = local_y.floor() as i32 - controls_top;
    if control_offset < 0 {
        return None;
    }
    let control_index = control_offset as usize / WINDOW_LIST_AUDIO_CONTROL_HEIGHT as usize;
    let stream = row_streams.get(control_index)?;
    let control_top =
        controls_top + (control_index as i32).saturating_mul(WINDOW_LIST_AUDIO_CONTROL_HEIGHT);
    let control_center = control_top as f64 + WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f64 / 2.0;
    let (track_left, track_right) = audio_stream_track_bounds(popup_width, config);
    if (local_y - control_center).abs() <= 9.0
        && local_x >= track_left as f64 - 6.0
        && local_x <= track_right as f64 + 6.0
    {
        Some(stream.id)
    } else {
        None
    }
}

pub(crate) fn audio_stream_mute_for_pointer(
    snapshot: &AudioSnapshot,
    app_id: &str,
    context: PopupRowPointerContext<'_>,
) -> Option<(u32, bool)> {
    let PopupRowPointerContext {
        row_titles,
        row_process_ids,
        config,
        scale,
        popup_width,
        popup_height,
        local_pointer: (local_x, local_y),
        renderer,
    } = context;
    let streams_by_window =
        audio_streams_for_windows(snapshot, app_id, row_titles, row_process_ids);
    let audio_control_counts: Vec<usize> = streams_by_window.iter().map(Vec::len).collect();
    if audio_control_counts.iter().all(|count| *count == 0) {
        return None;
    }
    let rows = window_list_rows_for_display_with_audio_counts(
        row_titles,
        config,
        scale,
        &audio_control_counts,
        renderer,
    );
    let rows_top = popup_height.floor() as i32 - total_row_height(&rows);
    let row_index = row_index_at_y(local_y.floor() as i32 - rows_top, &rows)?;
    let row_top = rows_top
        + rows
            .iter()
            .take(row_index)
            .map(|row| row.height)
            .sum::<i32>();
    let row_streams = streams_by_window.get(row_index)?;
    let control_count = row_streams.len();
    let controls_top = row_top + rows[row_index].height
        - (control_count as i32).saturating_mul(WINDOW_LIST_AUDIO_CONTROL_HEIGHT);
    let control_offset = local_y.floor() as i32 - controls_top;
    if control_offset < 0 {
        return None;
    }
    let control_index = control_offset as usize / WINDOW_LIST_AUDIO_CONTROL_HEIGHT as usize;
    let stream = row_streams.get(control_index)?;
    let control_top =
        controls_top + (control_index as i32).saturating_mul(WINDOW_LIST_AUDIO_CONTROL_HEIGHT);
    let center_y = control_top as f64 + WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f64 / 2.0;
    let (icon_left, icon_right) = audio_mute_icon_bounds(popup_width, config);
    (local_x >= icon_left as f64
        && local_x <= icon_right as f64
        && (local_y - center_y).abs() <= WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f64 / 2.0)
        .then_some((stream.id, !stream.muted))
}

pub(crate) fn browser_tab_slider_for_pointer(
    tabs: &[BrowserTab],
    context: PopupRowPointerContext<'_>,
) -> Option<BrowserTab> {
    let PopupRowPointerContext {
        row_titles,
        row_process_ids: _,
        config,
        scale,
        popup_width,
        popup_height,
        local_pointer: (local_x, local_y),
        renderer,
    } = context;
    if tabs.len() != row_titles.len() {
        return None;
    }
    let rows = window_list_rows_for_display(row_titles, config, scale, 1, renderer);
    let rows_top = popup_height.floor() as i32 - total_row_height(&rows);
    let row_index = row_index_at_y(local_y.floor() as i32 - rows_top, &rows)?;
    let tab = tabs.get(row_index)?;
    if !tab.volume_supported || tab.volume.is_none() {
        return None;
    }
    let row_top = rows_top
        + rows
            .iter()
            .take(row_index)
            .map(|row| row.height)
            .sum::<i32>();
    let control_top = row_top + rows[row_index].height - WINDOW_LIST_AUDIO_CONTROL_HEIGHT;
    let control_center = control_top as f64 + WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f64 / 2.0;
    let (track_left, track_right) = browser_tab_slider_track_bounds(popup_width, config);
    ((local_y - control_center).abs() <= 9.0
        && local_x >= track_left as f64 - 6.0
        && local_x <= track_right as f64 + 6.0)
        .then(|| tab.clone())
}

pub(crate) fn browser_tab_mute_for_pointer(
    tabs: &[BrowserTab],
    context: PopupRowPointerContext<'_>,
) -> Option<(BrowserTab, bool)> {
    let PopupRowPointerContext {
        row_titles,
        row_process_ids: _,
        config,
        scale,
        popup_width,
        popup_height,
        local_pointer: (local_x, local_y),
        renderer,
    } = context;
    if tabs.len() != row_titles.len() {
        return None;
    }
    let rows = window_list_rows_for_display(row_titles, config, scale, 1, renderer);
    let rows_top = popup_height.floor() as i32 - total_row_height(&rows);
    let row_index = row_index_at_y(local_y.floor() as i32 - rows_top, &rows)?;
    let tab = tabs.get(row_index)?;
    let row_top = rows_top
        + rows
            .iter()
            .take(row_index)
            .map(|row| row.height)
            .sum::<i32>();
    let control_top = row_top + rows[row_index].height - WINDOW_LIST_AUDIO_CONTROL_HEIGHT;
    let center_y = control_top as f64 + WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f64 / 2.0;
    let (icon_left, icon_right) = browser_tab_mute_icon_bounds(popup_width, config);
    (local_x >= icon_left as f64
        && local_x <= icon_right as f64
        && (local_y - center_y).abs() <= WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f64 / 2.0)
        .then(|| (tab.clone(), !tab.muted))
}

pub(crate) fn audio_stream_slider_volume(
    local_x: f64,
    popup_width: f32,
    config: &DockConfig,
) -> f32 {
    let (track_left, track_right) = audio_stream_track_bounds(popup_width, config);
    let fraction = if local_x.is_finite() {
        ((local_x as f32 - track_left) / (track_right - track_left)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    fraction * MAX_STREAM_VOLUME
}

pub(crate) fn browser_tab_slider_volume(
    local_x: f64,
    popup_width: f32,
    config: &DockConfig,
) -> f32 {
    let (track_left, track_right) = browser_tab_slider_track_bounds(popup_width, config);
    if local_x.is_finite() {
        ((local_x as f32 - track_left) / (track_right - track_left)).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

struct AudioControlStyle<'a> {
    config: &'a DockConfig,
    popup_width: f32,
    item_bottom: f32,
    scale: f32,
    text_color: (u8, u8, u8),
    font_family: Option<&'a str>,
    unmuted_icon: Option<wgpu_api::TextureId>,
    muted_icon: Option<wgpu_api::TextureId>,
}

fn append_window_list_audio_control(
    draw_commands: &mut Vec<wgpu_api::DrawCommand>,
    stream: &AudioStream,
    style: AudioControlStyle<'_>,
    control_index: usize,
    control_count: usize,
) {
    let AudioControlStyle {
        config,
        popup_width,
        item_bottom,
        scale,
        text_color,
        font_family,
        unmuted_icon,
        muted_icon,
    } = style;
    let (track_left, track_right) = audio_stream_track_bounds(config.popup_width as f32, config);
    let track_left = track_left * scale;
    let track_right = track_right.min(popup_width / scale) * scale;
    let track_width = (track_right - track_left).max(1.0);
    let center_y = item_bottom - WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f32 * scale / 2.0;
    let track_height = WINDOW_LIST_AUDIO_TRACK_HEIGHT * scale;
    let volume = stream.volume.clamp(0.0, MAX_STREAM_VOLUME);
    let fill_width = track_width * volume / MAX_STREAM_VOLUME;
    let accent = wgpu_api::Color {
        r: 0.42,
        g: 0.75,
        b: 1.0,
        a: 1.0,
    };

    draw_commands.push(wgpu_api::DrawCommand::Rectangle {
        rect: wgpu_api::Rect::new(
            track_left,
            center_y - track_height / 2.0,
            track_width,
            track_height,
        ),
        color: wgpu_api::Color {
            r: 0.26,
            g: 0.29,
            b: 0.34,
            a: 1.0,
        },
        radius: track_height / 2.0,
        stroke: None,
        stroke_width: 0.0,
    });
    if fill_width > 0.0 {
        draw_commands.push(wgpu_api::DrawCommand::Rectangle {
            rect: wgpu_api::Rect::new(
                track_left,
                center_y - track_height / 2.0,
                fill_width,
                track_height,
            ),
            color: accent,
            radius: track_height / 2.0,
            stroke: None,
            stroke_width: 0.0,
        });
    }
    let unity_x = track_left + track_width * 0.5;
    draw_commands.push(wgpu_api::DrawCommand::Rectangle {
        rect: wgpu_api::Rect::new(
            unity_x - scale / 2.0,
            center_y - 5.0 * scale,
            scale,
            10.0 * scale,
        ),
        color: wgpu_api::Color {
            r: 0.82,
            g: 0.84,
            b: 0.88,
            a: 0.9,
        },
        radius: 0.0,
        stroke: None,
        stroke_width: 0.0,
    });
    draw_commands.push(wgpu_api::DrawCommand::Circle {
        center: wgpu_api::Point::new(track_left + fill_width, center_y),
        radius: 4.5 * scale,
        color: accent,
        stroke: None,
        stroke_width: 0.0,
    });

    let label_color = wgpu_api::Color {
        r: text_color.0 as f32 / 255.0,
        g: text_color.1 as f32 / 255.0,
        b: text_color.2 as f32 / 255.0,
        a: 1.0,
    };
    draw_commands.push(window_list_title_text_command(
        wgpu_api::Point::new(
            config.popup_text_padding as f32 * scale,
            center_y - 5.0 * scale,
        ),
        if control_count > 1 {
            format!("{}: {:.0}%", control_index + 1, volume * 100.0)
        } else {
            format!("{:.0}%", volume * 100.0)
        },
        (window_list_font_size(config) * 0.72 * scale).max(8.0),
        label_color,
        0.0,
        font_family,
    ));
    if let Some(texture) = if stream.muted {
        muted_icon
    } else {
        unmuted_icon
    } {
        let (icon_left, _) = audio_mute_icon_bounds(config.popup_width as f32, config);
        let icon_size = WINDOW_LIST_AUDIO_MUTE_ICON_SIZE * scale;
        draw_commands.push(wgpu_api::DrawCommand::Image {
            dest_rect: wgpu_api::Rect::new(
                icon_left * scale,
                center_y - icon_size / 2.0,
                icon_size,
                icon_size,
            ),
            texture,
            source_uv: wgpu_api::Rect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            tint: wgpu_api::Color::rgba(1.0, 1.0, 1.0, 1.0),
        });
    }
}

fn append_browser_tab_audio_control(
    draw_commands: &mut Vec<wgpu_api::DrawCommand>,
    tab: &BrowserTab,
    style: AudioControlStyle<'_>,
) {
    let AudioControlStyle {
        config,
        popup_width,
        item_bottom,
        scale,
        text_color,
        font_family,
        unmuted_icon,
        muted_icon,
    } = style;
    let (track_left, track_right) =
        browser_tab_slider_track_bounds(config.popup_width as f32, config);
    let track_left = track_left * scale;
    let track_right = track_right.min(popup_width / scale) * scale;
    let track_width = (track_right - track_left).max(1.0);
    let center_y = item_bottom - WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f32 * scale / 2.0;
    let track_height = WINDOW_LIST_AUDIO_TRACK_HEIGHT * scale;
    let available_volume = if tab.volume_supported {
        tab.volume.map(|volume| volume.clamp(0.0, 1.0))
    } else {
        None
    };
    let fill_width = available_volume.map_or(0.0, |volume| track_width * volume);
    let accent = wgpu_api::Color {
        r: 0.42,
        g: 0.75,
        b: 1.0,
        a: 1.0,
    };
    let track_color = if available_volume.is_some() {
        wgpu_api::Color {
            r: 0.26,
            g: 0.29,
            b: 0.34,
            a: 1.0,
        }
    } else {
        wgpu_api::Color {
            r: 0.18,
            g: 0.20,
            b: 0.23,
            a: 1.0,
        }
    };
    draw_commands.push(wgpu_api::DrawCommand::Rectangle {
        rect: wgpu_api::Rect::new(
            track_left,
            center_y - track_height / 2.0,
            track_width,
            track_height,
        ),
        color: track_color,
        radius: track_height / 2.0,
        stroke: None,
        stroke_width: 0.0,
    });
    if fill_width > 0.0 {
        draw_commands.push(wgpu_api::DrawCommand::Rectangle {
            rect: wgpu_api::Rect::new(
                track_left,
                center_y - track_height / 2.0,
                fill_width,
                track_height,
            ),
            color: accent,
            radius: track_height / 2.0,
            stroke: None,
            stroke_width: 0.0,
        });
    }
    if available_volume.is_some() {
        draw_commands.push(wgpu_api::DrawCommand::Circle {
            center: wgpu_api::Point::new(track_left + fill_width, center_y),
            radius: 4.5 * scale,
            color: accent,
            stroke: None,
            stroke_width: 0.0,
        });
    }
    let label_color = if available_volume.is_some() {
        wgpu_api::Color {
            r: text_color.0 as f32 / 255.0,
            g: text_color.1 as f32 / 255.0,
            b: text_color.2 as f32 / 255.0,
            a: 1.0,
        }
    } else {
        wgpu_api::Color {
            r: 0.55,
            g: 0.57,
            b: 0.60,
            a: 1.0,
        }
    };
    draw_commands.push(window_list_title_text_command(
        wgpu_api::Point::new(
            config.popup_text_padding as f32 * scale,
            center_y - 5.0 * scale,
        ),
        available_volume.map_or_else(
            || "N/A".to_owned(),
            |volume| format!("{:.0}%", volume * 100.0),
        ),
        (window_list_font_size(config) * 0.72 * scale).max(8.0),
        label_color,
        0.0,
        font_family,
    ));
    if let Some(texture) = if tab.muted { muted_icon } else { unmuted_icon } {
        let (icon_left, _) = browser_tab_mute_icon_bounds(config.popup_width as f32, config);
        let icon_size = WINDOW_LIST_AUDIO_MUTE_ICON_SIZE * scale;
        draw_commands.push(wgpu_api::DrawCommand::Image {
            dest_rect: wgpu_api::Rect::new(
                icon_left * scale,
                center_y - icon_size / 2.0,
                icon_size,
                icon_size,
            ),
            texture,
            source_uv: wgpu_api::Rect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            tint: wgpu_api::Color::rgba(1.0, 1.0, 1.0, 1.0),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{
        append_popup_border, append_window_list_audio_control, aspect_fit_rect,
        audio_mute_icon_bounds, audio_stream_mute_for_pointer, audio_stream_slider_for_pointer,
        audio_stream_slider_volume, audio_stream_track_bounds, audio_streams_for_windows,
        browser_tab_row_title, browser_tab_slider_track_bounds, browser_tab_slider_volume,
        frame_height_for_dimensions, frame_target_dimensions, hovered_row_for_popup,
        image_matches_preview_block, preview_close_button_contains, preview_close_button_rect,
        preview_dimensions, preview_frame_rect, preview_texture_is_drawable,
        reserve_audio_control_space_per_row, select_preview_texture,
        should_log_preview_aspect_mismatch, should_log_window_list_warning,
        should_upload_preview_frame, should_warn_preview_aspect_mismatch,
        window_list_rows_for_display, window_list_rows_for_display_with_audio_counts,
        window_list_title_text_command, AudioControlStyle, PopupRowPointerContext, WrappedPopupRow,
        WINDOW_LIST_AUDIO_CONTROL_HEIGHT,
    };
    use crate::app::popup_layout::total_row_height;
    use crate::config::{DockConfig, PopupBorderStyle};
    use crate::models::{AudioSnapshot, AudioStream, MAX_STREAM_VOLUME};
    use wgpu_api::Rect;

    fn firefox_audio_snapshot(application_id: Option<&str>) -> AudioSnapshot {
        AudioSnapshot {
            streams: vec![AudioStream {
                id: 77,
                name: "Firefox".to_owned(),
                application_id: application_id.map(str::to_owned),
                process_id: None,
                window_title: None,
                volume: 0.75,
                muted: false,
            }],
            ..AudioSnapshot::default()
        }
    }

    fn pointer_context<'a>(
        row_titles: &'a [&'a str],
        config: &'a DockConfig,
        popup_width: f32,
        popup_height: f32,
        local_pointer: (f64, f64),
    ) -> PopupRowPointerContext<'a> {
        PopupRowPointerContext {
            row_titles,
            row_process_ids: &[],
            config,
            scale: 1.0,
            popup_width,
            popup_height,
            local_pointer,
            renderer: None,
        }
    }

    #[test]
    fn app_stream_matching_prefers_pipewire_identity_and_uses_name_as_fallback() {
        let snapshot = firefox_audio_snapshot(Some("org.mozilla.firefox"));
        assert_eq!(
            audio_streams_for_windows(
                &snapshot,
                "firefox.desktop",
                &["Firefox — Documentation"],
                &[None],
            )[0]
            .first()
            .map(|stream| stream.id),
            Some(77)
        );
        assert!(
            audio_streams_for_windows(&snapshot, "chromium.desktop", &["Chromium"], &[None],)[0]
                .is_empty()
        );

        let snapshot = firefox_audio_snapshot(None);
        assert_eq!(
            audio_streams_for_windows(
                &snapshot,
                "firefox.desktop",
                &["Firefox — Documentation"],
                &[None],
            )[0]
            .first()
            .map(|stream| stream.id),
            Some(77)
        );
    }

    #[test]
    fn audio_streams_are_assigned_only_to_their_matching_window_rows() {
        let config = DockConfig::default();
        let titles = ["Firefox — Documentation", "Firefox — Music"];
        let process_ids = [Some(501), Some(502)];
        let snapshot = AudioSnapshot {
            streams: vec![
                AudioStream {
                    id: 77,
                    name: "Firefox docs".to_owned(),
                    application_id: Some("firefox".to_owned()),
                    process_id: Some(501),
                    window_title: Some(titles[0].to_owned()),
                    volume: 0.4,
                    muted: false,
                },
                AudioStream {
                    id: 88,
                    name: "Firefox music".to_owned(),
                    application_id: Some("firefox".to_owned()),
                    process_id: Some(502),
                    window_title: None,
                    volume: 0.6,
                    muted: false,
                },
                AudioStream {
                    id: 99,
                    name: "Firefox unassociated".to_owned(),
                    application_id: Some("firefox".to_owned()),
                    process_id: None,
                    window_title: None,
                    volume: 0.8,
                    muted: false,
                },
            ],
            ..AudioSnapshot::default()
        };
        let streams_by_window =
            audio_streams_for_windows(&snapshot, "firefox.desktop", &titles, &process_ids);
        assert_eq!(
            streams_by_window
                .iter()
                .map(|streams| streams.iter().map(|stream| stream.id).collect::<Vec<_>>())
                .collect::<Vec<_>>(),
            vec![vec![77, 99], vec![88]],
            "specific matches stay with their window and unassociated app streams remain visible on the first row"
        );

        let audio_control_counts = streams_by_window.iter().map(Vec::len).collect::<Vec<_>>();
        let baseline = super::window_list_rows(&titles, &config);
        let rows = window_list_rows_for_display_with_audio_counts(
            &titles,
            &config,
            1.0,
            &audio_control_counts,
            None,
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0].height,
            baseline[0].height + audio_control_counts[0] as i32 * WINDOW_LIST_AUDIO_CONTROL_HEIGHT
        );
        assert_eq!(
            rows[1].height,
            baseline[1].height + audio_control_counts[1] as i32 * WINDOW_LIST_AUDIO_CONTROL_HEIGHT
        );

        let popup_height = (total_row_height(&rows) + 60) as f32;
        let (track_left, track_right) =
            audio_stream_track_bounds(config.popup_width as f32, &config);
        let slider_x = f64::from((track_left + track_right) / 2.0);
        let (mute_left, mute_right) = audio_mute_icon_bounds(config.popup_width as f32, &config);
        let mute_x = f64::from((mute_left + mute_right) / 2.0);
        let control_height = WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f64;
        let row_ys = [
            60.0 + f64::from(rows[0].height) - control_height * 1.5,
            60.0 + f64::from(rows[0].height) - control_height * 0.5,
            60.0 + f64::from(rows[0].height + rows[1].height) - control_height * 0.5,
        ];
        for (row_y, expected_id) in row_ys.into_iter().zip([77, 99, 88]) {
            assert_eq!(
                audio_stream_slider_for_pointer(
                    &snapshot,
                    "firefox.desktop",
                    PopupRowPointerContext {
                        row_titles: &titles,
                        row_process_ids: &process_ids,
                        config: &config,
                        scale: 1.0,
                        popup_width: config.popup_width as f32,
                        popup_height,
                        local_pointer: (slider_x, row_y),
                        renderer: None,
                    },
                ),
                Some(expected_id)
            );
            assert_eq!(
                audio_stream_mute_for_pointer(
                    &snapshot,
                    "firefox.desktop",
                    PopupRowPointerContext {
                        row_titles: &titles,
                        row_process_ids: &process_ids,
                        config: &config,
                        scale: 1.0,
                        popup_width: config.popup_width as f32,
                        popup_height,
                        local_pointer: (mute_x, row_y),
                        renderer: None,
                    },
                ),
                Some((expected_id, true))
            );
        }
    }

    #[test]
    fn app_stream_without_window_metadata_remains_visible_with_duplicate_process_ids() {
        let snapshot = AudioSnapshot {
            streams: vec![AudioStream {
                id: 100,
                name: "Firefox".to_owned(),
                application_id: Some("firefox".to_owned()),
                process_id: None,
                window_title: None,
                volume: 0.6,
                muted: false,
            }],
            ..AudioSnapshot::default()
        };

        let streams_by_window = audio_streams_for_windows(
            &snapshot,
            "firefox.desktop",
            &["Firefox — Documentation", "Firefox — Music"],
            &[Some(501), Some(501)],
        );

        assert_eq!(streams_by_window[0][0].id, 100);
        assert!(streams_by_window[1].is_empty());
    }

    #[test]
    fn stream_name_matches_application_when_pipewire_application_id_does_not() {
        let snapshot = AudioSnapshot {
            streams: vec![AudioStream {
                id: 100,
                name: "Firefox Music".to_owned(),
                application_id: Some("org.freedesktop.PipeWire".to_owned()),
                process_id: Some(501),
                window_title: None,
                volume: 0.6,
                muted: false,
            }],
            ..AudioSnapshot::default()
        };

        let streams_by_window = audio_streams_for_windows(
            &snapshot,
            "firefox.desktop",
            &["Firefox — Documentation", "Firefox — Music"],
            &[Some(501), Some(502)],
        );

        assert_eq!(streams_by_window[0][0].id, 100);
        assert!(streams_by_window[1].is_empty());
    }

    #[test]
    fn ambiguous_streams_for_shared_process_id_are_distributed_across_window_rows() {
        let snapshot = AudioSnapshot {
            streams: vec![
                AudioStream {
                    id: 100,
                    name: "Firefox first stream".to_owned(),
                    application_id: Some("firefox".to_owned()),
                    process_id: Some(501),
                    window_title: None,
                    volume: 0.6,
                    muted: false,
                },
                AudioStream {
                    id: 101,
                    name: "Firefox second stream".to_owned(),
                    application_id: Some("firefox".to_owned()),
                    process_id: Some(501),
                    window_title: None,
                    volume: 0.4,
                    muted: false,
                },
            ],
            ..AudioSnapshot::default()
        };

        let streams_by_window = audio_streams_for_windows(
            &snapshot,
            "firefox.desktop",
            &["Firefox — Documentation", "Firefox — Music"],
            &[Some(501), Some(501)],
        );

        assert_eq!(streams_by_window[0][0].id, 100);
        assert_eq!(streams_by_window[1][0].id, 101);
    }

    #[test]
    fn app_streams_with_helper_process_ids_remain_visible_for_multiple_windows() {
        let snapshot = AudioSnapshot {
            streams: vec![
                AudioStream {
                    id: 100,
                    name: "Firefox first stream".to_owned(),
                    application_id: Some("firefox".to_owned()),
                    process_id: Some(900),
                    window_title: None,
                    volume: 0.6,
                    muted: false,
                },
                AudioStream {
                    id: 101,
                    name: "Firefox second stream".to_owned(),
                    application_id: Some("firefox".to_owned()),
                    process_id: Some(900),
                    window_title: None,
                    volume: 0.4,
                    muted: false,
                },
            ],
            ..AudioSnapshot::default()
        };

        let streams_by_window = audio_streams_for_windows(
            &snapshot,
            "firefox.desktop",
            &["Firefox — Documentation", "Firefox — Music"],
            &[Some(501), Some(502)],
        );

        assert_eq!(
            streams_by_window
                .iter()
                .map(|streams| streams.iter().map(|stream| stream.id).collect::<Vec<_>>())
                .collect::<Vec<_>>(),
            vec![vec![100], vec![101]],
            "app-matched streams from helper processes should remain available and distribute evenly"
        );
    }

    #[test]
    fn window_list_slider_has_row_hit_target_and_full_stream_range() {
        let snapshot = firefox_audio_snapshot(Some("firefox"));
        let config = DockConfig::default();
        let titles = ["Firefox — Documentation"];
        let mut rows = super::window_list_rows(&titles, &config);
        let original_height = rows[0].height;
        reserve_audio_control_space_per_row(&mut rows, &[1]);
        assert_eq!(
            rows[0].height,
            original_height + WINDOW_LIST_AUDIO_CONTROL_HEIGHT
        );
        let popup_height = (total_row_height(&rows) + 60) as f32;
        let (track_left, track_right) =
            audio_stream_track_bounds(config.popup_width as f32, &config);
        let track_middle = f64::from((track_left + track_right) / 2.0);
        let slider_y = f64::from(popup_height) - WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f64 / 2.0;

        assert_eq!(
            audio_stream_slider_for_pointer(
                &snapshot,
                "firefox.desktop",
                pointer_context(
                    &titles,
                    &config,
                    config.popup_width as f32,
                    popup_height,
                    (track_middle, slider_y),
                ),
            ),
            Some(77)
        );
        assert_eq!(
            audio_stream_slider_for_pointer(
                &snapshot,
                "firefox.desktop",
                pointer_context(
                    &titles,
                    &config,
                    config.popup_width as f32,
                    popup_height,
                    (
                        track_middle,
                        slider_y - WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f64,
                    ),
                ),
            ),
            None
        );
        assert_eq!(
            audio_stream_slider_volume(track_left as f64, config.popup_width as f32, &config),
            0.0
        );
        assert!(
            (audio_stream_slider_volume(track_middle, config.popup_width as f32, &config)
                - MAX_STREAM_VOLUME / 2.0)
                .abs()
                < 0.001
        );
        assert_eq!(
            audio_stream_slider_volume(track_right as f64, config.popup_width as f32, &config),
            MAX_STREAM_VOLUME
        );
    }

    #[test]
    fn browser_tab_rows_are_indented_and_reserve_independent_volume_controls() {
        let config = DockConfig::default();
        let active_title = browser_tab_row_title("Docs", true);
        let inactive_title = browser_tab_row_title("Mail", false);
        assert_eq!(active_title, "  * Docs");
        assert_eq!(inactive_title, "    Mail");

        let titles = [active_title.as_str(), inactive_title.as_str()];
        let rows = window_list_rows_for_display(&titles, &config, 1.0, 1, None);
        let baseline = window_list_rows_for_display(&titles, &config, 1.0, 0, None);
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .all(|row| { row.height == baseline[0].height + WINDOW_LIST_AUDIO_CONTROL_HEIGHT }));
    }

    #[test]
    fn audio_control_space_is_reserved_only_on_rows_with_matching_streams() {
        let config = DockConfig::default();
        let titles = ["Firefox", "Firefox — Private"];
        let baseline = super::window_list_rows(&titles, &config);
        let mut rows = baseline.clone();
        reserve_audio_control_space_per_row(&mut rows, &[2, 0]);

        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0].height,
            baseline[0].height + 2 * WINDOW_LIST_AUDIO_CONTROL_HEIGHT
        );
        assert_eq!(rows[1].height, baseline[1].height);
    }

    #[test]
    fn window_list_exposes_each_matching_application_stream_slider() {
        let config = DockConfig::default();
        let titles = ["Firefox — Documentation"];
        let snapshot = AudioSnapshot {
            streams: vec![
                AudioStream {
                    id: 77,
                    name: "Firefox notifications".to_owned(),
                    application_id: Some("org.mozilla.firefox".to_owned()),
                    process_id: None,
                    window_title: None,
                    volume: 0.5,
                    muted: false,
                },
                AudioStream {
                    id: 88,
                    name: "Firefox media".to_owned(),
                    application_id: Some("firefox".to_owned()),
                    process_id: None,
                    window_title: None,
                    volume: 0.75,
                    muted: true,
                },
            ],
            ..AudioSnapshot::default()
        };
        assert_eq!(
            audio_streams_for_windows(&snapshot, "firefox.desktop", &titles, &[None],)[0].len(),
            2
        );
        let baseline = super::window_list_rows(&titles, &config);
        let popup_height =
            (total_row_height(&baseline) + 2 * WINDOW_LIST_AUDIO_CONTROL_HEIGHT + 60) as f32;
        let (track_left, track_right) =
            audio_stream_track_bounds(config.popup_width as f32, &config);

        assert_eq!(
            audio_stream_slider_for_pointer(
                &snapshot,
                "firefox.desktop",
                pointer_context(
                    &titles,
                    &config,
                    config.popup_width as f32,
                    popup_height,
                    (
                        f64::from((track_left + track_right) / 2.0),
                        f64::from(popup_height) - WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f64 / 2.0,
                    ),
                ),
            ),
            Some(88),
            "the lower slider should control the second matching stream"
        );
        assert_eq!(
            audio_stream_slider_for_pointer(
                &snapshot,
                "firefox.desktop",
                pointer_context(
                    &titles,
                    &config,
                    config.popup_width as f32,
                    popup_height,
                    (
                        f64::from((track_left + track_right) / 2.0),
                        f64::from(popup_height) - 1.5 * WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f64,
                    ),
                ),
            ),
            Some(77),
            "the upper slider should control the first matching stream"
        );

        let (mute_left, mute_right) = audio_mute_icon_bounds(config.popup_width as f32, &config);
        let mute_x = f64::from((mute_left + mute_right) / 2.0);
        assert_eq!(
            audio_stream_mute_for_pointer(
                &snapshot,
                "firefox.desktop",
                pointer_context(
                    &titles,
                    &config,
                    config.popup_width as f32,
                    popup_height,
                    (
                        mute_x,
                        f64::from(popup_height) - 1.5 * WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f64,
                    ),
                ),
            ),
            Some((77, true)),
            "the upper mute icon should mute only the first matching stream"
        );
        assert_eq!(
            audio_stream_mute_for_pointer(
                &snapshot,
                "firefox.desktop",
                pointer_context(
                    &titles,
                    &config,
                    config.popup_width as f32,
                    popup_height,
                    (
                        mute_x,
                        f64::from(popup_height) - WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f64 / 2.0,
                    ),
                ),
            ),
            Some((88, false)),
            "the lower mute icon should unmute only the second matching stream"
        );
        assert_eq!(
            audio_stream_slider_for_pointer(
                &snapshot,
                "firefox.desktop",
                pointer_context(
                    &titles,
                    &config,
                    config.popup_width as f32,
                    popup_height,
                    (
                        mute_x,
                        f64::from(popup_height) - WINDOW_LIST_AUDIO_CONTROL_HEIGHT as f64 / 2.0,
                    ),
                ),
            ),
            None,
            "a mute-icon click must not be interpreted as a slider drag"
        );
    }

    #[test]
    fn browser_tab_volume_slider_maps_and_clamps_the_unit_range() {
        let config = DockConfig::default();
        let (track_left, track_right) =
            browser_tab_slider_track_bounds(config.popup_width as f32, &config);
        assert_eq!(
            browser_tab_slider_volume(track_left as f64, config.popup_width as f32, &config),
            0.0
        );
        assert_eq!(
            browser_tab_slider_volume(track_right as f64, config.popup_width as f32, &config),
            1.0
        );
        assert_eq!(
            browser_tab_slider_volume(-100.0, config.popup_width as f32, &config),
            0.0
        );
        assert_eq!(
            browser_tab_slider_volume(f64::NAN, config.popup_width as f32, &config),
            0.0
        );
    }

    #[test]
    fn window_list_slider_draws_percent_label_and_unity_marker() {
        let config = DockConfig::default();
        let stream = AudioStream {
            id: 77,
            name: "Firefox".to_owned(),
            application_id: Some("firefox".to_owned()),
            process_id: None,
            window_title: None,
            volume: 1.5,
            muted: false,
        };
        let mut commands = Vec::new();
        append_window_list_audio_control(
            &mut commands,
            &stream,
            AudioControlStyle {
                config: &config,
                popup_width: config.popup_width as f32,
                item_bottom: 100.0,
                scale: 1.0,
                text_color: (255, 255, 255),
                font_family: Some("Noto Serif"),
                unmuted_icon: Some(wgpu_api::TextureId::new(1)),
                muted_icon: Some(wgpu_api::TextureId::new(2)),
            },
            0,
            1,
        );
        assert!(commands.iter().any(|command| matches!(
            command,
            wgpu_api::DrawCommand::TextWithFont { content, .. } if content == "150%"
        )));
        assert!(commands
            .iter()
            .any(|command| matches!(command, wgpu_api::DrawCommand::Circle { .. })));
        assert!(commands.iter().any(|command| matches!(
            command,
            wgpu_api::DrawCommand::Image { texture, .. }
                if *texture == wgpu_api::TextureId::new(1)
        )));
        assert_eq!(commands.len(), 6);
    }

    #[test]
    fn multiple_application_mixer_labels_are_numbered() {
        let config = DockConfig::default();
        let stream = AudioStream {
            id: 88,
            name: "Firefox media".to_owned(),
            application_id: Some("firefox".to_owned()),
            process_id: None,
            window_title: None,
            volume: 0.75,
            muted: false,
        };
        let mut commands = Vec::new();
        append_window_list_audio_control(
            &mut commands,
            &stream,
            AudioControlStyle {
                config: &config,
                popup_width: config.popup_width as f32,
                item_bottom: 100.0,
                scale: 1.0,
                text_color: (255, 255, 255),
                font_family: Some("Noto Serif"),
                unmuted_icon: None,
                muted_icon: None,
            },
            1,
            2,
        );
        assert!(commands.iter().any(|command| matches!(
            command,
            wgpu_api::DrawCommand::TextWithFont { content, .. } if content == "2: 75%"
        )));
    }

    #[test]
    fn window_list_titles_use_the_registered_popup_font() {
        let command = window_list_title_text_command(
            wgpu_api::Point::new(8.0, 20.0),
            "Firefox\ntitle".to_owned(),
            16.0,
            wgpu_api::Color::WHITE,
            0.0,
            Some("Noto Serif"),
        );

        assert!(matches!(
            command,
            wgpu_api::DrawCommand::TextWithFont {
                content,
                font_family,
                ..
            } if content == "Firefox\ntitle" && font_family == "Noto Serif"
        ));
    }

    #[test]
    fn popup_border_style_controls_outer_perimeter() {
        let mut commands = Vec::new();
        append_popup_border(
            &mut commands,
            100.0,
            60.0,
            &PopupBorderStyle::Full,
            (255, 255, 255),
            2.0,
            4.0,
        );
        assert_eq!(commands.len(), 4);

        commands.clear();
        append_popup_border(
            &mut commands,
            100.0,
            60.0,
            &PopupBorderStyle::Dashes,
            (255, 255, 255),
            2.0,
            4.0,
        );
        assert!(commands.len() > 4);

        commands.clear();
        append_popup_border(
            &mut commands,
            100.0,
            60.0,
            &PopupBorderStyle::None,
            (255, 255, 255),
            2.0,
            4.0,
        );
        assert!(commands.is_empty());
    }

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
        let rows = vec![
            WrappedPopupRow {
                text: "one".to_owned(),
                line_count: 1,
                height: 40,
            },
            WrappedPopupRow {
                text: "two lines".to_owned(),
                line_count: 2,
                height: 60,
            },
            WrappedPopupRow {
                text: "three".to_owned(),
                line_count: 1,
                height: 40,
            },
        ];
        let anchor_y = 0.0;
        let rows_top = anchor_y - total_row_height(&rows) as f64;
        let pointer_y = rows_top + 40.0 + 30.0;

        assert_eq!(
            hovered_row_for_popup(100.0, pointer_y, 0.0, 200.0, anchor_y, &rows),
            1
        );
    }

    #[test]
    fn preview_frame_height_uses_the_selected_stream_aspect_ratio() {
        let width = 420;
        let border = 8.0;
        let selected_dimensions = Some((1200, 900));
        let frame_height = frame_height_for_dimensions(width, border, selected_dimensions);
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
    fn missing_capture_frame_does_not_reserve_a_placeholder_block() {
        assert_eq!(frame_height_for_dimensions(320, 8.0, None), 0);
    }

    #[test]
    fn cached_texture_restores_preview_dimensions_after_capture_metadata_is_cleared() {
        let dimensions = preview_dimensions(None, Some((960, 1080)), true);

        assert_eq!(dimensions, Some((960, 1080)));
        assert_eq!(frame_height_for_dimensions(320, 8.0, dimensions), 359);
    }

    #[test]
    fn stale_dimensions_do_not_create_a_placeholder_without_the_texture() {
        let dimensions = preview_dimensions(None, Some((960, 1080)), false);

        assert_eq!(dimensions, None);
        assert_eq!(frame_height_for_dimensions(320, 8.0, dimensions), 0);
    }

    #[test]
    fn stale_source_dimensions_do_not_warn_when_no_preview_texture_is_drawn() {
        let frame_rect = Rect {
            x: 4.0,
            y: 4.0,
            width: 312.0,
            height: 1.0,
        };
        let image_rect = aspect_fit_rect(frame_rect, 958, 511);

        assert!(!should_warn_preview_aspect_mismatch(
            958, 511, image_rect, false
        ));
        assert!(!preview_texture_is_drawable(true, frame_rect));
    }

    #[test]
    fn correctly_fitted_image_with_preview_inset_does_not_warn() {
        let image_rect = Rect {
            x: 1.0,
            y: 0.0,
            width: 310.0,
            height: 124.0,
        };

        assert!(!should_warn_preview_aspect_mismatch(
            820, 328, image_rect, true
        ));
    }

    #[test]
    fn visible_preview_with_a_real_aspect_mismatch_still_warns() {
        let frame_rect = Rect {
            x: 4.0,
            y: 4.0,
            width: 312.0,
            height: 120.0,
        };
        let stretched_image = Rect {
            x: frame_rect.x,
            y: frame_rect.y,
            width: frame_rect.width,
            height: frame_rect.height,
        };

        assert!(should_warn_preview_aspect_mismatch(
            958,
            511,
            stretched_image,
            true
        ));
        assert!(preview_texture_is_drawable(true, frame_rect));
    }

    #[test]
    fn persistent_preview_aspect_warning_logs_once_until_it_changes_or_recovers() {
        let stream_idx = usize::MAX - 7;
        let image_rect = Rect {
            x: 0.0,
            y: 0.0,
            width: 312.0,
            height: 120.0,
        };

        assert!(should_log_preview_aspect_mismatch(
            stream_idx, true, 958, 511, image_rect
        ));
        assert!(!should_log_preview_aspect_mismatch(
            stream_idx, true, 958, 511, image_rect
        ));
        assert!(should_log_preview_aspect_mismatch(
            stream_idx, true, 960, 511, image_rect
        ));
        assert!(!should_log_preview_aspect_mismatch(
            stream_idx, false, 960, 511, image_rect
        ));
        assert!(should_log_preview_aspect_mismatch(
            stream_idx, true, 958, 511, image_rect
        ));
    }

    #[test]
    fn persistent_window_list_warnings_log_once_until_the_condition_changes_or_recovers() {
        let category = "test-window-list-warning";

        assert!(should_log_window_list_warning(category, true, 1));
        assert!(!should_log_window_list_warning(category, true, 1));
        assert!(should_log_window_list_warning(category, true, 2));
        assert!(!should_log_window_list_warning(category, false, 0));
        assert!(should_log_window_list_warning(category, true, 1));
    }

    #[test]
    fn active_frame_dimensions_are_used_before_a_texture_is_uploaded() {
        assert_eq!(
            preview_dimensions(Some((1920, 1080)), Some((960, 1080)), false),
            Some((1920, 1080))
        );
    }

    #[test]
    fn missing_cached_texture_requests_frame_upload_even_without_new_generation() {
        assert!(should_upload_preview_frame(false, false));
        assert!(!should_upload_preview_frame(false, true));
        assert!(should_upload_preview_frame(true, true));
    }

    #[test]
    fn failed_frame_refresh_reuses_the_last_cached_preview() {
        let cached = wgpu_api::TextureId::new(17);

        assert_eq!(select_preview_texture(None, Some(cached)), Some(cached));
    }

    #[test]
    fn preview_target_dimensions_use_physical_block_size_at_output_scale() {
        let logical_block = preview_frame_rect(320.0, 184.0, 4.0);
        let physical_block = preview_frame_rect(640.0, 368.0, 8.0);

        assert_eq!(frame_target_dimensions(logical_block), (312, 176));
        assert_eq!(frame_target_dimensions(physical_block), (624, 352));
    }

    #[test]
    fn preview_close_button_is_a_bounded_top_right_square() {
        let rect = preview_close_button_rect(320.0, 180.0, 16.0, 8.0)
            .expect("visible frame should have room for the close control");
        assert_eq!(
            (rect.x, rect.y, rect.width, rect.height),
            (296.0, 8.0, 16.0, 16.0)
        );
        assert!(preview_close_button_contains(rect, 300.0, 12.0));
        assert!(!preview_close_button_contains(rect, 295.0, 12.0));
        assert!(!preview_close_button_contains(rect, 300.0, 24.0));
        assert!(preview_close_button_rect(320.0, 12.0, 16.0, 8.0).is_none());
    }

    #[test]
    fn preview_image_matches_block_when_block_uses_source_aspect_ratio() {
        let dimensions = Some((1920, 1080));
        let frame_height = frame_height_for_dimensions(320, 8.0, dimensions);
        let block = preview_frame_rect(320.0, frame_height as f32, 4.0);
        let image = aspect_fit_rect(block, 1920, 1080);

        assert!(image_matches_preview_block(block, image, 1.0));
    }
}
