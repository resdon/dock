# Video Frame Contract

**Status:** M1 type scaffolding and structural validation exist in
`wgpu-api/src/video.rs`; the application still uses its existing CPU-copy path.
There is no capture adapter, release broker, or PipeWire DMA-BUF importer yet.

This contract defines the boundary between PipeWire capture and renderer-owned
video resources. It applies to window, screen, camera, and other PipeWire video
sources. It does not describe Dock's separate wgpu-to-Wayland DMA-BUF output
path.

Related decisions and current implementation:

- [ADR-001: Renderer Ownership](../decisions/001-renderer-ownership.md)
- [ADR-004: Video Buffer Lifetime](../decisions/004-video-buffer-lifetime.md)
- [ADR-010: Unified Video Frame Import Boundary](../decisions/010-video-frame-import-boundary.md)
- [PipeWire architecture](../architecture/pipewire.md)
- [PipeWire/Vulkan implementation milestones](../architecture/pipewire-vulkan-wgpu-milestones.md)

## Current implementation boundary

`src/services/pipewire_capture.rs` owns portal sessions, PipeWire streams, and
the process callback; `src/services/capture/frame.rs` validates negotiated
packed RGB chunk geometry and copies visible rows into CPU-owned storage before
the service publishes frame data. The application requests mapped buffers but
does not currently pin an explicit SPA buffer data type. This is a mapped
CPU-copy path, not a guarantee of `SPA_DATA_MemPtr`/SHM negotiation. The
borrowed PipeWire buffer does not cross
the callback boundary. The application renderer uploads selected copied frames
and owns resulting GPU textures.

`wgpu-api/src/video.rs` contains the legacy `VideoFrame`/`FrameBuffer` path and
the additive `UnifiedVideoFrame` scaffolding. `FrameBufferSource::DmaBuf` and
`FrameBuffer::dma_buf` only represent a duplicated descriptor; neither is
connected to the application capture callback or implements PipeWire DMA-BUF
import. The normalized types validate their metadata and owned-memory bounds,
including CPU shared-memory ranges and DMA-BUF FD-table indices, but they are
not claims about current runtime behavior.

## Normalized frame representation

The boundary uses metadata independent of PipeWire, SPA, Vulkan, and wgpu
implementation types:

| Concept | Required meaning |
|---|---|
| `SourceId` | `CaptureSourceId`, a stable logical source identity independent of a transient PipeWire node ID. |
| `FrameDescriptor` | `UnifiedFrameDescriptor` holds generation, dimensions, pixel format, plane layouts, crop/orientation, and available color metadata. `UnifiedVideoFrame` adds source identity/kind, sequence, and timestamp with clock domain. |
| `PixelFormat` | `UnifiedPixelFormat` distinguishes packed and multi-plane layouts. Unknown values remain explicit; they are never guessed. |
| `PlaneLayout` | `PlaneLayout` gives byte offset, accessible span, stride, visible bytes per row, row count, and backing-object index. Checked arithmetic validates the visible span before access. Format-specific chroma semantics remain the importer's responsibility. |
| `FrameMemory` | `UnifiedFrameMemory` owns CPU bytes or DMA-BUF descriptors. It contains no borrowed PipeWire/SPA slice and is intentionally not `Clone`. |
| `BufferToken` | Opaque capture-owner identity used to route a release request back to the PipeWire-owning context. It is not a raw `pw_buffer` pointer. |
| `GpuCompletion` | Opaque renderer-produced completion signal indicating that GPU reads for a submitted frame have completed. It is not a wgpu or Vulkan type in the public contract. |
| `FrameLease` | `FrameLease` is currently an interface only; a future adapter must carry its implementation alongside the frame and route release to the PipeWire owner after completion. No concrete lease/broker is implemented yet. |

`PlaneLayout` describes storage, not a promise that a plane can be CPU-mapped.
DMA-BUF offsets, strides, modifiers, and per-plane descriptor relationships
must be retained as negotiated metadata and validated by the importer. Color
range, matrix, transfer function, and primaries are explicit when supplied;
YUV conversion must not infer them from pixel format alone. Any SDR default for
missing metadata must be documented and tested before enabling that format.

## Ownership and lifetime

1. The capture backend owns the PipeWire loop, stream, and producer buffer pool.
   A process callback may inspect a borrowed buffer only while that callback is
   active.
2. The current CPU-copy path validates/copies its supported rows and returns the
   producer buffer promptly. The new normalized validator checks declared plane
   geometry and, for owned shared-memory payloads, the backing byte range; the
   current capture callback does not yet construct these normalized types.
3. A DMA-BUF path may be selected only after the producer and renderer agree on
   data type, format, modifier, plane layout, and synchronization requirements.
   The capture owner retains the producer buffer lease until the renderer reports
   `GpuCompletion`, then returns it on the PipeWire-owning context.
4. Duplicating an FD does not by itself make the producer's image immutable or
   make re-queueing safe. The producer buffer must not be reused while a GPU read
   can still access it.
5. In-flight DMA-BUF leases and release/completion queues are bounded. The render
   thread never waits synchronously for a GPU fence or PipeWire callback. When a
   safe completion path is unavailable, use the CPU-copy fallback.
6. Only the renderer/importer may create, import, cache, or destroy GPU
   resources. Capture code passes normalized descriptors and owned memory; it
   does not receive wgpu objects.

The existing latest-frame policy remains: stale frames may be dropped before
GPU submission, and there is no unbounded per-source queue. A frame already
submitted for GPU access cannot be released or overwritten until its completion
signal is processed.

## Capability negotiation and fallback

Negotiation is capability-driven. The selected path is recorded with a reason;
failure of an optional import path must not silently corrupt frame layout or
prevent use of a supported fallback.

| Producer offer / consumer capability | Path | Current status and fallback |
|---|---|---|
| Packed `BGRx`, `BGRA`, `RGBA`, or `RGB` in memory that PipeWire maps for the callback | Validate, copy, and upload through the renderer | Current application path. Dock does not constrain the SPA buffer data type to SHM. Invalid/truncated chunks are dropped; no borrowed slice escapes. |
| Single-plane DMA-BUF with supported DRM format/modifier and synchronization | Renderer-owned Vulkan import, with a retained frame lease through GPU completion | Not implemented. Until M4/M6, request a supported SHM format; otherwise report the source unsupported. |
| Multi-plane or packed YUV such as `NV12`, `P010`, `I420`/`YV12`, `NV16`, `YUY2`, or `UYVY` | Explicit planes/packing and color metadata, then renderer-owned conversion | Not implemented in the application pipeline. Until M5, negotiate supported packed RGB or reject with a diagnostic. |
| Unknown format, invalid plane geometry, unsupported modifier, or unavailable synchronization | No unsafe import or guessed conversion | Drop the frame and renegotiate a supported SHM format when possible; otherwise fail that stream recoverably. |

| Metadata/capability | Current behavior | Target requirement |
|---|---|---|
| DRM format and modifier | The capture service does not advertise an import modifier list. | Import only an explicitly supported format/modifier pair; never guess or silently reinterpret it. |
| Color range, matrix, transfer, and primaries | Packed RGB bytes are copied; the current preview path does not negotiate or apply a separate color description. | Preserve supplied metadata; YUV conversion must use it or a documented, tested SDR default. |
| Window source | Active portal-backed window-list preview path. | Normalize each source through the same descriptor contract. |
| Monitor source | The portal request includes monitor source type, but the current chooser/binding/consumer flow is window-preview focused. | Support only when a monitor consumer and its lifecycle are implemented and tested. |
| Camera or arbitrary PipeWire node | Not exposed by the current application capture service. | Add only through an explicit source adapter; do not treat any node as a supported camera automatically. |

The negotiated CPU-copy path is mandatory and must remain usable when Vulkan
external-memory extensions, modifiers, or synchronization are unavailable.
Where a producer offers SHM, use it for the fallback; the current mapped CPU
path does not prove that Dock requested a specific SHM SPA data type. Vulkan is
the renderer backend for this pipeline; this does not authorize direct wgpu
resource creation in the capture subsystem. The existing output DMA-BUF
exporter is a different direction and does not satisfy any input-import
capability.

## Threading and errors

- PipeWire callbacks remain on their owning PipeWire loop and perform bounded
  validation/copy work only. Portal calls, renderer calls, and blocking waits do
  not run in the callback.
- Frame publication and completion/release routing use bounded, thread-safe
  messages or equivalent owner-managed state. Lock contention may drop a frame,
  but must not block Wayland dispatch indefinitely.
- The renderer owns GPU import/upload and resource retirement. The capture owner
  processes release tokens on its own context after completion.
- Negotiation changes increment a source generation. Consumers reject stale
  frames whose generation does not match the current negotiated source.
- Import, validation, or synchronization failure is recoverable: record the
  source, format/modifier, selected path, and fallback reason; prefer the SHM
  path when it can be negotiated.

## Migration boundary

M0 records this contract and the current baseline. M1's normalized metadata,
structural validation, and importer interface scaffolding now exist, but
capture-to-frame adaptation and a concrete release broker remain pending. Later
milestones may add DMA-BUF import or YUV conversion only behind renderer-owned
interfaces and with the fallback and lifetime guarantees above. See the
[milestone tracker](../architecture/pipewire-vulkan-wgpu-milestones.md) for
verification gates.

The proposed transport extraction adds a planned `pipewire-api` workspace
member; it does not change this contract's ownership rules. That crate must
return owned, transport-neutral frame data and must not depend on `wgpu-api`.
Dock's capture coordinator owns portal/window policy and adapts the returned
frame to the renderer-facing types. This boundary is not implemented yet; the
current application continues to use the CPU-copy path in
`src/services/pipewire_capture.rs`.