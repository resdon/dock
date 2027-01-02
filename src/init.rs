//! Dock application initialization module.
//!
//! Sets up all Wayland globals, background monitors, and the initial `AppState`.
//!
//! # Initialization order
//! 1. Background monitors (Unity badges, system tray, system bar, audio, Bluetooth, rclone, processes)
//! 2. Wayland connection and global registry
//! 3. Compositor, output, layer-shell, shm, seat bindings
//! 4. Font manager and icon cache
//! 5. `AppState` construction with all fields
//! 6. Optional protocol bindings (data device, toplevel manager, fractional scale)
//! 7. Layer surface creation for each output
//! 8. Roundtrip to dispatch initial layer-shell configure events

use crate::cache::persistence;
use crate::graphics::fade::FadeAnimation;
use crate::graphics::AutoHideState;
use crate::models::BadgeUpdate;
use crate::registry::SystemRegistry;
use crate::state::AppState;
use crate::types::*;

use smithay_client_toolkit::activation::ActivationState;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, Layer, LayerShell};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::{
    compositor::CompositorState, output::OutputState, registry::RegistryState, seat::SeatState,
    shm::Shm,
};

use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::wl_data_device_manager::WlDataDeviceManager;
use wayland_client::protocol::wl_subcompositor::WlSubcompositor;
use wayland_client::{Connection, QueueHandle};

use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1;

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Instant;

/// Context returned by `initialize_app()` containing all initialized state and channels.
///
/// Passed to `main()` to start the event loop.
pub struct AppContext {
    /// Main application state — Wayland, GPU, UI, and interaction state
    pub state: AppState,
    /// Wayland event queue for dispatching socket events
    pub event_queue: wayland_client::EventQueue<AppState>,
    /// Queue handle for creating new Wayland proxies
    pub qh: QueueHandle<AppState>,
    /// Receiver for Unity launcher badge updates (async)
    pub badge_rx: tokio::sync::mpsc::UnboundedReceiver<BadgeUpdate>,
    /// Receiver for system tray icon snapshots (async)
    pub tray_rx: tokio::sync::mpsc::UnboundedReceiver<crate::models::TraySnapshot>,
    /// Receiver for system bar snapshots (clock, keyboard, network rates)
    pub system_bar_rx: std::sync::mpsc::Receiver<crate::models::SystemBarSnapshot>,
    /// Receiver for audio player snapshots (PipeWire/WirePlumber via wpctl).
    ///
    /// The audio monitor thread (`dock-pipewire-audio`) polls `wpctl status`
    /// every 1.5s and sends snapshots only when they change. The main loop
    /// consumes these snapshots and triggers sidecar-only redraws.
    pub audio_rx: std::sync::mpsc::Receiver<crate::models::AudioSnapshot>,
    /// Receiver for Bluetooth device snapshots (BlueZ D-Bus)
    pub bluetooth_rx: std::sync::mpsc::Receiver<crate::models::BluetoothSnapshot>,
    /// Receiver for rclone mount snapshots
    pub rclone_rx: std::sync::mpsc::Receiver<crate::models::RcloneSnapshot>,
    /// Receiver for top process snapshots (CPU, memory)
    pub process_rx: std::sync::mpsc::Receiver<crate::models::ProcessSnapshot>,
    /// Receiver for detected background application icon snapshots.
    pub background_apps_rx: std::sync::mpsc::Receiver<Vec<crate::models::BackgroundApp>>,
}

/// Initialize the entire dock application and return the ready-to-run context.
///
/// # Returns
/// `AppContext` with all state, channels, and the Wayland event queue.
pub fn initialize_app() -> Result<AppContext, Box<dyn std::error::Error>> {
    let home = std::env::var("HOME").unwrap_or_default();
    let log_dir = PathBuf::from(format!("{}/.local/share/dock", home));
    let _ = fs::create_dir_all(&log_dir);

    // 1. Internal App Log Stream
    let app_log_path = log_dir.join("app.log");
    let mut app_logger = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&app_log_path)
        .expect("Failed to initialize app.log");

    writeln!(
        app_logger,
        "[{}] INFO: Dock application starting up.",
        Instant::now().elapsed().as_secs()
    )?;

    // 2. Startup icon indexing is background work. Do not run a periodic
    // mouse-position logger here: that 20 ms file-I/O loop is unrelated to the
    // dock and needlessly wakes a CPU core.

    crate::cache::icon_indexer::spawn_startup_indexer();

    let (badge_tx, badge_rx) = tokio::sync::mpsc::unbounded_channel();
    let (tray_tx, tray_rx) = tokio::sync::mpsc::unbounded_channel();
    let (tray_action_tx, tray_action_rx) = tokio::sync::mpsc::unbounded_channel();

    // Keep async D-Bus listeners alive on a single shared runtime instead of
    // spawning one runtime per listener (reduces background reactor overhead).
    thread::Builder::new()
        .name("dock-dbus-runtime".to_string())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    eprintln!("[init] Failed to create shared D-Bus runtime: {e}");
                    return;
                }
            };

            runtime.block_on(async move {
                tokio::spawn(async move {
                    if let Err(e) = crate::listeners::start_unity_dbus_listener(badge_tx).await {
                        eprintln!("[init] Unity D-Bus listener exited: {e:?}");
                    }
                });
                if let Err(e) =
                    crate::listeners::start_status_notifier_listener(tray_tx, tray_action_rx).await
                {
                    eprintln!("[init] Status notifier listener exited: {e:?}");
                }
            });
        })
        .expect("Failed to spawn dock-dbus-runtime thread");

    let (system_bar_tx, system_bar_rx) = std::sync::mpsc::channel();
    crate::app::system_bar::spawn_system_bar_monitor(system_bar_tx);

    // PipeWire/WirePlumber audio integration is isolated from the Wayland thread.
    // `wpctl` and `playerctl` run in the dedicated monitor worker thread;
    // the render path only reads snapshots from the channel, never blocks on I/O.
    // Audio actions (volume/mute) flow in the opposite direction via audio_action_tx.
    let (audio_tx, audio_rx) = std::sync::mpsc::channel();
    let (audio_action_tx, audio_action_rx) = std::sync::mpsc::channel();
    crate::app::audio::spawn_audio_monitor(audio_tx, audio_action_rx);

    // BlueZ devices and adapter state are read over the system D-Bus on a
    // dedicated worker; no D-Bus roundtrip can block the Wayland event loop.
    let (bluetooth_tx, bluetooth_rx) = std::sync::mpsc::channel();
    let (bluetooth_action_tx, bluetooth_action_rx) = tokio::sync::mpsc::unbounded_channel();
    crate::app::bluetooth::spawn_bluetooth_monitor(bluetooth_tx, bluetooth_action_rx);

    // The rclone and process panels are demand-driven. Their monitors remain
    // asleep while the popups are hidden, then refresh only while a panel is open.
    let (rclone_tx, rclone_rx) = std::sync::mpsc::channel();
    let (rclone_monitor_tx, rclone_monitor_rx) = std::sync::mpsc::channel();
    crate::app::rclone::spawn_rclone_monitor(rclone_tx, rclone_monitor_rx);

    let (process_tx, process_rx) = std::sync::mpsc::channel();
    let (process_monitor_tx, process_monitor_rx) = std::sync::mpsc::channel();
    crate::app::process_monitor::spawn_process_monitor(process_tx, process_monitor_rx);

    let (background_apps_tx, background_apps_rx) = std::sync::mpsc::channel();
    crate::app::background_app_monitor::spawn_background_app_monitor(background_apps_tx);

    let conn = Connection::connect_to_env().expect("Failed to connect to Wayland display");
    let (globals, mut event_queue) = registry_queue_init::<AppState>(&conn)
        .expect("Failed to initialize Wayland registry queue");

    let qh = event_queue.handle();
    let registry_state = RegistryState::new(&globals);
    let compositor_state = CompositorState::bind(&globals, &qh).expect("Failed to bind compositor");
    let output_state = OutputState::new(&globals, &qh);
    let layer_shell = LayerShell::bind(&globals, &qh).expect("wlr_layer_shell required");
    let shm_state = Shm::bind(&globals, &qh).expect("wl_shm required");
    let seat_state = SeatState::new(&globals, &qh);
    let xdg_activation = ActivationState::bind(&globals, &qh).ok();
    if xdg_activation.is_none() {
        tracing::debug!("Compositor does not advertise xdg-activation-v1; launches continue without activation tokens");
    }

    let subcompositor = registry_state
        .bind_one::<WlSubcompositor, _, _>(&qh, 1..=1, ())
        .expect("wp_subcompositor not available");

    let pool = SlotPool::new(1024 * 1024 * 16, &shm_state).expect("Failed to create memory pool");

    let pin_document = persistence::load_pin_document();
    let pinned_vector = pin_document.app_id_projection();
    let mut permanent_icon_cache = HashMap::new();
    for app_id in &pinned_vector {
        if let Some((rgba, size)) = crate::cache::load_cached_icon(app_id) {
            crate::diagnostics::icon_debug(format_args!(
                "startup cache hit app_id={app_id} size={size}"
            ));
            permanent_icon_cache.insert(app_id.clone(), (Arc::from(rgba.as_slice()), size));
        } else {
            crate::diagnostics::icon_debug(format_args!("startup cache miss app_id={app_id}"));
        }
    }

    let (icon_tx, icon_rx) = std::sync::mpsc::channel();
    let icon_loader = crate::app::icon_load::IconLoader::new(icon_tx.clone());
    let dock_config = crate::config::DockConfig::load();
    let desktop_config = crate::desktop_config::DesktopConfig::load_with_legacy_icon_size(
        dock_config.desktop_grid_icon_size,
    );
    let desktop_file_grid = crate::app::desktop_files::DesktopFileGrid::start(&desktop_config);
    let browser_tabs_bridge =
        match crate::services::browser_tabs::BrowserTabsBridge::bind_for_current_user() {
            Ok(bridge) => bridge,
            Err(error) => {
                tracing::warn!(%error, "Browser tab integration is unavailable");
                None
            }
        };

    let mut state = AppState {
        qh: qh.clone(),
        connection: conn.clone(),
        registry_state,
        compositor_state,
        output_state,
        layer_shell,
        shm_state,
        pool,
        seat_state,
        layer_surface: None,
        current_buffer: None,
        width: 100,
        height: 60,
        toplevel_manager: None,
        wl_seat: None,
        wl_pointer: None,
        wl_keyboard: None,
        xdg_activation,
        launch_pointer_input: None,
        keyboard_layout_names: Vec::new(),
        keyboard_layout_from_wayland: false,
        keyboard_layout_changed: false,
        system_registry: SystemRegistry::new(),
        window_handles: HashMap::new(),
        output_handles: HashMap::new(),
        dnd_offers: HashMap::new(),
        pending_events: std::collections::VecDeque::new(),
        pinned_apps: pinned_vector,
        pin_document,
        launch_manager: crate::launch::LaunchManager::new(),
        icon_cache: permanent_icon_cache,
        pending_icon_searches: std::collections::HashSet::new(),
        steam_icon_requests: std::collections::HashSet::new(),
        steam_launch_targets: HashMap::new(),
        icon_rx,
        icon_tx,
        menu_state: MenuState {
            x: 0,
            y: 0,
            target_window: None,
            target_app_id: None,
            target_tray_item: None,
            anchor_override: None,
            is_open: false,
            items: Vec::new(),
            opened_by_button: None,
            waiting_for_initial_release: false,
            just_opened: false,
            fade: FadeAnimation::new(0.0, 1.0, crate::config::default_popup_fade_in()),
            consecutive_false_count: 0,
            cursor_moved: false,
            last_pointer_x: 0.0,
            last_pointer_y: 0.0,
            last_debug_print: std::time::Instant::now(),
            consecutive_no_motion_count: 0,
            consecutive_on_dock_count: 0,
            consecutive_on_context_menu_count: 0,
            consecutive_on_window_list_count: 0,
            no_motion_timer: None,
            dock_timer: None,
            context_menu_timer: None,
            window_list_timer: None,
            pointer_inside_popup: false,
            // **FIX (v1.5.5)**: Entry count for border-based window list closing.
            entry_count: 0,
            popup_timer: None,
        },
        hover_state: HoverState {
            x: 0,
            app_id: None,
            is_visible: false,
            last_leave_time: None,
        },
        last_interact_time: Instant::now(),
        // The first frame must be explicitly requested. Waiting for a Wayland
        // input event here makes a newly started dock appear frozen.
        needs_redraw: true,
        last_mouse_pos: None,
        is_dragging: false,
        drag_start_x: 0,
        drag_start_y: 0,
        dragged_app_id: None,
        last_drag_draw: Instant::now(),
        sys_scanner: sysinfo::System::new_with_specifics(
            sysinfo::RefreshKind::nothing().with_processes(
                sysinfo::ProcessRefreshKind::nothing()
                    .with_cpu()
                    .with_memory(),
            ),
        ),
        last_process_scan: Instant::now() - std::time::Duration::from_secs(1),
        current_output: None,
        docks: Vec::new(),
        desktop_file_grid,
        generic_gui: crate::gui::GuiSurfaceRegistry::default(),
        fractional_scale_manager: None,
        fractional_scale_notifier: None,
        scale_factor: 1.0,
        dnd_state: DndState::default(),
        dnd_protocol: crate::types::WaylandDndProtocolState::default(),
        resolver_pipeline: crate::resolvers::ResolverPipeline::default(),
        media_state: crate::types::MediaWindowState::default(),
        system: crate::state::SystemState::default(),
        applications: HashMap::new(),
        windows: HashMap::new(),
        processes: HashMap::new(),
        outputs: HashMap::new(),
        interaction_runtime: crate::state::InteractionRuntimeState::default(),
        dock_runtime: crate::state::DockRuntimeState::default(),
        window_list_runtime: crate::state::WindowListRuntimeState::default(),
        context_menu_runtime: crate::state::ContextMenuRuntimeState::default(),
        telemetry: crate::state::TelemetryState::default(),
        animation_state: crate::state::AnimationState::default(),
        media: crate::state::MediaState::default(),
        data_device_manager: None,
        data_device: None,
        badges: HashMap::new(),
        tray_items: Vec::new(),
        registered_tray_items: Vec::new(),
        tray_action_tx: tray_action_tx.clone(),
        system_bar: crate::models::SystemBarSnapshot::default(),
        audio_snapshot: crate::models::AudioSnapshot::default(),
        audio_action_tx,
        audio_panel_open: false,
        audio_slider_drag: None,
        window_list_audio_drag: None,
        window_list_audio_mute_click: false,
        window_list_browser_tab_drag: None,
        browser_tabs_bridge,
        bluetooth_snapshot: crate::models::BluetoothSnapshot::default(),
        bluetooth_action_tx,
        bluetooth_panel_open: false,
        standalone_widget_processes:
            crate::app::standalone_widgets::StandaloneWidgetProcesses::default(),
        rclone_snapshot: crate::models::RcloneSnapshot::default(),
        rclone_monitor_tx,
        rclone_panel_open: false,
        rclone_page: 0,
        process_snapshot: crate::models::ProcessSnapshot::default(),
        process_monitor_tx,
        process_panel_open: false,
        process_page: 0,
        process_sort: crate::models::ProcessSort::Cpu,
        background_apps: Vec::new(),
        subcompositor: Some(subcompositor),
        icon_load: icon_loader,
        animations: HashMap::new(),
        hide_state: AutoHideState::new(),
        dock_manually_hidden: false,
        interaction: InteractionState::new(),
        focus_action_performed: true,
        focus_action_time: Some(Instant::now()),
        window_list_state: WindowListState::default(),
        gpu_context: None,
        gpu_available: false,
        dmabuf_state: smithay_client_toolkit::dmabuf::DmabufState::new(&globals, &qh),
        // FIX (v1.5.5): DMABUF texture pool with release tracking — reuses GPU
        // textures across frames to eliminate per-frame Vulkan allocations.
        dmabuf_pool: crate::render::dmabuf_export::DmabufPool::new(),
        // FIX (v1.5.5): Frame scheduler enforces 75 FPS animation limit and
        // eliminates unnecessary redraws by tracking content changes.
        frame_scheduler: crate::frame_scheduler::FrameScheduler::new(),
        config: dock_config,
        bounce_app_id: None,
        click_app_id: None,
        pending_focus_app_id: None,
        minimize_app_id: None,
        pipewire_capture: None,
        cached_apps_in_dock: None,
        cached_running_by_app: None,
    };

    state.data_device_manager = state
        .registry_state
        .bind_one::<WlDataDeviceManager, _, _>(&qh, 1..=3, ())
        .ok();

    state.toplevel_manager = state
        .registry_state
        .bind_one::<ZwlrForeignToplevelManagerV1, _, _>(&qh, 1..=3, ())
        .ok();

    state.fractional_scale_manager = state
        .registry_state
        .bind_one::<WpFractionalScaleManagerV1, _, _>(&qh, 1..=1, ())
        .ok();

    event_queue.roundtrip(&mut state).unwrap();
    state.sync_system_registry();

    let available_outputs: Vec<_> = state.output_state.outputs().collect();

    for output in available_outputs {
        let raw_surface = state.compositor_state.create_surface(&qh);
        let layer_surface = state.layer_shell.create_layer_surface(
            &qh,
            raw_surface,
            Layer::Top,
            Some("dock_panel"),
            Some(&output),
        );

        let scale_notifier = state.fractional_scale_manager.as_ref().map(|manager| {
            manager.get_fractional_scale(layer_surface.wl_surface(), &qh, output.clone())
        });

        // The layer surface width belongs only to the app row. The SNI tray and
        // four utility widgets are independent sidecar subsurfaces, while the
        // network/keyboard/clock strip is attached below the app row.
        let app_count = state.get_apps_in_dock().len();
        let (surface_width, surface_height) = crate::app::dock_layout::surface_size(
            app_count,
            state.config.dock_height,
            &state.config.anchor,
        );
        let dock_width = if crate::app::dock_layout::is_vertical(&state.config.anchor) {
            surface_height
        } else {
            surface_width
        };
        let _scale_factor = 1.0;

        layer_surface.set_keyboard_interactivity(
            smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity::None,
        );
        // Layer-shell size is in logical coordinates. Buffer dimensions are
        // calculated separately from the negotiated scale during rendering.
        layer_surface.set_size(surface_width, surface_height);
        // Overlay mode: keep the dock above normal windows without reserving
        // any work area. Do not change this on show/hide transitions.
        layer_surface.set_exclusive_zone(0);

        // Set anchor based on config
        let anchor = match state.config.anchor {
            crate::config::DockAnchor::Bottom => Anchor::BOTTOM,
            crate::config::DockAnchor::Top => Anchor::TOP,
            crate::config::DockAnchor::Left => Anchor::LEFT,
            crate::config::DockAnchor::Right => Anchor::RIGHT,
        };
        layer_surface.set_anchor(anchor);

        // Set margin for floating dock effect
        let margin = state.config.margin;
        match state.config.anchor {
            crate::config::DockAnchor::Bottom => {
                layer_surface.set_margin(0, 0, margin, 0);
            }
            crate::config::DockAnchor::Top => {
                layer_surface.set_margin(margin, 0, 0, 0);
            }
            crate::config::DockAnchor::Left => {
                layer_surface.set_margin(0, 0, 0, margin);
            }
            crate::config::DockAnchor::Right => {
                layer_surface.set_margin(0, margin, 0, 0);
            }
        }

        // Anchor configured
        // First commit requests the initial layer-shell configure. A roundtrip
        // after all surfaces are created below guarantees the configure is
        // dispatched before the main loop's first render attempt.
        layer_surface.wl_surface().commit();

        // Create dashed block as a separate layer surface to the left of the dock.
        // The block displays status icons and keyboard layout.
        let output_size = state
            .output_state
            .info(&output)
            .and_then(|info| info.logical_size)
            .unwrap_or((1920, 1080));
        let output_width = output_size.0 as i32;
        let gap = state.config.dashed_block_gap_from_dock as i32;
        let margin = state.config.margin;

        let handle_raw_surface = state.compositor_state.create_surface(&qh);
        crate::app::dock_handle::set_input_region(
            &handle_raw_surface,
            &state.compositor_state,
            &qh,
            &state.config.anchor,
        );
        let handle_subsurface = state
            .subcompositor
            .as_ref()
            .expect("subcompositor is required for the dock handle")
            .get_subsurface(&handle_raw_surface, layer_surface.wl_surface(), &qh, ());
        handle_subsurface.set_desync();
        let handle_position = crate::app::dock_handle::subsurface_position(
            output_size,
            surface_width as i32,
            surface_height as i32,
            margin,
            &state.config.anchor,
        );
        handle_subsurface.set_position(handle_position.0, handle_position.1);
        handle_raw_surface.commit();
        let dock_handle_surface = crate::types::DockHandleSurface {
            surface: handle_raw_surface,
            subsurface: handle_subsurface,
            current_buffer: None,
            position: handle_position,
            scale_factor: 0.0,
        };

        // Anchor to the LEFT of the dock (BOTTOM|LEFT for bottom dock)
        let block_anchor = match state.config.anchor {
            crate::config::DockAnchor::Bottom => Anchor::BOTTOM | Anchor::LEFT,
            crate::config::DockAnchor::Top => Anchor::TOP | Anchor::LEFT,
            crate::config::DockAnchor::Left => Anchor::LEFT | Anchor::BOTTOM,
            crate::config::DockAnchor::Right => Anchor::RIGHT | Anchor::BOTTOM,
        };

        let db_width = state.config.dashed_block_width;
        let db_height = state.config.dashed_block_height;
        let db_raw = state.compositor_state.create_surface(&qh);
        let db_layer = state.layer_shell.create_layer_surface(
            &qh,
            db_raw.clone(),
            Layer::Top,
            Some("dashed_block"),
            Some(&output),
        );
        // Enable pointer interactivity so the Bluetooth icon on the dashed block
        // can receive click events to open its popup panel.
        db_layer.set_keyboard_interactivity(
            smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity::OnDemand,
        );
        db_layer.set_size(db_width, db_height);
        db_layer.set_exclusive_zone(0);
        db_layer.set_anchor(block_anchor);

        // Position the block to the left of the dock
        match state.config.anchor {
            crate::config::DockAnchor::Bottom => {
                let dock_left_edge = (output_width / 2) - ((dock_width as i32) / 2);
                let left_margin = dock_left_edge - gap - db_width as i32;
                db_layer.set_margin(0, 0, margin, left_margin.max(0));
            }
            crate::config::DockAnchor::Top => {
                let dock_left_edge = (output_width / 2) - ((dock_width as i32) / 2);
                let left_margin = dock_left_edge - gap - db_width as i32;
                db_layer.set_margin(margin, 0, 0, left_margin.max(0));
            }
            crate::config::DockAnchor::Left => {
                let bottom_margin = crate::state::dock::vertical_sidecar_bottom_margin(
                    output_size.1 as i32,
                    surface_height as i32,
                    gap,
                    db_height as i32,
                );
                db_layer.set_margin(0, 0, bottom_margin, margin);
            }
            crate::config::DockAnchor::Right => {
                let bottom_margin = crate::state::dock::vertical_sidecar_bottom_margin(
                    output_size.1 as i32,
                    surface_height as i32,
                    gap,
                    db_height as i32,
                );
                db_layer.set_margin(0, margin, bottom_margin, 0);
            }
        }
        db_layer.wl_surface().commit();

        // A transparent 2×2 grid shows running app icons and expands left to 4×2.
        // Vertical layouts stretch the tray from below the status block to the
        // output's bottom edge; horizontal layouts retain the compact surface.
        let running_apps_width = crate::app::running_apps_block::SURFACE_WIDTH;
        let is_vertical = crate::app::dock_layout::is_vertical(&state.config.anchor);
        let running_apps_height = if is_vertical {
            crate::app::running_apps_block::vertical_grid_surface_height(
                surface_width as i32,
                surface_height as i32,
                (output_size.0 as i32, output_size.1 as i32),
                &state.config,
            )
        } else {
            crate::app::running_apps_block::BLOCK_HEIGHT
        };
        let running_apps_raw = state.compositor_state.create_surface(&qh);
        let running_apps_layer = state.layer_shell.create_layer_surface(
            &qh,
            running_apps_raw,
            Layer::Top,
            Some("running_apps_block"),
            Some(&output),
        );
        running_apps_layer.set_keyboard_interactivity(
            smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity::None,
        );
        running_apps_layer.set_size(
            running_apps_width,
            if is_vertical { 0 } else { running_apps_height },
        );
        running_apps_layer.set_exclusive_zone(0);
        let running_apps_anchor = match state.config.anchor {
            crate::config::DockAnchor::Bottom => block_anchor,
            crate::config::DockAnchor::Top => block_anchor,
            crate::config::DockAnchor::Left => Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT,
            crate::config::DockAnchor::Right => Anchor::TOP | Anchor::BOTTOM | Anchor::RIGHT,
        };
        running_apps_layer.set_anchor(running_apps_anchor);
        let (top, right, bottom, left) = crate::app::running_apps_block::grid_surface_margins(
            dock_width as i32,
            surface_height as i32,
            (output_size.0 as i32, output_size.1 as i32),
            &state.config,
        );
        running_apps_layer.set_margin(top, right, bottom, left);
        crate::app::running_apps_block::configure_grid_input_region(
            running_apps_layer.wl_surface(),
            &state.compositor_state,
            &qh,
            false,
            &state.config.anchor,
            running_apps_height,
        );
        running_apps_layer.wl_surface().commit();

        // Avoid creating an interactive full-output surface when Desktop is disabled.
        let screen_grid_surface = if state.desktop_file_grid.enabled {
            let (grid_width, grid_height) = crate::app::screen_grid::output_dimensions(output_size);
            let screen_grid_raw = state.compositor_state.create_surface(&qh);
            let screen_grid_layer = state.layer_shell.create_layer_surface(
                &qh,
                screen_grid_raw,
                Layer::Bottom,
                Some("screen_grid"),
                Some(&output),
            );
            screen_grid_layer.set_keyboard_interactivity(
                smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity::None,
            );
            screen_grid_layer.set_size(0, 0);
            screen_grid_layer.set_exclusive_zone(0);
            screen_grid_layer
                .set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
            screen_grid_layer.set_margin(0, 0, 0, 0);
            crate::app::screen_grid::configure_input_region(
                screen_grid_layer.wl_surface(),
                &state.compositor_state,
                &qh,
                grid_width,
                grid_height,
            );
            screen_grid_layer.wl_surface().commit();
            Some(crate::types::ScreenGridSurface {
                surface: screen_grid_layer,
                width: grid_width,
                height: grid_height,
                current_buffer: None,
                cached_phys_width: 0,
                cached_phys_height: 0,
                cached_color: None,
                cached_style: None,
                cached_revision: 0,
                cached_wallpaper_source: None,
                cached_wallpaper_pixels: None,
                cached_wallpaper_size: (0, 0),
                wallpaper_cache_valid: false,
            })
        } else {
            None
        };

        // Create the date/time block beside horizontal docks or in the bottom
        // corner for vertical docks.
        let dt_gap = state.config.date_time_block_gap_from_dock as i32;
        let dt_anchor = match state.config.anchor {
            crate::config::DockAnchor::Bottom => Anchor::BOTTOM | Anchor::RIGHT,
            crate::config::DockAnchor::Top => Anchor::TOP | Anchor::RIGHT,
            crate::config::DockAnchor::Left => Anchor::BOTTOM | Anchor::LEFT,
            crate::config::DockAnchor::Right => Anchor::BOTTOM | Anchor::RIGHT,
        };
        let dt_width = state.config.date_time_block_width;
        let dt_height = state.config.date_time_block_height;
        let dt_margins = crate::state::dock::date_time_block_layer_margins(
            (output_size.0 as i32, output_size.1 as i32),
            surface_width as i32,
            surface_height as i32,
            dt_gap,
            dt_width as i32,
            margin,
            &state.config.anchor,
        );

        let dt_raw = state.compositor_state.create_surface(&qh);
        let dt_layer = state.layer_shell.create_layer_surface(
            &qh,
            dt_raw.clone(),
            Layer::Top,
            Some("date_time_block"),
            Some(&output),
        );
        dt_layer.set_keyboard_interactivity(
            smithay_client_toolkit::shell::wlr_layer::KeyboardInteractivity::None,
        );
        dt_layer.set_size(dt_width, dt_height);
        dt_layer.set_exclusive_zone(0);
        dt_layer.set_anchor(dt_anchor);

        // Only the account row is interactive. The clock and date remain
        // click-through so applications beneath them receive input.
        let user_menu_input_region = if state.config.date_time_block_enabled
            && state.config.date_time_block_account_enabled
        {
            crate::app::user_menu::account_button_bounds_for_anchor(
                dt_width,
                dt_height,
                state.config.date_time_block_time_column_ratio,
                state.config.date_time_block_account_offset_x,
                state
                    .config
                    .date_time_block_account_position_offset_y_for_anchor(),
                &state.config.anchor,
            )
        } else {
            (0, 0, 0, 0)
        };
        let dt_input_region = state
            .compositor_state
            .wl_compositor()
            .create_region(&qh, ());
        if user_menu_input_region.2 > 0 && user_menu_input_region.3 > 0 {
            dt_input_region.add(
                user_menu_input_region.0,
                user_menu_input_region.1,
                user_menu_input_region.2,
                user_menu_input_region.3,
            );
        }
        dt_layer
            .wl_surface()
            .set_input_region(Some(&dt_input_region));
        dt_input_region.destroy();

        dt_layer.set_margin(dt_margins.0, dt_margins.1, dt_margins.2, dt_margins.3);
        dt_layer.wl_surface().commit();

        let dashed_block_surface = crate::types::DashedBlockSurface {
            surface: db_layer,
            current_buffer: None,
            width: db_width,
            height: db_height,
            cached_content: Vec::new(),
            cached_phys_width: 0,
            cached_phys_height: 0,
        };

        let running_apps_block_surface = crate::types::RunningAppsBlockSurface {
            surface: running_apps_layer,
            width: running_apps_width,
            height: running_apps_height,
            item_slots: std::array::from_fn(|_| None),
            expanded: false,
            expand_pressed: false,
            pressed_icon: None,
            last_item_keys: std::array::from_fn(|_| None),
            last_icon_dimensions: [None; crate::types::RUNNING_APP_GRID_CAPACITY],
            last_drag_visual: None,
            last_expanded: false,
            last_surface_size: (0, 0),
            last_alpha: 0.0,
            mapped: false,
            surface_state: crate::types::RunningAppsSurfaceState::default(),
        };

        let date_time_block_surface = crate::types::DateTimeBlockSurface {
            surface: dt_layer,
            current_buffer: None,
            width: dt_width,
            height: dt_height,
            cached_content: Vec::new(),
            cached_phys_width: 0,
            cached_phys_height: 0,
            user_menu_input_region,
            user_menu_open: false,
            user_menu_pointer_inside: false,
            user_menu_close_timer: None,
            user_menu_hovered_row: None,
            user_menu_popup: None,
        };

        state.docks.push(DockInstance {
            surface: layer_surface,
            dock_handle_surface: Some(dock_handle_surface),
            output,
            width: surface_width,
            requested_width: dock_width,
            height: surface_height,
            current_buffer: None,
            scale_notifier,
            scale_factor: state.scale_factor,
            hover_popup: None,
            menu_popup: None,
            window_list_popup: None,
            audio_popup: None,
            bluetooth_popup: None,
            rclone_popup: None,
            process_popup: None,
            tray_bar: None,
            status_widget_bar: None,
            audio_player_bar: None,
            audio_player_expanded: false,
            system_status_bar: None,
            date_time_block_surface: Some(date_time_block_surface),
            dashed_block_surface: Some(dashed_block_surface),
            running_apps_block_surface: Some(running_apps_block_surface),
            screen_grid_surface,
            configured: false,
            first_gpu_buffer_committed: false,
            status_strip_rendered: false,
            context_menu_popup: None,
            dock_state: None,
            // No popup exists at startup. Start popup/hover fades fully hidden
            // so the interaction loop does not schedule an unnecessary initial
            // fade-out and suppress the first main-dock framebuffer.
            hover_fade: FadeAnimation::new_hidden(0.0, 1.0, 1.0),
            menu_fade: FadeAnimation::new_hidden(0.0, 1.0, 1.0),
            window_list_fade: FadeAnimation::new_hidden(0.0, 1.0, 1.0),
            active_hovered_app: None,
            last_date_time_key: None,
            last_date_time_alpha: 0.0,
            last_dashed_block_alpha: 0.0,
            last_dashed_block_keyboard_layout: None,
            last_dashed_block_network_is_wireless: false,
        });
    }

    if state.docks.is_empty() {
        // No layer surfaces created
    } else {
        // Do not let the first draw race the compositor's initial configure.
        // Without this, draw() can skip unconfigured docks and clear the
        // initial needs_redraw flag before the configure event is handled.
        event_queue.roundtrip(&mut state)?;
        let _ = state.process_pending_events();
        state.needs_redraw = true;
    }

    Ok(AppContext {
        state,
        event_queue,
        qh,
        badge_rx,
        tray_rx,
        system_bar_rx,
        audio_rx,
        bluetooth_rx,
        rclone_rx,
        process_rx,
        background_apps_rx,
    })
}
