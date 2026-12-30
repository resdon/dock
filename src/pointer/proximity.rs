//! Pointer proximity detection.
//!
//! Determines whether the pointer is near the dock edge for auto-show.

use crate::geometry::popup::{PopupGeometry, PopupPlacement, PopupType};
use crate::handlers::dock::get_windows_for_app;
use crate::AppState;

use super::coordinates;

use std::collections::HashMap;
use wayland_client::backend::ObjectId;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HoverResult {
    pub visible: bool,
    pub app_id: Option<String>,
    pub pointer_on_window_list: bool,
}

pub fn update_hover(
    state: &AppState,
    apps_in_dock: &[String],
    running_by_app: &HashMap<String, Vec<ObjectId>>,
    scale_factor: f32,
    layout: (i32, i32, i32, i32),
) -> HoverResult {
    let (dock_height, _, spacing, _) = layout;

    // 1. Check if pointer is directly over an app icon in the dock
    if let Some(app_id) = pointer_on_icon(state, apps_in_dock, layout) {
        return HoverResult {
            visible: true,
            app_id: Some(app_id),
            pointer_on_window_list: false,
        };
    }

    // 2. Check if pointer is over an active window list popup
    if let Some(ref target_app) = state.window_list_state.target_app_id {
        let windows = get_windows_for_app(target_app, running_by_app);

        if state.window_list_state.is_open
            && pointer_on_popup(
                state,
                PopupType::WindowList,
                target_app,
                windows.len(),
                apps_in_dock,
                scale_factor,
                layout,
            )
        {
            return HoverResult {
                visible: true,
                app_id: Some(target_app.clone()),
                pointer_on_window_list: true,
            };
        }

        // 3. Check if pointer is within the leeway corridor between icon and window list
        if pointer_between_icon_and_window(
            state,
            target_app,
            apps_in_dock,
            running_by_app,
            scale_factor,
            dock_height,
            spacing,
        ) {
            return HoverResult {
                visible: true,
                app_id: Some(target_app.clone()),
                pointer_on_window_list: false,
            };
        }
    }

    HoverResult::default()
}

/// Generic hit-testing routine for all popup surface bounds.
pub fn pointer_on_popup(
    state: &AppState,
    popup_type: PopupType,
    target_app: &str,
    _item_count: usize,
    _apps_in_dock: &[String],
    _scale_factor: f32,
    _layout: (i32, i32, i32, i32),
) -> bool {
    let px = state.interaction.pointer_position.x;
    let py = state.interaction.pointer_position.y;

    for dock in &state.docks {
        let popup = match popup_type {
            PopupType::ContextMenu => dock.context_menu_popup.as_ref(),
            PopupType::WindowList => dock.window_list_popup.as_ref(),
            PopupType::Custom { .. } => None,
        };

        let Some(popup) = popup else {
            continue;
        };

        if !target_app.is_empty()
            && popup
                .current_app_id
                .as_deref()
                .is_some_and(|id| id != target_app)
        {
            continue;
        }

        let (x, y) = (popup.position.0 as f64, popup.position.1 as f64);
        let w = popup.width as f64;
        let h = popup.height as f64;

        let (pointer_x, pointer_y) = if crate::app::dock_layout::is_vertical(&state.config.anchor) {
            crate::app::dock_layout::vertical_point(px as f32, py as f32, dock.width as f32)
        } else {
            (px as f32, py as f32)
        };
        if pointer_x as f64 >= x
            && (pointer_x as f64) < x + w
            && pointer_y as f64 >= y
            && (pointer_y as f64) < y + h
        {
            return true;
        }
    }

    false
}

pub fn pointer_between_icon_and_window(
    state: &AppState,
    app_id: &str,
    apps_in_dock: &[String],
    running_by_app: &HashMap<String, Vec<ObjectId>>,
    scale_factor: f32,
    dock_height: i32,
    _spacing: i32,
) -> bool {
    let windows = get_windows_for_app(app_id, running_by_app);
    if windows.is_empty() || !state.window_list_state.is_open {
        return false;
    }

    let dock = match state.docks.first() {
        Some(dock) => dock,
        None => return false,
    };
    let dock_scale = dock.scale_factor as f32;
    let vertical = crate::app::dock_layout::is_vertical(&state.config.anchor);
    let phys_width = (dock.width as f64 * dock.scale_factor).round() as i32;
    let phys_height = (dock.height as f64 * dock.scale_factor).round() as i32;

    let anchor_axis = coordinates::calculate_popup_anchor(
        state,
        app_id,
        apps_in_dock,
        if vertical { phys_height } else { phys_width },
        dock_scale as f64,
        (dock_height, 48, 8, 0),
    );
    let (anchor_x, anchor_y) = if vertical {
        (0, anchor_axis)
    } else {
        (anchor_axis, 0)
    };
    let geom = PopupGeometry::compute_bounds_for_anchor(
        PopupType::WindowList,
        PopupPlacement {
            anchor_x,
            anchor_y,
            dock_width: phys_width,
            dock_height: phys_height,
            item_count: windows.len() as i32,
            scale_factor: dock_scale,
            anchor: state.config.anchor.clone(),
        },
    );

    let (pointer_x, pointer_y) = if vertical {
        crate::app::dock_layout::vertical_point(
            state.interaction.pointer_position.x as f32,
            state.interaction.pointer_position.y as f32,
            dock.width as f32,
        )
    } else {
        (
            state.interaction.pointer_position.x as f32,
            state.interaction.pointer_position.y as f32,
        )
    };
    let px = (pointer_x as f64 * dock_scale as f64).round() as i32;
    let py = (pointer_y as f64 * dock_scale as f64).round() as i32;
    let padding = (12.0 * dock_scale as f64).round() as i32;
    let thickness = (6.0 * dock_scale as f64).round() as i32;
    let (in_corridor, along_min, along_max, pointer_along) = if vertical {
        let cross_gap = match state.config.anchor {
            crate::config::DockAnchor::Left => {
                px >= phys_width - thickness && px <= geom.x + thickness
            }
            crate::config::DockAnchor::Right => {
                px >= geom.x + geom.phys_width - thickness && px <= thickness
            }
            _ => false,
        };
        (
            cross_gap,
            geom.y - padding,
            geom.y + geom.phys_height + padding,
            py,
        )
    } else {
        let cross_gap = match state.config.anchor {
            crate::config::DockAnchor::Bottom => {
                py >= geom.y + geom.phys_height - thickness && py <= phys_height + thickness
            }
            crate::config::DockAnchor::Top => {
                py >= phys_height - thickness && py <= geom.y + thickness
            }
            _ => false,
        };
        (
            cross_gap,
            geom.x.min(anchor_x - padding),
            (geom.x + geom.phys_width).max(anchor_x + padding),
            px,
        )
    };

    let _ = scale_factor;
    in_corridor && pointer_along >= along_min && pointer_along <= along_max
}

pub fn pointer_on_icon(
    state: &AppState,
    _apps_in_dock: &[String],
    _layout: (i32, i32, i32, i32),
) -> Option<String> {
    // Keep icon hit-testing in one coordinate space and one implementation.
    // get_app_id_at_location() is also used by DnD, so clicks/hover/scroll/drop
    // cannot drift apart when the monitor uses fractional scaling.
    let pointer = state.interaction.pointer_position;
    state.get_app_id_at_location(pointer.x, pointer.y)
}
