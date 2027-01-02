//! Main interaction loop.
//!
//! Processes pointer proximity, fade timing, and popup auto-close logic.

pub mod click;
pub mod drag;
pub mod scroll;
pub mod timers;

pub use timers::{reset_all, update_timers};

use std::time::{Duration, Instant};

use crate::AppState;

/// Top-level coordinator for interaction state updates.
///
/// Called every frame from the main event loop. Updates timer state, evaluates
/// popup auto-close conditions, and adjusts fade targets for context menus and
/// window lists. Returns `true` if any UI layer changed and a redraw is needed.
///
/// # Interaction flow
/// 1. Read config parameters (timeouts, fade durations)
/// 2. Track pointer position relative to dock, popups, and menus
/// 3. Update timers based on motion and surface occupancy
/// 4. Evaluate hard close timeouts for context menu and window list
/// 5. Update fade animation targets
/// 6. Handle dock auto-hide/show transitions
pub fn update(state: &mut AppState, _scale_factor: f32, _layout: (i32, i32, i32, i32)) -> bool {
    // PARAMETERS from config:
    // ----------
    let hard_timeout = Duration::from_millis(state.config.hard_timeout);
    let menu_time_out = Duration::from_millis(state.config.context_menu_timeout);
    let menu_fade_time: f32 = state.config.context_menu_fade_in;
    // Keep configured shorter delays, but don't leave the window list lingering
    // for more than two seconds after the pointer leaves it.
    let list_time_out =
        Duration::from_millis(state.config.popup_timeout).min(Duration::from_secs(2));
    let list_fade_time: f32 = state.config.popup_fade_in;
    let auto_hide_enabled = state.config.auto_hide_enabled;
    let dock_time_out = Duration::from_millis(1000);
    let dock_time_delay_ms: u64 = 500;
    // ----------

    let mut layer_changed = false;
    layer_changed |= crate::app::user_menu::update_auto_hide(state, Instant::now());
    let cursor_moved = state.menu_state.cursor_moved;

    // State tracking flags
    let pointer_inside_dock = state.interaction.pointer_inside;

    // FIX (v1.5.5): Detect whether the pointer is over a popup using two methods:
    // 1. Surface-based: the compositor routed the event to the popup surface
    // 2. Geometry-based: the pointer position falls within the popup's bounds
    //
    // The geometry fallback is essential because some compositors (e.g., labwc)
    // route pointer events over subsurfaces to the parent surface, making
    // surface-based detection fail entirely. Without this fallback, the popup
    // never detects hover, cursor movement never triggers redraws, and the
    // highlight/freezing issues persist.
    //
    // Before this fix, only surface-based detection was used. When the compositor
    // routed events to the parent surface, on_window_list was always false, so
    // cursor movement over the popup didn't trigger redraws. The popup only updated
    // when PipeWire happened to capture a new frame — causing the highlight to freeze.
    let pointer_x = state.interaction.pointer_position.x;
    let pointer_y = state.interaction.pointer_position.y;

    // **FIX (v1.5.5)**: When the cursor is not on the dock, popup surface flags
    // are false and the geometry fallback is skipped. The pointer position is stale
    // when off-dock (no motion events), so checking geometry would incorrectly
    // report the cursor as still over the popup. The geometry fallback only runs
    // when the cursor is on the dock, where motion events keep the position current.
    if !pointer_inside_dock {
        state.menu_state.pointer_inside_popup = false;
        state.window_list_state.pointer_inside_popup = false;
    }

    let mut pointer_over_context_menu = state.menu_state.pointer_inside_popup;
    let mut pointer_over_window_list = state.window_list_state.pointer_inside_popup;

    // Geometry-based fallback: check if pointer is within any popup's bounds.
    // Only valid when the cursor is on the dock, because pointer position is stale
    // when off-dock (no motion events from the compositor).
    if pointer_inside_dock && (!pointer_over_context_menu || !pointer_over_window_list) {
        for dock in &state.docks {
            if !pointer_over_context_menu && state.menu_state.is_open {
                if let Some(ref popup) = dock.context_menu_popup {
                    let px = popup.position.0 as f64;
                    let py = popup.position.1 as f64;
                    let pw = popup.width as f64;
                    let ph = popup.height as f64;
                    if crate::app::dock_layout::pointer_in_surface_rect(
                        pointer_x as f32,
                        pointer_y as f32,
                        dock.width as f32,
                        &state.config.anchor,
                        (px as f32, py as f32, pw as f32, ph as f32),
                    ) {
                        pointer_over_context_menu = true;
                    }
                }
            }
            if !pointer_over_window_list && state.window_list_state.is_open {
                if let Some(ref popup) = dock.window_list_popup {
                    let px = popup.position.0 as f64;
                    let py = popup.position.1 as f64;
                    let pw = popup.width as f64;
                    let ph = popup.height as f64;
                    if crate::app::dock_layout::pointer_in_surface_rect(
                        pointer_x as f32,
                        pointer_y as f32,
                        dock.width as f32,
                        &state.config.anchor,
                        (px as f32, py as f32, pw as f32, ph as f32),
                    ) {
                        pointer_over_window_list = true;
                    }
                }
            }
        }
    }

    let on_context_menu = state.menu_state.is_open && pointer_over_context_menu;

    // Window list state
    let window_list_target = state
        .window_list_state
        .target_app_id
        .as_deref()
        .unwrap_or_default();
    let window_count = state.window_count_for_app(window_list_target);

    let on_window_list =
        state.window_list_state.is_open && window_count > 0 && pointer_over_window_list;

    // Pointer on dock check
    let on_dock = pointer_inside_dock && !on_context_menu && !on_window_list;

    if state.menu_state.just_opened {
        timers::reset_all(state);

        for dock in &mut state.docks {
            dock.menu_fade.duration_secs = menu_fade_time;
            dock.menu_fade.show();
        }

        state.menu_state.just_opened = false;
    }

    // Mouse dragging state
    let is_active_drag = state.is_dragging
        || state.dragged_app_id.is_some()
        || state.dnd_state.current_offer.is_some();

    // --- TRACKING TIMERS ---
    let elapsed = timers::update_timers(
        state,
        cursor_moved,
        is_active_drag,
        on_dock,
        on_context_menu,
        on_window_list,
    );

    // Evaluate Hard Close Timeouts
    let no_motion_timed_out = elapsed.no_motion >= hard_timeout;
    let dock_timed_out = elapsed.dock >= hard_timeout;
    let context_menu_timed_out = elapsed.context_menu >= hard_timeout;
    let window_list_timed_out = elapsed.window_list >= hard_timeout;

    // **FIX (v1.5.5)**: Border-based closing for window list popup.
    // Track entry using geometry-based detection so all borders work, not just
    // the bottom border (which is the only one sending Wayland Enter events).
    if state.window_list_state.is_open
        && pointer_over_window_list
        && state.window_list_state.entry_count == 0
    {
        state.window_list_state.entry_count = 1;
    }
    // When the cursor leaves the popup area, close it — but only after the
    // cursor has entered at least once. The first entry keeps it open;
    // when the cursor leaves (entry_count >= 1), the popup closes immediately.
    let window_list_border_close = state.window_list_state.is_open
        && !pointer_over_window_list
        && state.window_list_state.entry_count >= 1;

    // Context menu timers rules
    if state.menu_state.is_open && (no_motion_timed_out || dock_timed_out || context_menu_timed_out)
    {
        layer_changed |= state.request_context_menu_close();
    }

    // Window list close rules: border-based close OR hard timeouts
    if state.window_list_state.is_open
        && (window_list_border_close
            || no_motion_timed_out
            || dock_timed_out
            || window_list_timed_out)
    {
        layer_changed |= state.request_window_list_close();
        // **FIX (v1.5.5)**: Reset entry count when closing so the next
        // open starts fresh.
        state.window_list_state.entry_count = 0;
    }

    // Context Menu Fade Target Update
    if state.menu_state.is_open && !state.menu_state.items.is_empty() {
        // A popup must not fade merely because the pointer is on the popup
        // rather than the parent dock surface. Hard timeouts still win so a
        // stale open state cannot survive indefinitely. Once a close request
        // sets the fade target to zero, keep that target authoritative until
        // finalize_popup_closures() clears the logical popup state.
        let hard_close = no_motion_timed_out || dock_timed_out || context_menu_timed_out;
        let close_requested = state
            .docks
            .iter()
            .any(|dock| dock.menu_fade.target_alpha <= dock.menu_fade.min_alpha + f32::EPSILON);
        let fading_out = close_requested
            || hard_close
            || (!on_context_menu
                && (elapsed.no_motion >= menu_time_out
                    || elapsed.dock >= menu_time_out
                    || elapsed.context_menu >= menu_time_out));

        let menu_visible_target = !fading_out;

        for dock in &mut state.docks {
            dock.menu_fade.duration_secs = menu_fade_time;
            let was_target_visible = dock.menu_fade.target_alpha > 0.0;
            dock.menu_fade.set_visible(menu_visible_target);
            if was_target_visible != menu_visible_target {
                layer_changed = true;
            }
        }
    } else {
        for dock in &mut state.docks {
            dock.menu_fade.set_visible(false);
        }
    }

    // Window List Fade Target Update
    if state.window_list_state.is_open {
        // **FIX (v1.5.5)**: Border-based close is a hard close condition.
        let hard_close = no_motion_timed_out
            || dock_timed_out
            || window_list_timed_out
            || window_list_border_close;
        let close_requested = state.docks.iter().any(|dock| {
            dock.window_list_fade.target_alpha <= dock.window_list_fade.min_alpha + f32::EPSILON
        });
        let window_fading_out = close_requested
            || hard_close
            || (!on_window_list
                && (elapsed.no_motion >= list_time_out
                    || elapsed.dock >= list_time_out
                    || elapsed.window_list >= list_time_out));

        let window_visible_target = !window_fading_out && window_count > 0;

        for dock in &mut state.docks {
            dock.window_list_fade.duration_secs = list_fade_time;
            let was_target_visible = dock.window_list_fade.target_alpha > 0.0;
            dock.window_list_fade.set_visible(window_visible_target);
            if was_target_visible != window_visible_target {
                layer_changed = true;
            }
        }

        // Keep logical popup state until the fade reaches zero. This preserves
        // the target geometry for the entire fade and avoids recreate/flicker loops.
    } else {
        for dock in &mut state.docks {
            dock.window_list_fade.set_visible(false);
        }
    }

    // **FIX**: Detect pointer position changes independently of Wayland motion events.
    // The compositor may batch or delay motion events, causing the highlight to lag
    // by up to 1 second. By comparing the current pointer position with the last known
    // position, we trigger a redraw immediately when the cursor moves over the window
    // list popup, regardless of whether cursor_moved was set by a Wayland event.
    let pointer_moved = state.interaction.pointer_position.x
        != state.interaction.last_pointer_position.x
        || state.interaction.pointer_position.y != state.interaction.last_pointer_position.y;
    if pointer_moved {
        state.interaction.last_pointer_position = state.interaction.pointer_position;
        if on_window_list {
            layer_changed = true;
        }
    }
    // Also respect the cursor_moved flag from Wayland events as a fallback.
    if cursor_moved && on_window_list {
        layer_changed = true;
    }
    state.menu_state.cursor_moved = false;

    // --- AUTO-HIDE STATE ENGINE ---
    // When auto-hide is disabled in config, keep the dock fully visible and
    // clickable at all times — skip the fade animation and input region shrink.
    if state.dock_manually_hidden {
        state.hide_state.hide_timer = None;
        if state.hide_state.current_alpha != 0.0 || state.hide_state.target_alpha != 0.0 {
            state.hide_state.current_alpha = 0.0;
            state.hide_state.target_alpha = 0.0;
            state.hide_state.mode = crate::graphics::hide::Mode::Hidden;
            layer_changed = true;
        }
    } else if auto_hide_enabled {
        let pointer_near_edge = state.interaction.is_pointer_near;
        let auto_hide_timed_out = elapsed.no_motion >= dock_time_out;

        if is_active_drag {
            if state.hide_state.is_fully_hidden()
                || state.hide_state.mode == crate::graphics::hide::Mode::Hiding
            {
                state.hide_state.show();
                layer_changed = true;
            }
            state.hide_state.hide_timer = None;
        } else if pointer_near_edge && !auto_hide_timed_out {
            if state.hide_state.is_fully_hidden()
                || state.hide_state.mode == crate::graphics::hide::Mode::Hiding
            {
                state.hide_state.show();
                layer_changed = true;
            }
        } else if pointer_inside_dock && !auto_hide_timed_out {
            state.hide_state.hide_timer = None;
        } else {
            state.hide_state.start_hide_timer();
            state.hide_state.update_timer(dock_time_delay_ms);
        }

        if state.hide_state.tick() {
            layer_changed = true;
        }
    } else {
        // Auto-hide disabled: ensure dock stays fully visible
        if !state.hide_state.is_fully_visible() {
            state.hide_state.show();
            layer_changed = true;
        }
        state.hide_state.hide_timer = None;
    }

    layer_changed |= crate::app::user_menu::close_if_dock_hidden(state);

    // Animate popup fade alphas toward their targets
    for dock in &mut state.docks {
        if dock.menu_fade.tick() {
            layer_changed = true;
        }
        if dock.window_list_fade.tick() {
            layer_changed = true;
        }
    }

    layer_changed
}

/// Returns the next account-menu auto-hide deadline for the main event loop.
///
/// The loop uses this duration to wake at the leave timeout without keeping a
/// render animation active while the pointer is outside the popup.
pub fn user_menu_auto_hide_remaining(state: &AppState) -> Option<Duration> {
    crate::app::user_menu::auto_hide_remaining(state, Instant::now())
}
