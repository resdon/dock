# Memory Management and Resource Lifetimes

## Memory Architecture

Dock manages three categories of memory resources:

1. **GPU memory** — textures, buffers, pipelines owned by wgpu
2. **CPU memory** — scene graph, physics state, caches, and copied preview frames
3. **External/shared handles** — borrowed PipeWire buffer memory and owned portal/Wayland FDs

```mermaid
flowchart TD
    A[GPU Memory] --> B[wgpu Device]
    B --> C[Textures]
    B --> D[Buffers]
    B --> E[Pipelines]
    F[CPU Memory] --> G[Scene Graph]
    F --> H[Physics State]
    F --> I[Caches]
    J[External/shared handles] --> K[Borrowed PipeWire buffer memory]
    J --> L[Owned portal remote and Wayland FDs]
    J --> M[Memory-mapped files]
```

## GPU Memory (wgpu)

### Ownership Rules

- **The Renderer owns the wgpu device and queue.** No other subsystem creates or destroys wgpu resources directly.
- All GPU resource creation goes through the renderer's API.
- GPU resources are **not Send/Sync** by default — they must be accessed from the main thread.

### Texture Lifecycle

```
Create → Upload → Render → (Repeat) → Destroy
```

1. **Create**: Renderer allocates a texture via `device.create_texture()`.
2. **Upload**: CPU-owned pixels are copied to GPU through the renderer's upload path. PipeWire DMA-BUF import is not implemented.
3. **Render**: Texture is bound in a render pass and used by shaders.
4. **Destroy**: `Renderer::remove_texture` drops cached bind groups and views,
   calls `wgpu::Texture::destroy()`, and drops the handle. Backend drop drains
   any remaining tracked textures. wgpu retains internal allocations as needed
   for already-submitted work; the CPU-side live count is not a VRAM byte count.

`Renderer::gpu_resource_stats()` reports counts for textures and surfaces
registered in `GpuBackend`, plus device-loss notifications. It intentionally
does not count transient surface frames, internal text/glyph resources, or
render targets exported for the caller's DMA-BUF pool.

### Key Types

- `wgpu::Texture` — GPU texture resource
- `wgpu::TextureView` — View of a texture for rendering
- `wgpu::Buffer` — GPU buffer for uniform data, vertex data, etc.
- `wgpu::RenderPipeline` — Compiled render pipeline state
- `wgpu::ComputePipeline` — Compiled compute pipeline state

### DMA-BUF Integration

- **Export (implemented presentation path)**: wgpu renders Dock surfaces and
  `src/render/dmabuf_export.rs` exports them as DMA-BUF-backed Wayland buffers.
  The bounded output pool reuses a slot only after its `wl_buffer.release`;
  fallback proxies are destroyed after release.
- **Import (PipeWire preview path)**: Not implemented. `src/services/pipewire_capture.rs`
  copies validated mapped PipeWire pixels into CPU-owned `Arc<[u8]>` data and
  the application renderer uploads selected frames/snapshots. The
  `FrameBufferSource::DmaBuf` / `FrameBuffer::dma_buf` declarations and the
  normalized frame/importer types in `wgpu-api/src/video.rs` are scaffolding,
  not an active import pipeline. The legacy descriptor owns a duplicated
  `OwnedFd`; the normalized FD handles also close through Rust drop semantics,
  but neither path retains a PipeWire buffer or imports a GPU resource.
- Importing PipeWire DMA-BUFs would require negotiated formats/modifiers,
  explicit FD/resource ownership, and synchronization until GPU reads complete;
  it must not be added by treating a DMA-BUF as ordinary `mmap()`-able memory.

**Reference**: `docs/architecture/pipewire.md` (DMA-BUF section), `docs/reference/gpu-rendering.md`

## CPU Memory

### Scene Graph

- Hierarchical tree of nodes representing visual elements.
- Each node has transforms, opacity, and render commands.
- Grows with dock complexity but typically stays under 1000 nodes.

### Physics State

- `PhysicsWorld` maintains body positions, velocities, and constraints.
- Memory usage scales with the number of physics bodies (dock icons, popups).
- Fixed timestep means no per-frame allocation for simulation.

### Caches

#### Icon Cache
- **Type**: Versioned raw RGBA files stored under the Dock configuration cache.
- **Purpose**: Persist canonical icon pixels across launches; cache indexing and persistence live in `src/cache/`.
- **Eviction**: Stale or incompatible cache versions are pruned on launch.

#### Image Cache
- `lru` is a transitive glyphon dependency, not an application image-cache API.
- Some icon paths use persistent versioned RGBA cache entries; do not assume there is a separate `LruCache` for decoded images.

#### Font Cache
- GPU text uses `fontdb` through `wgpu-api`/`cosmic-text`; glyph rasterization is handled by the text stack.
- SVG text uses a shared, lazily initialized system-font resolver in `src/lib.rs`.

### Memory-Mapped Files

- `memmap2` is used for zero-copy file access (e.g., font files, large assets).
- Mapped regions are released when the `Mmap` guard is dropped.
- **Caution**: Do not hold mmap guards longer than necessary — they prevent file deletion.

## Shared Memory (PipeWire)

### Borrowed PipeWire buffers and copied frames

- A `pw_buffer` and its SPA memory are borrowed from the PipeWire stream callback.
- The callback validates the chunk offset/size/stride and optional crop metadata,
  copies visible rows into tightly packed CPU-owned storage, and returns from the
  callback without retaining the PipeWire buffer or a pointer into it.
- Never store a borrowed buffer/pointer in an `Arc`, send it to the UI thread,
  or hold it until a renderer/GPU operation completes. The callback's return is
  the buffer's hand-back boundary.
- Selected preview frames are reference-counted `Arc<[u8]>` payloads so readers
  can share an owned snapshot without copying the full payload while holding a
  mutex.

### Stream vs Frame Lifetime

- **Stream lifetime**: The duration of a capture session (seconds to hours).
- **Frame lifetime**: A single frame buffer (milliseconds).
- **Selected preview**: The open window-list popup's selected stream may retain
  its latest full-size copied frame. A generation counter indicates content
  changes for conversion/upload caching.
- **Inactive preview**: Each stream keeps at most one RGBA snapshot, refreshed
  at most once per second and downscaled so neither dimension exceeds 320
  pixels. Buffers between refreshes are drained without making a full copy.
- Closing the popup clears full-size frame and conversion-cache payloads but
  retains preview snapshots and captured dimensions for reopening. This bounds
  retained image data per stream; it does not bound unrelated application/GPU
  allocations or guarantee a process-wide memory ceiling.

### Portal remote FDs versus frame DMA-BUF FDs

- `OpenPipeWireRemote` returns an owned FD used to connect a worker to the
  portal's PipeWire remote. The service clones that FD for worker ownership;
  each clone closes when its owner is dropped.
- This portal remote FD is not the same thing as a per-frame DMA-BUF FD. The
  current window-preview path does not import per-frame DMA-BUFs into wgpu.
- Wayland output DMA-BUF FDs are separately owned by the renderer/export path.
  Never close any owned FD while another subsystem still holds the owning
  handle/clone.

## Memory Invariants

1. **GPU resources** are owned by the renderer and accessed only from the main thread.
2. **PipeWire buffers** are released promptly after each frame.
3. **Caches** have bounded sizes to prevent unbounded memory growth.
4. **Owned remote/export FDs** are closed through RAII ownership; distinguish
   portal remote descriptors from future per-frame DMA-BUF imports.
5. **mmap guards** are dropped before the underlying file is modified or deleted.
6. **No circular references** between scene nodes and physics bodies.

## Allocation Strategy

### Allocator selection

The current manifests use the platform's default allocator; `mimalloc` is not
a direct dependency. Consider an allocator change only after profiling
identifies allocation overhead as a bottleneck, and benchmark before and after.

**Reference**: `docs/architecture/performance.md`

## Debugging Memory Issues

### Tools

- **`tracing`**: Add allocation tracing for GPU resource creation/destruction.
- **`criterion`**: Benchmark memory usage of specific operations.
- **Vulkan validation layers**: Detect GPU resource misuse.
- **Valgrind/AddressSanitizer**: Detect CPU memory leaks and use-after-free.

### Common Issues

| Issue | Symptom | Fix |
|-------|---------|-----|
| GPU texture leak | Growing VRAM usage | Ensure textures are dropped when no longer needed |
| PipeWire buffer retention | Stream stalls | Copy required bytes during the callback and return the borrowed buffer before any GPU upload |
| Cache unbounded growth | OOM over time | Add LRU eviction or size limits |
| mmap guard leak | File cannot be deleted | Drop mmap guards in scope |
| Channel buffer growth | Memory grows under load | Use bounded channels with backpressure |

## Reference

- **GPU rendering**: `docs/reference/gpu-rendering.md`
- **PipeWire buffers**: `docs/architecture/pipewire.md`
- **Async concurrency**: `docs/reference/async-concurrency.md`
- **Serialization**: `docs/reference/serialization-utils.md`
