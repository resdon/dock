//! Background tray-application icon grid beside the keyboard-layout block.
//!
//! Shows registered StatusNotifier items and detected background clients in a
//! two-row, expandable grid.
//! Its optional dashed outline is hidden by default.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind};
use smithay_client_toolkit::{
    compositor::CompositorState, dmabuf::DmabufState, shell::WaylandSurface,
};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Proxy, QueueHandle};

use crate::config::DockConfig;
use crate::models::{BackgroundApp, TrayActionKind, TrayIcon, TrayItem};
use crate::state::AppState;
use crate::types::{
    DockInstance, RUNNING_APP_GRID_CAPACITY, RunningAppGridPress, RunningAppsBlockSurface,
};

/// Logical-pixel width of the collapsed running-app block.
pub const BLOCK_WIDTH: u32 = 44;
/// Logical-pixel width of the backing surface and expanded block.
pub const SURFACE_WIDTH: u32 = BLOCK_WIDTH * 2;
/// Logical-pixel height of the two-row running-app block.
pub const BLOCK_HEIGHT: u32 = 48;
const COLLAPSED_COLUMNS: usize = 2;
const EXPANDED_COLUMNS: usize = 4;
const GRID_ROWS: usize = 2;
const GRID_CAPACITY: usize = RUNNING_APP_GRID_CAPACITY;
const COLLAPSED_APP_CAPACITY: usize = 3;
const ICON_SIZE: f32 = 16.0;
const GRID_PADDING: f32 = 4.0;
const GRID_CELL_SIZE: f64 = 20.0;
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

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    !needle.is_empty()
        && haystack
            .as_bytes()
            .windows(needle.len())
            .any(|candidate| candidate.eq_ignore_ascii_case(needle.as_bytes()))
}

fn is_steam_item(item: &TrayItem) -> bool {
    [
        item.service_name.as_str(),
        item.object_path.as_str(),
        item.id.as_str(),
        item.title.as_str(),
    ]
    .iter()
    .any(|identity| contains_ascii_case_insensitive(identity, "steam"))
}

fn is_background_app_item(item: &TrayItem) -> bool {
    is_steam_item(item) || !matches!(item.category.as_str(), "SystemServices" | "Hardware")
}

fn background_tray_item_keys<'a>(
    tray_items: &'a [TrayItem],
) -> impl Iterator<Item = &'a str> + Clone {
    tray_items
        .iter()
        .filter(|item| is_background_app_item(item))
        .map(|item| item.key.as_str())
}

fn process_app_has_tray_item(app: &BackgroundApp, tray_items: &[TrayItem]) -> bool {
    let process_key = app.key.strip_prefix("process:").unwrap_or(&app.key);
    tray_items.iter().any(|item| {
        [
            item.service_name.as_str(),
            item.object_path.as_str(),
            item.id.as_str(),
            item.title.as_str(),
            item.icon_name.as_str(),
        ]
        .iter()
        .any(|identity| contains_ascii_case_insensitive(identity, process_key))
    })
}

fn background_grid_item_keys<'a>(
    tray_items: &'a [TrayItem],
    background_apps: &'a [BackgroundApp],
) -> impl Iterator<Item = &'a str> + Clone {
    background_tray_item_keys(tray_items).chain(
        background_apps
            .iter()
            .filter(|app| !process_app_has_tray_item(app, tray_items))
            .map(|app| app.key.as_str()),
    )
}

fn grid_item_icon<'a>(
    item_key: &str,
    tray_items: &'a [TrayItem],
    background_apps: &'a [BackgroundApp],
) -> Option<&'a TrayIcon> {
    tray_items
        .iter()
        .find(|item| item.key == item_key)
        .and_then(|item| item.icon.as_ref())
        .or_else(|| {
            background_apps
                .iter()
                .find(|app| app.key == item_key)
                .and_then(|app| app.icon.as_ref())
        })
}

fn reconcile_grid_slots<'a>(
    slots: &mut [Option<String>; GRID_CAPACITY],
    tray_item_keys: impl Iterator<Item = &'a str> + Clone,
) -> bool {
    let mut changed = false;
    for slot in slots.iter_mut() {
        if slot
            .as_deref()
            .is_some_and(|key| !tray_item_keys.clone().any(|tray_key| tray_key == key))
        {
            *slot = None;
            changed = true;
        }
    }

    for tray_key in tray_item_keys {
        if slots.iter().flatten().any(|existing| existing == tray_key) {
            continue;
        }
        if let Some(empty_slot) = slots.iter_mut().find(|slot| slot.is_none()) {
            *empty_slot = Some(tray_key.to_owned());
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

fn grid_content_offset(expanded: bool) -> f64 {
    if expanded {
        0.0
    } else {
        (SURFACE_WIDTH - BLOCK_WIDTH) as f64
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

fn grid_target_at(x: f64, y: f64, expanded: bool) -> Option<GridTarget> {
    let columns = grid_columns(expanded);
    let x = x - grid_content_offset(expanded) - GRID_PADDING as f64;
    let y = y - GRID_PADDING as f64;
    if x < 0.0
        || y < 0.0
        || x >= columns as f64 * GRID_CELL_SIZE
        || y >= GRID_ROWS as f64 * GRID_CELL_SIZE
    {
        return None;
    }
    let column = (x / GRID_CELL_SIZE) as usize;
    let row = (y / GRID_CELL_SIZE) as usize;
    if row + 1 == GRID_ROWS && column + 1 == columns {
        return Some(GridTarget::Expand);
    }
    (0..GRID_CAPACITY)
        .find(|slot| app_slot_cell(*slot, expanded) == Some((row, column)))
        .map(GridTarget::App)
}

fn app_slot_position(slot: usize, expanded: bool) -> Option<(f32, f32)> {
    let (row, column) = app_slot_cell(slot, expanded)?;
    Some((
        grid_content_offset(expanded) as f32 + GRID_PADDING + column as f32 * GRID_CELL_SIZE as f32,
        GRID_PADDING + row as f32 * GRID_CELL_SIZE as f32,
    ))
}

fn expand_control_position(expanded: bool) -> (f32, f32) {
    let column = grid_columns(expanded) - 1;
    (
        grid_content_offset(expanded) as f32 + GRID_PADDING + column as f32 * GRID_CELL_SIZE as f32,
        GRID_PADDING + (GRID_ROWS - 1) as f32 * GRID_CELL_SIZE as f32,
    )
}

fn expand_toggle_label(expanded: bool) -> &'static str {
    if expanded { ">" } else { "<" }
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
    let output_height = output_size.1;
    let grid_width = SURFACE_WIDTH as i32;
    let grid_height = BLOCK_HEIGHT as i32;
    let gap = config.dashed_block_gap_from_dock as i32;
    let dock_left = output_width / 2 - dock_width / 2;

    match config.anchor {
        crate::config::DockAnchor::Bottom => (
            (dock_left - gap * 2 - config.dashed_block_width as i32 - grid_width).max(0),
            output_height - config.margin - grid_height,
        ),
        crate::config::DockAnchor::Top => (
            (dock_left - gap * 2 - config.dashed_block_width as i32 - grid_width).max(0),
            config.margin,
        ),
        crate::config::DockAnchor::Left => {
            let dock_bottom = output_height / 2 + dock_height / 2;
            let bottom_margin =
                (output_height - dock_bottom + config.dashed_block_height as i32).max(0);
            (config.margin, output_height - bottom_margin - grid_height)
        }
        crate::config::DockAnchor::Right => {
            let dock_bottom = output_height / 2 + dock_height / 2;
            let bottom_margin =
                (output_height - dock_bottom + config.dashed_block_height as i32).max(0);
            (
                output_width - config.margin - grid_width,
                output_height - bottom_margin - grid_height,
            )
        }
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
    let output_size = (output_size.0 as i32, output_size.1 as i32);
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
) {
    let region = compositor_state.wl_compositor().create_region(qh, ());
    let (x, width) = if expanded {
        (0, SURFACE_WIDTH as i32)
    } else {
        ((SURFACE_WIDTH - BLOCK_WIDTH) as i32, BLOCK_WIDTH as i32)
    };
    region.add(x, 0, width, BLOCK_HEIGHT as i32);
    surface.set_input_region(Some(&region));
    region.destroy();
}

fn update_grid_input_region(state: &AppState, dock_index: usize, expanded: bool) {
    let Some(surface) = state.docks[dock_index]
        .running_apps_block_surface
        .as_ref()
        .map(|block| block.surface.wl_surface().clone())
    else {
        return;
    };
    configure_grid_input_region(&surface, &state.compositor_state, &state.qh, expanded);
    surface.commit();
}

fn activate_grid_item(state: &mut AppState, item_key: &str, x: i32, y: i32) {
    if let Some(action) = state
        .registered_tray_items
        .iter()
        .find(|item| item.key == item_key)
        .map(|item| {
            if item.item_is_menu {
                TrayActionKind::ContextMenu
            } else {
                TrayActionKind::Activate
            }
        })
    {
        state.close_context_menu_now();
        state.close_window_list_now();
        let _ = state.send_tray_action_for_key(item_key, action, x, y);
        state.needs_redraw = true;
        return;
    }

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
    crate::handlers::dock::launch_app(&app_id);
    state.needs_redraw = true;
}

fn open_grid_context_menu(state: &mut AppState, item_key: &str, x: i32, y: i32) -> bool {
    if state
        .registered_tray_items
        .iter()
        .any(|item| item.key == item_key)
    {
        return crate::handlers::popup::open_tray_context_menu_for_key(state, item_key, x, y);
    }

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
        let target_at_pointer = grid_target_at(x, y, expanded);
        let slot_at_pointer = match target_at_pointer {
            Some(GridTarget::App(slot)) => Some(slot),
            _ => None,
        };
        let (dock_x, dock_y) = context_menu_anchor(state, dock_index, x, y);
        state.interaction.pointer_position.x = dock_x as f64;
        state.interaction.pointer_position.y = dock_y as f64;

        let tray_items = state.registered_tray_items.as_slice();
        if let Some(block) = state.docks[dock_index].running_apps_block_surface.as_mut() {
            reconcile_grid_slots(
                &mut block.item_slots,
                background_grid_item_keys(tray_items, &state.background_apps),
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
                        let anchor = context_menu_anchor(state, dock_index, x, y);
                        activate_grid_item(state, &press.item_key, anchor.0, anchor.1);
                        changed = true;
                    }
                }
            }
            PointerEventKind::Release { button, .. } if button == BTN_RIGHT => {
                if state.menu_state.waiting_for_initial_release
                    && state.menu_state.opened_by_button == Some(BTN_RIGHT)
                {
                    state.menu_state.waiting_for_initial_release = false;
                    state.menu_state.just_opened = false;
                    changed = true;
                }
            }
            _ => {}
        }
    }

    changed
}

fn append_dashed_border(
    commands: &mut Vec<wgpu_api::DrawCommand>,
    origin_x: f32,
    width: f32,
    height: f32,
    thickness: f32,
    dash_length: f32,
    dash_gap: f32,
    color: wgpu_api::Color,
) {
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
    color: wgpu_api::Color,
    config: &DockConfig,
) {
    if config.running_apps_block_border_enabled {
        append_dashed_border(
            commands,
            origin_x,
            width,
            BLOCK_HEIGHT as f32,
            config.running_apps_block_border_thickness as f32,
            config.running_apps_block_dash_length as f32,
            config.running_apps_block_gap_length as f32,
            color,
        );
    }
}

fn append_expand_toggle(
    commands: &mut Vec<wgpu_api::DrawCommand>,
    expanded: bool,
    color: wgpu_api::Color,
) {
    let (x, y) = expand_control_position(expanded);
    commands.push(wgpu_api::DrawCommand::Text {
        content: expand_toggle_label(expanded).to_owned(),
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
    }
}

fn tray_icon_cache_key(item_key: &str) -> String {
    format!("running-app-grid-tray:{item_key}")
}

fn append_grid_item_icon(
    renderer: &mut wgpu_api::Renderer,
    commands: &mut Vec<wgpu_api::DrawCommand>,
    tray_items: &[TrayItem],
    background_apps: &[BackgroundApp],
    item_key: &str,
    slot: usize,
    expanded: bool,
    alpha: f32,
    refresh_cache: bool,
) {
    let Some((x, y)) = app_slot_position(slot, expanded) else {
        return;
    };
    let Some(icon) = grid_item_icon(item_key, tray_items, background_apps) else {
        return;
    };
    let cache_key = tray_icon_cache_key(item_key);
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

/// Render registered tray items and supported background applications in the grid.
///
/// # Coordinate Space
/// Draw-command rectangles use logical pixels; the output buffer is scaled to
/// the dock's physical pixel density before it is attached to the Wayland surface.
///
/// The grid does not infer entries from open windows. In addition to
/// StatusNotifier items, it accepts a small set of process-discovered clients.
///
/// # Ownership
/// The dock instance owns the layer surface, while the renderer and DMA-BUF pool
/// own the GPU resources used to produce its buffer.
pub fn draw_running_apps_block(
    dock: &mut DockInstance,
    qh: &QueueHandle<AppState>,
    tray_items: &[TrayItem],
    background_apps: &[BackgroundApp],
    alpha: f32,
    config: &DockConfig,
    mut gpu_context: Option<&mut wgpu_api::Renderer>,
    dmabuf_state: &DmabufState,
    dmabuf_pool: &crate::render::dmabuf_export::DmabufPool,
) {
    let Some(block) = dock.running_apps_block_surface.as_mut() else {
        return;
    };
    reconcile_grid_slots(
        &mut block.item_slots,
        background_grid_item_keys(tray_items, background_apps),
    );
    if block.pressed_icon.as_ref().is_some_and(|press| {
        block.item_slots[press.source_slot].as_deref() != Some(press.item_key.as_str())
    }) {
        block.pressed_icon = None;
    }
    let alpha = alpha.clamp(0.0, 1.0);
    let item_count = block.item_slots.iter().flatten().count();
    let expanded = block.expanded;
    let drag_visual = block
        .pressed_icon
        .as_ref()
        .filter(|press| press.dragging)
        .map(|press| (press.source_slot, press.target_slot));
    let icon_dimensions = std::array::from_fn(|index| {
        app_slot_cell(index, expanded)?;
        block.item_slots[index]
            .as_ref()
            .and_then(|key| grid_item_icon(key, tray_items, background_apps))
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
                renderer.remove_cached_texture(&tray_icon_cache_key(old_key));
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

    if block.mapped
        && block.last_item_keys == block.item_slots
        && block.last_icon_dimensions == icon_dimensions
        && block.last_drag_visual == drag_visual
        && block.last_expanded == expanded
        && block.last_alpha == alpha
    {
        return;
    }

    let Some(renderer) = gpu_context.as_deref_mut() else {
        debug_grid_state(GRID_DEBUG_NO_RENDERER, || {
            "not rendered: GPU renderer is unavailable".to_owned()
        });
        return;
    };
    let scale = dock.scale_factor.max(0.25);
    let physical_width = (SURFACE_WIDTH as f64 * scale).round().max(1.0) as u32;
    let physical_height = (BLOCK_HEIGHT as f64 * scale).round().max(1.0) as u32;
    let block_width = if expanded {
        SURFACE_WIDTH as f32
    } else {
        BLOCK_WIDTH as f32
    };
    let origin_x = SURFACE_WIDTH as f32 - block_width;
    let mut commands = Vec::with_capacity(48);
    let border = DockConfig::parse_hex_color(&config.running_apps_block_border_color);
    let border_color = wgpu_api::Color::rgba(
        border.0 as f32 / 255.0,
        border.1 as f32 / 255.0,
        border.2 as f32 / 255.0,
        alpha,
    );
    append_grid_border(&mut commands, origin_x, block_width, border_color, config);
    append_expand_toggle(&mut commands, expanded, border_color);

    for (slot, item_key) in block.item_slots.iter().enumerate() {
        if drag_visual.is_some_and(|(source, target)| slot == source || target == Some(slot)) {
            continue;
        }
        if let Some(item_key) = item_key {
            append_grid_item_icon(
                renderer,
                &mut commands,
                tray_items,
                background_apps,
                item_key,
                slot,
                expanded,
                alpha,
                refresh_icon_cache,
            );
        }
    }
    if let Some((source, target)) = drag_visual {
        let target = target.unwrap_or(source);
        if let Some((x, y)) = app_slot_position(target, expanded) {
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
                    tray_items,
                    background_apps,
                    item_key,
                    target,
                    expanded,
                    alpha * 0.8,
                    refresh_icon_cache,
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
        BLOCK_WIDTH, COLLAPSED_APP_CAPACITY, EXPANDED_COLUMNS, GRID_CAPACITY, GridDisplayState,
        GridTarget, SURFACE_WIDTH, app_slot_position, append_grid_border,
        background_grid_item_keys, background_tray_item_keys, expand_control_position,
        expand_toggle_label, grid_columns, grid_display_state, grid_target_at, move_grid_item,
        reconcile_grid_slots,
    };
    use crate::config::DockConfig;
    use crate::models::{BackgroundApp, TrayItem, TrayStatus};

    fn empty_slots() -> [Option<String>; GRID_CAPACITY] {
        std::array::from_fn(|_| None)
    }

    fn tray_item(key: &str, category: &str) -> TrayItem {
        TrayItem {
            key: key.into(),
            service_name: format!("{key}.service"),
            object_path: format!("/{key}"),
            interface_name: "org.freedesktop.StatusNotifierItem".into(),
            id: key.into(),
            title: key.into(),
            category: category.into(),
            status: TrayStatus::Active,
            icon_name: String::new(),
            icon_theme_path: None,
            icon: None,
            tooltip: String::new(),
            item_is_menu: false,
            menu_path: None,
        }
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
    fn grid_slots_show_tray_registered_apps_not_open_window_apps() {
        let tray_items = [
            tray_item("steam", "ApplicationStatus"),
            tray_item("qbittorrent", "ApplicationStatus"),
            tray_item("chat", "Communications"),
            tray_item("network", "SystemServices"),
        ];
        let mut slots = empty_slots();
        reconcile_grid_slots(&mut slots, background_tray_item_keys(&tray_items));

        assert_eq!(slots[0].as_deref(), Some("steam"));
        assert_eq!(slots[1].as_deref(), Some("qbittorrent"));
        assert_eq!(slots[2].as_deref(), Some("chat"));
        assert!(
            slots
                .iter()
                .flatten()
                .all(|key| key != "network" && key != "firefox")
        );
    }

    #[test]
    fn grid_slots_merge_detected_background_apps_and_suppress_registered_duplicates() {
        let tray_items = [tray_item("Steam Client", "Hardware")];
        let background_apps = [
            background_app("process:steam", "steam"),
            background_app("process:qbittorrent", "org.qbittorrent.qBittorrent"),
        ];
        let mut slots = empty_slots();
        reconcile_grid_slots(
            &mut slots,
            background_grid_item_keys(&tray_items, &background_apps),
        );

        assert_eq!(slots[0].as_deref(), Some("Steam Client"));
        assert_eq!(slots[1].as_deref(), Some("process:qbittorrent"));
        assert_eq!(slots.iter().flatten().count(), 2);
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
        append_grid_border(&mut commands, 0.0, BLOCK_WIDTH as f32, color, &config);
        assert!(commands.is_empty());

        let config = DockConfig {
            running_apps_block_border_enabled: true,
            ..config
        };
        append_grid_border(&mut commands, 0.0, BLOCK_WIDTH as f32, color, &config);
        assert!(!commands.is_empty());
        assert!(commands
            .iter()
            .all(|command| matches!(command, wgpu_api::DrawCommand::Rectangle { .. })));
    }

    #[test]
    fn grid_slots_include_passive_registered_background_apps() {
        let mut steam = tray_item("steam", "ApplicationStatus");
        steam.status = TrayStatus::Passive;
        let tray_items = [steam];
        let mut slots = empty_slots();

        reconcile_grid_slots(&mut slots, background_tray_item_keys(&tray_items));

        assert_eq!(slots[0].as_deref(), Some("steam"));
    }

    #[test]
    fn grid_slots_accept_unspecified_categories_but_exclude_system_indicators() {
        let tray_items = [
            tray_item("steam", ""),
            tray_item("torrent", "Other"),
            tray_item("network", "SystemServices"),
            tray_item("battery", "Hardware"),
        ];
        let mut slots = empty_slots();
        reconcile_grid_slots(&mut slots, background_tray_item_keys(&tray_items));

        assert_eq!(slots[0].as_deref(), Some("steam"));
        assert_eq!(slots[1].as_deref(), Some("torrent"));
        assert!(
            slots
                .iter()
                .flatten()
                .all(|key| key != "network" && key != "battery")
        );
    }

    #[test]
    fn grid_includes_steam_even_if_its_category_looks_like_hardware() {
        let steam = tray_item("Steam Client", "Hardware");
        let mut slots = empty_slots();

        reconcile_grid_slots(&mut slots, background_tray_item_keys(&[steam]));

        assert_eq!(slots[0].as_deref(), Some("Steam Client"));
    }

    #[test]
    fn grid_slots_preserve_user_order_and_fill_new_tray_items() {
        let tray_apps = vec!["first".to_owned(), "second".to_owned(), "third".to_owned()];
        let mut slots = empty_slots();
        slots[0] = Some("second".into());
        slots[1] = Some("first".into());

        reconcile_grid_slots(&mut slots, tray_apps.iter().map(String::as_str));

        assert_eq!(slots[0].as_deref(), Some("second"));
        assert_eq!(slots[1].as_deref(), Some("first"));
        assert_eq!(slots[2].as_deref(), Some("third"));
    }

    #[test]
    fn grid_slots_remove_unregistered_tray_items_and_cap_at_seven_unique_items() {
        let mut tray_apps: Vec<String> = (0..8).map(|index| format!("tray-{index}")).collect();
        tray_apps.push("tray-0".into());
        let mut slots = empty_slots();
        reconcile_grid_slots(&mut slots, tray_apps.iter().map(String::as_str));

        assert_eq!(slots[6].as_deref(), Some("tray-6"));
        assert!(slots.iter().flatten().all(|key| key != "tray-7"));

        let still_registered = ["tray-0", "tray-2", "tray-3"];
        reconcile_grid_slots(&mut slots, still_registered.iter().copied());

        assert_eq!(slots[0].as_deref(), Some("tray-0"));
        assert_eq!(slots[2].as_deref(), Some("tray-2"));
        assert_eq!(slots[3].as_deref(), Some("tray-3"));
        assert_eq!(slots[1], None);
        assert!(slots[4..].iter().all(Option::is_none));
    }

    #[test]
    fn expanded_grid_left_cells_accept_drops() {
        assert_eq!(grid_target_at(25.0, 25.0, true), Some(GridTarget::App(5)));
        assert_eq!(grid_target_at(5.0, 25.0, true), Some(GridTarget::App(6)));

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
        assert_eq!(BLOCK_WIDTH, 44);
        assert_eq!(SURFACE_WIDTH, 88);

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
        assert_eq!(grid_target_at(5.0, 44.0, true), None);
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
