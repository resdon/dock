//! Background-application icon grid beside the keyboard-layout block.
//!
//! Shows process-discovered background clients in an expandable grid. Horizontal
//! docks use two rows; vertical docks distribute expanded slots toward the
//! output bottom. StatusNotifier icons are intentionally not shown, and the
//! optional dashed outline is hidden by default.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind};
use smithay_client_toolkit::{compositor::CompositorState, shell::WaylandSurface};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Proxy, QueueHandle};

use crate::config::{DockAnchor, DockConfig};
use crate::models::{BackgroundApp, TrayIcon};
use crate::state::AppState;
use crate::types::{
    DockInstance, RunningAppGridPress, RunningAppsBlockSurface, RUNNING_APP_GRID_CAPACITY,
};

use super::draw::RenderResources;

/// Logical-pixel width of the collapsed running-app block.
pub const BLOCK_WIDTH: u32 = 64;
/// Logical-pixel width of the backing surface and expanded block.
pub const SURFACE_WIDTH: u32 = 120;
/// Logical-pixel height of the two-row running-app block.
pub const BLOCK_HEIGHT: u32 = 64;
const COLLAPSED_COLUMNS: usize = 2;
const EXPANDED_COLUMNS: usize = 4;
const GRID_ROWS: usize = 2;
const GRID_CAPACITY: usize = RUNNING_APP_GRID_CAPACITY;
const COLLAPSED_APP_CAPACITY: usize = 3;
const ICON_SIZE: f32 = 20.0;
const GRID_PADDING: f32 = 4.0;
const GRID_CELL_SIZE: f64 = 28.0;
const DRAG_THRESHOLD_SQUARED: f64 = 36.0;
const GRID_DEBUG_NO_ITEMS: u8 = 1;
const GRID_DEBUG_HIDDEN: u8 = 2;
const GRID_DEBUG_NO_RENDERER: u8 = 3;
const GRID_DEBUG_NO_ADAPTER: u8 = 4;
const GRID_DEBUG_TEXTURE_ACQUIRE_FAILED: u8 = 5;
const GRID_DEBUG_RENDER_FAILED: u8 = 6;
const GRID_DEBUG_EXPORT_FAILED: u8 = 7;
const GRID_DEBUG_MAPPED: u8 = 8;
static GRID_DEBUG_ENABLED: OnceLock<bool> = OnceLock::new();
static LAST_GRID_DEBUG_STATE: AtomicU8 = AtomicU8::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GridDisplayState {
    Hidden,
    Empty,
    Populated,
}

fn grid_display_state(item_count: usize, alpha: f32) -> GridDisplayState {
    if alpha <= 0.0 {
        GridDisplayState::Hidden
    } else if item_count == 0 {
        GridDisplayState::Empty
    } else {
        GridDisplayState::Populated
    }
}

fn debug_grid_state(state: u8, message: impl FnOnce() -> String) {
    if !*GRID_DEBUG_ENABLED.get_or_init(|| std::env::var_os("DOCK_TRAY_DEBUG").is_some()) {
        return;
    }
    if LAST_GRID_DEBUG_STATE.swap(state, Ordering::Relaxed) != state {
        eprintln!("[TRAY-DEBUG] grid {}", message());
    }
}

fn background_grid_item_keys(
    background_apps: &[BackgroundApp],
) -> impl Iterator<Item = &str> + Clone {
    background_apps.iter().map(|app| app.key.as_str())
}

fn grid_item_icon<'a>(
    item_key: &str,
    background_apps: &'a [BackgroundApp],
) -> Option<&'a TrayIcon> {
    background_apps
        .iter()
        .find(|app| app.key == item_key)
        .and_then(|app| app.icon.as_ref())
}

fn reconcile_grid_slots<'a>(
    slots: &mut [Option<String>; GRID_CAPACITY],
    app_keys: impl Iterator<Item = &'a str> + Clone,
) -> bool {
    let mut changed = false;
    for slot in slots.iter_mut() {
        if slot
            .as_deref()
            .is_some_and(|key| !app_keys.clone().any(|app_key| app_key == key))
        {
            *slot = None;
            changed = true;
        }
    }

    for app_key in app_keys {
        if slots.iter().flatten().any(|existing| existing == app_key) {
            continue;
        }
        if let Some(empty_slot) = slots.iter_mut().find(|slot| slot.is_none()) {
            *empty_slot = Some(app_key.to_owned());
            changed = true;
        } else {
            break;
        }
    }
    changed
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GridTarget {
    Expand,
    App(usize),
}

fn grid_columns(expanded: bool) -> usize {
    if expanded {
        EXPANDED_COLUMNS
    } else {
        COLLAPSED_COLUMNS
    }
}

fn grid_columns_for_anchor(expanded: bool, anchor: &DockAnchor) -> usize {
    if expanded && crate::app::dock_layout::is_vertical(anchor) {
        COLLAPSED_COLUMNS
    } else {
        grid_columns(expanded)
    }
}

fn grid_content_offset(expanded: bool) -> f64 {
    if expanded {
        0.0
    } else {
        (SURFACE_WIDTH - BLOCK_WIDTH) as f64
    }
}

fn grid_content_offset_for_anchor(expanded: bool, anchor: &DockAnchor) -> f64 {
    match anchor {
        DockAnchor::Left => 0.0,
        DockAnchor::Right if crate::app::dock_layout::is_vertical(anchor) => {
            (SURFACE_WIDTH - BLOCK_WIDTH) as f64
        }
        DockAnchor::Right | DockAnchor::Top | DockAnchor::Bottom => grid_content_offset(expanded),
    }
}

fn app_slot_cell(slot: usize, expanded: bool) -> Option<(usize, usize)> {
    if !expanded {
        if slot >= COLLAPSED_APP_CAPACITY {
            return None;
        }
        return match slot {
            0 => Some((0, 1)),
            1 => Some((0, 0)),
            2 => Some((1, 0)),
            _ => None,
        };
    }

    match slot {
        0 => Some((0, 3)),
        1 => Some((0, 2)),
        2 => Some((1, 2)),
        3 => Some((0, 1)),
        4 => Some((0, 0)),
        5 => Some((1, 1)),
        6 => Some((1, 0)),
        _ => None,
    }
}

fn app_slot_cell_for_anchor(
    slot: usize,
    expanded: bool,
    anchor: &DockAnchor,
) -> Option<(usize, usize)> {
    if expanded && crate::app::dock_layout::is_vertical(anchor) {
        if slot >= GRID_CAPACITY {
            return None;
        }
        if slot < COLLAPSED_APP_CAPACITY {
            return app_slot_cell(slot, false);
        }
        let additional_slot = slot - COLLAPSED_APP_CAPACITY;
        return Some(if additional_slot == 0 {
            (1, 1)
        } else {
            let remaining_slot = additional_slot - 1;
            (
                2 + remaining_slot / COLLAPSED_COLUMNS,
                remaining_slot % COLLAPSED_COLUMNS,
            )
        });
    }
    app_slot_cell(slot, expanded)
}

fn grid_row_count(expanded: bool, anchor: &DockAnchor) -> usize {
    if expanded && crate::app::dock_layout::is_vertical(anchor) {
        GRID_CAPACITY.div_ceil(COLLAPSED_COLUMNS) + 1
    } else {
        GRID_ROWS
    }
}

fn grid_row_y(row: usize, expanded: bool, anchor: &DockAnchor, surface_height: u32) -> f32 {
    if expanded && crate::app::dock_layout::is_vertical(anchor) {
        let last_row = grid_row_count(expanded, anchor) - 1;
        let last_y =
            (surface_height as f32 - GRID_PADDING - GRID_CELL_SIZE as f32).max(GRID_PADDING);
        if row < GRID_ROWS {
            GRID_PADDING + row as f32 * GRID_CELL_SIZE as f32
        } else {
            let first_expanded_row_y =
                (GRID_PADDING + GRID_ROWS as f32 * GRID_CELL_SIZE as f32).min(last_y);
            let expanded_rows = last_row.saturating_sub(GRID_ROWS);
            if expanded_rows == 0 {
                first_expanded_row_y
            } else {
                first_expanded_row_y
                    + (row - GRID_ROWS) as f32 * (last_y - first_expanded_row_y)
                        / expanded_rows as f32
            }
        }
    } else {
        GRID_PADDING + row as f32 * GRID_CELL_SIZE as f32
    }
}

#[cfg(test)]
fn grid_target_at(x: f64, y: f64, expanded: bool) -> Option<GridTarget> {
    grid_target_at_for_anchor(x, y, expanded, &DockAnchor::Bottom, BLOCK_HEIGHT)
}

fn grid_target_at_for_anchor(
    x: f64,
    y: f64,
    expanded: bool,
    anchor: &DockAnchor,
    surface_height: u32,
) -> Option<GridTarget> {
    let columns = grid_columns_for_anchor(expanded, anchor);
    let x = x - grid_content_offset_for_anchor(expanded, anchor) - GRID_PADDING as f64;
    let y = y - GRID_PADDING as f64;
    let rows = grid_row_count(expanded, anchor);
    if x < 0.0
        || y < 0.0
        || x >= columns as f64 * GRID_CELL_SIZE
        || y >= surface_height as f64 - GRID_PADDING as f64
    {
        return None;
    }
    let column = (x / GRID_CELL_SIZE) as usize;
    let row = if expanded && crate::app::dock_layout::is_vertical(anchor) {
        let pointer_y = y + GRID_PADDING as f64;
        (0..rows)
            .min_by(|left, right| {
                let left_distance = (pointer_y
                    - grid_row_y(*left, expanded, anchor, surface_height) as f64
                    - GRID_CELL_SIZE / 2.0)
                    .abs();
                let right_distance = (pointer_y
                    - grid_row_y(*right, expanded, anchor, surface_height) as f64
                    - GRID_CELL_SIZE / 2.0)
                    .abs();
                left_distance
                    .partial_cmp(&right_distance)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap_or(0)
    } else {
        (y / GRID_CELL_SIZE) as usize
    };
    if row + 1 == rows && column + 1 == columns {
        return Some(GridTarget::Expand);
    }
    (0..GRID_CAPACITY)
        .find(|slot| app_slot_cell_for_anchor(*slot, expanded, anchor) == Some((row, column)))
        .map(GridTarget::App)
}

#[cfg(test)]
fn app_slot_position(slot: usize, expanded: bool) -> Option<(f32, f32)> {
    app_slot_position_for_anchor(slot, expanded, &DockAnchor::Bottom, BLOCK_HEIGHT)
}

fn app_slot_position_for_anchor(
    slot: usize,
    expanded: bool,
    anchor: &DockAnchor,
    surface_height: u32,
) -> Option<(f32, f32)> {
    let (row, column) = app_slot_cell_for_anchor(slot, expanded, anchor)?;
    Some((
        grid_content_offset_for_anchor(expanded, anchor) as f32
            + GRID_PADDING
            + column as f32 * GRID_CELL_SIZE as f32,
        grid_row_y(row, expanded, anchor, surface_height),
    ))
}

#[cfg(test)]
fn app_icon_position(slot: usize, expanded: bool) -> Option<(f32, f32)> {
    app_icon_position_for_anchor(slot, expanded, &DockAnchor::Bottom, BLOCK_HEIGHT)
}

fn app_icon_position_for_anchor(
    slot: usize,
    expanded: bool,
    anchor: &DockAnchor,
    surface_height: u32,
) -> Option<(f32, f32)> {
    let (x, y) = app_slot_position_for_anchor(slot, expanded, anchor, surface_height)?;
    let inset = (GRID_CELL_SIZE as f32 - ICON_SIZE) / 2.0;
    Some((x + inset, y + inset))
}

#[cfg(test)]
fn expand_control_position(expanded: bool) -> (f32, f32) {
    expand_control_position_for_anchor(expanded, &DockAnchor::Bottom, BLOCK_HEIGHT)
}

fn expand_control_position_for_anchor(
    expanded: bool,
    anchor: &DockAnchor,
    surface_height: u32,
) -> (f32, f32) {
    let columns = grid_columns_for_anchor(expanded, anchor);
    let rows = grid_row_count(expanded, anchor);
    let column = columns - 1;
    (
        grid_content_offset_for_anchor(expanded, anchor) as f32
            + GRID_PADDING
            + column as f32 * GRID_CELL_SIZE as f32,
        grid_row_y(rows - 1, expanded, anchor, surface_height),
    )
}

fn expand_toggle_label_for_anchor(expanded: bool, anchor: &DockAnchor) -> &'static str {
    if crate::app::dock_layout::is_vertical(anchor) {
        if expanded {
            "^"
        } else {
            "v"
        }
    } else {
        expand_toggle_label(expanded)
    }
}

fn expand_toggle_label(expanded: bool) -> &'static str {
    if expanded {
        ">"
    } else {
        "<"
    }
}

fn move_grid_item(
    slots: &mut [Option<String>; GRID_CAPACITY],
    source_slot: usize,
    target_slot: usize,
) -> bool {
    if source_slot >= GRID_CAPACITY || target_slot >= GRID_CAPACITY || source_slot == target_slot {
        return false;
    }
    slots.swap(source_slot, target_slot);
    true
}

fn grid_surface_origin(
    dock_width: i32,
    dock_height: i32,
    output_size: (i32, i32),
    config: &DockConfig,
) -> (i32, i32) {
    let output_width = output_size.0;
    let grid_width = SURFACE_WIDTH as i32;
    let grid_height = BLOCK_HEIGHT as i32;
    let gap = config.running_apps_block_gap_from_dock as i32;
    let dock_left = output_width / 2 - dock_width / 2;
    let dock_y = dock_surface_origin(dock_width, dock_height, output_size, config).1;
    let grid_y = if crate::app::dock_layout::is_vertical(&config.anchor) {
        dock_y + dock_height + gap + config.dashed_block_height as i32 + gap
    } else {
        let tray_bottom = dock_y + crate::app::side_bars::tray_bottom_in_dock(dock_height);
        tray_bottom - grid_height
    };

    match config.anchor {
        crate::config::DockAnchor::Bottom => (
            (dock_left - gap * 2 - config.dashed_block_width as i32 - grid_width).max(0),
            grid_y,
        ),
        crate::config::DockAnchor::Top => (
            (dock_left - gap * 2 - config.dashed_block_width as i32 - grid_width).max(0),
            grid_y,
        ),
        crate::config::DockAnchor::Left => (config.margin, grid_y),
        crate::config::DockAnchor::Right => (output_width - config.margin - grid_width, grid_y),
    }
}

pub(crate) fn vertical_grid_surface_height(
    dock_width: i32,
    dock_height: i32,
    output_size: (i32, i32),
    config: &DockConfig,
) -> u32 {
    let (_, top) = grid_surface_origin(dock_width, dock_height, output_size, config);
    (output_size.1 - top).max(BLOCK_HEIGHT as i32) as u32
}

pub(crate) fn grid_surface_margins(
    dock_width: i32,
    dock_height: i32,
    output_size: (i32, i32),
    config: &DockConfig,
) -> (i32, i32, i32, i32) {
    let (x, y) = grid_surface_origin(dock_width, dock_height, output_size, config);
    let bottom = (output_size.1 - y - BLOCK_HEIGHT as i32).max(0);

    match config.anchor {
        crate::config::DockAnchor::Bottom => (0, 0, bottom, x.max(0)),
        crate::config::DockAnchor::Top => (y.max(0), 0, 0, x.max(0)),
        crate::config::DockAnchor::Left => (y.max(0), 0, 0, config.margin),
        crate::config::DockAnchor::Right => (y.max(0), config.margin, 0, 0),
    }
}

fn dock_surface_origin(
    dock_width: i32,
    dock_height: i32,
    output_size: (i32, i32),
    config: &DockConfig,
) -> (i32, i32) {
    match config.anchor {
        crate::config::DockAnchor::Bottom => (
            output_size.0 / 2 - dock_width / 2,
            output_size.1 - config.margin - dock_height,
        ),
        crate::config::DockAnchor::Top => (output_size.0 / 2 - dock_width / 2, config.margin),
        crate::config::DockAnchor::Left => (config.margin, output_size.1 / 2 - dock_height / 2),
        crate::config::DockAnchor::Right => (
            output_size.0 - config.margin - dock_width,
            output_size.1 / 2 - dock_height / 2,
        ),
    }
}

fn context_menu_anchor(
    state: &AppState,
    dock_index: usize,
    local_x: f64,
    local_y: f64,
) -> (i32, i32) {
    let dock = &state.docks[dock_index];
    let output_size = state
        .output_state
        .info(&dock.output)
        .and_then(|info| info.logical_size)
        .unwrap_or((1920, 1080));
    let output_size = (output_size.0, output_size.1);
    let (grid_x, grid_y) = grid_surface_origin(
        dock.width as i32,
        dock.height as i32,
        output_size,
        &state.config,
    );
    let (dock_x, dock_y) = dock_surface_origin(
        dock.width as i32,
        dock.height as i32,
        output_size,
        &state.config,
    );
    (
        grid_x + local_x.round() as i32 - dock_x,
        grid_y + local_y.round() as i32 - dock_y,
    )
}

/// Returns whether a pointer event belongs to one of the separate app-grid surfaces.
pub fn is_running_apps_block_surface(state: &AppState, surface: &WlSurface) -> bool {
    state.docks.iter().any(|dock| {
        dock.running_apps_block_surface
            .as_ref()
            .is_some_and(|block| block.surface.wl_surface() == surface)
    })
}

/// Restricts pointer input to the currently visible part of the expandable grid.
pub fn configure_grid_input_region(
    surface: &WlSurface,
    compositor_state: &CompositorState,
    qh: &QueueHandle<AppState>,
    expanded: bool,
    anchor: &DockAnchor,
    surface_height: u32,
) {
    let region = compositor_state.wl_compositor().create_region(qh, ());
    let vertical = crate::app::dock_layout::is_vertical(anchor);
    let (x, width) = if expanded && !vertical {
        (0, SURFACE_WIDTH as i32)
    } else {
        (
            grid_content_offset_for_anchor(expanded, anchor) as i32,
            BLOCK_WIDTH as i32,
        )
    };
    let height = if expanded && vertical {
        surface_height as i32
    } else {
        BLOCK_HEIGHT as i32
    };
    region.add(x, 0, width, height);
    surface.set_input_region(Some(&region));
    region.destroy();
}

fn update_grid_input_region(state: &AppState, dock_index: usize, expanded: bool) {
    let Some(block) = state.docks[dock_index].running_apps_block_surface.as_ref() else {
        return;
    };
    let surface = block.surface.wl_surface().clone();
    configure_grid_input_region(
        &surface,
        &state.compositor_state,
        &state.qh,
        expanded,
        &state.config.anchor,
        block.height,
    );
    surface.commit();
}

fn activate_grid_item(state: &mut AppState, item_key: &str) {
    let Some(app_id) = state
        .background_apps
        .iter()
        .find(|app| app.key == item_key)
        .map(|app| app.app_id.clone())
    else {
        return;
    };
    state.close_context_menu_now();
    state.close_window_list_now();
    state.launch_application(&app_id, &[]);
    state.needs_redraw = true;
}

fn open_grid_context_menu(state: &mut AppState, item_key: &str, x: i32, y: i32) -> bool {
    let Some(app_id) = state
        .background_apps
        .iter()
        .find(|app| app.key == item_key)
        .map(|app| app.app_id.clone())
    else {
        return false;
    };
    let running_by_app = state.take_running_by_app_cache();
    let opened = crate::handlers::popup::open_context_menu_for_app(
        state,
        &app_id,
        Some((x, y)),
        &running_by_app,
    );
    state.put_running_by_app_back(running_by_app);
    opened
}

/// Route pointer events delivered to a background tray-app grid surface.
pub fn handle_pointer_events(state: &mut AppState, events: &[PointerEvent]) -> bool {
    const BTN_LEFT: u32 = 272;
    const BTN_RIGHT: u32 = 273;
    let mut changed = false;

    if state.dock_manually_hidden {
        return false;
    }

    for event in events {
        let Some(dock_index) = state.docks.iter().position(|dock| {
            dock.running_apps_block_surface
                .as_ref()
                .is_some_and(|block| block.surface.wl_surface() == &event.surface)
        }) else {
            continue;
        };
        let x = event.position.0;
        let y = event.position.1;
        let expanded = state.docks[dock_index]
            .running_apps_block_surface
            .as_ref()
            .is_some_and(|block| block.expanded);
        let surface_height = state.docks[dock_index]
            .running_apps_block_surface
            .as_ref()
            .map_or(BLOCK_HEIGHT, |block| block.height);
        let target_at_pointer =
            grid_target_at_for_anchor(x, y, expanded, &state.config.anchor, surface_height);
        let slot_at_pointer = match target_at_pointer {
            Some(GridTarget::App(slot)) => Some(slot),
            _ => None,
        };
        let (dock_x, dock_y) = context_menu_anchor(state, dock_index, x, y);
        state.interaction.pointer_position.x = dock_x as f64;
        state.interaction.pointer_position.y = dock_y as f64;

        if let Some(block) = state.docks[dock_index].running_apps_block_surface.as_mut() {
            reconcile_grid_slots(
                &mut block.item_slots,
                background_grid_item_keys(&state.background_apps),
            );
        }

        match event.kind {
            PointerEventKind::Leave { .. } => {
                if let Some(block) = state.docks[dock_index].running_apps_block_surface.as_mut() {
                    if block.expand_pressed {
                        block.expand_pressed = false;
                        changed = true;
                    }
                }
            }
            PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                let Some(block) = state.docks[dock_index].running_apps_block_surface.as_mut()
                else {
                    continue;
                };
                if target_at_pointer == Some(GridTarget::Expand) {
                    block.expand_pressed = true;
                    continue;
                }
                let Some(slot) = slot_at_pointer else {
                    continue;
                };
                let Some(item_key) = block.item_slots[slot].clone() else {
                    continue;
                };
                block.pressed_icon = Some(RunningAppGridPress {
                    item_key,
                    source_slot: slot,
                    start_x: x,
                    start_y: y,
                    dragging: false,
                    target_slot: Some(slot),
                });
            }
            PointerEventKind::Press { button, .. } if button == BTN_RIGHT => {
                let Some(slot) = slot_at_pointer else {
                    continue;
                };
                let item_key = state.docks[dock_index]
                    .running_apps_block_surface
                    .as_ref()
                    .and_then(|block| block.item_slots[slot].clone());
                if let Some(item_key) = item_key {
                    let anchor = context_menu_anchor(state, dock_index, x, y);
                    changed |= open_grid_context_menu(state, &item_key, anchor.0, anchor.1);
                }
            }
            PointerEventKind::Motion { .. } => {
                let Some(block) = state.docks[dock_index].running_apps_block_surface.as_mut()
                else {
                    continue;
                };
                let Some(press) = block.pressed_icon.as_mut() else {
                    continue;
                };
                let dx = x - press.start_x;
                let dy = y - press.start_y;
                let was_dragging = press.dragging;
                let old_target = press.target_slot;
                if !press.dragging && dx * dx + dy * dy > DRAG_THRESHOLD_SQUARED {
                    press.dragging = true;
                }
                if press.dragging {
                    press.target_slot = slot_at_pointer;
                }
                if was_dragging != press.dragging || old_target != press.target_slot {
                    state.needs_redraw = true;
                    changed = true;
                }
            }
            PointerEventKind::Release { button, .. } if button == BTN_LEFT => {
                let arrow_was_pressed = state.docks[dock_index]
                    .running_apps_block_surface
                    .as_mut()
                    .is_some_and(|block| std::mem::replace(&mut block.expand_pressed, false));
                if arrow_was_pressed {
                    if target_at_pointer == Some(GridTarget::Expand) {
                        let expanded = !expanded;
                        if let Some(block) =
                            state.docks[dock_index].running_apps_block_surface.as_mut()
                        {
                            block.expanded = expanded;
                        }
                        update_grid_input_region(state, dock_index, expanded);
                        state.needs_redraw = true;
                        changed = true;
                    }
                    continue;
                }
                let press = state.docks[dock_index]
                    .running_apps_block_surface
                    .as_mut()
                    .and_then(|block| block.pressed_icon.take());
                if let Some(press) = press {
                    let dx = x - press.start_x;
                    let dy = y - press.start_y;
                    if press.dragging || dx * dx + dy * dy > DRAG_THRESHOLD_SQUARED {
                        if let Some(target) = slot_at_pointer {
                            if let Some(block) =
                                state.docks[dock_index].running_apps_block_surface.as_mut()
                            {
                                changed |= move_grid_item(
                                    &mut block.item_slots,
                                    press.source_slot,
                                    target,
                                );
                            }
                        }
                        if changed {
                            state.needs_redraw = true;
                        }
                    } else if slot_at_pointer == Some(press.source_slot) {
                        activate_grid_item(state, &press.item_key);
                        changed = true;
                    }
                }
            }
            PointerEventKind::Release { button, .. }
                if button == BTN_RIGHT
                    && state.menu_state.waiting_for_initial_release
                    && state.menu_state.opened_by_button == Some(BTN_RIGHT) =>
            {
                state.menu_state.waiting_for_initial_release = false;
                state.menu_state.just_opened = false;
                changed = true;
            }
            _ => {}
        }
    }

    changed
}

struct GridBorderGeometry {
    origin_x: f32,
    width: f32,
    height: f32,
}

struct DashedBorderStyle {
    thickness: f32,
    dash_length: f32,
    dash_gap: f32,
}

fn append_dashed_border(
    commands: &mut Vec<wgpu_api::DrawCommand>,
    geometry: GridBorderGeometry,
    style: DashedBorderStyle,
    color: wgpu_api::Color,
) {
    let GridBorderGeometry {
        origin_x,
        width,
        height,
    } = geometry;
    let DashedBorderStyle {
        thickness,
        dash_length,
        dash_gap,
    } = style;
    let thickness = thickness.max(1.0);
    let dash_length = dash_length.max(1.0);
    let stride = dash_length + dash_gap.max(1.0);
    let mut offset = 0.0;
    while offset < width {
        let length = dash_length.min(width - offset);
        for y in [0.0, height - thickness] {
            commands.push(wgpu_api::DrawCommand::Rectangle {
                rect: wgpu_api::Rect::new(origin_x + offset, y, length, thickness),
                color,
                radius: 0.0,
                stroke: None,
                stroke_width: 0.0,
            });
        }
        offset += stride;
    }

    let mut offset = 0.0;
    while offset < height {
        let length = dash_length.min(height - offset);
        for x in [origin_x, origin_x + width - thickness] {
            commands.push(wgpu_api::DrawCommand::Rectangle {
                rect: wgpu_api::Rect::new(x, offset, thickness, length),
                color,
                radius: 0.0,
                stroke: None,
                stroke_width: 0.0,
            });
        }
        offset += stride;
    }
}

fn append_grid_border(
    commands: &mut Vec<wgpu_api::DrawCommand>,
    origin_x: f32,
    width: f32,
    height: f32,
    color: wgpu_api::Color,
    config: &DockConfig,
) {
    if config.running_apps_block_border_enabled {
        append_dashed_border(
            commands,
            GridBorderGeometry {
                origin_x,
                width,
                height,
            },
            DashedBorderStyle {
                thickness: config.running_apps_block_border_thickness as f32,
                dash_length: config.running_apps_block_dash_length as f32,
                dash_gap: config.running_apps_block_gap_length as f32,
            },
            color,
        );
    }
}

fn append_expand_toggle(
    commands: &mut Vec<wgpu_api::DrawCommand>,
    expanded: bool,
    anchor: &DockAnchor,
    surface_height: u32,
    color: wgpu_api::Color,
) {
    let (x, y) = expand_control_position_for_anchor(expanded, anchor, surface_height);
    commands.push(wgpu_api::DrawCommand::Text {
        content: expand_toggle_label_for_anchor(expanded, anchor).to_owned(),
        position: wgpu_api::Point::new(x + GRID_CELL_SIZE as f32 / 2.0, y + 16.0),
        font_size: 16.0,
        color,
        align: 0.5,
    });
}

fn unmap_block(block: &mut RunningAppsBlockSurface) {
    if block.mapped {
        block.surface.wl_surface().attach(None, 0, 0);
        block.surface.wl_surface().commit();
        block.mapped = false;
        block.surface_state.on_unmap();
    }
}

fn background_app_icon_cache_key(item_key: &str) -> String {
    format!("running-app-grid-process:{item_key}")
}

struct GridItemIconContext<'a> {
    background_apps: &'a [BackgroundApp],
    expanded: bool,
    anchor: &'a DockAnchor,
    surface_height: u32,
    alpha: f32,
    refresh_cache: bool,
}

fn append_grid_item_icon(
    renderer: &mut wgpu_api::Renderer,
    commands: &mut Vec<wgpu_api::DrawCommand>,
    item_key: &str,
    slot: usize,
    context: GridItemIconContext<'_>,
) {
    let GridItemIconContext {
        background_apps,
        expanded,
        anchor,
        surface_height,
        alpha,
        refresh_cache,
    } = context;
    let Some((x, y)) = app_icon_position_for_anchor(slot, expanded, anchor, surface_height) else {
        return;
    };
    let Some(icon) = grid_item_icon(item_key, background_apps) else {
        return;
    };
    let cache_key = background_app_icon_cache_key(item_key);
    let texture = if refresh_cache {
        renderer.replace_cached_texture_from_pixels(&cache_key, &icon.rgba, icon.width, icon.height)
    } else {
        renderer.upload_texture_from_pixels_cached(&cache_key, &icon.rgba, icon.width, icon.height)
    };
    let Some(texture) = texture else {
        return;
    };
    commands.push(wgpu_api::DrawCommand::Image {
        dest_rect: wgpu_api::Rect::new(x, y, ICON_SIZE, ICON_SIZE),
        texture,
        source_uv: wgpu_api::Rect {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        },
        tint: wgpu_api::Color::rgba(1.0, 1.0, 1.0, alpha),
    });
}

/// Render process-discovered background applications without StatusNotifier icons.
///
/// # Coordinate Space
/// Draw-command rectangles use logical pixels; the output buffer is scaled to
/// the dock's physical pixel density before it is attached to the Wayland surface.
///
/// The grid does not infer entries from open windows; it uses only the supported
/// process-discovered clients.
///
/// # Ownership
/// The dock instance owns the layer surface, while the renderer and DMA-BUF pool
/// own the GPU resources used to produce its buffer.
pub fn draw_running_apps_block(
    dock: &mut DockInstance,
    resources: RenderResources<'_>,
    background_apps: &[BackgroundApp],
    alpha: f32,
    config: &DockConfig,
) {
    let RenderResources {
        qh,
        mut gpu_context,
        dmabuf_state,
        dmabuf_pool,
        ..
    } = resources;
    let Some(block) = dock.running_apps_block_surface.as_mut() else {
        return;
    };
    reconcile_grid_slots(
        &mut block.item_slots,
        background_grid_item_keys(background_apps),
    );
    if block.pressed_icon.as_ref().is_some_and(|press| {
        block.item_slots[press.source_slot].as_deref() != Some(press.item_key.as_str())
    }) {
        block.pressed_icon = None;
    }
    let alpha = alpha.clamp(0.0, 1.0);
    let item_count = block.item_slots.iter().flatten().count();
    let expanded = block.expanded;
    let surface_size = (block.width, block.height);
    let drag_visual = block
        .pressed_icon
        .as_ref()
        .filter(|press| press.dragging)
        .map(|press| (press.source_slot, press.target_slot));
    let icon_dimensions = std::array::from_fn(|index| {
        app_slot_cell_for_anchor(index, expanded, &config.anchor)?;
        block.item_slots[index]
            .as_ref()
            .and_then(|key| grid_item_icon(key, background_apps))
            .map(|icon| (icon.width, icon.height))
    });
    let refresh_icon_cache = block.last_icon_dimensions != icon_dimensions;

    if let Some(renderer) = gpu_context.as_deref_mut() {
        for old_key in block.last_item_keys.iter().flatten() {
            if !block
                .item_slots
                .iter()
                .flatten()
                .any(|current_key| current_key == old_key)
            {
                renderer.remove_cached_texture(&background_app_icon_cache_key(old_key));
            }
        }
    }

    match grid_display_state(item_count, alpha) {
        GridDisplayState::Hidden => {
            unmap_block(block);
            debug_grid_state(GRID_DEBUG_HIDDEN, || {
                "unmapped: dock visibility alpha is zero".to_owned()
            });
            if item_count == 0 {
                block.last_item_keys = std::array::from_fn(|_| None);
                block.last_icon_dimensions = [None; GRID_CAPACITY];
                block.last_drag_visual = None;
                block.pressed_icon = None;
            }
            block.last_alpha = alpha;
            return;
        }
        GridDisplayState::Empty => {
            debug_grid_state(GRID_DEBUG_NO_ITEMS, || {
                "rendering empty grid block: no background apps detected".to_owned()
            });
        }
        GridDisplayState::Populated => {}
    }

    if !block.surface_state.is_configured() {
        if block.surface_state.request_remap() {
            // A null-buffer commit unmaps a layer surface. Request a fresh
            // configure before attaching a replacement buffer, as required by
            // zwlr_layer_surface_v1's remap lifecycle.
            block.surface.wl_surface().commit();
        }
        return;
    }

    if block.mapped
        && block.last_item_keys == block.item_slots
        && block.last_icon_dimensions == icon_dimensions
        && block.last_drag_visual == drag_visual
        && block.last_expanded == expanded
        && block.last_surface_size == surface_size
        && block.last_alpha == alpha
    {
        return;
    }

    let Some(renderer) = gpu_context else {
        debug_grid_state(GRID_DEBUG_NO_RENDERER, || {
            "not rendered: GPU renderer is unavailable".to_owned()
        });
        return;
    };
    let scale = dock.scale_factor.max(0.25);
    let physical_width = (block.width as f64 * scale).round().max(1.0) as u32;
    let physical_height = (block.height as f64 * scale).round().max(1.0) as u32;
    let vertical = crate::app::dock_layout::is_vertical(&config.anchor);
    let block_width = if expanded && !vertical {
        SURFACE_WIDTH as f32
    } else {
        BLOCK_WIDTH as f32
    };
    let block_height = if expanded && vertical {
        block.height as f32
    } else {
        BLOCK_HEIGHT as f32
    };
    let origin_x = grid_content_offset_for_anchor(expanded, &config.anchor) as f32;
    let mut commands = Vec::with_capacity(48);
    let border = DockConfig::parse_hex_color(&config.running_apps_block_border_color);
    let border_color = wgpu_api::Color::rgba(
        border.0 as f32 / 255.0,
        border.1 as f32 / 255.0,
        border.2 as f32 / 255.0,
        alpha,
    );
    append_grid_border(
        &mut commands,
        origin_x,
        block_width,
        block_height,
        border_color,
        config,
    );
    append_expand_toggle(
        &mut commands,
        expanded,
        &config.anchor,
        block.height,
        border_color,
    );

    for (slot, item_key) in block.item_slots.iter().enumerate() {
        if drag_visual.is_some_and(|(source, target)| slot == source || target == Some(slot)) {
            continue;
        }
        if let Some(item_key) = item_key {
            append_grid_item_icon(
                renderer,
                &mut commands,
                item_key,
                slot,
                GridItemIconContext {
                    background_apps,
                    expanded,
                    anchor: &config.anchor,
                    surface_height: block.height,
                    alpha,
                    refresh_cache: refresh_icon_cache,
                },
            );
        }
    }
    if let Some((source, target)) = drag_visual {
        let target = target.unwrap_or(source);
        if let Some((x, y)) =
            app_icon_position_for_anchor(target, expanded, &config.anchor, block.height)
        {
            commands.push(wgpu_api::DrawCommand::Rectangle {
                rect: wgpu_api::Rect::new(x - 2.0, y - 2.0, ICON_SIZE + 4.0, ICON_SIZE + 4.0),
                color: wgpu_api::Color::rgba(0.35, 0.75, 0.45, alpha * 0.45),
                radius: 4.0,
                stroke: None,
                stroke_width: 0.0,
            });
            if let Some(item_key) = block.item_slots[source].as_deref() {
                append_grid_item_icon(
                    renderer,
                    &mut commands,
                    item_key,
                    target,
                    GridItemIconContext {
                        background_apps,
                        expanded,
                        anchor: &config.anchor,
                        surface_height: block.height,
                        alpha: alpha * 0.8,
                        refresh_cache: refresh_icon_cache,
                    },
                );
            }
        }
    }

    let Some((adapter, device)) = renderer.adapter().zip(renderer.device()) else {
        debug_grid_state(GRID_DEBUG_NO_ADAPTER, || {
            "not rendered: GPU adapter or device is unavailable".to_owned()
        });
        return;
    };
    let (texture, export_info, slot_handle) = match dmabuf_pool.acquire_texture(
        adapter,
        device,
        qh,
        dmabuf_state,
        physical_width,
        physical_height,
    ) {
        Ok(texture) => texture,
        Err(error) => {
            debug_grid_state(GRID_DEBUG_TEXTURE_ACQUIRE_FAILED, || {
                format!("not rendered: DMA-BUF texture acquisition failed: {error:?}")
            });
            return;
        }
    };
    if let Err(error) = renderer.render_to_texture(
        &texture,
        physical_width,
        physical_height,
        scale as f32,
        &commands,
    ) {
        debug_grid_state(GRID_DEBUG_RENDER_FAILED, || {
            format!("not rendered: GPU command rendering failed: {error:?}")
        });
        return;
    }
    let wl_buffer = match crate::render::dmabuf_export::create_or_reuse_buffer_from_export(
        dmabuf_pool,
        slot_handle,
        dmabuf_state,
        qh,
        &export_info,
    ) {
        Ok(buffer) => buffer,
        Err(error) => {
            debug_grid_state(GRID_DEBUG_EXPORT_FAILED, || {
                format!("not rendered: Wayland DMA-BUF export failed: {error:?}")
            });
            return;
        }
    };
    match slot_handle {
        Some((key, index)) => dmabuf_pool.set_buffer_id(key, index, wl_buffer.id()),
        None => dmabuf_pool.set_fallback_buffer_id(
            wl_buffer.id(),
            (physical_width as u64) * (physical_height as u64) * 4,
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
        .damage_buffer(0, 0, physical_width as i32, physical_height as i32);
    block.surface.wl_surface().commit();
    block.last_item_keys = block.item_slots.clone();
    block.last_icon_dimensions = icon_dimensions;
    block.last_drag_visual = drag_visual;
    block.last_expanded = expanded;
    block.last_surface_size = surface_size;
    block.last_alpha = alpha;
    block.mapped = true;
    debug_grid_state(GRID_DEBUG_MAPPED, || {
        format!(
            "mapped with {item_count} item(s) at {physical_width}x{physical_height} physical pixels"
        )
    });
}

#[cfg(test)]
mod tests {
    use super::{
        app_icon_position, app_icon_position_for_anchor, app_slot_position,
        app_slot_position_for_anchor, append_grid_border, background_grid_item_keys,
        dock_surface_origin, expand_control_position, expand_control_position_for_anchor,
        expand_toggle_label, expand_toggle_label_for_anchor, grid_columns,
        grid_content_offset_for_anchor, grid_display_state, grid_surface_margins,
        grid_surface_origin, grid_target_at, grid_target_at_for_anchor, move_grid_item,
        reconcile_grid_slots, vertical_grid_surface_height, GridDisplayState, GridTarget,
        BLOCK_HEIGHT, BLOCK_WIDTH, COLLAPSED_APP_CAPACITY, EXPANDED_COLUMNS, GRID_CAPACITY,
        GRID_CELL_SIZE, GRID_PADDING, ICON_SIZE, SURFACE_WIDTH,
    };
    use crate::config::{DockAnchor, DockConfig};
    use crate::models::BackgroundApp;
    use crate::types::RunningAppsSurfaceState;

    fn empty_slots() -> [Option<String>; GRID_CAPACITY] {
        std::array::from_fn(|_| None)
    }

    fn background_app(key: &str, app_id: &str) -> BackgroundApp {
        BackgroundApp {
            key: key.into(),
            app_id: app_id.into(),
            name: key.into(),
            icon: None,
        }
    }

    #[test]
    fn grid_slots_show_only_process_discovered_apps() {
        let background_apps = [
            background_app("process:steam", "steam"),
            background_app("process:qbittorrent", "qbittorrent"),
            background_app("process:chat", "chat"),
        ];
        let mut slots = empty_slots();
        reconcile_grid_slots(&mut slots, background_grid_item_keys(&background_apps));

        assert_eq!(slots[0].as_deref(), Some("process:steam"));
        assert_eq!(slots[1].as_deref(), Some("process:qbittorrent"));
        assert_eq!(slots[2].as_deref(), Some("process:chat"));
        assert!(slots
            .iter()
            .flatten()
            .all(|key| key != "network" && key != "firefox"));
    }

    #[test]
    fn unmapped_grid_waits_for_configure_before_attaching_a_buffer_again() {
        let mut state = RunningAppsSurfaceState::default();
        assert!(!state.is_configured());

        state.on_configure();
        assert!(state.is_configured());

        state.on_unmap();
        assert!(!state.is_configured());
        assert!(state.request_remap());
        assert!(!state.request_remap());
        assert!(!state.is_configured());

        state.on_configure();
        assert!(state.is_configured());
    }

    #[test]
    fn grid_slots_hide_tray_icons_but_keep_detected_background_apps() {
        let background_apps = [background_app("process:qbittorrent", "org.qbittorrent")];
        let keys = background_grid_item_keys(&background_apps).collect::<Vec<_>>();

        assert_eq!(keys, ["process:qbittorrent"]);
    }

    #[test]
    fn empty_grid_block_remains_visible_until_the_dock_hides() {
        assert_eq!(grid_display_state(0, 1.0), GridDisplayState::Empty);
        assert_eq!(grid_display_state(2, 1.0), GridDisplayState::Populated);
        assert_eq!(grid_display_state(0, 0.0), GridDisplayState::Hidden);
        assert_eq!(grid_display_state(2, 0.0), GridDisplayState::Hidden);
    }

    #[test]
    fn grid_border_is_hidden_by_default_and_can_be_enabled() {
        let mut commands = Vec::new();
        let config = DockConfig::default();
        let color = wgpu_api::Color::WHITE;
        append_grid_border(
            &mut commands,
            0.0,
            BLOCK_WIDTH as f32,
            BLOCK_HEIGHT as f32,
            color,
            &config,
        );
        assert!(commands.is_empty());

        let config = DockConfig {
            running_apps_block_border_enabled: true,
            ..config
        };
        append_grid_border(
            &mut commands,
            0.0,
            BLOCK_WIDTH as f32,
            BLOCK_HEIGHT as f32,
            color,
            &config,
        );
        assert!(!commands.is_empty());
        assert!(commands
            .iter()
            .all(|command| matches!(command, wgpu_api::DrawCommand::Rectangle { .. })));
    }

    #[test]
    fn grid_slots_preserve_user_order_and_fill_new_background_apps() {
        let background_apps = [
            background_app("first", "first"),
            background_app("second", "second"),
            background_app("third", "third"),
        ];
        let mut slots = empty_slots();
        slots[0] = Some("second".into());
        slots[1] = Some("first".into());

        reconcile_grid_slots(&mut slots, background_grid_item_keys(&background_apps));

        assert_eq!(slots[0].as_deref(), Some("second"));
        assert_eq!(slots[1].as_deref(), Some("first"));
        assert_eq!(slots[2].as_deref(), Some("third"));
    }

    #[test]
    fn grid_slots_remove_missing_apps_and_cap_at_seven_unique_items() {
        let background_apps: Vec<_> = (0..8)
            .map(|index| {
                let key = format!("app-{index}");
                background_app(&key, &key)
            })
            .collect();
        let mut slots = empty_slots();
        reconcile_grid_slots(&mut slots, background_grid_item_keys(&background_apps));

        assert_eq!(slots[6].as_deref(), Some("app-6"));
        assert!(slots.iter().flatten().all(|key| key != "app-7"));

        let remaining_apps = [
            background_app("app-0", "app-0"),
            background_app("app-2", "app-2"),
            background_app("app-3", "app-3"),
        ];
        reconcile_grid_slots(&mut slots, background_grid_item_keys(&remaining_apps));

        assert_eq!(slots[0].as_deref(), Some("app-0"));
        assert_eq!(slots[2].as_deref(), Some("app-2"));
        assert_eq!(slots[3].as_deref(), Some("app-3"));
        assert_eq!(slots[1], None);
        assert!(slots[4..].iter().all(Option::is_none));
    }

    #[test]
    fn expanded_grid_left_cells_accept_drops() {
        assert_eq!(grid_target_at(46.0, 46.0, true), Some(GridTarget::App(5)));
        assert_eq!(grid_target_at(18.0, 46.0, true), Some(GridTarget::App(6)));

        let mut slots = empty_slots();
        slots[0] = Some("first".into());
        assert!(move_grid_item(&mut slots, 0, 5));
        assert_eq!(slots[0], None);
        assert_eq!(slots.get(5).and_then(|slot| slot.as_deref()), Some("first"));
    }

    #[test]
    fn collapsed_grid_is_two_by_two_with_three_app_cells() {
        assert_eq!(grid_columns(false), 2);
        assert_eq!(COLLAPSED_APP_CAPACITY, 3);
        assert_eq!(BLOCK_WIDTH, 64);
        assert_eq!(SURFACE_WIDTH, 120);

        let (arrow_x, arrow_y) = expand_control_position(false);
        assert!(arrow_y >= super::GRID_PADDING + super::GRID_CELL_SIZE as f32);
        assert_eq!(expand_toggle_label(false), "<");
        assert_eq!(
            grid_target_at((arrow_x + 1.0) as f64, (arrow_y + 1.0) as f64, false),
            Some(GridTarget::Expand)
        );

        for slot in 0..COLLAPSED_APP_CAPACITY {
            let (x, y) = app_slot_position(slot, false).unwrap();
            assert_eq!(
                grid_target_at((x + 1.0) as f64, (y + 1.0) as f64, false),
                Some(GridTarget::App(slot))
            );
        }
        assert!(app_slot_position(COLLAPSED_APP_CAPACITY, false).is_none());
        assert_eq!(grid_target_at(47.9, 5.0, false), None);
    }

    #[test]
    fn existing_app_icons_keep_their_positions_when_the_grid_expands() {
        for anchor in [
            DockAnchor::Bottom,
            DockAnchor::Top,
            DockAnchor::Left,
            DockAnchor::Right,
        ] {
            let surface_height = if crate::app::dock_layout::is_vertical(&anchor) {
                360
            } else {
                BLOCK_HEIGHT
            };
            for slot in 0..COLLAPSED_APP_CAPACITY {
                assert_eq!(
                    app_icon_position_for_anchor(slot, true, &anchor, surface_height),
                    app_icon_position_for_anchor(slot, false, &anchor, surface_height),
                    "slot {slot} moved for {anchor:?}"
                );
            }
        }
    }

    #[test]
    fn left_vertical_grid_aligns_its_content_and_hit_targets_with_the_dock() {
        let left = DockAnchor::Left;
        let right = DockAnchor::Right;

        assert_eq!(grid_content_offset_for_anchor(false, &left), 0.0);
        assert_eq!(grid_content_offset_for_anchor(false, &right), 56.0);
        assert_eq!(
            app_slot_position_for_anchor(0, false, &left, BLOCK_HEIGHT),
            Some((32.0, 4.0))
        );
        assert_eq!(
            app_icon_position_for_anchor(0, false, &left, BLOCK_HEIGHT),
            Some((36.0, 8.0))
        );
        assert_eq!(
            grid_target_at_for_anchor(33.0, 5.0, false, &left, BLOCK_HEIGHT),
            Some(GridTarget::App(0))
        );
        assert_eq!(
            grid_target_at_for_anchor(89.0, 5.0, false, &left, BLOCK_HEIGHT),
            None
        );

        let config = DockConfig {
            margin: 10,
            anchor: left,
            ..DockConfig::default()
        };
        assert_eq!(grid_surface_origin(60, 296, (1920, 1080), &config).0, 10);
    }

    #[test]
    fn expanded_vertical_grid_distributes_apps_and_toggle_down_to_the_bottom() {
        let surface_height = 360;
        let anchor = DockAnchor::Left;
        assert_eq!(super::grid_columns_for_anchor(true, &anchor), 2);
        assert_eq!(expand_toggle_label_for_anchor(false, &anchor), "v");
        assert_eq!(expand_toggle_label_for_anchor(true, &anchor), "^");

        let first = app_slot_position_for_anchor(0, true, &anchor, surface_height).unwrap();
        let last =
            app_slot_position_for_anchor(GRID_CAPACITY - 1, true, &anchor, surface_height).unwrap();
        let (toggle_x, toggle_y) =
            expand_control_position_for_anchor(true, &anchor, surface_height);
        assert_eq!(first.1, GRID_PADDING);
        assert!(last.1 > first.1);
        assert_eq!(
            toggle_y,
            surface_height as f32 - GRID_PADDING - GRID_CELL_SIZE as f32
        );

        for slot in 0..GRID_CAPACITY {
            let (x, y) = app_slot_position_for_anchor(slot, true, &anchor, surface_height).unwrap();
            assert_eq!(
                grid_target_at_for_anchor(
                    x as f64 + 1.0,
                    y as f64 + 1.0,
                    true,
                    &anchor,
                    surface_height
                ),
                Some(GridTarget::App(slot))
            );
        }
        assert_eq!(
            grid_target_at_for_anchor(
                toggle_x as f64 + 1.0,
                toggle_y as f64 + 1.0,
                true,
                &anchor,
                surface_height,
            ),
            Some(GridTarget::Expand)
        );
    }

    #[test]
    fn background_icons_are_visually_smaller_than_system_tray_icons() {
        assert_eq!(ICON_SIZE, 20.0);
        assert!(ICON_SIZE < crate::app::side_bars::TRAY_ICON_SIZE as f32);
        assert!(GRID_CELL_SIZE >= ICON_SIZE as f64);
        for expanded in [false, true] {
            for slot in 0..GRID_CAPACITY {
                let Some((cell_x, cell_y)) = app_slot_position(slot, expanded) else {
                    continue;
                };
                let (icon_x, icon_y) = app_icon_position(slot, expanded).unwrap();
                let centered_inset = (GRID_CELL_SIZE as f32 - ICON_SIZE) / 2.0;
                assert_eq!(icon_x, cell_x + centered_inset);
                assert_eq!(icon_y, cell_y + centered_inset);
            }
        }
        assert_eq!(
            BLOCK_WIDTH as f64,
            2.0 * GRID_CELL_SIZE + 2.0 * GRID_PADDING as f64
        );
        assert_eq!(
            BLOCK_HEIGHT as f64,
            2.0 * GRID_CELL_SIZE + 2.0 * GRID_PADDING as f64
        );
        assert_eq!(
            SURFACE_WIDTH as f64,
            4.0 * GRID_CELL_SIZE + 2.0 * GRID_PADDING as f64
        );
    }

    #[test]
    fn background_grid_tracks_the_dock_and_sits_below_vertical_sidecars() {
        let mut config = DockConfig {
            margin: 10,
            ..DockConfig::default()
        };
        let output_size = (1920, 1080);
        for anchor in [
            DockAnchor::Bottom,
            DockAnchor::Top,
            DockAnchor::Left,
            DockAnchor::Right,
        ] {
            config.anchor = anchor.clone();
            let (dock_width, dock_height) = if crate::app::dock_layout::is_vertical(&anchor) {
                (60, 296)
            } else {
                (420, 60)
            };
            let (top, right, bottom, left) =
                grid_surface_margins(dock_width, dock_height, output_size, &config);
            let (expected_x, expected_y) =
                grid_surface_origin(dock_width, dock_height, output_size, &config);
            let (positioned_x, positioned_y) = match anchor {
                DockAnchor::Bottom => (left, output_size.1 - bottom - BLOCK_HEIGHT as i32),
                DockAnchor::Top => (left, top),
                DockAnchor::Left => (left, top),
                DockAnchor::Right => (output_size.0 - right - SURFACE_WIDTH as i32, top),
            };
            let (_, dock_y) = dock_surface_origin(dock_width, dock_height, output_size, &config);

            assert_eq!(
                (positioned_x, positioned_y),
                (expected_x, expected_y),
                "{anchor:?}"
            );
            if crate::app::dock_layout::is_vertical(&anchor) {
                let dock_bottom = dock_y + dock_height;
                let expected_top = dock_bottom
                    + config.running_apps_block_gap_from_dock as i32
                    + config.dashed_block_height as i32
                    + config.running_apps_block_gap_from_dock as i32;
                assert!(positioned_y >= dock_bottom, "{anchor:?}");
                assert_eq!(positioned_y, expected_top, "{anchor:?}");
                assert_eq!(
                    positioned_y
                        + vertical_grid_surface_height(
                            dock_width,
                            dock_height,
                            output_size,
                            &config,
                        ) as i32,
                    output_size.1,
                    "{anchor:?}"
                );
            } else {
                let tray_bottom = dock_y + crate::app::side_bars::tray_bottom_in_dock(dock_height);
                assert_eq!(
                    positioned_y + BLOCK_HEIGHT as i32,
                    tray_bottom,
                    "{anchor:?}"
                );
            }
        }
    }

    #[test]
    fn expanded_grid_doubles_to_four_by_two_and_has_seven_app_cells() {
        assert_eq!(grid_columns(true), EXPANDED_COLUMNS);
        assert_eq!(EXPANDED_COLUMNS, 4);
        assert_eq!(GRID_CAPACITY, 7);

        let (arrow_x, arrow_y) = expand_control_position(true);
        assert!(arrow_y >= super::GRID_PADDING + super::GRID_CELL_SIZE as f32);
        assert_eq!(expand_toggle_label(true), ">");
        assert_eq!(
            grid_target_at((arrow_x + 1.0) as f64, (arrow_y + 1.0) as f64, true),
            Some(GridTarget::Expand)
        );

        for slot in 0..GRID_CAPACITY {
            let (x, y) = app_slot_position(slot, true).unwrap();
            assert_eq!(
                grid_target_at((x + 1.0) as f64, (y + 1.0) as f64, true),
                Some(GridTarget::App(slot))
            );
        }
        assert!(app_slot_position(GRID_CAPACITY, true).is_none());
        assert_eq!(grid_target_at(3.9, 5.0, true), None);
        assert_eq!(grid_target_at(5.0, 60.0, true), None);
    }

    #[test]
    fn drag_swaps_icons_and_can_move_into_an_empty_slot() {
        let mut slots = empty_slots();
        slots[0] = Some("first".into());
        slots[1] = Some("second".into());

        assert!(move_grid_item(&mut slots, 0, 1));
        assert_eq!(slots[0].as_deref(), Some("second"));
        assert_eq!(slots[1].as_deref(), Some("first"));

        assert!(move_grid_item(&mut slots, 1, 4));
        assert_eq!(slots[1], None);
        assert_eq!(slots[4].as_deref(), Some("first"));
        assert!(!move_grid_item(&mut slots, 4, 4));
    }
}
