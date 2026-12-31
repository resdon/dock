//! Application state management.
//!
//! Contains `AppState` — the single source of truth for the entire dock application.
//! All subsystems (Wayland, GPU, PipeWire, D-Bus, UI) share state through this struct.
//!
//! # Submodules
//! - `dock` — dock surface width and layout calculations
//! - `popup` — popup open/close logic
//! - `event_compat` — Wayland event compatibility layer
//! - `interaction` — interaction state helpers
//! - `animation` — icon click/bounce animations
//! - `window` — window state tracking
//! - `media` — media player state
//! - `system` — system output state
//! - `telemetry` — performance metrics

use std::collections::VecDeque;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::Instant;

use crate::animations::IconAnimation;
use smithay_client_toolkit::{
    compositor::CompositorState,
    dmabuf::DmabufState,
    output::OutputState,
    registry::RegistryState,
    seat::SeatState,
    shell::wlr_layer::LayerShell,
    shell::WaylandSurface,
    shm::slot::{Buffer, SlotPool},
    shm::Shm,
};
use wayland_client::backend::ObjectId;
use wayland_client::protocol::{
    wl_data_device::WlDataDevice, wl_data_device_manager::WlDataDeviceManager,
    wl_data_offer::WlDataOffer, wl_keyboard::WlKeyboard, wl_output::WlOutput,
    wl_pointer::WlPointer, wl_seat::WlSeat, wl_subcompositor::WlSubcompositor,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Proxy};

use smithay_client_toolkit::activation::ActivationState;
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::WpFractionalScaleV1,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1;

use crate::graphics::hide::AutoHideState;
use crate::models::BadgeUpdate;
use crate::registry::SystemRegistry;

use crate::app::icon_load::IconLoader;
use crate::events::DomainEvent;
use crate::models::system::{AppId, OutputId, ProcessId, WindowId};
use crate::resolvers::ResolverPipeline;
use crate::types::WaylandDndProtocolState;
use crate::types::{
    DndState, DockInstance, HoverState, InteractionState, MenuState, WindowListState,
};

mod animation;
mod application;
mod context_menu;
mod dock_runtime;
mod event_compat;
mod interaction_runtime;
mod media;
mod process;
mod system;
mod telemetry;
mod window;
mod window_list;

pub use animation::{AnimationKind, AnimationState};
pub use application::ApplicationState;
pub use context_menu::ContextMenuRuntimeState;
pub use dock_runtime::DockRuntimeState;
pub use interaction_runtime::{DropTarget, InputTarget, InteractionRuntimeState};
pub use media::MediaState;
pub use process::{ProcessHealthState, ProcessState, ProcessTelemetry};
pub use system::{LiveOutputState, SystemState};
pub use telemetry::{
    CpuTelemetry, FrameTelemetry, GpuTelemetry, MemoryTelemetry, NetworkTelemetry, TelemetryState,
};
pub use window::{LastState, WindowAreas, WindowInputState, WindowState, WindowType};
pub use window_list::WindowListRuntimeState;

pub(crate) mod dock;
mod interaction;
mod popup;

/// Result returned by the background icon loader thread.
pub struct IconLoadResult {
    /// Application ID this icon belongs to
    pub app_id: String,
    /// Decoded icon pixels (RGBA format)
    pub rgba: Vec<u8>,
    /// Icon width/height in pixels
    pub size: u32,
    /// Optional animated icon frames (e.g., for launch animation)
    pub animation: Option<IconAnimation>,
}

/// The single source of truth for the entire dock application.
///
/// Contains all Wayland protocol state, UI state, interaction state,
/// background channel senders, and rendering state. Accessed from the
/// main event loop in `main.rs`.
pub struct AppState {
    // === Wayland Protocol & Compositor Core ===
    pub connection: Connection,
    pub registry_state: RegistryState,
    pub compositor_state: CompositorState,
    pub output_state: OutputState,
    pub qh: smithay_client_toolkit::reexports::client::QueueHandle<AppState>,
    pub layer_shell: LayerShell,
    pub shm_state: Shm,
    pub pool: SlotPool,
    pub seat_state: SeatState,
    pub subcompositor: Option<WlSubcompositor>, // Updated: wrapped in Option
    pub layer_surface: Option<smithay_client_toolkit::shell::wlr_layer::LayerSurface>,
    pub current_buffer: Option<Buffer>,
    pub width: i32,
    pub height: i32,
    pub toplevel_manager: Option<ZwlrForeignToplevelManagerV1>,
    pub wl_seat: Option<WlSeat>,
    pub wl_pointer: Option<WlPointer>,
    /// Wayland keyboard proxy that supplies keymap and active-group events.
    pub wl_keyboard: Option<WlKeyboard>,
    /// Optional compositor activation integration; absence never blocks launch.
    pub xdg_activation: Option<ActivationState>,
    /// Pointer serial and source surface retained through the matching click.
    pub launch_pointer_input: Option<LaunchPointerInput>,
    /// XKB layout names in the order advertised by the active Wayland keymap.
    pub keyboard_layout_names: Vec<String>,
    /// Whether a live Wayland keyboard group has superseded static layout detection.
    pub keyboard_layout_from_wayland: bool,
    /// Pending scheduler invalidation after a live keyboard layout change.
    pub keyboard_layout_changed: bool,

    // Application & Dock State Management
    pub interaction: InteractionState,
    pub system_registry: SystemRegistry,
    /// Wayland protocol handles kept by the adapter layer; domain events only
    /// carry stable IDs.
    pub window_handles: HashMap<ObjectId, wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1>,
    pub output_handles: HashMap<OutputId, WlOutput>,
    pub dnd_offers: HashMap<ObjectId, WlDataOffer>,
    /// Wayland-only DnD negotiation state; domain DnD events never expose the offer object.
    pub dnd_protocol: WaylandDndProtocolState,
    pub pending_events: VecDeque<DomainEvent>,
    /// Cached resolver pipeline. Expensive discovery is performed only when a window
    /// reaches a stable Done boundary, never from the compositor callback itself.
    pub resolver_pipeline: ResolverPipeline,
    pub pinned_apps: Vec<String>,
    /// Versioned pin identities/targets whose IDs are projected into `pinned_apps`.
    pub pin_document: launch_core::PinDocument,
    /// Asynchronous native application launch manager and observation tracker.
    pub launch_manager: crate::launch::LaunchManager,
    pub hover_state: HoverState,
    pub last_interact_time: std::time::Instant,
    pub needs_redraw: bool,
    pub last_mouse_pos: Option<(i32, i32)>,
    pub is_dragging: bool,
    pub drag_start_x: i32,
    pub drag_start_y: i32,
    pub dragged_app_id: Option<String>,
    pub last_drag_draw: std::time::Instant,
    pub sys_scanner: sysinfo::System,
    /// Process discovery is throttled because it is external-system I/O and
    /// must never run at animation/frame cadence.
    pub last_process_scan: std::time::Instant,
    pub current_output: Option<WlOutput>,
    pub docks: Vec<DockInstance>,
    /// Desktop files, saved cell positions, and input state for the screen grid.
    pub desktop_file_grid: crate::app::desktop_files::DesktopFileGrid,
    /// Generic GUI windows bound to app-owned Wayland surfaces.
    pub generic_gui: crate::gui::GuiSurfaceRegistry,

    /// Cached dock app ordering and running-window grouping to avoid per-frame
    /// rebuilds in the main loop. Invalidated on pinned/window state changes.
    pub(crate) cached_apps_in_dock: Option<Vec<String>>,
        pub(crate) cached_running_by_app: Option<HashMap<String, Vec<ObjectId>>>,

    // Fractional Scaling
    pub fractional_scale_manager: Option<WpFractionalScaleManagerV1>,
    pub fractional_scale_notifier: Option<WpFractionalScaleV1>,
    pub scale_factor: f64,

    // Drag-and-Drop & Animations
    pub dnd_state: DndState,
    /// Legacy media presentation state; kept while consumers migrate to `media`.
    pub media_state: crate::types::MediaWindowState,

    // Live domain state populated from listeners/resolvers/registry.
    pub system: SystemState,
    pub applications: HashMap<AppId, ApplicationState>,
    pub windows: HashMap<WindowId, WindowState>,
    pub processes: HashMap<ProcessId, ProcessState>,
    pub outputs: HashMap<crate::models::system::OutputId, LiveOutputState>,
    pub interaction_runtime: InteractionRuntimeState,
    pub dock_runtime: DockRuntimeState,
    pub window_list_runtime: WindowListRuntimeState,
    pub context_menu_runtime: ContextMenuRuntimeState,
    pub telemetry: TelemetryState,
    pub animation_state: AnimationState,
    pub media: MediaState,
    pub data_device_manager: Option<WlDataDeviceManager>,
    pub data_device: Option<WlDataDevice>,

    // App Integrations & DBus Badges
    pub badges: HashMap<String, BadgeUpdate>,
    pub tray_items: Vec<crate::models::TrayItem>,
    pub registered_tray_items: Vec<crate::models::TrayItem>,
    pub background_apps: Vec<crate::models::BackgroundApp>,
    pub tray_action_tx: tokio::sync::mpsc::UnboundedSender<crate::models::TrayAction>,
    pub system_bar: crate::models::SystemBarSnapshot,
    pub audio_snapshot: crate::models::AudioSnapshot,
    pub audio_action_tx: std::sync::mpsc::Sender<crate::models::AudioAction>,
    pub audio_panel_open: bool,
    pub audio_slider_drag: Option<crate::models::AudioSliderTarget>,
    pub window_list_audio_drag: Option<u32>,
    /// Marks a window-list mixer mute click so its release cannot activate the row.
    pub window_list_audio_mute_click: bool,
    /// Browser tab whose independent media volume is currently being dragged.
    pub window_list_browser_tab_drag: Option<crate::services::browser_tabs::BrowserTab>,
    /// Native-messaging snapshots and actions for Firefox/Chromium tabs.
    pub browser_tabs_bridge: Option<crate::services::browser_tabs::BrowserTabsBridge>,
    pub bluetooth_snapshot: crate::models::BluetoothSnapshot,
    pub bluetooth_action_tx: tokio::sync::mpsc::UnboundedSender<crate::models::BluetoothAction>,
    pub bluetooth_panel_open: bool,
    /// Child process launched from the dashed-block status widget icons.
    pub standalone_widget_processes: crate::app::standalone_widgets::StandaloneWidgetProcesses,
    pub rclone_snapshot: crate::models::RcloneSnapshot,
    pub rclone_monitor_tx: Sender<bool>,
    pub rclone_panel_open: bool,
    pub rclone_page: usize,
    pub process_snapshot: crate::models::ProcessSnapshot,
    pub process_monitor_tx: Sender<bool>,
    pub process_panel_open: bool,
    pub process_page: usize,
    pub process_sort: crate::models::ProcessSort,

    // Async Icon Loading & Caching
    /// **FIX (v1.5.5)**: Changed from `Vec<u8>` to `Arc<[u8]>` so that the
    /// icon cache stores reference-counted pixel data instead of owning a full
    /// copy. This avoids redundant copies when multiple rendering consumers
    /// use the same icon.
    pub icon_cache: HashMap<String, (Arc<[u8]>, u32)>,
    pub pending_icon_searches: HashSet<String>,
    /// Steam artwork requests already submitted for each window app key.
    pub steam_icon_requests: HashSet<(String, String)>,
    /// Steam launch IDs resolved for live windows, keyed by stable Wayland ID.
    pub steam_launch_targets: HashMap<WindowId, String>,
    pub icon_rx: Receiver<IconLoadResult>,
    pub icon_tx: Sender<IconLoadResult>,
    pub icon_load: IconLoader,
    pub animations: HashMap<String, IconAnimation>,

    // Autohide System State
    pub hide_state: AutoHideState,
    /// Explicit user override that hides the dock independently of auto-hide.
    pub dock_manually_hidden: bool,

    // GPU Rendering (wgpu-api)
    pub gpu_context: Option<wgpu_api::Renderer>,
    /// GPU is available (initialized successfully)
    pub gpu_available: bool,
    pub dmabuf_state: DmabufState,
    /// FIX (v1.5.5): Bounded DMABUF texture pool with release tracking.
    /// Reuses GPU textures across frames to eliminate per-frame Vulkan allocations.
    pub dmabuf_pool: crate::render::dmabuf_export::DmabufPool,
    /// FIX (v1.5.5): Frame scheduler that enforces 75 FPS animation limit and
    /// eliminates unnecessary redraws by tracking content changes.
    pub frame_scheduler: crate::frame_scheduler::FrameScheduler,

    // Dock configuration
    pub config: crate::config::DockConfig,

    /// App ID that should trigger a bounce animation on the next render frame
    pub bounce_app_id: Option<String>,
    /// App ID that should trigger a click animation on the next render frame
    pub click_app_id: Option<String>,
    /// App ID waiting for focus verification before playing click animation
    pub pending_focus_app_id: Option<String>,
    /// App ID that should trigger a minimize (shrink) animation on the next render frame
    pub minimize_app_id: Option<String>,

    // Focus check
    pub focus_action_performed: bool,
    pub focus_action_time: Option<Instant>,
    // Popups
    pub window_list_state: WindowListState,
    pub menu_state: MenuState,

    // PipeWire window capture service for the window list popup.
    //
    // Captures live video frames from all open Wayland windows via XDG Desktop
    // Portal. Each window has a dedicated stream thread. The service provides
    // RGBA thumbnails for the popup grid and handles window-to-stream matching
    // via the persistent binding registry.
    pub pipewire_capture: Option<std::sync::Arc<crate::services::pipewire_capture::PipewireCaptureService>>,
}

/// Input context valid for a single pointer-driven launch request.
#[derive(Clone, Debug)]
pub struct LaunchPointerInput {
    /// Compositor serial from the triggering pointer press.
    pub serial: u32,
    /// Wayland surface that received the triggering press.
    pub surface: WlSurface,
}

impl AppState {
    pub fn invalidate_dock_app_cache(&mut self) {
        self.cached_apps_in_dock = None;
        self.cached_running_by_app = None;
    }

    pub fn refresh_dock_app_cache(&mut self) {
        let _cpu_scope = crate::services::cpu_profiler::scope(
            crate::services::cpu_profiler::Phase::DockCacheRefresh,
        );
        crate::services::cpu_profiler::record_event(
            crate::services::cpu_profiler::Event::DockCacheRebuilt,
        );
        self.cached_apps_in_dock = Some(self.compute_apps_in_dock_uncached());
        self.cached_running_by_app = Some(self.compute_running_by_app_uncached());
    }

    pub fn get_apps_in_dock_cached(&mut self) -> Vec<String> {
        if self.cached_apps_in_dock.is_none() {
            self.refresh_dock_app_cache();
        }
        self.cached_apps_in_dock.clone().unwrap_or_default()
    }

    pub fn get_running_by_app_cached(&mut self) -> HashMap<String, Vec<ObjectId>> {
        if self.cached_running_by_app.is_none() {
            self.refresh_dock_app_cache();
        }
        self.cached_running_by_app.clone().unwrap_or_default()
    }

    /// Returns the cached dock app count without cloning the app IDs.
    ///
    /// The cache is refreshed when the app-list slot is empty; this method does
    /// not invalidate or take ownership of either dock cache.
    pub fn apps_in_dock_len_cached(&mut self) -> usize {
        if self.cached_apps_in_dock.is_none() {
            self.refresh_dock_app_cache();
        }
        self.cached_apps_in_dock
            .as_ref()
            .map(Vec::len)
            .unwrap_or_default()
    }

    /// Returns the cached dock app list by taking ownership, avoiding a clone.
    /// The caller must return the value via `put_apps_in_dock_back()` when done.
    pub fn take_apps_in_dock_cache(&mut self) -> Vec<String> {
        if self.cached_apps_in_dock.is_none() {
            self.refresh_dock_app_cache();
        }
        self.cached_apps_in_dock.take().unwrap_or_default()
    }

    /// Returns the cached running-by-app map by taking ownership, avoiding a clone.
    /// The caller must return the value via `put_running_by_app_back()` when done.
    pub fn take_running_by_app_cache(&mut self) -> HashMap<String, Vec<ObjectId>> {
        if self.cached_running_by_app.is_none() {
            self.refresh_dock_app_cache();
        }
        self.cached_running_by_app.take().unwrap_or_default()
    }

    /// Returns a previously taken apps-in-dock cache back to its slot.
    pub fn put_apps_in_dock_back(&mut self, apps: Vec<String>) {
        self.cached_apps_in_dock = Some(apps);
    }

    /// Returns a previously taken running-by-app cache back to its slot.
    pub fn put_running_by_app_back(&mut self, map: HashMap<String, Vec<ObjectId>>) {
        self.cached_running_by_app = Some(map);
    }

    pub fn apply_tray_snapshot(&mut self, snapshot: crate::models::TraySnapshot) -> bool {
        let lists_differ = |current: &[crate::models::TrayItem],
                            next: &[crate::models::TrayItem]| {
            current.len() != next.len()
                || current.iter().zip(next.iter()).any(|(a, b)| {
                    a.key != b.key
                        || a.service_name != b.service_name
                        || a.object_path != b.object_path
                        || a.interface_name != b.interface_name
                        || a.id != b.id
                        || a.title != b.title
                        || a.category != b.category
                        || a.status != b.status
                        || a.icon_name != b.icon_name
                        || a.icon_theme_path != b.icon_theme_path
                        || a.tooltip != b.tooltip
                        || a.item_is_menu != b.item_is_menu
                        || a.menu_path != b.menu_path
                        || a.icon
                            .as_ref()
                            .map(|i| (i.width, i.height, i.rgba.as_slice()))
                            != b.icon
                                .as_ref()
                                .map(|i| (i.width, i.height, i.rgba.as_slice()))
                })
        };
        let changed = lists_differ(&self.tray_items, &snapshot.items)
            || lists_differ(&self.registered_tray_items, &snapshot.registered_items);

        self.tray_items = snapshot.items;
        self.registered_tray_items = snapshot.registered_items;
        if changed {
            for dock in &mut self.docks {
                dock.status_strip_rendered = false;
                if let Some(block) = dock.running_apps_block_surface.as_mut() {
                    // A key can retain its identity while the tray client updates its icon.
                    // Force a redraw and texture refresh from the new snapshot pixels.
                    block.last_icon_dimensions = [None; crate::types::RUNNING_APP_GRID_CAPACITY];
                }
            }
        }
        changed
    }

    pub fn apply_background_apps(&mut self, apps: Vec<crate::models::BackgroundApp>) -> bool {
        let changed = self.background_apps.len() != apps.len()
            || self
                .background_apps
                .iter()
                .zip(&apps)
                .any(|(current, next)| {
                    current.key != next.key
                        || current.app_id != next.app_id
                        || current.name != next.name
                        || current
                            .icon
                            .as_ref()
                            .map(|icon| (icon.width, icon.height, icon.rgba.as_slice()))
                            != next
                                .icon
                                .as_ref()
                                .map(|icon| (icon.width, icon.height, icon.rgba.as_slice()))
                });

        self.background_apps = apps;
        if changed {
            for dock in &mut self.docks {
                if let Some(block) = dock.running_apps_block_surface.as_mut() {
                    block.last_icon_dimensions = [None; crate::types::RUNNING_APP_GRID_CAPACITY];
                }
            }
        }
        changed
    }

    pub fn tray_item_at_surface(
        &self,
        surface: &WlSurface,
        local_x: f64,
        local_y: f64,
    ) -> Option<usize> {
        let is_tray_surface = self.docks.iter().any(|dock| {
            dock.tray_bar
                .as_ref()
                .is_some_and(|bar| bar.surface.id() == surface.id())
        });
        let tray_height = {
            let item_count = self.tray_items.len();
            if item_count == 0 {
                72
            } else {
                let rows = item_count.div_ceil(2);
                let content_height = rows as i32 * 24 + rows.saturating_sub(1) as i32 * 8;
                (content_height + 16).max(72)
            }
        };
        if !is_tray_surface
            || self.tray_items.is_empty()
            || local_x < 0.0
            || local_y < 0.0
            || local_y >= tray_height as f64
        {
            return None;
        }
        let item_count = self.tray_items.len();
        let (width, height) = if item_count == 0 {
            (0, 72)
        } else {
            let rows = item_count.div_ceil(2);
            let content_height = rows as i32 * 24 + rows.saturating_sub(1) as i32 * 8;
            let h = (content_height + 16).max(72);
            (76, h)
        };
        let x = local_x.round() as i32;
        let y = local_y.round() as i32;
        (0..item_count).find(|index| {
            let rows = item_count.div_ceil(2);
            let row = *index / 2;
            let first_index_in_row = row * 2;
            let items_in_row = (item_count - first_index_in_row).min(2) as i32;
            let row_width = items_in_row * 24 + items_in_row.saturating_sub(1) * 8;
            let column = (*index % 2) as i32;
            let icon_x = (width - row_width) / 2 + column * (24 + 8);
            let content_height = rows as i32 * 24 + rows.saturating_sub(1) as i32 * 8;
            let top = (height - content_height) / 2;
            let icon_y = top + row as i32 * (24 + 8);
            (icon_x..icon_x + 24).contains(&x) && (icon_y..icon_y + 24).contains(&y)
        })
    }

    /// Returns the parent-dock-local offset for a subsurface/popup surface, if known.
    /// Used to map child-surface pointer coordinates into main dock space.
    pub fn surface_offset_in_dock_space(&self, surface: &WlSurface) -> Option<(f32, f32)> {
        for dock in &self.docks {
            let candidates: [Option<&crate::types::PopupSurface>; 11] = [
                dock.tray_bar.as_ref(),
                dock.status_widget_bar.as_ref(),
                dock.audio_player_bar.as_ref(),
                dock.system_status_bar.as_ref(),
                dock.context_menu_popup.as_ref(),
                dock.window_list_popup.as_ref(),
                dock.hover_popup.as_ref(),
                dock.audio_popup.as_ref(),
                dock.bluetooth_popup.as_ref(),
                dock.rclone_popup.as_ref(),
                dock.process_popup.as_ref(),
            ];
            for popup in candidates.into_iter().flatten() {
                if popup.surface.id() == surface.id() {
                    return Some((popup.position.0 as f32, popup.position.1 as f32));
                }
            }
        }
        None
    }

    pub fn is_status_tray_bar_surface(&self, surface: &WlSurface) -> bool {
        self.docks.iter().any(|dock| {
            dock.tray_bar
                .as_ref()
                .is_some_and(|bar| bar.surface.id() == surface.id())
        })
    }

    pub fn is_bottom_system_status_surface(&self, surface: &WlSurface) -> bool {
        self.docks.iter().any(|dock| {
            dock.system_status_bar
                .as_ref()
                .is_some_and(|bar| bar.surface.id() == surface.id())
        })
    }

    pub fn send_tray_action(
        &self,
        index: usize,
        kind: crate::models::TrayActionKind,
        x: i32,
        y: i32,
    ) -> bool {
        let Some(item) = self.tray_items.get(index) else {
            return false;
        };
        self.tray_action_tx
            .send(crate::models::TrayAction {
                key: item.key.clone(),
                service_name: item.service_name.clone(),
                object_path: item.object_path.clone(),
                interface_name: item.interface_name.clone(),
                menu_path: item.menu_path.clone(),
                kind,
                x,
                y,
            })
            .is_ok()
    }

    pub fn send_tray_action_for_key(
        &self,
        key: &str,
        kind: crate::models::TrayActionKind,
        x: i32,
        y: i32,
    ) -> bool {
        let Some(item) = self
            .registered_tray_items
            .iter()
            .find(|item| item.key == key)
            .or_else(|| self.tray_items.iter().find(|item| item.key == key))
        else {
            return false;
        };
        self.tray_action_tx
            .send(crate::models::TrayAction {
                key: item.key.clone(),
                service_name: item.service_name.clone(),
                object_path: item.object_path.clone(),
                interface_name: item.interface_name.clone(),
                menu_path: item.menu_path.clone(),
                kind,
                x,
                y,
            })
            .is_ok()
    }

    fn widget_button_at_surface(&self, surface: &WlSurface, x: f64, y: f64, index: usize) -> bool {
        let on_widget_bar = self.is_status_widget_bar_surface(surface);
        if !on_widget_bar {
            return false;
        }
        // Two-column, two-row arrangement: storage/processes above, audio/Bluetooth below
        let button_xs = [7, 41, 7, 41];
        let button_ys = [5, 5, 39, 39];
        let button_size = 28;
        let (Some(left), Some(top)) =
            (button_xs.get(index).copied(), button_ys.get(index).copied())
        else {
            return false;
        };
        let (x, y) = (x.round() as i32, y.round() as i32);
        (left..left + button_size).contains(&x) && (top..top + button_size).contains(&y)
    }

    pub fn is_status_widget_bar_surface(&self, surface: &WlSurface) -> bool {
        self.docks.iter().any(|dock| {
            dock.status_widget_bar
                .as_ref()
                .is_some_and(|bar| bar.surface.id() == surface.id())
        })
    }

    pub fn is_audio_player_surface(&self, surface: &WlSurface) -> bool {
        self.docks.iter().any(|dock| {
            dock.audio_player_bar
                .as_ref()
                .is_some_and(|bar| bar.surface.id() == surface.id())
        })
    }

    pub fn audio_player_expanded_on_surface(&self, surface: &WlSurface) -> bool {
        self.docks.iter().any(|dock| {
            dock.audio_player_bar
                .as_ref()
                .is_some_and(|bar| bar.surface.id() == surface.id())
                && dock.audio_player_expanded
        })
    }

    pub fn set_audio_player_expanded(&mut self, surface: &WlSurface, expanded: bool) -> bool {
        for dock in &mut self.docks {
            if dock
                .audio_player_bar
                .as_ref()
                .is_some_and(|bar| bar.surface.id() == surface.id())
            {
                if dock.audio_player_expanded != expanded {
                    dock.audio_player_expanded = expanded;
                    return true;
                }
                return false;
            }
        }
        false
    }

    pub fn audio_button_at_surface(&self, surface: &WlSurface, x: f64, y: f64) -> bool {
        if self.is_audio_player_surface(surface) {
            let (x, y) = (x.round() as i32, y.round() as i32);
            let expanded = self.audio_player_expanded_on_surface(surface);
            if expanded {
                return (0..240).contains(&x) && (0..60).contains(&y);
            }
            return (0..120).contains(&x) && (0..60).contains(&y);
        }
        self.widget_button_at_surface(surface, x, y, 2)
    }

    pub fn media_control_at_surface(
        &self,
        surface: &WlSurface,
        x: f64,
        y: f64,
    ) -> Option<crate::models::MediaControl> {
        if !self.is_audio_player_surface(surface) || self.audio_snapshot.media_status.is_none() {
            return None;
        }
        let (x, y) = (x.round() as i32, y.round() as i32);
        let expanded = self.audio_player_expanded_on_surface(surface);
        // Play/pause button hit area
        if (100..120).contains(&x) && (20..40).contains(&y) {
            return Some(crate::models::MediaControl::PlayPause);
        }
        if expanded {
            if (80..100).contains(&x) && (20..40).contains(&y) {
                return Some(crate::models::MediaControl::Previous);
            }
            if (120..140).contains(&x) && (20..40).contains(&y) {
                return Some(crate::models::MediaControl::Next);
            }
        }
        None
    }

    pub fn bluetooth_button_at_surface(&self, surface: &WlSurface, x: f64, y: f64) -> bool {
        self.widget_button_at_surface(surface, x, y, 3)
    }

    /// Returns which standalone widget icon is under the pointer on the dashed block.
    pub fn standalone_widget_at_dashed_block(
        &self,
        surface: &WlSurface,
        x: f64,
        y: f64,
    ) -> Option<crate::app::standalone_widgets::StandaloneWidget> {
        let on_dashed_block = self.docks.iter().any(|dock| {
            dock.dashed_block_surface
                .as_ref()
                .is_some_and(|block| block.surface.wl_surface() == surface)
        });
        on_dashed_block
            .then(|| crate::app::dashed_block::standalone_widget_icon_at(x, y, &self.config))
            .flatten()
    }

    /// Calculate the screen position for the Bluetooth widget window.
    ///
    /// Returns (x, y) in logical screen coordinates, positioned to the right
    /// of the dashed block with a 4px gap. The widget uses these coordinates
    /// via environment variables passed to the spawned process.
    pub fn bluetooth_widget_position(&self) -> (i32, i32) {
        let config = &self.config;
        let gap = config.dashed_block_gap_from_dock as i32;
        let margin = config.margin;
        let db_width = config.dashed_block_width as i32;
        let db_height = config.dashed_block_height as i32;
        let bt_gap: i32 = 4; // gap between dashed block and BT widget

        let dock = self.docks.first();
        let Some(dock) = dock else {
            return (0, 0);
        };

        let output_size = self
            .output_state
            .info(&dock.output)
            .and_then(|info| info.logical_size)
            .unwrap_or((1920, 1080));
        let output_width = output_size.0;
        let output_height = output_size.1;
        let dock_width = dock.width as i32;
        let surface_height = dock.height as i32;

        // Calculate the dashed block's left edge (screen X coordinate)
        let db_left = match config.anchor {
            crate::config::DockAnchor::Bottom => {
                let dock_right_edge = (output_width / 2) + (dock_width / 2);
                dock_right_edge + gap
            }
            crate::config::DockAnchor::Top => {
                let dock_right_edge = (output_width / 2) + (dock_width / 2);
                dock_right_edge + gap
            }
            crate::config::DockAnchor::Left => {
                let dock_bottom_edge = (output_height / 2) + (surface_height / 2);
                dock_bottom_edge + gap
            }
            crate::config::DockAnchor::Right => {
                let dock_bottom_edge = (output_height / 2) + (surface_height / 2);
                dock_bottom_edge + gap
            }
        };

        // Calculate the BT widget's X: dashed block left + block width + gap
        let bt_x = db_left + db_width + bt_gap;

        // Calculate the BT widget's Y: aligned vertically with the dashed block
        let bt_y = match config.anchor {
            crate::config::DockAnchor::Bottom => {
                output_height - surface_height - margin - db_height
            }
            crate::config::DockAnchor::Top => margin + surface_height,
            crate::config::DockAnchor::Left => {
                let dock_bottom_edge = (output_height / 2) + (surface_height / 2);
                let db_bottom = dock_bottom_edge + gap;
                output_height - db_bottom - margin - db_height
            }
            crate::config::DockAnchor::Right => {
                let dock_bottom_edge = (output_height / 2) + (surface_height / 2);
                let db_bottom = dock_bottom_edge + gap;
                output_height - db_bottom - margin - db_height
            }
        };

        (bt_x, bt_y)
    }

    pub fn send_audio_action(&self, action: crate::models::AudioAction) -> bool {
        self.audio_action_tx.send(action).is_ok()
    }

    /// Send an app-stream volume update and optimistically refresh the local snapshot.
    pub fn set_audio_stream_volume(&mut self, node_id: u32, volume: f32) -> bool {
        if !volume.is_finite() {
            return false;
        }
        let volume = volume.clamp(0.0, crate::models::MAX_STREAM_VOLUME);
        if let Some(stream) = self
            .audio_snapshot
            .streams
            .iter_mut()
            .find(|stream| stream.id == node_id)
        {
            stream.volume = volume;
        }
        self.needs_redraw = true;
        self.send_audio_action(crate::models::AudioAction::SetStreamVolume { node_id, volume })
    }

    /// Set a PipeWire application stream's mute state and redraw the window list immediately.
    pub fn set_audio_stream_muted(&mut self, node_id: u32, muted: bool) -> bool {
        if let Some(stream) = self
            .audio_snapshot
            .streams
            .iter_mut()
            .find(|stream| stream.id == node_id)
        {
            stream.muted = muted;
        } else {
            return false;
        }
        self.needs_redraw = true;
        self.send_audio_action(crate::models::AudioAction::SetStreamMute { node_id, muted })
    }

    /// Sends a browser tab control and requests a redraw after dispatch.
    pub(crate) fn send_browser_tab_command(
        &mut self,
        tab: &crate::services::browser_tabs::BrowserTab,
        command: crate::services::browser_tabs::BrowserTabCommand,
    ) -> bool {
        use crate::services::browser_tabs::BrowserTabCommand;

        let Some(bridge) = self.browser_tabs_bridge.as_mut() else {
            return false;
        };
        let result = match command {
            BrowserTabCommand::SetTabVolume { volume, .. } => bridge.set_tab_volume(tab, volume),
            BrowserTabCommand::SetTabMute { muted, .. } => bridge.set_tab_muted(tab, muted),
            command => bridge.send_command(tab, command),
        };
        match result {
            Ok(()) => {
                self.needs_redraw = true;
                true
            }
            Err(error) => {
                tracing::debug!(%error, tab_id = tab.tab_id, "Failed to send browser tab command");
                false
            }
        }
    }

    pub fn send_bluetooth_action(&self, action: crate::models::BluetoothAction) -> bool {
        self.bluetooth_action_tx.send(action).is_ok()
    }

    pub fn rclone_button_at_surface(&self, surface: &WlSurface, x: f64, y: f64) -> bool {
        self.widget_button_at_surface(surface, x, y, 0)
    }

    pub fn process_button_at_surface(&self, surface: &WlSurface, x: f64, y: f64) -> bool {
        self.widget_button_at_surface(surface, x, y, 1)
    }

    pub fn set_rclone_monitor_enabled(&self, enabled: bool) {
        let _ = self.rclone_monitor_tx.send(enabled);
    }

    pub fn set_process_monitor_enabled(&self, enabled: bool) {
        let _ = self.process_monitor_tx.send(enabled);
    }
}

/// Generates a blank/generic 48x48 RGBA fallback icon when an icon cannot be found anywhere
pub(crate) fn load_generic_fallback_bytes() -> Option<(Vec<u8>, u32)> {
    let size = 48;
    let total_bytes = (size * size * 4) as usize;
    let mut rgba = vec![0u8; total_bytes];

    // Efficiently fill buffer using fixed 4-byte RGBA chunks (128, 128, 128, 180)
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.copy_from_slice(&[128, 128, 128, 180]);
    }

    Some((rgba, size))
}

impl AppState {
    pub fn window_id_for_object(&self, object_id: &ObjectId) -> Option<WindowId> {
        let id = WindowId(object_id.clone());
        self.windows.contains_key(&id).then_some(id)
    }

    pub fn window_state(&self, object_id: &ObjectId) -> Option<&WindowState> {
        self.window_id_for_object(object_id)
            .and_then(|id| self.windows.get(&id))
    }

    pub fn window_state_mut(&mut self, object_id: &ObjectId) -> Option<&mut WindowState> {
        let id = self.window_id_for_object(object_id)?;
        self.windows.get_mut(&id)
    }

    pub fn window_handle(&self, object_id: &ObjectId) -> Option<&wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1>{
        self.window_handles.get(object_id)
    }

    pub fn window_handle_mut(&mut self, object_id: &ObjectId) -> Option<&mut wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1>{
        self.window_handles.get_mut(object_id)
    }

    /// Projects the authoritative registry into the live state tree.
    pub fn sync_system_registry(&mut self) {
        self.sync_live_state_from_registry();
    }

    /// Mirrors the first discovered media-bearing window into the UI state.
    /// Rebuilds the live state projections from the authoritative registry.
    /// This is intentionally a projection step: resolvers and listeners own discovery,
    /// while state owns the fast, UI-facing representation.
    pub fn sync_live_state_from_registry(&mut self) {
        self.applications.clear();
        let mut old_windows = std::mem::take(&mut self.windows);
        self.processes.clear();
        self.outputs.clear();

        for (app_id, app) in &self.system_registry.applications {
            let mut live = ApplicationState::new(app_id.clone());
            live.identifier = app.identity.identifier.clone();
            live.name = app.identity.name.clone();
            live.version = app.identity.version.clone();
            live.icon = app.identity.icon.clone();
            live.category = app.identity.category.clone();
            live.binary = app.binary.clone();
            live.running = app.status.running;
            live.foreground = app.status.foreground;
            live.background = app.status.background;
            live.attention = app.status.attention;
            live.paused = app.status.paused || app.status.suspended;
            live.stuck = app.status.stuck;
            live.locked = app.status.locked;
            live.media_active = false;
            live.media = None;
            live.capabilities = app.capabilities.clone();
            live.platform = app.platform.clone();
            live.runtime = app.runtime.clone();
            live.packaging = app.packaging.clone();
            live.distribution = app.distribution.clone();
            live.resolution_confidence = app.resolution_confidence;
            live.resolution_trace = app.resolution_trace.clone();
            live.process_count = app.processes.len();
            live.window_count = app.windows.len();
            self.applications.insert(app_id.clone(), live);
        }

        for (id, window) in &self.system_registry.windows {
            let mut live = old_windows
                .remove(id)
                .unwrap_or_else(|| WindowState::new(id.clone()));
            live.id = id.clone();
            live.app_id = Some(window.app_id.clone());
            live.process_id = window.process_id;
            live.title = window.title.clone();
            live.geometry = window.geometry;
            live.capabilities = window.capabilities.clone();
            live.output_id = window.outputs.first().cloned();
            live.output_ids = window.outputs.clone();
            live.status = window.status;
            live.priority = window.priority;
            live.layer = window.layer;
            live.focused = window.is_activated;
            live.foreground = window.is_foreground;
            live.background = window.is_background;
            live.minimized = window.is_minimized;
            live.locked = window.is_locked;
            live.order_index = window.order_index;
            live.media = window.media.clone();
            live.resolution_confidence = window.resolution_confidence;
            live.resolution_trace = window.resolution_trace.clone();
            if window.geometry.width > 0 && window.geometry.height > 0 {
                live.areas.outer = Some(crate::geometry::Rect::new(
                    window.geometry.x as f64,
                    window.geometry.y as f64,
                    window.geometry.width as f64,
                    window.geometry.height as f64,
                ));
                live.areas.content = live.areas.outer;
                live.areas.main = live.areas.outer;
            }
            live.input.input_region = live.areas.input.or(live.areas.content);
            live.visible = !window.is_minimized;
            live.input.accepts_input = !live.locked && live.visible;
            self.windows.insert(id.clone(), live);
        }

        for (pid, process) in &self.system_registry.processes {
            let mut live = ProcessState::new(*pid);
            live.app_id = process.app_id.clone();
            live.parent_pid = process.ppid;
            live.binary = process.binary.clone();
            live.runtime = process.runtime.clone();
            live.packaging = process.packaging.clone();
            live.distribution = process.distribution.clone();
            live.platform = process.platform.clone();
            live.responding = process.status.responding;
            live.health = if !process.status.running {
                ProcessHealthState::Stopped
            } else if !process.status.responding {
                ProcessHealthState::Unresponsive
            } else {
                ProcessHealthState::Running
            };
            live.executable_path = process.binary.path.clone();
            live.resolution_confidence = process.resolution_confidence;
            live.resolution_trace = process.resolution_trace.clone();
            self.processes.insert(*pid, live);
        }

        for (id, output) in &self.system_registry.outputs {
            let live = LiveOutputState {
                output_id: Some(id.clone()),
                connected: output.status.enabled,
                scale_factor: output.scale_factor,
                width: output.geometry.width,
                height: output.geometry.height,
                refresh_hz: output.refresh_rate_hz,
                ..LiveOutputState::default()
            };
            self.outputs.insert(id.clone(), live);
        }

        self.system.outputs = self.outputs.keys().cloned().collect();
        self.system.active = !self.system.outputs.is_empty();
        self.system.touch();

        // Media is associated with windows; project it upward to the owning app.
        for window in self.windows.values() {
            if let (Some(app_id), Some(media)) = (&window.app_id, &window.media) {
                if let Some(app) = self.applications.get_mut(app_id) {
                    app.media_active = true;
                    app.media = Some(media.clone());
                }
            }
        }

        self.sync_media_state_from_registry();
        self.invalidate_dock_app_cache();
    }

    pub fn sync_media_state_from_registry(&mut self) {
        let snapshot = self
            .system_registry
            .media_windows()
            .into_iter()
            .next()
            .map(|window| (window.id.0.clone(), window.media.clone()));

        if let Some((window_id, media)) = snapshot {
            self.media_state.target_window = Some(window_id.clone());
            self.media_state.media_link = media.clone();
            if let Some(link) = media.as_ref() {
                self.media_state.is_playing = link.is_playing;
                self.media_state.muted = link.muted;
                self.media_state.volume = link.volume;
                self.media_state.position_ms = link.position_ms;
                self.media_state.duration_ms = link.duration_ms;
            } else {
                self.media_state.is_playing = false;
                self.media_state.muted = false;
                self.media_state.volume = None;
                self.media_state.position_ms = None;
                self.media_state.duration_ms = None;
            }

            let target = crate::models::system::WindowId(window_id.clone());
            self.media.target_window = Some(target.clone());
            self.media.active_app = self
                .windows
                .get(&target)
                .and_then(|window| window.app_id.clone());
            self.media.media_link = media;
            self.media.is_playing = self
                .media
                .media_link
                .as_ref()
                .map(|link| link.is_playing)
                .unwrap_or(false);
        } else {
            self.media_state.target_window = None;
            self.media_state.media_link = None;
            self.media_state.is_playing = false;
            self.media.clear();
        }
    }
}
