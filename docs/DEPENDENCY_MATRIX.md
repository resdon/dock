# Dependency Matrix and Verification

This document provides verification commands for dependency compatibility and
health. The root workspace and standalone `wgpu-api` are separate Cargo graphs
with independent lockfiles; `Cargo.toml` files remain the source of truth for
direct dependencies. `scripts/dependency_report.py` reports active Linux
multi-version families against a reviewed baseline rather than requiring zero
duplicates.

## Quick Verification Commands

Run these commands regularly to verify the dependency state:

```bash
# 1. Show all installed dependency versions
cargo tree

# 2. Report both graphs and check their reviewed multi-version baselines
python3 scripts/dependency_report.py

# 3. Check outdated dependencies
cargo install cargo-outdated
cargo outdated

# 4. Check dependency security advisories
cargo install cargo-audit --version 0.23.0 --locked
cargo audit

# 5. Check unused dependencies
cargo install cargo-machete
cargo machete

# 6. Check compilation across all targets
cargo check --workspace --all-targets --all-features --locked

# 7. Check formatting
cargo fmt --all -- --check

# 8. Check for implementation issues without allowing warnings
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
```

## Priority Dependency Checks

These commands verify the most critical dependency relationships in this project:

### wgpu Version Unity

```bash
# Verify only one wgpu version exists in the dependency tree
cargo tree -i wgpu
```

**Expected**: Single wgpu 30.0.1 entry. No duplicate versions.

wgpu-api has a direct wgpu 30 dependency for the custom GPU backend. The root crate uses wgpu 30.0.1, which wgpu-dmabuf 0.1 also depends on.

### SVG Compatibility (resvg ↔ usvg)

```bash
# Verify resvg and usvg version compatibility
cargo tree -i usvg
cargo tree -i resvg
```

**Expected**: resvg 0.51.x depends on usvg 0.51.x. These are tightly coupled — never upgrade one without checking the other.

### Wayland Ecosystem Consistency

```bash
# Verify Wayland client ecosystem
cargo tree -i wayland-client
cargo tree -i wayland-protocols
cargo tree -i smithay-client-toolkit
```

**Expected**: wayland-client 0.31.x, wayland-protocols 0.32.x, smithay-client-toolkit 0.20.x — all compatible within the same ecosystem.

### PipeWire Stack

```bash
# Verify PipeWire bindings consistency
cargo tree -i pipewire
cargo tree -i pipewire-sys
cargo tree -i libspa-sys
```

**Expected**: All three at 0.10.x, aligned with the same PipeWire release.

In the root graph, only `pipewire` is a direct Dock dependency; `pipewire-sys`
and `libspa-sys` are transitive bindings. The reverse-dependency commands above
show those paths and do not imply that Dock source uses their raw FFI directly.
This is the root application's graph; `wgpu-api` has an independent lockfile
and does not implement the XDG portal capture service.

### D-Bus Stack

```bash
# Verify zbus and zvariant compatibility
cargo tree -i zbus
```

**Expected**: zbus 6.12.0 in the current root lockfile (zvariant is used through
zbus; do not infer a separate direct dependency from transitive tree paths).

## Current Dependency Versions

### Core — GPU Rendering & Graphics

| Library | Version | Crate | Notes |
|---------|---------|-------|-------|
| wgpu | 30.0.1 | dock, wgpu-api | Vulkan backend, unified version |
| wgpu-dmabuf | 0.1.x | dock | Depends on wgpu 30 |

### Core — Wayland & Windowing

| Library | Version | Notes |
|---------|---------|-------|
| wayland-client | 0.31.15 | Wayland protocol client |
| wayland-protocols | 0.32.13 | Protocol definitions |
| wayland-protocols-wlr | 0.3.x | Sway/WLR extensions |
| smithay-client-toolkit | 0.20.0 | Client toolkit |
| raw-window-handle | 0.6 | Window handle for wgpu |

### Core — PipeWire

| Library | Version | Ownership / Notes |
|---------|---------|-------------------|
| pipewire | 0.10.1 | Direct root dependency; portal-backed window capture workers |
| pipewire-sys | 0.10.1 | Transitive via `pipewire`; lower-level FFI, not directly used by Dock source |
| libspa-sys | 0.10.1 | Transitive via `pipewire`; SPA bindings behind the safe API |

PipeWire preview buffers are copied to CPU-owned pixels before renderer upload.
PipeWire-to-wgpu DMA-BUF import is not implemented; `wgpu-dmabuf` is used for
the distinct wgpu-to-Wayland output path.

### Physics

| Library | Version | Notes |
|---------|---------|-------|
| glam | 0.29 | Math library used by wgpu-api |
| bytemuck | 1.x | Zero-cost byte casting |

### Image & SVG

| Library | Version | Ownership / Notes |
|---------|---------|-------------------|
| image | 0.25.10 | Direct root dependency; AVIF disabled |
| resvg | 0.51.x | Direct root dependency |
| usvg | 0.51.x | Transitive via resvg; upgrade together |
| tiny-skia | 0.12.x | Transitive SVG raster canvas |
| base64 | 0.23.x | Direct root dependency; one version shared with usvg |
| gif | 0.14.x | Direct in wgpu-api |

### Text & Fonts

| Library | Version | Ownership / Notes |
|---------|---------|-------------------|
| glyphon | 0.12.0 pinned Git revision | Direct in wgpu-api; lru update |
| cosmic-text | 0.19.x | Transitive through pinned glyphon in wgpu-api; text shaping |
| fontdb | 0.23.x / 0.24.x | Direct wgpu-api / transitive usvg |
| font-types | 0.11.3 / 0.12.7 | Root and wgpu-api; required by upstream font stacks |
| harfrust | 0.5.2 / 0.16.2 | Transitive via cosmic-text / usvg |
| read-fonts | 0.37.x / 0.41.x / 0.47.x | Root; wgpu-api uses 0.37.x / 0.41.x |
| skrifa | 0.40.x / 0.44.x / 0.50.x | Transitive font parsing and glyph data |
| swash | 0.2.x | Transitive through cosmic-text |
| ttf-parser | 0.25.1 | Transitive via fontdb 0.23; unmaintained advisory remains |

### Async & Concurrency

| Library | Version | Notes |
|---------|---------|-------|
| tokio | 1.54 | Async runtime with selected features; portal requests and capture monitoring run here, stream loops run on worker threads |
| futures-util | 0.3 | Future combinators |
| parking_lot | 0.12 | Shared state locks; capture callback uses nonblocking access |

### D-Bus & System

| Library | Version | Notes |
|---------|---------|-------|
| zbus | 6.12.0 | D-Bus client/server, including portal requests |
| sysinfo | 0.38.4 locked (`0.38` manifest range) | System monitoring; compatible with Rust 1.89 |
| libc | 0.2.x | C FFI |

### Serialization & Utils

| Library | Version | Notes |
|---------|---------|-------|
| serde | 1.0.230 | Serialization |
| serde_json | 1.0.x | JSON |
| lru | 0.18.2 | Transitive through pinned glyphon |
| memmap2 | 0.9 | Memory-mapped files |
| walkdir | 2.5.x | Directory traversal |
| dirs | 6.x | Platform directories |

## Coupled Dependencies

These dependencies must be upgraded together:

| Pair | Relationship |
|------|-------------|
| **resvg ↔ usvg** | resvg depends on specific usvg version |
| **pipewire ↔ pipewire-sys ↔ libspa-sys** | Same major.minor version |
| **wgpu-api ↔ wgpu** | wgpu-api depends on wgpu 30 |
| **wgpu-dmabuf ↔ wgpu** | wgpu-dmabuf 0.1 depends on wgpu 30 |
| **glyphon ↔ cosmic-text ↔ wgpu** | Pinned glyphon revision expects cosmic-text 0.19 and wgpu 30 |

## Minimum Rust Version

Both root and standalone `wgpu-api` manifests declare Rust `1.89`. CI installs
exactly Rust `1.89.0` and runs these checks independently:

```sh
cargo +1.89.0 check --workspace --all-targets --all-features --locked
cargo +1.89.0 check --manifest-path wgpu-api/Cargo.toml --all-targets --all-features --locked
```

The root graph uses `sysinfo 0.38.x` (MSRV 1.88); `sysinfo 0.39+` requires
Rust 1.95. The standalone lockfile pins `ordered-float 5.4.0`, accepted by
wgpu-hal 30 and compatible with Rust 1.89; `5.5.1` requires Rust 1.90. Stable
CI keeps its separate build-artifact cache, while the MSRV job caches Cargo
registry/Git downloads only.

## Accepted Security Advisories and Pins

- `ttf-parser 0.25.1` (`RUSTSEC-2026-0192`) remains active through `fontdb
  0.23` in the `cosmic-text`/`wgpu-api` text graph; no fixed release is listed.
- `paste 1.0.15` (`RUSTSEC-2024-0436`) is only in the inactive optional image
  AVIF encoder branch. Cargo audit still reports the lockfile record; CI does
  not suppress it.
- `rustybuzz` (`RUSTSEC-2026-0206`) is absent from the active graph after the
  `resvg`/`usvg 0.51` migration to HarfRust.
- The pinned glyphon revision retains PR #182's `lru 0.18.2` change; keep it
  until a crates.io release includes that update. Audit is installed as
  `cargo-audit 0.23.0 --locked`; any yanked-version installer warnings concern
  the audit tool's own lockfile, not Dock's lockfiles.

## Upgrade History

| Date | Library | Old → New | Reason |
|------|---------|-----------|--------|
| 2026-11 | wayland-client | 0.31.14 → 0.31.15 | Compatible release |
| 2026-11 | wayland-protocols | 0.32.9 → 0.32.13 | Compatible release |
| 2026-11 | pipewire | 0.10 → 0.10.1 | Patch release |
| 2026-11 | rapier2d | 0.32 → 0.36.1 | Major upgrade, API changes |
| 2026-11 | nalgebra | 0.34 → 0.35 | Required by rapier2d 0.36 |
| 2026-11 | glam | 0.28 → 0.29 | Compatible release |
| 2026-11 | cosmic-text | 0.12 → 0.18 | Major upgrade |
| 2026-11 | tokio | 1.0 → 1.54 | Latest release |
| 2026-11 | sysinfo | 0.33 → 0.40 | Major upgrade, API changes |
| 2026-12 | sysinfo | 0.40 → 0.38.x | Preserve the declared Rust 1.89 minimum |
| 2026-11 | zbus | 4.0 → 6.0 | Major upgrade, API changes |
| 2026-11 | serde | 1.0 → 1.0.229 | Latest release |
| 2026-11 | image | 0.25 → 0.25.10 | Patch release |
| 2026-11 | once_cell | 1.19 → 1.21 | Unified version |
| 2026-12 | once_cell, rgb, criterion | Removed unused direct dependencies | No source usage or benchmark targets |
| 2026-12 | cosmic-text | 0.18 → 0.19 | Compatible release |
| 2026-12 | fontdb | 0.16 → 0.23 | Align with cosmic-text and remove duplicate fontdb version |
| 2026-12 | gif | 0.13 → 0.14 | Align with image and remove duplicate GIF decoder version |
| 2026-12 | resvg/usvg | 0.47/0.47 → 0.51/0.51 | Move SVG text shaping off unmaintained rustybuzz |
| 2026-12 | base64 | 0.22 → 0.23 | Unify root dependency with usvg |

## Removed Dependencies

| Dependency | Reason |
|------------|--------|
| wgpu 0.20 (wgpu-api) | Dead weight — wgpu-api never imported wgpu types |
| lazy_static | Consolidated with once_cell |
| Slint integration | Unused widget bridge and UI source removed |
| zvariant (separate) | Merged into zbus 6.0 |
| fast_image_resize | Not used by current source; icon scaling uses `image` Lanczos3 |
| cairo-rs | Not used by current application manifests |
| dashmap, crossbeam | No longer direct root dependencies |

## Dependency Health Checklist

- [ ] `python3 scripts/dependency_report.py` reports no unreviewed duplicate versions
- [ ] `cargo audit` advisories are reviewed; accepted unmaintained-crate warnings are documented
- [ ] `cargo machete` shows no unused dependencies
- [ ] `cargo check --workspace --all-targets --all-features --locked` passes
- [ ] `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` passes
- [ ] Coupled dependencies are version-aligned
- [ ] No wgpu type leakage across crate boundaries

## Reference

- **Full dependency docs**: `docs/reference/` (11 files)
- **Architecture deps**: `docs/architecture/dependencies.md`
- **AI instructions**: `docs/AI_INSTRUCTIONS.md`
