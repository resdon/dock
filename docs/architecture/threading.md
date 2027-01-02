# Threading Architecture

## Thread Ownership Model

Dock uses a **hybrid threading model**: a single main thread for Wayland and rendering, with dedicated background threads for I/O-heavy subsystems.

```mermaid
flowchart LR
    A[Main Thread] --> B[Wayland Event Loop]
    A --> C[wgpu Rendering]
    E[PipeWire stream workers] --> F[One stream per worker]
    H[Application Tokio runtime] --> G[Portal monitor and D-Bus tasks]
    I[System Monitor] --> J[Process Scanner]
    K[Background-App Monitor] --> L[Process and Icon Scan]
    M[Desktop Grid Worker] --> N[Desktop Scan, Icon Decode, Index Cache]
    P[Mounted-Volume Monitor] --> Q[mountinfo and statvfs]
    A -.->|shared service state| G
    E -.->|terminal-state Notify| G
    E -.->|copied Arc frame state + eventfd| A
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

## PipeWire stream workers and portal monitor

**Responsibilities:**
- Each capture worker owns one PipeWire main loop, context, core connection, and
  stream for one portal-returned node.
- The worker handles SPA format/state callbacks, drains buffers, copies valid
  packed pixels, and publishes shared frame/snapshot state.
- Portal D-Bus requests, window discovery, session bookkeeping, and stream
  monitor/retry decisions run as Tokio tasks in the application runtime, not in
  the PipeWire process callback.

**Constraints:**
- PipeWire's event loop is driven on the worker thread and must not be moved to
  the Wayland/render thread.
- The process callback copies from borrowed buffer storage before publishing
  pixels; no PipeWire buffer or raw SPA data pointer may escape that callback.
- Return buffers promptly. Do not do portal D-Bus calls or GPU/Wayland work in
  the callback.
- Stream shutdown is signaled to the worker; the monitor waits until the worker
  has exited before removing its state and closing an otherwise-unused portal
  session.

**Synchronization:**
- Per-stream CPU frame/snapshot state is shared through `Arc`-owned state and
  short-lived `parking_lot::Mutex` guards; generation and lifecycle flags use
  atomics. UI/frame hot paths use nonblocking or bounded lock acquisition so
  capture contention does not freeze Wayland dispatch.
- A nonblocking `eventfd` signals a newly published selected-preview frame to
  the Wayland event loop. If eventfd creation fails, the popup path uses a short
  polling timeout. This is a wakeup, not a transfer of frame ownership.
- Tokio's `Notify` wakes the monitor when a window appears or a stream becomes
  terminal; periodic monitor delays remain as a retry fallback.

## D-Bus Services and Tokio Runtime

**Responsibilities:**
- System tray (StatusNotifierWatcher) communication
- Publish active/attention tray items only; do not infer tray icons from application IDs.
- Unity launcher badge updates
- Bluetooth device monitoring
- PipeWire portal session management and stream monitoring (async tasks in the application runtime)

**Constraints:**
- D-Bus calls are async; portal requests and capture monitoring run as tasks in
  the application's Tokio runtime, not on the Wayland event-loop thread.
- Do not move portal request waits or PipeWire worker joins onto the Wayland/render
  thread. The capture monitor joins stopped workers through `spawn_blocking`.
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

## Shutdown and Service Health

`ServiceHealth` in `src/services/lifecycle.rs` exposes `Stopped`, `Running`, and
`Failed` states with an optional failure message. State transitions are shared
between owners and workers and logged once per distinct transition. The type is
currently used by the PipeWire capture service; it is not a global registry for
all Dock subsystems.

The main Dock event loop owns the PipeWire service and its Tokio task handles.
On normal exit (including a requested Dock restart), it drops the app state and
channel endpoints first so receiver-driven workers can observe disconnection.
It then requests monitor cancellation, aborts and awaits unfinished initial
capture, awaits the monitor task, signals each stream worker, and joins workers
away from Wayland dispatch. Once workers have stopped, it closes retained portal
sessions with a per-session timeout. `PipewireCaptureService::Drop` also signals
workers as a fallback, but deterministic joining and portal cleanup require the
explicit async shutdown path.

Other background work has different stop contracts and should not be described
as uniformly joined:

| Worker or timer | Stop trigger | Join/cleanup behavior |
| --- | --- | --- |
| PipeWire stream worker | Stream shutdown flag and mainloop wake channel | Joined by the async capture monitor or explicit service shutdown. |
| PipeWire monitor task | Service shutdown `Notify`; portal phase is bounded | Main awaits it before tearing down streams. |
| Demand-driven process and rclone monitors | Their control channel closes when the owning UI state is dropped | Worker exits after its current scan; entry points currently do not return join handles. |
| Network monitor | `NetworkMonitor` drop sets a stop flag and unparks the thread | Drop does not join; the worker exits after its current bounded sample. |
| Mounted-volume monitor | Monitor drop sets a stop flag and unparks the worker | Deliberately not joined because `statvfs` on remote filesystems may block; channel closure also stops future sends. |
| Desktop file scanner and system/audio/Bluetooth/background-app monitors | Receiver/action channel closure or process exit, depending on worker | Several entry points detach their `JoinHandle`; verify their local loop exit conditions before adding joins. |
| Tokio-backed tray/Unity listeners | Runtime thread and listener futures | Runtime is process-scoped today; explicit coordinated cancellation is a remaining lifecycle limitation. |
| UI timers and periodic async intervals | Event-loop scheduling or task cancellation | No dedicated OS thread; shutdown is cancellation of the owning loop/task. |

The listed non-joined workers are known lifecycle exceptions, not evidence that
they always leak: most observe closed channels or stop flags and exit. A future
full worker-owner refactor should return handles from their spawn APIs and join
them during an orderly shutdown, while preserving the mounted-volume exception
for potentially blocking remote-filesystem calls. Avoid joining a worker on the
Wayland thread.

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

Use for: D-Bus results and system-monitor snapshots. PipeWire frame payloads
currently use shared per-stream state plus an `eventfd` wakeup, not this example
channel path; the monitor uses Tokio `Notify` for probes.

### Pattern 2: Shared State with Mutex

```rust
let shared = Arc::new(parking_lot::Mutex::new(SharedState::default()));
```

Use for: State read/written across capture workers, the portal monitor, and the
Wayland thread, such as capture metadata and copied frame references. Never put
borrowed PipeWire buffer pointers into shared state.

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
