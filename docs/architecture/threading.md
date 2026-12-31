# Threading Architecture

## Thread Ownership Model

Dock uses a **hybrid threading model**: a single main thread for Wayland and rendering, with dedicated background threads for I/O-heavy subsystems.

```mermaid
flowchart LR
    A[Main Thread] --> B[Wayland Event Loop]
    A --> C[wgpu Rendering]
    E[PipeWire Thread] --> F[Stream Capture]
    G[D-Bus Thread] --> H[Async Runtime]
    I[System Monitor] --> J[Process Scanner]
    K[Background-App Monitor] --> L[Process and Icon Scan]
    M[Desktop Grid Worker] --> N[Desktop Scan, Icon Decode, Index Cache]
    P[Mounted-Volume Monitor] --> Q[mountinfo and statvfs]
    A -.->|channels| E
    A -.->|channels| G
    A -.->|channels| I
    K -.->|changed snapshots| A
    N -.->|snapshots / saved positions| A
    Q -.->|bounded snapshot channel + eventfd| A
```

## Main Thread (Wayland + Rendering)

**Responsibilities:**
- Wayland event queue dispatch
- wgpu device and surface operations
- Scene graph traversal and rendering
- Physics simulation steps
- Input event processing

**Constraints:**
- **Must not block** on I/O operations (D-Bus, PipeWire, file system).
- Wayland dispatch, surfaces, and rendering are owned by this thread.
- Wayland event queue must be dispatched regularly to avoid compositor timeouts.

Standalone widget startup initializes the `wgpu-api` renderer on a short-lived
worker while the main thread connects to Wayland and prepares widget state. The
completed renderer is transferred to the main thread before widget construction;
all subsequent GPU and Wayland operations remain on the main thread.

**Key types:**
- `wayland_client::EventQueue` — owned by main thread
- `wgpu::Device` — used on main thread after standalone-widget initialization
- `PhysicsWorld` — stepped on main thread at fixed 120 Hz

## PipeWire Thread

**Responsibilities:**
- PipeWire main loop and stream management
- Frame buffer acquisition and format negotiation
- XDG Desktop Portal communication for screen capture

**Constraints:**
- PipeWire has its own event loop that must run on a dedicated thread.
- Frame data is shared with the main thread via channels or shared buffers.
- Buffer release must happen promptly to avoid memory pressure.

**Synchronization:**
- Frame data is sent to the main thread through existing bounded channel or shared-buffer interfaces.
- Use `parking_lot::Mutex` for shared state that PipeWire and main thread both access.

## D-Bus Thread (Tokio Runtime)

**Responsibilities:**
- System tray (StatusNotifierWatcher) communication
- Publish active/attention tray items only; do not infer tray icons from application IDs.
- Unity launcher badge updates
- Bluetooth device monitoring
- PipeWire portal session management

**Constraints:**
- Runs on a separate `tokio::runtime::Runtime` to avoid blocking the main thread.
- All D-Bus calls are async and must not be `.await`ed on the main thread.
- Results are sent back to the main thread via channels.

**Key types:**
- `zbus::Connection` — owned by tokio runtime
- `tokio::sync::mpsc` — channels for sending results to main thread

## System and Background-App Monitor Threads

**Responsibilities:**
- System process scanning via `sysinfo`
- Background-app discovery for an explicit list of known clients, including
  Steam and common BitTorrent applications
- CPU and memory usage monitoring
- NVIDIA GPU monitoring via `nvidia-smi`

**Constraints:**
- Monitors run on dedicated threads spawned via `std::thread::spawn`.
- System metrics are scanned at a low frequency to avoid CPU overhead.
- Results are shared via `parking_lot::Mutex` or channels.
- Background-app discovery runs every four seconds, resolves icons only when
  the detected app set changes, and sends snapshots to the main thread by channel.
- Desktop-grid scanning checks `~/Desktop` every three seconds, loads file-type
  icons off-thread, and sends snapshots to the Wayland thread; position-cache
  writes are also handled by that worker.
- The standalone `volume-widget` scans `/proc/self/mountinfo` and queries
  filesystem capacity with `statvfs` every second by default on a worker thread.
  A UI refresh request unparks that worker for an immediate scan. Changed
  snapshots travel over a bounded channel and signal the Wayland poll loop
  through eventfd; renderer and Wayland operations remain on the main thread.
  Dropping the monitor requests shutdown without joining through a potentially
  blocking remote-filesystem syscall.
- The standalone `monitor-widget` refreshes `sysinfo` process data plus procfs
  and sysfs CPU, memory, disk, network, and temperature counters on a worker
  thread. Optional NVIDIA host/process data is queried through `nvidia-smi`;
  query, filesystem I/O, and application grouping never run on its Wayland/render
  thread. The monitor builds a catalog of visible XDG desktop entries at startup;
  matching launcher processes and their descendants are aggregated into one row
  per app. Otherwise-unmatched processes can be folded into an app when they share
  an unambiguous app-specific systemd unit (`app-*`/`snap.*` scopes or a dedicated
  `.service` unit) with a matched process. Broad login/session scopes and
  `/proc/<pid>/comm` fallback matching are excluded to avoid attributing unrelated
  process memory to an app. Unmatched daemons remain omitted. Native executable
  entries and Flatpak app IDs are supported. Snapshots use a capacity-one channel
  and eventfd wakeup, so queued stale snapshots are not accumulated. The UI sorts
  app rows on its Wayland thread and debounces header-driven sort changes for one
  second.
  Per-app network rates are read from optional `nethogs` trace output on a
  dedicated reader thread, then mapped by PID during the normal one-second
  process sample. The UI remains `N/A` until a fresh capture is available; absent
  or unauthorized `nethogs` does not substitute host-wide interface totals.

## Cross-Thread Communication Patterns

### Pattern 1: Channel-Based (Preferred)

```rust
// Select one bounded channel appropriate to the thread:
let (std_tx, std_rx) = std::sync::mpsc::sync_channel(16);
let (async_tx, async_rx) = tokio::sync::mpsc::channel(16);

// Main thread receives
while let Ok(event) = std_rx.try_recv() {
    handle_event(event);
}
```

Use for: D-Bus results, PipeWire frame notifications, system monitor updates.

### Pattern 2: Shared State with Mutex

```rust
let shared = Arc::new(parking_lot::Mutex::new(SharedState::default()));
```

Use for: State that both threads need to read/write, like capture session status.

**Never use `std::sync::Mutex`** for shared state between PipeWire and main thread — use `parking_lot::Mutex` with timeout to prevent deadlocks.

### Pattern 3: One-Way Data Flow

```
Background Thread → Channel → Main Thread
```

Most communication should be one-way: background threads produce data, main thread consumes it. Avoid bidirectional communication unless absolutely necessary.

## Threading Invariants

1. **wgpu device** is accessed only from the main thread.
2. **Wayland event queue** is dispatched only from the main thread.
3. **PipeWire main loop** runs on its own dedicated thread.
4. **D-Bus connections** run on a tokio runtime, not the main thread.
5. **Physics world** is stepped on the main thread.
6. **No blocking I/O** on the main thread under any circumstances.
7. **Channel buffers** are bounded to prevent unbounded memory growth.

## Profiling and Tracing

With `tracing` and `tracing-subscriber` now available:

```rust
use tracing::{info, warn, error, trace, instrument};

#[instrument(skip(self))]
pub fn render_frame(&mut self) {
    trace!("Starting frame render");
    // ...
}
```

Set `RUST_LOG=dock=trace` for detailed per-thread logging with span information.

For sustained process CPU rises, run `cargo run --features cpu-profiler`. The
monitor uses process CPU-time deltas, so worker threads are included in the
overall trend. Its named code scopes measure CPU on the thread executing each
scope; the PipeWire summary separates buffer acquisition, copy/packing, RGBA
conversion, frame publication, and reads delivered to the UI/render path.
Unscoped CPU is not automatically attributed to a particular worker or
function. Add scopes to worker callbacks when deeper in-process attribution is
needed, or collect a sampling profile when an alert reports rising unscoped CPU.

## Reference

- **Async runtime**: `docs/reference/async-concurrency.md`
- **PipeWire integration**: `docs/architecture/pipewire.md`
- **D-Bus integration**: `docs/reference/system-integration.md`
