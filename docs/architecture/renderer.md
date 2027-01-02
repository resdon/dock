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

The main dock and GPU-backed popup/widget surfaces use the wgpu renderer.
Presentation uses Wayland DMA-BUF where the compositor and graphics stack support
the required import/export path. Some auxiliary surfaces intentionally use
Wayland shared memory:

| Component | Rendering Method | Path |
|-----------|-----------------|------|
| **Main dock** | wgpu-api | wgpu-api → wgpu → Vulkan → Wayland DMA-BUF |
| **GPU-backed popups and widget surfaces** | wgpu-api | wgpu-api → wgpu → Vulkan → Wayland DMA-BUF |
| **StatusNotifier left tray** | Wayland SHM primary, wgpu fallback | Cached SHM buffer; GPU/DMA-BUF is used if SHM rendering fails |
| **Desktop-file screen grid** | Wayland SHM | Cached shared-memory buffer |

**wgpu-api Backend**: Owns the GPU device, pipelines, texture resources, and
frame submission for GPU-backed surfaces. GPU draw commands describe
logical-pixel geometry where documented, and rendering applies the supplied
logical-to-physical scale. The shared-memory surfaces are limited to auxiliary
content and do not replace the wgpu renderer for the main dock or GPU-backed
popups/widgets.

### Rendering Fixes and Integration Notes

- Text draw commands are prepared together in a single batch through the renderer-owned glyphon text manager and rendered in the same pass as shapes and images. Glyphon preparation replaces its pending glyph vertices, so splitting text across prepare calls can overwrite earlier labels. The atlas's in-use set is reset once per frame so stale, changing window-title glyphs can be evicted instead of accumulating until text preparation fails.
- The textured, solid, and SDF pipelines use a compatible renderer-owned uniform bind-group layout. Sampled texture bind groups are cached with their textures.
- Interleaved solid, SDF-shape, and textured-image commands preserve submission order; adjacent compatible primitives share vertex uploads and draw spans, keeping popup overlays above preview images.
- Rounded rectangles, stroked rectangles, and circles use a renderer-owned SDF pipeline: one padded quad carries logical geometry converted to physical-pixel distance parameters, and fragment derivatives smooth the outer and inset-stroke coverage. The uniform corner radius is clamped to half the smaller dimension; ordinary sharp, unstroked rectangles stay on the solid pipeline.
- The date/time surface is positioned 14 logical pixels left of its calculated horizontal anchor beside the dock, consistently at startup and after dock geometry changes.
- The date/time widget's date and weekday use the existing right-hand column, centered 12 logical pixels toward the clock, with the weekday below the date; top and vertical docks lay out both rows from the top of the block. The column's text-fitting width is unchanged.
- Bundled SVGs and widget icon assets are organized under `assets/svg/`: application icons live in `apps/`, widget controls in `gui/`, status/keyboard icons in `systray/` (including keyboard flags and network-manager animation frames), and mounted-volume icons in `systray/volume-widget/`. Bundled fonts, including `font.ttf` (Noto Serif) and the Unifont files, live under `assets/fonts/`; installation uses the configured Dock data directory (default `$XDG_DATA_HOME/dock`, or `PREFIX/share/dock` for system installs).
- The dashed-block shortcuts use bundled Bluetooth, CPU, audio, and network-server SVGs; its network shortcut selects `network-wired.svg` or `network-wireless.svg` from the active interface type sampled off the render path. The mounted-volume panel uses the bundled `drive-harddisk.svg` for local/removable/optical filesystems and `icloud.svg` for remote filesystems.
- Named bundled SVGs are also available through the icon resolver for application and StatusNotifier icons. It checks `systray/`, `systray/volume-widget/`, and `buttons/` in source, user-data, and system asset locations before regular theme lookup; keyboard flags and other unrelated nested assets are not scanned.
- Static dock, tray, and dashed-widget icons use stable texture keys so redraws do not recreate GPU textures. Dynamic window-capture frames replace their cached texture.
- DMA-BUF widget rendering converts logical geometry and text to physical pixels before drawing. The scale-aware API takes physical target dimensions and a logical-to-physical scale factor.
- Window-list rows have dashed separators; only the row under the pointer receives a dashed perimeter. When the pointer leaves, the list closes after the configured popup timeout, capped at two seconds.
- Context-menu hover highlights use a dashed perimeter.
- Context-menu and window-list popup surfaces use configurable backgrounds that are transparent by default. `context_menu_bg_color`/`context_menu_bg_alpha`, `popup_bg_color`/`popup_bg_alpha`, and the preview letterbox's `popup_frame_bg_color`/`popup_frame_bg_alpha` control their colors and opacity. Context-menu dimensions and labels use `context_menu_width`, `context_menu_row_height`, `context_menu_text_padding`, `context_menu_text_color`, and `context_menu_text_scale`; hovered-row styling uses its configured color and thickness. Window-list appearance is configurable through the `popup_*` fields, including frame height/border, row padding, hover outline, close-button size/margin/radius/opacity/colors, and `popup_border_style` (`full`, `dashes`, or `none`). Saved configurations with the prior opaque default backgrounds migrate to transparent; custom colors and opacity are preserved.
- Pooled DMA-BUF `wl_buffer` proxies are retained and reused only after the compositor releases their slots; unpooled fallback proxies are destroyed on release. Redraw invalidation is consumed after drawing rather than forcing an unbounded render loop; an open window-list popup refreshes its live capture at 30 Hz.
- Date/time, keyboard-layout, context-menu, and window-list text offsets and sizing are configurable. Window-list title sizing uses `popup_font_size` multiplied by `popup_window_list_text_scale`; row padding constrains the available title height, and `popup_window_list_text_offset_y` adjusts its baseline (default +5 logical pixels, 3 pixels lower than the former default). Saved configs using the former +2 default migrate to +5 while custom offsets are preserved.
- The date/time widget uses the bundled Noto Serif family (`assets/fonts/font.ttf`) for the 12-hour clock and AM/PM suffix (for example, `09:17 AM`), and for the weekday/date. The font is installed under `/usr/share/dock/fonts/` and registered with the renderer. `date_time_block_time_font_family` and `date_time_block_date_font_family` select their respective families and may name another installed font family; saved configs using the removed Final Draft default migrate to Noto Serif while custom families remain intact. The block defaults to 384×108 logical pixels (validated width range: 48–512) with the clock on the left and the weekday/date on the right. Its background is transparent by default; `date_time_block_bg_color`, `date_time_block_bg_alpha`, and `date_time_block_text_color` configure its colors. The surface bottom aligns with the dock; its horizontal position is shifted 36 logical pixels left from the configured dock gap, clamped to the output bounds. The clock baseline aligns with the main dock's icon row, and the date sits four logical pixels above it. `date_time_block_time_column_ratio` sets the clock column's share of the width (0.2–0.8, default 0.5); the remaining width is used by weekday/date. `date_time_block_column_padding` sets the total horizontal inset deducted from each column for text fitting and shaping (0–64, default 8 logical pixels). The weekday appears above the day/month, with the abbreviated year on the same unwrapped line to the right of the day/month; the selected date font size is checked against shaped line width before rendering. `date_time_block_time_text_y`, `date_time_block_time_offset_y`, `date_time_block_day_month_y`, and `date_time_block_year_y` provide relative baseline adjustments. Text sizes use conservative glyph-width estimates, and shaping is bounded to each padded column to prevent horizontal clipping. Saved configurations matching previous default dimensions or baselines, opaque black background, or black/blue text are migrated; custom settings are preserved.
- Context-menu labels and window-list titles use the bundled Noto Serif family from `assets/fonts/font.ttf` (installed in the configured Dock data directory); if the asset cannot be loaded, both fall back to the renderer's default text font. Window-list titles use the same registered-font text command as context-menu labels, with their lines wrapped before drawing. Clicking the visible PipeWire preview focuses its matched window; the configured red close square overlays the preview's top-right corner and closes that same window.
- Context-menu labels and window-list titles wrap to as many lines as needed when their available width is exceeded. Window-list title wrapping and shaping use the existing safe text width plus 20 logical pixels of leeway, capped at the area reserved before the close button. Rows also account for the registered popup-font shaping line count, and row height, rendering, hover selection, and click selection share the resulting layout. The window-list baseline uses only its own configurable vertical offset. The close button retains its clickable background but has no text glyph. The context menu defaults to 156 logical pixels wide; configurations using the previous 144-pixel default migrate to the wider size while custom widths are preserved.
- The running-app grid's dashed perimeter is disabled by default and can be enabled with `running_apps_block_border_enabled`; its color, thickness, dash length, and gap are independently configurable through the other `running_apps_block_*` settings. The expand control and app icons remain visible when the perimeter is disabled.
- The left StatusNotifier tray is rendered in its own rounded panel and prefers a cached SHM buffer, with GPU/DMA-BUF rendering as a fallback. Registered StatusNotifier application items, including passive items and Steam discovered through its D-Bus service name, also feed the expandable dashed background-app grid, positioned left of the keyboard-layout block for horizontal docks. For vertical docks, that grid surface stretches from below the status block to the output bottom; expansion distributes the app slots down the surface, and the input region follows the configured height. A low-frequency process monitor also contributes installed icons for supported background clients that do not register a tray item; it does not enumerate ordinary foreground apps.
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

### Resource Lifecycle Diagnostics

`Renderer::gpu_resource_stats()` returns backend-managed texture and surface
allocation/drop/live counts plus device-loss callback information. These are
object counts, not VRAM byte totals; transient surface-frame textures, internal
text/glyph resources, and render targets exported for the caller's DMA-BUF pool
are outside these counters. `Renderer::remove_texture` drops cached bind groups
and views, explicitly calls `wgpu::Texture::destroy()`, and then drops the
texture handle. Dropping the renderer drains any remaining tracked resources.

When `RendererConfig::detect_lost_devices` is enabled (the default), wgpu's
device-loss callback records the reason/message. Frame begin/end, video upload,
DMA-BUF export, and Wayland surface registration report the loss instead of
continuing normal work. This is detection and propagation, not automatic device
recreation; the application must recreate its renderer. Unit tests cover GPU
texture allocation/removal/backend-drop and logical surface registry cycles.
Physical surface recreation after compositor/output hotplug still requires a
real Wayland/GPU test.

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
