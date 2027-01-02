# Library Versions and Compatibility

`Cargo.toml` and `wgpu-api/Cargo.toml` are the source of truth for direct
dependencies. The root workspace and standalone `wgpu-api` use independent
lockfiles; `wgpu-api` is excluded from the root workspace even though it is a
path dependency. This document calls out the important rendering edges rather
than duplicating every manifest entry.

## Dependency Matrix

### Core — GPU Rendering & Graphics

| Library | Version | Crate | Purpose |
|---------|---------|-------|---------|
| **wgpu** | `30` | dock, wgpu-api | GPU rendering backend, compute & render pipelines |
| **wgpu-dmabuf** | `0.1` | dock | DMA-BUF sharing for zero-copy Wayland surfaces |

**Note**: wgpu-api has a **direct wgpu 30 dependency** for the custom GPU backend implementation.

### Core — Wayland & Windowing

| Library | Version | Purpose |
|---------|---------|---------|
| **wayland-client** | `0.31.15` | Wayland protocol client (sockets, events, roundtrips) |
| **wayland-protocols** | `0.32.13` | Wayland protocol definitions (client + staging) |
| **wayland-protocols-wlr** | `0.3` | Sway/WLR extensions (layer shell, foreign toplevels) |
| **smithay-client-toolkit** | `0.20.0` | Client toolkit (event loop, globals, data device) |
| **raw-window-handle** | `0.6` | Abstract window handle for wgpu surface creation |

### Core — PipeWire (Screen/Window Capture)

| Library | Version | Ownership | Purpose |
|---------|---------|-----------|---------|
| **pipewire-api** | `0.1.0` | Direct path dependency: root `dock`; workspace member | Renderer-neutral frame copy, raw-video SPA offer/parser, stream config/state/error contracts, and nonblocking bounded latest-frame slot; no runtime PipeWire worker yet |
| **pipewire** | `0.10.1` | Direct: root `dock` and `pipewire-api` | Safe Rust API for Dock's capture workers and the API crate's raw-video format-offer serialization |
| **pipewire-sys** | `0.10.1` | Transitive via `pipewire` | Low-level PipeWire FFI; not directly used by Dock source |
| **libspa-sys** | `0.10.1` | Transitive via `pipewire` | Low-level SPA FFI behind the high-level PipeWire API |

Window previews use the XDG ScreenCast portal over session D-Bus (`zbus`) to
obtain session remote FDs and PipeWire node IDs. The portal/backend and PipeWire
daemon are host runtime services, not Cargo dependencies. Capture callbacks
copy validated SPA pixels to CPU-owned frames; the current preview path does
not import PipeWire DMA-BUFs into wgpu. See
[`docs/architecture/pipewire.md`](pipewire.md) for session, thread, frame, and
recovery details.

The capture refactor is staged. `pipewire-api` is a root-workspace member with
an owned frame contract, validated mapped-buffer copy, raw-video SPA format
offer/parser, typed stream config/state/error vocabulary, and a one-slot
latest-frame store. These contracts are not connected to the live workers yet; the direct
`pipewire` dependency remains in root `dock` as well as being used by
`pipewire-api`, while all worker ownership remains in Dock until stream
ownership and shutdown are migrated.
The crate must remain free of portal D-Bus, Wayland, Dock window types, and
`wgpu-api`. `wgpu-api` remains excluded from the root workspace with its
independent lockfile; the root `Cargo.lock` covers `pipewire-api` and the
separate `wgpu-api` lockfile remains independent.

### Physics Engine

| Library | Version | Purpose |
|---------|---------|---------|
| **glam** | `0.29` | Math library: vectors, matrices, quaternions (wgpu-api) |
| **bytemuck** | `1` | Zero-cost byte-level type casting (GPU buffer safety) |

### Image & SVG Processing

| Library | Version | Ownership | Purpose |
|---------|---------|-----------|---------|
| **image** | `0.25.10` | Direct: root `dock` | Raster decoding/conversion; selected formats, AVIF disabled |
| **resvg** | `0.51.0` | Direct: root `dock` | SVG rasterization |
| **usvg** | `0.51.0` | Transitive: `resvg` | SVG parsing, layout, and text |
| **tiny-skia** | `0.12.0` | Transitive: `resvg` | CPU-side SVG raster canvas |
| **base64** | `0.23.1` | Direct: root `dock` | Terminal image payloads; unified with `usvg` |
| **gif** | `0.14` | Direct: `wgpu-api` | Animated image decoding |

### Text & Fonts

| Library | Version | Ownership | Purpose |
|---------|---------|-----------|---------|
| **glyphon** | `0.12.0` at pinned Git revision | Direct: `wgpu-api` | wgpu text renderer and glyph atlas |
| **cosmic-text** | `0.19` | Transitive via pinned `glyphon` in `wgpu-api` | Text shaping and layout |
| **fontdb** | `0.23` / `0.24` | Direct `wgpu-api` / transitive via `usvg` | Font discovery for GPU text / SVG text |
| **harfrust** | `0.5.2` / `0.16.2` | Transitive via `cosmic-text` / `usvg` | Text shaping |
| **swash** | `0.2.10` | Transitive via `cosmic-text` | Glyph rasterization |
| **skrifa** | `0.40`, `0.44`, `0.50` | Transitive font-stack dependencies | Font parsing and glyph data |

The two font graphs are constrained by released upstream manifests:
`cosmic-text 0.19` requires the older `fontdb 0.23`/HarfRust/Skrifa line,
while `usvg 0.51` uses `fontdb 0.24`, HarfRust `0.16`, and Skrifa `0.50`.
`fontdb 0.23` still depends on `ttf-parser 0.25`; `fontdb 0.24` no longer
does, but changing only Dock's direct dependency cannot change the fontdb
types required by `cosmic-text`.

### Async & Concurrency

| Library | Version | Purpose |
|---------|---------|---------|
| **tokio** | `1.54` | Async runtime for D-Bus portal requests, capture monitoring, and general async work; each PipeWire stream itself runs on a dedicated thread |
| **futures-util** | `0.3` | Future combinators and async utilities |
| **parking_lot** | `0.12` | Timeout-based Mutex (prevents PipeWire threads from freezing) |

### D-Bus & System Integration

| Library | Version | Purpose |
|---------|---------|---------|
| **zbus** | `6` (tokio) | D-Bus client/server (system service communication) |
| **sysinfo** | `0.38.4` (manifest range `0.38`) | System monitoring; compatible with Rust 1.89 |
| **libc** | `0.2` | Low-level C FFI bindings |

**Note**: `zvariant` is no longer a separate dependency — it's merged into `zbus` 6.0.

### Serialization & Data

| Library | Version | Purpose |
|---------|---------|---------|
| **serde** | `1.0.230` (derive) | Serialization/deserialization framework |
| **serde_json** | `1.0` | JSON serialization |
| **lru** | `0.18.2` | Transitive through the pinned `glyphon` revision |

### System & Utilities

| Library | Version | Purpose |
|---------|---------|---------|
| **memmap2** | `0.9` | Memory-mapped file I/O |
| **walkdir** | `2.5.0` | Recursive directory traversal |
| **dirs** | `6.0.0` | Platform-specific directories (config, data, cache) |
| **os_pipe** | `1.2.3` | OS pipe (FIFO) creation |
| **log** | `0.4` | Logging facade (wgpu-api) |

### Observability & Performance (New)

| Library | Version | Purpose |
|---------|---------|---------|
| **tracing** | `0.1` | Structured logging, performance tracing, async task diagnostics |
| **tracing-subscriber** | `0.3` | Tracing backend with env-filter support |
| **criterion** | — | Not included; no benchmark targets are defined |
| **tracy-client** | `0.16` | Optional root profiling feature |
| **dhat** | `0.3` | Optional root heap profiling feature |

## Compatibility Notes

### Minimum Rust Version

The root workspace and standalone `wgpu-api` both declare Rust `1.89`. CI
checks each independent graph with Rust `1.89.0`; run the same checks locally
with these commands:

```sh
cargo +1.89.0 check --workspace --all-targets --all-features --locked
cargo +1.89.0 check --manifest-path wgpu-api/Cargo.toml --all-targets --all-features --locked
```

Root `sysinfo 0.38.x` supports Rust `1.88` and uses infallible `System`
constructors; the `0.39+` line requires Rust `1.95`. The standalone `wgpu-api`
lockfile keeps `ordered-float 5.4.0` because `5.5.1` requires Rust `1.90`,
while wgpu-hal 30 accepts `5.4.0`.

### Critical Compatibility Pairs

| Pair | Constraint |
|------|-----------|
| **wgpu + wgpu-dmabuf** | wgpu-dmabuf 0.1 depends on wgpu 30.0.1 |
| **rapier2d + nalgebra** | **Removed** per ADR 005 — analytical springs are sufficient |
| **resvg + usvg** | resvg 0.51.0 and usvg 0.51.0 — do not upgrade independently |
| **pipewire + pipewire-sys + libspa-sys** | Must be on the same version (0.10.1) |
| **glyphon + cosmic-text + wgpu** | Pinned glyphon revision requires cosmic-text 0.19 and wgpu 30 |

### Upgrade History

| Date | Change | Reason |
|------|--------|--------|
| 2026-11-10 | wgpu-api: added `wgpu = "30"` | Custom GPU backend implementation |
| 2026-11-10 | femtovg **removed** | Replaced by wgpu-api custom renderer |
| 2026-11-10 | rapier2d `0.32` → `0.36.1` | Upgraded, then removed per ADR 005 |
| 2026-11-10 | nalgebra `0.34` → `0.35` | Upgraded, then removed per ADR 005 |
| 2026-11-10 | rapier2d, nalgebra **removed** | ADR 005: analytical springs over general-purpose physics |
| 2026-11-10 | glam `0.28` → `0.29` | Latest compatible version |
| 2026-11-10 | cosmic-text `0.12` → `0.18` | Recommended upgrade |
| 2026-12-31 | fontdb `0.16` → `0.23`, gif `0.13` → `0.14` | Align direct versions with existing transitive dependencies |
| 2026-12-31 | resvg/usvg `0.47` → `0.51` | Use maintained HarfRust/Skrifa SVG text shaping instead of rustybuzz |
| 2026-12-31 | base64 `0.22` → `0.23` | Unify the direct root dependency with usvg's base64 version |
| 2026-12-31 | sysinfo `0.40` → `0.38` | Keep root dependency compatible with declared Rust `1.89` MSRV |
| 2026-11-10 | zbus `4.0` → `6` | Major upgrade; `zvariant` merged into zbus |
| 2026-11-10 | sysinfo `0.33` → `0.40` | Recommended upgrade; constructors now return `Result` |
| 2026-11-10 | tokio `1.0` → `1.54` | Latest stable version |
| 2026-11-10 | serde `1.0` → `1.0.229` | Latest stable version |
| 2026-11-10 | Removed `lazy_static` | Consolidated with `once_cell` |
| 2026-11-10 | Added `tracing`, `criterion`, `mimalloc`, `crossbeam` | Recommended observability and performance libraries |
| 2026-12-31 | Removed direct `once_cell`, `rgb`, and `criterion` dependencies | No source or benchmark-target usage; `criterion` was dev-only |

### Active Duplicate Baseline

CI runs `scripts/dependency_report.py` against each Linux/all-features graph.
It uses Cargo metadata, reports immediate upstream owners and edge scopes, and
fails only for a duplicate family or version that is not in the reviewed
baseline. Same-version reuse by multiple dependers is reported, not failed.

| Root workspace family | Active versions | Why retained |
|-----------------------|-----------------|--------------|
| `fontdb` | `0.23`, `0.24` | `cosmic-text`/`wgpu-api` versus `usvg` 0.51 requirements |
| `font-types` | `0.11.3`, `0.12.7` | Read-fonts versions required by the two text stacks |
| `harfrust` | `0.5.2`, `0.16.2` | `cosmic-text` 0.19 versus `usvg` 0.51 |
| `hashbrown` | `0.16.1`, `0.17.1` | `gpu-allocator` versus the wgpu/Naga indexmap stack |
| `miniz_oxide` | `0.8.9`, `0.9.1` | Image/EXR compression versus backtrace |
| `nom` | `7.1.3`, `8.0.0` | Bindgen's `cexpr` versus PipeWire `libspa` |
| `read-fonts` | `0.37.0`, `0.41.0`, `0.47.0` | Independent cosmic-text, swash, and usvg font-stack requirements |
| `roxmltree` | `0.20.0`, `0.21.1` | `fontdb` 0.23 versus `usvg` 0.51 |
| `rustc-hash` | `1.1.0`, `2.1.3` | wgpu/Naga and bindgen/text-stack constraints |
| `shlex` | `1.3.0`, `2.0.1` | Bindgen versus `cc` build dependencies |
| `skrifa` | `0.40.0`, `0.44.0`, `0.50.0` | cosmic-text, swash, and usvg upstream requirements |
| `syn` | `2.0.117`, `3.0.3` | Incompatible proc-macro ecosystem major versions |
| `unicode-width` | `0.1.14`, `0.2.3` | miette versus Naga/textwrap diagnostic dependencies |
| `zocket` | `0.2.3`, `0.3.0` | zbus versus zruntime upstream requirements |

Standalone `wgpu-api` has seven active families: `font-types`, `hashbrown`,
`read-fonts`, `rustc-hash`, `skrifa`, `syn`, and `unicode-width`. Its baseline
is maintained separately in the reporter. The root graph additionally resolves
SVG-stack versions `fontdb 0.24`, `harfrust 0.16.2`, `read-fonts 0.47`, and
`skrifa 0.50` through `resvg`/`usvg`.

`base64` is now one active version (`0.23.1`). The optional `image` AVIF
encoder branch is disabled; `paste 1.0.15` remains in Cargo.lock and is still
reported by `cargo audit`, but is not in the active Linux dependency closure.

### Security and Pin Notes

- `rustybuzz` (RUSTSEC-2026-0206) is absent from both active graphs after the
  upstream `resvg`/`usvg` migration to HarfRust.
- `ttf-parser 0.25.1` (RUSTSEC-2026-0192) remains active through `fontdb`
  0.23, used by `cosmic-text` and `wgpu-api`; RustSec lists no patched release.
- `paste 1.0.15` (RUSTSEC-2024-0436) remains only in the inactive optional
  image AVIF encoder lockfile branch; no fixed release is listed.
- The glyphon pin at `030adffcda5a4c2683fa9ee3383399171d4ad0db` is PR #182's
  `lru 0.18.2` update. crates.io glyphon 0.12.0 still requests `lru ^0.16.2`;
  retain the pin until a suitable release includes the update.
- `resvg`/`usvg` 0.51 and `cosmic-text` 0.19 require Rust 1.89; manifests and
  README declare that minimum. `cargo-audit` install is pinned to 0.23.0 and
  uses `--locked`; yanked-version installer warnings refer to its own lockfile.

## Adding New Dependencies

### Guidelines

1. **Prefer existing dependencies** before adding new ones.
2. **Check version compatibility** with existing dependencies before adding.
3. **Add to the correct crate**: wgpu-api for library code, root for application code.
4. **Update this document** with the new dependency and any compatibility notes.
5. **Run `cargo check`** to verify the dependency resolves correctly.
6. **Run `cargo test`** to verify no existing tests break.

### wgpu-api Dependency Rules

- **No wgpu types** in the public API.
- **No Wayland dependencies** in wgpu-api.
- **No PipeWire dependencies** in wgpu-api.
- Physics modules must remain **pure Rust** (no wgpu, Wayland, or PipeWire).

## Reference

- **Reference library**: `docs/reference/` (detailed docs for each library category)
- **Known issues**: `docs/architecture/known_issues.md`
- **Coding rules**: `docs/architecture/coding_rules.md`
