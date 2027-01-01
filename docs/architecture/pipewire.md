# PipeWire Video Architecture

## Purpose

The video module provides PipeWire stream management, frame acquisition, and GPU texture uploads. It is designed for the dock's use case: ~20 independent video streams where only one is rendered at a time.

## Location

`wgpu-api/src/video.rs` (~1900 lines)

## Architecture

```mermaid
flowchart TD
    subgraph PipeWire["PipeWire Streams"]
        S1[Stream 1] --> F1[Frame buffer]
        S2[Stream 2] --> F2[Frame buffer]
        SN[Stream N] --> FN[Frame buffer]
    end

    subgraph VideoManager["VideoManager"]
        F1 --> AC{Active stream?}
        F2 --> AC
        FN --> AC
        AC -->|Yes| LF[Latest-frame policy]
        AC -->|No| ID[Ignore]
        LF --> FA[Frame acquisition]
        FA --> FC[Format conversion]
        FC --> BR[Buffer release]
    end

    subgraph GPU["GPU Upload"]
        BR --> TU[Texture upload]
        TU --> TR{Texture exists?}
        TR -->|Yes| RU[Reuse texture]
        TR -->|No| CT[Create texture]
        RU --> VT[Video texture cache]
        CT --> VT
    end

    subgraph Scene["Scene Graph"]
        VT --> VN[VideoNode]
        VN --> FM[Fit mode]
    end

    FM --> Render[wgpu Renderer]
```

## Key Design Decisions

### 1. Stream Lifetime ≠ Frame Lifetime

A stream can exist for hours without being rendered. Only the active stream's frames are uploaded to GPU each frame.

### 2. Latest-Frame Policy

When frames arrive faster than they are rendered, only the newest frame is kept. Obsolete frames are immediately discarded to avoid latency buildup.

### 2.1. Application Window-Preview Recovery

The root application capture service in `src/services/pipewire_capture.rs`
tracks monotonic PipeWire buffer-arrival times for each window stream. While
the window-list popup is open, a lightweight watchdog checks the selected
preview every five seconds. It requests the existing portal recapture flow only
after buffers were observed across at least five seconds and then stopped for
15 seconds. This avoids restarting streams that never demonstrated ongoing
activity, such as a static window whose capture source only sends damage
updates. The heuristic addresses silent delivery stalls; it cannot detect a
stream that continues delivering buffers which the renderer cannot use.

Chooser-refresh sessions and failed capture attempts are explicitly closed.
Sessions backing active streams stay open until the last stream using that
session is removed, after its PipeWire worker has been shut down.

Portal-side messages such as `frame capture failed: buffer constraint mismatch`
originate in the compositor portal backend, before Dock receives a usable
frame. Upstream `xdg-desktop-portal-wlr` issue
[#411](https://github.com/emersion/xdg-desktop-portal-wlr/issues/411) reports
first-frame stalls on version `0.8.4`; release `0.9.0` includes further
screencast graph-trigger and buffer-lifetime changes. Dock cannot repair a
backend's internal screencopy/format negotiation failure. Retest with a current
portal backend before attributing remaining capture failures to Dock.

### 3. Texture Reuse

When a stream's dimensions and format haven't changed, the existing GPU texture is reused — no destroy/recreate cycle on stream switch.

### 4. Frame Buffer Source Abstraction

The `FrameBufferSource` enum distinguishes two paths:

- **Path A (DMA-BUF)**: Zero-copy GPU import from PipeWire buffer. Requires Vulkan interop, format/modifier negotiation, and synchronization.
- **Path B (CPU upload)**: Copy frame data to CPU memory, then upload to GPU texture. Simpler, more portable, but more CPU/memory expensive.

The `FrameBuffer` struct holds fields for both paths (`data` for CPU, `dma_buf_fd`/`dma_buf_modifier` for DMA-BUF), allowing the implementation to switch without API changes.

### 5. DMA-BUF Sharing Procedure

When implementing Path A (DMA-BUF GPU sharing), follow the PipeWire DMA-BUF sharing procedure exactly. Reference: [PipeWire DMA-BUF Sharing](https://docs.pipewire.org/devel/page_dma_buf.html).

#### 5.1. What is DMA-BUF?

A DMA-BUF is a Linux kernel file descriptor that represents shared memory, typically GPU-accessible memory. PipeWire uses `SPA_DATA_DmaBuf` to share video frames via DMA-BUFs between producer (screen capture) and consumer (Dock).

#### 5.2. Capability Negotiation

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

#### 5.3. DMA-BUF Mapping Warning

Most DMA-BUFs **cannot** be treated like shared memory:

- DMA-BUFs from discrete GPUs may not be mappable to CPU memory.
- Accessing an unmappable DMA-BUF via `mmap()` will fail.
- Always check the buffer's modifier and device ID before attempting CPU access.
- Use GPU-side imports (Vulkan `VK_KHR_external_memory_fd`) instead of CPU mapping.

#### 5.4. Format and Modifier Handling

**For Consumers:**

- Use `spa_format_video_raw_parse` to extract the format and modifier from the negotiated `SPA_PARAM_Format`.

**For Producers:**

- Handle three cases: modifier-less API only, modifier-aware API only, or both.
- If a producer only supports modifier-less buffers, it can omit `SPA_POD_PROP_FLAG_DONT_FIXATE`.

#### 5.5. v4l2 Special Case

For camera feeds from v4l2 exported as DMA-BUFs:

- Neither producer nor consumer should announce a modifier.
- Both should include `1 << SPA_DATA_DmaBuf` in the `SPA_PARAM_BUFFERS_dataType` property.
- The producer must choose DMA-BUF as the buffer type in the `add_buffer` event if it can guarantee the buffer is mmapable.
- v4l2 uses planar buffers without modifiers, hence this special case.

#### 5.6. Current Implementation Status

The Dock currently uses **Path B (CPU upload)** for all video frames. The DMA-BUF path (Path A) is stubbed in:

- `FrameBufferSource::DmaBuf` enum variant
- `FrameBuffer::dma_buf()` constructor (stub)
- `FrameBuffer.dma_buf_fd` and `dma_buf_modifier` fields

The `src/render/dmabuf_export.rs` module implements DMA-BUF **export** for wgpu → Wayland surfaces (dock rendering), which is a different direction than the DMA-BUF **import** needed for PipeWire → wgpu (video capture).

### 6. Buffer Ownership

PipeWire buffers are returned/released correctly. Never retain a borrowed buffer beyond its valid lifetime unless explicitly acquired or copied safely.

The capture callback requests `SPA_META_VideoCrop`, honors each SPA chunk's data offset and row stride, and stores the validated visible crop as tightly packed CPU-owned pixels. It then trims consecutive outer rows and columns whose RGB channels are all exactly zero; the alpha/padding byte is ignored. An entirely black frame is preserved, and preview dimensions track metadata and detected trimming.

Each SPA format request prefers the size reported for its portal stream, with a 1920×1080 fallback. This portal value is only a negotiation preference; the actual frame dimensions come from PipeWire's negotiated `VideoInfoRaw` format.

When built with `cpu-profiler`, the CPU profile reports PipeWire buffer acquisition,
copy/packing and crop normalization, RGBA conversion, frame publication to shared
state, and frame reads delivered to the UI/render path as separate exclusive
scopes. Conversion is measured on RGBA cache misses, when a stream's bounded
inactive preview snapshot is created or refreshed, or when the cache cannot be
read; direct BGRx/BGRA delivery is accounted for by the delivery scope.

Only the currently hovered preview stream copies full-resolution frames. Each
stream seeds a CPU-owned RGBA snapshot from its first usable buffer. Inactive
streams refresh that snapshot at most once per second whether the window-list
popup is open or closed; buffers between refreshes are drained without copying.
When a stream is deselected, its latest full-resolution frame refreshes the
snapshot before the raw payload and RGBA conversion cache are cleared; snapshot
publication advances the stream generation so the popup invalidates its cached
texture immediately. Snapshots are downscaled so neither dimension exceeds 320
pixels. This keeps inactive previews current while the popup is in use, including
streams that animate or update after their first frame, while bounding retained
CPU image data to one small snapshot per stream plus the selected stream's live
frame. Closing the popup clears live frame and conversion-cache payloads but
keeps snapshots and captured dimensions for responsive reopening; inactive
snapshots continue refreshing once per second.
When a selected stream publishes a full-resolution frame while the popup is
open, its worker signals a nonblocking eventfd shared with the Wayland event
loop. The main loop polls both that descriptor and the Wayland socket, then
invalidates the popup render as soon as the signal arrives; this avoids waiting
for unrelated pointer or window events before displaying the new frame. If the
eventfd cannot be created, the loop uses a short polling timeout while the
window-list popup is open. If a concurrent stream-list update temporarily
prevents the popup from resolving its selected stream index, Dock preserves the
last valid selection instead of disabling frame publication; an explicit
deselection still clears it.
Capture sessions remain alive, and this policy does not guarantee that unrelated
application memory or CPU usage can never grow.

In the root application capture service (`src/services/pipewire_capture.rs`), a
stream entering `Error`, or returning to `Unconnected` after successful format
negotiation, stops its worker and wakes the monitor. The monitor removes only
workers that have exited and recaptures their windows when the portal still
lists them; a `Paused` stream is not treated as a failure. Startup workers that
exit before negotiation are also noticed on the monitor's next retry cycle.

Window-list previews derive the frame block from captured-frame dimensions and preserve the source aspect ratio. Negotiated dimensions alone do not reserve preview space: until a stream has delivered pixels, the preview block is omitted and the window rows start at the top of the popup. The selected full-resolution frame or an inactive stream's retained thumbnail can lay out a preview before its first upload; if no CPU pixels remain, retained dimensions are used only while the matching renderer texture exists. This lets a static preview reappear after hover changes or popup reopen without creating an empty placeholder. If the renderer cache is missing, Dock retries the upload even when the stream generation has not changed. The preview content rectangle, configured border, and RGBA downscale limit use the same physical-pixel dimensions after output scaling; BGRx/BGRA frames keep their source resolution and are GPU-scaled into that rectangle. Aspect diagnostics compare source and displayed-image ratios (with a 1% tolerance), not the image size against its outer block, so expected borders and letterboxing do not generate warnings. A genuine distortion is warned only for a drawable texture, once per stream/signature until it changes or recovers; repeated popup initialization and GPU-render warnings follow the same state-change policy. Opening the popup triggers an immediate monitor probe only when a known window has no stream; periodic retries remain as a fallback without adding continuous portal polling.

Set `DOCK_PIPEWIRE_DEBUG=1` when launching Dock to print `[PIPEWIRE-DEBUG]` messages to stderr. The diagnostics report stream negotiation and periodic captured-buffer metadata (chunk offset/size/stride, crop, packed dimensions, and generation), selected-stream changes, and window-list preview/block geometry, frame-fetch and texture-cache decisions, and popup render failures. Popup state is rate-limited to a transition or one sample every two seconds; ordinary runs remain quiet.

## Key Types

| Type | Purpose |
|------|---------|
| `VideoManager` | Manages all video streams and frame acquisition |
| `VideoStream` | A single PipeWire stream |
| `StreamId` | Opaque stream handle |
| `FrameHandle` | Reference to a single video frame |
| `VideoFrame` | Frame data (pixels, format, timestamp) |
| `VideoTexture` | GPU texture for video rendering |
| `VideoFormat` | Pixel format (BGRx, BGRA, RGB, etc.) |
| `StreamState` | Stream lifecycle state |
| `StreamStats` | Stream statistics (frame count, FPS) |
| `VideoNode` | Scene graph node for video content |
| `FrameBuffer` | Raw frame buffer data |
| `FrameBufferSource` | Frame source path: `DmaBuf` (Path A) or `CpuUpload` (Path B) |

## Video Formats

| Format | Description |
|--------|-------------|
| `BGRx` | 24-bit BGR + 1 padding (common PipeWire format) |
| `BGRA` | 32-bit BGRA |
| `RGB` | 24-bit RGB |
| `RGBA` | 32-bit RGBA |

Conversion functions are provided: `convert_bgfx_to_rgba`, `convert_bgra_to_rgba`, `convert_rgb_to_rgba`.

## Coordinate Space

- **Video frames**: Native pixel coordinates (width × height of the stream)
- **Rendering**: Logical pixels (scaled to fit the video node's bounds)
- **Fit modes**: `VideoFitMode` controls how video fills its container (fill, contain, cover, etc.)

## Invariants

1. **PipeWire buffers must be returned/released promptly.** Never retain a borrowed buffer beyond its valid lifetime.
2. **Only the active stream's frames are uploaded to GPU each frame.** Inactive streams do not consume GPU upload bandwidth.
3. **Stream lifetime ≠ frame lifetime.** A stream can exist without being rendered.
4. **Renderer must not own PipeWire stream lifetimes.** VideoManager owns streams; renderer only consumes textures.
5. **Texture reuse is preferred.** Do not destroy and recreate textures when dimensions/format are unchanged.

## Dependencies

- **Depends on**: `texture` (TextureId, TextureFormat), `geometry` (Size, Rect), `color` (Color)
- **Depended on by**: Application layer, renderer (for video texture rendering)
- **External**: `pipewire`, `pipewire-sys`, `libspa-sys`

## Memory Estimation

Helper functions are provided for estimating VRAM usage:
- `estimate_video_vram(stream_id)` — Estimated GPU memory for a stream
- `estimate_video_memory(stream_id)` — Estimated total memory (CPU + GPU)

## Safe to Modify

- Adding new video format conversions
- Adding new fit modes
- Adding new stream statistics
- Optimizing frame acquisition
- Adding DMA-BUF support (Path A)

## Requires Caution

- Changing buffer acquire/release logic
- Modifying texture upload path
- Altering stream lifecycle management
- Changing frame discard policy
