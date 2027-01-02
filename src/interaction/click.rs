//! Click detection and processing.
//!
//! Handles clicks on dock icons, popup rows, and context menu items.
//! Maps pointer coordinates to UI elements and triggers actions.

use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind};
use std::collections::HashMap;
use wayland_client::backend::ObjectId;
use wayland_client::Proxy;

use crate::app::popup_layout::{context_menu_rows, row_index_at_scaled_y, total_row_height};
use crate::geometry::popup::{PopupGeometry, PopupPlacement, PopupType};
use crate::handlers::dock::{get_windows_for_app, handle_dock_press, handle_dock_release};
use crate::handlers::popup::{execute_menu_action, open_context_menu, open_tray_context_menu};
use crate::models::system::WindowId;
use crate::pointer::coordinates::calculate_popup_anchor;
use crate::services::browser_tabs::{BrowserTab, BrowserTabCommand};
use smithay_client_toolkit::shell::WaylandSurface;

use crate::AppState;

pub(crate) const BTN_LEFT: u32 = 272;
const BTN_RIGHT: u32 = 273;
pub(crate) const BTN_MIDDLE: u32 = 274;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviewFrameClickAction {
    Focus,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrowserTabClickAction {
    Activate,
    Close,
}

fn browser_tab_click_action(button: u32, on_close_box: bool) -> Option<BrowserTabClickAction> {
    match button {
        BTN_LEFT if on_close_box => Some(BrowserTabClickAction::Close),
        BTN_LEFT => Some(BrowserTabClickAction::Activate),
        BTN_MIDDLE => Some(BrowserTabClickAction::Close),
        _ => None,
    }
}

fn preview_frame_click_action(
    button: u32,
    x: f32,
    y: f32,
    frame_height: i32,
    close_button: Option<wgpu_api::Rect>,
) -> Option<PreviewFrameClickAction> {
    if button != BTN_LEFT || frame_height <= 0 || y < 0.0 || y >= frame_height as f32 {
        return None;
    }

    if close_button
        .is_some_and(|rect| crate::app::window_list::preview_close_button_contains(rect, x, y))
    {
        Some(PreviewFrameClickAction::Close)
    } else {
        Some(PreviewFrameClickAction::Focus)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusPanel {
    Audio,
    Bluetooth,
    Rclone,
    Process,
}

fn close_other_status_panels(state: &mut AppState, keep_open: Option<StatusPanel>) -> bool {
    let mut changed = false;

    for (panel_flag, panel) in [
        (&mut state.audio_panel_open, StatusPanel::Audio),
        (&mut state.bluetooth_panel_open, StatusPanel::Bluetooth),
        (&mut state.rclone_panel_open, StatusPanel::Rclone),
        (&mut state.process_panel_open, StatusPanel::Process),
    ] {
        if keep_open == Some(panel) {
            continue;
        }
        if *panel_flag {
            *panel_flag = false;
            changed = true;
        }
    }

    if changed {
        state.needs_redraw = true;
    }

    changed
}

fn close_status_panels(state: &mut AppState) -> bool {
    let any_open = state.audio_panel_open
        || state.bluetooth_panel_open
        || state.rclone_panel_open
        || state.process_panel_open;

    if !any_open {
        return false;
    }

    state.audio_panel_open = false;
    state.bluetooth_panel_open = false;
    state.rclone_panel_open = false;
    state.process_panel_open = false;
    state.audio_slider_drag = None;
    state.set_rclone_monitor_enabled(false);
    state.set_process_monitor_enabled(false);
    state.needs_redraw = true;
    true
}

/// Processes all pointer click events (press and release).
///
/// Handles clicks on dock icons, popup rows, context menu items,
/// and widget bar buttons. Maps pointer coordinates to UI elements
/// and triggers the appropriate actions (focus, launch, close, etc.).
///
/// # Returns
/// `true` if any state changed and a redraw is needed.
pub fn handle_click_events(
    state: &mut AppState,
    events: &[PointerEvent],
    apps_in_dock: &[String],
    running_by_app: &HashMap<String, Vec<ObjectId>>,
    scale_factor: f32,
    layout: (i32, i32, i32, i32),
) -> bool {
    let (dock_height, _, _spacing, _) = layout;
    let mut layer_changed = false;

    let ptr_log_x = state.interaction.pointer_position.x as i32;
    let ptr_log_y = state.interaction.pointer_position.y as i32;

    // Use the same canonical icon hit-test as hover, drag, scroll, and DnD.
    // A Y-only check previously allowed context menus to open on empty dock
    // space and made click targeting disagree with the drawn icon positions.
    let is_over_icons = state
        .get_app_id_at_location(
            state.interaction.pointer_position.x,
            state.interaction.pointer_position.y,
        )
        .is_some();

    let (dock_width, dock_height_val, dock_scale) = state
        .docks
        .first()
        .map(|d| (d.width, d.height, d.scale_factor))
        .unwrap_or((state.width as u32, dock_height as u32, scale_factor as f64));

    let phys_width = (dock_width as f64 * dock_scale).round() as i32;
    let phys_dock_height = (dock_height_val as f64 * dock_scale).round() as i32;
    for event in events {
        let is_dock_handle_surface = state.docks.iter().any(|dock| {
            dock.dock_handle_surface
                .as_ref()
                .is_some_and(|handle| handle.surface == event.surface)
        });
        if is_dock_handle_surface {
            if matches!(
                event.kind,
                PointerEventKind::Press {
                    button: BTN_LEFT,
                    ..
                }
            ) {
                let handle_scale = state.docks.iter().find_map(|dock| {
                    let handle = dock.dock_handle_surface.as_ref()?;
                    (handle.surface == event.surface).then_some(handle.scale_factor)
                });
                if crate::app::dock_handle::settings_icon_contains(
                    event.position.0,
                    event.position.1,
                    &state.config.anchor,
                ) {
                    if let Some((output_name, output_size, dock_size)) =
                        state.docks.iter().find_map(|dock| {
                            let handle = dock.dock_handle_surface.as_ref()?;
                            if handle.surface != event.surface {
                                return None;
                            }
                            let info = state.output_state.info(&dock.output)?;
                            Some((
                                info.name.clone(),
                                info.logical_size.unwrap_or((1920, 1080)),
                                (dock.width as i32, dock.height as i32),
                            ))
                        })
                    {
                        let position = crate::app::standalone_widgets::popup_position(
                            crate::app::standalone_widgets::StandaloneWidget::Settings,
                            &state.config,
                            dock_size,
                            (output_size.0, output_size.1),
                        );
                        if let Err(error) = state
                            .standalone_widget_processes
                            .toggle_with_keyboard_state(
                                crate::app::standalone_widgets::StandaloneWidget::Settings,
                                position,
                                output_name.as_deref(),
                                &[],
                                None,
                            )
                        {
                            tracing::error!(%error, "Failed to toggle Settings widget");
                        }
                    }
                } else if handle_scale.is_some_and(|scale| {
                    crate::app::dock_handle::handle_contains(
                        event.position.0,
                        event.position.1,
                        scale,
                        &state.config.anchor,
                    )
                }) {
                    state.toggle_dock_visibility();
                    layer_changed = true;
                }
            }
            continue;
        }
        if state.docks.iter().any(|dock| {
            dock.date_time_block_surface
                .as_ref()
                .is_some_and(|block| block.surface.wl_surface() == &event.surface)
        }) {
            continue;
        }
        if crate::app::running_apps_block::is_running_apps_block_surface(state, &event.surface) {
            continue;
        }
        if crate::app::screen_grid::is_screen_grid_surface(state, &event.surface) {
            continue;
        }
        match event.kind {
            PointerEventKind::Leave { .. } => {}
            PointerEventKind::Press { button, .. } => {
                let event_on_dock_surface = state
                    .docks
                    .iter()
                    .any(|dock| dock.surface.wl_surface() == &event.surface);
                let event_on_widget_bar_surface =
                    state.is_status_widget_bar_surface(&event.surface);
                let event_on_audio_player_surface = state.is_audio_player_surface(&event.surface);
                let event_on_audio_popup = state.docks.iter().any(|dock| {
                    dock.audio_popup
                        .as_ref()
                        .is_some_and(|popup| popup.surface == event.surface)
                });
                let event_on_bluetooth_popup = state.docks.iter().any(|dock| {
                    dock.bluetooth_popup
                        .as_ref()
                        .is_some_and(|popup| popup.surface == event.surface)
                });
                let event_on_rclone_popup = state.docks.iter().any(|dock| {
                    dock.rclone_popup
                        .as_ref()
                        .is_some_and(|popup| popup.surface == event.surface)
                });
                let event_on_process_popup = state.docks.iter().any(|dock| {
                    dock.process_popup
                        .as_ref()
                        .is_some_and(|popup| popup.surface == event.surface)
                });
                if event_on_audio_popup {
                    if button == BTN_LEFT {
                        state.audio_slider_drag = crate::app::audio_popup::slider_target_at(
                            &state.audio_snapshot,
                            event.position.0,
                            event.position.1,
                        );
                    }
                    continue;
                }
                if event_on_bluetooth_popup || event_on_rclone_popup || event_on_process_popup {
                    continue;
                }

                if (event_on_dock_surface
                    || event_on_widget_bar_surface
                    || event_on_audio_player_surface)
                    && button == BTN_LEFT
                    && state.audio_button_at_surface(
                        &event.surface,
                        event.position.0,
                        event.position.1,
                    )
                {
                    if let Some(control) = state.media_control_at_surface(
                        &event.surface,
                        event.position.0,
                        event.position.1,
                    ) {
                        let _ = state
                            .send_audio_action(crate::models::AudioAction::MediaControl(control));
                        continue;
                    }
                    let should_open_audio_panel = !state.audio_panel_open;
                    if should_open_audio_panel {
                        close_other_status_panels(state, Some(StatusPanel::Audio));
                        state.audio_panel_open = true;
                        state.set_rclone_monitor_enabled(false);
                        state.set_process_monitor_enabled(false);
                        state.close_context_menu_now();
                        state.close_window_list_now();
                    } else {
                        state.audio_panel_open = false;
                        state.audio_slider_drag = None;
                    }
                    state.needs_redraw = true;
                    layer_changed = true;
                    continue;
                }

                let event_on_dashed_block_surface = state.docks.iter().any(|dock| {
                    dock.dashed_block_surface
                        .as_ref()
                        .is_some_and(|block| block.surface.wl_surface() == &event.surface)
                });

                if event_on_dashed_block_surface && button == BTN_LEFT {
                    if let Some(widget) = state.standalone_widget_at_dashed_block(
                        &event.surface,
                        event.position.0,
                        event.position.1,
                    ) {
                        let placement = state
                            .docks
                            .iter()
                            .find(|dock| {
                                dock.dashed_block_surface.as_ref().is_some_and(|block| {
                                    block.surface.wl_surface() == &event.surface
                                })
                            })
                            .map(|dock| {
                                let output_info = state.output_state.info(&dock.output);
                                let output_size = output_info
                                    .as_ref()
                                    .and_then(|info| info.logical_size)
                                    .unwrap_or((1920, 1080));
                                let position = crate::app::standalone_widgets::popup_position(
                                    widget,
                                    &state.config,
                                    (dock.width as i32, dock.height as i32),
                                    output_size,
                                );
                                let output_name = output_info.and_then(|info| info.name.clone());
                                (position, output_name)
                            })
                            .unwrap_or(((12, 12), None));
                        let keyboard_layouts = state
                            .keyboard_layout_names
                            .iter()
                            .filter_map(|layout| {
                                crate::app::system_bar::normalize_layout_label(layout)
                            })
                            .collect::<Vec<_>>();
                        let selected_layout = (!state.system_bar.keyboard_layout.is_empty()
                            && state.system_bar.keyboard_layout != "--")
                            .then_some(state.system_bar.keyboard_layout.as_str());
                        if let Err(error) = state
                            .standalone_widget_processes
                            .toggle_with_keyboard_state(
                                widget,
                                placement.0,
                                placement.1.as_deref(),
                                &keyboard_layouts,
                                selected_layout,
                            )
                        {
                            tracing::error!(?widget, %error, "Failed to toggle standalone status widget");
                        }
                        continue;
                    }
                }

                // Clicks on the widget bar's Bluetooth control toggle the dock popup.
                let bt_on_widget_bar = state.bluetooth_button_at_surface(
                    &event.surface,
                    event.position.0,
                    event.position.1,
                );
                if (event_on_dock_surface || event_on_widget_bar_surface)
                    && button == BTN_LEFT
                    && bt_on_widget_bar
                {
                    let should_open_bluetooth_panel = !state.bluetooth_panel_open;
                    if should_open_bluetooth_panel {
                        close_other_status_panels(state, Some(StatusPanel::Bluetooth));
                        state.bluetooth_panel_open = true;
                        state.audio_slider_drag = None;
                        state.set_process_monitor_enabled(false);
                        state.set_rclone_monitor_enabled(false);
                        state.close_context_menu_now();
                        state.close_window_list_now();
                    } else {
                        state.bluetooth_panel_open = false;
                    }
                    state.needs_redraw = true;
                    layer_changed = true;
                    continue;
                }

                if (event_on_dock_surface || event_on_widget_bar_surface)
                    && button == BTN_LEFT
                    && state.rclone_button_at_surface(
                        &event.surface,
                        event.position.0,
                        event.position.1,
                    )
                {
                    let should_open_rclone_panel = !state.rclone_panel_open;
                    if should_open_rclone_panel {
                        close_other_status_panels(state, Some(StatusPanel::Rclone));
                        state.rclone_panel_open = true;
                        state.audio_slider_drag = None;
                        state.set_process_monitor_enabled(false);
                        state.set_rclone_monitor_enabled(true);
                        state.rclone_page = 0;
                        state.close_context_menu_now();
                        state.close_window_list_now();
                    } else {
                        state.rclone_panel_open = false;
                        state.set_rclone_monitor_enabled(false);
                    }
                    state.needs_redraw = true;
                    layer_changed = true;
                    continue;
                }

                if (event_on_dock_surface || event_on_widget_bar_surface)
                    && button == BTN_LEFT
                    && state.process_button_at_surface(
                        &event.surface,
                        event.position.0,
                        event.position.1,
                    )
                {
                    let should_open_process_panel = !state.process_panel_open;
                    if should_open_process_panel {
                        close_other_status_panels(state, Some(StatusPanel::Process));
                        state.process_panel_open = true;
                        state.audio_slider_drag = None;
                        state.set_rclone_monitor_enabled(false);
                        state.set_process_monitor_enabled(true);
                        state.process_page = 0;
                        state.close_context_menu_now();
                        state.close_window_list_now();
                    } else {
                        state.process_panel_open = false;
                        state.set_process_monitor_enabled(false);
                    }
                    state.needs_redraw = true;
                    layer_changed = true;
                    continue;
                }

                // While any status popup is open, clicks outside it only dismiss
                // the popup; they must not accidentally activate a dock icon.
                if state.audio_panel_open
                    || state.bluetooth_panel_open
                    || state.rclone_panel_open
                    || state.process_panel_open
                {
                    continue;
                }

                if let Some(tray_index) =
                    state.tray_item_at_surface(&event.surface, event.position.0, event.position.1)
                {
                    // Right-click opens the dock's shared tray context menu;
                    // use parent-local coordinates for popup placement.
                    if button == BTN_RIGHT {
                        let (anchor_x, anchor_y) = crate::pointer::coordinates::map_coordinates(
                            event,
                            state,
                            None,
                            scale_factor,
                        );
                        layer_changed |= open_tray_context_menu(
                            state,
                            tray_index,
                            anchor_x.round() as i32,
                            anchor_y.round() as i32,
                        );
                    }
                    continue;
                }
                // A left press on the context-menu surface belongs to the
                // menu and must remain open until Release selects the item.
                // Only clicks outside the popup dismiss it.
                // Only dismiss if the context menu popup actually exists (rendered).
                if state.menu_state.is_open && button == BTN_LEFT {
                    let context_popup_exists = state
                        .docks
                        .iter()
                        .any(|dock| dock.context_menu_popup.as_ref().is_some());
                    let on_context_popup = state.docks.iter().any(|dock| {
                        dock.context_menu_popup
                            .as_ref()
                            .is_some_and(|popup| popup.surface == event.surface)
                    });
                    let pointer_inside_context_popup = state.docks.iter().any(|dock| {
                        if dock.surface.wl_surface() != &event.surface {
                            return false;
                        }
                        dock.context_menu_popup.as_ref().is_some_and(|popup| {
                            crate::app::dock_layout::pointer_in_surface_rect(
                                state.interaction.pointer_position.x as f32,
                                state.interaction.pointer_position.y as f32,
                                dock.width as f32,
                                &state.config.anchor,
                                (
                                    popup.position.0 as f32,
                                    popup.position.1 as f32,
                                    popup.width as f32,
                                    popup.height as f32,
                                ),
                            )
                        })
                    });

                    // If the popup doesn't exist (rendering disabled), close the menu state
                    // and let the click fall through to normal dock handling
                    if !context_popup_exists {
                        layer_changed |= state.close_context_menu_now();
                    } else if !on_context_popup {
                        if !pointer_inside_context_popup {
                            layer_changed |= state.request_context_menu_close();
                        }
                        continue;
                    }
                }

                // If window list popup is open, check if this press event is on a popup surface or inside its bounds
                if state.window_list_state.is_open {
                    let window_popup_hit = state.docks.iter().find_map(|dock| {
                        let popup = dock.window_list_popup.as_ref()?;
                        let on_popup_surface = event.surface == popup.surface;
                        if !on_popup_surface && dock.surface.wl_surface() != &event.surface {
                            return None;
                        }
                        let (local_x, local_y) = if on_popup_surface {
                            event.position
                        } else {
                            let (surface_x, surface_y) =
                                pointer_in_surface_space(state, dock.width as f32);
                            (
                                surface_x - popup.position.0 as f64,
                                surface_y - popup.position.1 as f64,
                            )
                        };
                        let inside_popup = on_popup_surface
                            || (local_x >= 0.0
                                && local_x < popup.width as f64
                                && local_y >= 0.0
                                && local_y < popup.height as f64);
                        inside_popup.then(|| {
                            (
                                popup.width,
                                popup.height,
                                dock.output.id(),
                                local_x,
                                local_y,
                            )
                        })
                    });
                    let on_hover_popup = state.docks.iter().any(|dock| {
                        dock.hover_popup
                            .as_ref()
                            .is_some_and(|popup| popup.surface == event.surface)
                    });

                    if button == BTN_LEFT {
                        state.window_list_audio_mute_click = false;
                        if let Some((popup_width, popup_height, output_id, local_x, local_y)) =
                            window_popup_hit.as_ref()
                        {
                            let tab_rows = if let Some(app_id) =
                                state.window_list_state.target_app_id.as_deref()
                            {
                                crate::app::window_list::browser_tabs_for_app(
                                    state.browser_tabs_bridge.as_ref(),
                                    app_id,
                                )
                            } else {
                                Vec::new()
                            };
                            let target_app_id = state.window_list_state.target_app_id.clone();
                            let browser_tab_mute_target = if tab_rows.is_empty() {
                                None
                            } else if let Some(app_id) = target_app_id.as_deref() {
                                let titles = window_list_row_titles(
                                    state,
                                    running_by_app,
                                    app_id,
                                    output_id,
                                );
                                let title_refs: Vec<&str> =
                                    titles.iter().map(String::as_str).collect();
                                let renderer = state.gpu_context.as_mut();
                                crate::app::window_list::browser_tab_mute_for_pointer(
                                    &tab_rows,
                                    crate::app::window_list::PopupRowPointerContext {
                                        row_titles: &title_refs,
                                        row_process_ids: &[],
                                        config: &state.config,
                                        scale: dock_scale as f32,
                                        popup_width: *popup_width as f32,
                                        popup_height: *popup_height as f32,
                                        local_pointer: (*local_x, *local_y),
                                        renderer,
                                    },
                                )
                            } else {
                                None
                            };
                            if let Some((tab, muted)) = browser_tab_mute_target {
                                state.window_list_audio_mute_click = true;
                                send_browser_tab_command(
                                    state,
                                    &tab,
                                    BrowserTabCommand::SetTabMute {
                                        tab_id: tab.tab_id,
                                        muted,
                                    },
                                );
                                layer_changed = true;
                            } else {
                                let audio_mute_target = if tab_rows.is_empty() {
                                    if let Some(app_id) = target_app_id.as_deref() {
                                        let row_details = window_list_row_details(
                                            state,
                                            running_by_app,
                                            app_id,
                                            output_id,
                                        );
                                        let titles: Vec<String> = row_details
                                            .iter()
                                            .map(|(title, _)| title.clone())
                                            .collect();
                                        let row_process_ids: Vec<Option<u32>> = row_details
                                            .iter()
                                            .map(|(_, process_id)| *process_id)
                                            .collect();
                                        let title_refs: Vec<&str> =
                                            titles.iter().map(String::as_str).collect();
                                        let renderer = state.gpu_context.as_mut();
                                        crate::app::window_list::audio_stream_mute_for_pointer(
                                            &state.audio_snapshot,
                                            app_id,
                                            crate::app::window_list::PopupRowPointerContext {
                                                row_titles: &title_refs,
                                                row_process_ids: &row_process_ids,
                                                config: &state.config,
                                                scale: dock_scale as f32,
                                                popup_width: *popup_width as f32,
                                                popup_height: *popup_height as f32,
                                                local_pointer: (*local_x, *local_y),
                                                renderer,
                                            },
                                        )
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                };
                                if let Some((stream_id, muted)) = audio_mute_target {
                                    state.window_list_audio_mute_click = true;
                                    state.set_audio_stream_muted(stream_id, muted);
                                    layer_changed = true;
                                } else {
                                    let stream_id = if tab_rows.is_empty() {
                                        if let Some(app_id) = target_app_id.as_deref() {
                                            let row_details = window_list_row_details(
                                                state,
                                                running_by_app,
                                                app_id,
                                                output_id,
                                            );
                                            let titles: Vec<String> = row_details
                                                .iter()
                                                .map(|(title, _)| title.clone())
                                                .collect();
                                            let row_process_ids: Vec<Option<u32>> = row_details
                                                .iter()
                                                .map(|(_, process_id)| *process_id)
                                                .collect();
                                            let title_refs: Vec<&str> =
                                                titles.iter().map(String::as_str).collect();
                                            let renderer = state.gpu_context.as_mut();
                                            crate::app::window_list::audio_stream_slider_for_pointer(
                                                &state.audio_snapshot,
                                                app_id,
                                                crate::app::window_list::PopupRowPointerContext {
                                                    row_titles: &title_refs,
                                                    row_process_ids: &row_process_ids,
                                                    config: &state.config,
                                                    scale: dock_scale as f32,
                                                    popup_width: *popup_width as f32,
                                                    popup_height: *popup_height as f32,
                                                    local_pointer: (*local_x, *local_y),
                                                    renderer,
                                                },
                                            )
                                        } else {
                                            None
                                        }
                                    } else {
                                        None
                                    };
                                    if let Some(stream_id) = stream_id {
                                        state.window_list_audio_drag = Some(stream_id);
                                        let volume =
                                            crate::app::window_list::audio_stream_slider_volume(
                                                *local_x,
                                                *popup_width as f32,
                                                &state.config,
                                            );
                                        state.set_audio_stream_volume(stream_id, volume);
                                        layer_changed = true;
                                    }
                                }
                            }
                            if !tab_rows.is_empty() {
                                if let Some(app_id) =
                                    state.window_list_state.target_app_id.as_deref()
                                {
                                    let titles = window_list_row_titles(
                                        state,
                                        running_by_app,
                                        app_id,
                                        output_id,
                                    );
                                    let title_refs: Vec<&str> =
                                        titles.iter().map(String::as_str).collect();
                                    let renderer = state.gpu_context.as_mut();
                                    if let Some(tab) =
                                        crate::app::window_list::browser_tab_slider_for_pointer(
                                            &tab_rows,
                                            crate::app::window_list::PopupRowPointerContext {
                                                row_titles: &title_refs,
                                                row_process_ids: &[],
                                                config: &state.config,
                                                scale: dock_scale as f32,
                                                popup_width: *popup_width as f32,
                                                popup_height: *popup_height as f32,
                                                local_pointer: (*local_x, *local_y),
                                                renderer,
                                            },
                                        )
                                    {
                                        let volume =
                                            crate::app::window_list::browser_tab_slider_volume(
                                                *local_x,
                                                *popup_width as f32,
                                                &state.config,
                                            );
                                        state.window_list_browser_tab_drag = Some(tab.clone());
                                        send_browser_tab_command(
                                            state,
                                            &tab,
                                            BrowserTabCommand::SetTabVolume {
                                                tab_id: tab.tab_id,
                                                volume,
                                            },
                                        );
                                        layer_changed = true;
                                    }
                                }
                            }
                        }
                    }

                    let clicked_on_popup = window_popup_hit.is_some() || on_hover_popup;

                    if clicked_on_popup {
                        layer_changed = true;
                        continue;
                    } else {
                        layer_changed |= state.request_window_list_close();
                    }
                }

                // Normal dock actions only belong to the dock surface itself.
                // Popup surfaces must never fall through into dock launch/menu
                // handling, even when their bounds overlap an icon.
                if !event_on_dock_surface {
                    continue;
                }

                match button {
                    BTN_LEFT if is_over_icons => {
                        layer_changed |= handle_dock_press(
                            state,
                            button,
                            ptr_log_x,
                            ptr_log_y,
                            apps_in_dock,
                            layout,
                            scale_factor,
                        );
                    }
                    BTN_RIGHT if is_over_icons => {
                        // Context menu and window list are mutually exclusive.
                        layer_changed |= state.close_window_list_now();
                        layer_changed |= open_context_menu(
                            state,
                            ptr_log_x,
                            apps_in_dock,
                            running_by_app,
                            scale_factor,
                            layout,
                        );
                    }
                    BTN_MIDDLE if is_over_icons => {
                        // Middle-click no longer triggers window list — hover is the primary trigger
                        // (see src/pointer/motion.rs for hover-based window list opening)
                    }
                    _ => {}
                }
            }
            PointerEventKind::Release { button, .. } => {
                if let Some(stream_id) = state.window_list_audio_drag.take() {
                    if button == BTN_LEFT {
                        if let Some((local_x, popup_width)) = state.docks.iter().find_map(|dock| {
                            let popup = dock.window_list_popup.as_ref()?;
                            let local_x = if event.surface == popup.surface {
                                event.position.0
                            } else {
                                let (surface_x, _) =
                                    pointer_in_surface_space(state, dock.width as f32);
                                surface_x - popup.position.0 as f64
                            };
                            Some((local_x, popup.width as f32))
                        }) {
                            let volume = crate::app::window_list::audio_stream_slider_volume(
                                local_x,
                                popup_width,
                                &state.config,
                            );
                            state.set_audio_stream_volume(stream_id, volume);
                        }
                    }
                    layer_changed = true;
                    continue;
                }
                if std::mem::take(&mut state.window_list_audio_mute_click) {
                    layer_changed = true;
                    continue;
                }
                if let Some(tab) = state.window_list_browser_tab_drag.take() {
                    if button == BTN_LEFT {
                        if let Some((local_x, popup_width)) = state.docks.iter().find_map(|dock| {
                            let popup = dock.window_list_popup.as_ref()?;
                            let local_x = if event.surface == popup.surface {
                                event.position.0
                            } else {
                                let (surface_x, _) =
                                    pointer_in_surface_space(state, dock.width as f32);
                                surface_x - popup.position.0 as f64
                            };
                            Some((local_x, popup.width as f32))
                        }) {
                            let volume = crate::app::window_list::browser_tab_slider_volume(
                                local_x,
                                popup_width,
                                &state.config,
                            );
                            send_browser_tab_command(
                                state,
                                &tab,
                                BrowserTabCommand::SetTabVolume {
                                    tab_id: tab.tab_id,
                                    volume,
                                },
                            );
                        }
                    }
                    layer_changed = true;
                    continue;
                }

                let on_rclone_popup = state.docks.iter().any(|dock| {
                    dock.rclone_popup
                        .as_ref()
                        .is_some_and(|popup| popup.surface == event.surface)
                });
                if on_rclone_popup {
                    if button == BTN_LEFT {
                        if crate::app::rclone_popup::minimize_button_at(
                            event.position.0,
                            event.position.1,
                        ) {
                            state.rclone_panel_open = false;
                            state.set_rclone_monitor_enabled(false);
                            state.needs_redraw = true;
                            layer_changed = true;
                            continue;
                        }
                        if let Some(delta) = crate::app::rclone_popup::page_delta_at(
                            event.position.0,
                            event.position.1,
                        ) {
                            let pages = state.rclone_snapshot.mounts.len().div_ceil(8);
                            let max_page = pages.saturating_sub(1);
                            state.rclone_page = if delta < 0 {
                                state.rclone_page.saturating_sub(1)
                            } else {
                                (state.rclone_page + 1).min(max_page)
                            };
                            state.needs_redraw = true;
                            layer_changed = true;
                        }
                    }
                    continue;
                }

                let on_process_popup = state.docks.iter().any(|dock| {
                    dock.process_popup
                        .as_ref()
                        .is_some_and(|popup| popup.surface == event.surface)
                });
                if on_process_popup {
                    if button == BTN_LEFT {
                        if crate::app::process_popup::minimize_button_at(
                            event.position.0,
                            event.position.1,
                        ) {
                            state.process_panel_open = false;
                            state.set_process_monitor_enabled(false);
                            state.needs_redraw = true;
                            layer_changed = true;
                            continue;
                        }
                        if let Some(sort) =
                            crate::app::process_popup::sort_at(event.position.0, event.position.1)
                        {
                            state.process_sort = sort;
                            state.process_page = 0;
                            state.needs_redraw = true;
                            layer_changed = true;
                        } else if let Some(delta) = crate::app::process_popup::page_delta_at(
                            event.position.0,
                            event.position.1,
                        ) {
                            let pages = state.process_snapshot.processes.len().div_ceil(8);
                            let max_page = pages.saturating_sub(1);
                            state.process_page = if delta < 0 {
                                state.process_page.saturating_sub(1)
                            } else {
                                (state.process_page + 1).min(max_page)
                            };
                            state.needs_redraw = true;
                            layer_changed = true;
                        }
                    }
                    continue;
                }

                let on_bluetooth_popup = state.docks.iter().any(|dock| {
                    dock.bluetooth_popup
                        .as_ref()
                        .is_some_and(|popup| popup.surface == event.surface)
                });
                if on_bluetooth_popup {
                    if button == BTN_LEFT {
                        let min_hit = crate::app::bluetooth_popup::minimize_button_at(
                            event.position.0,
                            event.position.1,
                        );
                        if min_hit {
                            state.bluetooth_panel_open = false;
                            state.needs_redraw = true;
                            layer_changed = true;
                            continue;
                        }
                        if let Some(action) = crate::app::bluetooth_popup::action_for_click(
                            &state.bluetooth_snapshot,
                            event.position.0,
                            event.position.1,
                        ) {
                            let _ = state.send_bluetooth_action(action);
                            // **FIX (v1.5.5)**: Trigger immediate redraw so the popup
                            // re-renders with updated state. The Bluetooth monitor sends
                            // a new snapshot asynchronously, but we need to redraw now to
                            // show the action status message and any immediate state changes.
                            // Without this, clicking buttons had no visual feedback.
                            state.needs_redraw = true;
                            layer_changed = true;
                        }
                    }
                    continue;
                }

                let on_audio_popup = state.docks.iter().any(|dock| {
                    dock.audio_popup
                        .as_ref()
                        .is_some_and(|popup| popup.surface == event.surface)
                });
                if on_audio_popup {
                    if button == BTN_LEFT {
                        if crate::app::audio_popup::minimize_button_at(
                            event.position.0,
                            event.position.1,
                        ) {
                            // Hide the mixer popup without toggling the dock or
                            // changing the current PipeWire device/volume state.
                            state.audio_panel_open = false;
                            state.audio_slider_drag = None;
                            state.needs_redraw = true;
                            layer_changed = true;
                            continue;
                        }
                        if let Some(action) = crate::app::audio_popup::action_for_audio_popup_click(
                            &state.audio_snapshot,
                            event.position.0,
                            event.position.1,
                        ) {
                            let _ = state.send_audio_action(action);
                        }
                    }
                    state.audio_slider_drag = None;
                    continue;
                }
                if state.audio_slider_drag.is_some() {
                    state.audio_slider_drag = None;
                }

                let event_on_dock_for_audio = state.docks.iter().any(|dock| {
                    dock.surface.wl_surface() == &event.surface
                        || dock
                            .status_widget_bar
                            .as_ref()
                            .is_some_and(|bar| bar.surface == event.surface)
                        || dock
                            .audio_player_bar
                            .as_ref()
                            .is_some_and(|bar| bar.surface == event.surface)
                        || dock
                            .dashed_block_surface
                            .as_ref()
                            .is_some_and(|block| block.surface.wl_surface() == &event.surface)
                });
                if event_on_dock_for_audio
                    && state.audio_button_at_surface(
                        &event.surface,
                        event.position.0,
                        event.position.1,
                    )
                {
                    continue;
                }
                // Consume releases from the widget bar and standalone shortcut icons.
                if event_on_dock_for_audio
                    && (state.bluetooth_button_at_surface(
                        &event.surface,
                        event.position.0,
                        event.position.1,
                    ) || state
                        .standalone_widget_at_dashed_block(
                            &event.surface,
                            event.position.0,
                            event.position.1,
                        )
                        .is_some())
                {
                    continue;
                }
                if event_on_dock_for_audio
                    && state.rclone_button_at_surface(
                        &event.surface,
                        event.position.0,
                        event.position.1,
                    )
                {
                    continue;
                }
                if event_on_dock_for_audio
                    && state.process_button_at_surface(
                        &event.surface,
                        event.position.0,
                        event.position.1,
                    )
                {
                    continue;
                }
                if close_status_panels(state) {
                    layer_changed = true;
                    continue;
                }

                if state.menu_state.target_tray_item.is_some()
                    && state.menu_state.waiting_for_initial_release
                    && state.menu_state.opened_by_button == Some(button)
                {
                    state.menu_state.waiting_for_initial_release = false;
                    layer_changed = true;
                    continue;
                }

                let tray_hit =
                    state.tray_item_at_surface(&event.surface, event.position.0, event.position.1);
                if let Some(index) = tray_hit {
                    // A tray release cannot complete an application drag operation.
                    state.is_dragging = false;
                    state.dragged_app_id = None;

                    let action = match button {
                        BTN_LEFT => state.tray_items.get(index).map(|item| {
                            if item.item_is_menu {
                                crate::models::TrayActionKind::ContextMenu
                            } else {
                                crate::models::TrayActionKind::Activate
                            }
                        }),
                        BTN_MIDDLE => Some(crate::models::TrayActionKind::SecondaryActivate),
                        BTN_RIGHT => Some(crate::models::TrayActionKind::ContextMenu),
                        _ => None,
                    };
                    if let Some(action) = action {
                        if state.menu_state.is_open {
                            layer_changed |= state.request_context_menu_close();
                        }
                        if state.window_list_state.is_open {
                            layer_changed |= state.request_window_list_close();
                        }
                        let (parent_x, parent_y) = crate::pointer::coordinates::map_coordinates(
                            event,
                            state,
                            None,
                            scale_factor,
                        );
                        let _ = state.send_tray_action(
                            index,
                            action,
                            parent_x.round() as i32,
                            parent_y.round() as i32,
                        );
                    }
                    continue;
                }

                let event_on_dock_surface = state
                    .docks
                    .iter()
                    .any(|dock| dock.surface.wl_surface() == &event.surface);
                if state.menu_state.waiting_for_initial_release
                    && state.menu_state.opened_by_button == Some(button)
                {
                    state.menu_state.waiting_for_initial_release = false;
                    layer_changed = true;
                    continue;
                }

                // 1. Handle Context Menu Click on Release
                if state.menu_state.is_open && !state.menu_state.items.is_empty() {
                    let (anchor_x, anchor_y) =
                        if let Some((x, y)) = state.menu_state.anchor_override {
                            (
                                (x as f64 * dock_scale).round() as i32,
                                (y as f64 * dock_scale).round() as i32,
                            )
                        } else {
                            let target_app = state
                                .menu_state
                                .target_app_id
                                .as_deref()
                                .unwrap_or_default();
                            let anchor_axis = calculate_popup_anchor(
                                state,
                                target_app,
                                apps_in_dock,
                                if crate::app::dock_layout::is_vertical(&state.config.anchor) {
                                    phys_dock_height
                                } else {
                                    phys_width
                                },
                                scale_factor as f64,
                                layout,
                            );
                            if crate::app::dock_layout::is_vertical(&state.config.anchor) {
                                (0, anchor_axis)
                            } else {
                                (anchor_axis, 0)
                            }
                        };
                    let labels: Vec<&str> = state
                        .menu_state
                        .items
                        .iter()
                        .map(|item| item.label.as_str())
                        .collect();
                    let rows = context_menu_rows(&labels, &state.config);
                    let rows_height = total_row_height(&rows).max(1);
                    let geom = PopupGeometry::compute_bounds_for_anchor(
                        PopupType::Custom {
                            width: state.config.context_menu_width as i32,
                            height: rows_height,
                        },
                        PopupPlacement {
                            anchor_x,
                            anchor_y,
                            dock_width: phys_width,
                            dock_height: phys_dock_height,
                            item_count: 1,
                            scale_factor: dock_scale as f32,
                            anchor: state.config.anchor.clone(),
                        },
                    );
                    let menu_x = geom.x;
                    let menu_y = geom.y;
                    let menu_width = (geom.logical_width as f64 * dock_scale).round() as i32;
                    let menu_height = geom.phys_height;

                    let (surface_x, surface_y) = pointer_in_surface_space_for_event(state, event);
                    let mut ptr_phys_x = (surface_x as f32 * dock_scale as f32).round() as i32;
                    let mut ptr_phys_y = (surface_y as f32 * dock_scale as f32).round() as i32;

                    let mut on_popup = false;
                    for dock in &state.docks {
                        if let Some(ref popup) = dock.context_menu_popup {
                            if event.surface == popup.surface {
                                ptr_phys_x = ((event.position.0 + popup.position.0 as f64)
                                    * dock_scale)
                                    .round() as i32;
                                ptr_phys_y = ((event.position.1 + popup.position.1 as f64)
                                    * dock_scale)
                                    .round() as i32;
                                on_popup = true;
                                break;
                            }
                        }
                    }

                    if on_popup
                        || (ptr_phys_x >= menu_x
                            && ptr_phys_x <= menu_x + menu_width
                            && ptr_phys_y >= menu_y
                            && ptr_phys_y <= menu_y + menu_height)
                    {
                        let clicked_idx =
                            row_index_at_scaled_y(ptr_phys_y - menu_y, dock_scale as f32, &rows);
                        let item_type_opt = clicked_idx
                            .and_then(|index| state.menu_state.items.get(index))
                            .map(|item| item.item_type.clone());

                        if let Some(item_type) = item_type_opt {
                            execute_menu_action(state, &item_type);
                        }

                        state.request_context_menu_close();
                        state.is_dragging = false;
                        state.dragged_app_id = None;
                        layer_changed = true;
                        continue;
                    }
                }

                // 2. Handle Window List Click on Release
                if state.window_list_state.is_open {
                    if let Some(ref app_id) = state.window_list_state.target_app_id {
                        let browser_tabs = crate::app::window_list::browser_tabs_for_app(
                            state.browser_tabs_bridge.as_ref(),
                            app_id,
                        );
                        let mut windows = get_windows_for_app(app_id, running_by_app);
                        // Sort by title to match the popup row order in window_list.rs.
                        // The popup sorts windows by title, so the click handler must use
                        // the same order for clicked_idx to index the correct window.
                        let titles: std::collections::HashMap<ObjectId, String> = windows
                            .iter()
                            .map(|id| {
                                (
                                    id.clone(),
                                    state
                                        .windows
                                        .get(&WindowId(id.clone()))
                                        .map(|w| w.title.clone())
                                        .unwrap_or_default(),
                                )
                            })
                            .collect();
                        windows.sort_by(|a, b| {
                            titles
                                .get(a)
                                .unwrap_or(&String::new())
                                .cmp(titles.get(b).unwrap_or(&String::new()))
                        });
                        if !windows.is_empty() || !browser_tabs.is_empty() {
                            let tab_titles: Vec<String> = browser_tabs
                                .iter()
                                .map(|tab| {
                                    crate::app::window_list::browser_tab_row_title(
                                        &tab.title, tab.active,
                                    )
                                })
                                .collect();
                            let row_details = if browser_tabs.is_empty() {
                                let mut details: Vec<(String, Option<u32>)> = windows
                                    .iter()
                                    .filter_map(|id| {
                                        state.windows.get(&WindowId(id.clone())).map(|window| {
                                            (
                                                window.title.clone(),
                                                window.process_id.map(|process_id| process_id.0),
                                            )
                                        })
                                    })
                                    .collect();
                                if details.is_empty() {
                                    details.push((fallback_window_list_row_title(app_id), None));
                                }
                                details
                            } else {
                                tab_titles
                                    .iter()
                                    .map(|title| (title.clone(), None))
                                    .collect()
                            };
                            let row_titles: Vec<&str> = row_details
                                .iter()
                                .map(|(title, _)| title.as_str())
                                .collect();
                            let row_process_ids: Vec<Option<u32>> = row_details
                                .iter()
                                .map(|(_, process_id)| *process_id)
                                .collect();
                            let audio_control_counts: Vec<usize> = if browser_tabs.is_empty() {
                                crate::app::window_list::audio_streams_for_windows(
                                    &state.audio_snapshot,
                                    app_id,
                                    &row_titles,
                                    &row_process_ids,
                                )
                                .iter()
                                .map(Vec::len)
                                .collect()
                            } else {
                                vec![1; row_titles.len()]
                            };
                            let popup_rows =
                                crate::app::window_list::window_list_rows_for_display_with_audio_counts(
                                    &row_titles,
                                    &state.config,
                                    dock_scale as f32,
                                    &audio_control_counts,
                                    state.gpu_context.as_mut(),
                                );
                            let rows_logical_height = total_row_height(&popup_rows);
                            let rows_physical_height =
                                (rows_logical_height as f32 * dock_scale as f32).round() as i32;

                            // Use the actual popup's position and dimensions instead of
                            // recomputing them — the popup calculates frame height dynamically
                            // based on stream aspect ratio, so a fixed constant would be wrong.
                            let (menu_x, menu_y, menu_width, menu_height) = state
                                .docks
                                .iter()
                                .find_map(|dock| {
                                    dock.window_list_popup.as_ref().map(|popup| {
                                        let px =
                                            (popup.position.0 as f64 * dock_scale).round() as i32;
                                        let py =
                                            (popup.position.1 as f64 * dock_scale).round() as i32;
                                        let pw = (popup.width as f64 * dock_scale).round() as i32;
                                        let ph = (popup.height as f64 * dock_scale).round() as i32;
                                        (px, py, pw, ph)
                                    })
                                })
                                .unwrap_or_else(|| {
                                    let anchor_axis = calculate_popup_anchor(
                                        state,
                                        app_id,
                                        apps_in_dock,
                                        if crate::app::dock_layout::is_vertical(
                                            &state.config.anchor,
                                        ) {
                                            phys_dock_height
                                        } else {
                                            phys_width
                                        },
                                        scale_factor as f64,
                                        layout,
                                    );
                                    let (anchor_x, anchor_y) =
                                        if crate::app::dock_layout::is_vertical(
                                            &state.config.anchor,
                                        ) {
                                            (0, anchor_axis)
                                        } else {
                                            (anchor_axis, 0)
                                        };
                                    let geom = PopupGeometry::compute_bounds_for_anchor(
                                        PopupType::Custom {
                                            width: state.config.popup_width as i32,
                                            height: rows_logical_height
                                                + PopupGeometry::WINDOW_LIST_FRAME_HEIGHT,
                                        },
                                        PopupPlacement {
                                            anchor_x,
                                            anchor_y,
                                            dock_width: phys_width,
                                            dock_height: phys_dock_height,
                                            item_count: 1,
                                            scale_factor: dock_scale as f32,
                                            anchor: state.config.anchor.clone(),
                                        },
                                    );
                                    let mw =
                                        (geom.logical_width as f64 * dock_scale).round() as i32;
                                    (geom.x, geom.y, mw, geom.phys_height)
                                });

                            let (surface_x, surface_y) =
                                pointer_in_surface_space_for_event(state, event);
                            let mut ptr_phys_x =
                                (surface_x as f32 * dock_scale as f32).round() as i32;
                            let mut ptr_phys_y =
                                (surface_y as f32 * dock_scale as f32).round() as i32;

                            let mut on_popup = false;
                            for dock in &state.docks {
                                if let Some(ref popup) = dock.window_list_popup {
                                    if event.surface == popup.surface {
                                        ptr_phys_x = ((event.position.0 + popup.position.0 as f64)
                                            * dock_scale)
                                            .round()
                                            as i32;
                                        ptr_phys_y = ((event.position.1 + popup.position.1 as f64)
                                            * dock_scale)
                                            .round()
                                            as i32;
                                        on_popup = true;
                                        break;
                                    }
                                }
                            }

                            if on_popup
                                || (ptr_phys_x >= menu_x
                                    && ptr_phys_x <= menu_x + menu_width
                                    && ptr_phys_y >= menu_y
                                    && ptr_phys_y <= menu_y + menu_height)
                            {
                                // The popup has a capture frame at the top; rows start below it.
                                // Derive frame height from the popup's total height minus the rows area,
                                // matching how window_list.rs and render/popup.rs calculate it.
                                // The popup geometry uses the first stream's aspect ratio, so we must
                                // use the same frame height — not the active stream's — to avoid
                                // rows_y mismatch when hovering over different rows.
                                let frame_phys_h = menu_height - rows_physical_height;
                                let rows_y = menu_y + frame_phys_h;
                                let rows_height = rows_physical_height;

                                // Only process clicks in the rows area, not the frame area
                                if ptr_phys_y >= rows_y && ptr_phys_y < rows_y + rows_height {
                                    let clicked_idx = row_index_at_scaled_y(
                                        ptr_phys_y - rows_y,
                                        dock_scale as f32,
                                        &popup_rows,
                                    );
                                    let mut should_close_window_list = true;

                                    if let Some(tab) =
                                        clicked_idx.and_then(|index| browser_tabs.get(index))
                                    {
                                        let close_btn_size = (state.config.popup_close_button_size
                                            as f32
                                            * dock_scale as f32)
                                            .round()
                                            as i32;
                                        let close_btn_right_padding =
                                            (state.config.popup_close_button_margin as f32
                                                * dock_scale as f32)
                                                .round()
                                                as i32;
                                        let close_box_x_start = menu_x + menu_width
                                            - close_btn_right_padding
                                            - close_btn_size;
                                        let is_on_close_box = ptr_phys_x >= close_box_x_start;

                                        match browser_tab_click_action(button, is_on_close_box) {
                                            Some(BrowserTabClickAction::Close)
                                                if send_browser_tab_command(
                                                    state,
                                                    tab,
                                                    BrowserTabCommand::CloseTab {
                                                        tab_id: tab.tab_id,
                                                    },
                                                ) =>
                                            {
                                                should_close_window_list = false;
                                            }
                                            Some(BrowserTabClickAction::Close) => {}
                                            Some(BrowserTabClickAction::Activate) => {
                                                send_browser_tab_command(
                                                    state,
                                                    tab,
                                                    BrowserTabCommand::ActivateTab {
                                                        tab_id: tab.tab_id,
                                                        window_id: tab.window_id,
                                                    },
                                                );
                                            }
                                            None => {}
                                        }
                                    } else if let Some(handle_id) =
                                        clicked_idx.and_then(|index| windows.get(index))
                                    {
                                        let close_btn_size = (state.config.popup_close_button_size
                                            as f32
                                            * dock_scale as f32)
                                            .round()
                                            as i32;
                                        let close_btn_right_padding =
                                            (state.config.popup_close_button_margin as f32
                                                * dock_scale as f32)
                                                .round()
                                                as i32;
                                        let close_box_x_start = menu_x + menu_width
                                            - close_btn_right_padding
                                            - close_btn_size;
                                        let is_on_close_box = ptr_phys_x >= close_box_x_start;

                                        match button {
                                            BTN_LEFT => {
                                                if is_on_close_box {
                                                    if let Some(win) =
                                                        state.window_handle(handle_id)
                                                    {
                                                        win.close();
                                                        // Keep the popup open after closing a window
                                                        should_close_window_list = false;
                                                    }
                                                } else if let Some(seat) = &state.wl_seat {
                                                    let win = state
                                                        .window_handles
                                                        .get(handle_id)
                                                        .cloned();
                                                    if let Some(win) = win {
                                                        win.activate(seat);
                                                    }
                                                }
                                            }
                                            BTN_MIDDLE => {
                                                if let Some(win) = state.window_handle(handle_id) {
                                                    win.close();
                                                    // Keep the popup open after closing a window
                                                    should_close_window_list = false;
                                                }
                                            }
                                            _ => {}
                                        }
                                    }

                                    if should_close_window_list {
                                        state.request_window_list_close();
                                    }

                                    layer_changed = true;
                                    continue;
                                } else {
                                    let frame_phys_h = frame_phys_h.max(0);
                                    let popup_local_x = (ptr_phys_x - menu_x) as f32;
                                    let popup_local_y = (ptr_phys_y - menu_y) as f32;
                                    let close_size = (state.config.popup_close_button_size as f32
                                        * dock_scale as f32)
                                        .round();
                                    let close_margin = (state.config.popup_close_button_margin
                                        as f32
                                        * dock_scale as f32)
                                        .round();
                                    let close_button =
                                        crate::app::window_list::preview_close_button_rect(
                                            menu_width as f32,
                                            frame_phys_h as f32,
                                            close_size,
                                            close_margin,
                                        );
                                    let action = preview_frame_click_action(
                                        button,
                                        popup_local_x,
                                        popup_local_y,
                                        frame_phys_h,
                                        close_button,
                                    );
                                    let mut should_close_window_list = true;
                                    if let (Some(action), Some(handle_id)) =
                                        (action, windows.first())
                                    {
                                        match action {
                                            PreviewFrameClickAction::Close => {
                                                if let Some(win) = state.window_handle(handle_id) {
                                                    win.close();
                                                    should_close_window_list = false;
                                                }
                                            }
                                            PreviewFrameClickAction::Focus => {
                                                if let Some(seat) = &state.wl_seat {
                                                    let win = state
                                                        .window_handles
                                                        .get(handle_id)
                                                        .cloned();
                                                    if let Some(win) = win {
                                                        win.activate(seat);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if should_close_window_list {
                                        state.request_window_list_close();
                                    }
                                    layer_changed = true;
                                    continue;
                                }
                            }
                        }
                    }
                }

                // 3. Catch-all popup release check to prevent fallback to dock
                let mut on_popup = false;
                for dock in &state.docks {
                    if let Some(ref popup) = dock.window_list_popup {
                        if event.surface == popup.surface {
                            on_popup = true;
                            break;
                        }
                    }
                    if let Some(ref popup) = dock.context_menu_popup {
                        if event.surface == popup.surface {
                            on_popup = true;
                            break;
                        }
                    }
                    if let Some(ref popup) = dock.audio_popup {
                        if event.surface == popup.surface {
                            on_popup = true;
                            break;
                        }
                    }
                    if let Some(ref popup) = dock.bluetooth_popup {
                        if event.surface == popup.surface {
                            on_popup = true;
                            break;
                        }
                    }
                    if let Some(ref popup) = dock.rclone_popup {
                        if event.surface == popup.surface {
                            on_popup = true;
                            break;
                        }
                    }
                    if let Some(ref popup) = dock.process_popup {
                        if event.surface == popup.surface {
                            on_popup = true;
                            break;
                        }
                    }
                    if let Some(ref popup) = dock.hover_popup {
                        if event.surface == popup.surface {
                            on_popup = true;
                            break;
                        }
                    }
                }

                if on_popup {
                    layer_changed = true;
                    continue;
                }

                // Allow drag release even if pointer left the dock surface during drag
                let should_handle_dock_release = (event_on_dock_surface || state.is_dragging)
                    && (button == BTN_LEFT || button == BTN_MIDDLE);
                if should_handle_dock_release {
                    layer_changed |= handle_dock_release(
                        state,
                        button,
                        ptr_log_x,
                        is_over_icons,
                        apps_in_dock,
                        running_by_app,
                        layout,
                        scale_factor,
                    );
                }
            }
            _ => {}
        }
    }

    if !state.menu_state.waiting_for_initial_release {
        state.menu_state.just_opened = false;
    }

    layer_changed
}

fn window_list_row_titles(
    state: &AppState,
    running_by_app: &HashMap<String, Vec<ObjectId>>,
    app_id: &str,
    output_id: &ObjectId,
) -> Vec<String> {
    window_list_row_details(state, running_by_app, app_id, output_id)
        .into_iter()
        .map(|(title, _)| title)
        .collect()
}

fn window_list_row_details(
    state: &AppState,
    running_by_app: &HashMap<String, Vec<ObjectId>>,
    app_id: &str,
    output_id: &ObjectId,
) -> Vec<(String, Option<u32>)> {
    let browser_tabs =
        crate::app::window_list::browser_tabs_for_app(state.browser_tabs_bridge.as_ref(), app_id);
    if !browser_tabs.is_empty() {
        return browser_tabs
            .iter()
            .map(|tab| {
                (
                    crate::app::window_list::browser_tab_row_title(&tab.title, tab.active),
                    None,
                )
            })
            .collect();
    }
    let mut details: Vec<(String, Option<u32>)> = running_by_app
        .get(app_id)
        .into_iter()
        .flatten()
        .filter_map(|id| state.windows.get(&WindowId(id.clone())))
        .filter(|window| {
            window.output_ids.is_empty()
                || window
                    .output_ids
                    .iter()
                    .any(|output| &output.0 == output_id)
        })
        .map(|window| {
            (
                window.title.clone(),
                window.process_id.map(|process_id| process_id.0),
            )
        })
        .collect();
    details.sort_by(|(left, _), (right, _)| left.cmp(right));
    if details.is_empty() {
        details.push((fallback_window_list_row_title(app_id), None));
    }
    details
}

fn fallback_window_list_row_title(app_id: &str) -> String {
    app_id
        .split('-')
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => first.to_uppercase().to_string() + chars.as_str(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn send_browser_tab_command(
    state: &mut AppState,
    tab: &BrowserTab,
    command: BrowserTabCommand,
) -> bool {
    state.send_browser_tab_command(tab, command)
}

fn pointer_in_surface_space(state: &AppState, surface_width: f32) -> (f64, f64) {
    let (x, y) = crate::app::dock_layout::pointer_to_surface(
        state.interaction.pointer_position.x as f32,
        state.interaction.pointer_position.y as f32,
        surface_width,
        &state.config.anchor,
    );
    (x as f64, y as f64)
}

fn pointer_in_surface_space_for_event(state: &AppState, event: &PointerEvent) -> (f64, f64) {
    let surface_width = state
        .docks
        .iter()
        .find(|dock| dock.surface.wl_surface() == &event.surface)
        .map_or_else(
            || {
                state
                    .docks
                    .first()
                    .map_or(state.width as f32, |dock| dock.width as f32)
            },
            |dock| dock.width as f32,
        );
    pointer_in_surface_space(state, surface_width)
}

#[cfg(test)]
mod preview_frame_click_tests {
    use super::{
        browser_tab_click_action, preview_frame_click_action, BrowserTabClickAction,
        PreviewFrameClickAction, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT,
    };

    #[test]
    fn preview_click_focuses_frame_and_top_right_control_closes_it() {
        let close_button = Some(wgpu_api::Rect::new(296.0, 8.0, 16.0, 16.0));

        assert_eq!(
            preview_frame_click_action(BTN_LEFT, 100.0, 80.0, 180, close_button),
            Some(PreviewFrameClickAction::Focus)
        );
        assert_eq!(
            preview_frame_click_action(BTN_LEFT, 300.0, 12.0, 180, close_button),
            Some(PreviewFrameClickAction::Close)
        );
        assert_eq!(
            preview_frame_click_action(BTN_LEFT, 300.0, 12.0, 0, close_button),
            None
        );
        assert_eq!(
            preview_frame_click_action(BTN_MIDDLE, 100.0, 80.0, 180, close_button),
            None
        );
    }

    #[test]
    fn browser_tab_row_routes_activation_and_close_buttons() {
        assert_eq!(
            browser_tab_click_action(BTN_LEFT, false),
            Some(BrowserTabClickAction::Activate)
        );
        assert_eq!(
            browser_tab_click_action(BTN_LEFT, true),
            Some(BrowserTabClickAction::Close)
        );
        assert_eq!(
            browser_tab_click_action(BTN_MIDDLE, false),
            Some(BrowserTabClickAction::Close)
        );
        assert_eq!(browser_tab_click_action(BTN_RIGHT, true), None);
    }
}
