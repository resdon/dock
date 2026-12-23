# Renderer Subsystem

## Purpose

The `Renderer` is the core GPU rendering engine. It manages the wgpu device, queue, pipelines, and caches. It is the **single entry point** for creating surfaces, textures, and rendering frames.

## Location

`wgpu-api/src/renderer.rs` (main struct), `wgpu-api/src/gpu.rs` (backend), `wgpu-api/src/render.rs` (pipeline)

## Architecture

### Rendering Pipeline

```mermaid
flowchart TD
    subgraph App["Application Code"]
        A[Renderer, Surface, Texture, Path, Color, Transform]
    end

    subgraph Backend["wgpu-api Backend"]
        subgraph Compilers["Compilers"]
            B1[Geometry Compiler]
            B2[Primitives Compiler]
            B3[Text Rasterizer]
            B4[Animation Engine]
        end

        B1 --> C[Command Encoder]
        B2 --> C
        B3 --> C
        B4 --> C

        C --> D[GPU Submit + Sync]
    end

    subgraph GPU["GPU"]
        D --> E[Vulkan Driver]
        E --> F[Surface Present]
    end

    A --> B1
    A --> B2
    A --> B3
    A --> B4
```

### Current Rendering Architecture

The dock uses a **hybrid rendering approach**:

| Component | Rendering Method | Path |
|-----------|-----------------|------|
| **Main dock** | Slint software renderer | Slint → CPU pixel buffer → Wayland SHM |
| **Popups** | wgpu-api (when GPU features needed) | wgpu-api → wgpu → Vulkan → Wayland DMA-BUF |

**Slint Integration**: The main dock uses Slint's `MinimalSoftwareWindow` for headless rendering. This is the correct pattern for Slint on Wayland without a windowing system. Slint renders to CPU pixel buffers which are then presented via Wayland SHM.

**wgpu-api Backend**: Owns the GPU device, pipelines, texture resources, and frame submission. The application uses it for the dock and selected popup/widget surfaces through DMA-BUF when available; these paths retain their CPU/SHM fallback. GPU draw commands describe logical-pixel geometry where documented, and DMA-BUF rendering applies the supplied logical-to-physical scale.

### Rendering Fixes and Integration Notes

- Text draw commands are prepared in batches of at most eight items through the renderer-owned glyphon text manager and rendered in the same pass as shapes and images. The atlas's in-use set is reset once per frame so stale, changing window-title glyphs can be evicted instead of accumulating until text preparation fails.
- The textured and solid pipelines, uniform bindings, and sampled-texture bindings share a compatible bind-group layout. Sampled texture bind groups are cached with their textures.
- Static dock, tray, and dashed-widget icons use stable texture keys so redraws do not recreate GPU textures. Dynamic window-capture frames replace their cached texture.
- DMA-BUF widget rendering converts logical geometry and text to physical pixels before drawing. The scale-aware API takes physical target dimensions and a logical-to-physical scale factor.
- Window-list rows have dashed separators; only the row under the pointer receives a dashed perimeter. When the pointer leaves, the list closes after the configured popup timeout, capped at two seconds.
- Context-menu hover highlights use a dashed perimeter.
- Pooled DMA-BUF `wl_buffer` proxies are retained and reused only after the compositor releases their slots; unpooled fallback proxies are destroyed on release. Redraw invalidation is consumed after drawing rather than forcing an unbounded render loop; an open window-list popup refreshes its live capture at 30 Hz.
- Date/time, keyboard-layout, and context-menu text offsets are configurable. Defaults are +7, +6, and +6 logical pixels respectively; window-list title text is twice the configured popup font size and shifted down six logical pixels.
- The date/time widget defaults to a 128×72 logical-pixel block and displays a larger 12-hour clock with an AM/PM suffix, the weekday, then the day/month followed by a two-digit year; long text is reduced to fit its configured width. Saved configurations with the prior 104×62 dimensions still receive the larger fitted clock.
- The running-app grid has independent configurable dashed-border color, thickness, dash length, and gap settings.
- The separate StatusNotifier tray panel is not rendered. Registered StatusNotifier application items, including passive items and Steam discovered through its D-Bus service name, feed the expandable dashed background-app grid positioned left of the keyboard-layout block. A low-frequency process monitor also contributes installed icons for supported background clients that do not register a tray item; it does not enumerate ordinary foreground apps.
- The Desktop-file screen grid is a transparent full-output layer surface with 20 columns and 13 rows. It scans visible entries in `~/Desktop` on a worker thread, displays up to 260 categorized icons with shortened names, and renders through a cached Wayland SHM buffer. Cell boundary lines are disabled by default; their visibility, color, and opacity, and the base file-icon size are configurable through `DockConfig`. Enabled cell lines disappear during file or marquee drags while bounded destination rectangles remain visible. A single left click selects an item and a double click opens it with `xdg-open`; right-clicking a file displays a grid-local menu for opening the file or its containing folder, renaming it inline beneath its thumbnail, or moving it to Trash, and an empty cell's menu can open the Desktop folder. The focused inline rename field shows a caret and underline; Enter saves and Escape cancels. During a drag, each selected file's destination cell is outlined using the same translation as the drop, and a translucent thumbnail of the dragged file's icon follows the pointer, including motion within a grid cell. Dragging a selected file moves the selected group together while preserving relative cell offsets; unselected files hit by the move are placed into vacated group cells, and a group move that exceeds grid bounds is rejected without showing partial destination outlines. Cell indices are saved to `$XDG_CACHE_HOME/dock/desktop_grid_index.json` (or the default user cache directory).

**FemtoVG**: Removed. All FemtoVG rendering has been eliminated from the codebase.

## Key Types

| Type | Purpose |
|------|---------|
| `Renderer` | GPU device, queue, pipelines, and caches |
| `RendererConfig` | Backend selection, power preference, limits |
| `RendererBackend` | Vulkan, Metal, DX12, OpenGL, WebGPU, Null |
| `Surface` / `SurfaceId` | Render target (window, offscreen) |
| `Texture` / `TextureId` | GPU texture resource |
| `Command` / `CommandBuffer` | Draw command recording |
| `GpuBackend` | Low-level wgpu wrapper |
| `PipelineCache` | Cached render pipelines |
| `TextureCache` | Cached GPU textures |
| `BufferCache` | Cached GPU buffers |

## Ownership Rules

1. **Renderer owns the wgpu device and queue.** No other subsystem creates or destroys wgpu resources directly.
2. **Surfaces are created by the renderer.** The renderer manages their lifecycle.
3. **Textures are created by the renderer.** Application code requests textures; the renderer allocates them.
4. **GPU resources are hidden.** Public API uses opaque handles (`SurfaceId`, `TextureId`), not wgpu types.

## Coordinate Spaces

- **Input**: Logical pixels (UI coordinates)
- **Output**: Physical pixels (framebuffer coordinates)
- **Conversion**: Viewport handles the logical→physical transformation

## Dependencies

- **Depends on**: `gpu`, `scene`, `texture`, `surface`, `command`, `render`
- **Depended on by**: Application layer, video subsystem (for texture upload)

## Invariants

- Renderer must be initialized asynchronously (`Renderer::new().await`)
- Surfaces must be created before rendering
- Frame rendering uses `renderer.with_frame(surface, |cmd| { ... })`
- GPU resources are cleaned up when the renderer is dropped

## Safe to Modify

- Adding new pipeline types
- Adding new texture formats
- Adding new render states (blend modes, clip modes)
- Optimizing batch sorting
- Adding new GPU cache strategies

## Requires Caution

- Changing the wgpu device/queue lifecycle
- Modifying surface presentation
- Altering buffer upload paths
- Changing pipeline key computation
