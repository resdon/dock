# System Architecture Overview

## Big Picture

Dock is a **desktop application** that runs on Linux under Wayland. It has two main components:

1. **`wgpu-api`** — A GPU rendering library with physics, renderer-facing video abstractions, and Wayland integration
2. **`src/`** — The application layer that uses wgpu-api to build the dock

The application layer also exposes renderer-independent generic window and
component models in `src/gui/`. Windows, sections, headers, footers, buttons,
text fields, popup menus, table rows, columns, cells, and drag-selection overlays
carry shared behavior metadata for dynamic layout, visibility and enablement,
opacity, hit-testing, accessibility, and custom properties. Textures can be
referenced by application-defined keys and normalized UV regions, with separate
overrides for normal, hover, pressed, disabled, focused, and selected states;
the renderer remains responsible for resolving and owning actual resources.
Keyframed animation descriptions support event triggers, easing, delays, and
repeat policies. Typed dynamic values and data bindings can link model paths,
component properties, and command arguments, while event bindings route
interactions to named host commands and incoming command bindings map payloads
back to component properties. Existing specialized models still provide
Unicode-aware text editing, nested menu actions, table sorting and selection,
and window-header controls. The models do not create Wayland or GPU resources.
The built-in `src/gui/render.rs` adapter translates built-in elements into
`wgpu-api` draw commands, while `src/gui/runtime.rs` provides pointer/keyboard
hit-testing, focus, editing, and host-action generation. The app-owned
`GuiSurfaceRegistry` routes events for registered surfaces; consuming code still
owns surface lifecycle, renderer submission/presentation, texture resolution,
application-specific layout/data, animation playback, and command execution.
See [gui.md](gui.md) for coordinate, ownership, validation, and consumer
responsibilities, including the limits of generic-container validation.

The separate `volume-widget` binary reuses these GUI models for a mounted-volume
panel. Direct launches default to the top-right of the first output; launches
from the dock place it beside the clicked status strip on that output. It owns
its own Wayland layer surface and renderer, while a worker scans mountinfo and
filesystem capacity; it runs independently of the dock executable. The
`monitor-widget` binary similarly provides a standalone process/resource table.
Its worker samples process and host metrics off-thread, and the Wayland thread
handles table rendering, sorting, and input.

The dashed status-icon strip maps to the standalone network, system monitor,
mounted-volume, audio, and Bluetooth binaries; the keyboard-layout flag opens
the keyboard status panel. The dock launches these as sibling executables (or via
`PATH`) and positions the selected panel beside the clicked strip on that same
output.
Direct launches retain their top-right fallback. The dock owns at most one child
at a time, closing the active panel when its icon is clicked again or another
widget is selected.

```
┌─────────────────────────────────────────────────────────────────┐
│                        Application Layer                        │
│                                                                 │
│  ┌──────────┐  ┌──────────┐  ┌──────────┐  ┌────────────────┐ │
│  │  Dock    │  │ Widgets  │  │ Popups   │  │ System Bar     │ │
│  │  State   │  │  (Rust)  │  │  (Wayland│  │  (audio, BT,  │ │
│  │          │  │          │  │  / visual)│  │  network)      │ │
│  └────┬─────┘  └────┬─────┘  └────┬─────┘  └────────┬───────┘ │
│       │              │              │                 │         │
│       ▼              ▼              ▼                 ▼         │
│  ┌────────────────────────────────────────────────────────────┐ │
│  │              Rendering Pipeline (src/render/)              │ │
│  │  Composes all visual elements into draw commands           │ │
│  └────────────────────────────┬───────────────────────────────┘ │
│                               │                                 │
└───────────────────────────────┼─────────────────────────────────┘
                                │
┌───────────────────────────────▼─────────────────────────────────┐
│                        wgpu-api Library                         │
│                                                                 │
│  ┌──────────┐  ┌──────────┐  ┌──────────┐  ┌────────────────┐ │
│  │ Renderer │  │  Scene   │  │ Physics  │  │   Interaction  │ │
│  │ (GPU)    │  │  Graph   │  │  Engine  │  │   (input)      │ │
│  └────┬─────┘  └────┬─────┘  └────┬─────┘  └────────┬───────┘ │
│       │              │              │                 │         │
│       ▼              ▼              ▼                 ▼         │
│  ┌──────────┐  ┌──────────┐  ┌──────────┐  ┌────────────────┐ │
│  │   GPU    │  │  Layout  │  │  Video   │  │   Wayland      │ │
│  │ Backend  │  │  (dock)  │  │(generic) │  │  (windows)     │ │
│  └──────────┘  └──────────┘  └──────────┘  └────────────────┘ │
└─────────────────────────────────────────────────────────────────┘
                                │
                                ▼
┌─────────────────────────────────────────────────────────────────┐
│                    System Services                              │
│                                                                 │
│  ┌──────────┐  ┌──────────┐  ┌──────────┐  ┌────────────────┐ │
│  │  Vulkan  │  │ PipeWire │  │ Wayland  │  │   D-Bus        │ │
│  │  (GPU)   │  │ (video)  │  │(labwc)   │  │ (system tray)  │ │
│  └──────────┘  └──────────┘  └──────────┘  └────────────────┘ │
└─────────────────────────────────────────────────────────────────┘
```

## Data Flow

### Rendering Frame Cycle

1. **Input**: Wayland delivers pointer/keyboard/touch events
2. **Interaction**: Events are normalized and routed to the interaction system
3. **Physics**: Physics world steps at fixed 120 Hz, producing new body positions
4. **Scene Sync**: Physics results are applied to scene node transforms
5. **Layout**: Dock arrangement recalculates target positions
6. **Rendering**: Renderer traverses the scene graph, batches draw calls, submits to GPU
7. **Presentation**: GPU frame is presented to the Wayland surface

### Active PipeWire Preview Cycle

1. **Portal and PipeWire**: The application capture service starts a stream and
   receives a borrowed buffer on its owning PipeWire loop.
2. **Validated copy**: `src/services/capture/frame.rs` validates packed row
   geometry/crop metadata and copies pixels into owned CPU storage; the borrowed
   PipeWire buffer is returned from the callback.
3. **Preview policy**: `src/services/capture/preview_policy.rs` and the capture
   service decide whether the selected stream receives full-resolution
   processing or an inactive snapshot refresh.
4. **GPU upload and rendering**: The application renderer uploads selected
   copied pixels through renderer-owned resources and presents the preview.

`wgpu-api/src/video.rs` exposes separate generic stream/frame state and
normalized import scaffolding; the active Dock capture service does not use it
as a PipeWire transport or frame adapter.

## Subsystem Dependencies

```
Application Layer
    └── wgpu-api
            ├── renderer → gpu, scene, texture, surface
            ├── physics  → (pure Rust, no wgpu dependency)
            ├── video    → texture, renderer
            ├── wayland  → geometry, viewport
            ├── interaction → physics, geometry
            ├── layout   → geometry
            └── animation → geometry, transform
```

## Key Design Principles

1. **Separation of Concerns**: Each subsystem has a single responsibility and clear boundaries.
2. **API Purity**: Public APIs hide implementation details (wgpu types, PipeWire internals).
3. **Coordinate Discipline**: Each function documents its coordinate space; conversions are explicit.
4. **Fixed Timestep Physics**: Physics runs at a constant rate independent of rendering.
5. **Resource Ownership**: Clear ownership chains for GPU resources, PipeWire buffers, and Wayland surfaces.
6. **Intent-Based Interaction**: High-level commands (drag, push, pull) instead of low-level physics manipulation.
