//! Core data types for the dock application.
//!
//! Defines all major structs and enums used across the codebase:
//! - `DockInstance` — per-output dock surface and its popup subsurfaces
//! - `PopupSurface` — a Wayland subsurface for popups (window list, context menu, etc.)
//! - `InteractionState` — pointer hover, drag, and menu state
//! - `MenuState` / `WindowListState` — typed popup states via `PopupState<T>`
//! - `DockRenderState` — snapshot passed to renderers each frame
//! - `PinItem` — a single dock icon with position and running state
//! - `DndState` — drag-and-drop application state
//! - `MediaWindowState` — media player link to a window
//! - `ContextMenuItem` / `MenuItemType` — right-click context menu items

use wayland_client::backend::ObjectId;
use wayland_client::protocol::{
    wl_output::WlOutput, wl_subsurface::WlSubsurface, wl_surface::WlSurface,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1;
// SCTK Types
use smithay_client_toolkit::shell::wlr_layer::LayerSurface;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::slot::Buffer;

// Wayland Protocols
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::WpFractionalScaleV1;

use std::collections::{HashMap, HashSet};
use std::time::Instant;

// Project Types
use crate::geometry::{Point, Rect};
use crate::graphics::fade::FadeAnimation;
use crate::models::system::OfferId;
use crate::models::MediaWindowLink;
use crate::state::AppState;
use crate::DesktopAction;

/// Local calendar minute and date/time placement settings used to invalidate clock rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateTimeRenderKey {
    pub(crate) year: i32,
    pub(crate) month: i32,
    pub(crate) day: i32,
    pub(crate) hour: i32,
    pub(crate) minute: i32,
    pub(crate) account_enabled: bool,
    pub(crate) account_on_right: bool,
    pub(crate) account_font_size: u32,
    pub(crate) account_offset_x: i32,
    pub(crate) account_offset_y: i32,
    pub(crate) time_offset_x: i32,
    pub(crate) time_offset_y: i32,
    pub(crate) date_offset_x: i32,
    pub(crate) date_offset_y: i32,
}

// --- Unified Interaction State ---

/// Internal dock state used to build the rendered icon layout and animations.
#[derive(Clone, Debug)]
pub struct DockState {
    /// Pinned apps with their positions and running state
    pub pins: Vec<PinItem>,
    /// Index of the currently hovered icon (for highlight rendering)
    pub hovered_index: Option<usize>,
    /// Current dock visibility alpha (0.0 = hidden, 1.0 = fully visible)
    pub current_visibility_alpha: f32,
    /// Dock panel bounding rectangle in screen coordinates
    pub panel_rect: Rect,
    /// Fade animation for dock show/hide transitions
    pub fade: FadeAnimation,
}

/// A single pinned application icon in the dock.
#[derive(Clone, Debug)]
pub struct PinItem {
    /// Application ID (e.g., "org.wezfurlong.wezterm")
    pub app_id: String,
    /// X position in the dock row (in pixels)
    pub x: i32,
    /// Y position (usually 0 for horizontal dock)
    pub y: i32,
    /// Icon size in pixels
    pub size: usize,
    /// HiDPI scale factor for this icon
    pub scale_factor: f32,
    /// Whether the app has running windows
    pub is_running: bool,
    /// Whether the app has the focused window
    pub is_activated: bool,
    /// Number of running windows for this app
    pub running_count: usize,
    /// Unity launcher badge count (e.g., notification count)
    pub badge_count: Option<u32>,
}

/// Snapshot of dock state passed to the renderer each frame.
///
/// Contains all data needed to render one frame of the dock: icon positions,
/// running state, icon images, badges, and pointer position.
pub struct DockRenderState<'a> {
    /// Physical width of the dock buffer (scaled by HiDPI)
    pub phys_width: u32,
    /// Physical height of the dock buffer
    pub phys_height: u32,
    /// HiDPI scale factor (e.g., 1.0 for standard, 2.0 for HiDPI)
    pub scale_factor: f64,
    /// Logical dock height in pixels
    pub dock_height: usize,
    /// Dock alpha for fade-in/out animations
    pub alpha: f32,
    /// Ordered list of pinned app IDs in the dock
    pub apps_in_dock: &'a [String],
    /// Map from app_id to its running window states
    pub running_by_app: &'a std::collections::HashMap<String, Vec<&'a crate::state::WindowState>>,
    /// Cache of loaded icon images (RGBA bytes + width)
    /// **FIX (v1.5.5)**: Changed from `Vec<u8>` to `Arc<[u8]>` for shared ownership.
    pub icon_cache: &'a std::collections::HashMap<String, (std::sync::Arc<[u8]>, u32)>,
    /// Unity badge updates per app
    pub badges: &'a std::collections::HashMap<String, crate::models::BadgeUpdate>,
    /// Whether a drag operation is in progress
    pub is_dragging: bool,
    /// App ID being dragged (for reordering)
    pub dragged_app_id: Option<&'a String>,
    /// Current pointer position in dock coordinates
    pub pointer_position: (i32, i32),
}

/// Identifier for which popup menu is currently active.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuId {
    /// Right-click context menu (Launch, Focus, Unpin, Quit)
    ContextMenu,
    /// App-specific menu (e.g., tray item menu)
    AppMenu,
}

/// Tracks pointer interaction state: which icon is hovered, which menu is open,
/// and whether a drag operation is in progress.
#[derive(Clone, Debug)]
pub struct InteractionState {
    /// Index of the currently hovered dock icon
    pub hovered_icon: Option<usize>,
    /// **FIX (v1.5.5)**: Last known hovered icon, used to detect hover state
    /// changes (icon entered/left) vs pixel movement. Only hover state changes
    /// trigger immediate redraws; pixel movement is rate-limited to 75 FPS.
    pub last_hovered_icon: Option<usize>,
    /// **FIX**: Last known pointer position, used to detect cursor movement
    /// when the window list popup is open. Wayland motion events may be delayed
    /// or batched by the compositor, so we track position changes independently
    /// to ensure the highlight updates without a 1-second delay.
    pub last_pointer_position: Point,
    /// Which popup menu is currently hovered (context menu or app menu)
    pub hovered_menu: Option<MenuId>,
    /// Index of the icon being dragged (for reordering)
    pub dragging_icon: Option<usize>,
    /// Current pointer position in screen coordinates
    pub pointer_position: Point,
    /// Whether the pointer is inside the dock area
    pub pointer_inside: bool,
    /// Whether the pointer is near the dock (for proximity-based show)
    pub is_pointer_near: bool,
    /// The Wayland surface that currently has keyboard focus
    pub focused_surface: Option<WlSurface>,
}

impl InteractionState {
    pub fn new() -> Self {
        Self {
            hovered_icon: None,
            last_hovered_icon: None,
            last_pointer_position: Point { x: 0.0, y: 0.0 },
            hovered_menu: None,
            dragging_icon: None,
            pointer_position: Point { x: 0.0, y: 0.0 },
            pointer_inside: false,
            is_pointer_near: false,
            focused_surface: None,
        }
    }
}

impl Default for InteractionState {
    fn default() -> Self {
        Self::new()
    }
}

// --- Surfaces & Layouts ---

/// A Wayland subsurface used for popups (window list, context menu, audio panel, etc.).
///
/// Each popup is a separate subsurface attached to the main dock surface,
/// allowing independent rendering and fade animations.
pub struct PopupSurface {
    pub subsurface: WlSubsurface,
    pub surface: WlSurface,
    pub current_buffer: Option<Buffer>,
    pub width: u32,
    pub height: u32,
    pub current_app_id: Option<String>,
    /// Position of the popup subsurface in dock-surface logical coordinates.
    /// This is the authoritative coordinate used to map pointer events back
    /// into dock coordinates.
    pub position: (i32, i32),
    /// Cached opaque popup pixels. Fade frames reuse this content instead of
    /// rerasterizing backgrounds, separators, and glyphs.
    pub cached_content: Vec<u8>,
    pub cached_phys_width: i32,
    pub cached_phys_height: i32,
    /// Tracks when the input region geometry changes so we avoid redundant
    /// WlRegion recreation on every frame.
    pub input_region_key: u64,
    /// Content hash for the window list popup: combines window titles, count,
    /// and the PipeWire capture generation counter. When this matches the
    /// previous frame's hash, the entire render pipeline is skipped.
    ///
    /// **FIX (v1.5.5)**: Added to support content-hash caching. Without this field,
    /// the popup had no way to remember the previous frame's hash, so it either
    /// rendered every frame (wasting GPU work) or couldn't implement caching at all.
    pub last_content_hash: u64,
    /// Last PipeWire capture generation counter value used for the GPU texture upload,
    /// keyed by PipeWire node ID. When the current generation matches this value for a given
    /// stream, the texture upload is skipped because the underlying frame hasn't changed.
    ///
    /// Using a HashMap keyed by node_id (instead of stream index) fixes two bugs:
    /// - Frozen frames: switching between windows used the wrong baseline.
    /// - Stale cache: stream indices shift when earlier streams are removed,
    ///   causing cache collisions when a new stream inherits an old index.
    ///   The node_id is stable for the lifetime of a stream, so it never shifts.
    pub last_texture_generation: std::collections::HashMap<u32, u64>,
}

impl PopupSurface {
    pub fn destroy(self) {
        // Unmap the surface first
        self.surface.attach(None, 0, 0);
        self.surface.commit();

        // Destroy Wayland protocol objects on the server
        self.subsurface.destroy();
        self.surface.destroy();
    }
}

/// A separate layer surface for the date/time block widget (right side of dock).
///
/// Positioned to the right of the dock as a floating widget with dashed
/// green borders displaying time, day+month, and year.
pub struct DateTimeBlockSurface {
    pub surface: LayerSurface,
    pub current_buffer: Option<Buffer>,
    pub width: u32,
    pub height: u32,
    pub cached_content: Vec<u8>,
    pub cached_phys_width: i32,
    pub cached_phys_height: i32,
    /// Bounds of the current account-row Wayland input region.
    pub user_menu_input_region: (i32, i32, i32, i32),
    /// Whether the account actions menu is currently mapped.
    pub user_menu_open: bool,
    /// Whether the pointer is over the account button or its open popup.
    pub user_menu_pointer_inside: bool,
    /// Start time for the account popup's delayed auto-hide after pointer leave.
    pub user_menu_close_timer: Option<std::time::Instant>,
    /// Currently hovered account-menu row, when the popup is mapped.
    pub user_menu_hovered_row: Option<usize>,
    /// Interactive account menu rendered above or below this layer surface.
    pub user_menu_popup: Option<PopupSurface>,
}

/// A full-output layer surface containing the interactive Desktop-file grid.
pub struct ScreenGridSurface {
    /// Dedicated transparent bottom-layer surface behind ordinary application windows.
    pub surface: LayerSurface,
    /// Current output width in logical pixels.
    pub width: u32,
    /// Current output height in logical pixels.
    pub height: u32,
    /// Shared-memory buffer currently attached to the surface.
    pub current_buffer: Option<Buffer>,
    /// Physical width of the currently attached buffer.
    pub cached_phys_width: i32,
    /// Physical height of the currently attached buffer.
    pub cached_phys_height: i32,
    /// Border/grid color used for the currently attached buffer.
    pub cached_color: Option<(u8, u8, u8)>,
    /// Grid and rectangle appearance key used for the attached buffer.
    pub cached_style: Option<[u32; 14]>,
    /// File-grid revision used for the currently attached buffer.
    pub cached_revision: u64,
    /// Source wallpaper pixels currently represented by `cached_wallpaper_pixels`.
    pub cached_wallpaper_source: Option<std::sync::Arc<[u8]>>,
    /// Scaled wallpaper pixels for this surface's physical dimensions.
    pub cached_wallpaper_pixels: Option<std::sync::Arc<[u8]>>,
    /// Physical dimensions associated with the cached wallpaper pixels.
    pub cached_wallpaper_size: (i32, i32),
    /// Whether the wallpaper cache has been initialized, including an empty image.
    pub wallpaper_cache_valid: bool,
}

/// A separate layer surface for the dashed block widget (left side of dock).
///
/// Positioned to the left of the dock as a floating widget with dashed
/// green borders displaying status icons and keyboard layout.
pub struct DashedBlockSurface {
    pub surface: LayerSurface,
    pub current_buffer: Option<Buffer>,
    pub width: u32,
    pub height: u32,
    pub cached_content: Vec<u8>,
    pub cached_phys_width: i32,
    pub cached_phys_height: i32,
}

/// Number of tray-item positions in the expanded background-app grid.
pub const RUNNING_APP_GRID_CAPACITY: usize = 7;

/// A pending left-button press on a tray item in the expandable grid.
#[derive(Clone, Debug, PartialEq)]
pub struct RunningAppGridPress {
    /// Stable StatusNotifier item key being dragged or clicked.
    pub item_key: String,
    /// Grid position where the press began.
    pub source_slot: usize,
    /// Surface-local logical coordinates where the press began.
    pub start_x: f64,
    /// Surface-local logical vertical coordinate where the press began.
    pub start_y: f64,
    /// Whether pointer motion crossed the drag threshold.
    pub dragging: bool,
    /// Cell currently under the pointer during a drag.
    pub target_slot: Option<usize>,
}

/// Configure/map state for the background-app layer surface.
///
/// Unmapping a layer surface resets its configure state. It must receive a
/// bufferless commit and a fresh configure before another buffer is attached.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunningAppsSurfaceState {
    /// Waiting for the compositor's initial configure after surface creation.
    #[default]
    AwaitingConfigure,
    /// The compositor has configured this surface and it can accept a buffer.
    Configured,
    /// The surface was unmapped and needs a bufferless commit to request configure.
    Unmapped,
    /// A remap commit was sent and the compositor's configure is pending.
    AwaitingRemapConfigure,
}

impl RunningAppsSurfaceState {
    pub fn is_configured(self) -> bool {
        self == Self::Configured
    }

    pub fn on_configure(&mut self) {
        *self = Self::Configured;
    }

    pub fn on_unmap(&mut self) {
        *self = Self::Unmapped;
    }

    /// Records that the bufferless remap commit was sent exactly once.
    pub fn request_remap(&mut self) -> bool {
        if *self == Self::Unmapped {
            *self = Self::AwaitingRemapConfigure;
            true
        } else {
            false
        }
    }
}

/// A separate layer surface containing the expandable background tray-app grid.
pub struct RunningAppsBlockSurface {
    /// Dedicated layer surface used to render the grid.
    pub surface: LayerSurface,
    /// Negotiated logical width of the background tray surface.
    pub width: u32,
    /// Negotiated logical height of the background tray surface.
    pub height: u32,
    /// The tray item assigned to each user-arrangeable grid position.
    pub item_slots: [Option<String>; RUNNING_APP_GRID_CAPACITY],
    /// Whether the grid currently displays all app slots in its anchor-aware layout.
    pub expanded: bool,
    /// Whether a left-button press is currently held on the expand control.
    pub expand_pressed: bool,
    /// Current left-button interaction, if an icon press or drag is active.
    pub pressed_icon: Option<RunningAppGridPress>,
    /// Tray item keys used by the last committed buffer.
    pub last_item_keys: [Option<String>; RUNNING_APP_GRID_CAPACITY],
    /// Tray icon dimensions used by the last committed buffer.
    pub last_icon_dimensions: [Option<(u32, u32)>; RUNNING_APP_GRID_CAPACITY],
    /// Drag source and target used by the last committed buffer.
    pub last_drag_visual: Option<(usize, Option<usize>)>,
    /// Expanded state used by the last committed buffer.
    pub last_expanded: bool,
    /// Logical surface size used by the last committed buffer.
    pub last_surface_size: (u32, u32),
    /// Alpha used by the last committed buffer, normalized to `[0, 1]`.
    pub last_alpha: f32,
    /// Whether a non-empty grid buffer is currently attached to the surface.
    pub mapped: bool,
    /// Compositor configure state, including the remap handshake after unmapping.
    pub surface_state: RunningAppsSurfaceState,
}

/// Static clickable indicator attached to the dock and positioned flush with
/// its corresponding output edge. Its shared-memory buffer is cached per scale.
pub struct DockHandleSurface {
    pub surface: WlSurface,
    pub subsurface: WlSubsurface,
    pub current_buffer: Option<Buffer>,
    pub position: (i32, i32),
    pub scale_factor: f64,
}

/// One dock instance per Wayland output (monitor).
///
/// Contains the main layer surface, all popup subsurfaces, fade animations,
/// and rendering state for a single output.
pub struct DockInstance {
    pub surface: LayerSurface,
    /// Persistent hide/show control kept visible while the app row is hidden.
    pub dock_handle_surface: Option<DockHandleSurface>,
    pub output: WlOutput,
    pub width: u32,
    /// Most recent logical width requested from the compositor.
    pub requested_width: u32,
    pub height: u32,
    pub current_buffer: Option<Buffer>,
    pub scale_notifier: Option<WpFractionalScaleV1>,
    pub scale_factor: f64,
    pub hover_popup: Option<PopupSurface>,
    pub menu_popup: Option<PopupSurface>,
    pub configured: bool,
    /// **FIX (v1.5.5)**: True after the first GPU (DMABUF) buffer is committed.
    /// Used alongside current_buffer (SHM path) so initial_dock_frame_due becomes
    /// false regardless of which rendering path is used. Without this, the GPU
    /// path never sets current_buffer, causing ~800 FPS spinning.
    pub first_gpu_buffer_committed: bool,
    /// True only after a frame containing the tray/system status strip has
    /// been attached. This forces the second startup frame even if popup-only
    /// animation would otherwise skip the main surface.
    pub status_strip_rendered: bool,
    pub context_menu_popup: Option<PopupSurface>,
    pub window_list_popup: Option<PopupSurface>,
    pub audio_popup: Option<PopupSurface>,
    pub bluetooth_popup: Option<PopupSurface>,
    pub rclone_popup: Option<PopupSurface>,
    pub process_popup: Option<PopupSurface>,
    /// Native SNI icons in a separate rounded box to the left of the app dock.
    pub tray_bar: Option<PopupSurface>,
    /// Persistent utility widget cluster in a separate rounded box to the right.
    pub status_widget_bar: Option<PopupSurface>,
    /// Always-visible media player card in its own left-side subsurface.
    pub audio_player_bar: Option<PopupSurface>,
    /// Expands the compact media player while the pointer is over its surface.
    pub audio_player_expanded: bool,
    /// Keyboard, network and clock information in a slim bar beneath the dock.
    pub system_status_bar: Option<PopupSurface>,
    /// Date/time block widget as a separate layer surface to the right of the dock.
    pub date_time_block_surface: Option<DateTimeBlockSurface>,
    /// Dashed border block widget as a separate layer surface to the left of the dock.
    pub dashed_block_surface: Option<DashedBlockSurface>,
    /// Background tray icons in a separate layer positioned by dock orientation.
    pub running_apps_block_surface: Option<RunningAppsBlockSurface>,
    /// Interactive 20×13 Desktop-file grid in the lower-left screen corner.
    pub screen_grid_surface: Option<ScreenGridSurface>,
    pub dock_state: Option<DockState>,
    pub hover_fade: FadeAnimation,
    pub menu_fade: FadeAnimation,
    pub window_list_fade: FadeAnimation,
    pub active_hovered_app: Option<(usize, String)>,
    /// Last date/time render key to skip rendering when time and account-row settings are unchanged.
    pub last_date_time_key: Option<DateTimeRenderKey>,
    /// Last alpha value for date/time block to skip rendering when unchanged.
    pub last_date_time_alpha: f32,
    /// Last alpha value for dashed block to skip rendering when unchanged.
    pub last_dashed_block_alpha: f32,
    /// Last keyboard layout rendered in the dashed block.
    pub last_dashed_block_keyboard_layout: Option<String>,
    /// Last active-network icon type rendered in the dashed block.
    pub last_dashed_block_network_is_wireless: bool,
}

/// Compositor and geometry state used to update a dock surface's input region.
pub struct DockInputRegionUpdate<'a> {
    /// Compositor used to allocate the Wayland input region.
    pub compositor_state: &'a smithay_client_toolkit::compositor::CompositorState,
    /// Whether auto-hide currently hides the dock.
    pub is_hidden: bool,
    /// Start of the dock's active icon container in surface coordinates.
    pub container_start_x: i32,
    /// Width of the dock's active icon container in surface coordinates.
    pub container_width: i32,
    /// Whether an explicit user override hides the dock.
    pub manually_hidden: bool,
    /// Edge on which the dock is anchored.
    pub anchor: &'a crate::config::DockAnchor,
    /// Wayland queue used to create the input region.
    pub qh: &'a wayland_client::QueueHandle<AppState>,
}

impl DockInstance {
    /// Update the clickable input region on the layer surface.
    ///
    /// When hidden, only a thin trigger strip at the edge is clickable.
    /// When visible, the full app row area is clickable.
    pub fn update_input_region(&self, update: DockInputRegionUpdate<'_>) {
        let DockInputRegionUpdate {
            compositor_state,
            is_hidden,
            container_start_x,
            container_width,
            manually_hidden,
            anchor,
            qh,
        } = update;
        let surface = self.surface.wl_surface();

        if manually_hidden {
            let region = compositor_state.wl_compositor().create_region(qh, ());
            surface.set_input_region(Some(&region));
            region.destroy();
        } else if is_hidden {
            let region = compositor_state.wl_compositor().create_region(qh, ());

            let margin = 5;
            let trigger_x = (container_start_x - margin).max(0);
            let trigger_w = container_width + (margin * 2);

            let trigger_h = 3;
            match anchor {
                crate::config::DockAnchor::Bottom => region.add(
                    trigger_x,
                    (self.height as i32 - trigger_h).max(0),
                    trigger_w,
                    trigger_h,
                ),
                crate::config::DockAnchor::Top => region.add(trigger_x, 0, trigger_w, trigger_h),
                crate::config::DockAnchor::Left => region.add(0, trigger_x, trigger_h, trigger_w),
                crate::config::DockAnchor::Right => region.add(
                    (self.width as i32 - trigger_h).max(0),
                    trigger_x,
                    trigger_h,
                    trigger_w,
                ),
            }

            surface.set_input_region(Some(&region));
            region.destroy();
        } else {
            let region = compositor_state.wl_compositor().create_region(qh, ());
            match anchor {
                crate::config::DockAnchor::Bottom | crate::config::DockAnchor::Top => region.add(
                    container_start_x.max(0),
                    0,
                    container_width.max(1),
                    (self.height as i32).min(crate::state::dock::DOCK_HEIGHT as i32),
                ),
                crate::config::DockAnchor::Left | crate::config::DockAnchor::Right => region.add(
                    0,
                    container_start_x.max(0),
                    (self.width as i32).max(1),
                    container_width.max(1),
                ),
            }
            surface.set_input_region(Some(&region));
            region.destroy();
        }

        surface.commit();
    }
}

/// Wayland-only protocol negotiation state. This is deliberately separate from
/// `DndState`, which is the application/UI representation consumed by interaction.
#[derive(Default, Debug)]
pub struct WaylandDndProtocolState {
    pub current_offer: Option<OfferId>,
    pub mime_types: HashMap<OfferId, HashSet<String>>,
    pub drag_x: f64,
    pub drag_y: f64,
    pub current_serial: Option<u32>,
}

impl WaylandDndProtocolState {
    pub fn clear_offer(&mut self, offer_id: &OfferId) {
        self.mime_types.remove(offer_id);
        if self.current_offer.as_ref() == Some(offer_id) {
            self.current_offer = None;
            self.current_serial = None;
        }
    }
}

// --- Drag and Drop ---

/// Application-level drag-and-drop state (UI representation).
#[derive(Default)]
pub struct DndState {
    pub current_offer: Option<ObjectId>,
    pub mime_types: Vec<String>,
    pub drag_x: f64,
    pub drag_y: f64,
    pub current_serial: Option<u32>,
    pub hovered_dock_index: Option<usize>,
}

/// Links a media player (PipeWire) to a specific Wayland window.
#[derive(Clone, Debug, Default)]
pub struct MediaWindowState {
    pub target_window: Option<ObjectId>,
    pub media_link: Option<MediaWindowLink>,
    pub is_playing: bool,
    pub muted: bool,
    pub volume: Option<f32>,
    pub position_ms: Option<u64>,
    pub duration_ms: Option<u64>,
}

// --- Context Menu ---

/// Action type for a context menu item (right-click on dock icon).
#[derive(Clone, Debug, PartialEq)]
pub enum MenuItemType {
    Focus,
    LaunchNew,
    Minimize,
    Action(DesktopAction),
    TogglePin,
    CloseApp,
    FocusWindow(ZwlrForeignToplevelHandleV1),
    TrayActivate(String),
    TraySecondaryActivate(String),
    TrayContextMenu(String),
}

/// A single row in the right-click context menu.
#[derive(Clone, Debug)]
pub struct ContextMenuItem {
    /// Display text (e.g., "Launch", "Quit Application")
    pub label: String,
    /// Action performed when clicked
    pub item_type: MenuItemType,
}

/// Tracks which dock icon is currently hovered by the pointer.
pub struct HoverState {
    /// X position of the hover highlight
    pub x: usize,
    /// App ID of the hovered icon
    pub app_id: Option<String>,
    /// Whether the hover highlight is visible
    pub is_visible: bool,
    /// When the pointer last left the dock area (for delayed hide)
    pub last_leave_time: Option<std::time::Instant>,
}

// --- Unified Popup State ---

/// Generic popup state used for both the context menu and window list popup.
///
/// `T` is the items type: `Vec<ContextMenuItem>` for context menu, `()` for window list.
pub struct PopupState<T> {
    pub target_app_id: Option<String>,
    pub target_window: Option<ObjectId>,
    /// Tray menu target, used only by the shared context-menu popup.
    pub target_tray_item: Option<String>,
    /// Optional anchor in parent dock-surface logical coordinates.
    pub anchor_override: Option<(i32, i32)>,
    pub is_open: bool,
    pub items: T,
    pub waiting_for_initial_release: bool,
    pub just_opened: bool,
    pub cursor_moved: bool,
    pub fade: FadeAnimation,
    pub last_debug_print: Instant,
    pub no_motion_timer: Option<Instant>,
    pub dock_timer: Option<Instant>,
    pub popup_timer: Option<Instant>,

    // Compatibility & Interaction fields
    pub pointer_inside_popup: bool,
    /// **FIX (v1.5.5)**: Tracks how many times the cursor entered this popup.
    /// Used for border-based closing: the popup closes when the cursor leaves,
    /// but only after the first entry. The first entry keeps it open; subsequent
    /// leaves trigger close.
    pub entry_count: u32,
    pub x: i32,
    pub y: i32,
    pub opened_by_button: Option<u32>,
    pub consecutive_false_count: u32,
    pub last_pointer_x: f64,
    pub last_pointer_y: f64,
    pub consecutive_no_motion_count: u32,
    pub consecutive_on_dock_count: u32,
    pub consecutive_on_context_menu_count: u32,
    pub consecutive_on_window_list_count: u32,
    pub context_menu_timer: Option<Instant>,
    pub window_list_timer: Option<Instant>,
}

impl<T: Default> Default for PopupState<T> {
    fn default() -> Self {
        Self {
            target_app_id: None,
            target_window: None,
            target_tray_item: None,
            anchor_override: None,
            is_open: false,
            items: T::default(),
            waiting_for_initial_release: false,
            just_opened: false,
            cursor_moved: false,
            fade: FadeAnimation::new(0.0, 1.0, 0.25), // context_menu_fade_in from config
            last_debug_print: Instant::now(),
            no_motion_timer: None,
            dock_timer: None,
            popup_timer: None,
            pointer_inside_popup: false,
            entry_count: 0,
            x: 0,
            y: 0,
            opened_by_button: None,
            consecutive_false_count: 0,
            last_pointer_x: 0.0,
            last_pointer_y: 0.0,
            consecutive_no_motion_count: 0,
            consecutive_on_dock_count: 0,
            consecutive_on_context_menu_count: 0,
            consecutive_on_window_list_count: 0,
            context_menu_timer: None,
            window_list_timer: None,
        }
    }
}

// Type aliases for clarity and backward compatibility
pub type MenuState = PopupState<Vec<ContextMenuItem>>;
pub type WindowListState = PopupState<()>;
