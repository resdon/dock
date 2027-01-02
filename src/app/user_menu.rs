//! Account menu shown beside the date/time block.

use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use smithay_client_toolkit::shell::WaylandSurface;
use wayland_client::Proxy;

use crate::app::draw::RenderResources;
use crate::config::{DockAnchor, DockConfig};
use crate::types::{DateTimeBlockSurface, DockInstance, PopupSurface};
use crate::AppState;

const BTN_LEFT: u32 = 272;
const ACCOUNT_ROW_HEIGHT: i32 = 32;
const ACCOUNT_ICON_SIZE: f32 = 16.0;
const MENU_CORNER_RADIUS: f32 = 12.0;
const MAX_AUTO_HIDE_DELAY: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UserMenuAction {
    Sleep,
    LogOff,
    Reboot,
    PowerOff,
}

const MENU_ITEMS: [(UserMenuAction, &str); 4] = [
    (UserMenuAction::Sleep, "Sleep"),
    (UserMenuAction::LogOff, "Log off"),
    (UserMenuAction::Reboot, "Reboot"),
    (UserMenuAction::PowerOff, "Power off"),
];

pub(crate) fn account_button_bounds(
    block_width: u32,
    block_height: u32,
    time_column_ratio: f32,
    offset_x: i32,
    offset_y: i32,
) -> (i32, i32, i32, i32) {
    let ratio = if time_column_ratio.is_finite() {
        time_column_ratio.clamp(0.2, 0.8)
    } else {
        0.5
    };
    let width = ((block_width as f32 * ratio).round() as i32).max(1);
    let max_x = (block_width as i32 - width).max(0);
    let x = (8 + offset_x).clamp(0, max_x);
    let height = block_height.min(ACCOUNT_ROW_HEIGHT as u32).max(1) as i32;
    let max_y = (block_height as i32 - height).max(0);
    let y = ((block_height as i32 / 2) - height + offset_y).clamp(0, max_y);
    (x, y, width, height)
}

pub(crate) fn account_button_bounds_for_anchor(
    block_width: u32,
    block_height: u32,
    time_column_ratio: f32,
    offset_x: i32,
    offset_y: i32,
    anchor: &DockAnchor,
) -> (i32, i32, i32, i32) {
    let bounds = account_button_bounds(
        block_width,
        block_height,
        time_column_ratio,
        offset_x,
        offset_y,
    );
    if *anchor == DockAnchor::Right {
        (
            block_width as i32 - bounds.0 - bounds.2,
            bounds.1,
            bounds.2,
            bounds.3,
        )
    } else {
        bounds
    }
}

fn contains(rect: (i32, i32, i32, i32), x: f64, y: f64) -> bool {
    x >= rect.0 as f64
        && y >= rect.1 as f64
        && x < (rect.0 + rect.2) as f64
        && y < (rect.1 + rect.3) as f64
}

#[cfg(test)]
fn account_button_contains(
    block_width: u32,
    block_height: u32,
    time_column_ratio: f32,
    offset_x: i32,
    offset_y: i32,
    x: f64,
    y: f64,
) -> bool {
    contains(
        account_button_bounds(
            block_width,
            block_height,
            time_column_ratio,
            offset_x,
            offset_y,
        ),
        x,
        y,
    )
}

fn parent_surface_pointer_inside(
    block: &DateTimeBlockSurface,
    config: &DockConfig,
    x: f64,
    y: f64,
) -> bool {
    let account_bounds = account_button_bounds_for_anchor(
        block.width,
        block.height,
        config.date_time_block_time_column_ratio,
        config.date_time_block_account_offset_x,
        config.date_time_block_account_position_offset_y_for_anchor(),
        &config.anchor,
    );
    if contains(account_bounds, x, y) {
        return true;
    }
    block.user_menu_popup.as_ref().is_some_and(|popup| {
        contains(
            (
                popup.position.0,
                popup.position.1,
                popup.width.min(i32::MAX as u32) as i32,
                popup.height.min(i32::MAX as u32) as i32,
            ),
            x,
            y,
        )
    })
}

fn update_leave_timer(
    timer: &mut Option<Instant>,
    pointer_inside: bool,
    now: Instant,
    timeout: Duration,
) -> bool {
    if pointer_inside {
        *timer = None;
        return false;
    }
    let started = *timer.get_or_insert(now);
    now.saturating_duration_since(started) >= timeout
}

fn auto_hide_timeout(config: &DockConfig) -> Duration {
    Duration::from_millis(config.popup_timeout).min(MAX_AUTO_HIDE_DELAY)
}

pub(crate) fn update_auto_hide(state: &mut AppState, now: Instant) -> bool {
    let timeout = auto_hide_timeout(&state.config);
    let mut closed = false;
    for dock in &mut state.docks {
        let Some(block) = dock.date_time_block_surface.as_mut() else {
            continue;
        };
        if !block.user_menu_open {
            block.user_menu_close_timer = None;
            block.user_menu_pointer_inside = false;
            continue;
        }
        if update_leave_timer(
            &mut block.user_menu_close_timer,
            block.user_menu_pointer_inside,
            now,
            timeout,
        ) {
            close_menu(block);
            closed = true;
        }
    }
    if closed {
        state.needs_redraw = true;
    }
    closed
}

pub(crate) fn auto_hide_remaining(state: &AppState, now: Instant) -> Option<Duration> {
    let timeout = auto_hide_timeout(&state.config);
    state
        .docks
        .iter()
        .filter_map(|dock| dock.date_time_block_surface.as_ref())
        .filter(|block| block.user_menu_open && !block.user_menu_pointer_inside)
        .filter_map(|block| block.user_menu_close_timer)
        .map(|started| timeout.saturating_sub(now.saturating_duration_since(started)))
        .min()
}

fn account_input_region_bounds(config: &DockConfig, dock_visible: bool) -> (i32, i32, i32, i32) {
    if dock_visible && config.date_time_block_enabled && config.date_time_block_account_enabled {
        account_button_bounds_for_anchor(
            config.date_time_block_width,
            config.date_time_block_height,
            config.date_time_block_time_column_ratio,
            config.date_time_block_account_offset_x,
            config.date_time_block_account_position_offset_y_for_anchor(),
            &config.anchor,
        )
    } else {
        (0, 0, 0, 0)
    }
}

pub(crate) fn update_account_input_region(
    block: &mut DateTimeBlockSurface,
    qh: &wayland_client::QueueHandle<AppState>,
    compositor_state: &smithay_client_toolkit::compositor::CompositorState,
    config: &DockConfig,
    dock_visible: bool,
) {
    let bounds = account_input_region_bounds(config, dock_visible);
    if block.user_menu_input_region == bounds {
        return;
    }

    let region = compositor_state.wl_compositor().create_region(qh, ());
    if bounds.2 > 0 && bounds.3 > 0 {
        region.add(bounds.0, bounds.1, bounds.2, bounds.3);
    }
    block.surface.wl_surface().set_input_region(Some(&region));
    region.destroy();
    block.surface.wl_surface().commit();
    block.user_menu_input_region = bounds;
}

fn normalize_username(username: &str) -> String {
    let username: String = username
        .chars()
        .filter(|character| !character.is_control())
        .take(32)
        .collect();
    if username.trim().is_empty() {
        "User".to_owned()
    } else {
        username
    }
}

pub(crate) fn username() -> &'static str {
    static USERNAME: OnceLock<String> = OnceLock::new();
    USERNAME
        .get_or_init(|| {
            let username = std::env::var("USER")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .or_else(|| std::env::var("LOGNAME").ok())
                .unwrap_or_default();
            normalize_username(&username)
        })
        .as_str()
}

pub(crate) fn account_icon_texture(
    renderer: &mut wgpu_api::Renderer,
    scale: f64,
) -> Option<(wgpu_api::TextureId, u32)> {
    let size = (ACCOUNT_ICON_SIZE as f64 * scale).round().max(1.0) as u32;
    let cache_key = format!("date-time:user-avatar:{size}");
    if let Some(texture) = renderer.cached_texture(&cache_key) {
        return Some((texture, size));
    }

    let path = crate::find_dock_data_file("svg/user/avatar-default.svg")?;
    let svg = std::fs::read(path).ok()?;
    let tree = crate::parse_svg(&svg, &resvg::usvg::Options::default()).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size)?;
    let svg_size = tree.size();
    let transform = resvg::tiny_skia::Transform::from_scale(
        size as f32 / svg_size.width(),
        size as f32 / svg_size.height(),
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    renderer
        .upload_texture_from_pixels_cached(&cache_key, pixmap.data(), size, size)
        .map(|texture| (texture, size))
}

fn command_for(action: UserMenuAction) -> (&'static str, &'static [&'static str]) {
    match action {
        UserMenuAction::Sleep => ("systemctl", &["suspend"]),
        UserMenuAction::LogOff => ("loginctl", &["terminate-session", "self"]),
        UserMenuAction::Reboot => ("systemctl", &["reboot"]),
        UserMenuAction::PowerOff => ("systemctl", &["poweroff"]),
    }
}

fn launch_action(action: UserMenuAction) -> std::io::Result<()> {
    let (program, args) = command_for(action);
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
}

fn action_at(y: f64, width: f64, row_height: i32) -> Option<UserMenuAction> {
    hovered_menu_row(0.0, y, width, row_height).map(|row| MENU_ITEMS[row].0)
}

fn hovered_menu_row(x: f64, y: f64, width: f64, row_height: i32) -> Option<usize> {
    if !x.is_finite()
        || !y.is_finite()
        || !width.is_finite()
        || width <= 0.0
        || x < 0.0
        || x >= width
        || y < 0.0
    {
        return None;
    }
    let row = (y / row_height.max(1) as f64).floor() as usize;
    (row < MENU_ITEMS.len()).then_some(row)
}

fn menu_row_height(config: &DockConfig) -> u32 {
    config.context_menu_row_height.clamp(24, 64)
}

fn close_menu(block: &mut DateTimeBlockSurface) {
    block.user_menu_open = false;
    block.user_menu_pointer_inside = false;
    block.user_menu_close_timer = None;
    block.user_menu_hovered_row = None;
}

fn account_menu_enabled(dock_manually_hidden: bool, dock_fully_hidden: bool) -> bool {
    !dock_manually_hidden && !dock_fully_hidden
}

/// Close the account menu when its dock is hidden.
pub(crate) fn close_if_dock_hidden(state: &mut AppState) -> bool {
    if account_menu_enabled(
        state.dock_manually_hidden,
        state.hide_state.is_fully_hidden(),
    ) {
        return false;
    }

    let mut closed = false;
    for dock in &mut state.docks {
        if let Some(block) = dock.date_time_block_surface.as_mut() {
            if block.user_menu_open {
                close_menu(block);
                closed = true;
            }
        }
    }
    if closed {
        state.needs_redraw = true;
    }
    closed
}

fn is_account_menu_activation(
    kind: &smithay_client_toolkit::seat::pointer::PointerEventKind,
) -> bool {
    matches!(
        kind,
        smithay_client_toolkit::seat::pointer::PointerEventKind::Press {
            button: BTN_LEFT,
            ..
        }
    )
}

/// Routes pointer events for the date/time account button and its menu.
///
/// Returns `true` when the event belongs to either account-menu surface and
/// should not continue through ordinary dock hit testing.
pub(crate) fn handle_pointer_event(
    state: &mut AppState,
    event: &smithay_client_toolkit::seat::pointer::PointerEvent,
) -> bool {
    let menu_enabled = account_menu_enabled(
        state.dock_manually_hidden,
        state.hide_state.is_fully_hidden(),
    );
    if !menu_enabled {
        close_if_dock_hidden(state);
        let is_account_surface = state.docks.iter().any(|dock| {
            dock.date_time_block_surface.as_ref().is_some_and(|block| {
                block.surface.wl_surface() == &event.surface
                    || block
                        .user_menu_popup
                        .as_ref()
                        .is_some_and(|popup| popup.surface == event.surface)
            })
        });
        if is_account_surface {
            return true;
        }
    }

    let popup_index = state.docks.iter().position(|dock| {
        dock.date_time_block_surface
            .as_ref()
            .and_then(|block| block.user_menu_popup.as_ref())
            .is_some_and(|popup| popup.surface == event.surface)
    });
    if let Some(index) = popup_index {
        let row_height = menu_row_height(&state.config) as i32;
        let popup_width = state.docks[index]
            .date_time_block_surface
            .as_ref()
            .and_then(|block| block.user_menu_popup.as_ref())
            .map(|popup| popup.width as f64)
            .unwrap_or_default();
        let pointer_inside = match event.kind {
            smithay_client_toolkit::seat::pointer::PointerEventKind::Enter { .. }
            | smithay_client_toolkit::seat::pointer::PointerEventKind::Motion { .. }
            | smithay_client_toolkit::seat::pointer::PointerEventKind::Press { .. }
            | smithay_client_toolkit::seat::pointer::PointerEventKind::Release { .. } => {
                let popup_height = state.docks[index]
                    .date_time_block_surface
                    .as_ref()
                    .and_then(|block| block.user_menu_popup.as_ref())
                    .map(|popup| popup.height as f64)
                    .unwrap_or_default();
                let inside = event.position.0 >= 0.0
                    && event.position.1 >= 0.0
                    && event.position.0 < popup_width
                    && event.position.1 < popup_height;
                let hovered_row =
                    hovered_menu_row(event.position.0, event.position.1, popup_width, row_height);
                if let Some(block) = state.docks[index].date_time_block_surface.as_mut() {
                    block.user_menu_pointer_inside = inside;
                    if inside {
                        block.user_menu_close_timer = None;
                    }
                    if block.user_menu_hovered_row != hovered_row {
                        block.user_menu_hovered_row = hovered_row;
                        state.needs_redraw = true;
                    }
                }
                inside
            }
            smithay_client_toolkit::seat::pointer::PointerEventKind::Leave { .. } => {
                if let Some(block) = state.docks[index].date_time_block_surface.as_mut() {
                    block.user_menu_pointer_inside = false;
                    if block.user_menu_hovered_row.take().is_some() {
                        state.needs_redraw = true;
                    }
                }
                false
            }
            _ => state.docks[index]
                .date_time_block_surface
                .as_ref()
                .is_some_and(|block| block.user_menu_pointer_inside),
        };
        if pointer_inside {
            if let Some(block) = state.docks[index].date_time_block_surface.as_mut() {
                block.user_menu_close_timer = None;
            }
        }
        if let smithay_client_toolkit::seat::pointer::PointerEventKind::Release {
            button: BTN_LEFT,
            ..
        } = event.kind
        {
            let action = state.docks[index]
                .date_time_block_surface
                .as_ref()
                .and_then(|block| {
                    let popup = block.user_menu_popup.as_ref()?;
                    if event.position.0 < 0.0 || event.position.0 >= popup.width as f64 {
                        return None;
                    }
                    action_at(event.position.1, popup.width as f64, row_height)
                });
            if let Some(block) = state.docks[index].date_time_block_surface.as_mut() {
                close_menu(block);
            }
            state.needs_redraw = true;
            if let Some(action) = action {
                if let Err(error) = launch_action(action) {
                    tracing::warn!(?action, %error, "Could not launch account menu action");
                }
            }
        }
        return true;
    }

    let date_time_index = state.docks.iter().position(|dock| {
        dock.date_time_block_surface
            .as_ref()
            .is_some_and(|block| block.surface.wl_surface() == &event.surface)
    });
    if let Some(index) = date_time_index {
        let block = state.docks[index]
            .date_time_block_surface
            .as_ref()
            .expect("date/time surface index came from an existing block");
        let pointer_inside = block.user_menu_open
            && parent_surface_pointer_inside(
                block,
                &state.config,
                event.position.0,
                event.position.1,
            );
        if let Some(block) = state.docks[index].date_time_block_surface.as_mut() {
            block.user_menu_pointer_inside = pointer_inside;
            if pointer_inside {
                block.user_menu_close_timer = None;
            }
        }
        if menu_enabled && is_account_menu_activation(&event.kind) {
            if let Some(block) = state.docks[index].date_time_block_surface.as_mut() {
                // Wayland only delivers events for this surface inside its
                // configured input region; don't repeat hit-testing with a
                // second coordinate calculation here.
                if block.user_menu_open {
                    close_menu(block);
                } else {
                    block.user_menu_open = true;
                    block.user_menu_pointer_inside = true;
                    block.user_menu_close_timer = None;
                    block.user_menu_hovered_row = None;
                }
                state.needs_redraw = true;
            }
        }
        return true;
    }

    if matches!(
        event.kind,
        smithay_client_toolkit::seat::pointer::PointerEventKind::Release {
            button: BTN_LEFT,
            ..
        }
    ) {
        let mut closed = false;
        for dock in &mut state.docks {
            if let Some(block) = dock.date_time_block_surface.as_mut() {
                if block.user_menu_open {
                    close_menu(block);
                    closed = true;
                }
            }
        }
        if closed {
            state.needs_redraw = true;
        }
    }
    false
}

fn ensure_popup(
    block: &mut DateTimeBlockSurface,
    qh: &wayland_client::QueueHandle<AppState>,
    compositor_state: &smithay_client_toolkit::compositor::CompositorState,
    subcompositor: Option<&wayland_client::protocol::wl_subcompositor::WlSubcompositor>,
) -> bool {
    if block.user_menu_popup.is_some() {
        return true;
    }
    let Some(subcompositor) = subcompositor else {
        tracing::warn!("Subcompositor not available; account menu rendering skipped");
        return false;
    };
    let surface = compositor_state.create_surface(qh);
    let subsurface = subcompositor.get_subsurface(&surface, block.surface.wl_surface(), qh, ());
    subsurface.set_desync();
    block.user_menu_popup = Some(PopupSurface {
        subsurface,
        surface,
        current_buffer: None,
        width: 0,
        height: 0,
        current_app_id: Some("user-account-menu".to_owned()),
        position: (0, 0),
        cached_content: Vec::new(),
        cached_phys_width: 0,
        cached_phys_height: 0,
        input_region_key: u64::MAX,
        last_content_hash: 0,
        last_texture_generation: std::collections::HashMap::new(),
    });
    true
}

fn menu_content_hash(
    config: &DockConfig,
    width: u32,
    height: u32,
    hovered_row: Option<usize>,
    scale: f32,
) -> u64 {
    let mut hash = (width as u64).wrapping_mul(31).wrapping_add(height as u64);
    for value in [
        config.context_menu_bg_color.as_str(),
        config.context_menu_text_color.as_str(),
        config.popup_quit_color.as_str(),
        config.context_menu_hover_border_color.as_str(),
    ] {
        for byte in value.bytes() {
            hash = hash.wrapping_mul(37).wrapping_add(byte as u64);
        }
    }
    hash.wrapping_add(config.popup_font_size as u64)
        .wrapping_add(config.context_menu_hover_border_thickness as u64)
        .wrapping_add(config.popup_dash_gap as u64)
        .wrapping_add(scale.to_bits() as u64)
        .wrapping_add(hovered_row.map_or(0, |row| row as u64 + 1))
}

#[derive(Clone, Copy)]
struct DashedBorderStyle {
    color: wgpu_api::Color,
    thickness: f32,
    dash_length: f32,
    corner_radius: f32,
}

fn append_dashed_row_border(
    commands: &mut Vec<wgpu_api::DrawCommand>,
    width: f32,
    top: f32,
    height: f32,
    style: DashedBorderStyle,
    round_top: bool,
    round_bottom: bool,
) {
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    let thickness = style.thickness.max(1.0).min(width * 0.5).min(height * 0.5);
    let dash_length = style.dash_length.max(thickness).max(1.0);
    let step = dash_length * 2.0;
    let corner_radius = style
        .corner_radius
        .max(0.0)
        .min(width * 0.5)
        .min(height * 0.5);
    let top_radius = if round_top { corner_radius } else { 0.0 };
    let bottom_radius = if round_bottom { corner_radius } else { 0.0 };
    let right = width - thickness;
    let bottom = top + height - thickness;
    let mut x = top_radius;
    while x < width - top_radius {
        let segment = dash_length.min(width - top_radius - x);
        commands.push(wgpu_api::DrawCommand::Rectangle {
            rect: wgpu_api::Rect::new(x, top, segment, thickness),
            color: style.color,
            radius: thickness * 0.5,
            stroke: None,
            stroke_width: 0.0,
        });
        x += step;
    }
    let mut x = bottom_radius;
    while x < width - bottom_radius {
        let segment = dash_length.min(width - bottom_radius - x);
        commands.push(wgpu_api::DrawCommand::Rectangle {
            rect: wgpu_api::Rect::new(x, bottom, segment, thickness),
            color: style.color,
            radius: thickness * 0.5,
            stroke: None,
            stroke_width: 0.0,
        });
        x += step;
    }
    let mut y = top + top_radius.max(thickness);
    while y < top + height - bottom_radius.max(thickness) {
        let segment = dash_length.min(top + height - bottom_radius.max(thickness) - y);
        for x in [0.0, right] {
            commands.push(wgpu_api::DrawCommand::Rectangle {
                rect: wgpu_api::Rect::new(x, y, thickness, segment),
                color: style.color,
                radius: thickness * 0.5,
                stroke: None,
                stroke_width: 0.0,
            });
        }
        y += step;
    }

    if corner_radius > thickness {
        let arc_radius = corner_radius - thickness * 0.5;
        if round_top {
            append_dashed_corner(
                commands,
                corner_radius,
                top + corner_radius,
                arc_radius,
                std::f32::consts::PI,
                std::f32::consts::FRAC_PI_2 * 3.0,
                style,
            );
            append_dashed_corner(
                commands,
                width - corner_radius,
                top + corner_radius,
                arc_radius,
                std::f32::consts::FRAC_PI_2 * 3.0,
                std::f32::consts::PI * 2.0,
                style,
            );
        }
        if round_bottom {
            append_dashed_corner(
                commands,
                width - corner_radius,
                top + height - corner_radius,
                arc_radius,
                0.0,
                std::f32::consts::FRAC_PI_2,
                style,
            );
            append_dashed_corner(
                commands,
                corner_radius,
                top + height - corner_radius,
                arc_radius,
                std::f32::consts::FRAC_PI_2,
                std::f32::consts::PI,
                style,
            );
        }
    }
}

fn append_dashed_corner(
    commands: &mut Vec<wgpu_api::DrawCommand>,
    center_x: f32,
    center_y: f32,
    radius: f32,
    start_angle: f32,
    end_angle: f32,
    style: DashedBorderStyle,
) {
    let thickness = style.thickness.max(1.0);
    let dash_length = style.dash_length.max(thickness).max(1.0);
    let arc_length = radius * (end_angle - start_angle).abs();
    let step = dash_length * 2.0;
    let mut distance = 0.0;
    while distance < arc_length {
        let segment = dash_length.min(arc_length - distance);
        let angle =
            start_angle + (end_angle - start_angle) * (distance + segment * 0.5) / arc_length;
        let x = center_x + radius * angle.cos();
        let y = center_y + radius * angle.sin();
        let tangent_x = -angle.sin();
        let tangent_y = angle.cos();
        let (dash_width, dash_height) = if tangent_x.abs() >= tangent_y.abs() {
            (segment, thickness)
        } else {
            (thickness, segment)
        };
        commands.push(wgpu_api::DrawCommand::Rectangle {
            rect: wgpu_api::Rect::new(
                x - dash_width * 0.5,
                y - dash_height * 0.5,
                dash_width,
                dash_height,
            ),
            color: style.color,
            radius: thickness * 0.5,
            stroke: None,
            stroke_width: 0.0,
        });
        distance += step;
    }
}

fn menu_corner_radius(width: f32, height: f32, scale: f32) -> f32 {
    (MENU_CORNER_RADIUS * scale)
        .min(width * 0.5)
        .min(height * 0.5)
        .max(0.0)
}

fn menu_background_color(config: &DockConfig) -> wgpu_api::Color {
    let background = DockConfig::parse_hex_color(&config.context_menu_bg_color);
    wgpu_api::Color::rgba(
        background.0 as f32 / 255.0,
        background.1 as f32 / 255.0,
        background.2 as f32 / 255.0,
        1.0,
    )
}

/// Renders the account action menu as an interactive subsurface of the clock.
pub(crate) fn draw_menu_popup(
    dock: &mut DockInstance,
    resources: RenderResources<'_>,
    config: &DockConfig,
) {
    let Some(block) = dock.date_time_block_surface.as_mut() else {
        return;
    };
    if !block.user_menu_open || !config.date_time_block_enabled {
        if let Some(popup) = block.user_menu_popup.take() {
            popup.destroy();
        }
        return;
    }

    let RenderResources {
        qh,
        compositor_state,
        subcompositor,
        gpu_context,
        dmabuf_state,
        dmabuf_pool,
        ..
    } = resources;
    if !ensure_popup(block, qh, compositor_state, subcompositor) {
        return;
    }
    let Some(renderer) = gpu_context else {
        tracing::warn!("GPU renderer unavailable; account menu rendering skipped");
        return;
    };

    let scale = dock.scale_factor.max(0.25);
    let width = config.context_menu_width.max(120);
    let row_height = menu_row_height(config);
    let height = row_height.saturating_mul(MENU_ITEMS.len() as u32);
    let phys_width = (width as f64 * scale).round().max(1.0) as u32;
    let phys_height = (height as f64 * scale).round().max(1.0) as u32;
    let (account_left, account_top, account_width, account_height) =
        account_button_bounds_for_anchor(
            block.width,
            block.height,
            config.date_time_block_time_column_ratio,
            config.date_time_block_account_offset_x,
            config.date_time_block_account_position_offset_y_for_anchor(),
            &config.anchor,
        );
    let popup_y = if config.anchor == DockAnchor::Bottom
        || crate::app::dock_layout::is_vertical(&config.anchor)
    {
        account_top - height as i32
    } else {
        account_top + account_height
    };
    let hovered_row = block.user_menu_hovered_row;
    let content_hash = menu_content_hash(config, width, height, hovered_row, scale as f32);

    let Some(popup) = block.user_menu_popup.as_mut() else {
        return;
    };
    popup.width = width;
    popup.height = height;
    let popup_x = if config.anchor == DockAnchor::Right {
        account_left + account_width - width as i32
    } else {
        account_left
    };
    let position = (popup_x, popup_y);
    if popup.position != position {
        popup.subsurface.set_position(position.0, position.1);
        // Subsurface position is double-buffered on the parent surface. The
        // date/time renderer may have skipped its commit because its text did
        // not change, so commit the parent here to make the popup position
        // effective immediately after the username is clicked.
        block.surface.wl_surface().commit();
        popup.position = position;
    }
    if popup.last_content_hash == content_hash
        && popup.cached_phys_width == phys_width as i32
        && popup.cached_phys_height == phys_height as i32
    {
        return;
    }

    let Some((adapter, device)) = renderer.adapter().zip(renderer.device()) else {
        tracing::warn!("GPU adapter unavailable; account menu rendering skipped");
        return;
    };
    let Ok((texture, export_info, slot_handle)) =
        dmabuf_pool.acquire_texture(adapter, device, qh, dmabuf_state, phys_width, phys_height)
    else {
        tracing::warn!("Could not allocate account menu texture");
        return;
    };

    let scale_f32 = scale as f32;
    let text = DockConfig::parse_hex_color(&config.context_menu_text_color);
    let power = DockConfig::parse_hex_color(&config.popup_quit_color);
    let corner_radius = menu_corner_radius(phys_width as f32, phys_height as f32, scale_f32);
    let mut commands = Vec::with_capacity(MENU_ITEMS.len() * 8 + 1);
    commands.push(wgpu_api::DrawCommand::Rectangle {
        rect: wgpu_api::Rect::new(0.0, 0.0, phys_width as f32, phys_height as f32),
        color: menu_background_color(config),
        radius: corner_radius,
        stroke: None,
        stroke_width: 0.0,
    });
    let font_family = super::popup_font::register(renderer);
    let border = DockConfig::parse_hex_color(&config.context_menu_hover_border_color);
    let border_color = wgpu_api::Color::rgba(
        border.0 as f32 / 255.0,
        border.1 as f32 / 255.0,
        border.2 as f32 / 255.0,
        1.0,
    );
    for (index, (action, label)) in MENU_ITEMS.iter().enumerate() {
        let row_top = index as f32 * row_height as f32 * scale_f32;
        if hovered_row == Some(index) {
            append_dashed_row_border(
                &mut commands,
                phys_width as f32,
                row_top,
                row_height as f32 * scale_f32,
                DashedBorderStyle {
                    color: border_color,
                    thickness: (config.context_menu_hover_border_thickness as f32 * scale_f32)
                        .max(1.0),
                    dash_length: (config.popup_dash_gap.max(1) as f32 * scale_f32)
                        .round()
                        .max(1.0),
                    corner_radius,
                },
                index == 0,
                index + 1 == MENU_ITEMS.len(),
            );
        }
        let color = if *action == UserMenuAction::PowerOff {
            power
        } else {
            text
        };
        commands.push(super::popup_font::text_command(
            wgpu_api::Point::new(
                16.0 * scale_f32,
                row_top + row_height as f32 * 0.68 * scale_f32,
            ),
            (*label).to_owned(),
            (config.popup_font_size as f32 * scale_f32).clamp(8.0 * scale_f32, 28.0 * scale_f32),
            wgpu_api::Color::rgba(
                color.0 as f32 / 255.0,
                color.1 as f32 / 255.0,
                color.2 as f32 / 255.0,
                1.0,
            ),
            0.0,
            font_family,
        ));
    }

    if renderer
        .render_to_texture(&texture, phys_width, phys_height, 1.0, &commands)
        .is_err()
    {
        tracing::warn!("Could not render account menu texture");
        return;
    }
    let Ok(buffer) = crate::render::dmabuf_export::create_or_reuse_buffer_from_export(
        dmabuf_pool,
        slot_handle,
        dmabuf_state,
        qh,
        &export_info,
    ) else {
        tracing::warn!("Could not export account menu texture");
        return;
    };
    match slot_handle {
        Some((key, index)) => dmabuf_pool.set_buffer_id(key, index, buffer.id()),
        None => dmabuf_pool
            .set_fallback_buffer_id(buffer.id(), phys_width as u64 * phys_height as u64 * 4),
    }
    popup
        .surface
        .set_buffer_scale(scale.round().max(1.0) as i32);
    popup.surface.attach(Some(&buffer), 0, 0);
    popup
        .surface
        .damage_buffer(0, 0, phys_width as i32, phys_height as i32);
    let region = compositor_state.wl_compositor().create_region(qh, ());
    region.add(0, 0, width as i32, height as i32);
    popup.surface.set_input_region(Some(&region));
    region.destroy();
    popup.surface.commit();
    popup.cached_phys_width = phys_width as i32;
    popup.cached_phys_height = phys_height as i32;
    popup.last_content_hash = content_hash;
}

#[cfg(test)]
mod tests {
    use super::{
        account_button_bounds, account_button_bounds_for_anchor, account_button_contains,
        account_input_region_bounds, account_menu_enabled, action_at, append_dashed_row_border,
        auto_hide_timeout, command_for, hovered_menu_row, is_account_menu_activation,
        menu_background_color, menu_corner_radius, menu_row_height, normalize_username,
        update_leave_timer, DashedBorderStyle, UserMenuAction, MENU_ITEMS,
    };
    use std::time::{Duration, Instant};

    #[test]
    fn account_menu_background_is_opaque_and_dark_with_default_settings() {
        let background = menu_background_color(&crate::config::DockConfig::default());

        assert_eq!(background.a, 1.0);
        assert!(background.r < 0.3);
        assert!(background.g < 0.3);
        assert!(background.b < 0.3);
    }

    #[test]
    fn account_actions_are_ordered_from_sleep_at_top_to_power_off_at_bottom() {
        assert_eq!(
            MENU_ITEMS.map(|(action, label)| (action, label)),
            [
                (UserMenuAction::Sleep, "Sleep"),
                (UserMenuAction::LogOff, "Log off"),
                (UserMenuAction::Reboot, "Reboot"),
                (UserMenuAction::PowerOff, "Power off"),
            ]
        );
        assert_eq!(action_at(0.0, 180.0, 36), Some(UserMenuAction::Sleep));
        assert_eq!(action_at(36.0, 180.0, 36), Some(UserMenuAction::LogOff));
        assert_eq!(action_at(108.0, 180.0, 36), Some(UserMenuAction::PowerOff));
        assert_eq!(action_at(144.0, 180.0, 36), None);
    }

    #[test]
    fn account_menu_hover_tracks_only_rows_inside_the_popup() {
        assert_eq!(hovered_menu_row(0.0, 0.0, 180.0, 36), Some(0));
        assert_eq!(hovered_menu_row(179.0, 36.0, 180.0, 36), Some(1));
        assert_eq!(hovered_menu_row(180.0, 36.0, 180.0, 36), None);
        assert_eq!(hovered_menu_row(10.0, 144.0, 180.0, 36), None);
    }

    #[test]
    fn user_menu_hover_border_is_dashed_on_all_four_sides() {
        let mut commands = Vec::new();
        append_dashed_row_border(
            &mut commands,
            20.0,
            10.0,
            20.0,
            DashedBorderStyle {
                color: wgpu_api::Color::WHITE,
                thickness: 2.0,
                dash_length: 5.0,
                corner_radius: 0.0,
            },
            false,
            false,
        );

        assert_eq!(commands.len(), 8);
        assert!(matches!(
            &commands[0],
            wgpu_api::DrawCommand::Rectangle { rect, .. }
                if rect.x == 0.0 && rect.y == 10.0 && rect.width == 5.0
        ));
        assert!(matches!(
            &commands[4],
            wgpu_api::DrawCommand::Rectangle { rect, .. }
                if rect.x == 0.0 && rect.y == 12.0 && rect.height == 5.0
        ));
    }

    #[test]
    fn rounded_outer_hover_edges_are_inset_and_follow_the_corner_radius() {
        let mut commands = Vec::new();
        append_dashed_row_border(
            &mut commands,
            40.0,
            10.0,
            24.0,
            DashedBorderStyle {
                color: wgpu_api::Color::WHITE,
                thickness: 2.0,
                dash_length: 5.0,
                corner_radius: 6.0,
            },
            true,
            true,
        );

        assert!(matches!(
            &commands[0],
            wgpu_api::DrawCommand::Rectangle { rect, .. }
                if rect.x == 6.0 && rect.y == 10.0
        ));
        assert!(commands.iter().any(|command| matches!(
            command,
            wgpu_api::DrawCommand::Rectangle { rect, .. }
                if rect.x == 0.0 && rect.width == 2.0 && rect.y >= 16.0
        )));
        assert!(commands.iter().any(|command| matches!(
            command,
            wgpu_api::DrawCommand::Rectangle { rect, .. }
                if rect.x > 0.0 && rect.x < 6.0 && rect.y < 16.0
        )));
    }

    #[test]
    fn menu_corner_radius_is_scaled_and_bounded_by_popup_size() {
        assert_eq!(menu_corner_radius(200.0, 180.0, 1.5), 18.0);
        assert_eq!(menu_corner_radius(12.0, 10.0, 2.0), 5.0);
    }

    #[test]
    fn auto_hide_delay_matches_window_list_timeout_cap() {
        let short = crate::config::DockConfig {
            popup_timeout: 350,
            ..crate::config::DockConfig::default()
        };
        let long = crate::config::DockConfig {
            popup_timeout: 5_000,
            ..crate::config::DockConfig::default()
        };

        assert_eq!(auto_hide_timeout(&short), Duration::from_millis(350));
        assert_eq!(auto_hide_timeout(&long), Duration::from_secs(2));
    }

    #[test]
    fn auto_hide_timer_resets_inside_and_expires_after_the_leave_grace() {
        let start = Instant::now();
        let timeout = Duration::from_secs(2);
        let mut timer = None;

        assert!(!update_leave_timer(&mut timer, false, start, timeout));
        assert_eq!(timer, Some(start));
        assert!(!update_leave_timer(
            &mut timer,
            false,
            start + timeout - Duration::from_millis(1),
            timeout,
        ));
        assert!(!update_leave_timer(
            &mut timer,
            true,
            start + timeout,
            timeout
        ));
        assert_eq!(timer, None);
        assert!(!update_leave_timer(
            &mut timer,
            false,
            start + timeout,
            timeout
        ));
        assert!(update_leave_timer(
            &mut timer,
            false,
            start + timeout * 2,
            timeout,
        ));
    }

    #[test]
    fn right_dock_account_hit_region_is_mirrored_to_the_screen_edge() {
        assert_eq!(
            account_button_bounds_for_anchor(
                384,
                108,
                0.5,
                0,
                24,
                &crate::config::DockAnchor::Right
            ),
            (184, 46, 192, 32)
        );
        assert_eq!(
            account_button_bounds_for_anchor(
                384,
                108,
                0.5,
                0,
                24,
                &crate::config::DockAnchor::Left
            ),
            (8, 46, 192, 32)
        );
    }

    #[test]
    fn account_actions_use_session_appropriate_linux_commands() {
        assert_eq!(
            command_for(UserMenuAction::Sleep),
            ("systemctl", &["suspend"][..])
        );
        assert_eq!(
            command_for(UserMenuAction::LogOff),
            ("loginctl", &["terminate-session", "self"][..])
        );
        assert_eq!(
            command_for(UserMenuAction::Reboot),
            ("systemctl", &["reboot"][..])
        );
        assert_eq!(
            command_for(UserMenuAction::PowerOff),
            ("systemctl", &["poweroff"][..])
        );
    }

    #[test]
    fn menu_hit_testing_uses_the_rendered_row_height() {
        let config = crate::config::DockConfig::default();
        assert_eq!(
            menu_row_height(&config),
            config.context_menu_row_height.clamp(24, 64)
        );
        assert_eq!(
            action_at(
                menu_row_height(&config) as f64,
                180.0,
                menu_row_height(&config) as i32
            ),
            Some(UserMenuAction::LogOff)
        );
    }

    #[test]
    fn account_menu_toggles_on_left_button_press() {
        use smithay_client_toolkit::seat::pointer::PointerEventKind;

        assert!(is_account_menu_activation(&PointerEventKind::Press {
            button: 272,
            serial: 1,
            time: 0,
        }));
        assert!(!is_account_menu_activation(&PointerEventKind::Release {
            button: 272,
            serial: 1,
            time: 0,
        }));
        assert!(!is_account_menu_activation(&PointerEventKind::Press {
            button: 273,
            serial: 1,
            time: 0,
        }));
    }

    #[test]
    fn account_menu_is_disabled_when_dock_is_hidden() {
        assert!(account_menu_enabled(false, false));
        assert!(!account_menu_enabled(false, true));
        assert!(!account_menu_enabled(true, false));
    }

    #[test]
    fn account_button_input_region_is_empty_when_dock_is_hidden() {
        let config = crate::config::DockConfig {
            date_time_block_enabled: true,
            date_time_block_account_enabled: true,
            ..crate::config::DockConfig::default()
        };

        assert_eq!(account_input_region_bounds(&config, false), (0, 0, 0, 0));
        assert_ne!(account_input_region_bounds(&config, true), (0, 0, 0, 0));
    }

    #[test]
    fn account_button_hit_region_stays_within_the_time_column() {
        assert_eq!(
            account_button_bounds(384, 108, 0.5, 0, 24),
            (8, 46, 192, 32)
        );
        assert_eq!(
            account_button_bounds(384, 108, 0.5, -12, 24),
            (0, 46, 192, 32)
        );
        assert_eq!(
            account_button_bounds(384, 108, 0.5, 12, 24),
            (20, 46, 192, 32)
        );
        assert!(account_button_contains(384, 108, 0.5, 0, 24, 199.0, 77.0));
        assert!(!account_button_contains(384, 108, 0.5, 0, 24, 200.0, 50.0));
        assert!(!account_button_contains(384, 108, 0.5, 0, 24, 16.0, 78.0));
    }

    #[test]
    fn username_is_single_line_and_has_a_fallback() {
        assert_eq!(normalize_username("alice\nadmin"), "aliceadmin");
        assert_eq!(normalize_username(" \t"), "User");
        assert_eq!(normalize_username(&"x".repeat(40)).len(), 32);
    }

    #[test]
    fn bundled_account_avatar_is_a_valid_svg_asset() {
        let path = crate::find_dock_data_file("svg/user/avatar-default.svg")
            .expect("bundled account avatar should be installed with the SVG assets");
        let svg = std::fs::read(path).expect("bundled account avatar should be readable");
        assert!(crate::parse_svg(&svg, &resvg::usvg::Options::default()).is_ok());
    }
}
