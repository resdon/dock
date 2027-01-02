# Technical Documentation Library

This directory contains reference documentation for all major dependencies used in the Dock project. Each file covers official documentation links, API references, architecture notes, migration guides, and dependency compatibility information.

## Purpose

This library enables AI coding agents to understand not just how individual libraries work, but also how they interact within the Dock architecture. It serves as the single source of truth for dependency knowledge.

## Index

| Category | File | Libraries Covered |
|----------|------|-------------------|
| GPU Rendering | [gpu-rendering.md](gpu-rendering.md) | wgpu, Vulkan, wgpu-dmabuf |
| Wayland & Windowing | [wayland.md](wayland.md) | wayland-client, wayland-protocols, smithay, raw-window-handle |
| PipeWire & Capture | [pipewire.md](pipewire.md) | pipewire, pipewire-sys, libspa-sys |
| UI & Widgets | [gui.md](../architecture/gui.md) | Rust GUI models and widgets |
| Image & SVG | [image-svg.md](image-svg.md) | image, base64, resvg, usvg, tiny-skia, rgb, gif |
| Text & Fonts | [text-fonts.md](text-fonts.md) | glyphon, cosmic-text, fontdb, harfrust, swash, skrifa |
| Physics & Math | [physics.md](physics.md) | glam, bytemuck (Rapier2D removed per ADR 005) |
| Async & Concurrency | [async-concurrency.md](async-concurrency.md) | tokio, futures-util, parking_lot |
| System Integration | [system-integration.md](system-integration.md) | gio, zbus, sysinfo, libc |
| Serialization & Utils | [serialization-utils.md](serialization-utils.md) | serde, serde_json, lru, memmap2, walkdir, dirs, log |
| Rust Engineering | [rust-engineering.md](rust-engineering.md) | The Rust Book, std, Cargo, Clippy, API Guidelines |

## How to Use

- **Before modifying code** in a subsystem, read the corresponding reference file.
- **When adding a new dependency**, add a section to the appropriate file.
- **When a dependency version changes**, update the compatibility notes.
- **When debugging**, check the official docs links first, then the integration notes.

## Version Matrix

| Library | Root Crate (dock) | Library Crate (wgpu-api) |
|---------|-------------------|--------------------------|
| wgpu | `30` (Vulkan) | `30` (internal backend dependency) |
| glam | — | `0.29` |
| rapier2d | — | **Removed** (ADR 005) |
| cosmic-text | transitive via `wgpu-api` | `0.19` |
| glyphon | transitive via `wgpu-api` | `0.12` (pinned Git revision) |
| fontdb | transitive via `wgpu-api` | `0.23` (direct there; usvg also uses `0.24`) |
| tokio | `1.54` (selected runtime/sync/time/macros features) | — |
| pipewire | `0.10.1` | — |
| zbus | `6.12.0` | — |
| gio | — | `0.21` (Linux-only GIO desktop activation) |
| sysinfo | `0.38.4` | — |

**Note:** `wgpu-api` has an internal direct `wgpu` dependency for its backend, but its public API is independent of wgpu types. The root crate also depends directly on wgpu for application rendering. Do not expose wgpu types from the `wgpu-api` public API.

## Cross-Dependency Interactions

```mermaid
graph LR
    subgraph GPU["GPU Stack"]
        WGPU[wgpu] --> VULKAN[Vulkan]
        WGPUAPI[wgpu-api] --> WGPU
        DMABUF[wgpu-dmabuf] --> WGPU
    end

    subgraph Wayland["Wayland Stack"]
        WC[wayland-client] --> PROTO[wayland-protocols]
        SMITHAY[smithay] --> WC
        RWH[raw-window-handle] --> WGPU
    end

    subgraph Video["Window Capture and Video"]
        APP[Dock capture service] --> ZBUS[zbus portal requests]
        ZBUS --> PORTAL[XDG ScreenCast portal]
        PORTAL --> LINK[Remote FD and node IDs]
        LINK --> PW[pipewire stream workers]
        PW --> SPA[libspa-sys transitive]
        PW --> CPU[Copied CPU frame/snapshot]
        CPU --> WGPU[Renderer upload]
    end

    subgraph Presentation["Wayland Output"]
        WGPU --> EXPORT[wgpu-dmabuf output export]
        EXPORT --> WL[Wayland surface]
    end

    subgraph Physics["Physics Stack"]
        GLAM[glam]
        BYTEMUCK[bytemuck]
    end

    subgraph Async["Async Stack"]
        TOKIO[tokio] --> APP
        TOKIO --> ZBUS[zbus]
    end
```

## Maintenance

When updating this library:
1. Keep official documentation links current.
2. Update version numbers after dependency upgrades.
3. Add integration notes when discovering new interaction patterns.
4. Flag version incompatibilities in the compatibility section.
