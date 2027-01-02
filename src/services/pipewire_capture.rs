//! # PipeWire Window Capture Service
//!
//! Captures live video frames from all open Wayland windows for the dock's
//! window list popup. This module bridges three subsystems:
//!
//! 1. **XDG Desktop Portal** (`org.freedesktop.portal.ScreenCast`) — requests
//!    screen capture permissions from the compositor via D-Bus (`zbus`). The
//!    portal creates sessions, selects source windows, and returns PipeWire
//!    node IDs and file descriptors.
//! 2. **PipeWire SPA streams** — each captured window gets a dedicated
//!    `std::thread` with its own `MainLoopRc` that continuously receives
//!    video buffers from the PipeWire node. Format negotiation requests
//!    BGRx/BGRA/RGBA/RGB with a requested range up to 75fps and 7680×4320.
//! 3. **Frame conversion** — raw video buffers are converted to RGBA with
//!    configurable downscaling (`pipewire_scale_factor`) for the popup thumbnails.
//!
//! ## Architecture
//!
//! ```text
//!  ┌─────────────┐     D-Bus      ┌──────────────────┐
//!  │  Dock App   │ ──────────────► │ XDG Desktop      │
//!  │  (main.rs)  │                 │ Portal (wlr)     │
//!  └──────┬──────┘                 └────────┬─────────┘
//!         │                                 │
//!         │  spawn_stream_thread()          │  OpenPipeWireRemote FD
//!         │  per window                     │
//!         ▼                                 ▼
//!  ┌──────────────┐              ┌──────────────────┐
//!  │ Pipewire-    │◄─────────────│ PipeWire Daemon  │
//!  │ Capture      │  SPA buffers │ (nodes per       │
//!  │ Service      │              │  window)         │
//!  └──────┬───────┘              └──────────────────┘
//!         │
//!         │  get_active_frame() → RGBA thumbnail
//!         ▼
//!  ┌──────────────┐
//!  │ Window List  │
//!  │ Popup Grid   │
//!  └──────────────┘
//! ```
//!
//! ## Window-to-Stream Matching
//!
//! Each PipeWire stream is bound to a stable Wayland window ID
//! (`protocol_id` from `foreign_toplevel`) at capture time. The binding
//! registry (`bindings: HashMap<u32, usize>`) persists across monitor
//! cycles so windows are matched by ID, not by title. Title matching
//! is only a fallback for unbound streams.
//!
//! ## Portal Integration
//!
//! - A chooser script (`chooser-all.sh`) auto-selects windows by index
//!   without showing a dialog.
//! - `persist_mode=2` makes the wlr portal remember the permission,
//!   so subsequent runs skip the chooser dialog.
//! - The wlr portal does not return a `restore_token` from `Start()` —
//!   it uses the PermissionStore internally. The in-memory `restore_token`
//!   field remains `None`, but the dialog is suppressed by the portal's
//!   built-in permission persistence.
//!
//! ## Monitor Task
//!
//! `start_monitor_inner()` runs as a background tokio task that reacts to
//! `probe_signal` notifications (fired on `WindowEvent::Created` or a terminal
//! stream state). It incrementally adds/removes streams when windows open or
//! close, and recaptures workers that exit while their window remains available.
//! A lightweight watchdog also recaptures the visible selected stream if it
//! stops delivering buffers after at least five seconds of prior activity.
//! On startup, a 1-second timeout ensures the monitor runs at least once even if
//! no probe fires.
//!
//! ## Dependencies
//!
//! - `pipewire = "0.10"` — Rust bindings for PipeWire
//! - `pipewire-sys = "0.10"` and `libspa-sys = "0.10"` — transitive low-level
//!   bindings used by the high-level `pipewire` crate, not direct Dock APIs
//! - `zbus` — D-Bus communication with XDG Desktop Portal
//! - `futures-util` — async stream handling

use crate::services::lifecycle::{ServiceHealth, ServiceState};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;

use futures_util::StreamExt;
use zbus::zvariant::{OwnedVariant, Variant};
use zbus::{Fd, OwnedObjectPath, Proxy};

use pipewire as pw;
use pw::properties::properties;
use pw::spa::pod::Pod;

/// A copied PipeWire frame with negotiated dimensions, pixel format, and bytes.
pub type PipewireFrame = Option<(u32, u32, pw::spa::param::video::VideoFormat, Arc<[u8]>)>;

/// Cached RGBA conversion, keyed by source generation and conversion geometry.
pub type CachedRgbaFrame = Option<(u64, u32, u32, f32, u32, u32, Arc<[u8]>)>;

/// Negotiated frame dimensions and PipeWire pixel format.
pub type NegotiatedVideoFormat = Option<(u32, u32, pw::spa::param::video::VideoFormat)>;

type CapturedWindowStream = (OwnedFd, u32, String, Option<(u32, u32)>, OwnedObjectPath);
type CaptureWindowResults = (Vec<CapturedWindowStream>, Option<String>);

const NO_PIPEWIRE_BUFFER_TIME: u64 = u64::MAX;
const PIPEWIRE_ACTIVITY_PROOF_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);
const PIPEWIRE_STALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const PIPEWIRE_HEALTH_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

struct PipewireStreamActivity {
    started_at: Instant,
    first_buffer_at_ms: AtomicU64,
    last_buffer_at_ms: AtomicU64,
}

impl PipewireStreamActivity {
    fn new() -> Self {
        Self {
            started_at: Instant::now(),
            first_buffer_at_ms: AtomicU64::new(NO_PIPEWIRE_BUFFER_TIME),
            last_buffer_at_ms: AtomicU64::new(NO_PIPEWIRE_BUFFER_TIME),
        }
    }

    fn record_buffer(&self) {
        self.record_buffer_at(self.started_at.elapsed());
    }

    fn record_buffer_at(&self, elapsed: std::time::Duration) {
        let elapsed_ms = elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
        let _ = self.first_buffer_at_ms.compare_exchange(
            NO_PIPEWIRE_BUFFER_TIME,
            elapsed_ms,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        self.last_buffer_at_ms.store(elapsed_ms, Ordering::Release);
    }

    fn is_stalled(&self) -> bool {
        let now = self.started_at.elapsed();
        let first = self.first_buffer_at_ms.load(Ordering::Acquire);
        let last = self.last_buffer_at_ms.load(Ordering::Acquire);
        should_recover_silent_pipewire_stream(
            (first != NO_PIPEWIRE_BUFFER_TIME).then(|| std::time::Duration::from_millis(first)),
            (last != NO_PIPEWIRE_BUFFER_TIME).then(|| std::time::Duration::from_millis(last)),
            now,
        )
    }

    #[cfg(test)]
    fn is_stalled_at(&self, now: std::time::Duration) -> bool {
        let first = self.first_buffer_at_ms.load(Ordering::Acquire);
        let last = self.last_buffer_at_ms.load(Ordering::Acquire);
        should_recover_silent_pipewire_stream(
            (first != NO_PIPEWIRE_BUFFER_TIME).then(|| std::time::Duration::from_millis(first)),
            (last != NO_PIPEWIRE_BUFFER_TIME).then(|| std::time::Duration::from_millis(last)),
            now,
        )
    }
}

/// Frame data from a single PipeWire capture stream.
///
/// Each captured window has one `StreamFrameData` instance, updated by its
/// dedicated stream thread. The selected stream retains its latest full-size
/// frame; inactive streams retain only a bounded RGBA thumbnail snapshot.
pub struct StreamFrameData {
    /// Monotonic buffer arrival times used to recover selected streams that
    /// stop delivering frames after sustained activity.
    frame_activity: Arc<PipewireStreamActivity>,
    /// Latest captured frame: (width, height, video format, tightly packed raw pixel bytes).
    /// Updated by the stream thread's `process` callback for the selected stream.
    /// Cleared when the stream becomes inactive, after refreshing its thumbnail.
    /// The byte payload is reference-counted so readers can take a stable
    /// snapshot without cloning the full frame while holding the mutex.
    /// PipeWire's borrowed buffer is copied once into this Arc because its
    /// memory is only valid for the duration of the process callback.
    ///
    /// **FIX (v1.5.5)**: Changed from `Vec<u8>` to `Arc<[u8]>` so that
    /// `get_active_frame()` clones a reference count instead of the entire
    /// pixel array (~8MB for 1080p). This eliminates the allocation hotspot
    /// that caused massive memory churn on every render frame.
    pub frame: Arc<Mutex<PipewireFrame>>,
    /// Bounded RGBA snapshot used while this stream is inactive. It is seeded
    /// from the first usable buffer, refreshed at most once per second while
    /// the window-list popup is open or closed, and refreshed when the selected
    /// stream is deselected, without retaining full-resolution PipeWire payloads.
    preview_snapshot: Arc<Mutex<PipewireFrame>>,
    /// Dimensions of the latest successfully copied frame, packed as width in
    /// the upper 32 bits and height in the lower 32 bits. This small value is
    /// retained for the stream lifetime so a cached GPU preview can be laid
    /// out after its CPU pixel payload is released and the popup is reopened.
    last_captured_dimensions: Arc<std::sync::atomic::AtomicU64>,
    /// Monotonically increasing generation counter, incremented when new full
    /// frame or thumbnail pixels are published. The render thread compares this
    /// against the last-rendered generation to skip redundant texture uploads
    /// and frame conversions when the underlying capture content hasn't changed.
    ///
    /// **FIX (v1.5.5)**: Added to enable content-hash caching in the window list
    /// popup. Without the generation counter, the popup had no way to detect
    /// whether the captured window's content changed, so it either rendered
    /// every frame (wasting GPU work) or froze (skipping valid updates).
    ///
    /// **FIX**: Uses `AtomicU64` instead of `Mutex<u64>` to eliminate lock
    /// contention between the stream thread (writer) and render thread (reader).
    /// The previous blocking `.lock()` in the process callback could starve the
    /// stream thread when the render thread held the mutex, causing FPS to drop
    /// to 2-3fps over time.
    pub generation: Arc<std::sync::atomic::AtomicU64>,
    /// Cached RGBA conversion result: (generation, width, height, rgba bytes).
    /// When the generation matches the current frame's generation, the cached
    /// result is returned directly without re-running the expensive conversion.
    /// The RGBA payload is an `Arc<[u8]>` so cache hits clone a reference count
    /// instead of the entire pixel buffer.
    /// Protected by a separate mutex so the render thread can read/write the
    /// cache without blocking the stream thread's frame updates.
    ///
    /// **FIX (v1.5.5)**: Added to cache the result of `convert_to_rgba()`, which
    /// performs bilinear interpolation and allocates a new `Vec<u8>` on every call.
    /// When the generation hasn't changed, the cache is returned directly, avoiding
    /// redundant conversions. The Arc<[u8]> payload ensures cache hits are cheap.
    ///
    /// Cache entry tuple: (gen, src_w, src_h, scale, out_w, out_h, rgba).
    /// Source dimensions and scale are stored separately from output dimensions
    /// so that downscaled frames still hit the cache correctly.
    pub cached_rgba: Arc<parking_lot::Mutex<CachedRgbaFrame>>,
    /// Negotiated video format: (width, height, format), set once during
    /// format negotiation when the stream receives its first `ParamType::Format` event.
    pub format_info: Arc<Mutex<NegotiatedVideoFormat>>,
    /// Set to `true` after format negotiation completes and the stream is activated.
    /// Used by `init_capture_service` to wait for all streams to be ready.
    pub ready: Arc<AtomicBool>,
    /// Human-readable window title, read from the chooser file after capture.
    /// May include a portal hash suffix (e.g., "dock (8f06968d...)") that is
    /// stripped by `strip_portal_hash()` for matching.
    pub title: String,
    /// Stable Wayland window ID (`protocol_id` from `foreign_toplevel`), set at
    /// capture time. Once bound, this stream is tied to this window regardless
    /// of title changes. Stored in a Mutex so the monitor task can update it
    /// after stream retention during incremental updates.
    pub window_id: Arc<Mutex<Option<u32>>>,
    /// Application ID (e.g., "microsoft-edge", "org.pcsx2.PCmanFM-Qt") extracted
    /// from the portal title or set at capture time. Used by `find_stream_by_title`
    /// to filter matches so that title-based fallback never assigns a stream from
    /// a different app. Prevents cross-app frame mixing when titles are similar.
    pub app_id: Option<String>,
    /// Set to `true` when the stream should shut down. Checked each iteration
    /// of the stream thread's main loop; when `true`, the loop breaks and the
    /// thread exits cleanly, releasing its PipeWire main loop, stream, and FD.
    pub shutdown: Arc<AtomicBool>,
    /// Handle to the dedicated OS thread running this stream's PipeWire main
    /// loop. Retained so the monitor task can join the thread after signaling
    /// shutdown, ensuring the thread actually terminates before the stream
    /// entry is removed from `stream_frames`.
    pub thread_handle: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
    /// Sender used to unblock the PipeWire main loop from `iterate()` so the
    /// thread can check the shutdown flag and exit promptly. PipeWire's
    /// `MainLoopRc::run()` blocks on `iterate()` with a timeout; sending on
    /// this channel wakes the loop so it doesn't wait up to 13 ms before
    /// noticing the shutdown flag.
    pub mainloop_quit: Arc<Mutex<Option<std::sync::mpsc::Sender<()>>>>,
    /// PipeWire node ID for this stream, returned by the portal's `Start` method.
    /// Used as a stable identity that doesn't change when streams are added or
    /// removed from `stream_frames`. Unlike the vector index, which shifts when
    /// earlier streams are removed, the node_id remains constant for the lifetime
    /// of the stream, making it safe for GPU cache keys and generation tracking.
    pub node_id: u32,
    /// XDG portal session that owns this stream; closed after the final stream
    /// associated with the session is removed.
    portal_session: OwnedObjectPath,
}

/// Snapshot of the current capture state: node IDs, titles, and window count.
///
/// Updated by `init_capture_service` on startup and by `start_monitor_inner`
/// during incremental monitor cycles. Used primarily for debugging and state
/// inspection; the render path reads from `stream_frames` directly.
pub struct CaptureState {
    /// PipeWire node IDs for each captured window, returned by the portal's
    /// `Start` method. Used to identify which node to connect the stream to.
    pub node_ids: Vec<u32>,
    /// Window titles for each captured window, read from the chooser file.
    pub titles: Vec<String>,
    /// Total number of captured windows.
    pub count: usize,
}

/// Persistent binding from a Wayland window ID to a PipeWire stream index.
///
/// Once a PipeWire stream is bound to a Wayland window, the binding persists
/// across monitor cycles. This eliminates the need for title-based matching
/// on every frame, which is fragile when multiple windows share the same title.
/// Bindings are rebuilt when streams are removed during monitor cycles.
#[derive(Clone, Debug)]
pub struct StreamBinding {
    /// Stable Wayland window ID (`protocol_id` from `foreign_toplevel`).
    pub window_id: u32,
    /// Index into `PipewireCaptureService::stream_frames`.
    pub stream_index: usize,
    /// Window title at the time the binding was created, for debugging.
    pub title_at_bind: String,
}

/// Shared, thread-safe state for the PipeWire capture service.
///
/// All fields are wrapped in `Arc<Mutex<>>` or `Arc<AtomicBool>` so they can
/// be accessed from multiple contexts:
/// - **Main thread**: reads frames via `get_active_frame()` for rendering
/// - **Stream threads**: write raw frame data continuously
/// - **Monitor task** (tokio): adds/removes streams incrementally
/// - **Draw loop**: updates `window_ids` map for stream-to-window binding
const NO_SELECTED_STREAM: u64 = u64::MAX;

struct FrameReadyNotifier {
    fd: OwnedFd,
}

impl FrameReadyNotifier {
    fn new() -> std::io::Result<Self> {
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }

        // SAFETY: eventfd returned a new, owned file descriptor.
        Ok(Self {
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
        })
    }

    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    fn notify(&self) {
        let value = 1u64;
        loop {
            let written = unsafe {
                libc::write(
                    self.fd.as_raw_fd(),
                    (&value as *const u64).cast(),
                    std::mem::size_of::<u64>(),
                )
            };
            if written == std::mem::size_of::<u64>() as isize {
                return;
            }
            if written < 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
                continue;
            }
            // EAGAIN means a notification is already pending; other failures
            // are best-effort because the next PipeWire frame will retry.
            return;
        }
    }

    fn drain(&self) -> bool {
        let mut value = 0u64;
        loop {
            let read = unsafe {
                libc::read(
                    self.fd.as_raw_fd(),
                    (&mut value as *mut u64).cast(),
                    std::mem::size_of::<u64>(),
                )
            };
            if read == std::mem::size_of::<u64>() as isize {
                return true;
            }
            if read < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
                continue;
            }
            return false;
        }
    }
}

fn should_process_pipewire_frame(
    popup_open: bool,
    selected_node_id: u64,
    stream_node_id: u32,
) -> bool {
    popup_open && selected_node_id == u64::from(stream_node_id)
}

fn should_recover_stream_state(new_state: &pw::stream::StreamState, was_ready: bool) -> bool {
    matches!(new_state, pw::stream::StreamState::Error(_))
        || (was_ready && matches!(new_state, pw::stream::StreamState::Unconnected))
}

fn portal_probe_succeeded<E>(result: &Result<bool, E>) -> bool {
    matches!(result, Ok(true))
}

fn should_recover_silent_pipewire_stream(
    first_buffer_at: Option<std::time::Duration>,
    last_buffer_at: Option<std::time::Duration>,
    now: std::time::Duration,
) -> bool {
    matches!((first_buffer_at, last_buffer_at), (Some(first), Some(last))
        if last.saturating_sub(first) >= PIPEWIRE_ACTIVITY_PROOF_WINDOW
            && now.saturating_sub(last) >= PIPEWIRE_STALL_TIMEOUT)
}

fn request_stalled_selected_stream_shutdown(
    frames: &Mutex<Vec<Arc<StreamFrameData>>>,
    popup_open: &AtomicBool,
    selected_node_id: &AtomicU64,
) -> bool {
    if !popup_open.load(Ordering::Acquire) {
        return false;
    }

    let selected_node_id = selected_node_id.load(Ordering::Acquire);
    if selected_node_id == NO_SELECTED_STREAM {
        return false;
    }

    let Some(stream) = frames.try_lock().and_then(|streams| {
        streams
            .iter()
            .find(|stream| u64::from(stream.node_id) == selected_node_id)
            .cloned()
    }) else {
        return false;
    };
    if !stream.frame_activity.is_stalled() || stream.shutdown.swap(true, Ordering::AcqRel) {
        return false;
    }

    stream.ready.store(false, Ordering::Release);
    if let Some(sender) = stream
        .mainloop_quit
        .try_lock()
        .and_then(|mut sender| sender.take())
    {
        let _ = sender.send(());
    }
    tracing::warn!(
        target: "dock::services::pipewire_capture",
        node_id = stream.node_id,
        title = %stream.title,
        "PipeWire stream stopped delivering buffers after sustained activity; requesting recapture"
    );
    true
}

fn stream_worker_finished(stream: &StreamFrameData) -> bool {
    stream
        .thread_handle
        .try_lock()
        .is_some_and(|handle| handle.as_ref().is_some_and(|worker| worker.is_finished()))
}

const PREVIEW_SNAPSHOT_REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

fn should_process_or_refresh_preview(
    is_selected: bool,
    has_preview_snapshot: bool,
    refresh_due: bool,
) -> bool {
    is_selected || !has_preview_snapshot || refresh_due
}

fn publish_preview_snapshot(
    retained: &mut Option<(u32, u32, pw::spa::param::video::VideoFormat, Arc<[u8]>)>,
    snapshot: (u32, u32, pw::spa::param::video::VideoFormat, Arc<[u8]>),
    frame_width: u32,
    frame_height: u32,
    captured_dimensions: &AtomicU64,
    generation: &AtomicU64,
) -> u64 {
    *retained = Some(snapshot);
    captured_dimensions.store(
        (u64::from(frame_width) << 32) | u64::from(frame_height),
        Ordering::Release,
    );
    generation.fetch_add(1, Ordering::Release) + 1
}

pub struct PipewireCaptureService {
    /// Current capture state: file descriptors, node IDs, titles, and count.
    /// Updated on startup and during monitor cycles.
    pub capture_state: Arc<Mutex<CaptureState>>,
    /// Vector of per-stream frame data, indexed by stream position.
    /// Each element corresponds to one captured window's video stream.
    /// The render thread reads from this vector to get thumbnails.
    pub stream_frames: Arc<Mutex<Vec<Arc<StreamFrameData>>>>,
    /// Index of the currently hovered window in the popup grid.
    /// Updated by the window list popup on pointer motion; used by
    /// `get_active_frame()` to return the frame for the hovered row.
    pub active_row: Arc<Mutex<usize>>,
    /// Stable PipeWire node ID for the one window whose full-resolution preview
    /// is visible. Workers retain only a bounded thumbnail for other nodes.
    selected_stream_node_id: Arc<AtomicU64>,
    /// Set to `true` after `init_capture_service` completes successfully.
    /// Indicates that at least one stream thread is running.
    pub running: Arc<AtomicBool>,
    /// Async notification signal fired when a new Wayland window is created.
    /// The monitor task waits on this signal instead of polling, so it only
    /// runs when windows actually change. Debounced to 500ms via `last_probe_time`.
    pub probe_signal: Arc<tokio::sync::Notify>,
    /// Timestamp of the last probe signal, used to debounce rapid window
    /// creation events so the monitor doesn't re-run on every transient window.
    pub last_probe_time: Arc<Mutex<Instant>>,
    /// Shared map from window title to stable Wayland window IDs (`protocol_id`).
    /// Multiple windows can have the same title (e.g., multiple "New tab" windows),
    /// so each title maps to a `Vec<u32>` of IDs. Updated by the main draw loop
    /// every frame so the monitor task can bind new streams to the correct window.
    pub window_ids: Arc<Mutex<HashMap<String, Vec<u32>>>>,
    /// Persistent binding registry: Wayland window ID → PipeWire stream index.
    /// Once a PipeWire stream is tied to a Wayland window, it stays tied until
    /// the window closes or the stream is removed. This is the primary matching
    /// mechanism — title matching is only a fallback for unbound streams.
    /// Rebuilt during monitor cycles when streams are removed.
    pub bindings: Arc<Mutex<HashMap<u32, usize>>>,
    /// XDG Desktop Portal restore token for screen capture permission.
    /// Saved after the first successful capture and reused on subsequent starts
    /// to bypass the portal confirmation dialog. Note: the wlr portal does not
    /// return a restore_token from `Start()` — it uses PermissionStore internally
    /// with `persist_mode=2`. This field may remain `None` even when the dialog
    /// is suppressed by the portal's built-in permission persistence.
    pub restore_token: Arc<Mutex<Option<String>>>,
    /// Downscale factor for capture frame thumbnails (0.01–1.0).
    /// A value of 0.25 means a 1920×1080 window becomes a 480×270 thumbnail.
    /// Configured via `pipewire_scale_factor` in the dock config (`config.json`).
    /// Lower values reduce memory usage and rendering cost at the expense of quality.
    pub scale_factor: Arc<Mutex<f32>>,
    /// Set to `true` only while the window-list preview is visible. Workers
    /// seed one thumbnail per stream if needed, then refresh inactive snapshots
    /// once per second whether open or closed, draining other buffers between
    /// refreshes without copying pixels.
    pub window_list_open: Arc<AtomicBool>,
    /// Eventfd used to wake the Wayland event loop when a selected preview frame
    /// is published. Shared with stream workers for the service lifetime.
    frame_ready_notifier: Option<Arc<FrameReadyNotifier>>,
    /// Join handles for stream workers already asked to stop. The async monitor
    /// joins these away from Wayland dispatch; final shutdown joins the remainder.
    pending_stream_joins: Mutex<Vec<JoinHandle<()>>>,
    /// Observable service lifecycle and most recent terminal initialization error.
    health: ServiceHealth,
    shutdown_requested: Arc<AtomicBool>,
    shutdown_notify: Arc<tokio::sync::Notify>,
}

impl Default for PipewireCaptureService {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PipewireCaptureService {
    fn drop(&mut self) {
        let streams = self.stream_frames.lock().clone();
        for stream in &streams {
            self.shutdown_stream(stream);
        }
        self.health.mark_stopped();
    }
}

impl PipewireCaptureService {
    /// Create a new capture service with empty state.
    ///
    /// Loads any saved restore token from disk and initializes the default
    /// scale factor to 0.5 (overridden by config in `main.rs`).
    pub fn new() -> Self {
        let frame_ready_notifier = match FrameReadyNotifier::new() {
            Ok(notifier) => Some(Arc::new(notifier)),
            Err(error) => {
                tracing::warn!("Failed to create PipeWire frame-ready eventfd: {error}");
                None
            }
        };

        Self {
            capture_state: Arc::new(Mutex::new(CaptureState {
                node_ids: Vec::new(),
                titles: Vec::new(),
                count: 0,
            })),
            stream_frames: Arc::new(Mutex::new(Vec::new())),
            active_row: Arc::new(Mutex::new(0)),
            selected_stream_node_id: Arc::new(AtomicU64::new(NO_SELECTED_STREAM)),
            running: Arc::new(AtomicBool::new(false)),
            probe_signal: Arc::new(tokio::sync::Notify::new()),
            last_probe_time: Arc::new(Mutex::new(Instant::now())),
            window_ids: Arc::new(Mutex::new(HashMap::new())),
            bindings: Arc::new(Mutex::new(HashMap::new())),
            restore_token: Arc::new(Mutex::new(load_restore_token())),
            scale_factor: Arc::new(Mutex::new(1.0)),
            window_list_open: Arc::new(AtomicBool::new(false)),
            frame_ready_notifier,
            pending_stream_joins: Mutex::new(Vec::new()),
            health: ServiceHealth::new("pipewire-capture"),
            shutdown_requested: Arc::new(AtomicBool::new(false)),
            shutdown_notify: Arc::new(tokio::sync::Notify::new()),
        }
    }

    /// Return the current capture-service state and last terminal error, if any.
    pub fn health(&self) -> (ServiceState, Option<String>) {
        self.health.snapshot()
    }

    /// Record a terminal capture-service startup failure.
    pub fn mark_failed(&self, error: impl Into<String>) {
        self.health.mark_failed(error);
    }

    /// Ask the async stream monitor to finish its current bounded portal operation
    /// and exit before final stream teardown begins.
    pub fn request_shutdown(&self) {
        self.shutdown_requested.store(true, Ordering::Release);
        self.shutdown_notify.notify_one();
    }

    /// Return the eventfd used by the main loop to wait for newly published
    /// selected PipeWire preview frames. The descriptor remains valid while
    /// this capture service is alive.
    pub fn frame_ready_fd(&self) -> Option<RawFd> {
        self.frame_ready_notifier
            .as_ref()
            .map(|notifier| notifier.as_raw_fd())
    }

    /// Drain pending frame notifications and report whether any were received.
    pub fn take_frame_ready_notification(&self) -> bool {
        self.frame_ready_notifier
            .as_ref()
            .is_some_and(|notifier| notifier.drain())
    }

    /// Signal a stream to shut down without joining on the caller's thread.
    ///
    /// Called during Phase 1 (stale stream removal) and when a window closes.
    /// This method:
    /// 1. Sets the shutdown flag so the thread's main loop breaks.
    /// 2. Sends on the mainloop_quit channel to unblock `iterate()`.
    /// 3. Retains the join handle for an async cleanup path outside Wayland dispatch.
    fn shutdown_stream(&self, stream: &StreamFrameData) {
        // Signal the thread to stop
        stream.shutdown.store(true, Ordering::Release);

        // Unblock the PipeWire main loop so it checks the flag immediately
        if let Some(sender) = stream
            .mainloop_quit
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
            .and_then(|mut g| g.take())
        {
            let _ = sender.send(());
        }

        if let Some(handle) = stream.thread_handle.lock().take() {
            self.pending_stream_joins.lock().push(handle);
        }
    }

    async fn join_shutdown_streams(&self) {
        let handles = std::mem::take(&mut *self.pending_stream_joins.lock());
        if handles.is_empty() {
            return;
        }

        let result = tokio::task::spawn_blocking(move || {
            for handle in handles {
                if handle.join().is_err() {
                    tracing::error!(target: "dock::services::pipewire_capture", "PipeWire worker panicked while shutting down");
                }
            }
        })
        .await;
        if let Err(error) = result {
            tracing::error!(target: "dock::services::pipewire_capture", %error, "PipeWire worker join task failed");
        }
    }

    /// Stop every PipeWire stream and join its worker away from the Wayland thread.
    pub async fn shutdown(&self, connection: Option<&zbus::Connection>) {
        self.request_shutdown();
        let streams = self.stream_frames.lock().clone();
        for stream in &streams {
            self.shutdown_stream(stream);
        }
        self.join_shutdown_streams().await;

        if let Some(connection) = connection {
            let sessions: Vec<OwnedObjectPath> = streams
                .iter()
                .map(|stream| stream.portal_session.clone())
                .collect();
            for session in portal_sessions_to_close(sessions, Vec::new()) {
                if tokio::time::timeout(
                    std::time::Duration::from_secs(3),
                    close_portal_session(connection, &session),
                )
                .await
                .is_err()
                {
                    tracing::warn!(session = %session, "Timed out closing PipeWire portal session");
                }
            }
        }
        self.stream_frames.lock().clear();
        self.running.store(false, Ordering::Release);
        self.health.mark_stopped();
    }

    /// Set whether the window list popup is currently open.
    ///
    /// While open, only the selected stream processes full-resolution frames.
    /// Workers retain one bounded thumbnail per stream and refresh inactive
    /// snapshots once per second; when the popup is closed they refresh every
    /// five seconds. Full-resolution payloads are cleared when a stream is inactive.
    /// The last captured dimensions remain available for restoring cached GPU
    /// previews on reopen.
    ///
    /// Opening the popup also wakes the monitor when any known window still
    /// lacks a PipeWire stream, rather than waiting for its periodic retry.
    pub fn set_window_list_open(&self, open: bool) {
        let was_open = self.window_list_open.swap(open, Ordering::AcqRel);
        if was_open != open {
            crate::diagnostics::pipewire_debug(format_args!("window-list popup open={open}"));
        }
        if !open {
            self.set_selected_node_id(None);
        }
        if open && self.has_unbound_windows() {
            self.request_probe_immediate();
        }
    }

    /// Select the stream whose PipeWire preview is currently displayed.
    ///
    /// # Ownership
    /// Stream threads retain the selected stream's latest full-resolution
    /// frame; other streams keep only a bounded thumbnail snapshot, refreshed
    /// at most once per second whether the popup is open or closed, and have
    /// their full-resolution frames and converted caches cleared. Captured
    /// dimensions remain available for cached GPU previews.
    /// PipeWire buffers remain borrowed only inside their callback and are still
    /// released there.
    ///
    /// # Threading
    /// Intended for the popup/render thread. Stream-list locks are acquired
    /// non-blockingly so selection changes do not stall drawing. If the list is
    /// temporarily locked while resolving an index, the previous selection is
    /// retained; passing `None` explicitly clears it.
    pub fn set_selected_stream(&self, stream_idx: Option<usize>) {
        let selected_node_id = match stream_idx {
            Some(index) => {
                let Some(frames) = self.stream_frames.try_lock() else {
                    // A concurrent monitor update is transient. Preserve the last
                    // valid selection rather than disabling frame publication.
                    return;
                };
                frames.get(index).map(|stream| stream.node_id)
            }
            None => None,
        };

        self.set_selected_node_id(selected_node_id);
    }

    fn set_selected_node_id(&self, node_id: Option<u32>) {
        let selected = node_id.map(u64::from).unwrap_or(NO_SELECTED_STREAM);
        let previous = self
            .selected_stream_node_id
            .swap(selected, Ordering::AcqRel);
        if previous == selected {
            return;
        }
        crate::diagnostics::pipewire_debug(format_args!(
            "selected stream changed previous_node_id={:?} selected_node_id={node_id:?}",
            (previous != NO_SELECTED_STREAM).then_some(previous as u32)
        ));

        let Some(frames) = self.stream_frames.try_lock() else {
            return;
        };
        for stream in frames
            .iter()
            .filter(|stream| Some(stream.node_id) != node_id)
        {
            let frame_snapshot = stream.frame.try_lock().and_then(|frame| {
                frame
                    .as_ref()
                    .map(|(w, h, format, bytes)| (*w, *h, *format, Arc::clone(bytes)))
            });
            if let Some((width, height, format, bytes)) = frame_snapshot {
                if let Some(snapshot) = make_preview_snapshot(width, height, format, &bytes) {
                    if let Some(mut retained) = stream.preview_snapshot.try_lock() {
                        publish_preview_snapshot(
                            &mut retained,
                            snapshot,
                            width,
                            height,
                            &stream.last_captured_dimensions,
                            &stream.generation,
                        );
                    }
                }
            }
            if let Some(mut frame) = stream.frame.try_lock() {
                *frame = None;
            }
            if let Some(mut cache) = stream.cached_rgba.try_lock() {
                *cache = None;
            }
        }
    }

    fn has_unbound_windows(&self) -> bool {
        let Some(window_ids) = self
            .window_ids
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
        else {
            return true;
        };
        let Some(bindings) = self
            .bindings
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
        else {
            return true;
        };

        window_ids
            .values()
            .flatten()
            .any(|window_id| !bindings.contains_key(window_id))
    }

    /// Timeout (in milliseconds) for acquiring Mutex locks on per-stream data.
    /// If a stream thread blocks a lock (e.g., pcmanfm-qt), we skip that stream
    /// rather than freezing the dock.
    const LOCK_TIMEOUT_MS: u64 = 50;

    /// Set the downscale factor for capture frame thumbnails.
    ///
    /// Called from `main.rs` with the value from the dock config.
    /// Clamps the value to the valid range [0.01, 1.0] to prevent
    /// division by zero or meaningless full-resolution captures.
    pub fn set_scale_factor(&self, factor: f32) {
        if let Some(mut f) = self
            .scale_factor
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
        {
            *f = factor.clamp(0.01, 1.0);
        }
    }

    /// Update the shared window title-to-IDs map from the current Wayland window list.
    ///
    /// Called by the main draw loop every frame so the monitor task can bind
    /// new streams to stable Wayland window IDs. Multiple windows can have the
    /// same title (e.g., multiple "New tab" windows), so each title maps to
    /// a `Vec<u32>` of IDs. The IDs are `protocol_id` values from `foreign_toplevel`.
    ///
    /// Titles are normalized to handle escaped quotes and Unicode escapes so they
    /// match portal titles that may use different character encodings.
    ///
    /// Uses a timeout lock so the draw thread never freezes if the monitor task
    /// holds the lock for an extended period.
    pub fn update_window_ids(&self, windows: &[(String, u32)]) {
        // Use timeout — if the monitor holds the lock, skip this frame's update
        let Some(mut map) = self
            .window_ids
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
        else {
            return;
        };
        map.clear();
        for (title, id) in windows {
            let normalized = Self::normalize_title(title);
            map.entry(normalized).or_insert_with(Vec::new).push(*id);
        }
    }

    /// Get the persistently bound stream index for a Wayland window ID.
    ///
    /// Looks up the binding registry and verifies the stream still exists
    /// in `stream_frames`. Returns `None` if the window has no binding or
    /// the stream was removed during a monitor cycle.
    ///
    /// Uses timeout locks so the draw thread never freezes if the monitor task
    /// holds either lock for an extended period.
    pub fn get_bound_stream(&self, window_id: u32) -> Option<usize> {
        // Use timeout — if the monitor holds bindings, skip
        let bindings = self
            .bindings
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))?;
        let stream_idx = bindings.get(&window_id).copied()?;
        // Release bindings before acquiring stream_frames to avoid ABBA deadlock
        drop(bindings);
        let frames = self
            .stream_frames
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))?;
        if stream_idx < frames.len() {
            Some(stream_idx)
        } else {
            None
        }
    }

    /// Persistently bind a Wayland window ID to a PipeWire stream index.
    ///
    /// Once bound, the window always uses this stream regardless of title changes.
    /// The `title` parameter is stored for debugging but not used for matching.
    /// Called during initial capture and when the monitor adds new streams.
    ///
    /// Uses a timeout lock so the draw thread never freezes if the monitor task
    /// holds the lock for an extended period.
    pub fn bind_window_to_stream(&self, window_id: u32, stream_idx: usize, _title: &str) {
        let Some(mut bindings) = self
            .bindings
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
        else {
            return;
        };
        bindings.insert(window_id, stream_idx);
    }

    /// Unbind a Wayland window ID from its PipeWire stream.
    ///
    /// Called when a window closes. This method:
    /// 1. Removes the binding from the registry
    /// 2. Clears the stream's window_id field so Phase 1b can rebind it
    ///
    /// We do NOT shut down the stream anymore. Keeping the stream alive allows
    /// Phase 1b to rebind it to a reopened window with the same title, which is
    /// critical for apps like featherpad and pcmanfm that the portal may not list
    /// consistently. The stream continues producing frames and can be reused.
    pub fn unbind_window(&self, window_id: u32) {
        // Remove the binding from the registry
        let stream_idx = {
            let Some(mut bindings) = self
                .bindings
                .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
            else {
                return;
            };
            bindings.remove(&window_id)
        };

        // Clear the stream's window_id field so Phase 1b can rebind it.
        // Do NOT shut down the stream — keeping it alive allows rebinding.
        if let Some(idx) = stream_idx {
            if let Some(stream) = self
                .stream_frames
                .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
                .and_then(|frames| frames.get(idx).cloned())
            {
                if let Some(mut wid_lock) = stream
                    .window_id
                    .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
                {
                    *wid_lock = None;
                }
            }
        } else {
            // Not in bindings — scan streams by window_id field and clear
            if let Some(frames) = self
                .stream_frames
                .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
            {
                for stream in frames.iter() {
                    if let Some(wid) = stream
                        .window_id
                        .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
                        .and_then(|g| *g)
                    {
                        if wid == window_id {
                            if let Some(mut wid_lock) =
                                stream
                                    .window_id
                                    .try_lock_for(std::time::Duration::from_millis(
                                        Self::LOCK_TIMEOUT_MS,
                                    ))
                            {
                                *wid_lock = None;
                            }
                            break;
                        }
                    }
                }
            }
        }
    }

    /// Unbind all windows bound to a specific stream index, then remap bindings
    /// for streams that shifted after removal.
    ///
    /// When a stream is removed from `stream_frames`, all subsequent streams
    /// shift down by 1. This method updates the binding registry accordingly.
    pub fn unbind_and_remap_stream(&self, removed_stream_idx: usize) {
        let Some(mut bindings) = self
            .bindings
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
        else {
            return;
        };
        // Remove bindings to the deleted stream
        bindings.retain(|_window_id, stream_idx| {
            if *stream_idx == removed_stream_idx {
                false // stream gone, unbind
            } else if *stream_idx > removed_stream_idx {
                // Stream shifted down by 1 after removal
                *stream_idx -= 1;
                true
            } else {
                true
            }
        });
    }

    /// Check if a Wayland window already has a persistent binding to a stream.
    pub fn is_window_bound(&self, window_id: u32) -> bool {
        self.bindings
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
            .map(|b| b.contains_key(&window_id))
            .unwrap_or(false)
    }

    /// Reverse lookup: find the Wayland window ID bound to a given stream index.
    ///
    /// Used when clicking a dock icon to find which window's stream is currently
    /// displayed, so the correct window can be activated.
    ///
    /// Uses a timeout lock so the draw thread never freezes.
    pub fn find_window_by_stream_idx(&self, stream_idx: usize) -> Option<u32> {
        let bindings = self
            .bindings
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))?;
        for (&window_id, &idx) in bindings.iter() {
            if idx == stream_idx {
                return Some(window_id);
            }
        }
        None
    }

    /// Find the PipeWire stream index that matches a window by its stable Wayland ID.
    ///
    /// Two-pass strategy:
    /// 1. **Fast path**: check the persistent binding registry (`bindings`)
    /// 2. **Slow path**: scan all streams by their `window_id` field
    ///
    /// The `exclude` list prevents re-matching a stream already assigned to
    /// another window (important for duplicate-title scenarios).
    pub fn find_stream_by_window_id(&self, window_id: u32, exclude: &[usize]) -> Option<usize> {
        // Fast path: check persistent binding registry
        if let Some(idx) = self.get_bound_stream(window_id) {
            if !exclude.contains(&idx) {
                return Some(idx);
            }
        }
        // Slow path: scan streams by window_id field (for streams not yet in registry)
        let frames = self
            .stream_frames
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))?;
        for (i, stream) in frames.iter().enumerate() {
            if exclude.contains(&i) {
                continue;
            }
            // Use timeout lock — if a stream thread blocks window_id, skip it
            if let Some(wid_guard) = stream
                .window_id
                .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
            {
                if let Some(sid) = wid_guard.as_ref().copied() {
                    if sid == window_id {
                        return Some(i);
                    }
                }
            }
        }
        None
    }

    /// Signal the monitor task to probe for new windows.
    ///
    /// Debounced to 1000ms to avoid re-running the monitor on every transient
    /// window creation event or title change. Window title changes (e.g., pcmanfm-qt
    /// navigating folders) can fire multiple events in quick succession — the longer
    /// debounce prevents the monitor from running while titles are still changing,
    /// which would cause unnecessary stream removal and recapture cycles.
    /// Called by `event_compat` when `WindowEvent::Created` fires.
    pub fn request_probe(&self) {
        let now = Instant::now();
        // Use timeout — if monitor holds the lock, just notify anyway
        let Some(mut last) = self
            .last_probe_time
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
        else {
            self.probe_signal.notify_one();
            return;
        };
        if now.duration_since(*last) >= std::time::Duration::from_millis(1000) {
            *last = now;
            self.probe_signal.notify_one();
        }
    }

    /// Signal the monitor task to probe immediately, bypassing the debounce.
    ///
    /// Used for `WindowEvent::Closed` so the monitor runs promptly to clean up
    /// the stale stream. Without this, the 1-second debounce delays stream
    /// cleanup, and if the window reopens within that second, the monitor sees
    /// both the old and new window IDs simultaneously, causing binding confusion.
    pub fn request_probe_immediate(&self) {
        let now = Instant::now();
        let Some(mut last) = self
            .last_probe_time
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
        else {
            self.probe_signal.notify_one();
            return;
        };
        *last = now;
        self.probe_signal.notify_one();
    }

    /// Check if a window title has a matching PipeWire stream.
    ///
    /// Convenience wrapper around `find_stream_by_title` that returns a boolean.
    pub fn has_stream_for_title(&self, title: &str) -> bool {
        self.find_stream_by_title(title, &[], None, &None).is_some()
    }

    /// Get the number of currently captured windows.
    ///
    /// Uses a timeout lock so the draw thread never freezes.
    pub fn window_count(&self) -> usize {
        self.capture_state
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
            .map(|s| s.count)
            .unwrap_or(0)
    }

    /// Get the title for a captured window by its stream index.
    ///
    /// Returns a fallback "Window N" title if the index is out of bounds or the lock times out.
    pub fn window_title(&self, idx: usize) -> String {
        let state = match self
            .capture_state
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
        {
            Some(g) => g,
            None => return format!("Window {}", idx + 1),
        };
        if idx < state.titles.len() {
            state.titles[idx].clone()
        } else {
            format!("Window {}", idx + 1)
        }
    }

    /// Set the active row (hovered window index in the popup grid).
    ///
    /// Updated by the window list popup on pointer motion. The next call to
    /// `get_active_frame()` will return the frame for this row.
    pub fn set_active_row(&self, row: usize) {
        let Some(mut r) = self
            .active_row
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
        else {
            return;
        };
        *r = row;
    }

    /// Get the latest captured frame for the active (hovered) row, converted to RGBA.
    ///
    /// Accepts optional target display dimensions `(target_w, target_h)` in pixels.
    /// If provided, the frame is downscaled only when the source dimensions exceed
    /// the target — the output matches the display area exactly, avoiding wasted
    /// memory on oversized frames. If the source is the same size or smaller than
    /// the target, no downscaling is applied (scale factor 1.0).
    ///
    /// The configurable `scale_factor` acts as a maximum quality cap: even when
    /// the target is large, the frame won't exceed `source × scale_factor`.
    ///
    /// Returns `None` if the row is out of bounds or the stream hasn't received
    /// a frame yet. Called by the render thread to get the thumbnail for the
    /// hovered popup row.
    ///
    /// Uses timeout-based lock acquisition so a blocked stream thread (e.g.,
    /// pcmanfm-qt) cannot freeze the dock. If the lock times out, returns `None`
    /// for that frame.
    pub fn get_active_frame(
        &self,
        target_w: Option<u32>,
        target_h: Option<u32>,
    ) -> Option<(u32, u32, Arc<[u8]>)> {
        let _cpu_scope = crate::services::cpu_profiler::scope(
            crate::services::cpu_profiler::Phase::PipewireFrameDelivery,
        );
        let row = match self
            .active_row
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
        {
            Some(g) => *g,
            None => {
                static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                if COUNTER
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    .is_multiple_of(120)
                {
                    tracing::debug!("PipeWire active-row lock timed out");
                }
                return None;
            }
        };
        let max_scale = *self
            .scale_factor
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))?;

        // Lock stream_frames briefly to get the stream reference, then release it
        // before acquiring the per-stream frame lock. This prevents deadlock where
        // the draw thread holds stream_frames while a stream thread holds frame.
        let stream = {
            let Some(frames) = self
                .stream_frames
                .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
            else {
                static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                if COUNTER
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    .is_multiple_of(120)
                {
                    tracing::debug!("PipeWire stream-list lock timed out");
                }
                return None;
            };
            if row >= frames.len() {
                return None;
            }
            frames[row].clone()
        };

        // Use timeout lock — if a stream thread blocks frame, skip it rather than freezing
        let frame_data = match stream
            .frame
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
        {
            Some(guard) => (*guard).clone(),
            None => None,
        }
        .or_else(|| {
            stream
                .preview_snapshot
                .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
                .and_then(|guard| (*guard).clone())
        });

        match frame_data {
            Some((w, h, fmt, bytes)) => {
                // Compute adaptive scale: downscale only if source exceeds target
                let scale = if let (Some(tw), Some(th)) = (target_w, target_h) {
                    if w > tw || h > th {
                        // Source is larger than target — compute scale to fit within target
                        let scale_w = tw as f32 / w as f32;
                        let scale_h = th as f32 / h as f32;
                        (scale_w.min(scale_h)).min(max_scale)
                    } else {
                        // Source fits within target — no downscaling needed
                        1.0
                    }
                } else {
                    // No target provided — use the configured max scale factor
                    max_scale
                };

                // FIX (v1.5.5): Check cached RGBA conversion result before running
                // convert_to_rgba(). The conversion performs bilinear interpolation
                // and allocates a new Vec<u8> (~8MB for 1080p). When the generation
                // hasn't changed, the cached result is returned directly.
                // Use timeout locks so the render thread never blocks indefinitely
                // waiting for the stream thread's mutex.
                let current_gen = stream.generation.load(std::sync::atomic::Ordering::Acquire);
                {
                    let cache = match stream
                        .cached_rgba
                        .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
                    {
                        Some(g) => g,
                        None => {
                            // Can't read cache — skip cache, convert directly
                            let (out_w, out_h, rgba) = convert_to_rgba(w, h, fmt, &bytes, scale);
                            return Some((out_w, out_h, Arc::from(rgba.as_slice())));
                        }
                    };
                    if let Some((
                        cached_gen,
                        cached_src_w,
                        cached_src_h,
                        cached_scale,
                        cached_out_w,
                        cached_out_h,
                        cached_rgba,
                    )) = cache.as_ref()
                    {
                        // FIX (v1.5.5): Cache key includes source dimensions and scale factor
                        // so that downscaled frames still hit. Previously only source dimensions
                        // were checked, but output dimensions were stored, causing misses when
                        // out_w != src_w or out_h != src_h.
                        if *cached_gen == current_gen
                            && *cached_src_w == w
                            && *cached_src_h == h
                            && (*cached_scale - scale).abs() < f32::EPSILON
                        {
                            // Cache hit — return the cached output dimensions and Arc<[u8]>
                            return Some((*cached_out_w, *cached_out_h, cached_rgba.clone()));
                        }
                    }
                    drop(cache);
                }

                // Cache miss or stale — convert and store the result
                let (out_w, out_h, rgba) = convert_to_rgba(w, h, fmt, &bytes, scale);
                let rgba_arc: Arc<[u8]> = Arc::from(rgba.as_slice());
                if let Some(mut cache) = stream
                    .cached_rgba
                    .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
                {
                    // Store source dimensions, scale, and output dimensions separately
                    // so the cache key matches on lookup regardless of downscaling
                    cache.replace((current_gen, w, h, scale, out_w, out_h, rgba_arc.clone()));
                }
                Some((out_w, out_h, rgba_arc))
            }
            None => None,
        }
    }

    /// **FIX (v1.5.5)**: Get the raw BGRx frame bytes directly from PipeWire
    /// without any CPU-side conversion. Returns the original-resolution frame
    /// so the GPU can downscale via linear sampling instead of the CPU running
    /// bilinear interpolation.
    ///
    /// This eliminates two redundant CPU conversions per frame:
    /// 1. BGRx→RGBA channel swap in convert_to_rgba()
    /// 2. RGBA→BGRA channel swap in rgba_to_bgra() before GPU upload
    ///
    /// BGRx bytes are uploaded directly as Bgra8UnormSrgb texture. Since
    /// BGRx byte layout (B=0, G=1, R=2, X=3) matches BGRA layout, the
    /// fragment shader samples correct colors without reordering.
    ///
    /// Returns `None` if the frame format is not BGRx/BGRA (falls back to
    /// the RGBA conversion path via `get_active_frame()`).
    ///
    /// # Returns
    /// `(width, height, raw_bgrx_bytes)` — the original frame dimensions and
    /// the raw pixel data ready for direct GPU upload.
    pub fn get_active_frame_bgfx(&self) -> Option<(u32, u32, Arc<[u8]>)> {
        let _cpu_scope = crate::services::cpu_profiler::scope(
            crate::services::cpu_profiler::Phase::PipewireFrameDelivery,
        );
        let row = *self
            .active_row
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))?;

        // Lock stream_frames briefly to get the stream reference
        let stream = {
            let frames = self
                .stream_frames
                .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))?;
            if row >= frames.len() {
                return None;
            }
            frames[row].clone()
        };

        // Use timeout lock — if a stream thread blocks frame, skip it
        let frame_data = stream
            .frame
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
            .map(|guard| (*guard).clone())?;

        match frame_data {
            Some((
                w,
                h,
                pw::spa::param::video::VideoFormat::BGRx | pw::spa::param::video::VideoFormat::BGRA,
                bytes,
            )) => Some((w, h, bytes)),
            _ => None,
        }
    }

    /// Get the raw BGRx frame bytes for a specific stream index, without using
    /// the shared `active_row`. This avoids the race condition where the monitor
    /// changes `active_row` between `set_active_row()` and the frame fetch.
    ///
    /// # Arguments
    /// * `idx` - The stream index in `stream_frames`.
    ///
    /// # Returns
    /// `(width, height, raw_bgrx_bytes)` — the original frame dimensions and
    /// the raw pixel data ready for direct GPU upload, or `None` if the stream
    /// is out of bounds, has no frame, or uses a non-BGRx/BGRA format.
    pub fn get_stream_frame_bgfx(&self, idx: usize) -> Option<(u32, u32, Arc<[u8]>)> {
        let _cpu_scope = crate::services::cpu_profiler::scope(
            crate::services::cpu_profiler::Phase::PipewireFrameDelivery,
        );
        // Non-blocking lock on render path — if contended, skip this frame.
        // At 60 FPS, a 50ms wait consumes three frame budgets.
        let stream = {
            let frames = self.stream_frames.try_lock()?;
            if idx >= frames.len() {
                return None;
            }
            frames[idx].clone()
        };

        // Non-blocking lock — if a stream thread holds it, skip this frame
        let frame_data = stream.frame.try_lock().and_then(|guard| (*guard).clone());

        match frame_data {
            Some((
                w,
                h,
                pw::spa::param::video::VideoFormat::BGRx | pw::spa::param::video::VideoFormat::BGRA,
                bytes,
            )) => Some((w, h, bytes)),
            _ => None,
        }
    }

    /// Get the latest captured frame for a specific stream index, converted to RGBA.
    /// Unlike `get_active_frame()`, this does not use the shared `active_row`, avoiding
    /// the race condition where the monitor remaps `active_row` between setting and fetching.
    ///
    /// # Arguments
    /// * `idx` - The stream index in `stream_frames`.
    /// * `target_w` - Optional target width for downscaling.
    /// * `target_h` - Optional target height for downscaling.
    ///
    /// # Returns
    /// `(width, height, rgba_bytes)` or `None` if the stream is out of bounds.
    pub fn get_stream_frame(
        &self,
        idx: usize,
        target_w: Option<u32>,
        target_h: Option<u32>,
    ) -> Option<(u32, u32, Arc<[u8]>)> {
        let _cpu_scope = crate::services::cpu_profiler::scope(
            crate::services::cpu_profiler::Phase::PipewireFrameDelivery,
        );
        // Non-blocking locks on render path — if contended, skip this frame.
        let max_scale = self.scale_factor.try_lock().map(|g| *g).unwrap_or(1.0);

        let stream = {
            let frames = self.stream_frames.try_lock()?;
            if idx >= frames.len() {
                return None;
            }
            frames[idx].clone()
        };

        // FIX: Read generation BEFORE copying the raw frame. After copying, read it again.
        // Only proceed when both values match — otherwise PipeWire wrote a new frame
        // between our pre-read and copy, and we'd cache old pixels with a new generation.
        let gen_before = stream.generation.load(std::sync::atomic::Ordering::Acquire);
        let frame_data = match stream.frame.try_lock() {
            Some(guard) => (*guard).clone(),
            None => None,
        }
        .or_else(|| {
            stream
                .preview_snapshot
                .try_lock()
                .and_then(|guard| (*guard).clone())
        });
        let gen_after_copy = stream.generation.load(std::sync::atomic::Ordering::Acquire);
        if gen_before != gen_after_copy {
            // PipeWire advanced the generation while we were copying the frame.
            // The frame_data we have may be stale — skip this frame to avoid
            // caching old pixels with a new generation tag.
            return None;
        }

        match frame_data {
            Some((w, h, fmt, bytes)) => {
                let scale = if let (Some(tw), Some(th)) = (target_w, target_h) {
                    if w > tw || h > th {
                        let scale_w = tw as f32 / w as f32;
                        let scale_h = th as f32 / h as f32;
                        (scale_w.min(scale_h)).min(max_scale)
                    } else {
                        1.0
                    }
                } else {
                    max_scale
                };

                let current_gen = gen_after_copy;
                {
                    let cache = match stream.cached_rgba.try_lock() {
                        Some(g) => g,
                        None => {
                            let (out_w, out_h, rgba) = convert_to_rgba(w, h, fmt, &bytes, scale);
                            return Some((out_w, out_h, Arc::from(rgba.as_slice())));
                        }
                    };
                    if let Some((
                        cached_gen,
                        cached_src_w,
                        cached_src_h,
                        cached_scale,
                        cached_out_w,
                        cached_out_h,
                        cached_rgba,
                    )) = cache.as_ref()
                    {
                        if *cached_gen == current_gen
                            && *cached_src_w == w
                            && *cached_src_h == h
                            && (*cached_scale - scale).abs() < f32::EPSILON
                        {
                            return Some((*cached_out_w, *cached_out_h, cached_rgba.clone()));
                        }
                    }
                    drop(cache);
                }

                let (out_w, out_h, rgba) = convert_to_rgba(w, h, fmt, &bytes, scale);
                let rgba_arc: Arc<[u8]> = Arc::from(rgba.as_slice());
                if let Some(mut cache) = stream.cached_rgba.try_lock() {
                    cache.replace((current_gen, w, h, scale, out_w, out_h, rgba_arc.clone()));
                }
                Some((out_w, out_h, rgba_arc))
            }
            None => None,
        }
    }

    /// Get the effective source frame dimensions for a stream index.
    ///
    /// Per-buffer crop metadata is reflected after the first captured frame;
    /// before capture, the negotiated dimensions are returned. These dimensions
    /// are before thumbnail downscaling.
    pub fn get_stream_dimensions(&self, idx: usize) -> Option<(u32, u32)> {
        // Prefer the captured image dimensions, which reflect any per-buffer crop.
        let stream = {
            let frames = self.stream_frames.try_lock()?;
            if idx >= frames.len() {
                return None;
            }
            frames[idx].clone()
        };

        stream
            .frame
            .try_lock()
            .and_then(|frame| {
                frame
                    .as_ref()
                    .map(|(width, height, _, _)| (*width, *height))
            })
            .or_else(|| {
                let packed = stream.last_captured_dimensions.load(Ordering::Acquire);
                if packed == 0 {
                    return None;
                }
                let dimensions = ((packed >> 32) as u32, packed as u32);
                (dimensions.0 > 0 && dimensions.1 > 0).then_some(dimensions)
            })
            .or_else(|| {
                stream
                    .format_info
                    .try_lock()
                    .and_then(|format| format.map(|(width, height, _)| (width, height)))
            })
    }

    /// Get dimensions of the latest frame copied for this stream, even after
    /// its CPU pixel payload has been released.
    ///
    /// Unlike `get_stream_dimensions`, this does not use negotiated format
    /// dimensions as a fallback. The small dimensions value survives hover and
    /// popup changes; callers should use it for layout only when a cached GPU
    /// texture exists or a current frame is available.
    ///
    /// Returns `None` if the stream has never produced a valid frame, is out of
    /// bounds, or the stream-list lock is contended.
    pub fn get_stream_frame_dimensions(&self, idx: usize) -> Option<(u32, u32)> {
        let stream = {
            let frames = self.stream_frames.try_lock()?;
            frames.get(idx)?.clone()
        };
        let packed = stream.last_captured_dimensions.load(Ordering::Acquire);
        if packed == 0 {
            return None;
        }
        let dimensions = ((packed >> 32) as u32, packed as u32);
        (dimensions.0 > 0 && dimensions.1 > 0).then_some(dimensions)
    }

    /// Get dimensions only when usable CPU pixels are retained.
    ///
    /// This differs from `get_stream_frame_dimensions`, which also reports the
    /// last captured dimensions after all pixel payloads are dropped. It
    /// includes either the selected stream's full-resolution frame or an
    /// inactive stream's bounded thumbnail, allowing layout before GPU upload.
    pub fn get_stream_active_frame_dimensions(&self, idx: usize) -> Option<(u32, u32)> {
        let stream = {
            let frames = self.stream_frames.try_lock()?;
            frames.get(idx)?.clone()
        };
        stream
            .frame
            .try_lock()
            .and_then(|frame| {
                frame
                    .as_ref()
                    .map(|(width, height, _, _)| (*width, *height))
            })
            .or_else(|| {
                stream.preview_snapshot.try_lock().and_then(|frame| {
                    frame
                        .as_ref()
                        .map(|(width, height, _, _)| (*width, *height))
                })
            })
            .filter(|(width, height)| *width > 0 && *height > 0)
    }

    /// Get the generation counter for a stream index.
    ///
    /// Returns the current generation value, which increments each time a new
    /// frame buffer is captured. The render thread compares this against the
    /// last-rendered generation to skip redundant work when unchanged.
    ///
    /// **FIX (v1.5.5)**: Added to support content-hash caching in the window list
    /// popup. The generation is included in the content hash so the popup can
    /// detect when the captured window's content has changed, even if the title
    /// and hover state are unchanged.
    ///
    /// Returns `None` if the stream index is out of bounds or the mutex times out.
    pub fn get_stream_generation(&self, idx: usize) -> Option<u64> {
        // Non-blocking lock on render path
        let frames = self.stream_frames.try_lock()?;
        if idx >= frames.len() {
            return None;
        }
        Some(
            frames[idx]
                .generation
                .load(std::sync::atomic::Ordering::Acquire),
        )
    }

    /// Get the stable PipeWire node ID for a stream index.
    ///
    /// The node_id is stable for the lifetime of a stream and doesn't change
    /// when other streams are added or removed. Use this for GPU cache keys
    /// and generation tracking instead of the vector index.
    ///
    /// Returns `None` if the stream index is out of bounds or the mutex is contended.
    pub fn get_stream_node_id(&self, idx: usize) -> Option<u32> {
        // Non-blocking lock on render path
        let frames = self.stream_frames.try_lock()?;
        if idx >= frames.len() {
            return None;
        }
        Some(frames[idx].node_id)
    }

    /// Normalize a window title for comparison across sources.
    ///
    /// Wayland foreign_toplevel and the XDG Desktop Portal may report the same
    /// window title with different character encodings:
    /// - Wayland may escape quotes as `\"` while the portal sends raw `"`
    /// - Wayland may represent zero-width spaces as `\u{200b}` (Debug format)
    ///   while the portal sends the actual Unicode character
    ///
    /// This function normalizes both so they compare equal.
    fn normalize_title(title: &str) -> String {
        let mut result = String::with_capacity(title.len());
        let chars: Vec<char> = title.chars().collect();
        let len = chars.len();
        let mut i = 0;
        while i < len {
            if chars[i] == '\\' && i + 1 < len {
                let next = chars[i + 1];
                match next {
                    '"' => {
                        result.push('"');
                        i += 2;
                    }
                    'n' => {
                        result.push('\n');
                        i += 2;
                    }
                    't' => {
                        result.push('\t');
                        i += 2;
                    }
                    '\\' => {
                        result.push('\\');
                        i += 2;
                    }
                    'u' if i + 6 < len && chars[i + 2] == '{' => {
                        // Try to parse \u{XXXX} escape sequence
                        let end = (i + 3..=i + 6).find(|&j| chars[j] == '}');
                        if let Some(brace_end) = end {
                            let hex_str: String = chars[i + 3..brace_end].iter().collect();
                            if let Ok(code) = u32::from_str_radix(&hex_str, 16) {
                                if let Some(ch) = char::from_u32(code) {
                                    result.push(ch);
                                    i = brace_end + 1;
                                    continue;
                                }
                            }
                        }
                        // Not a valid escape, keep as-is
                        result.push(chars[i]);
                        i += 1;
                    }
                    _ => {
                        // Not a recognized escape, keep as-is
                        result.push(chars[i]);
                        i += 1;
                    }
                }
            } else {
                result.push(chars[i]);
                i += 1;
            }
        }
        result
    }

    /// Strip the XDG Desktop Portal hash suffix from a PipeWire stream title.
    ///
    /// The portal appends a unique 32-character hex ID in parentheses to distinguish
    /// windows with identical titles, e.g. "dock (8f06968d...)". Title matching
    /// strips this suffix so "dock" matches "dock (hash)".
    ///
    /// Returns the original title if no hash suffix is found.
    ///
    /// **FIX**: Returns an owned `String` with trailing whitespace trimmed, so that
    /// "dock – ``` " (with trailing space) matches the Wayland title "dock – ```"
    /// exactly. The previous `&str` return type couldn't trim without allocating.
    ///
    /// Also normalizes escaped quotes and Unicode escapes so portal titles match
    /// Wayland titles that may use different character encodings.
    fn strip_portal_hash(title: &str) -> String {
        // Find the last " (" that starts a hex-only parenthesized suffix
        if let Some(pos) = title.rfind(" (") {
            let suffix = &title[pos + 2..];
            if suffix.ends_with(')') {
                let inner = &suffix[..suffix.len() - 1];
                // Check if it looks like a hex hash (32 hex chars = SHA-1 token from portal)
                if inner.len() == 32 && inner.chars().all(|c| c.is_ascii_hexdigit()) {
                    // Trim trailing whitespace and normalize so "dock – ``` " matches "dock – ```"
                    let stripped = title[..pos].trim_end().to_string();
                    let normalized = Self::normalize_title(&stripped);
                    return normalized;
                }
            }
        }

        Self::normalize_title(title)
    }

    /// Find the PipeWire stream index that matches a Wayland window title.
    ///
    /// Multi-strategy matching, tried in order:
    /// 1. **Exact match**: compare against the title-without-hash
    /// 2. **Case-insensitive partial match**: skip for short single-word titles (≤4 chars)
    ///    to avoid false positives like "dock" matching a file path
    /// 3. **Startswith match**: check if the stream title starts with the window title
    ///    (safe for short titles; e.g., "dock" matches "dock – ```")
    /// 4. **Prefix matching**: compare first 3 words (only for titles with ≥3 words)
    /// 5. **Word-based match**: check if any word >4 chars appears in the stream title
    ///
    /// Uses `stream_frames` titles (from the chooser file) which are more accurate
    /// than `capture_state.titles`. The `exclude` list prevents two windows from
    /// the same app from matching the same stream.
    ///
    /// Crucially, streams with a bound `window_id` are never matched by title —
    /// they belong to another window and should not be stolen. The `window_id`
    /// parameter allows the caller to specify the querying window's ID so that
    /// a stream bound to the SAME window can still be matched (e.g., when the
    /// binding was just created but the caller hasn't seen it yet).
    ///
    /// The `app_id` parameter filters matches to only streams from the same app,
    /// preventing cross-app frame mixing when titles are similar (e.g., "dock"
    /// matching both the dock itself and a file named "dock").
    ///
    /// Uses a timeout lock so the draw thread never freezes if the monitor task
    /// holds the lock for an extended period.
    pub fn find_stream_by_title(
        &self,
        title: &str,
        exclude: &[usize],
        window_id: Option<u32>,
        app_id: &Option<String>,
    ) -> Option<usize> {
        if title.is_empty() {
            return None;
        }
        // Use timeout — if the monitor holds stream_frames, skip
        let frames = self
            .stream_frames
            .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))?;
        // Normalize the Wayland title so escaped quotes and Unicode match portal titles
        let normalized_title = Self::normalize_title(title);
        let title_lower = normalized_title.to_lowercase();

        // Helper: skip streams bound to other windows.
        // A stream with window_id=Some is bound to a specific window.
        // Title-based matching should not steal it unless it's bound to
        // the SAME window we're querying for.
        //
        // If the stream's window_id is stale (no longer in the window_ids
        // map), the stream is still alive and producing frames — the window
        // just closed and reopened with a new ID. Allow title matching to
        // use such streams so thumbnails reappear for reopened windows.
        let should_skip_bound = |stream: &StreamFrameData, window_id: Option<u32>| -> bool {
            let stream_wid = stream
                .window_id
                .try_lock_for(std::time::Duration::from_millis(Self::LOCK_TIMEOUT_MS))
                .and_then(|g| *g);
            if let Some(sw) = stream_wid {
                if let Some(query_wid) = window_id {
                    // Only skip if bound to a DIFFERENT window
                    sw != query_wid
                } else {
                    // No window_id provided — skip all bound streams
                    true
                }
            } else {
                // No window_id on this stream — available for title matching
                false
            }
        };
        // Helper: skip streams from a different app. Title matching should never
        // assign a stream from one app to a window from another app, even if the
        // titles happen to match. This prevents cross-app frame mixing.
        let should_skip_different_app = |stream: &StreamFrameData| -> bool {
            match (app_id, &stream.app_id) {
                (Some(query_app), Some(stream_app)) => query_app != stream_app,
                (Some(_), None) => false, // Stream has no app_id — allow match
                (None, Some(_)) => false, // Query has no app_id — allow match
                (None, None) => false,
            }
        };

        // Try exact match first (compare against the title-without-hash)
        for (i, stream) in frames.iter().enumerate() {
            if exclude.contains(&i) {
                continue;
            }
            if should_skip_bound(stream, window_id) {
                continue;
            }
            if should_skip_different_app(stream) {
                continue;
            }
            let pw_title = Self::strip_portal_hash(&stream.title);
            if pw_title == normalized_title {
                return Some(i);
            }
        }
        // Try case-insensitive partial match (skip empty titles).
        // For short single-word titles (<=4 chars), skip partial match to avoid false positives
        // like "dock" matching "[1/2] resdon@archlinux:~/m.2/Rust/dock" where "dock" appears
        // as a substring in a file path rather than as the actual window title.
        let title_words: Vec<&str> = title_lower.split_whitespace().collect();
        let is_short_single_word = title_words.len() <= 1 && title.len() <= 4;
        if !is_short_single_word {
            for (i, stream) in frames.iter().enumerate() {
                if exclude.contains(&i) {
                    continue;
                }
                if should_skip_bound(stream, window_id) {
                    continue;
                }
                if should_skip_different_app(stream) {
                    continue;
                }
                if stream.title.is_empty() {
                    continue;
                }
                let pw_title = Self::strip_portal_hash(&stream.title);
                let pw_lower = pw_title.to_lowercase();
                let contains = pw_lower.contains(&title_lower) || title_lower.contains(&pw_lower);
                if contains {
                    return Some(i);
                }
            }
        }
        // Try startswith match: check if the stream title starts with the window title.
        // This is safe even for short single-word titles because a prefix match is much
        // stronger than a substring match — "dock" starting "dock – ```" is a legitimate
        // match, whereas "dock" inside "/path/to/dock" would not startwith "dock".
        // Runs for all titles, including short single-word titles that skipped partial match.
        for (i, stream) in frames.iter().enumerate() {
            if exclude.contains(&i) {
                continue;
            }
            if should_skip_bound(stream, window_id) {
                continue;
            }
            if should_skip_different_app(stream) {
                continue;
            }
            if stream.title.is_empty() {
                continue;
            }
            let pw_title = Self::strip_portal_hash(&stream.title);
            let pw_lower = pw_title.to_lowercase();
            if pw_lower.starts_with(&title_lower) {
                return Some(i);
            }
        }
        // Try prefix matching: compare first N words to handle truncated titles.
        // Only use prefix matching when the title has at least 3 words (short titles like
        // "Untitled" would falsely match anything).
        if title_words.len() >= 3 {
            let prefix_count = title_words.len().min(3);
            for (i, stream) in frames.iter().enumerate() {
                if exclude.contains(&i) {
                    continue;
                }
                if should_skip_bound(stream, window_id) {
                    continue;
                }
                if should_skip_different_app(stream) {
                    continue;
                }
                if stream.title.is_empty() {
                    continue;
                }
                let pw_title = Self::strip_portal_hash(&stream.title);
                let pw_lower = pw_title.to_lowercase();
                let pw_words: Vec<&str> = pw_lower.split_whitespace().collect();
                if pw_words.is_empty() {
                    continue;
                }
                let pw_prefix_count = pw_words.len().min(prefix_count);
                if pw_prefix_count >= 2 {
                    let mut matches = 0;
                    for j in 0..pw_prefix_count {
                        if title_words[j] == pw_words[j] {
                            matches += 1;
                        }
                    }
                    if matches >= 2 {
                        return Some(i);
                    }
                }
            }
        }
        // Try matching by checking if any word from the title appears in the PipeWire title.
        // Only use words longer than 4 chars to avoid false matches on common short words
        // like "the", "tab", "new", etc.
        let title_words: Vec<&str> = title_lower
            .split_whitespace()
            .filter(|w| w.len() > 4)
            .collect();
        if !title_words.is_empty() {
            for (i, stream) in frames.iter().enumerate() {
                if exclude.contains(&i) {
                    continue;
                }
                if should_skip_bound(stream, window_id) {
                    continue;
                }
                if should_skip_different_app(stream) {
                    continue;
                }
                if stream.title.is_empty() {
                    continue;
                }
                let pw_title = Self::strip_portal_hash(&stream.title);
                let pw_lower = pw_title.to_lowercase();
                for word in &title_words {
                    if pw_lower.contains(word) {
                        return Some(i);
                    }
                }
            }
        }
        // No last resort fallback: if no title match was found, return None.
        // Previously, we would match any unbound stream when there was exactly
        // one available. This caused cross-app frame mixing — e.g., pcmanfm
        // would get Edge's stream just because it was the only unbound one.
        // It is better to show no frame than the wrong frame.
        None
    }
}

/// Initialize and start the PipeWire capture service.
///
/// This is the entry point called from `main.rs`. It:
/// 1. Initializes the PipeWire library
/// 2. Probes the portal to discover the actual window count
/// 3. Captures all windows via `capture_windows_range`
/// 4. Spawns a dedicated stream thread per window
/// 5. Binds streams to Wayland window IDs in the persistent registry
/// 6. Waits for format negotiation to complete
///
/// Runs asynchronously on the tokio runtime. If capture fails, the service
/// remains in a clean state with zero streams.
pub async fn init_capture_service(
    service: &PipewireCaptureService,
    connection: &zbus::Connection,
    desktop: &Proxy<'_>,
    max_windows: usize,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    pw::init();

    // Get the saved restore token to bypass the portal dialog
    let restore_token = service
        .restore_token
        .try_lock_for(std::time::Duration::from_millis(50))
        .map(|g| g.clone())
        .unwrap_or_default();
    // Capture all windows
    let (results, new_restore_token) = capture_windows_range(
        connection,
        desktop,
        0,
        max_windows,
        restore_token.clone(),
        None,
    )
    .await?;

    // Update the in-memory restore token from the portal response
    if let Some(ref token) = new_restore_token {
        if let Some(mut saved_token) = service
            .restore_token
            .try_lock_for(std::time::Duration::from_millis(50))
        {
            *saved_token = Some(token.clone());
        }
    }

    if results.is_empty() {
        // If capture failed, clear the stale restore token
        if let Some(mut token) = service
            .restore_token
            .try_lock_for(std::time::Duration::from_millis(50))
        {
            *token = None;
        }
        return Ok(());
    }

    let node_ids: Vec<u32> = results.iter().map(|(_, nid, _, _, _)| *nid).collect();
    let titles: Vec<String> = results.iter().map(|(_, _, t, _, _)| t.clone()).collect();
    let count = results.len();
    let mut unregistered_portal_sessions: HashSet<OwnedObjectPath> = results
        .iter()
        .map(|(_, _, _, _, session)| session.clone())
        .collect();

    // Update capture state
    if let Some(mut state) = service
        .capture_state
        .try_lock_for(std::time::Duration::from_millis(50))
    {
        state.node_ids = node_ids;
        state.titles = titles;
        state.count = count;
    }

    // Read the chooser file to get the portal's window order.
    // The chooser file lists windows in the same order as the portal provides them,
    // which matches the stream capture order. This is essential for correctly binding
    // same-title windows to their streams — without it, the binding order is arbitrary.
    let chooser_titles: Vec<String> = std::fs::read_to_string("/tmp/chooser-windows.txt")
        .ok()
        .map(|content| {
            content
                .lines()
                .filter(|l| !l.is_empty())
                .map(|s| s.trim().to_string())
                .collect()
        })
        .unwrap_or_default();

    // Spawn stream threads and bind them to the persistent registry
    for (idx, (fd, node_id, title, preferred_size, portal_session)) in
        results.into_iter().enumerate()
    {
        // Look up the stable Wayland window ID for this stream.
        // Strip the portal hash suffix so "dock (hash)" matches the Wayland title "dock".
        //
        // For same-title windows, use the chooser file order to determine which window
        // gets which stream. The chooser file lists windows in portal order, which matches
        // the stream index order. We count how many windows with the same title appear
        // before this index in the chooser file, then pick the corresponding unbound ID.
        let window_id = {
            // Release window_ids before bindings to avoid lock ordering issues
            let ids = service
                .window_ids
                .try_lock_for(std::time::Duration::from_millis(50))
                .and_then(|map| {
                    let clean_title = PipewireCaptureService::strip_portal_hash(&title);
                    map.get(&clean_title).cloned()
                });
            let matched_ids = ids.as_ref().and_then(|v| {
                let bindings = service
                    .bindings
                    .try_lock_for(std::time::Duration::from_millis(50))?;
                if v.len() <= 1 {
                    // Only one window with this title — pick it directly
                    v.iter().find(|id| !bindings.contains_key(id)).copied()
                } else {
                    // Multiple windows with the same title — use chooser file order.
                    // Count how many streams with this title (hash-stripped) appear
                    // before this index in the chooser file. That count tells us which
                    // unbound ID to pick from the sorted window_ids vec.
                    let clean_title_for_count = PipewireCaptureService::strip_portal_hash(&title);
                    let mut same_title_count_before = 0;
                    for ci in 0..idx {
                        if let Some(chooser_title) = chooser_titles.get(ci) {
                            let chooser_clean =
                                PipewireCaptureService::strip_portal_hash(chooser_title);
                            if chooser_clean == clean_title_for_count {
                                same_title_count_before += 1;
                            }
                        }
                    }
                    // Pick the unbound ID at the same position as this stream among same-title streams
                    v.iter()
                        .filter(|id| !bindings.contains_key(id))
                        .nth(same_title_count_before)
                        .copied()
                }
            });
            matched_ids
        };
        let (quit_tx, quit_rx) = std::sync::mpsc::channel();
        let stream_data = Arc::new(StreamFrameData {
            frame_activity: Arc::new(PipewireStreamActivity::new()),
            frame: Arc::new(Mutex::new(None)),
            preview_snapshot: Arc::new(Mutex::new(None)),
            last_captured_dimensions: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            cached_rgba: Arc::new(parking_lot::Mutex::new(None)),
            format_info: Arc::new(Mutex::new(None)),
            ready: Arc::new(AtomicBool::new(false)),
            title: title.clone(),
            window_id: Arc::new(Mutex::new(window_id)),
            app_id: None,
            shutdown: Arc::new(AtomicBool::new(false)),
            thread_handle: Arc::new(Mutex::new(None)),
            mainloop_quit: Arc::new(Mutex::new(Some(quit_tx))),
            node_id,
            portal_session: portal_session.clone(),
        });

        let Some(mut frames) = service
            .stream_frames
            .try_lock_for(std::time::Duration::from_millis(50))
        else {
            drop(quit_rx);
            continue;
        };
        if idx < frames.len() {
            frames[idx] = stream_data.clone();
        } else {
            frames.push(stream_data.clone());
        }
        drop(frames);
        unregistered_portal_sessions.remove(&portal_session);

        // Bind the initial stream to the window in the persistent registry
        if let Some(wid) = window_id {
            service.bind_window_to_stream(wid, idx, &title);
        }

        // FIX (v1.5.5): Pass visibility info so the stream thread can skip
        // frame processing when the popup is closed or the stream is inactive.
        let vis = StreamVisibility {
            window_list_open: Arc::clone(&service.window_list_open),
            selected_node_id: Arc::clone(&service.selected_stream_node_id),
            probe_signal: Arc::clone(&service.probe_signal),
        };
        let handle = spawn_stream_thread(
            fd,
            node_id,
            idx,
            stream_data.clone(),
            vis,
            service.frame_ready_notifier.clone(),
            preferred_size,
        );
        *stream_data.thread_handle.lock() = Some(handle);
        drop(quit_rx); // Receiver not needed outside the thread
    }

    for session in unregistered_portal_sessions {
        close_portal_session(connection, &session).await;
    }

    // Wait for streams to negotiate format (up to 5 seconds).
    // If some streams never become ready (e.g., pcmanfm-qt windows that
    // refuse to negotiate), we continue with the streams that did become ready
    // instead of blocking indefinitely.
    for _ in 0..50 {
        // Use timeout lock so the draw thread isn't blocked while we wait
        let ready = service
            .stream_frames
            .try_lock_for(std::time::Duration::from_millis(50))
            .map(|frames| {
                frames
                    .iter()
                    .filter(|s| s.ready.load(Ordering::Acquire))
                    .count()
            })
            .unwrap_or(0);
        if ready == count {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    service.running.store(true, Ordering::Release);
    service.health.mark_running();
    Ok(())
}

/// Generate a unique handle token for D-Bus portal requests.
///
/// Each portal method call requires a unique handle token to correlate
/// requests with response signals. Uses a monotonically increasing counter.
fn next_token() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("dock_{}", n)
}

/// Path where the XDG Desktop Portal restore token is stored.
///
/// The token allows the portal to remember screen capture permission across
/// restarts, bypassing the confirmation dialog. Note: the wlr portal uses
/// `persist_mode=2` internally, so this file may not be used in practice.
const RESTORE_TOKEN_PATH: &str = ".config/dock/pipewire_restore_token";

/// Load the saved restore token from `~/.config/dock/pipewire_restore_token`.
///
/// Returns `None` if the file doesn't exist or can't be read.
fn load_restore_token() -> Option<String> {
    let home = std::env::var("HOME").ok()?;
    let path = format!("{}/{}", home, RESTORE_TOKEN_PATH);
    std::fs::read_to_string(&path).ok()
}

/// Save the restore token to `~/.config/dock/pipewire_restore_token`.
///
/// Creates the directory if it doesn't exist. Silently ignores errors.
fn save_restore_token(token: &str) {
    let home = match std::env::var("HOME") {
        Ok(h) => h,
        Err(_) => return,
    };
    let dir = format!("{}/.config/dock", home);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let _ = std::fs::write(format!("{}/pipewire_restore_token", dir), token);
}

/// Create a new XDG Desktop Portal session via D-Bus.
///
/// A session is the first step in the ScreenCast portal flow. It returns an
/// object path that is used by `select_sources` and `start_capture`.
///
/// The session is associated with `list-widget.desktop` so the portal knows
/// which application is requesting capture permission.
async fn create_session(
    connection: &zbus::Connection,
    desktop: &Proxy<'_>,
) -> Result<OwnedObjectPath, Box<dyn std::error::Error + Send + Sync>> {
    let handle_token = next_token();
    let session_handle_token = next_token();

    let unique = connection
        .unique_name()
        .unwrap()
        .as_str()
        .trim_start_matches(':');
    let bus_name = unique.replace('.', "_");
    let request_path = format!(
        "/org/freedesktop/portal/desktop/request/{}/{}",
        bus_name, handle_token
    );

    let request = Proxy::new(
        connection,
        "org.freedesktop.portal.Desktop",
        request_path.as_str(),
        "org.freedesktop.portal.Request",
    )
    .await?;

    let mut signal = request.receive_signal("Response").await?;

    let options: HashMap<String, Variant<'_>> = HashMap::from([
        (
            "handle_token".to_string(),
            Variant::Str(handle_token.as_str().into()),
        ),
        (
            "session_handle_token".to_string(),
            Variant::Str(session_handle_token.as_str().into()),
        ),
        (
            "desktop_file".to_string(),
            Variant::Str("list-widget.desktop".into()),
        ),
    ]);

    desktop.call_method("CreateSession", &(options,)).await?;

    let sig_opt = tokio::time::timeout(std::time::Duration::from_secs(10), signal.next())
        .await
        .map_err(|_| "CreateSession timed out waiting for Response signal")?;
    let sig = sig_opt.ok_or("Signal stream ended")?;

    let (response, session_path): (u32, OwnedObjectPath) = match sig.body().deserialize() {
        Ok(result) => result,
        Err(_) => {
            let (resp, props) = match sig
                .body()
                .deserialize::<(u32, HashMap<String, OwnedVariant>)>()
            {
                Ok(result) => result,
                Err(e) => {
                    tracing::warn!("Failed to deserialize portal response: {}", e);
                    return Err("Failed to parse portal CreateSession response".into());
                }
            };
            if let Some(val) = props.get("session_handle") {
                if let Variant::Str(s) = &**val {
                    if let Ok(path) = OwnedObjectPath::try_from(s.as_str()) {
                        if resp != 0 {
                            return Err(format!("Session creation failed: {}", resp).into());
                        }
                        return Ok(path);
                    } else {
                        tracing::warn!("Invalid session path in portal response");
                    }
                }
            }
            if let Some(val) = props.get("session") {
                if let Variant::ObjectPath(path) = &**val {
                    if resp != 0 {
                        return Err(format!("Session creation failed: {}", resp).into());
                    }
                    return Ok(OwnedObjectPath::from(path.clone()));
                }
            }
            return Err("No session path in portal response dict".into());
        }
    };
    if response != 0 {
        return Err(format!("Session creation failed: {}", response).into());
    }
    Ok(session_path)
}

async fn close_portal_session(connection: &zbus::Connection, session: &OwnedObjectPath) {
    let proxy = match Proxy::new(
        connection,
        "org.freedesktop.portal.Desktop",
        session.as_str(),
        "org.freedesktop.portal.Session",
    )
    .await
    {
        Ok(proxy) => proxy,
        Err(error) => {
            tracing::debug!(session = %session, %error, "Failed to create portal session close proxy");
            return;
        }
    };

    match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        proxy.call_method("Close", &()),
    )
    .await
    {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            tracing::debug!(session = %session, %error, "Failed to close portal session");
        }
        Err(_) => {
            tracing::warn!(session = %session, "Timed out closing portal session");
        }
    }
}

fn portal_sessions_to_close(
    removed_sessions: impl IntoIterator<Item = OwnedObjectPath>,
    active_sessions: impl IntoIterator<Item = OwnedObjectPath>,
) -> Vec<OwnedObjectPath> {
    let active_sessions: HashSet<_> = active_sessions.into_iter().collect();
    let mut seen = HashSet::new();
    removed_sessions
        .into_iter()
        .filter(|session| !active_sessions.contains(session) && seen.insert(session.clone()))
        .collect()
}

/// Call `SelectSources` on the XDG Desktop Portal to select capture sources.
///
/// This is the second step in the ScreenCast portal flow. Configures the
/// session with monitor and window source types enabled (`types=3`), and allows
/// multiple sources. The `restore_token` is passed here (not to `Start`) to
/// restore prior authorization when supported by the portal backend.
///
/// Key options:
/// - `types=3`: monitor (`1`) and window (`2`) source types
/// - `multiple=true`: permit multiple selected sources
/// - `cursor_mode=1`: exclude cursor
/// - `persist_mode=2`: remember permission (wlr-specific)
async fn select_sources(
    connection: &zbus::Connection,
    desktop: &Proxy<'_>,
    session: &OwnedObjectPath,
    restore_token: Option<&str>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let handle_token = next_token();

    let unique = connection
        .unique_name()
        .ok_or("No unique D-Bus name")?
        .as_str()
        .trim_start_matches(':');
    let bus_name = unique.replace('.', "_");
    let request_path = format!(
        "/org/freedesktop/portal/desktop/request/{}/{}",
        bus_name, handle_token
    );

    let request = Proxy::new(
        connection,
        "org.freedesktop.portal.Desktop",
        request_path.as_str(),
        "org.freedesktop.portal.Request",
    )
    .await?;

    let mut signal = request.receive_signal("Response").await?;

    // Build options — restore_token must be on SelectSources, not Start,
    // to bypass the portal confirmation dialog.
    let mut options: HashMap<String, Variant<'_>> = HashMap::from([
        (
            "handle_token".to_string(),
            Variant::Str(handle_token.as_str().into()),
        ),
        ("types".to_string(), Variant::U32(3)), // monitor (1) + window (2)
        ("multiple".to_string(), Variant::Bool(true)),
        ("cursor_mode".to_string(), Variant::U32(1)),
        ("persist_mode".to_string(), Variant::U32(2)),
    ]);
    if let Some(token) = restore_token {
        options.insert("restore_token".to_string(), Variant::Str(token.into()));
    }

    desktop
        .call_method("SelectSources", &(session, options))
        .await?;

    // Wait for the response signal with a timeout to prevent the portal from
    // hanging indefinitely (e.g., when certain windows like pcmanfm-qt cause
    // the wlr portal to stall).
    let sig_opt = tokio::time::timeout(std::time::Duration::from_secs(10), signal.next())
        .await
        .map_err(|_| "SelectSources timed out waiting for Response signal")?;
    let sig = sig_opt.ok_or("SelectSources signal stream ended")?;
    let response: u32 = if let Ok((r,)) = sig.body().deserialize::<(u32,)>() {
        r
    } else if let Ok((r, _props)) = sig
        .body()
        .deserialize::<(u32, HashMap<String, OwnedVariant>)>()
    {
        r
    } else {
        tracing::warn!("Failed to deserialize SelectSources response");
        return Err("Failed to parse SelectSources response".into());
    };
    if response != 0 {
        return Err(format!("SelectSources canceled (response={})", response).into());
    }
    Ok(())
}

/// Call `Start` on the XDG Desktop Portal to begin screen capture.
///
/// This is the third and final step in the ScreenCast portal flow. Returns
/// the list of captured streams (node ID + properties) and an optional
/// restore token for future sessions.
///
/// The portal spawns the configured chooser script (`chooser-all.sh`) during
/// this call. That script writes the available window titles to
/// `/tmp/chooser-windows.txt` and the selected title to
/// `/tmp/chooser-selected-title.txt`.
async fn start_capture(
    connection: &zbus::Connection,
    desktop: &Proxy<'_>,
    session: &OwnedObjectPath,
) -> Result<
    (
        Vec<(u32, HashMap<String, String>, Option<(u32, u32)>)>,
        Option<String>,
    ),
    Box<dyn std::error::Error + Send + Sync>,
> {
    let handle_token = next_token();

    let unique = connection
        .unique_name()
        .ok_or("No unique D-Bus name")?
        .as_str()
        .trim_start_matches(':');
    let bus_name = unique.replace('.', "_");
    let request_path = format!(
        "/org/freedesktop/portal/desktop/request/{}/{}",
        bus_name, handle_token
    );

    let request = Proxy::new(
        connection,
        "org.freedesktop.portal.Desktop",
        request_path.as_str(),
        "org.freedesktop.portal.Request",
    )
    .await?;

    let mut signal = request.receive_signal("Response").await?;

    let options: HashMap<String, Variant<'_>> = HashMap::from([(
        "handle_token".to_string(),
        Variant::Str(handle_token.as_str().into()),
    )]);

    desktop
        .call_method("Start", &(session, handle_token.as_str(), options))
        .await?;

    // Wait for the Start response signal with a timeout to prevent the portal
    // from hanging indefinitely (e.g., when certain windows like pcmanfm-qt
    // cause the wlr portal to stall).
    let sig_opt = tokio::time::timeout(std::time::Duration::from_secs(10), signal.next())
        .await
        .map_err(|_| "Start timed out waiting for Response signal")?;
    let sig = sig_opt.ok_or("Start signal stream ended")?;
    let (response, props): (u32, HashMap<String, OwnedVariant>) = sig.body().deserialize()?;

    if response != 0 {
        return Err(format!("Start failed: {}", response).into());
    }

    let mut streams = Vec::new();
    let mut restore_token = None;

    for (key, val) in &props {
        if key == "streams" {
            if let Variant::Array(arr) = &**val {
                for item in arr.inner() {
                    if let Variant::Structure(tup) = item {
                        let mut node_id = 0u32;
                        let mut stream_props = HashMap::new();
                        let mut stream_size = None;
                        for (i, field) in tup.fields().iter().enumerate() {
                            match field {
                                Variant::U32(id) if i == 0 => {
                                    node_id = *id;
                                }
                                Variant::Dict(dict) if i == 1 => {
                                    for (k, v) in dict.iter() {
                                        if let Variant::Str(key_str) = k {
                                            if key_str == "size" {
                                                stream_size = parse_portal_stream_size(v);
                                            }
                                            stream_props
                                                .insert(key_str.to_string(), format!("{}", v));
                                        }
                                    }
                                }
                                Variant::Array(dict_arr) if i == 1 => {
                                    for entry in dict_arr.inner() {
                                        if let Variant::Structure(entry_tup) = entry {
                                            let mut entry_key = String::new();
                                            let mut entry_val = String::new();
                                            for (j, f) in entry_tup.fields().iter().enumerate() {
                                                match f {
                                                    Variant::Str(s) if j == 0 => {
                                                        entry_key = s.to_string();
                                                    }
                                                    _ if j == 1 => {
                                                        if entry_key == "size" {
                                                            stream_size =
                                                                parse_portal_stream_size(f);
                                                        }
                                                        entry_val = format!("{}", f);
                                                    }
                                                    _ => {}
                                                }
                                            }
                                            if !entry_key.is_empty() {
                                                stream_props.insert(entry_key, entry_val);
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        streams.push((node_id, stream_props, stream_size));
                    }
                }
            }
        } else if key == "restore_token" {
            if let Variant::Str(s) = &**val {
                restore_token = Some(s.to_string());
            }
        }
    }

    Ok((streams, restore_token))
}

fn parse_portal_stream_size(value: &Variant<'_>) -> Option<(u32, u32)> {
    let Variant::Structure(size) = value else {
        return None;
    };
    let fields = size.fields();
    let width = match fields.first()? {
        Variant::I32(value) => u32::try_from(*value).ok()?,
        Variant::U32(value) => *value,
        _ => return None,
    };
    let height = match fields.get(1)? {
        Variant::I32(value) => u32::try_from(*value).ok()?,
        Variant::U32(value) => *value,
        _ => return None,
    };
    (width > 0 && height > 0).then_some((width, height))
}

fn preferred_capture_size(size: Option<(u32, u32)>) -> (u32, u32) {
    size.filter(|(width, height)| (1..=7680).contains(width) && (1..=4320).contains(height))
        .unwrap_or((1920, 1080))
}

/// Open a PipeWire remote connection via the XDG Desktop Portal.
///
/// Calls `OpenPipeWireRemote` to get a file descriptor that can be used to
/// connect to the PipeWire core. The FD is passed to `spawn_stream_thread`
/// to create the actual capture stream.
async fn open_pipewire_remote(
    _connection: &zbus::Connection,
    desktop: &Proxy<'_>,
    session: &OwnedObjectPath,
) -> Result<OwnedFd, Box<dyn std::error::Error + Send + Sync>> {
    let handle_token = next_token();

    let options: HashMap<String, Variant<'_>> = HashMap::from([(
        "handle_token".to_string(),
        Variant::Str(handle_token.as_str().into()),
    )]);

    let msg = desktop
        .call_method("OpenPipeWireRemote", &(session, options))
        .await?;

    let body = msg.body();
    let fd_val: Fd<'_> = body
        .deserialize()
        .map_err(|_e| "Failed to deserialize PipeWire FD")?;

    let owned_fd = match fd_val {
        Fd::Borrowed(borrowed) => borrowed
            .try_clone_to_owned()
            .map_err(|_e| "Failed to clone file descriptor")?,
        Fd::Owned(owned) => owned,
    };

    Ok(owned_fd)
}

/// Probe the portal to discover how many windows are available for capture.
///
/// Does a single portal session to trigger the chooser script, which writes
/// the window list to `/tmp/chooser-windows.txt`. The stream FD is discarded;
/// only the file is read to count the windows.
///
/// This prevents trying invalid indices (e.g., 0..20 when only 5 windows exist),
/// which would cause failed portal sessions and "wlroots: no output found" errors.
async fn probe_window_count(
    connection: &zbus::Connection,
    desktop: &Proxy<'_>,
    restore_token: Option<&str>,
) -> usize {
    // Do a single portal session to trigger the chooser, which writes the window
    // list to /tmp/chooser-windows.txt. We discard the stream FD and just read
    // the file to count the windows.
    let _ = std::fs::write("/tmp/chooser-index.txt", "0");
    let session = match create_session(connection, desktop).await {
        Ok(s) => s,
        Err(_) => return 0,
    };
    if select_sources(connection, desktop, &session, restore_token)
        .await
        .is_err()
    {
        // If portal session failed, try to read the existing chooser file
        let count = std::fs::read_to_string("/tmp/chooser-windows.txt")
            .map(|content| content.lines().filter(|l| !l.is_empty()).count())
            .unwrap_or(0);
        close_portal_session(connection, &session).await;
        return count;
    }
    let _ = start_capture(connection, desktop, &session).await;
    // Small delay to let the chooser script finish writing the file
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // Read the window count from the chooser file
    let count = std::fs::read_to_string("/tmp/chooser-windows.txt")
        .map(|content| content.lines().filter(|l| !l.is_empty()).count())
        .unwrap_or(0);
    close_portal_session(connection, &session).await;
    count
}

/// Capture a range of windows by their portal index.
///
/// For each window index in `[start_idx, end_idx)`:
/// 1. Writes the index to `/tmp/chooser-index.txt` for the chooser script
/// 2. Creates a portal session, selects sources, and starts capture
/// 3. Opens the PipeWire remote FD
/// 4. Reads the window title from `/tmp/chooser-windows.txt`
///
/// Individual failures are non-fatal (`continue`), so one failed window
/// doesn't kill the entire capture loop. Returns the list of captured
/// streams and the latest restore token.
async fn capture_windows_range(
    connection: &zbus::Connection,
    desktop: &Proxy<'_>,
    start_idx: usize,
    end_idx: usize,
    restore_token: Option<String>,
    known_count: Option<usize>,
) -> Result<CaptureWindowResults, Box<dyn std::error::Error + Send + Sync>> {
    let mut results: Vec<CapturedWindowStream> = Vec::new();
    let mut latest_restore_token: Option<String> = None;

    // Use the known window count from the chooser file if available, avoiding a
    // redundant portal session that can return a stale count missing newly opened windows.
    // When the monitor calls capture_windows_range incrementally (Phase 2), it already
    // ran a portal session and read the chooser file — probing again can yield a lower
    // count if the new window opened between the two portal sessions.
    let actual_count = match known_count {
        Some(count) => count,
        None => probe_window_count(connection, desktop, restore_token.as_deref()).await,
    };
    let end_idx = end_idx.min(actual_count);

    for idx in start_idx..end_idx {
        // Tell the chooser which window to select (0-based)
        std::fs::write("/tmp/chooser-index.txt", idx.to_string()).ok();

        let session = match create_session(connection, desktop).await {
            Ok(s) => s,
            Err(_) => continue,
        };

        // Pass the restore token on the first iteration to bypass the portal dialog.
        // The token is passed to SelectSources per the XDG Desktop Portal spec.
        let token_for_this = if idx == start_idx {
            restore_token.as_deref()
        } else {
            None
        };
        if select_sources(connection, desktop, &session, token_for_this)
            .await
            .is_err()
        {
            close_portal_session(connection, &session).await;
            continue;
        }

        let (streams, new_restore_token) = match start_capture(connection, desktop, &session).await
        {
            Ok(s) => s,
            Err(_) => {
                close_portal_session(connection, &session).await;
                continue;
            }
        };

        // Save the latest restore token from the portal
        if new_restore_token.is_some() {
            latest_restore_token = new_restore_token.clone();
        }

        if streams.is_empty() {
            close_portal_session(connection, &session).await;
            continue;
        }

        let fd = match open_pipewire_remote(connection, desktop, &session).await {
            Ok(f) => f,
            Err(_) => {
                close_portal_session(connection, &session).await;
                continue;
            }
        };

        let mut captured_stream = false;
        for (node_id, props, preferred_size) in &streams {
            // The PipeWire properties rarely contain the actual window title.
            // Read the title from the chooser-selected-title.txt file, which is written
            // by chooser-all.sh for the specific window that was selected. This is more
            // reliable than indexing into the chooser file, because the chooser file
            // order can change between portal sessions (probe_window_count, SelectSources,
            // Start all rewrite it), making the index-based lookup return the wrong title.
            let chooser_title = std::fs::read_to_string("/tmp/chooser-selected-title.txt")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            let default_title = format!("Window {}", results.len() + 1);
            let title = chooser_title.unwrap_or_else(|| {
                props
                    .get("window.title")
                    .or_else(|| props.get("node.name"))
                    .or_else(|| props.get("application.name"))
                    .or_else(|| props.get("node.description"))
                    .unwrap_or(&default_title)
                    .clone()
            });
            match fd.try_clone() {
                Ok(cloned_fd) => {
                    results.push((cloned_fd, *node_id, title, *preferred_size, session.clone()));
                    captured_stream = true;
                }
                Err(e) => {
                    tracing::warn!("Failed to clone PipeWire FD for node {}: {}", node_id, e);
                }
            }
        }
        if !captured_stream {
            close_portal_session(connection, &session).await;
        }
    }

    // Save the restore token to disk if we got one
    if let Some(ref token) = latest_restore_token {
        save_restore_token(token);
    }

    Ok((results, latest_restore_token))
}

/// Spawn a dedicated thread for a single PipeWire capture stream.
///
/// Each thread runs its own `MainLoopRc` and continuously receives video
/// buffers from the PipeWire node. The thread:
/// 1. Creates a PipeWire context and connects via the provided FD
/// 2. Creates a stream with format negotiation (BGRx/BGRA/RGBA/RGB, up to 8K@60fps)
/// 3. Registers listeners for state changes, format negotiation, and buffer processing
/// 4. Enters an infinite loop iterating the main loop with a 13ms timeout (~75fps)
///
/// The `process` callback copies selected-stream buffers into `stream_data.frame`
/// and periodically refreshes inactive-stream thumbnail snapshots while the popup
/// is open. Format conversion happens on demand in `get_active_frame()`.
///
/// Shared state passed to stream threads for visibility-based capture control.
///
/// Each stream thread knows whether the popup is open and which stable PipeWire
/// node is selected. It refreshes inactive thumbnails at a bounded rate while the
/// popup is open and drains other buffers without copying.
#[derive(Clone)]
struct StreamVisibility {
    /// Whether the window list popup is currently open.
    window_list_open: Arc<AtomicBool>,
    /// Stable node ID selected by the popup; stream indices can change as windows close.
    selected_node_id: Arc<AtomicU64>,
    /// Wakes the monitor when a PipeWire worker enters a terminal state.
    probe_signal: Arc<tokio::sync::Notify>,
}

/// Spawn a dedicated thread for a single PipeWire capture stream.
///
/// Returns a `JoinHandle` so the caller can join the thread after signaling
/// shutdown. The thread checks `stream_data.shutdown` each iteration of its
/// main loop and exits cleanly when the flag is set.
fn spawn_stream_thread(
    fd: OwnedFd,
    node_id: u32,
    idx: usize,
    stream_data: Arc<StreamFrameData>,
    visibility: StreamVisibility,
    frame_ready_notifier: Option<Arc<FrameReadyNotifier>>,
    preferred_size: Option<(u32, u32)>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mainloop = match pw::main_loop::MainLoopRc::new(None) {
            Ok(ml) => ml,
            Err(_) => {
                return;
            }
        };
        let context = match pw::context::ContextRc::new(&mainloop, None) {
            Ok(ctx) => ctx,
            Err(_) => {
                return;
            }
        };
        let loop_ = mainloop.loop_();

        let core = match context.connect_fd_rc(fd, None) {
            Ok(c) => c,
            Err(_) => {
                return;
            }
        };

        let stream = match pw::stream::StreamRc::new(
            core.clone(),
            &format!("dock-capture-{}", idx),
            properties! {
                *pw::keys::MEDIA_TYPE => "Video",
                *pw::keys::MEDIA_CATEGORY => "Capture",
                *pw::keys::MEDIA_ROLE => "Camera",
            },
        ) {
            Ok(s) => s,
            Err(_) => {
                return;
            }
        };

        let frame_data_for_process = Arc::clone(&stream_data.frame);
        let preview_snapshot_for_process = Arc::clone(&stream_data.preview_snapshot);
        let captured_dimensions_for_process = Arc::clone(&stream_data.last_captured_dimensions);
        let generation_for_process = Arc::clone(&stream_data.generation);
        let cached_rgba_for_process = Arc::clone(&stream_data.cached_rgba);
        let format_info_for_process = Arc::clone(&stream_data.format_info);
        let frame_activity_for_process = Arc::clone(&stream_data.frame_activity);
        let frame_ready_notifier_for_process = frame_ready_notifier.clone();
        let format_info_for_param = Arc::clone(&stream_data.format_info);
        let ready_flag_for_param = Arc::clone(&stream_data.ready);
        let shutdown_flag = Arc::clone(&stream_data.shutdown);
        let ready_flag_for_state = Arc::clone(&stream_data.ready);
        let shutdown_flag_for_state = Arc::clone(&stream_data.shutdown);
        let probe_signal_for_state = Arc::clone(&visibility.probe_signal);
        let crop_meta_param_bytes = video_crop_metadata_param_bytes();
        let stream_idx_for_log = idx;
        let title_for_log = stream_data.title.clone();
        let title_for_state = title_for_log.clone();
        let title_for_process = title_for_log.clone();
        let title_for_param = title_for_log.clone();
        let mut fps_window_start = Instant::now();
        let mut frames_in_fps_window = 0u64;
        let mut last_preview_snapshot_update: Option<Instant> = None;

        let _listener = stream
            .add_local_listener_with_user_data(())
            .state_changed(move |_stream, _user_data: &mut (), old, new| {
                let was_ready = ready_flag_for_state.load(Ordering::Acquire);
                if !should_recover_stream_state(&new, was_ready)
                    || shutdown_flag_for_state.swap(true, Ordering::AcqRel)
                {
                    return;
                }

                ready_flag_for_state.store(false, Ordering::Release);
                tracing::warn!(
                    target: "dock::services::pipewire_capture",
                    stream_index = stream_idx_for_log,
                    node_id,
                    title = %title_for_state,
                    old_state = ?old,
                    new_state = ?new,
                    "PipeWire stream entered a terminal state; requesting recapture"
                );
                probe_signal_for_state.notify_one();
            })
            .param_changed(move |stream, _user_data: &mut (), id, param| {
                let Some(param) = param else {
                    return;
                };
                if id != pw::spa::param::ParamType::Format.as_raw() {
                    return;
                }

                let (media_type, media_subtype) =
                    match pw::spa::param::format_utils::parse_format(param) {
                        Ok(v) => v,
                        Err(_) => return,
                    };

                if media_type != pw::spa::param::format::MediaType::Video
                    || media_subtype != pw::spa::param::format::MediaSubtype::Raw
                {
                    return;
                }

                let mut format = pw::spa::param::video::VideoInfoRaw::new();
                if format.parse(param).is_ok() {
                    if let Some(mut guard) = format_info_for_param.try_lock() {
                        guard.replace((format.size().width, format.size().height, format.format()));
                    }
                    crate::diagnostics::pipewire_debug(format_args!(
                        "format negotiated stream_index={} node_id={} title={:?} dimensions={}x{} format={:?}",
                        stream_idx_for_log,
                        node_id,
                        title_for_param,
                        format.size().width,
                        format.size().height,
                        format.format()
                    ));
                    if let Some(crop_meta_param) =
                        pw::spa::pod::Pod::from_bytes(&crop_meta_param_bytes)
                    {
                        let mut metadata_params = [crop_meta_param];
                        let _ = stream.update_params(&mut metadata_params);
                    }
                    if stream.set_active(true).is_ok() {
                        ready_flag_for_param.store(true, Ordering::Release);
                    }
                }
            })
            .process(move |stream, _| {
                let popup_open = visibility.window_list_open.load(Ordering::Acquire);
                let selected = should_process_pipewire_frame(
                    popup_open,
                    visibility.selected_node_id.load(Ordering::Acquire),
                    node_id,
                );
                let has_preview_snapshot = preview_snapshot_for_process
                    .try_lock()
                    .map(|snapshot| snapshot.is_some())
                    .unwrap_or(true);
                let now = Instant::now();
                let snapshot_refresh_due = last_preview_snapshot_update
                    .map(|last_update| {
                        now.duration_since(last_update) >= PREVIEW_SNAPSHOT_REFRESH_INTERVAL
                    })
                    .unwrap_or(true);
                if !should_process_or_refresh_preview(
                    selected,
                    has_preview_snapshot,
                    snapshot_refresh_due,
                ) {
                    let buffer = {
                        let _cpu_scope = crate::services::cpu_profiler::scope(
                            crate::services::cpu_profiler::Phase::PipewireFrameAcquisition,
                        );
                        stream.dequeue_buffer()
                    };
                    if buffer.is_some() {
                        frame_activity_for_process.record_buffer();
                    }
                    let frame_cleared = frame_data_for_process
                        .try_lock()
                        .is_some_and(|mut frame| frame.take().is_some());
                    if frame_cleared {
                        if let Some(mut cache) = cached_rgba_for_process.try_lock() {
                            *cache = None;
                        }
                    }
                    return;
                }

                let buffer = {
                    let _cpu_scope = crate::services::cpu_profiler::scope(
                        crate::services::cpu_profiler::Phase::PipewireFrameAcquisition,
                    );
                    stream.dequeue_buffer()
                };
                if buffer.is_some() {
                    frame_activity_for_process.record_buffer();
                }
                match buffer {
                    None => {
                        let elapsed = fps_window_start.elapsed();
                        if elapsed >= std::time::Duration::from_secs(2)
                            && crate::diagnostics::pipewire_debug_enabled()
                        {
                            let fps = frames_in_fps_window as f64 / elapsed.as_secs_f64();
                            crate::diagnostics::pipewire_debug(format_args!(
                                "no PipeWire buffer stream_index={} node_id={} title={:?} frames_copied={} fps={fps:.2} selected=true",
                                stream_idx_for_log,
                                node_id,
                                title_for_process,
                                frames_in_fps_window
                            ));
                            frames_in_fps_window = 0;
                            fps_window_start = Instant::now();
                        }
                    }
                    Some(mut buffer) => {
                        let crop = buffer
                            .find_meta::<pw::spa::buffer::meta::MetaVideoCrop>()
                            .and_then(|metadata| {
                                let region = metadata.meta_region();
                                if !region.is_valid() {
                                    return None;
                                }
                                let region = region.as_raw().region;
                                Some((
                                    region.position.x,
                                    region.position.y,
                                    region.size.width,
                                    region.size.height,
                                ))
                            });
                        let datas = buffer.datas_mut();
                        if datas.is_empty() {
                            return;
                        }

                        let data = &mut datas[0];
                        let (offset, size, stride) = {
                            let chunk = data.chunk();
                            (
                                chunk.offset() as usize,
                                chunk.size() as usize,
                                chunk.stride(),
                            )
                        };

                        if let Some(samples) = data.data() {
                            if size > 0 {
                                // Use try_lock to avoid blocking the PipeWire main loop.
                                // If the draw thread holds the lock, we skip this frame
                                // rather than freezing the stream thread.
                                let (w, h, fmt) = {
                                    match format_info_for_process.try_lock() {
                                        Some(fi) => match fi.as_ref() {
                                            Some(f) => (f.0, f.1, f.2),
                                            None => return,
                                        },
                                        None => return,
                                    }
                                };
                                if w > 0 && h > 0 {
                                    let selected = should_process_pipewire_frame(
                                        visibility.window_list_open.load(Ordering::Acquire),
                                        visibility.selected_node_id.load(Ordering::Acquire),
                                        node_id,
                                    );
                                    let has_preview_snapshot = preview_snapshot_for_process
                                        .try_lock()
                                        .map(|snapshot| snapshot.is_some())
                                        .unwrap_or(true);
                                    if !should_process_or_refresh_preview(
                                        selected,
                                        has_preview_snapshot,
                                        snapshot_refresh_due,
                                    ) {
                                        return;
                                    }
                                    // Compact PipeWire's per-buffer offset/stride so the raw
                                    // upload and RGBA conversion paths both see packed rows.
                                    let Some((frame_width, frame_height, bytes)) =
                                        copy_tightly_packed_frame(
                                            samples,
                                            PipewireChunkInfo {
                                                offset,
                                                size,
                                                stride,
                                            },
                                            PipewireVideoInfo {
                                                width: w,
                                                height: h,
                                                format: fmt,
                                                crop,
                                            },
                                        )
                                    else {
                                        return;
                                    };
                                    let selected = should_process_pipewire_frame(
                                        visibility.window_list_open.load(Ordering::Acquire),
                                        visibility.selected_node_id.load(Ordering::Acquire),
                                        node_id,
                                    );
                                    if !selected {
                                        let Some(snapshot) = make_preview_snapshot(
                                            frame_width,
                                            frame_height,
                                            fmt,
                                            &bytes,
                                        ) else {
                                            return;
                                        };
                                        let Some(mut retained) =
                                            preview_snapshot_for_process.try_lock()
                                        else {
                                            return;
                                        };
                                        let preview_width = snapshot.0;
                                        let preview_height = snapshot.1;
                                        let generation = publish_preview_snapshot(
                                            &mut retained,
                                            snapshot,
                                            frame_width,
                                            frame_height,
                                            &captured_dimensions_for_process,
                                            &generation_for_process,
                                        );
                                        last_preview_snapshot_update = Some(Instant::now());
                                        drop(retained);
                                        if let Some(mut cache) =
                                            cached_rgba_for_process.try_lock()
                                        {
                                            *cache = None;
                                        }
                                        crate::diagnostics::pipewire_debug(format_args!(
                                            "updated inactive preview stream_index={} node_id={} title={:?} generation={} source_dimensions={}x{} preview_dimensions={}x{}",
                                            stream_idx_for_log,
                                            node_id,
                                            title_for_process,
                                            generation,
                                            frame_width,
                                            frame_height,
                                            preview_width,
                                            preview_height
                                        ));
                                        if let Some(mut frame) = frame_data_for_process.try_lock() {
                                            frame.take();
                                        }
                                        return;
                                    }
                                    let packed_byte_len = bytes.len();
                                    // P2 FIX: Write the frame AND increment the generation under the
                                    // same lock. Previously, the generation was incremented after the
                                    // lock released, so a reader could see new pixels with the old
                                    // generation value, causing stale frame detection to fail.
                                    // The generation is stored in a local variable inside the lock,
                                    // then the reader-side check compares pre-read and post-read
                                    // values for consistency.
                                    let new_gen = {
                                        let _publish_cpu_scope =
                                            crate::services::cpu_profiler::scope(
                                                crate::services::cpu_profiler::Phase::PipewireFramePublish,
                                            );
                                        // If we can't get the frame lock, skip this frame
                                        let result =
                                            frame_data_for_process.try_lock().map(|mut guard| {
                                                if !should_process_pipewire_frame(
                                                    visibility
                                                        .window_list_open
                                                        .load(Ordering::Acquire),
                                                    visibility
                                                        .selected_node_id
                                                        .load(Ordering::Acquire),
                                                    node_id,
                                                ) {
                                                    return None;
                                                }
                                                guard.replace((
                                                    frame_width,
                                                    frame_height,
                                                    fmt,
                                                    bytes,
                                                ));
                                                // Increment generation while holding the frame lock
                                                // so the reader always sees a consistent snapshot:
                                                // new pixels paired with a new generation value.
                                                let gen = generation_for_process
                                                    .fetch_add(1, std::sync::atomic::Ordering::Release)
                                                    + 1;
                                                Some(gen)
                                            });
                                        // Return the new generation if successful, None otherwise
                                        result.flatten()
                                    };
                                    // FIX (v1.5.5): Invalidate the cached RGBA when a new raw
                                    // frame arrives. The raw frame and cached RGBA both exist
                                    // simultaneously (~16MB for 1080p). By clearing the cache,
                                    // the next get_active_frame() call will rebuild it from
                                    // the new raw frame. This avoids holding both copies at once.
                                    if new_gen.is_some() {
                                        captured_dimensions_for_process.store(
                                            (u64::from(frame_width) << 32)
                                                | u64::from(frame_height),
                                            Ordering::Release,
                                        );
                                        if let Some(mut cache) = cached_rgba_for_process.try_lock() {
                                            *cache = None;
                                        }
                                        if visibility.window_list_open.load(Ordering::Acquire) {
                                            if let Some(notifier) =
                                                frame_ready_notifier_for_process.as_ref()
                                            {
                                                notifier.notify();
                                            }
                                        }
                                    }
                                    frames_in_fps_window += 1;
                                    let elapsed = fps_window_start.elapsed();
                                    if elapsed >= std::time::Duration::from_secs(2) {
                                        let fps =
                                            frames_in_fps_window as f64 / elapsed.as_secs_f64();
                                        tracing::debug!(
                                            target: "dock::services::pipewire_capture",
                                            stream_index = stream_idx_for_log,
                                            title = %title_for_process,
                                            fps,
                                            "PipeWire stream frame rate"
                                        );
                                        crate::diagnostics::pipewire_debug(format_args!(
                                            "captured frame stream_index={} node_id={} title={:?} fps={fps:.2} published={} generation={new_gen:?} source_dimensions={}x{} format={fmt:?} chunk_offset={} chunk_size={} chunk_stride={} crop={crop:?} packed_dimensions={}x{} packed_bytes={packed_byte_len}",
                                            stream_idx_for_log,
                                            node_id,
                                            title_for_process,
                                            new_gen.is_some(),
                                            w,
                                            h,
                                            offset,
                                            size,
                                            stride,
                                            frame_width,
                                            frame_height
                                        ));
                                        frames_in_fps_window = 0;
                                        fps_window_start = Instant::now();
                                    }
                                }
                            }
                        }
                    }
                }
            })
            .register()
            .unwrap();

        // Build format parameter bytes, preferring the size reported for this
        // portal stream while allowing PipeWire to negotiate another supported size.
        let (preferred_width, preferred_height) = preferred_capture_size(preferred_size);
        let obj = pw::spa::pod::object!(
            pw::spa::utils::SpaTypes::ObjectParamFormat,
            pw::spa::param::ParamType::EnumFormat,
            pw::spa::pod::property!(
                pw::spa::param::format::FormatProperties::MediaType,
                Id,
                pw::spa::param::format::MediaType::Video
            ),
            pw::spa::pod::property!(
                pw::spa::param::format::FormatProperties::MediaSubtype,
                Id,
                pw::spa::param::format::MediaSubtype::Raw
            ),
            pw::spa::pod::property!(
                pw::spa::param::format::FormatProperties::VideoFormat,
                Choice,
                Enum,
                Id,
                pw::spa::param::video::VideoFormat::BGRx,
                pw::spa::param::video::VideoFormat::BGRA,
                pw::spa::param::video::VideoFormat::RGBA,
                pw::spa::param::video::VideoFormat::RGB,
            ),
            pw::spa::pod::property!(
                pw::spa::param::format::FormatProperties::VideoSize,
                Choice,
                Range,
                Rectangle,
                pw::spa::utils::Rectangle {
                    width: preferred_width,
                    height: preferred_height
                },
                pw::spa::utils::Rectangle {
                    width: 1,
                    height: 1
                },
                pw::spa::utils::Rectangle {
                    width: 7680,
                    height: 4320
                }
            ),
            pw::spa::pod::property!(
                pw::spa::param::format::FormatProperties::VideoFramerate,
                Choice,
                Range,
                Fraction,
                pw::spa::utils::Fraction { num: 75, denom: 1 },
                pw::spa::utils::Fraction { num: 0, denom: 1 },
                pw::spa::utils::Fraction { num: 75, denom: 1 }
            ),
        );
        let values: Vec<u8> = pw::spa::pod::serialize::PodSerializer::serialize(
            std::io::Cursor::new(Vec::new()),
            &pw::spa::pod::Value::Object(obj),
        )
        .unwrap()
        .0
        .into_inner();

        let mut stream_params = vec![Pod::from_bytes(&values).unwrap()];
        if stream
            .connect(
                pw::spa::utils::Direction::Input,
                Some(node_id),
                pw::stream::StreamFlags::AUTOCONNECT
                    | pw::stream::StreamFlags::MAP_BUFFERS
                    | pw::stream::StreamFlags::RT_PROCESS,
                &mut stream_params,
            )
            .is_err()
        {
            return;
        }

        // Run the main loop persistently.
        // 13ms timeout supports up to ~75 FPS (1000/75 ≈ 13.3ms per frame).
        // Check the shutdown flag each iteration so the thread can exit cleanly
        // when the window closes and the monitor signals shutdown.
        loop {
            // Check shutdown flag before blocking on iterate()
            if shutdown_flag.load(Ordering::Acquire) {
                tracing::debug!(
                    target: "dock::services::pipewire_capture",
                    stream_index = stream_idx_for_log,
                    title = %title_for_log,
                    "PipeWire stream shutting down"
                );
                break;
            }
            let timeout = pw::loop_::Timeout::Finite(std::time::Duration::from_millis(13));
            loop_.iterate(timeout);
        }
    })
}

/// Start a background monitor task that incrementally manages PipeWire streams.
///
/// Reacts to `probe_signal` notifications (fired on `WindowEvent::Created` or a
/// terminal PipeWire stream state) instead of relying only on periodic checks.
///
/// Each monitor cycle has two phases:
///
/// **Phase 1 — Remove stale streams**: Compares current stream titles against
/// the portal's window list and removes streams whose workers have exited.
/// Uses count-based matching to handle duplicate titles (e.g., two "New tab" windows).
///
/// **Phase 2 — Add new streams**: For windows that don't have a stream yet,
/// captures them via `capture_windows_range` and binds them to Wayland IDs.
///
/// On startup, a 1-second timeout ensures the monitor runs at least once
/// even if no `WindowEvent::Created` fires (all windows already exist).
///
/// Must be called from within a tokio runtime context.
pub async fn start_monitor_inner(
    service: &PipewireCaptureService,
    connection: zbus::Connection,
    desktop: Proxy<'static>,
    max_windows: usize,
) {
    let service_state = service.capture_state.clone();
    let service_frames = service.stream_frames.clone();
    let probe_signal = service.probe_signal.clone();
    // Clone visibility state for streams spawned by monitor updates.
    let service_window_list_open = service.window_list_open.clone();
    let service_selected_node_id = service.selected_stream_node_id.clone();
    let service_frame_ready_notifier = service.frame_ready_notifier.clone();
    let shutdown_notify = Arc::clone(&service.shutdown_notify);
    let initial_count = service
        .capture_state
        .try_lock_for(std::time::Duration::from_millis(
            PipewireCaptureService::LOCK_TIMEOUT_MS,
        ))
        .map(|s| s.count)
        .unwrap_or(0);

    let mut _last_count = initial_count;
    let mut first_iter = true;
    let mut health_check_interval = tokio::time::interval(PIPEWIRE_HEALTH_CHECK_INTERVAL);
    health_check_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    'monitor: loop {
        if service.shutdown_requested.load(Ordering::Acquire) {
            break;
        }
        // Check if there are unbound windows to decide the monitor interval.
        // When unbound windows exist (e.g., pcmanfm, featherpad on labwc), use a
        // shorter interval (3s) to retry capture more frequently. When all windows
        // are bound, use a longer interval (10s) to reduce CPU usage.
        let has_unbound_windows = {
            // Use if let instead of let...else to avoid divergence requirement.
            // If locks are contended, default to true (shorter interval) to be safe.
            if let Some(window_ids_map) =
                service
                    .window_ids
                    .try_lock_for(std::time::Duration::from_millis(
                        PipewireCaptureService::LOCK_TIMEOUT_MS,
                    ))
            {
                if let Some(bindings) =
                    service
                        .bindings
                        .try_lock_for(std::time::Duration::from_millis(
                            PipewireCaptureService::LOCK_TIMEOUT_MS,
                        ))
                {
                    let bound_ids: HashSet<u32> = bindings.keys().copied().collect();
                    drop(bindings);
                    window_ids_map
                        .values()
                        .flatten()
                        .any(|id| !bound_ids.contains(id))
                } else {
                    // Bindings lock contended — assume unbound to use shorter interval
                    true
                }
            } else {
                // Window IDs lock contended — assume unbound to use shorter interval
                true
            }
        };

        // Wait for a probe signal (fired on WindowEvent::Created) OR a periodic
        // timeout. The periodic timeout ensures the monitor re-checks for unbound
        // windows even when no new window events fire. This is critical because
        // xdg-desktop-portal-wlr on labwc has inconsistent toplevel capture — a
        // window like FeatherPad may be missing from one portal session but appear
        // in the next. Without periodic re-checks, such windows never get streams.
        {
            let notified = probe_signal.notified();
            tokio::pin!(notified);
            // First iteration uses 1-second timeout to handle pre-existing windows.
            // When unbound windows exist, use 3-second interval for faster retries.
            // Otherwise, use 10-second interval to reduce CPU usage.
            let periodic_delay = tokio::time::sleep(if first_iter {
                std::time::Duration::from_secs(1)
            } else if has_unbound_windows {
                std::time::Duration::from_secs(3)
            } else {
                std::time::Duration::from_secs(10)
            });
            tokio::pin!(periodic_delay);
            first_iter = false;
            loop {
                tokio::select! {
                    _ = &mut notified => break,
                    _ = &mut periodic_delay => break,
                    _ = shutdown_notify.notified() => break 'monitor,
                    _ = health_check_interval.tick() => {
                        if request_stalled_selected_stream_shutdown(
                            &service_frames,
                            &service_window_list_open,
                            &service_selected_node_id,
                        ) {
                            break;
                        }
                    },
                }
            }
        }

        // First, trigger a full portal session (SelectSources + Start) to refresh the chooser file
        // with all current window titles. The chooser script only runs during Start, so we must
        // complete the full cycle. We discard the resulting stream FD and node ID.
        // If the portal session fails or times out, we still try to read the existing chooser file below.
        // A timeout wraps the entire portal phase to prevent the monitor from freezing indefinitely
        // when certain windows (e.g., pcmanfm-qt) cause the wlr portal to stall.
        {
            let _ = std::fs::write("/tmp/chooser-index.txt", "0");
            let mut probe_session = None;
            let portal_phase_result =
                tokio::time::timeout(std::time::Duration::from_secs(15), async {
                    let session = match create_session(&connection, &desktop).await {
                        Ok(s) => s,
                        Err(_) => return false,
                    };
                    probe_session = Some(session.clone());
                    let portal_restore_token =
                        {
                            let Some(token) = service.restore_token.try_lock_for(
                                std::time::Duration::from_millis(
                                    PipewireCaptureService::LOCK_TIMEOUT_MS,
                                ),
                            ) else {
                                return false;
                            };
                            token.clone()
                        };
                    if select_sources(
                        &connection,
                        &desktop,
                        &session,
                        portal_restore_token.as_deref(),
                    )
                    .await
                    .is_err()
                    {
                        return false;
                    }
                    start_capture(&connection, &desktop, &session).await.is_ok()
                })
                .await;
            if portal_probe_succeeded(&portal_phase_result) {
                service.health.mark_running();
            }
            if let Some(session) = probe_session {
                close_portal_session(&connection, &session).await;
            }
            // If the timeout fired, the chooser file may be stale, but the monitor
            // continues instead of freezing. Any created session is closed above.
        }

        // Small async delay to let the chooser script finish writing the file
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;

        // Read all window titles from the chooser file to detect new windows.
        // The chooser file is updated by chooser-all.sh on every portal call.
        // If the portal session failed, the file may be stale, but it's better than nothing.
        let chooser_titles: Vec<String> =
            if let Ok(content) = std::fs::read_to_string("/tmp/chooser-windows.txt") {
                content
                    .lines()
                    .filter(|l| !l.is_empty())
                    .map(|l| l.trim().to_string())
                    .collect()
            } else {
                continue;
            };

        // Truncated titles for debug logging only — use char indices, not byte indices,
        // to avoid panics on multi-byte Unicode characters (e.g., apostrophes, emojis).
        let _chooser_titles_truncated: Vec<String> = chooser_titles
            .iter()
            .map(|t| {
                if t.chars().count() > 20 {
                    format!("{}...", t.chars().take(17).collect::<String>())
                } else {
                    t.clone()
                }
            })
            .collect();

        let new_count = chooser_titles.len();

        if new_count == 0 {
            continue;
        }

        // --- Phase 0: Update stream titles in-place ---
        // When a window changes its title (e.g., pcmanfm-qt navigating folders),
        // the stream is still valid — only the title string changed. Update titles
        // before Phase 1 so the count-based matching sees the current titles.
        // This prevents valid streams from being removed just because their title changed.
        //
        // Minimize lock hold time: extract only what we need, then release locks.
        {
            // Quick snapshot of stream titles and count
            let (stream_count, stream_titles): (usize, Vec<String>) = if let Some(frames) =
                service_frames.try_lock_for(std::time::Duration::from_millis(
                    PipewireCaptureService::LOCK_TIMEOUT_MS,
                )) {
                let titles: Vec<String> = frames.iter().map(|s| s.title.clone()).collect();
                (frames.len(), titles)
            } else {
                (0, Vec::new())
            };

            if stream_count == chooser_titles.len() && stream_count > 0 {
                // Same count — likely just title changes.
                let mut portal_counts: std::collections::HashMap<String, usize> =
                    std::collections::HashMap::new();
                for ct in &chooser_titles {
                    let clean = PipewireCaptureService::strip_portal_hash(ct);
                    *portal_counts.entry(clean).or_insert(0) += 1;
                }

                let mut stream_title_counts: std::collections::HashMap<String, usize> =
                    std::collections::HashMap::new();
                for t in &stream_titles {
                    let clean = PipewireCaptureService::strip_portal_hash(t);
                    *stream_title_counts.entry(clean).or_insert(0) += 1;
                }

                let counts_match = {
                    let pk: std::collections::HashSet<_> = portal_counts.iter().collect();
                    let sk: std::collections::HashSet<_> = stream_title_counts.iter().collect();
                    pk == sk
                };

                if counts_match {
                    if let Some(mut state) = service_state.try_lock_for(
                        std::time::Duration::from_millis(PipewireCaptureService::LOCK_TIMEOUT_MS),
                    ) {
                        state.titles = chooser_titles.clone();
                        state.count = stream_count;
                    }
                }
            }
        }

        // --- Phase 1: Remove stale streams ---
        // A stream is stale if its bound window_id is no longer in the window_ids map
        // (window closed) OR if there are more streams with a title than portal windows
        // with that title (extra stream from a closed window with the same title).
        // Streams with valid window_id bindings are preserved even if their title changed.

        // Save the active row's window_id and stream count BEFORE retain() removes streams.
        // After removal, we'll remap active_row to the new index of this window.
        //
        // Minimize lock hold time: extract data quickly, release locks, then compute.
        let (active_window_id_before_removal, stream_count_before) = if let Some(frames) =
            service_frames.try_lock_for(std::time::Duration::from_millis(
                PipewireCaptureService::LOCK_TIMEOUT_MS,
            )) {
            let row = service
                .active_row
                .try_lock_for(std::time::Duration::from_millis(
                    PipewireCaptureService::LOCK_TIMEOUT_MS,
                ))
                .map(|g| *g)
                .unwrap_or(0);
            let wid = frames.get(row).and_then(|s| {
                s.window_id
                    .try_lock_for(std::time::Duration::from_millis(
                        PipewireCaptureService::LOCK_TIMEOUT_MS,
                    ))
                    .and_then(|g| *g)
            });
            (wid, frames.len())
        } else {
            (None, 0)
        };

        // Collect valid window IDs outside of stream_frames lock.
        // If we can't get the lock, skip this entire monitor cycle rather than
        // proceeding with an empty valid_window_ids set, which would cause ALL
        // streams to be marked as stale and removed.
        let valid_window_ids: HashSet<u32> =
            match service
                .window_ids
                .try_lock_for(std::time::Duration::from_millis(
                    PipewireCaptureService::LOCK_TIMEOUT_MS,
                )) {
                Some(m) => m.values().flatten().copied().collect(),
                None => {
                    // Can't determine valid window IDs — skip this cycle entirely.
                    // Proceeding with an empty set would remove all streams.
                    continue;
                }
            };

        // Count how many times each portal title appears (hash-stripped)
        let mut portal_counts: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for ct in &chooser_titles {
            let clean = PipewireCaptureService::strip_portal_hash(ct);
            *portal_counts.entry(clean).or_insert(0) += 1;
        }

        // Phase 1: Remove stale streams
        // First, collect which indices to remove, then remove them in one pass.
        let indices_to_remove: Vec<usize> = if let Some(frames) = service_frames.try_lock_for(
            std::time::Duration::from_millis(PipewireCaptureService::LOCK_TIMEOUT_MS),
        ) {
            let mut to_remove = Vec::new();
            let mut failed_workers = HashSet::new();

            // First pass: remove streams whose worker exited or whose window_id
            // is no longer valid. Phase 2 will recapture failed workers if the
            // portal still lists their window.
            let mut bound_kept: std::collections::HashSet<usize> = std::collections::HashSet::new();
            for (i, stream) in frames.iter().enumerate() {
                if stream.shutdown.load(Ordering::Acquire) || stream_worker_finished(stream) {
                    failed_workers.insert(i);
                    to_remove.push(i);
                    continue;
                }

                let wid = stream
                    .window_id
                    .try_lock_for(std::time::Duration::from_millis(
                        PipewireCaptureService::LOCK_TIMEOUT_MS,
                    ))
                    .and_then(|g| *g);
                if let Some(wid_val) = wid {
                    if valid_window_ids.contains(&wid_val) {
                        bound_kept.insert(i);
                    } else {
                        to_remove.push(i);
                    }
                }
            }

            // Second pass: for unbound streams, use title count matching.
            // An unbound stream is one whose window_id is either None or was not
            // validated in the first pass. For these streams, check if the portal
            // still lists a window with the same title. If the title appears in the
            // chooser file, keep up to that many streams. If the title does NOT appear
            // in the chooser file, the stream is stale — remove it.
            //
            // Previously, streams with unknown titles were kept unconditionally to
            // avoid removing newly opened windows. But the window_ids map is now
            // updated immediately on window events (before the monitor runs), so
            // Phase 1b can bind new streams correctly. Keeping stale streams only
            // wastes resources and causes incorrect frame display.
            let mut kept_counts: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            for (i, stream) in frames.iter().enumerate() {
                if failed_workers.contains(&i) || bound_kept.contains(&i) {
                    continue;
                }
                let clean_title = PipewireCaptureService::strip_portal_hash(&stream.title);
                let max_keep = *portal_counts.get(&clean_title).unwrap_or(&0);
                // If the title is not in the chooser file at all, this stream is stale.
                // The window it captured has closed and no new window has that title.
                if max_keep == 0 {
                    to_remove.push(i);
                    continue;
                }
                let current_kept = *kept_counts.get(&clean_title).unwrap_or(&0);
                if current_kept < max_keep {
                    *kept_counts.entry(clean_title).or_insert(0) += 1;
                } else {
                    to_remove.push(i);
                }
            }
            to_remove.sort_unstable();
            to_remove.dedup();
            to_remove
        } else {
            Vec::new()
        };

        // Apply removals: shut down each stream's thread before removing it
        let removed = indices_to_remove.len();
        if removed > 0 {
            // First, signal shutdown on all threads to be removed. We collect
            // the stream data references before acquiring the write lock so we
            // can shut down threads without holding the stream_frames lock.
            let streams_to_shutdown: Vec<Arc<StreamFrameData>> = service_frames
                .try_lock_for(std::time::Duration::from_millis(
                    PipewireCaptureService::LOCK_TIMEOUT_MS,
                ))
                .map(|frames| {
                    indices_to_remove
                        .iter()
                        .filter_map(|idx| frames.get(*idx).cloned())
                        .collect()
                })
                .unwrap_or_default();

            // Signal shutdown and join each thread outside the lock.
            for stream in &streams_to_shutdown {
                service.shutdown_stream(stream);
            }
            service.join_shutdown_streams().await;

            // Remove the stream entries and find sessions with no retained streams.
            let sessions_to_close = if let Some(mut frames) = service_frames.try_lock_for(
                std::time::Duration::from_millis(PipewireCaptureService::LOCK_TIMEOUT_MS),
            ) {
                let removed_sessions = indices_to_remove
                    .iter()
                    .filter_map(|idx| frames.get(*idx))
                    .map(|stream| stream.portal_session.clone())
                    .collect::<Vec<_>>();
                // Remove in reverse order to preserve indices
                for idx in indices_to_remove.iter().rev() {
                    if *idx < frames.len() {
                        frames.remove(*idx);
                    }
                }
                let active_sessions = frames
                    .iter()
                    .map(|stream| stream.portal_session.clone())
                    .collect::<Vec<_>>();
                portal_sessions_to_close(removed_sessions, active_sessions)
            } else {
                Vec::new()
            };
            for session in sessions_to_close {
                close_portal_session(&connection, &session).await;
            }
        }

        // Clear stale window_ids on ALL retained streams so Phase 1b can rebind them.
        // When a window closes and reopens, it gets a new protocol_id. The stream
        // still holds the old ID — clearing it lets Phase 1b assign the new ID.
        // This runs regardless of whether streams were removed, because a stream
        // with a stale window_id might survive Phase 1 (title matches the chooser).
        {
            let Some(frames) = service_frames.try_lock_for(std::time::Duration::from_millis(
                PipewireCaptureService::LOCK_TIMEOUT_MS,
            )) else {
                continue;
            };
            for stream in frames.iter() {
                let wid = stream
                    .window_id
                    .try_lock_for(std::time::Duration::from_millis(
                        PipewireCaptureService::LOCK_TIMEOUT_MS,
                    ))
                    .and_then(|g| *g);
                if let Some(wid_val) = wid {
                    if !valid_window_ids.contains(&wid_val) {
                        if let Some(mut window_id_lock) =
                            stream
                                .window_id
                                .try_lock_for(std::time::Duration::from_millis(
                                    PipewireCaptureService::LOCK_TIMEOUT_MS,
                                ))
                        {
                            *window_id_lock = None;
                        }
                    }
                }
            }
        }

        // Rebuild bindings from retained streams (always, not just after removals)
        {
            let Some(mut bindings) =
                service
                    .bindings
                    .try_lock_for(std::time::Duration::from_millis(
                        PipewireCaptureService::LOCK_TIMEOUT_MS,
                    ))
            else {
                continue;
            };
            let Some(frames) = service_frames.try_lock_for(std::time::Duration::from_millis(
                PipewireCaptureService::LOCK_TIMEOUT_MS,
            )) else {
                continue;
            };
            bindings.clear();
            for (i, stream) in frames.iter().enumerate() {
                let sid = stream
                    .window_id
                    .try_lock_for(std::time::Duration::from_millis(
                        PipewireCaptureService::LOCK_TIMEOUT_MS,
                    ))
                    .and_then(|g| *g);
                if let Some(sid_val) = sid {
                    bindings.insert(sid_val, i);
                }
            }
        }

        // Phase 1b: For retained streams without a window_id, try to bind them now.
        {
            let Some(window_ids_map) =
                service
                    .window_ids
                    .try_lock_for(std::time::Duration::from_millis(
                        PipewireCaptureService::LOCK_TIMEOUT_MS,
                    ))
            else {
                continue;
            };
            let Some(bindings) = service
                .bindings
                .try_lock_for(std::time::Duration::from_millis(
                    PipewireCaptureService::LOCK_TIMEOUT_MS,
                ))
            else {
                continue;
            };
            let _bound_window_ids: HashSet<u32> = bindings.keys().copied().collect();
            drop(bindings);

            // Collect unbound streams info
            let unbound_streams: Vec<(usize, String)> = service_frames
                .try_lock_for(std::time::Duration::from_millis(
                    PipewireCaptureService::LOCK_TIMEOUT_MS,
                ))
                .map(|frames| {
                    frames
                        .iter()
                        .enumerate()
                        .filter_map(|(i, stream)| {
                            let current_id = stream
                                .window_id
                                .try_lock_for(std::time::Duration::from_millis(
                                    PipewireCaptureService::LOCK_TIMEOUT_MS,
                                ))
                                .map(|g| *g);
                            if current_id.flatten().is_none() {
                                Some((i, stream.title.clone()))
                            } else {
                                None
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            drop(window_ids_map);

            // Assign window IDs to unbound streams using fuzzy title matching.
            // For same-title windows, use the chooser file order to determine which
            // window gets which stream, matching the portal's stream index order.
            for (i, title) in &unbound_streams {
                let clean_title = PipewireCaptureService::strip_portal_hash(title);
                let normalized = PipewireCaptureService::normalize_title(&clean_title);
                let Some(window_ids_map) =
                    service
                        .window_ids
                        .try_lock_for(std::time::Duration::from_millis(
                            PipewireCaptureService::LOCK_TIMEOUT_MS,
                        ))
                else {
                    continue;
                };
                let Some(bindings) =
                    service
                        .bindings
                        .try_lock_for(std::time::Duration::from_millis(
                            PipewireCaptureService::LOCK_TIMEOUT_MS,
                        ))
                else {
                    continue;
                };
                let bound_window_ids: HashSet<u32> = bindings.keys().copied().collect();
                drop(bindings);

                // Try fuzzy matching against window_ids map keys.
                // First try exact match, then startswith, then partial match.
                let matched_ids: Option<Vec<u32>> = {
                    // Exact match
                    if let Some(ids) = window_ids_map.get(&clean_title) {
                        Some(ids.clone())
                    } else if let Some(ids) = window_ids_map.get(&normalized) {
                        Some(ids.clone())
                    } else {
                        // Fuzzy: try startswith against each key
                        let mut found = None;
                        for (map_key, ids) in window_ids_map.iter() {
                            let map_clean = PipewireCaptureService::strip_portal_hash(map_key);
                            let map_norm = PipewireCaptureService::normalize_title(&map_clean);
                            let map_lower = map_norm.to_lowercase();
                            let title_lower = normalized.to_lowercase();
                            if map_lower == title_lower
                                || map_lower.starts_with(&title_lower)
                                || title_lower.starts_with(&map_lower)
                            {
                                found = Some(ids.clone());
                                break;
                            }
                        }
                        found
                    }
                };

                if let Some(ids) = matched_ids {
                    let id_to_use = if ids.len() <= 1 {
                        ids.iter()
                            .find(|id| !bound_window_ids.contains(id))
                            .copied()
                    } else {
                        // Multiple windows with the same title — use chooser file order.
                        // Count how many chooser entries with this title appear before
                        // this stream index, then pick the corresponding unbound ID.
                        let mut same_title_count_before = 0;
                        for ci in 0..*i {
                            if let Some(chooser_title) = chooser_titles.get(ci) {
                                let chooser_clean =
                                    PipewireCaptureService::strip_portal_hash(chooser_title);
                                let chooser_norm =
                                    PipewireCaptureService::normalize_title(&chooser_clean);
                                if chooser_norm == normalized {
                                    same_title_count_before += 1;
                                }
                            }
                        }
                        ids.iter()
                            .filter(|id| !bound_window_ids.contains(id))
                            .nth(same_title_count_before)
                            .copied()
                    };
                    if let Some(id) = id_to_use {
                        let Some(frames) =
                            service_frames.try_lock_for(std::time::Duration::from_millis(
                                PipewireCaptureService::LOCK_TIMEOUT_MS,
                            ))
                        else {
                            continue;
                        };
                        if let Some(stream) = frames.get(*i) {
                            if let Some(mut wid_lock) =
                                stream
                                    .window_id
                                    .try_lock_for(std::time::Duration::from_millis(
                                        PipewireCaptureService::LOCK_TIMEOUT_MS,
                                    ))
                            {
                                *wid_lock = Some(id);
                            }
                            let t = stream.title.clone();
                            drop(frames);
                            service.bind_window_to_stream(id, *i, &t);
                        }
                    }
                } else {
                    // Title matching failed — leave the stream unbound.
                    // Binding to any unbound window caused cross-app frame mixing
                    // (e.g., Edge's stream bound to featherpad's window).
                    // The popup's draw-time title matching in window_list.rs handles
                    // unbound streams correctly by matching within the same app.
                }
                drop(window_ids_map);
            }
        }

        // Remap active_row after Phase 1 removal: if the previously active window
        // still has a stream, point active_row to its new index.
        let stream_count_after = service_frames
            .try_lock_for(std::time::Duration::from_millis(
                PipewireCaptureService::LOCK_TIMEOUT_MS,
            ))
            .map(|f| f.len())
            .unwrap_or(0);
        let streams_removed = stream_count_before > stream_count_after;

        if let Some(wid) = active_window_id_before_removal {
            if let Some(new_idx) = service.get_bound_stream(wid) {
                service.set_active_row(new_idx);
            }
            // If the active window's stream was removed, fall through to clamp below
        } else if streams_removed {
            // No window_id bound and streams were removed — the active_row may now
            // point to a different stream. Reset to 0 so the popup shows the first.
            service.set_active_row(0);
        }
        // Always clamp active_row to the valid range after removal
        {
            let Some(frames) = service_frames.try_lock_for(std::time::Duration::from_millis(
                PipewireCaptureService::LOCK_TIMEOUT_MS,
            )) else {
                continue;
            };
            if let Some(mut row) =
                service
                    .active_row
                    .try_lock_for(std::time::Duration::from_millis(
                        PipewireCaptureService::LOCK_TIMEOUT_MS,
                    ))
            {
                if frames.is_empty() {
                    *row = 0;
                } else if *row >= frames.len() {
                    *row = frames.len() - 1;
                }
            }
        }

        // Re-read existing titles after removal (collect before any .await)
        let existing_titles: Vec<String> = service_frames
            .try_lock_for(std::time::Duration::from_millis(
                PipewireCaptureService::LOCK_TIMEOUT_MS,
            ))
            .map(|frames| frames.iter().map(|f| f.title.clone()).collect())
            .unwrap_or_default();
        let current_stream_count = existing_titles.len();

        // --- Phase 2: Add new streams for windows that don't have one yet ---
        // Track which specific chooser positions already have streams, rather than
        // relying on total counts. This prevents selecting wrong portal indices when
        // multiple windows share the same title.
        let mut to_capture: Vec<usize> = Vec::new();
        {
            // Count existing streams per title (hash-stripped)
            let mut stream_title_counts: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            for t in &existing_titles {
                let clean = PipewireCaptureService::strip_portal_hash(t);
                *stream_title_counts.entry(clean).or_insert(0) += 1;
            }

            // For each title, track how many chooser positions are already covered
            // by existing streams. The first N chooser positions with a given title
            // are covered if there are N existing streams with that title.
            let mut covered_per_title: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();

            for (i, title) in chooser_titles.iter().enumerate() {
                let clean_title = PipewireCaptureService::strip_portal_hash(title);
                let streams_with_title = *stream_title_counts.get(&clean_title).unwrap_or(&0);
                let already_covered = *covered_per_title.get(&clean_title).unwrap_or(&0);

                // This chooser position is covered if we have more existing streams
                // than the number of same-title positions we've seen so far.
                // E.g., if there are 2 existing "dock" streams and this is the 1st
                // "dock" chooser position (already_covered=0), it's covered.
                // If this is the 3rd "dock" chooser position (already_covered=2),
                // it's NOT covered because we only have 2 streams.
                if already_covered < streams_with_title {
                    // This position is already covered by an existing stream
                    *covered_per_title.entry(clean_title).or_insert(0) += 1;
                } else {
                    // This position needs a new stream
                    if to_capture.len() >= max_windows - current_stream_count {
                        break;
                    }
                    to_capture.push(i);
                }
            }
        }

        // Capture each new window
        let mut added_count = 0;
        if to_capture.is_empty() {
            // Update titles in capture state even if nothing changed structurally
            {
                if let Some(mut state) = service_state.try_lock_for(
                    std::time::Duration::from_millis(PipewireCaptureService::LOCK_TIMEOUT_MS),
                ) {
                    state.titles = chooser_titles.clone();
                    state.count = current_stream_count;
                }
            }
            _last_count = current_stream_count;
            // Do NOT continue here — Phase 3 below must still run to retry
            // capture for windows that the portal may have missed (e.g., pcmanfm,
            // featherpad on labwc with partial toplevel capture support).
        } else {
            // Lock contention guard: if we can't acquire the restore_token,
            // skip Phase 2 capture this cycle. Phase 3 will still run below
            // to retry unbound windows. This prevents the monitor task from
            // dying on lock contention.
            let current_restore_token = service
                .restore_token
                .try_lock_for(std::time::Duration::from_millis(
                    PipewireCaptureService::LOCK_TIMEOUT_MS,
                ))
                .and_then(|g| g.clone());
            if let Some(current_restore_token) = current_restore_token {
                for portal_idx in to_capture.into_iter() {
                    let (new_streams, _new_token) = match capture_windows_range(
                        &connection,
                        &desktop,
                        portal_idx,
                        portal_idx + 1,
                        Some(current_restore_token.clone()),
                        Some(chooser_titles.len()),
                    )
                    .await
                    {
                        Ok(captured) => captured,
                        Err(_) => continue,
                    };
                    let mut unregistered_portal_sessions: HashSet<OwnedObjectPath> = new_streams
                        .iter()
                        .map(|(_, _, _, _, session)| session.clone())
                        .collect();
                    for (fd, node_id, captured_title, preferred_size, portal_session) in new_streams
                    {
                        // P1 FIX (atomic): Use fuzzy matching to find the window_id BEFORE
                        // constructing stream_data, so we can do index lookup + insertion
                        // under a single lock. If insertion fails, skip the stream entirely
                        // rather than binding or spawning a thread for a non-existent stream.
                        let window_id = {
                            let map =
                                service
                                    .window_ids
                                    .try_lock_for(std::time::Duration::from_millis(
                                        PipewireCaptureService::LOCK_TIMEOUT_MS,
                                    ));
                            let bindings =
                                service
                                    .bindings
                                    .try_lock_for(std::time::Duration::from_millis(
                                        PipewireCaptureService::LOCK_TIMEOUT_MS,
                                    ));

                            match (map, bindings) {
                                (Some(map), Some(bindings)) => {
                                    let bound_ids: std::collections::HashSet<u32> =
                                        bindings.keys().copied().collect();
                                    drop(bindings);

                                    let clean_title =
                                        PipewireCaptureService::strip_portal_hash(&captured_title);
                                    let normalized =
                                        PipewireCaptureService::normalize_title(&clean_title);

                                    // Try exact match first
                                    let matched_ids: Option<Vec<u32>> = {
                                        if let Some(ids) = map.get(&clean_title) {
                                            Some(ids.clone())
                                        } else if let Some(ids) = map.get(&normalized) {
                                            Some(ids.clone())
                                        } else {
                                            // Fuzzy: try startswith against each key
                                            let mut found = None;
                                            for (map_key, ids) in map.iter() {
                                                let map_clean =
                                                    PipewireCaptureService::strip_portal_hash(
                                                        map_key,
                                                    );
                                                let map_norm =
                                                    PipewireCaptureService::normalize_title(
                                                        &map_clean,
                                                    );
                                                let map_lower = map_norm.to_lowercase();
                                                let title_lower = normalized.to_lowercase();
                                                if map_lower == title_lower
                                                    || map_lower.starts_with(&title_lower)
                                                    || title_lower.starts_with(&map_lower)
                                                {
                                                    found = Some(ids.clone());
                                                    break;
                                                }
                                            }
                                            found
                                        }
                                    };

                                    matched_ids.and_then(|ids| {
                                        if ids.len() <= 1 {
                                            ids.iter().find(|id| !bound_ids.contains(id)).copied()
                                        } else {
                                            // P2 FIX: Count how many same-title IDs are already bound,
                                            // then pick the Nth unbound ID where N is the count of
                                            // unbound same-title windows seen so far in the chooser.
                                            // This avoids the distortion where already-bound windows
                                            // shift the ordinal index for unbound windows.
                                            let clean_title_for_count = clean_title;
                                            let bound_same_title = ids
                                                .iter()
                                                .filter(|id| bound_ids.contains(id))
                                                .count();
                                            // Count unbound same-title windows in the chooser before this one
                                            let mut unbound_same_before = 0;
                                            for ci in 0..portal_idx {
                                                if let Some(chooser_title) = chooser_titles.get(ci)
                                                {
                                                    let chooser_clean =
                                                        PipewireCaptureService::strip_portal_hash(
                                                            chooser_title,
                                                        );
                                                    if chooser_clean == clean_title_for_count {
                                                        unbound_same_before += 1;
                                                    }
                                                }
                                            }
                                            // The effective index among unbound IDs is:
                                            // unbound_same_before - bound_same_title (clamped to 0)
                                            let effective_idx = (unbound_same_before
                                                - bound_same_title as i32)
                                                .max(0)
                                                as usize;
                                            ids.iter()
                                                .filter(|id| !bound_ids.contains(id))
                                                .nth(effective_idx)
                                                .copied()
                                        }
                                    })
                                }
                                _ => None,
                            }
                        };

                        let (quit_tx, quit_rx) = std::sync::mpsc::channel();
                        let stream_data = Arc::new(StreamFrameData {
                            frame_activity: Arc::new(PipewireStreamActivity::new()),
                            frame: Arc::new(Mutex::new(None)),
                            preview_snapshot: Arc::new(Mutex::new(None)),
                            last_captured_dimensions: Arc::new(std::sync::atomic::AtomicU64::new(
                                0,
                            )),
                            generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                            cached_rgba: Arc::new(parking_lot::Mutex::new(None)),
                            format_info: Arc::new(Mutex::new(None)),
                            ready: Arc::new(AtomicBool::new(false)),
                            title: captured_title.clone(),
                            window_id: Arc::new(Mutex::new(window_id)),
                            app_id: None,
                            shutdown: Arc::new(AtomicBool::new(false)),
                            thread_handle: Arc::new(Mutex::new(None)),
                            mainloop_quit: Arc::new(Mutex::new(Some(quit_tx))),
                            node_id,
                            portal_session: portal_session.clone(),
                        });

                        // P1 FIX (atomic): Calculate index and insert under a single lock.
                        // If the lock fails, skip this stream entirely — don't bind or spawn.
                        let stream_idx = {
                            let Some(mut frames) =
                                service_frames.try_lock_for(std::time::Duration::from_millis(
                                    PipewireCaptureService::LOCK_TIMEOUT_MS,
                                ))
                            else {
                                // Can't acquire lock — skip this stream to avoid
                                // binding or spawning a thread for an unregistered stream.
                                drop(quit_rx);
                                continue;
                            };
                            let idx = frames.len();
                            frames.push(stream_data.clone());
                            idx
                        };
                        unregistered_portal_sessions.remove(&portal_session);

                        // Bind the new stream to the window in the persistent registry
                        if let Some(wid) = window_id {
                            service.bind_window_to_stream(wid, stream_idx, &captured_title);
                        }

                        // FIX (v1.5.5): Pass visibility info for streams spawned by the monitor.
                        let vis = StreamVisibility {
                            window_list_open: service_window_list_open.clone(),
                            selected_node_id: service_selected_node_id.clone(),
                            probe_signal: probe_signal.clone(),
                        };
                        let handle = spawn_stream_thread(
                            fd,
                            node_id,
                            stream_idx,
                            stream_data.clone(),
                            vis,
                            service_frame_ready_notifier.clone(),
                            preferred_size,
                        );
                        if let Some(mut th) = stream_data.thread_handle.try_lock_for(
                            std::time::Duration::from_millis(
                                PipewireCaptureService::LOCK_TIMEOUT_MS,
                            ),
                        ) {
                            *th = Some(handle);
                        }
                        drop(quit_rx); // Receiver not needed outside the thread
                        added_count += 1;
                    }
                    for session in unregistered_portal_sessions {
                        close_portal_session(&connection, &session).await;
                    }
                }
            }

            // Update capture state
            {
                if let Some(mut state) = service_state.try_lock_for(
                    std::time::Duration::from_millis(PipewireCaptureService::LOCK_TIMEOUT_MS),
                ) {
                    state.count = current_stream_count + added_count;
                    state.titles = chooser_titles.clone();
                }
            }
            _last_count = current_stream_count + added_count;
        }

        // --- Phase 3: Retry capture for windows without streams ---
        // The xdg-desktop-portal-wlr on labwc has partial toplevel capture support,
        // meaning some windows (e.g., pcmanfm-qt, featherpad) may not appear in the
        // portal's window list on the first session. However, the portal's list is
        // inconsistent between sessions — a window missing in one session may appear
        // in the next. Retry the portal session for windows tracked by foreign_toplevel
        // that still have no PipeWire stream.
        {
            // Find windows tracked by foreign_toplevel that have no stream binding
            let mut unbound_window_ids: Vec<u32> = service
                .window_ids
                .try_lock_for(std::time::Duration::from_millis(
                    PipewireCaptureService::LOCK_TIMEOUT_MS,
                ))
                .and_then(|window_ids_map| {
                    service
                        .bindings
                        .try_lock_for(std::time::Duration::from_millis(
                            PipewireCaptureService::LOCK_TIMEOUT_MS,
                        ))
                        .map(|bindings| {
                            let bound_ids: HashSet<u32> = bindings.keys().copied().collect();
                            window_ids_map
                                .values()
                                .flatten()
                                .filter(|id| !bound_ids.contains(id))
                                .copied()
                                .collect()
                        })
                })
                .unwrap_or_default();

            if unbound_window_ids.is_empty() {
                // No unbound windows — nothing to retry
            } else {
                tracing::debug!(
                    unbound_windows = unbound_window_ids.len(),
                    "PipeWire capture retry needed for unbound windows"
                );

                // Retry the portal session up to 5 times to try to capture missing windows.
                // labwc's toplevel capture is inconsistent — a window may appear in one
                // portal session but not the next. More retries increase the chance of
                // catching the window when it's listed.
                for retry in 0..5 {
                    if unbound_window_ids.is_empty() {
                        break;
                    }

                    // Small delay before retry to let the portal register new windows
                    tokio::time::sleep(std::time::Duration::from_millis(100 * (retry as u64 + 1)))
                        .await;

                    // Re-run a portal session to refresh the chooser file
                    let _ = std::fs::write("/tmp/chooser-index.txt", "0");
                    let _portal_result =
                        tokio::time::timeout(std::time::Duration::from_secs(10), async {
                            let session = match create_session(&connection, &desktop).await {
                                Ok(s) => s,
                                Err(_) => return,
                            };
                            let portal_restore_token = {
                                let Some(token) = service.restore_token.try_lock_for(
                                    std::time::Duration::from_millis(
                                        PipewireCaptureService::LOCK_TIMEOUT_MS,
                                    ),
                                ) else {
                                    return;
                                };
                                token.clone()
                            };
                            if select_sources(
                                &connection,
                                &desktop,
                                &session,
                                portal_restore_token.as_deref(),
                            )
                            .await
                            .is_ok()
                            {
                                let _ = start_capture(&connection, &desktop, &session).await;
                            }
                        })
                        .await;

                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

                    // Re-read the chooser file after the retry
                    let retry_chooser_titles: Vec<String> =
                        if let Ok(content) = std::fs::read_to_string("/tmp/chooser-windows.txt") {
                            content
                                .lines()
                                .filter(|l| !l.is_empty())
                                .map(|l| l.trim().to_string())
                                .collect()
                        } else {
                            continue;
                        };

                    if retry_chooser_titles.is_empty() {
                        continue;
                    }

                    // Check which unbound windows now appear in the portal list
                    let current_stream_count_before = service_frames
                        .try_lock_for(std::time::Duration::from_millis(
                            PipewireCaptureService::LOCK_TIMEOUT_MS,
                        ))
                        .map(|f| f.len())
                        .unwrap_or(0);

                    // Count existing streams per title (hash-stripped)
                    let mut stream_title_counts: std::collections::HashMap<String, usize> =
                        std::collections::HashMap::new();
                    if let Some(frames) = service_frames.try_lock_for(
                        std::time::Duration::from_millis(PipewireCaptureService::LOCK_TIMEOUT_MS),
                    ) {
                        for s in frames.iter() {
                            let clean = PipewireCaptureService::strip_portal_hash(&s.title);
                            *stream_title_counts.entry(clean).or_insert(0) += 1;
                        }
                    }

                    // Count portal windows per title (hash-stripped)
                    let mut portal_title_counts: std::collections::HashMap<String, usize> =
                        std::collections::HashMap::new();
                    for ct in &retry_chooser_titles {
                        let clean = PipewireCaptureService::strip_portal_hash(ct);
                        *portal_title_counts.entry(clean).or_insert(0) += 1;
                    }

                    // Find titles that need more streams
                    let mut retry_to_capture: Vec<usize> = Vec::new();
                    let mut matched_so_far: std::collections::HashMap<String, usize> =
                        std::collections::HashMap::new();

                    for (i, title) in retry_chooser_titles.iter().enumerate() {
                        let clean_title = PipewireCaptureService::strip_portal_hash(title);
                        let streams_with_title =
                            *stream_title_counts.get(&clean_title).unwrap_or(&0);
                        let portal_with_title =
                            *portal_title_counts.get(&clean_title).unwrap_or(&0);
                        let already_matched = *matched_so_far.get(&clean_title).unwrap_or(&0);
                        let total_have = streams_with_title + already_matched;
                        if total_have < portal_with_title {
                            if retry_to_capture.len() >= max_windows - current_stream_count_before {
                                break;
                            }
                            retry_to_capture.push(i);
                            *matched_so_far.entry(clean_title).or_insert(0) += 1;
                        }
                    }

                    if retry_to_capture.is_empty() {
                        continue;
                    }

                    // Capture the newly discovered windows
                    let retry_restore_token =
                        {
                            let Some(token) = service.restore_token.try_lock_for(
                                std::time::Duration::from_millis(
                                    PipewireCaptureService::LOCK_TIMEOUT_MS,
                                ),
                            ) else {
                                continue;
                            };
                            token.clone()
                        };
                    let mut retry_added = 0;
                    for portal_idx in retry_to_capture.into_iter() {
                        let (new_streams, _new_token) = match capture_windows_range(
                            &connection,
                            &desktop,
                            portal_idx,
                            portal_idx + 1,
                            retry_restore_token.clone(),
                            Some(retry_chooser_titles.len()),
                        )
                        .await
                        {
                            Ok(captured) => captured,
                            Err(_) => continue,
                        };
                        let mut unregistered_portal_sessions: HashSet<OwnedObjectPath> =
                            new_streams
                                .iter()
                                .map(|(_, _, _, _, session)| session.clone())
                                .collect();
                        for (fd, node_id, captured_title, preferred_size, portal_session) in
                            new_streams
                        {
                            // P1 FIX (atomic): Use fuzzy matching to find the window_id BEFORE
                            // constructing stream_data, so we can do index lookup + insertion
                            // under a single lock. If insertion fails, skip the stream entirely.
                            let window_id = {
                                let Some(window_ids_map) = service.window_ids.try_lock_for(
                                    std::time::Duration::from_millis(
                                        PipewireCaptureService::LOCK_TIMEOUT_MS,
                                    ),
                                ) else {
                                    continue;
                                };
                                let Some(bindings) = service.bindings.try_lock_for(
                                    std::time::Duration::from_millis(
                                        PipewireCaptureService::LOCK_TIMEOUT_MS,
                                    ),
                                ) else {
                                    continue;
                                };
                                let bound_ids: HashSet<u32> = bindings.keys().copied().collect();
                                drop(bindings);

                                let clean_title =
                                    PipewireCaptureService::strip_portal_hash(&captured_title);
                                let normalized =
                                    PipewireCaptureService::normalize_title(&clean_title);

                                // Try exact match first
                                let matched_ids: Option<Vec<u32>> = {
                                    if let Some(ids) = window_ids_map.get(&clean_title) {
                                        Some(ids.clone())
                                    } else if let Some(ids) = window_ids_map.get(&normalized) {
                                        Some(ids.clone())
                                    } else {
                                        // Fuzzy: try startswith against each key
                                        let mut found = None;
                                        for (map_key, ids) in window_ids_map.iter() {
                                            let map_clean =
                                                PipewireCaptureService::strip_portal_hash(map_key);
                                            let map_norm =
                                                PipewireCaptureService::normalize_title(&map_clean);
                                            let map_lower = map_norm.to_lowercase();
                                            let title_lower = normalized.to_lowercase();
                                            if map_lower == title_lower
                                                || map_lower.starts_with(&title_lower)
                                                || title_lower.starts_with(&map_lower)
                                            {
                                                found = Some(ids.clone());
                                                break;
                                            }
                                        }
                                        found
                                    }
                                };

                                if let Some(ids) = matched_ids {
                                    if ids.len() <= 1 {
                                        ids.iter().find(|id| !bound_ids.contains(id)).copied()
                                    } else {
                                        ids.iter().find(|id| !bound_ids.contains(id)).copied()
                                    }
                                } else {
                                    // Title matching failed — leave unbound.
                                    // Phase 1b will bind it later when the title stabilizes.
                                    None
                                }
                            };

                            let (quit_tx, quit_rx) = std::sync::mpsc::channel();
                            let stream_data = Arc::new(StreamFrameData {
                                frame_activity: Arc::new(PipewireStreamActivity::new()),
                                frame: Arc::new(Mutex::new(None)),
                                preview_snapshot: Arc::new(Mutex::new(None)),
                                last_captured_dimensions: Arc::new(
                                    std::sync::atomic::AtomicU64::new(0),
                                ),
                                generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                                cached_rgba: Arc::new(parking_lot::Mutex::new(None)),
                                format_info: Arc::new(Mutex::new(None)),
                                ready: Arc::new(AtomicBool::new(false)),
                                title: captured_title.clone(),
                                window_id: Arc::new(Mutex::new(window_id)),
                                app_id: None,
                                shutdown: Arc::new(AtomicBool::new(false)),
                                thread_handle: Arc::new(Mutex::new(None)),
                                mainloop_quit: Arc::new(Mutex::new(Some(quit_tx))),
                                node_id,
                                portal_session: portal_session.clone(),
                            });

                            // P1 FIX (atomic): Calculate index and insert under a single lock.
                            // If the lock fails, skip this stream entirely — don't bind or spawn.
                            let stream_idx = {
                                let Some(mut frames) =
                                    service_frames.try_lock_for(std::time::Duration::from_millis(
                                        PipewireCaptureService::LOCK_TIMEOUT_MS,
                                    ))
                                else {
                                    drop(quit_rx);
                                    continue;
                                };
                                let idx = frames.len();
                                frames.push(stream_data.clone());
                                idx
                            };
                            unregistered_portal_sessions.remove(&portal_session);

                            if let Some(wid) = window_id {
                                service.bind_window_to_stream(wid, stream_idx, &captured_title);
                            }

                            let vis = StreamVisibility {
                                window_list_open: service_window_list_open.clone(),
                                selected_node_id: service_selected_node_id.clone(),
                                probe_signal: probe_signal.clone(),
                            };
                            let handle = spawn_stream_thread(
                                fd,
                                node_id,
                                stream_idx,
                                stream_data.clone(),
                                vis,
                                service_frame_ready_notifier.clone(),
                                preferred_size,
                            );
                            *stream_data.thread_handle.lock() = Some(handle);
                            drop(quit_rx);
                            retry_added += 1;
                        }
                        for session in unregistered_portal_sessions {
                            close_portal_session(&connection, &session).await;
                        }
                    }

                    // Update capture state with retry results
                    {
                        if let Some(mut state) =
                            service_state.try_lock_for(std::time::Duration::from_millis(
                                PipewireCaptureService::LOCK_TIMEOUT_MS,
                            ))
                        {
                            state.count = current_stream_count_before + retry_added;
                            state.titles = retry_chooser_titles.clone();
                        }
                    }

                    // Re-check which windows are still unbound after this retry
                    let still_unbound: Vec<u32> = service
                        .window_ids
                        .try_lock_for(std::time::Duration::from_millis(
                            PipewireCaptureService::LOCK_TIMEOUT_MS,
                        ))
                        .and_then(|window_ids_map| {
                            service
                                .bindings
                                .try_lock_for(std::time::Duration::from_millis(
                                    PipewireCaptureService::LOCK_TIMEOUT_MS,
                                ))
                                .map(|bindings| {
                                    let bound_ids: HashSet<u32> =
                                        bindings.keys().copied().collect();
                                    window_ids_map
                                        .values()
                                        .flatten()
                                        .filter(|id| !bound_ids.contains(id))
                                        .copied()
                                        .collect()
                                })
                        })
                        .unwrap_or_default();
                    if retry_added > 0 {
                        tracing::debug!(
                            retry,
                            captured_streams = retry_added,
                            still_unbound = still_unbound.len(),
                            "PipeWire capture retry completed"
                        );
                    }
                    unbound_window_ids = still_unbound;
                }
            }
            // After all retries, report remaining unbound windows
            if !unbound_window_ids.is_empty() {
                tracing::debug!(
                    unbound_windows = unbound_window_ids.len(),
                    "PipeWire windows remain unbound after capture retries"
                );
            }
        }
    }
}

/// Convert a raw video frame to RGBA with adaptive downscaling.
///
/// Supports BGRx, BGRA, RGBA, and RGB input formats. The `scale_factor`
/// parameter is computed by `get_active_frame()` based on the target display
/// dimensions: if the source frame is larger than the target, the scale is
/// computed to fit within the target; otherwise scale is 1.0 (no downscaling).
///
/// For downscaling, uses bilinear interpolation to produce smooth, anti-aliased
/// text and edges. Each output pixel is a weighted average of the 4 nearest
/// source pixels, eliminating the choppy aliasing artifacts of nearest-neighbor
/// sampling.
///
/// Returns `(width, height, rgba_bytes)` where `rgba_bytes` is a flat
/// vector of RGBA pixels (4 bytes per pixel, row-major order).
fn convert_to_rgba(
    w: u32,
    h: u32,
    fmt: pw::spa::param::video::VideoFormat,
    bytes: &[u8],
    scale_factor: f32,
) -> (u32, u32, Vec<u8>) {
    let _cpu_scope = crate::services::cpu_profiler::scope(
        crate::services::cpu_profiler::Phase::PipewireFrameConversion,
    );
    let out_w = if scale_factor < 1.0 {
        (w as f32 * scale_factor).max(1.0) as u32
    } else {
        w
    };
    let out_h = if scale_factor < 1.0 {
        (h as f32 * scale_factor).max(1.0) as u32
    } else {
        h
    };

    let mut rgba = vec![0u8; (out_w * out_h * 4) as usize];

    match fmt {
        pw::spa::param::video::VideoFormat::BGRx | pw::spa::param::video::VideoFormat::BGRA => {
            if scale_factor < 1.0 {
                // Bilinear interpolation for BGRx/BGRA → RGBA downscaling.
                // Each output pixel is a weighted average of 4 source pixels,
                // producing smooth text and edges instead of choppy aliasing.
                let src_w = w as usize;
                let src_h = h as usize;
                let dst_w = out_w as usize;
                let dst_h = out_h as usize;
                let scale_x = src_w as f64 / dst_w as f64;
                let scale_y = src_h as f64 / dst_h as f64;

                for y in 0..dst_h {
                    let y0 = y as f64 * scale_y;
                    let x0_row = y0.floor() as usize * src_w * 4;
                    let y1_row = (y0.floor() as usize + 1).min(src_h - 1) * src_w * 4;
                    let dy = y0 - y0.floor();

                    for x in 0..dst_w {
                        let x0 = x as f64 * scale_x;
                        let x0i = x0.floor() as usize;
                        let x1i = (x0i + 1).min(src_w - 1);
                        let dx = x0 - x0i as f64;

                        // Bilinear weights
                        let w00 = (1.0 - dx) * (1.0 - dy);
                        let w10 = dx * (1.0 - dy);
                        let w01 = (1.0 - dx) * dy;
                        let w11 = dx * dy;

                        // Source pixel offsets (BGRx/BGRA: B=0, G=1, R=2)
                        let s00 = x0_row + x0i * 4;
                        let s10 = x0_row + x1i * 4;
                        let s01 = y1_row + x0i * 4;
                        let s11 = y1_row + x1i * 4;
                        let dst = (y * dst_w + x) * 4;

                        if s11 + 3 < bytes.len() && dst + 3 < rgba.len() {
                            // R channel (src index 2)
                            rgba[dst] = ((bytes[s00 + 2] as f64 * w00
                                + bytes[s10 + 2] as f64 * w10
                                + bytes[s01 + 2] as f64 * w01
                                + bytes[s11 + 2] as f64 * w11)
                                + 0.5) as u8;
                            // G channel (src index 1)
                            rgba[dst + 1] = ((bytes[s00 + 1] as f64 * w00
                                + bytes[s10 + 1] as f64 * w10
                                + bytes[s01 + 1] as f64 * w01
                                + bytes[s11 + 1] as f64 * w11)
                                + 0.5) as u8;
                            // B channel (src index 0)
                            rgba[dst + 2] = ((bytes[s00] as f64 * w00
                                + bytes[s10] as f64 * w10
                                + bytes[s01] as f64 * w01
                                + bytes[s11] as f64 * w11)
                                + 0.5) as u8;
                            rgba[dst + 3] = 255;
                        }
                    }
                }
            } else {
                for chunk in bytes.as_chunks::<4>().0 {
                    let dst = ((chunk.as_ptr() as usize - bytes.as_ptr() as usize) / 4) * 4;
                    if dst + 3 < rgba.len() {
                        rgba[dst] = chunk[2];
                        rgba[dst + 1] = chunk[1];
                        rgba[dst + 2] = chunk[0];
                        rgba[dst + 3] = 255;
                    }
                }
            }
        }
        pw::spa::param::video::VideoFormat::RGBA => {
            if scale_factor < 1.0 {
                // Bilinear interpolation for RGBA → RGBA downscaling.
                let src_w = w as usize;
                let src_h = h as usize;
                let dst_w = out_w as usize;
                let dst_h = out_h as usize;
                let scale_x = src_w as f64 / dst_w as f64;
                let scale_y = src_h as f64 / dst_h as f64;

                for y in 0..dst_h {
                    let y0 = y as f64 * scale_y;
                    let x0_row = y0.floor() as usize * src_w * 4;
                    let y1_row = (y0.floor() as usize + 1).min(src_h - 1) * src_w * 4;
                    let dy = y0 - y0.floor();

                    for x in 0..dst_w {
                        let x0 = x as f64 * scale_x;
                        let x0i = x0.floor() as usize;
                        let x1i = (x0i + 1).min(src_w - 1);
                        let dx = x0 - x0i as f64;

                        let w00 = (1.0 - dx) * (1.0 - dy);
                        let w10 = dx * (1.0 - dy);
                        let w01 = (1.0 - dx) * dy;
                        let w11 = dx * dy;

                        let s00 = x0_row + x0i * 4;
                        let s10 = x0_row + x1i * 4;
                        let s01 = y1_row + x0i * 4;
                        let s11 = y1_row + x1i * 4;
                        let dst = (y * dst_w + x) * 4;

                        if s11 + 3 < bytes.len() && dst + 3 < rgba.len() {
                            // R channel
                            rgba[dst] = ((bytes[s00] as f64 * w00
                                + bytes[s10] as f64 * w10
                                + bytes[s01] as f64 * w01
                                + bytes[s11] as f64 * w11)
                                + 0.5) as u8;
                            // G channel
                            rgba[dst + 1] = ((bytes[s00 + 1] as f64 * w00
                                + bytes[s10 + 1] as f64 * w10
                                + bytes[s01 + 1] as f64 * w01
                                + bytes[s11 + 1] as f64 * w11)
                                + 0.5) as u8;
                            // B channel
                            rgba[dst + 2] = ((bytes[s00 + 2] as f64 * w00
                                + bytes[s10 + 2] as f64 * w10
                                + bytes[s01 + 2] as f64 * w01
                                + bytes[s11 + 2] as f64 * w11)
                                + 0.5) as u8;
                            // A channel
                            rgba[dst + 3] = ((bytes[s00 + 3] as f64 * w00
                                + bytes[s10 + 3] as f64 * w10
                                + bytes[s01 + 3] as f64 * w01
                                + bytes[s11 + 3] as f64 * w11)
                                + 0.5) as u8;
                        }
                    }
                }
            } else {
                let len = bytes.len().min(rgba.len());
                rgba[..len].copy_from_slice(&bytes[..len]);
            }
        }
        pw::spa::param::video::VideoFormat::RGB => {
            if scale_factor < 1.0 {
                // Bilinear interpolation for RGB → RGBA downscaling.
                let src_w = w as usize;
                let src_h = h as usize;
                let dst_w = out_w as usize;
                let dst_h = out_h as usize;
                let scale_x = src_w as f64 / dst_w as f64;
                let scale_y = src_h as f64 / dst_h as f64;

                for y in 0..dst_h {
                    let y0 = y as f64 * scale_y;
                    let x0_row = y0.floor() as usize * src_w * 3;
                    let y1_row = (y0.floor() as usize + 1).min(src_h - 1) * src_w * 3;
                    let dy = y0 - y0.floor();

                    for x in 0..dst_w {
                        let x0 = x as f64 * scale_x;
                        let x0i = x0.floor() as usize;
                        let x1i = (x0i + 1).min(src_w - 1);
                        let dx = x0 - x0i as f64;

                        let w00 = (1.0 - dx) * (1.0 - dy);
                        let w10 = dx * (1.0 - dy);
                        let w01 = (1.0 - dx) * dy;
                        let w11 = dx * dy;

                        let s00 = x0_row + x0i * 3;
                        let s10 = x0_row + x1i * 3;
                        let s01 = y1_row + x0i * 3;
                        let s11 = y1_row + x1i * 3;
                        let dst = (y * dst_w + x) * 4;

                        if s11 + 2 < bytes.len() && dst + 3 < rgba.len() {
                            // R channel
                            rgba[dst] = ((bytes[s00] as f64 * w00
                                + bytes[s10] as f64 * w10
                                + bytes[s01] as f64 * w01
                                + bytes[s11] as f64 * w11)
                                + 0.5) as u8;
                            // G channel
                            rgba[dst + 1] = ((bytes[s00 + 1] as f64 * w00
                                + bytes[s10 + 1] as f64 * w10
                                + bytes[s01 + 1] as f64 * w01
                                + bytes[s11 + 1] as f64 * w11)
                                + 0.5) as u8;
                            // B channel
                            rgba[dst + 2] = ((bytes[s00 + 2] as f64 * w00
                                + bytes[s10 + 2] as f64 * w10
                                + bytes[s01 + 2] as f64 * w01
                                + bytes[s11 + 2] as f64 * w11)
                                + 0.5) as u8;
                            rgba[dst + 3] = 255;
                        }
                    }
                }
            } else {
                for chunk in bytes.as_chunks::<3>().0 {
                    let dst = ((chunk.as_ptr() as usize - bytes.as_ptr() as usize) / 3) * 4;
                    if dst + 3 < rgba.len() {
                        rgba[dst] = chunk[0];
                        rgba[dst + 1] = chunk[1];
                        rgba[dst + 2] = chunk[2];
                        rgba[dst + 3] = 255;
                    }
                }
            }
        }
        _ => {
            // Fallback: treat as BGRx with bilinear interpolation
            if scale_factor < 1.0 {
                let src_w = w as usize;
                let src_h = h as usize;
                let dst_w = out_w as usize;
                let dst_h = out_h as usize;
                let scale_x = src_w as f64 / dst_w as f64;
                let scale_y = src_h as f64 / dst_h as f64;

                for y in 0..dst_h {
                    let y0 = y as f64 * scale_y;
                    let x0_row = y0.floor() as usize * src_w * 4;
                    let y1_row = (y0.floor() as usize + 1).min(src_h - 1) * src_w * 4;
                    let dy = y0 - y0.floor();

                    for x in 0..dst_w {
                        let x0 = x as f64 * scale_x;
                        let x0i = x0.floor() as usize;
                        let x1i = (x0i + 1).min(src_w - 1);
                        let dx = x0 - x0i as f64;

                        let w00 = (1.0 - dx) * (1.0 - dy);
                        let w10 = dx * (1.0 - dy);
                        let w01 = (1.0 - dx) * dy;
                        let w11 = dx * dy;

                        let s00 = x0_row + x0i * 4;
                        let s10 = x0_row + x1i * 4;
                        let s01 = y1_row + x0i * 4;
                        let s11 = y1_row + x1i * 4;
                        let dst = (y * dst_w + x) * 4;

                        if s11 + 3 < bytes.len() && dst + 3 < rgba.len() {
                            rgba[dst] = ((bytes[s00 + 2] as f64 * w00
                                + bytes[s10 + 2] as f64 * w10
                                + bytes[s01 + 2] as f64 * w01
                                + bytes[s11 + 2] as f64 * w11)
                                + 0.5) as u8;
                            rgba[dst + 1] = ((bytes[s00 + 1] as f64 * w00
                                + bytes[s10 + 1] as f64 * w10
                                + bytes[s01 + 1] as f64 * w01
                                + bytes[s11 + 1] as f64 * w11)
                                + 0.5) as u8;
                            rgba[dst + 2] = ((bytes[s00] as f64 * w00
                                + bytes[s10] as f64 * w10
                                + bytes[s01] as f64 * w01
                                + bytes[s11] as f64 * w11)
                                + 0.5) as u8;
                            rgba[dst + 3] = 255;
                        }
                    }
                }
            }
        }
    }

    (out_w, out_h, rgba)
}

const PREVIEW_SNAPSHOT_MAX_DIMENSION: u32 = 320;

fn make_preview_snapshot(
    width: u32,
    height: u32,
    format: pw::spa::param::video::VideoFormat,
    bytes: &[u8],
) -> Option<(u32, u32, pw::spa::param::video::VideoFormat, Arc<[u8]>)> {
    if width == 0 || height == 0 {
        return None;
    }

    let scale = (PREVIEW_SNAPSHOT_MAX_DIMENSION as f32 / width.max(height) as f32).min(1.0);
    let (preview_width, preview_height, rgba) =
        convert_to_rgba(width, height, format, bytes, scale);
    Some((
        preview_width,
        preview_height,
        pw::spa::param::video::VideoFormat::RGBA,
        Arc::from(rgba),
    ))
}

/// Copy a PipeWire video chunk into tightly packed pixel rows, trimming uniform black borders.
///
/// PipeWire's chunk offset and stride can vary between buffers. Downstream GPU
/// uploads and CPU conversion expect rows to be contiguous, so padded rows are
/// compacted while already-packed frames retain a single-copy fast path. After
/// applying valid crop metadata, fully black edge rows and columns are removed.
struct PipewireChunkInfo {
    offset: usize,
    size: usize,
    stride: i32,
}

struct PipewireVideoInfo {
    width: u32,
    height: u32,
    format: pw::spa::param::video::VideoFormat,
    crop: Option<(i32, i32, u32, u32)>,
}

fn copy_tightly_packed_frame(
    samples: &[u8],
    chunk: PipewireChunkInfo,
    video: PipewireVideoInfo,
) -> Option<(u32, u32, Arc<[u8]>)> {
    let PipewireChunkInfo {
        offset,
        size,
        stride,
    } = chunk;
    let PipewireVideoInfo {
        width,
        height,
        format,
        crop,
    } = video;
    let _cpu_scope = crate::services::cpu_profiler::scope(
        crate::services::cpu_profiler::Phase::PipewireFrameCopy,
    );
    if samples.is_empty() || size == 0 || size > samples.len() || width == 0 || height == 0 {
        return None;
    }

    let bytes_per_pixel = if format == pw::spa::param::video::VideoFormat::RGB {
        3usize
    } else {
        4usize
    };
    let row_bytes = (width as usize).checked_mul(bytes_per_pixel)?;
    let row_stride = if stride == 0 {
        row_bytes
    } else {
        usize::try_from(stride).ok()?
    };
    if row_stride < row_bytes {
        return None;
    }

    let (crop_x, crop_y, crop_width, crop_height) = crop
        .and_then(|(x, y, crop_width, crop_height)| {
            let x = u32::try_from(x).ok()?;
            let y = u32::try_from(y).ok()?;
            let right = x.checked_add(crop_width)?;
            let bottom = y.checked_add(crop_height)?;
            (crop_width > 0 && crop_height > 0 && right <= width && bottom <= height).then_some((
                x,
                y,
                crop_width,
                crop_height,
            ))
        })
        .unwrap_or((0, 0, width, height));

    let crop_x_bytes = (crop_x as usize).checked_mul(bytes_per_pixel)?;
    let crop_row_bytes = (crop_width as usize).checked_mul(bytes_per_pixel)?;
    let packed_len = crop_row_bytes.checked_mul(crop_height as usize)?;
    let required_size = row_stride
        .checked_mul((height as usize).saturating_sub(1))?
        .checked_add(row_bytes)?;
    if required_size > size {
        return None;
    }

    let offset = offset % samples.len();
    let packed: Arc<[u8]> = if crop_x == 0
        && crop_y == 0
        && crop_width == width
        && crop_height == height
        && offset == 0
        && row_stride == row_bytes
    {
        Arc::from(&samples[..packed_len])
    } else {
        let mut packed = Vec::with_capacity(packed_len);
        for row in 0..crop_height as usize {
            let source_row = (crop_y as usize).checked_add(row)?;
            let row_offset = source_row.checked_mul(row_stride)?;
            let row_start =
                offset.checked_add(row_offset)?.checked_add(crop_x_bytes)? % samples.len();
            let first_part_len = crop_row_bytes.min(samples.len() - row_start);
            packed.extend_from_slice(&samples[row_start..row_start + first_part_len]);
            if first_part_len < crop_row_bytes {
                packed.extend_from_slice(&samples[..crop_row_bytes - first_part_len]);
            }
        }

        Arc::from(packed)
    };

    let Some((left, top, right, bottom)) =
        uniform_black_border_bounds(crop_width, crop_height, bytes_per_pixel, &packed)
    else {
        return Some((crop_width, crop_height, packed));
    };
    let visible_width = right - left;
    let visible_height = bottom - top;
    let visible_row_bytes = (visible_width as usize).checked_mul(bytes_per_pixel)?;
    let visible_len = visible_row_bytes.checked_mul(visible_height as usize)?;
    let mut visible = Vec::with_capacity(visible_len);
    for row in top..bottom {
        let row_start = (row as usize)
            .checked_mul(crop_width as usize)?
            .checked_add(left as usize)?
            .checked_mul(bytes_per_pixel)?;
        let row_end = row_start.checked_add(visible_row_bytes)?;
        visible.extend_from_slice(packed.get(row_start..row_end)?);
    }

    Some((visible_width, visible_height, Arc::from(visible)))
}

fn uniform_black_border_bounds(
    width: u32,
    height: u32,
    bytes_per_pixel: usize,
    pixels: &[u8],
) -> Option<(u32, u32, u32, u32)> {
    if width == 0 || height == 0 || !matches!(bytes_per_pixel, 3 | 4) {
        return None;
    }
    let required_len = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(bytes_per_pixel)?;
    if pixels.len() < required_len {
        return None;
    }

    let pixel_is_black = |x: u32, y: u32| {
        let start = (y as usize * width as usize + x as usize) * bytes_per_pixel;
        pixels[start..start + 3].iter().all(|channel| *channel == 0)
    };
    let row_is_black = |y: u32, left: u32, right: u32| (left..right).all(|x| pixel_is_black(x, y));
    let column_is_black =
        |x: u32, top: u32, bottom: u32| (top..bottom).all(|y| pixel_is_black(x, y));

    let mut top = 0;
    let mut bottom = height;
    while top < bottom && row_is_black(top, 0, width) {
        top += 1;
    }
    while bottom > top && row_is_black(bottom - 1, 0, width) {
        bottom -= 1;
    }
    if top == bottom {
        return None;
    }

    let mut left = 0;
    let mut right = width;
    while left < right && column_is_black(left, top, bottom) {
        left += 1;
    }
    while right > left && column_is_black(right - 1, top, bottom) {
        right -= 1;
    }

    (left > 0 || top > 0 || right < width || bottom < height).then_some((left, top, right, bottom))
}

fn video_crop_metadata_param_bytes() -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut builder = pw::spa::pod::builder::Builder::new(&mut bytes);
        pw::spa::pod::builder::builder_add!(
            &mut builder,
            Object(
                pw::spa::utils::SpaTypes::ObjectParamMeta.as_raw(),
                pw::spa::param::ParamType::Meta.as_raw()
            ) {
                pw::spa::sys::SPA_PARAM_META_type => Id(
                    pw::spa::utils::Id(
                        <pw::spa::buffer::meta::MetaVideoCrop as pw::spa::buffer::meta::Metadata>::META_TYPE
                    )
                ),
                pw::spa::sys::SPA_PARAM_META_size => Int(
                    std::mem::size_of::<pw::spa::sys::spa_meta_region>() as i32
                ),
            }
        )
        .expect("valid SPA video crop metadata parameter");
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;

    #[test]
    fn frame_ready_eventfd_is_pollable_and_drains_notifications() {
        let notifier = FrameReadyNotifier::new().expect("eventfd should be available");
        let mut poll_fd = libc::pollfd {
            fd: notifier.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };

        assert_eq!(unsafe { libc::poll(&mut poll_fd, 1, 0) }, 0);
        notifier.notify();
        assert_eq!(unsafe { libc::poll(&mut poll_fd, 1, 0) }, 1);
        assert_ne!(poll_fd.revents & libc::POLLIN, 0);
        assert!(notifier.drain());

        poll_fd.revents = 0;
        assert_eq!(unsafe { libc::poll(&mut poll_fd, 1, 0) }, 0);
        assert!(!notifier.drain());
    }

    #[test]
    fn pipewire_health_requires_a_successful_portal_probe() {
        assert!(portal_probe_succeeded(&Ok::<_, ()>(true)));
        assert!(!portal_probe_succeeded(&Ok::<_, ()>(false)));
        assert!(!portal_probe_succeeded(&Err::<bool, _>(())));
    }

    fn test_stream_frame_data(node_id: u32) -> Arc<StreamFrameData> {
        let pixels: Arc<[u8]> = Arc::from([0u8, 0, 0, 0].as_slice());
        let rgba = Arc::clone(&pixels);
        Arc::new(StreamFrameData {
            frame_activity: Arc::new(PipewireStreamActivity::new()),
            frame: Arc::new(Mutex::new(Some((
                1,
                1,
                pw::spa::param::video::VideoFormat::BGRx,
                pixels,
            )))),
            preview_snapshot: Arc::new(Mutex::new(None)),
            last_captured_dimensions: Arc::new(std::sync::atomic::AtomicU64::new((1u64 << 32) | 1)),
            generation: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            cached_rgba: Arc::new(parking_lot::Mutex::new(Some((1, 1, 1, 1.0, 1, 1, rgba)))),
            format_info: Arc::new(Mutex::new(Some((
                1,
                1,
                pw::spa::param::video::VideoFormat::BGRx,
            )))),
            ready: Arc::new(AtomicBool::new(true)),
            title: format!("Test stream {node_id}"),
            window_id: Arc::new(Mutex::new(None)),
            app_id: None,
            shutdown: Arc::new(AtomicBool::new(false)),
            thread_handle: Arc::new(Mutex::new(None)),
            mainloop_quit: Arc::new(Mutex::new(None)),
            node_id,
            portal_session: OwnedObjectPath::try_from(format!(
                "/org/freedesktop/portal/desktop/session/test_{node_id}"
            ))
            .unwrap(),
        })
    }

    #[tokio::test]
    async fn shutdown_wakes_and_joins_pipewire_worker_after_service_restart() {
        let service = PipewireCaptureService::new();
        let stream = test_stream_frame_data(42);
        let (quit_tx, quit_rx) = std::sync::mpsc::channel();
        let worker_exited = Arc::new(AtomicBool::new(false));
        let worker_exited_thread = Arc::clone(&worker_exited);
        let worker = std::thread::spawn(move || {
            let _ = quit_rx.recv();
            worker_exited_thread.store(true, Ordering::Release);
        });
        *stream.mainloop_quit.lock() = Some(quit_tx);
        *stream.thread_handle.lock() = Some(worker);
        service.stream_frames.lock().push(stream);

        service.health.mark_running();
        service.health.mark_failed("PipeWire remote disconnected");
        assert_eq!(
            service.health(),
            (
                ServiceState::Failed,
                Some("PipeWire remote disconnected".to_owned())
            )
        );

        service.health.mark_running();
        assert_eq!(service.health(), (ServiceState::Running, None));
        service.shutdown(None).await;

        assert!(worker_exited.load(Ordering::Acquire));
        assert!(service.stream_frames.lock().is_empty());
        assert_eq!(service.health(), (ServiceState::Stopped, None));
    }

    #[tokio::test]
    async fn shutdown_request_wakes_monitor_and_remains_sticky() {
        let service = PipewireCaptureService::new();
        service.request_shutdown();

        assert!(service.shutdown_requested.load(Ordering::Acquire));
        tokio::time::timeout(
            std::time::Duration::from_millis(20),
            service.shutdown_notify.notified(),
        )
        .await
        .expect("shutdown request should leave a notification for the monitor");
    }

    #[test]
    fn portal_session_is_closed_only_after_its_last_stream_is_removed() {
        let shared_session =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/shared").unwrap();
        let unused_session =
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/unused").unwrap();

        let sessions_to_close = portal_sessions_to_close(
            [
                shared_session.clone(),
                unused_session.clone(),
                unused_session.clone(),
            ],
            [shared_session.clone()],
        );

        assert_eq!(sessions_to_close, vec![unused_session]);
    }

    #[test]
    fn no_last_resort_fallback_does_not_assign_an_unrelated_stream() {
        let service = PipewireCaptureService::new();
        let mut stream = test_stream_frame_data(1);
        {
            let stream_data =
                Arc::get_mut(&mut stream).expect("test stream should be uniquely owned");
            stream_data.title = "Microsoft Edge video".to_owned();
            stream_data.app_id = Some("microsoft-edge".to_owned());
        }
        service.stream_frames.lock().push(stream);

        assert_eq!(
            service.find_stream_by_title(
                "PCManFM-Qt file browser",
                &[],
                None,
                &Some("pcmanfm-qt".to_owned()),
            ),
            None
        );
    }

    #[test]
    fn stream_selection_survives_temporary_stream_list_contention() {
        let service = PipewireCaptureService::new();
        service
            .stream_frames
            .lock()
            .push(test_stream_frame_data(42));
        service.set_selected_stream(Some(0));

        let _frames_guard = service.stream_frames.lock();
        service.set_selected_stream(Some(0));

        assert_eq!(service.selected_stream_node_id.load(Ordering::Acquire), 42);

        drop(_frames_guard);
        service.set_selected_stream(None);
        assert_eq!(
            service.selected_stream_node_id.load(Ordering::Acquire),
            NO_SELECTED_STREAM
        );
    }

    #[test]
    fn only_selected_pipewire_stream_processes_frames() {
        assert!(should_process_pipewire_frame(true, 42, 42));
        assert!(!should_process_pipewire_frame(true, 42, 43));
        assert!(!should_process_pipewire_frame(false, 42, 42));
        assert!(!should_process_pipewire_frame(true, NO_SELECTED_STREAM, 42));
    }

    #[test]
    fn terminal_pipewire_stream_states_request_recovery() {
        use pw::stream::StreamState;

        assert!(should_recover_stream_state(
            &StreamState::Error("remote disconnected".to_owned()),
            false,
        ));
        assert!(should_recover_stream_state(&StreamState::Unconnected, true));
        assert!(!should_recover_stream_state(
            &StreamState::Unconnected,
            false
        ));
        assert!(!should_recover_stream_state(&StreamState::Connecting, true));
        assert!(!should_recover_stream_state(&StreamState::Paused, true));
        assert!(!should_recover_stream_state(&StreamState::Streaming, true));
    }

    #[test]
    fn silent_pipewire_stream_recovery_requires_sustained_activity() {
        use std::time::Duration;

        let activity = PipewireStreamActivity::new();
        assert!(!activity.is_stalled_at(Duration::from_secs(60)));

        activity.record_buffer_at(Duration::from_secs(4));
        activity.record_buffer_at(Duration::from_secs(5));
        assert!(!activity.is_stalled_at(Duration::from_secs(30)));

        let activity = PipewireStreamActivity::new();
        activity.record_buffer_at(Duration::ZERO);
        activity.record_buffer_at(Duration::from_secs(5));
        assert!(!activity.is_stalled_at(Duration::from_secs(19)));
        assert!(activity.is_stalled_at(Duration::from_secs(20)));

        activity.record_buffer_at(Duration::from_secs(20));
        assert!(!activity.is_stalled_at(Duration::from_secs(20)));
    }

    #[test]
    fn stalled_stream_recovery_only_stops_the_visible_selected_stream() {
        use std::time::Duration;

        let mut activity = PipewireStreamActivity::new();
        activity.started_at = Instant::now() - Duration::from_secs(20);
        activity.record_buffer_at(Duration::ZERO);
        activity.record_buffer_at(Duration::from_secs(5));

        let mut stream = test_stream_frame_data(42);
        Arc::get_mut(&mut stream)
            .expect("test stream should be uniquely owned")
            .frame_activity = Arc::new(activity);
        let frames = Mutex::new(vec![stream.clone()]);
        let popup_open = AtomicBool::new(false);
        let selected_node_id = AtomicU64::new(42);

        assert!(!request_stalled_selected_stream_shutdown(
            &frames,
            &popup_open,
            &selected_node_id,
        ));
        assert!(!stream.shutdown.load(Ordering::Acquire));

        popup_open.store(true, Ordering::Release);
        selected_node_id.store(43, Ordering::Release);
        assert!(!request_stalled_selected_stream_shutdown(
            &frames,
            &popup_open,
            &selected_node_id,
        ));
        assert!(!stream.shutdown.load(Ordering::Acquire));

        selected_node_id.store(42, Ordering::Release);
        assert!(request_stalled_selected_stream_shutdown(
            &frames,
            &popup_open,
            &selected_node_id,
        ));
        assert!(stream.shutdown.load(Ordering::Acquire));
        assert!(!request_stalled_selected_stream_shutdown(
            &frames,
            &popup_open,
            &selected_node_id,
        ));
    }

    #[test]
    fn monitor_detects_finished_pipewire_stream_workers() {
        let stream = test_stream_frame_data(42);
        assert!(!stream_worker_finished(&stream));

        let worker = std::thread::spawn(|| {});
        while !worker.is_finished() {
            std::thread::yield_now();
        }
        *stream.thread_handle.lock() = Some(worker);

        assert!(stream_worker_finished(&stream));
    }

    #[test]
    fn inactive_preview_snapshots_refresh_when_due() {
        assert!(should_process_or_refresh_preview(false, false, false));
        assert!(!should_process_or_refresh_preview(false, true, false));
        assert!(should_process_or_refresh_preview(false, true, true));
        assert!(should_process_or_refresh_preview(true, true, false));
        assert_eq!(
            PREVIEW_SNAPSHOT_REFRESH_INTERVAL,
            std::time::Duration::from_secs(1)
        );
    }

    #[test]
    fn refreshing_preview_snapshot_replaces_pixels_and_advances_generation() {
        let mut retained = Some((
            1,
            1,
            pw::spa::param::video::VideoFormat::RGBA,
            Arc::from([1u8, 2, 3, 255].as_slice()),
        ));
        let replacement = (
            1,
            1,
            pw::spa::param::video::VideoFormat::RGBA,
            Arc::from([9u8, 8, 7, 255].as_slice()),
        );
        let captured_dimensions = AtomicU64::new(0);
        let generation = AtomicU64::new(4);

        let next_generation = publish_preview_snapshot(
            &mut retained,
            replacement,
            1920,
            1080,
            &captured_dimensions,
            &generation,
        );

        assert_eq!(next_generation, 5);
        assert_eq!(generation.load(Ordering::Acquire), 5);
        assert_eq!(
            captured_dimensions.load(Ordering::Acquire),
            (1920u64 << 32) | 1080
        );
        assert_eq!(retained.as_ref().unwrap().3[0], 9);
    }

    #[test]
    fn preview_snapshot_is_bounded_and_preserves_aspect_ratio() {
        let frame = vec![0u8; 640 * 480 * 3];
        let snapshot =
            make_preview_snapshot(640, 480, pw::spa::param::video::VideoFormat::RGB, &frame)
                .unwrap();

        assert_eq!((snapshot.0, snapshot.1), (320, 240));
        assert_eq!(snapshot.2, pw::spa::param::video::VideoFormat::RGBA);
        assert_eq!(snapshot.3.len(), 320 * 240 * 4);
        assert!(
            make_preview_snapshot(0, 480, pw::spa::param::video::VideoFormat::RGB, &frame,)
                .is_none()
        );
    }

    #[test]
    fn selecting_and_closing_preview_clears_unneeded_frame_storage() {
        let service = PipewireCaptureService::new();
        let first = test_stream_frame_data(42);
        let second = test_stream_frame_data(43);
        service
            .stream_frames
            .lock()
            .extend([first.clone(), second.clone()]);

        service.set_selected_stream(Some(0));
        assert!(first.frame.lock().is_some());
        assert!(first.cached_rgba.lock().is_some());
        assert!(second.frame.lock().is_none());
        assert!(second.cached_rgba.lock().is_none());

        let pixels: Arc<[u8]> = Arc::from([1u8, 1, 1, 1].as_slice());
        *second.frame.lock() = Some((
            1,
            1,
            pw::spa::param::video::VideoFormat::BGRx,
            Arc::clone(&pixels),
        ));
        *second.cached_rgba.lock() = Some((1, 1, 1, 1.0, 1, 1, pixels));
        service.set_selected_stream(Some(1));
        assert!(first.frame.lock().is_none());
        assert!(first.cached_rgba.lock().is_none());
        assert!(second.frame.lock().is_some());

        service.set_window_list_open(false);
        assert!(second.frame.lock().is_none());
        assert!(second.cached_rgba.lock().is_none());
        assert_eq!(service.get_stream_frame_dimensions(1), Some((1, 1)));
    }

    #[test]
    fn switching_away_from_a_static_stream_keeps_a_preview_available() {
        let service = PipewireCaptureService::new();
        let first = test_stream_frame_data(42);
        let second = test_stream_frame_data(43);
        service.stream_frames.lock().extend([first, second]);

        service.set_window_list_open(true);
        service.set_selected_stream(Some(0));
        let generation_before_deselect = service.get_stream_generation(0).unwrap();
        service.set_selected_stream(Some(1));

        assert!(service.get_stream_frame(0, None, None).is_some());
        assert_eq!(service.get_stream_active_frame_dimensions(0), Some((1, 1)));
        assert_eq!(
            service.get_stream_generation(0),
            Some(generation_before_deselect + 1)
        );
    }

    #[test]
    fn captured_dimensions_and_thumbnail_survive_after_raw_pixels_are_released() {
        let service = PipewireCaptureService::new();
        let stream = test_stream_frame_data(42);
        service.stream_frames.lock().push(stream.clone());

        service.set_window_list_open(true);
        service.set_selected_stream(Some(0));
        stream
            .last_captured_dimensions
            .store((1u64 << 32) | 1, Ordering::Release);
        assert_eq!(service.get_stream_frame_dimensions(0), Some((1, 1)));
        assert_eq!(service.get_stream_active_frame_dimensions(0), Some((1, 1)));

        service.set_selected_stream(None);

        assert!(stream.frame.lock().is_none());
        assert_eq!(service.get_stream_frame_dimensions(0), Some((1, 1)));
        assert_eq!(service.get_stream_active_frame_dimensions(0), Some((1, 1)));

        service.set_window_list_open(false);
        assert_eq!(service.get_stream_frame_dimensions(0), Some((1, 1)));
    }

    #[test]
    fn preview_dimensions_require_captured_pixels_not_only_negotiated_format() {
        let service = PipewireCaptureService::new();
        let uncaptured_stream = test_stream_frame_data(42);
        *uncaptured_stream.frame.lock() = None;
        uncaptured_stream
            .last_captured_dimensions
            .store(0, Ordering::Release);
        *uncaptured_stream.format_info.lock() =
            Some((1920, 1080, pw::spa::param::video::VideoFormat::BGRx));
        service.stream_frames.lock().push(uncaptured_stream.clone());

        assert_eq!(service.get_stream_dimensions(0), Some((1920, 1080)));
        assert_eq!(service.get_stream_frame_dimensions(0), None);
    }

    #[test]
    fn pipewire_format_prefers_portal_stream_dimensions() {
        assert_eq!(preferred_capture_size(Some((960, 1080))), (960, 1080));
    }

    #[test]
    fn pipewire_format_uses_default_for_invalid_portal_dimensions() {
        assert_eq!(preferred_capture_size(Some((0, 1080))), (1920, 1080));
        assert_eq!(preferred_capture_size(Some((960, 5000))), (1920, 1080));
        assert_eq!(preferred_capture_size(None), (1920, 1080));
    }

    #[test]
    fn opening_window_list_probes_only_when_a_window_is_unbound() {
        let service = PipewireCaptureService::new();
        service
            .window_ids
            .lock()
            .insert("Firefox".to_string(), vec![42]);

        service.set_window_list_open(true);
        assert!(service.probe_signal.notified().now_or_never().is_some());

        let service = PipewireCaptureService::new();
        service
            .window_ids
            .lock()
            .insert("Firefox".to_string(), vec![42]);
        service.bindings.lock().insert(42, 0);

        service.set_window_list_open(true);
        assert!(service.probe_signal.notified().now_or_never().is_none());
    }

    #[test]
    fn pipewire_bgrx_frame_with_padded_rows_preserves_full_image() {
        let frame = [
            0xee, 0xee, // nonzero PipeWire chunk offset
            10, 20, 30, 0, 11, 21, 31, 0, 0xcc, 0xcc, 0xcc, 0xcc, // padded first row
            40, 50, 60, 0, 41, 51, 61, 0, // second row
        ];

        let packed = copy_tightly_packed_frame(
            &frame,
            PipewireChunkInfo {
                offset: 2,
                size: frame.len() - 2,
                stride: 12,
            },
            PipewireVideoInfo {
                width: 2,
                height: 2,
                format: pw::spa::param::video::VideoFormat::BGRx,
                crop: None,
            },
        )
        .expect("valid offset and padded rows should be compacted");
        let (width, height, packed) = packed;
        assert_eq!((width, height), (2, 2));
        assert_eq!(
            packed.as_ref(),
            [10, 20, 30, 0, 11, 21, 31, 0, 40, 50, 60, 0, 41, 51, 61, 0]
        );

        let (_, _, rgba) =
            convert_to_rgba(2, 2, pw::spa::param::video::VideoFormat::BGRx, &packed, 1.0);

        assert_eq!(
            rgba,
            [30, 20, 10, 255, 31, 21, 11, 255, 60, 50, 40, 255, 61, 51, 41, 255,]
        );
    }

    #[test]
    fn pipewire_frame_with_truncated_rows_is_rejected() {
        let frame = [0; 20];

        assert!(copy_tightly_packed_frame(
            &frame,
            PipewireChunkInfo {
                offset: 0,
                size: 19,
                stride: 12,
            },
            PipewireVideoInfo {
                width: 2,
                height: 2,
                format: pw::spa::param::video::VideoFormat::BGRx,
                crop: None,
            },
        )
        .is_none());
    }

    #[test]
    fn pipewire_frame_crop_removes_top_left_padding_and_updates_dimensions() {
        let frame = [
            0xee, 0xee, 0, 0, 0, 0, 1, 1, 1, 0, 2, 2, 2, 0, 0xcc, 0xcc, 0xcc, 0xcc, 10, 10, 10, 0,
            11, 11, 11, 0, 12, 12, 12, 0, 0xcc, 0xcc, 0xcc, 0xcc, 20, 20, 20, 0, 21, 21, 21, 0, 22,
            22, 22, 0, 0xcc, 0xcc, 0xcc, 0xcc,
        ];

        let (width, height, packed) = copy_tightly_packed_frame(
            &frame,
            PipewireChunkInfo {
                offset: 2,
                size: frame.len() - 2,
                stride: 16,
            },
            PipewireVideoInfo {
                width: 3,
                height: 3,
                format: pw::spa::param::video::VideoFormat::BGRx,
                crop: Some((1, 1, 2, 2)),
            },
        )
        .expect("valid crop metadata should select the visible image");

        assert_eq!((width, height), (2, 2));
        assert_eq!(
            packed.as_ref(),
            [11, 11, 11, 0, 12, 12, 12, 0, 21, 21, 21, 0, 22, 22, 22, 0]
        );
    }

    #[test]
    fn pipewire_frame_trims_uniform_black_border_and_updates_dimensions() {
        let width = 6;
        let height = 5;
        let mut frame = [0, 0, 0, 255].repeat(width * height);
        for y in 1..height - 1 {
            for x in 1..width - 1 {
                let offset = (y * width + x) * 4;
                frame[offset..offset + 4].copy_from_slice(&[40, 50, 60, 255]);
            }
        }

        let (cropped_width, cropped_height, cropped) = copy_tightly_packed_frame(
            &frame,
            PipewireChunkInfo {
                offset: 0,
                size: frame.len(),
                stride: (width * 4) as i32,
            },
            PipewireVideoInfo {
                width: width as u32,
                height: height as u32,
                format: pw::spa::param::video::VideoFormat::BGRA,
                crop: None,
            },
        )
        .expect("valid frame should be copied");

        assert_eq!((cropped_width, cropped_height), (4, 3));
        assert_eq!(cropped.as_ref(), &[40, 50, 60, 255].repeat(12));
    }

    #[test]
    fn pipewire_rgb_frame_trims_asymmetric_black_margins() {
        let width = 5;
        let height = 4;
        let mut frame = vec![0; width * height * 3];
        for y in 1..height {
            for x in 2..width {
                let offset = (y * width + x) * 3;
                frame[offset..offset + 3].copy_from_slice(&[40, 50, 60]);
            }
        }

        let (cropped_width, cropped_height, cropped) = copy_tightly_packed_frame(
            &frame,
            PipewireChunkInfo {
                offset: 0,
                size: frame.len(),
                stride: (width * 3) as i32,
            },
            PipewireVideoInfo {
                width: width as u32,
                height: height as u32,
                format: pw::spa::param::video::VideoFormat::RGB,
                crop: None,
            },
        )
        .expect("valid RGB frame should be copied");

        assert_eq!((cropped_width, cropped_height), (3, 3));
        assert_eq!(cropped.as_ref(), &[40, 50, 60].repeat(9));
    }

    #[test]
    fn pipewire_frame_does_not_trim_all_black_image() {
        let frame = [0; 16];

        let (width, height, packed) = copy_tightly_packed_frame(
            &frame,
            PipewireChunkInfo {
                offset: 0,
                size: frame.len(),
                stride: 16,
            },
            PipewireVideoInfo {
                width: 4,
                height: 1,
                format: pw::spa::param::video::VideoFormat::BGRA,
                crop: None,
            },
        )
        .expect("valid black frame should be copied");

        assert_eq!((width, height), (4, 1));
        assert_eq!(packed.as_ref(), frame);
    }

    #[test]
    fn pipewire_frame_ignores_invalid_crop_metadata() {
        let frame = [1, 2, 3, 0, 4, 5, 6, 0, 7, 8, 9, 0, 10, 11, 12, 0];

        let (width, height, packed) = copy_tightly_packed_frame(
            &frame,
            PipewireChunkInfo {
                offset: 0,
                size: frame.len(),
                stride: 8,
            },
            PipewireVideoInfo {
                width: 2,
                height: 2,
                format: pw::spa::param::video::VideoFormat::BGRx,
                crop: Some((-1, 0, 1, 1)),
            },
        )
        .expect("invalid crop metadata should leave the full frame intact");

        assert_eq!((width, height), (2, 2));
        assert_eq!(packed.as_ref(), frame);
    }

    #[test]
    fn video_crop_metadata_request_is_a_valid_spa_pod() {
        let bytes = video_crop_metadata_param_bytes();
        assert!(pw::spa::pod::Pod::from_bytes(&bytes).is_some());
    }
}
