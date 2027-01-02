# Video Subsystem — Local Rules

## What This Subsystem Does

Provides generic caller-fed video stream/frame state and normalized frame validation. It does not open PipeWire connections, acquire capture buffers, or allocate/upload actual GPU textures; Dock's active capture transport is in `src/services/pipewire_capture.rs`.

## Files

| File | Purpose |
|------|---------|
| `video.rs` | VideoManager/VideoStream state, caller-owned frame payloads, logical texture IDs, normalized frame metadata/validation, importer/lease scaffolding |

## Rules

1. **No borrowed capture buffers cross this API.** The Dock capture service must release PipeWire buffers promptly after copying; this crate accepts owned frame values.
2. **Latest-frame policy.** When frames arrive faster than they are rendered, only the newest frame is kept.
3. **Texture-ID reuse.** When dimensions/format have not changed, reuse the logical texture ID; the renderer/backend manages the actual GPU resource.
4. **Transport ownership.** The capture service, not `wgpu-api::VideoManager`, owns PipeWire stream lifetimes; renderer integrations consume owned frames.
5. **Stream lifetime ≠ frame lifetime.** A stream can exist for hours without being rendered.
6. **No live capture adapter.** Dock currently uses a CPU-copy path in its capture service; normalized DMA-BUF/importer types here are scaffolding, not an active Path A or an adapter for that path.
7. **Scaffolding is not integration.** `UnifiedVideoFrame`, `FrameLease`, and `ExternalFrameImporter` are not connected to the application capture callback or a concrete broker/importer.

### Future DMA-BUF integration requirements

The following requirements apply only if a concrete Path A importer is added;
they do not describe current runtime behavior.

- Negotiate `SPA_DATA_DmaBuf` support and DRM format modifiers before Path A frames flow.
- Do not assume DMA-BUFs can be `mmap()`'d; use GPU-side import (Vulkan `VK_KHR_external_memory_fd`) where appropriate.
- Fall back to the CPU-copy path if DMA-BUF negotiation or import fails.
- Synchronize PipeWire producer and wgpu consumer with a supported fence/semaphore mechanism before retiring producer memory.

## Buffer Flow

```
Dock capture service → acquire mapped buffer → copy to owned CPU frame → release buffer
                                        ↓
                       renderer-owned texture upload
```

The diagram describes Dock's current application path; it is not implemented by
`wgpu-api/src/video.rs`. The PipeWire buffer is **released immediately** after
copying. The copied payload owns its pixel data independently. Do not apply
this release rule to a future DMA-BUF path while the GPU can still read
producer memory.

## Coordinate Spaces

- **Video frames**: Native pixel coordinates (width × height of the stream)
- **Rendering**: Logical pixels (scaled to fit the video node's bounds)

## Testing

Run the unit tests for normalized descriptor/plane validation. Live capture and
rendering changes additionally require a PipeWire stream, and DMA-BUF import
requires real compositor/GPU validation of synchronization and fallback.

## Safe to Add

- New video format conversions
- New fit modes
- New stream statistics
- DMA-BUF support (Path A) — follow the PipeWire DMA-BUF sharing procedure

## DMA-BUF Reference

- PipeWire DMA-BUF Sharing: https://docs.pipewire.org/devel/page_dma_buf.html
- `FrameBufferSource::DmaBuf` — enum variant for DMA-BUF path (stub)
- `FrameBuffer::dma_buf()` — constructor for DMA-BUF frames (stub)
- `UnifiedFrameDescriptor` / `UnifiedVideoFrame` — additive normalized metadata and storage-bound validation; not used by the live capture path
- `DmaBufFdHandle` / `FrameLease` / `ExternalFrameImporter` — owned-FD and interface scaffolding only; no concrete producer lease or GPU importer
- `src/render/dmabuf_export.rs` — DMA-BUF **export** for wgpu → Wayland (different direction)
