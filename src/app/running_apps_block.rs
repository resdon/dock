//! Running-application icon grid beside the keyboard-layout block.
//!
//! Shows running applications in a two-row, expandable grid. The independently
//! anchored layer surface is unmapped when there are no running applications.

use std::collections::HashMap;
use std::sync::Arc;

use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind};
use smithay_client_toolkit::{
    compositor::CompositorState, dmabuf::DmabufState, shell::WaylandSurface,
};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{backend::ObjectId, Proxy, QueueHandle};

use crate::config::DockConfig;
use crate::state::AppState;
use crate::types::{
    DockInstance, RunningAppGridPress, RunningAppsBlockSurface, RUNNING_APP_GRID_CAPACITY,
};

/// Logical-pixel width of the collapsed running-app block.
pub const BLOCK_WIDTH: u32 = 64;
/// Logical-pixel width of the backing surface and expanded block.
pub const SURFACE_WIDTH: u32 = BLOCK_WIDTH * 2;
/// Logical-pixel height of the two-row running-app block.
pub const BLOCK_HEIGHT: u32 = 48;
const COLLAPSED_COLUMNS: usize = 3;
const EXPANDED_COLUMNS: usize = 6;
const GRID_ROWS: usize = 2;
const GRID_CAPACITY: usize = RUNNING_APP_GRID_CAPACITY;
const COLLAPSED_APP_CAPACITY: usize = 5;
const ICON_SIZE: f32 = 16.0;
const GRID_PADDING: f32 = 4.0;
const GRID_CELL_SIZE: f64 = 20.0;
const DRAG_THRESHOLD_SQUARED: f64 = 36.0;

fn reconcile_grid_slots(
    slots: &mut [Option<String>; GRID_CAPACITY],
    apps_in_dock: &[String],
    mut is_running: impl FnMut(&str) -> bool,
) -> bool {
    let mut changed = false;
    for slot in slots.iter_mut() {
        if slot.as_deref().is_some_and(|app_id| !is_running(app_id)) {
            *slot = None;
            changed = true;
        }
    }

    for app_id in apps_in_dock {
        if !is_running(app_id) || slots.iter().flatten().any(|existing| existing == app_id) {
            continue;
        }
        if let Some(empty_slot) = slots.iter_mut().find(|slot| slot.is_none()) {
            *empty_slot = Some(app_id.clone());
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
            2 => Some((0, 2)),
            3 => Some((1, 1)),
            4 => Some((1, 0)),
            _ => None,
        };
    }

    match slot {
        0 => Some((0, 4)),
        1 => Some((0, 3)),
        2 => Some((0, 5)),
        3 => Some((1, 4)),
        4 => Some((1, 3)),
        5 => Some((0, 2)),
        6 => Some((0, 1)),
        7 => Some((0, 0)),
        8 => Some((1, 2)),
        9 => Some((1, 1)),
        10 => Some((1, 0)),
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
    if expanded {
        ">"
    } else {
        "<"
    }
}

fn move_grid_app(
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

fn activate_app(
    state: &mut AppState,
    app_id: &str,
    running_by_app: &HashMap<String, Vec<ObjectId>>,
) {
    state.close_context_menu_now();
    state.close_window_list_now();
    state.click_app_id = Some(app_id.to_owned());

    let windows = crate::handlers::dock::get_windows_for_app(app_id, running_by_app);
    if windows.is_empty() {
        crate::handlers::dock::launch_app(app_id);
        state.bounce_app_id = Some(app_id.to_owned());
    } else if let Some(target) = windows
        .iter()
        .find(|window| {
            state
                .window_state(window)
                .is_some_and(|window| window.focused)
        })
        .or_else(|| windows.first())
    {
        if state
            .window_state(target)
            .is_some_and(|window| window.focused)
        {
            if let Some(window) = state.window_handle(target) {
                window.set_minimized();
                state.minimize_app_id = Some(app_id.to_owned());
            }
        } else if let (Some(seat), Some(window)) =
            (&state.wl_seat, state.window_handles.get(target).cloned())
        {
            window.activate(seat);
        }
    }
    state.needs_redraw = true;
}

/// Route pointer events delivered to a running-app grid surface.
pub fn handle_pointer_events(
    state: &mut AppState,
    events: &[PointerEvent],
    apps_in_dock: &[String],
    running_by_app: &HashMap<String, Vec<ObjectId>>,
) -> bool {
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

        if let Some(block) = state.docks[dock_index].running_apps_block_surface.as_mut() {
            reconcile_grid_slots(&mut block.app_slots, apps_in_dock, |app_id| {
                running_by_app
                    .get(app_id)
                    .is_some_and(|windows| !windows.is_empty())
            });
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
                let Some(app_id) = block.app_slots[slot].clone() else {
                    continue;
                };
                block.pressed_icon = Some(RunningAppGridPress {
                    app_id,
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
                let app_id = state.docks[dock_index]
                    .running_apps_block_surface
                    .as_ref()
                    .and_then(|block| block.app_slots[slot].clone());
                if let Some(app_id) = app_id {
                    let anchor = context_menu_anchor(state, dock_index, x, y);
                    changed |= crate::handlers::popup::open_context_menu_for_app(
                        state,
                        &app_id,
                        Some(anchor),
                        running_by_app,
                    );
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
                                changed |=
                                    move_grid_app(&mut block.app_slots, press.source_slot, target);
                            }
                        }
                        if changed {
                            state.needs_redraw = true;
                        }
                    } else if slot_at_pointer == Some(press.source_slot) {
                        activate_app(state, &press.app_id, running_by_app);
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

fn append_app_icon(
    renderer: &mut wgpu_api::Renderer,
    commands: &mut Vec<wgpu_api::DrawCommand>,
    icon_cache: &HashMap<String, (Arc<[u8]>, u32)>,
    app_id: &str,
    slot: usize,
    expanded: bool,
    alpha: f32,
) {
    let Some((x, y)) = app_slot_position(slot, expanded) else {
        return;
    };
    let Some((pixels, icon_size)) = icon_cache.get(app_id) else {
        return;
    };
    let cache_key = format!("running-app-grid:{app_id}:{icon_size}x{icon_size}");
    let Some(texture) =
        renderer.upload_texture_from_pixels_cached(&cache_key, pixels, *icon_size, *icon_size)
    else {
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

/// Render running app icons in a two-row expandable grid, hiding it when no app has a window.
///
/// # Coordinate Space
/// Draw-command rectangles use logical pixels; the output buffer is scaled to
/// the dock's physical pixel density before it is attached to the Wayland surface.
///
/// # Ownership
/// The dock instance owns the layer surface, while the renderer and DMA-BUF pool
/// own the GPU resources used to produce its buffer.
pub fn draw_running_apps_block(
    dock: &mut DockInstance,
    qh: &QueueHandle<AppState>,
    apps_in_dock: &[String],
    running_by_app: &HashMap<String, Vec<ObjectId>>,
    icon_cache: &HashMap<String, (Arc<[u8]>, u32)>,
    alpha: f32,
    config: &DockConfig,
    mut gpu_context: Option<&mut wgpu_api::Renderer>,
    dmabuf_state: &DmabufState,
    dmabuf_pool: &crate::render::dmabuf_export::DmabufPool,
) {
    let Some(block) = dock.running_apps_block_surface.as_mut() else {
        return;
    };
    reconcile_grid_slots(&mut block.app_slots, apps_in_dock, |app_id| {
        running_by_app
            .get(app_id)
            .is_some_and(|windows| !windows.is_empty())
    });
    if block.pressed_icon.as_ref().is_some_and(|press| {
        block.app_slots[press.source_slot].as_deref() != Some(press.app_id.as_str())
    }) {
        block.pressed_icon = None;
    }
    let alpha = alpha.clamp(0.0, 1.0);
    let app_count = block.app_slots.iter().flatten().count();
    let expanded = block.expanded;
    let drag_visual = block
        .pressed_icon
        .as_ref()
        .filter(|press| press.dragging)
        .map(|press| (press.source_slot, press.target_slot));
    let icon_sizes = std::array::from_fn(|index| {
        block.app_slots[index]
            .as_ref()
            .and_then(|app_id| icon_cache.get(app_id).map(|(_, size)| *size))
    });

    if !config.dashed_block_enabled || app_count == 0 || alpha <= 0.0 {
        unmap_block(block);
        if app_count == 0 || !config.dashed_block_enabled {
            block.last_app_ids = std::array::from_fn(|_| None);
            block.last_icon_sizes = [None; GRID_CAPACITY];
            block.last_drag_visual = None;
            block.pressed_icon = None;
        }
        block.last_alpha = alpha;
        return;
    }

    if block.mapped
        && block.last_app_ids == block.app_slots
        && block.last_icon_sizes == icon_sizes
        && block.last_drag_visual == drag_visual
        && block.last_expanded == expanded
        && block.last_alpha == alpha
    {
        return;
    }

    let Some(renderer) = gpu_context.as_deref_mut() else {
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
    append_dashed_border(
        &mut commands,
        origin_x,
        block_width,
        BLOCK_HEIGHT as f32,
        config.running_apps_block_border_thickness as f32,
        config.running_apps_block_dash_length as f32,
        config.running_apps_block_gap_length as f32,
        border_color,
    );
    append_expand_toggle(&mut commands, expanded, border_color);

    for (slot, app_id) in block.app_slots.iter().enumerate() {
        if drag_visual.is_some_and(|(source, target)| slot == source || target == Some(slot)) {
            continue;
        }
        if let Some(app_id) = app_id {
            append_app_icon(
                renderer,
                &mut commands,
                icon_cache,
                app_id,
                slot,
                expanded,
                alpha,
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
            if let Some(app_id) = block.app_slots[source].as_deref() {
                append_app_icon(
                    renderer,
                    &mut commands,
                    icon_cache,
                    app_id,
                    target,
                    expanded,
                    alpha * 0.8,
                );
            }
        }
    }

    let Some((adapter, device)) = renderer.adapter().zip(renderer.device()) else {
        return;
    };
    let Ok((texture, export_info, slot_handle)) = dmabuf_pool.acquire_texture(
        adapter,
        device,
        qh,
        dmabuf_state,
        physical_width,
        physical_height,
    ) else {
        return;
    };
    if renderer
        .render_to_texture(
            &texture,
            physical_width,
            physical_height,
            scale as f32,
            &commands,
        )
        .is_err()
    {
        return;
    }
    let Ok(wl_buffer) = crate::render::dmabuf_export::create_or_reuse_buffer_from_export(
        dmabuf_pool,
        slot_handle,
        dmabuf_state,
        qh,
        &export_info,
    ) else {
        return;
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
    block.last_app_ids = block.app_slots.clone();
    block.last_icon_sizes = icon_sizes;
    block.last_drag_visual = drag_visual;
    block.last_expanded = expanded;
    block.last_alpha = alpha;
    block.mapped = true;
}

#[cfg(test)]
mod tests {
    use super::{
        app_slot_position, expand_control_position, expand_toggle_label, grid_target_at,
        move_grid_app, reconcile_grid_slots, GridTarget, COLLAPSED_APP_CAPACITY, GRID_CAPACITY,
    };

    fn empty_slots() -> [Option<String>; GRID_CAPACITY] {
        std::array::from_fn(|_| None)
    }

    #[test]
    fn grid_slots_only_include_apps_with_windows() {
        let apps = vec!["pinned".into(), "running".into(), "other".into()];
        let mut slots = empty_slots();
        reconcile_grid_slots(&mut slots, &apps, |app| app == "running");

        assert_eq!(slots[0].as_deref(), Some("running"));
        assert!(slots[1..].iter().all(Option::is_none));
    }

    #[test]
    fn grid_slots_preserve_user_order_and_fill_new_running_apps() {
        let apps = vec!["first".into(), "second".into(), "third".into()];
        let mut slots = empty_slots();
        slots[0] = Some("second".into());
        slots[1] = Some("first".into());

        reconcile_grid_slots(&mut slots, &apps, |_| true);

        assert_eq!(slots[0].as_deref(), Some("second"));
        assert_eq!(slots[1].as_deref(), Some("first"));
        assert_eq!(slots[2].as_deref(), Some("third"));
    }

    #[test]
    fn grid_slots_remove_stopped_apps_and_cap_at_eleven_unique_apps() {
        let mut apps: Vec<String> = (0..12).map(|index| format!("app-{index}")).collect();
        apps.push("app-0".into());
        let mut slots = empty_slots();
        reconcile_grid_slots(&mut slots, &apps, |_| true);

        assert_eq!(slots[10].as_deref(), Some("app-10"));
        assert!(slots.iter().flatten().all(|app| app != "app-11"));

        let still_running = ["app-0", "app-2", "app-3"];
        reconcile_grid_slots(&mut slots, &apps, |app| still_running.contains(&app));

        assert_eq!(slots[0].as_deref(), Some("app-0"));
        assert_eq!(slots[2].as_deref(), Some("app-2"));
        assert_eq!(slots[3].as_deref(), Some("app-3"));
        assert_eq!(slots[1], None);
        assert!(slots[4..].iter().all(Option::is_none));
    }

    #[test]
    fn expanded_grid_bottom_left_cells_accept_drops() {
        assert_eq!(grid_target_at(25.0, 25.0, true), Some(GridTarget::App(9)));
        assert_eq!(grid_target_at(5.0, 25.0, true), Some(GridTarget::App(10)));

        let mut slots = empty_slots();
        slots[0] = Some("first".into());
        assert!(move_grid_app(&mut slots, 0, 9));
        assert_eq!(slots[0], None);
        assert_eq!(slots.get(9).and_then(|slot| slot.as_deref()), Some("first"));
    }

    #[test]
    fn collapsed_grid_has_bottom_row_toggle_and_five_app_cells() {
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
        assert_eq!(grid_target_at(67.9, 5.0, false), None);
    }

    #[test]
    fn expanded_grid_has_bottom_row_toggle_and_all_eleven_app_cells() {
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

        assert!(move_grid_app(&mut slots, 0, 1));
        assert_eq!(slots[0].as_deref(), Some("second"));
        assert_eq!(slots[1].as_deref(), Some("first"));

        assert!(move_grid_app(&mut slots, 1, 4));
        assert_eq!(slots[1], None);
        assert_eq!(slots[4].as_deref(), Some("first"));
        assert!(!move_grid_app(&mut slots, 4, 4));
    }
}
