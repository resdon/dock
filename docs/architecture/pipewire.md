# PipeWire Window Capture and Video Architecture

## Purpose and scope

Dock uses PipeWire through the XDG Desktop Portal ScreenCast interface to provide
live window previews in the main dock's window-list popup. This page describes
the implementation that is active in the application, the separate reusable
video API in `wgpu-api`, ownership and recovery rules, and the current limits of
the capture path.

The application can maintain multiple window capture streams. Capture workers
continue draining PipeWire while the popup is closed, but they retain only a
small preview snapshot for inactive windows. Only the selected preview retains
and publishes full-resolution frames while the popup is visible.

## Code and ownership map

| Component | Responsibility | Owns / does not own |
|---|---|---|
| `src/main.rs` | Creates the capture service, connects to the session portal unless capture is disabled, and starts initialization and monitoring tasks. | Holds the application-level service; does not process PipeWire buffers. |
| `src/services/pipewire_capture.rs` | Dock capture orchestration, per-node PipeWire workers, negotiated-format adoption/readiness, stream/window bindings, snapshots, monitoring, and recovery. | Owns worker threads and their PipeWire streams; invokes internal portal and frame-copy helpers. |
| `pipewire-api/src/lib.rs`, `pipewire-api/src/negotiation.rs`, `pipewire-api/src/stream.rs` | Defines renderer-neutral frame copying, raw-video SPA format-offer serialization/parsing, stream config/state/error contracts, and a nonblocking one-slot latest-frame store. | Copies borrowed mapped bytes into owned data and serializes/parses the offer; it currently owns no PipeWire worker or connection, and the stream contracts are not wired to live capture. |
| `src/services/capture/frame.rs` | Adapts SPA packed-format/crop metadata to `pipewire-api` and trims uniform black borders to preserve current preview behavior. | Receives borrowed bytes only for the duration of the callback; returns owned frame bytes and dimensions. |
| `src/services/capture/matching.rs` | Pure title normalization and ordered candidate matching, including portal-hash removal, app-ID filtering, exclusions, and stable-window binding checks. | Receives a read-only candidate snapshot; owns no locks, streams, or PipeWire state. |
| `src/services/capture/preview_policy.rs` | Pure decisions for selected full-resolution frame processing and inactive snapshot refresh cadence. | Owns no streams or buffers; worker lifecycle and recovery remain in the capture service. |
| `src/services/capture/portal.rs` | Creates/selects/starts ScreenCast requests, opens the portal PipeWire remote, and validates portal stream dimensions. | Owns portal protocol call details and response decoding; returns owned FDs/plain metadata and does not own capture workers. |
| `src/services/capture/session.rs` | Restore-token persistence, bounded portal-session close operation, and de-duplication of sessions no longer used by active streams. | Receives owned session paths; it does not create sessions or own capture policy. |
| `src/app/window_list.rs` | Selects the hovered row, requests frame data, lays out the preview, and invalidates rendering when the selected stream changes. | Consumes copied frame data; does not own portal sessions or PipeWire buffers. |
| Renderer / window-list draw path | Uploads a CPU-owned frame or snapshot to the application renderer's texture path. | Owns GPU resources; does not own a portal session or borrowed PipeWire buffer. |
| `wgpu-api/src/video.rs` | Reusable video stream/frame abstractions, normalized frame validation, and importer interface scaffolding. | Does not implement this application's XDG portal session orchestration or a live PipeWire DMA-BUF importer. |
| `src/render/dmabuf_export.rs` | Exports Dock-rendered buffers for Wayland presentation. | This is wgpu-to-Wayland export, not PipeWire-to-wgpu capture import. |

The six `src/services/capture/` modules are Dock-internal policy and portal
helpers. `pipewire-api/` is now a root-workspace crate containing a
renderer-neutral owned-frame contract, validated mapped-buffer copy, raw-video
SPA format-offer serialization/parsing, typed stream configuration and
state/error vocabulary, and a nonblocking bounded latest-frame slot. The stream contracts
are not wired to the active workers; the crate does not yet own PipeWire
initialization, streams, or worker threads. The root application still uses
the `pipewire` crate directly for worker operations. `pipewire-sys` and
`libspa-sys` are lower-level transitive bindings, not direct dependencies of
Dock source; the capture service uses the safe `pipewire`/SPA Rust APIs.
`wgpu-api` is a separate Cargo graph and does not own the application's portal
session lifecycle.

### Staged crate boundary (partially implemented)

`pipewire-api/` is a root-workspace member, and its owned-frame copy and
raw-video format offer and parser are used by Dock's worker code. The larger
transport extraction is not complete: Dock still owns PipeWire runtime
initialization, remote connections, stream workers, negotiation callbacks,
and low-level stream-state handling. The next migration work must move those
responsibilities while keeping XDG Desktop Portal integration and Dock-specific capture policy in
`src/services/capture/`. The crate must not depend on `zbus`, Wayland, Dock
window/application types, or `wgpu-api`. Portal sessions and permissions remain
Dock-owned; the coordinator will transfer an owned remote-FD handle and node ID
to the transport and coordinate session closure after streams stop.

The boundary remains CPU-copy and returns owned, renderer-neutral frame data.
Dock adapts that frame to its preview state and renderer-facing types, so the
crate does not acquire a renderer dependency. Preserve the current service
façade and preview behavior during staged delegation. See the
[migration milestones](pipewire-vulkan-wgpu-milestones.md) for shutdown,
backpressure, validation, and performance gates.

The repository-root `pipewire-shared-frame.patch` is a tracked historical patch
for changing frame payloads from `Vec<u8>` to `Arc<[u8]>`. The current service
already uses copied `Arc<[u8]>` frame payloads, so this patch is not part of the
build or an unapplied requirement; do not apply it over current source.

## End-to-end data flow

```mermaid
flowchart LR
    W[Wayland toplevel events and stable IDs] --> M[Tokio capture monitor]
    M --> P[XDG ScreenCast portal over session D-Bus]
    P --> C[CreateSession / SelectSources / Start]
    C --> N[PipeWire node ID and portal remote FD]
    N --> T[One PipeWire worker thread per captured node]
    T --> B[Borrowed SPA buffer and negotiated VideoInfoRaw]
    B --> X[Validate crop, offset and stride; copy packed CPU pixels]
    X --> S{Popup open and stream selected?}
    S -->|Yes| F[Latest full-resolution CPU frame]
    S -->|No| I[At most one downscaled RGBA snapshot per second]
    F --> R[Shared frame state and eventfd wakeup]
    I --> R
    R --> U[Window-list preview and renderer texture upload]
    U --> G[wgpu presentation through Wayland]
```

The diagram represents two separate lifetimes: portal/stream resources are
long-lived and managed by the capture service, while each `pw_buffer` is
borrowed only during its callback. No borrowed pointer or buffer is passed to
the renderer.

## Portal and capture-session lifecycle

The portal flow is D-Bus request/response based; it is not a single generic
`Open()` call:

1. `CreateSession` creates a portal session and returns an object path.
2. `SelectSources` sets `types = 3` (monitor source type `1` plus window source
   type `2`), allows multiple sources, hides the cursor, and requests persistent
   permission with `persist_mode = 2` where the backend supports it. The
   configured chooser currently emits one selected window line per invocation;
   the monitor manages window captures through repeated capture operations.
3. `Start` returns the selected stream tuples, including PipeWire node IDs and
   optional size metadata. Each request waits for the portal's `Response`
   signal with a timeout.
4. `OpenPipeWireRemote` returns a file descriptor for the session's PipeWire
   remote. Dock clones an owned FD for each stream worker that needs it.
5. A portal session remains open while at least one active worker refers to it.
   Probe-only sessions, empty results, failed attempts, and sessions whose last
   worker has been shut down are closed with the portal `Session.Close` method.

Each monitor inventory pass first writes chooser index `0` and runs a complete
`CreateSession`/`SelectSources`/`Start` probe, because the configured chooser is
invoked by `Start`. The returned probe node/FD is discarded and the probe
session is closed; after a 300 ms delay the monitor reads the titles written by
the chooser, then issues per-window capture requests for uncovered entries.
The probe phase has a 15-second timeout. If it times out, the monitor proceeds
with the existing chooser file, which may be stale; it does not wait forever on
the portal.

Dock's chooser integration is project-specific rather than part of the portal
protocol. `chooser-all.sh` is intended for the `xdg-desktop-portal-wlr`
`chooser_cmd` hook; it is not a generic portal extension. It reads the requested
index from `/tmp/chooser-index.txt`, writes the enumerated window titles to
`/tmp/chooser-windows.txt`, writes the selected title to
`/tmp/chooser-selected-title.txt`, and emits the chosen window line to the
portal on stdout. It also appends its diagnostic records to
`/tmp/chooser-debug.log`. The monitor uses the resulting portal stream data to
bind windows and retry sources that were not captured on a prior pass. Do not
treat these temporary files as a stable external API.

The portal owns authorization and source selection. A stored restore token may
be passed back to `SelectSources`; some backends instead persist permission
internally and return no token. The first request can require user interaction.
Portal behavior and available capture sources vary by backend/compositor.

### Service shutdown and health

`PipewireCaptureService` exposes a `ServiceHealth` snapshot with `Stopped`,
`Running`, or `Failed` plus the last terminal initialization error. Completing
initialization marks it running; an initialization error is logged and records
`Failed`. A later completed monitor portal phase clears the old error. `Running`
means the service loop is active, not that every window has a usable stream or
that frames are advancing. Individual stream errors are recovered by removing
and recapturing that stream while the service remains available.

The main event loop owns the capture tasks. On orderly exit it requests monitor
shutdown, aborts and awaits unfinished initial capture, awaits the monitor
(which can be inside a 15-second portal probe), signals all stream workers, and
joins them through Tokio's blocking pool rather than on the Wayland thread. It
then closes each still-retained portal session, with a three-second timeout per
session, and clears frame state. `Drop` signals remaining stream workers as a
best-effort fallback; it cannot await joins or perform portal D-Bus cleanup, so
the explicit async shutdown path is required for orderly application exit.

The lifecycle test uses a channel-backed worker to verify stop signaling, join,
and `Running → Failed → Running → Stopped` transitions without requiring a live
PipeWire daemon. It validates cleanup mechanics, not portal recovery or actual
compositor disconnect behavior.

## Stream threads, negotiation, and frame ownership

Each returned PipeWire node is handled by a dedicated `std::thread` with its
own PipeWire main loop, context, core connection, and input stream. Portal D-Bus
calls and the monitor run as Tokio tasks; they are not executed inside the
PipeWire process callback. The Wayland event loop and all renderer operations
remain on the application thread.

The capture stream requests raw video in `BGRx`, `BGRA`, `RGBA`, or `RGB`; it
prefers the portal-reported stream size and otherwise starts with a 1920×1080
preference. The SPA size range permits up to 7680×4320, and the requested frame
rate range has an upper bound of 75 fps. These are negotiation preferences and
bounds, not promises: always use the negotiated `VideoInfoRaw` dimensions and
format when interpreting a buffer.

For every process callback:

1. Read the negotiated format and buffer chunk metadata.
2. Validate the buffer size, pixel dimensions, row stride, and optional
   `SPA_META_VideoCrop` rectangle. An invalid crop is ignored; an invalid or
   truncated chunk is discarded rather than read out of bounds.
3. Honor the chunk's byte offset and row stride, then copy the visible rows to
   tightly packed CPU-owned storage. RGB uses three bytes per pixel; the
   supported packed formats otherwise use four.
4. Remove consecutive outer rows/columns that are exactly black in RGB; the
   padding/alpha byte is ignored. All-black images remain intact. This is a
   compatibility normalization step, not a general-purpose content crop.
5. Publish the copied bytes or release the buffer without retaining any
   PipeWire-owned memory beyond the callback.

When a window-list row is selected and its popup is open, its latest full-size
packed source frame is retained. Other streams seed a CPU-owned RGBA preview
snapshot from their first usable buffer and refresh it no more than once per
second; buffers between refreshes are drained without copying. A snapshot is
scaled so neither output dimension exceeds 320 pixels. Deselecting a stream
updates its snapshot from its last available full-size frame, then clears the
full-size payload and conversion cache. Closing the popup clears full-size
payloads but retains snapshots and dimensions for quicker reopening.

The scale cap for conversion of the selected preview is configured by
`pipewire_scale_factor` in Dock's `config.json`, defaulting to `1.0` and clamped
to `[0.01, 1.0]`. It is an upper bound; the preview's display area can require
additional scaling. Source frames are in negotiated pixel coordinates, while
the popup layout and output scale determine the destination rectangle.

## Rendering wakeup and synchronization

Frame bytes are held in `Arc<[u8]>` behind short-lived shared-state locks. A
generation counter identifies new frame/snapshot content so the draw path can
avoid redundant conversions and uploads. The stream worker never waits on the
Wayland thread to render. For a selected live preview, it writes to a
nonblocking `eventfd`; the main event loop watches this descriptor alongside
the Wayland connection and schedules a redraw. If eventfd creation fails, the
popup path uses a short polling timeout instead. Contended locks may cause an
individual frame to be skipped; they must not block drawing indefinitely.

The renderer receives CPU-owned pixels and owns any uploaded wgpu textures. The
current application capture path is CPU-copy plus GPU upload. `wgpu-api` has
legacy `FrameBufferSource::DmaBuf`/`FrameBuffer::dma_buf` placeholders and
additive normalized descriptor/lease/importer scaffolding; none is connected to
the capture service or imports PipeWire DMA-BUF frames.

The normalized descriptor, plane-layout, ownership, and future lease rules are
specified in the [video frame contract](../contracts/video-frame.md), with the
import/fallback boundary recorded in [ADR-010](../decisions/010-video-frame-import-boundary.md).
These are migration requirements, not runtime behavior: the current callback
continues to copy packed RGB rows and return the borrowed PipeWire buffer.

## Key Design Decisions

### 1. Stream Lifetime ≠ Frame Lifetime

A stream can outlive a popup and can keep delivering buffers while the popup is
closed. Dock drains those buffers, retaining only an inactive snapshot; the
selected stream's live payload is retained only while its preview is visible.
This bounds retained CPU image data without requiring portal sessions to be
recreated on every hover change.

### 2. Latest-Frame Policy

There is no unbounded per-stream frame queue. The selected stream publishes its
latest copied frame, replacing obsolete content rather than adding latency.
Inactive streams are drained and sampled for their snapshot at a bounded rate.

### 3. Explicit ownership boundaries

The capture callback owns the borrowed PipeWire buffer only for callback
duration. It copies validated, tightly packed pixels into an `Arc<[u8]>` before
publishing them. The application service owns stream workers and portal-session
references; renderer code owns GPU textures. Neither the Wayland thread nor the
renderer retains a PipeWire buffer or closes a stream's portal session.

### 4. Monitor and recovery

The Tokio monitor reacts immediately to new-window and terminal-stream probe
notifications, and also performs periodic portal probes so a temporarily
omitted window can be retried. Its initial periodic timeout is one second; it
retries every three seconds while windows remain unbound and backs off to ten
seconds when all known windows are bound. A separate five-second health-check
interval checks the selected stream for silence.

The selected-stream watchdog requires evidence of sustained delivery: buffers
must have arrived over at least five seconds, then the selected stream must
deliver none for 15 seconds. It runs only while the window-list popup is open.
It does not classify `Paused` as a failure, does not restart a stream that never
proved ongoing activity, and cannot detect unusable frames that continue to
arrive. This is a recovery heuristic, not a guarantee of uninterrupted capture.

An `Error` state, or `Unconnected` after successful format negotiation, requests
worker shutdown and wakes the monitor. The monitor waits for the worker to exit,
removes it, and recaptures the window only if the portal still lists that
window. A worker that exits before negotiation is discovered by a later monitor
cycle. `src/recovery/capture_recovery.rs` is a separate, currently unintegrated
recovery abstraction; do not treat its retry results as the active capture
recovery implementation.

Portal/backend failures are a different layer. For example, a portal log such
as `buffer constraint mismatch` means a usable frame may never reach Dock; the
Dock watchdog cannot repair backend negotiation or screencopy failures. Record
the portal backend/version and test the same window with a current backend
before assigning the failure to Dock's frame conversion or renderer. See the
[PipeWire capture test and troubleshooting guide](../testing/pipewire-capture.md).

### 5. Texture and generation reuse

Published frames and snapshots increment a stream generation. The render path
uses it to skip duplicate CPU conversion and texture upload work. A renderer
cache miss can still require an upload even when the generation is unchanged.
The application renderer owns the texture lifecycle; this is not a promise that
every backend or resize can reuse a texture without recreation.

### 6. Frame buffer source abstraction

The separate `wgpu-api/src/video.rs` API describes two possible paths:

- **Path A (DMA-BUF)**: Future GPU import from PipeWire-owned DMA-BUF memory.
  This requires format/modifier negotiation, FD lifetime management, Vulkan
  interop, and synchronization with GPU reads.
- **Path B (CPU upload)**: The current application path. Copy data from the
  borrowed SPA buffer to owned CPU memory, then upload pixels through the
  renderer's API.

The generic `FrameBufferSource::DmaBuf` variant and `FrameBuffer::dma_buf`
constructor describe a possible source and its metadata only; constructing the
value does not import a DMA-BUF. The normalized `UnifiedVideoFrame` path validates
metadata and owned memory but has no capture adapter or concrete lease broker.
The root capture service does not use either scaffold.

### 7. DMA-BUF import notes for future work

The following is design guidance, not a description of a working Dock capture
path. Before implementing Path A, follow the
[PipeWire DMA-BUF sharing procedure](https://docs.pipewire.org/devel/page_dma_buf.html)
and the wgpu/Vulkan backend's external-memory constraints.

#### 7.1. What is DMA-BUF?

A DMA-BUF is a Linux kernel file descriptor that represents shared memory, typically GPU-accessible memory. PipeWire uses `SPA_DATA_DmaBuf` to share video frames via DMA-BUFs between producer (screen capture) and consumer (Dock).

#### 7.2. Capability negotiation

Before any DMA-BUF frames flow, both producer and consumer must negotiate capabilities:

**For Consumers (Dock as consumer of screen capture):**

1. Query the list of all supported DRM format modifiers from your graphics API (Vulkan via wgpu).
2. Add a `SPA_FORMAT_VIDEO_modifier` property to the first stream parameter with flags `SPA_POD_PROP_FLAG_MANDATORY | SPA_POD_PROP_FLAG_DONT_FIXATE`.
3. The value should be a `SPA_CHOICE_Enum` containing one `long` choice per supported modifier, plus `DRM_FORMAT_MOD_INVALID` if the graphics API supports modifier-less buffers.
4. The second stream parameter should **not** contain any `SPA_FORMAT_VIDEO_modifier` property.
5. To prioritize DMA-BUFs, place `SPA_PARAM_EnumFormat` entries containing modifiers first when emitting them to PipeWire.

**For Producers:**

- The producer fixates onto a single format-modifier pair from the announced capabilities.
- The producer checks if all clients announce sufficient capabilities, or falls back to shared memory buffers when possible.

#### 7.3. DMA-BUF mapping warning

Most DMA-BUFs **cannot** be treated like shared memory:

- DMA-BUFs from discrete GPUs may not be mappable to CPU memory.
- Accessing an unmappable DMA-BUF via `mmap()` will fail.
- Always check the buffer's modifier and device ID before attempting CPU access.
- Use GPU-side imports (Vulkan `VK_KHR_external_memory_fd`) instead of CPU mapping.

#### 7.4. Format and modifier handling

**For Consumers:**

- Use `spa_format_video_raw_parse` to extract the format and modifier from the negotiated `SPA_PARAM_Format`.

**For Producers:**

- Handle three cases: modifier-less API only, modifier-aware API only, or both.
- If a producer only supports modifier-less buffers, it can omit `SPA_POD_PROP_FLAG_DONT_FIXATE`.

#### 7.5. v4l2 special case

For camera feeds from v4l2 exported as DMA-BUFs:

- Neither producer nor consumer should announce a modifier.
- Both should include `1 << SPA_DATA_DmaBuf` in the `SPA_PARAM_BUFFERS_dataType` property.
- The producer must choose DMA-BUF as the buffer type in the `add_buffer` event if it can guarantee the buffer is mmapable.
- v4l2 uses planar buffers without modifiers, hence this special case.

#### 7.6. Current implementation status

The Dock currently uses **Path B (CPU upload)** for window previews. Existing
scaffolding consists of:

- `FrameBufferSource::DmaBuf` enum variant
- `FrameBuffer::dma_buf()` descriptor constructor (no GPU import is performed)
- `FrameBuffer.dma_buf_fd` and `dma_buf_modifier` fields
- `UnifiedFrameDescriptor`, `UnifiedFrameMemory`, and `DmaBufFdHandle` with
  metadata/bounds validation
- `FrameLease` and `ExternalFrameImporter` interfaces, without concrete runtime
  implementations

The `src/render/dmabuf_export.rs` module implements DMA-BUF **export** for wgpu → Wayland surfaces (dock rendering), which is a different direction than the DMA-BUF **import** needed for PipeWire → wgpu (video capture).

## Frame processing, rendering, and diagnostics

When built with `cpu-profiler`, the CPU profile reports PipeWire buffer acquisition,
copy/packing and crop normalization, RGBA conversion, frame publication to shared
state, and frame reads delivered to the UI/render path as separate exclusive
scopes. Conversion is measured on RGBA cache misses, when a stream's bounded
inactive preview snapshot is created or refreshed, or when the cache cannot be
read; direct BGRx/BGRA delivery is accounted for by the delivery scope.

Window-list preview layout uses delivered-frame dimensions and preserves source
aspect ratio. Negotiated dimensions alone do not create an empty preview block.
The selected full-size frame or an inactive thumbnail can provide preview
geometry; retained dimensions are used without CPU pixels only while a matching
renderer texture exists. If the renderer cache is missing, the upload is retried
even when the generation is unchanged. Diagnostics compare source and displayed
image aspect ratios with a 1% tolerance and report a genuine drawable-texture
distortion once per changed signature rather than once per render.

Set `DOCK_PIPEWIRE_DEBUG=1` when launching Dock to print `[PIPEWIRE-DEBUG]`
messages to stderr. Diagnostics include negotiated stream format/size, sampled
buffer chunk offset/size/stride and crop metadata, packed dimensions and
generation, selected-stream changes, preview geometry, frame-fetch and
texture-cache decisions, and popup render failures. Repeated popup state is
rate-limited to a transition or one sample every two seconds. Ordinary runs are
quiet unless this variable is present. See
[`docs/testing/pipewire-capture.md`](../testing/pipewire-capture.md) for a
failure-isolation checklist.

## Important types

| Type | Location | Purpose |
|---|---|---|
| `PipewireCaptureService` | `src/services/pipewire_capture.rs` | Shared application capture/session/stream state. |
| `StreamFrameData` | `src/services/pipewire_capture.rs` | Per-node CPU frame/snapshot, generation, format, and worker lifecycle data. |
| `CaptureState` | `src/services/pipewire_capture.rs` | Current node IDs, portal titles, and stream count for monitoring. |
| `VideoManager`, `VideoStream`, `FrameBuffer`, `FrameBufferSource` | `wgpu-api/src/video.rs` | Reusable video API types; not the portal/session owner for the application window list. |
| `UnifiedVideoFrame`, `UnifiedFrameDescriptor`, `PlaneLayout` | `wgpu-api/src/video.rs` | M1 metadata and structural-validation scaffolding; not yet constructed by the live capture path. |

## Video Formats

| Format | Description |
|--------|-------------|
| `BGRx` | 24-bit BGR + 1 padding (common PipeWire format) |
| `BGRA` | 32-bit BGRA |
| `RGB` | 24-bit RGB |
| `RGBA` | 32-bit RGBA |

The root capture service packs these negotiated formats and converts to RGBA
when a preview needs a scaled conversion or inactive snapshot. BGRx/BGRA can be
delivered in their packed source format for renderer upload; RGB output receives
opaque alpha during RGBA conversion.

## Coordinate Space

- **Video frames**: Native pixel coordinates (width × height of the stream)
- **Rendering**: Logical pixels (scaled to fit the video node's bounds)
- **Fit modes**: `VideoFitMode` controls how video fills its container (fill, contain, cover, etc.)

## Invariants

1. **Borrowed PipeWire data does not escape its callback.** Copy validated pixels before publishing them.
2. **Stream lifetime is separate from preview-frame lifetime.** Inactive streams retain a downscaled snapshot, not an unbounded full-frame queue.
3. **The service owns streams and portal sessions; the renderer owns GPU textures.** Do not move resource lifetime responsibility across that boundary.
4. **Monitor work must not block drawing.** Shared-state locks are bounded/nonblocking on the hot frame and UI paths; skipped frames are preferable to a frozen Wayland thread.
5. **Treat capture import and surface export as different directions.** `dmabuf_export.rs` does not implement PipeWire DMA-BUF import.

## Dependencies

- **Application capture**: `pipewire`, `zbus`, `tokio`, `parking_lot`, and root renderer APIs.
- **Low-level bindings**: `pipewire-sys` and `libspa-sys` are transitive dependencies of `pipewire` in the root graph.
- **Reusable video API**: `wgpu-api/src/video.rs` depends on the crate's texture, geometry, and color types; it is in the separately locked `wgpu-api` graph.

## Memory Estimation

For a rough CPU payload estimate, a packed frame is approximately
`width × height × bytes_per_pixel`, plus allocator and metadata overhead. An
inactive stream retains at most one RGBA snapshot whose width and height are
each capped at 320 pixels; the selected visible stream may additionally retain
its latest full-size packed frame. This does not include renderer textures,
other application caches, allocator overhead, or actual VRAM residency. Use
[`docs/testing/pipewire-capture.md`](../testing/pipewire-capture.md) and
[`docs/testing/profiling.md`](../testing/profiling.md) for measured process
memory/CPU validation rather than treating this payload estimate as a process
budget.

## Safe to Modify

- Adding new fit modes to the reusable video API
- Adding stream statistics that do not alter capture-buffer ownership

## Requires Caution

- Adding/changing negotiated video formats or pixel conversion
- Optimizing frame acquisition, crop/stride handling, or frame discard policy
- Changing buffer acquire/release logic
- Modifying texture upload path
- Altering portal-session or stream lifecycle management
- Implementing PipeWire DMA-BUF import (not part of the current capture path)

## Related documentation

- [PipeWire dependency and portal reference](../reference/pipewire.md)
- [PipeWire capture testing and troubleshooting](../testing/pipewire-capture.md)
- [Thread ownership](threading.md)
- [Memory and resource lifetime](memory.md)
- [PipeWire/Vulkan/wgpu future milestones](pipewire-vulkan-wgpu-milestones.md)
