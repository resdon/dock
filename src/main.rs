//! Dock application entry point.
//!
//! Initializes all subsystems (Wayland, GPU, PipeWire, D-Bus) and runs the main
//! event loop that drives input processing, state updates, and frame rendering.

use library::init::{initialize_app, AppContext};
use std::sync::Arc;

// Tracy profiling zones — only active when built with `--features tracy`.
// **FIX (v1.5.5)**: Added Tracy zone instrumentation to the main event loop
// for CPU timeline profiling. Each zone corresponds to a major loop phase.
// Uses the `span!` macro which creates a scoped span that ends on drop.

/// Application entry point.
///
/// # Initialization order
/// 1. Wayland connection and app state (via `init.rs`)
/// 2. GPU rendering via wgpu-api — falls back to CPU rendering
/// 3. PipeWire screen capture service with xdg-desktop-portal
/// 4. Background monitor task for dynamic window detection
/// 5. Main event loop (~60 FPS)
fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Keep normal startup quiet; RUST_LOG can opt into additional diagnostics.
    library::error::init_tracing("warn");

    // DHAT heap profiler — only active when built with `--features dhat-heap`.
    // **FIX (v1.5.5)**: Added DHAT profiler for allocation pattern analysis.
    // Writes dhat-heap.json on exit for viewing in the DHAT web viewer.
    #[cfg(feature = "dhat-heap")]
    let _profiler = dhat::Profiler::new_heap();

    // Catch panics and print the location so crashes can be diagnosed
    std::panic::set_hook(Box::new(|info| {
        if let Some(location) = info.location() {
            eprintln!(
                "[PANIC] {}:{}:{}",
                location.file(),
                location.line(),
                location.column()
            );
        }
        if let Some(msg) = info.payload().downcast_ref::<&str>() {
            eprintln!("[PANIC] Message: {}", msg);
        } else if let Some(msg) = info.payload().downcast_ref::<String>() {
            eprintln!("[PANIC] Message: {}", msg);
        }
    }));

    // Initialize application state and event queue via init.rs
    let context = initialize_app()?;
    let AppContext {
        mut state,
        mut event_queue,
        qh,
        mut badge_rx,
        mut tray_rx,
        system_bar_rx,
        audio_rx,
        bluetooth_rx,
        rclone_rx,
        process_rx,
        background_apps_rx,
    } = context;

    // Keep the tokio runtime for GPU init, PipeWire and other async tasks
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| format!("Failed to create tokio runtime: {}", e))?;

    // GPU rendering via wgpu-api — initializes the Vulkan device and queue used by
    // the dock and popup renderers.
    match rt.block_on(wgpu_api::Renderer::new()) {
        Ok(renderer) => {
            state.gpu_context = Some(renderer);
            state.gpu_available = true;
        }
        Err(e) => {
            eprintln!("[main] GPU renderer unavailable; dock rendering is disabled: {e}");
            state.gpu_available = false;
        }
    }

    // Initialize PipeWire window capture service for the window list popup.
    //
    // The service captures live video frames from all open Wayland windows via
    // XDG Desktop Portal. Each window gets a dedicated stream thread that
    // continuously receives video buffers. The capture runs in the background
    // so the dock shows immediately even when the portal is slow to respond.
    //
    // Two tokio tasks are spawned:
    // 1. `init_capture_service` — one-time capture of all windows on startup
    // 2. `start_monitor_inner` — background monitor that adds/removes streams
    //    when windows open/close (reacts to probe_signal notifications)
    let pipewire_service =
        std::sync::Arc::new(library::services::pipewire_capture::PipewireCaptureService::new());
    let mut pipewire_init_task = None;
    let mut pipewire_monitor_task = None;
    let mut pipewire_shutdown_connection = None;
    pipewire_service.set_scale_factor(state.config.pipewire_scale_factor);
    let max_windows = 20;
    let capture_disabled = window_capture_disabled_from_setting(
        std::env::var("DOCK_DISABLE_WINDOW_CAPTURE").ok().as_deref(),
    );
    if capture_disabled {
        tracing::warn!("PipeWire window capture is disabled by DOCK_DISABLE_WINDOW_CAPTURE=1");
    }
    let (connection, desktop) = if capture_disabled {
        (None, None)
    } else {
        rt.block_on(async {
            use zbus::Proxy;
            let connection = match zbus::Connection::session().await {
                Ok(c) => c,
                Err(error) => {
                    pipewire_service.mark_failed(format!("session bus connection failed: {error}"));
                    return (None, None);
                }
            };
            let desktop = match Proxy::new(
                &connection,
                "org.freedesktop.portal.Desktop",
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.portal.ScreenCast",
            )
            .await
            {
                Ok(d) => d,
                Err(error) => {
                    pipewire_service
                        .mark_failed(format!("portal proxy connection failed: {error}"));
                    return (None, None);
                }
            };
            (Some(connection), Some(desktop))
        })
    };
    // Store the service in AppState so the render thread can access frames.
    state.pipewire_capture = Some(pipewire_service.clone());

    // Populate the window_ids map BEFORE starting PipeWire capture.
    // init_capture_service reads from this map to bind streams to stable
    // Wayland window IDs. If the map is empty, all streams get window_id=None,
    // forcing fragile title-based matching and causing frames to show for
    // the wrong app.
    {
        let pw = pipewire_service.clone();
        let mut window_ids: Vec<(String, u32)> = state
            .windows
            .iter()
            .filter_map(|(id, win)| {
                if win.title.is_empty() {
                    None
                } else {
                    Some((win.title.clone(), id.0.protocol_id()))
                }
            })
            .collect();
        window_ids
            .sort_by(|(a_title, a_id), (b_title, b_id)| a_title.cmp(b_title).then(a_id.cmp(b_id)));
        pw.update_window_ids(&window_ids);
    }

    // Start PipeWire capture and monitor in the background.
    // `init_capture_service` captures all windows once on startup.
    // `start_monitor_inner` runs indefinitely, reacting to window create/destroy events.
    if let (Some(conn), Some(dsk)) = (connection, desktop) {
        pipewire_shutdown_connection = Some(conn.clone());
        let init_service = pipewire_service.clone();
        let init_conn = conn.clone();
        let init_dsk = dsk.clone();
        pipewire_init_task = Some(rt.spawn(async move {
            if let Err(error) = library::services::pipewire_capture::init_capture_service(
                &init_service,
                &init_conn,
                &init_dsk,
                max_windows,
            )
            .await
            {
                init_service.mark_failed(error.to_string());
            }
        }));
        let monitor_service = pipewire_service.clone();
        pipewire_monitor_task = Some(rt.spawn(async move {
            library::services::pipewire_capture::start_monitor_inner(
                &monitor_service,
                conn,
                dsk,
                max_windows,
            )
            .await;
        }));
    }

    // Sample this process off-thread by default; the interval can be tuned or
    // telemetry disabled with the documented DOCK_RESOURCE_* environment vars.
    library::services::resource_monitor::start_resource_monitor();
    library::services::cpu_profiler::start();

    // FIX (v1.5.5): Frame scheduler enforces 75 FPS animation limit and eliminates
    // unnecessary redraws by tracking whether visual content actually changed.
    let mut frame_scheduler = library::frame_scheduler::FrameScheduler::new();
    let mut control_socket =
        match library::dock_control::DockControlSocket::bind_for_current_process() {
            Ok(socket) => Some(socket),
            Err(error) => {
                tracing::warn!(%error, "Dock settings restart control is unavailable");
                None
            }
        };

    // --- MAIN EVENT LOOP ---
    let mut restart_after_shutdown = false;
    'main_loop: loop {
        if pipewire_init_task
            .as_ref()
            .is_some_and(tokio::task::JoinHandle::is_finished)
        {
            if let Some(task) = pipewire_init_task.take() {
                if let Err(error) = rt.block_on(task) {
                    pipewire_service
                        .mark_failed(format!("capture initialization task failed: {error}"));
                }
            }
        }
        if pipewire_monitor_task
            .as_ref()
            .is_some_and(tokio::task::JoinHandle::is_finished)
        {
            if let Some(task) = pipewire_monitor_task.take() {
                let message = match rt.block_on(task) {
                    Ok(()) => "PipeWire monitor task stopped unexpectedly".to_owned(),
                    Err(error) => format!("PipeWire monitor task failed: {error}"),
                };
                pipewire_service.mark_failed(message);
            }
        }

        let screen_grid_revision_before_dispatch = state.desktop_file_grid.revision;
        // 1. INPUT: Dispatch Wayland socket events from event queue
        #[cfg(feature = "tracy")]
        let _zone_wayland = tracy_client::span!("Wayland Events");
        {
            let _cpu_scope = library::services::cpu_profiler::scope(
                library::services::cpu_profiler::Phase::WaylandDispatch,
            );
            if let Err(_e) = event_queue.dispatch_pending(&mut state) {
                break;
            }
        }
        if state.launch_manager.poll() {
            state.needs_redraw = true;
            frame_scheduler.mark_content_changed();
        }
        if state
            .pipewire_capture
            .as_ref()
            .is_some_and(|service| service.take_frame_ready_notification())
        {
            state.needs_redraw = true;
            frame_scheduler.mark_content_changed();
        }
        if state.desktop_file_grid.revision != screen_grid_revision_before_dispatch {
            state.needs_redraw = true;
            frame_scheduler.mark_content_changed();
        }

        // 2. DOMAIN EVENTS: consume the queued listener events through the
        // temporary compatibility projection. This will later become the
        // resolver -> registry pipeline.
        #[cfg(feature = "tracy")]
        let _zone_domain = tracy_client::span!("Domain Events");
        {
            let _cpu_scope = library::services::cpu_profiler::scope(
                library::services::cpu_profiler::Phase::DomainEvents,
            );
            if state.process_pending_events() {
                state.needs_redraw = true;
                frame_scheduler.mark_content_changed();
            }
        }
        // If a Wayland/configure/domain event already requested a complete
        // frame, a simultaneous status update must not downgrade it to a
        // sidecar-only render.
        let full_redraw_was_already_pending = state.needs_redraw;
        mark_pending_redraw(&mut frame_scheduler, full_redraw_was_already_pending);

        // 3. INTERACTION: Re-enabled for click handling
        let is_near = state.check_dock_proximity();
        state.interaction.is_pointer_near = is_near;

        // 4. STATE UPDATE: Drain background channels (Icons & DBus) & update flags
        let background_updates_cpu = library::services::cpu_profiler::scope(
            library::services::cpu_profiler::Phase::BackgroundUpdates,
        );
        let mut state_changed = false;
        let mut status_sidebars_only = false;
        if state.process_loaded_icons() {
            state_changed = true;
        }
        if state.desktop_file_grid.poll_updates() {
            state_changed = true;
        }

        while let Ok(update) = badge_rx.try_recv() {
            state.emit_event(library::events::DomainEvent::Badge(
                library::events::BadgeEvent::Update(update),
            ));
            state_changed = true;
        }

        while let Ok(snapshot) = tray_rx.try_recv() {
            if state.apply_tray_snapshot(snapshot) {
                status_sidebars_only = true;
            }
        }

        let mut latest_background_apps = None;
        while let Ok(snapshot) = background_apps_rx.try_recv() {
            latest_background_apps = Some(snapshot);
        }
        if let Some(snapshot) = latest_background_apps {
            if state.apply_background_apps(snapshot) {
                state_changed = true;
            }
        }

        // Consume only the newest status-bar snapshot. The sampler runs off
        // the Wayland thread and emits only when displayed values change.
        let mut latest_system_bar = None;
        while let Ok(snapshot) = system_bar_rx.try_recv() {
            latest_system_bar = Some(snapshot);
        }
        if let Some(snapshot) = latest_system_bar {
            let mut snapshot = snapshot;
            if state.keyboard_layout_from_wayland {
                snapshot.keyboard_layout = state.system_bar.keyboard_layout.clone();
            }
            if state.system_bar != snapshot {
                state.system_bar = snapshot;
                for dock in &mut state.docks {
                    dock.status_strip_rendered = false;
                }
                // The bottom status strip is intentionally independent from
                // the dock fade and remains fully opaque while the dock is hidden.
                // Redraw it even during auto-hide so rates/time do not go stale.
                // This is a sidecar-only invalidation; don't rerender app icons.
                status_sidebars_only = true;
            }
        }
        if state.keyboard_layout_changed {
            state.keyboard_layout_changed = false;
            status_sidebars_only = true;
        }

        let mut latest_audio = None;
        while let Ok(snapshot) = audio_rx.try_recv() {
            latest_audio = Some(snapshot);
        }
        if let Some(snapshot) = latest_audio {
            if state.audio_snapshot != snapshot {
                state.audio_snapshot = snapshot;
                for dock in &mut state.docks {
                    dock.status_strip_rendered = false;
                }
                // Refresh the always-visible player card even when its mixer
                // popup is closed, without repainting the app icon row.
                status_sidebars_only = true;
                if state.audio_panel_open && !state.hide_state.is_fully_hidden() {
                    state_changed = true;
                }
                if state.window_list_state.is_open && !state.hide_state.is_fully_hidden() {
                    state_changed = true;
                }
            }
        }

        let mut latest_bluetooth = None;
        while let Ok(snapshot) = bluetooth_rx.try_recv() {
            latest_bluetooth = Some(snapshot);
        }
        if let Some(snapshot) = latest_bluetooth {
            if state.bluetooth_snapshot != snapshot {
                state.bluetooth_snapshot = snapshot;
                for dock in &mut state.docks {
                    dock.status_strip_rendered = false;
                }
                status_sidebars_only = true;
                if state.bluetooth_panel_open && !state.hide_state.is_fully_hidden() {
                    state_changed = true;
                }
            }
        }

        let mut latest_rclone = None;
        while let Ok(snapshot) = rclone_rx.try_recv() {
            latest_rclone = Some(snapshot);
        }
        if let Some(snapshot) = latest_rclone {
            if state.rclone_snapshot != snapshot {
                state.rclone_snapshot = snapshot;
                if state.rclone_panel_open && !state.hide_state.is_fully_hidden() {
                    state_changed = true;
                }
                let page_count = state.rclone_snapshot.mounts.len().div_ceil(8);
                state.rclone_page = state.rclone_page.min(page_count.saturating_sub(1));
            }
        }

        let mut latest_processes = None;
        while let Ok(snapshot) = process_rx.try_recv() {
            latest_processes = Some(snapshot);
        }
        if let Some(snapshot) = latest_processes {
            if state.process_snapshot != snapshot {
                state.process_snapshot = snapshot;
                if state.process_panel_open && !state.hide_state.is_fully_hidden() {
                    state_changed = true;
                }
                let page_count = state.process_snapshot.processes.len().div_ceil(8);
                state.process_page = state.process_page.min(page_count.saturating_sub(1));
            }
        }
        drop(background_updates_cpu);

        if state_changed || status_sidebars_only {
            state.needs_redraw = true;
            frame_scheduler.mark_content_changed();
        }
        if state_changed || full_redraw_was_already_pending {
            // A domain/UI event or earlier Wayland configure may have changed
            // application-row content as well.
            status_sidebars_only = false;
        }

        // 5. INTERACTION/ANIMATION: interaction decides the new targets first;
        // then each animation clock is advanced exactly once.  Advancing fades
        // before interaction used to leave a newly-started fade waiting for the
        // next polling cycle and could make popups appear frozen.
        let interaction_animation_cpu = library::services::cpu_profiler::scope(
            library::services::cpu_profiler::Phase::InteractionAndAnimation,
        );
        #[cfg(feature = "tracy")]
        let _zone_animation = tracy_client::span!("Animation Update");
        state.update_focus_timer();

        let mut frame_advanced = false;

        // Missing icons use a static fallback frame. Icon loading is background
        // work and must never turn the main thread into a periodic animation loop.

        let mut animated_apps_changed = false;
        for (app_id, anim) in state.animations.iter_mut() {
            if anim.update() {
                if let Some(frame) = anim.current_frame() {
                    // Store animated icon frames as shared bytes for GPU uploads.
                    state.icon_cache.insert(
                        app_id.clone(),
                        (Arc::from(frame.rgba.as_slice()), frame.width),
                    );
                    animated_apps_changed = true;
                }
            }
        }
        if animated_apps_changed {
            frame_advanced = true;
            state.needs_redraw = true;
            frame_scheduler.mark_content_changed();
            status_sidebars_only = false;
        }

        // --- HOVER & MENU STATE / TARGET UPDATE --- Re-enabled for clicks
        let total_items = state.apps_in_dock_len_cached() as i32;
        if state.sync_dock_surface_width(total_items as usize) {
            status_sidebars_only = false;
        }

        // Advance hide/show and popup lifecycle state transitions.
        state.update_animations(&qh);
        if state.finalize_popup_closures() {
            state.needs_redraw = true;
            frame_scheduler.mark_content_changed();
            status_sidebars_only = false;
        }

        let menu_fade_animating = state.docks.iter().any(|dock| {
            (dock.menu_fade.current_alpha - dock.menu_fade.target_alpha).abs() > f32::EPSILON
                && !dock.menu_fade.is_fully_hidden()
        });
        let window_list_fade_animating = state.docks.iter().any(|dock| {
            (dock.window_list_fade.current_alpha - dock.window_list_fade.target_alpha).abs()
                > f32::EPSILON
                && !dock.window_list_fade.is_fully_hidden()
        });

        // Interaction for click handling — re-enabled
        let scale_factor = state.scale_factor as f32;
        let vertical_dock = library::app::dock_layout::is_vertical(&state.config.anchor);
        let screen_width = state
            .docks
            .first()
            .map(|dock| {
                if vertical_dock {
                    dock.height as i32
                } else {
                    dock.width as i32
                }
            })
            .unwrap_or(state.width);

        let dock_height = state.config.dock_height as i32;
        let box_size = state.config.icon_size as i32;
        let spacing = state.config.spacing as i32;
        let calculated_width = (total_items * box_size + (total_items + 1) * spacing).min(800);
        let start_offset_x = if screen_width > calculated_width {
            (screen_width - calculated_width) / 2
        } else {
            0
        };

        let proximity_changed = {
            let _cpu_scope = library::services::cpu_profiler::scope(
                library::services::cpu_profiler::Phase::InteractionUpdate,
            );
            library::interaction::update(
                &mut state,
                scale_factor,
                (dock_height, box_size, spacing, start_offset_x),
            )
        };

        if proximity_changed {
            // **FIX (v1.5.5)**: Only set needs_redraw for hover state changes
            // (icon entered/left), not for every interaction::update() call.
            // The compositor sends pointer events continuously, and interaction::update()
            // may return true for timer/fade ticks even during idle. Without this guard,
            // the render loop spins at ~800 FPS.
            let hover_changed =
                state.interaction.hovered_icon != state.interaction.last_hovered_icon;
            if hover_changed {
                state.interaction.last_hovered_icon = state.interaction.hovered_icon;
                state.needs_redraw = true;
                frame_scheduler.mark_content_changed();
            }
            // **FIX**: interaction::update() can return true for click events that
            // toggle popups (Bluetooth, context menu, etc.) without changing the hover
            // icon. In that case, needs_redraw is set by the click handler, but
            // mark_content_changed() was never called, so the frame scheduler would
            // skip the draw. Mark content changed whenever proximity_changed is true
            // and needs_redraw was set, to ensure popup toggles render immediately.
            if state.needs_redraw {
                frame_scheduler.mark_content_changed();
            }
            // **FIX**: When the cursor moves over the window list popup, trigger a redraw
            // so set_active_row() is called and the PipeWire active stream updates. Check
            // both cursor_moved (from Wayland events) and pointer position changes (detected
            // in interaction::update) since the compositor may not send motion events.
            let pointer_moved = state.interaction.pointer_position.x
                != state.interaction.last_pointer_position.x
                || state.interaction.pointer_position.y
                    != state.interaction.last_pointer_position.y;
            if state.window_list_state.is_open
                && (state.window_list_state.cursor_moved || pointer_moved)
            {
                state.needs_redraw = true;
                frame_scheduler.mark_content_changed();
            }
            status_sidebars_only = false;
        }

        // **FIX (v1.5.5)**: Tick GPU animation counters each loop iteration so they
        // decay even when the render path is skipped by the frame scheduler.
        library::app::dock::tick_gpu_animations();

        // **FIX (v1.5.5)**: When the Bluetooth popup is open and scanning, the
        // radar animation needs continuous redraws even though the snapshot hasn't
        // changed. Without this, the radar animation freezes because the frame
        // scheduler skips renders when no content change is detected.
        let bluetooth_scanning_active =
            state.bluetooth_panel_open && state.bluetooth_snapshot.discovering;
        if bluetooth_scanning_active {
            state.needs_redraw = true;
            status_sidebars_only = false;
        }

        // FIX (v1.5.5): Frame scheduler enforces 75 FPS animation limit and tracks
        // whether visual content actually changed. This replaces the previous logic
        // that ran at up to ~125 FPS (8ms poll timeout) whenever needs_redraw was true.
        let animations_active = menu_fade_animating
            || window_list_fade_animating
            || bluetooth_scanning_active
            || animated_apps_changed
            || state.bounce_app_id.is_some()
            || state.click_app_id.is_some()
            || state.minimize_app_id.is_some();
        frame_scheduler.set_animations_active(animations_active);
        drop(interaction_animation_cpu);

        // 6. RENDER: Pass visual snapshot to render functions.
        // The first committed buffer is mandatory for every configured surface;
        // popup-only animation must never suppress initial dock presentation.
        #[cfg(feature = "tracy")]
        let _zone_render = tracy_client::span!("Render");
        // **FIX (v1.5.5)**: Check both current_buffer (SHM path) and
        // first_gpu_buffer_committed (DMABUF path) to determine if the
        // initial frame has been rendered. Without this, the GPU path never
        // sets current_buffer, so initial_dock_frame_due stays true forever.
        let initial_dock_frame_due = state.docks.iter().any(|dock| {
            dock.configured && dock.current_buffer.is_none() && !dock.first_gpu_buffer_committed
        });

        // FIX (v1.5.5): Use frame scheduler to decide whether to render.
        // Content changes trigger immediate render; animation-driven redraws
        // are capped at 75 FPS. When nothing changed, the draw is skipped entirely.
        let needs_any_redraw = frame_advanced
            || state.needs_redraw
            || initial_dock_frame_due
            || menu_fade_animating
            || window_list_fade_animating;

        // **FIX (v1.5.5)**: initial_dock_frame_due should NOT bypass the frame
        // scheduler. If the scheduler skips a render, the initial buffer will be
        // drawn on the next wakeup. Bypassing caused ~800 FPS spinning because
        // current_buffer was never set (draw was skipped), so initial_dock_frame_due
        // stayed true forever, creating an infinite render loop.
        if initial_dock_frame_due {
            frame_scheduler.mark_content_changed();
        }
        let should_draw = frame_scheduler.should_render(needs_any_redraw);

        if should_draw {
            #[cfg(feature = "tracy")]
            let _zone_draw = tracy_client::span!("Draw");
            // Popup fades are independent subsurfaces. Once a main-dock buffer
            // exists, menu/window-list fades can present independently. Before
            // that first buffer, always render the complete dock surface.
            let popup_only_animation = !initial_dock_frame_due
                && !frame_advanced
                && !full_redraw_was_already_pending
                && !proximity_changed
                && !animated_apps_changed
                && (menu_fade_animating || window_list_fade_animating);
            state.draw(&qh, !popup_only_animation && !status_sidebars_only);
            frame_scheduler.on_frame_rendered();
            // **FIX (v1.5.5)**: Clear needs_redraw after drawing to prevent
            // the render loop from spinning at ~9,440 FPS. The flag was only
            // ever set to true, never cleared, so once set it stayed true forever.
            state.needs_redraw = false;
            library::services::resource_monitor::increment_frame_counter();
            let _ = state.connection.flush();
        }

        // 6. POLL: sleep until Wayland input, a timer, or the next actual
        // animation frame.  When idle, sleep longer to reduce CPU usage.
        // FIX (v1.5.5): Use frame scheduler to compute the optimal poll timeout.
        // This replaces the fixed 8ms timeout that allowed ~125 FPS spinning.
        let _poll_cpu =
            library::services::cpu_profiler::scope(library::services::cpu_profiler::Phase::Poll);
        #[cfg(feature = "tracy")]
        let _zone_poll = tracy_client::span!("Poll");
        let waiting_for_layer_configure =
            state.docks.is_empty() || state.docks.iter().any(|dock| !dock.configured);
        let mut timeout_ms: i32 = if waiting_for_layer_configure {
            // Wait for layer configure — don't render yet
            16
        } else {
            // FIX (v1.5.5): Frame scheduler determines the timeout based on:
            // - Content changes: immediate wakeup
            // - Active animations: time until next frame at 75 FPS
            // - Idle: 1 second sleep
            frame_scheduler.poll_timeout(needs_any_redraw, animations_active)
        };
        if let Some(launch_timeout) = state.launch_manager.next_timeout() {
            timeout_ms = timeout_ms.min(launch_timeout.as_millis().min(i32::MAX as u128) as i32);
        }
        if let Some(user_menu_timeout) = library::interaction::user_menu_auto_hide_remaining(&state)
        {
            timeout_ms =
                timeout_ms.min(user_menu_timeout.as_millis().clamp(1, i32::MAX as u128) as i32);
        }

        // Keep wakeups responsive while popup fades are in progress.
        if menu_fade_animating || window_list_fade_animating {
            timeout_ms = timeout_ms.min(16);
        }

        let frame_ready_fd = state
            .pipewire_capture
            .as_ref()
            .and_then(|service| service.frame_ready_fd());
        let control_fd = control_socket
            .as_ref()
            .map(library::dock_control::DockControlSocket::raw_fd);
        let browser_tabs_fd = state
            .browser_tabs_bridge
            .as_ref()
            .map(library::services::browser_tabs::BrowserTabsBridge::raw_fd);
        let launch_fd = state.launch_manager.wake_fd();
        if launch_fd.is_none() {
            timeout_ms = timeout_ms.min(100);
        }
        if frame_ready_fd.is_none()
            && state.pipewire_capture.as_ref().is_some_and(|service| {
                service
                    .window_list_open
                    .load(std::sync::atomic::Ordering::Acquire)
            })
        {
            // Keep frame updates responsive if eventfd creation was unavailable.
            timeout_ms = timeout_ms.min(100);
        }

        for anim in state.animations.values() {
            if anim.is_active {
                let ms = anim
                    .time_until_next_frame()
                    .as_millis()
                    .min(i32::MAX as u128) as i32;
                timeout_ms = timeout_ms.min(ms.max(0));
            }
        }

        let _ = state.connection.flush();
        if let Some(guard) = state.connection.prepare_read() {
            let raw_fd = std::os::unix::io::AsRawFd::as_raw_fd(&guard.connection_fd());
            let mut pfds = [
                libc::pollfd {
                    fd: raw_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: frame_ready_fd.unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: control_fd.unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: browser_tabs_fd.unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: launch_fd.unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let poll_fd_count = if launch_fd.is_some() {
                5
            } else if browser_tabs_fd.is_some() {
                4
            } else if control_fd.is_some() {
                3
            } else if frame_ready_fd.is_some() {
                2
            } else {
                1
            };

            // Safe wrapper around libc::poll with proper EINTR handling.
            // Retries on EINTR to avoid missing Wayland events.
            loop {
                let poll_res = unsafe { libc::poll(pfds.as_mut_ptr(), poll_fd_count, timeout_ms) };
                if poll_res == -1 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::Interrupted {
                        // EINTR: retry the poll
                        continue;
                    }
                    // Other errors: log and skip this iteration
                    tracing::warn!("poll failed: {}", err);
                    break;
                }
                if poll_res > 0 && (pfds[0].revents & libc::POLLIN) != 0 {
                    let _ = guard.read();
                }
                break;
            }
            if pfds[2].revents & libc::POLLIN != 0 {
                let requested = control_socket
                    .as_ref()
                    .and_then(|socket| socket.take_reconfigure_request().ok())
                    .unwrap_or(false);
                if requested {
                    drop(control_socket.take());
                    match spawn_reconfigured_dock() {
                        Ok(()) => {
                            restart_after_shutdown = true;
                            break 'main_loop;
                        }
                        Err(error) => {
                            tracing::error!(%error, "Failed to restart Dock after applying settings");
                            control_socket = library::dock_control::DockControlSocket::bind_for_current_process()
                                .map(Some)
                                .unwrap_or_else(|error| {
                                    tracing::error!(%error, "Failed to restore Dock settings control socket");
                                    None
                                });
                        }
                    }
                }
            }
            if pfds[3].revents & libc::POLLIN != 0
                && state
                    .browser_tabs_bridge
                    .as_mut()
                    .is_some_and(|bridge| bridge.drain_updates())
            {
                state.needs_redraw = true;
                frame_scheduler.mark_content_changed();
            }
            if pfds[4].revents & libc::POLLIN != 0 {
                state.launch_manager.drain_wakeup();
            }
        }
    }

    drop(state);
    drop(event_queue);
    drop(qh);
    drop(badge_rx);
    drop(tray_rx);
    drop(system_bar_rx);
    drop(audio_rx);
    drop(bluetooth_rx);
    drop(rclone_rx);
    drop(process_rx);
    drop(background_apps_rx);

    pipewire_service.request_shutdown();
    if let Some(task) = &pipewire_init_task {
        task.abort();
    }
    rt.block_on(async {
        if let Some(task) = pipewire_init_task {
            let _ = task.await;
        }
        if let Some(task) = pipewire_monitor_task {
            if let Err(error) = task.await {
                tracing::warn!(%error, "PipeWire monitor task exited during shutdown");
            }
        }
        pipewire_service
            .shutdown(pipewire_shutdown_connection.as_ref())
            .await;
    });

    if restart_after_shutdown {
        return Ok(());
    }
    Ok(())
}

fn spawn_reconfigured_dock() -> std::io::Result<()> {
    let executable = std::env::current_exe()?;
    std::process::Command::new(executable)
        .args(std::env::args_os().skip(1))
        .spawn()
        .map(|_| ())
}

fn window_capture_disabled_from_setting(setting: Option<&str>) -> bool {
    setting == Some("1")
}

fn mark_pending_redraw(
    frame_scheduler: &mut library::frame_scheduler::FrameScheduler,
    redraw_pending: bool,
) {
    if redraw_pending {
        frame_scheduler.mark_content_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::{mark_pending_redraw, window_capture_disabled_from_setting};

    #[test]
    fn pending_wayland_redraw_is_scheduled_immediately() {
        let mut scheduler = library::frame_scheduler::FrameScheduler::new();
        scheduler.set_continuous_render(false);
        scheduler.on_frame_rendered();

        mark_pending_redraw(&mut scheduler, true);

        assert!(scheduler.should_render(true));
    }

    #[test]
    fn no_pending_redraw_does_not_schedule_a_frame() {
        let mut scheduler = library::frame_scheduler::FrameScheduler::new();
        scheduler.set_continuous_render(false);
        scheduler.on_frame_rendered();

        mark_pending_redraw(&mut scheduler, false);

        assert!(!scheduler.should_render(true));
    }

    #[test]
    fn window_capture_is_disabled_only_by_explicit_one() {
        assert!(window_capture_disabled_from_setting(Some("1")));
        assert!(!window_capture_disabled_from_setting(None));
        assert!(!window_capture_disabled_from_setting(Some("0")));
        assert!(!window_capture_disabled_from_setting(Some("true")));
    }
}
