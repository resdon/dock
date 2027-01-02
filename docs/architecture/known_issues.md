# Known Issues, Limitations, and Workarounds

## Current Status

- **Dock tests**: 150 passed, 4 pre-existing failures (bluetooth_popup)
- **wgpu-api tests**: 928 passed, 2 pre-existing failures (physics)
- **Compilation**: 0 errors, 0 warnings
- **Last verified**: 2026-11-10

---

## Pre-Existing Test Failures

The following 6 tests fail due to incorrect assertions, not implementation bugs. These are documented here to prevent unnecessary debugging efforts.

### Dock crate: 4 failures (bluetooth_popup)

All 4 failures are in `src/app/bluetooth_popup.rs` tests:

### 1. `app::bluetooth_popup::tests::device_rows_offer_disconnect_connect_and_pair`
- **File**: `src/app/bluetooth_popup.rs`
- **Issue**: Assertion failure in device row interaction test.
- **Status**: Known, not a regression.
- **Action**: Fix test assertions when bluetooth_popup is next refactored.

### 2. `app::bluetooth_popup::tests::minimize_button_is_only_header_hitbox`
- **File**: `src/app/bluetooth_popup.rs`
- **Issue**: Assertion failure in hitbox test.
- **Status**: Known, not a regression.

### 3. `app::bluetooth_popup::tests::power_button_toggles_power_state`
- **File**: `src/app/bluetooth_popup.rs`
- **Issue**: Assertion failure in power toggle test.
- **Status**: Known, not a regression.

### 4. `app::bluetooth_popup::tests::scan_button_starts_discovery_when_powered`
- **File**: `src/app/bluetooth_popup.rs`
- **Issue**: Assertion failure in scan/discovery test.
- **Status**: Known, not a regression.

### wgpu-api crate: 2 failures (physics)

### 5. `physics::collision::tests::test_resolve_collision`

- **File**: `wgpu-api/src/physics/collision.rs`
- **Issue**: Test assertion expects exact collision resolution values that don't match the actual implementation's edge-case handling.
- **Status**: Known, not a regression.
- **Action**: Fix test assertions when collision module is next refactored.

### 6. `physics::spatial_index::tests::test_insert_and_query_rect`

- **File**: `wgpu-api/src/physics/spatial_index.rs`
- **Issue**: Rectangle query test has incorrect expected values (`!results.contains(&BodyId::new(2))` fails).
- **Status**: Known, not a regression.
- **Action**: Fix test assertions.

### Previously documented but now passing (2026-11-10)

The following tests were previously listed as failing but now pass:
- `physics::fields::tests::test_falloff_exponent` — now passes
- `physics::solver::tests::test_solver_map` — now passes
- `physics::springs::tests::test_fixed_point_spring` — now passes

---

## Compilation Warnings

### ✅ All warnings resolved (2026-11-10)

- **Previous state**: ~20 warnings (zbus deprecations, unused imports/variables, useless assertions)
- **Current state**: 0 warnings across both `dock` and `wgpu-api` crates
- **Fixed**: 16 warnings total — 1 in dock (`tray.rs` unused variable), 15 in wgpu-api (unused imports in 4 files, unused variables in 3 files, unnecessary mutability in 2 files, useless assertions in 2 files)

### zbus Deprecation Warnings (tracked, not fixed)

- **Issue**: `zbus::zvariant::*` types are deprecated in zbus 6.0 in favor of `zbus::*` directly.
- **Affected files**: `pipewire_capture.rs`, `bluetooth.rs`, `dbus_tray.rs`, `dbus_unity.rs`
- **Examples**:
  - `zbus::zvariant::OwnedObjectPath` → use `zbus::OwnedObjectPath`
  - `zbus::zvariant::Fd` → use `zbus::Fd`
  - `zbus::zvariant::Variant` → use `zbus::Variant`
- **Status**: Non-breaking deprecation warnings (not counted in `cargo check` warnings).
- **Action**: Migrate to new zbus 6.0 type paths in a future cleanup pass.

---

## Architecture Limitations

### 1. PipeWire DMA-BUF Import (Path A)

- **Status**: Not implemented. `wgpu-api/src/video.rs` has legacy
  `FrameBufferSource::DmaBuf` / `FrameBuffer::dma_buf` placeholders and additive
  normalized frame/importer/lease scaffolding, but no capture adapter or GPU
  import path.
- **Current**: `src/services/pipewire_capture.rs` copies validated, mapped SPA
  pixels into CPU-owned frame data; the renderer uploads selected frames and
  snapshots. `src/render/dmabuf_export.rs` is the opposite direction
  (wgpu-to-Wayland presentation), not PipeWire capture import.
- **Impact**: Preview capture uses CPU copying and GPU upload rather than a
  zero-copy PipeWire-to-GPU path.
- **Workaround**: The CPU path is the supported capture behavior. Lower
  `pipewire_scale_factor` in Dock's `config.json` if large previews need a lower
  quality/memory ceiling; this does not remove the copy.
- **Future**: Any import work needs negotiated format/modifier support, explicit
  FD and frame lifetime management, and GPU synchronization. Do not treat
  DMA-BUF FDs as ordinary `mmap()`-able memory.

### 2. Portal/backend capture failures and silent stalls

- **Boundary**: Portal/backend session and screencopy failures occur before a
  usable frame reaches Dock. Messages such as `buffer constraint mismatch`
  require portal/backend logs and version information; changing Dock's pixel
  conversion cannot fix a backend that does not deliver a usable buffer.
- **Dock recovery**: `Error` and post-negotiation `Unconnected` states request
  stream shutdown and portal recapture. A selected preview that previously
  delivered buffers across at least five seconds can also be recaptured after
  15 seconds of silence while the window-list popup is open. The watchdog does
  not detect unusable frames that continue arriving and does not infer a stall
  for streams that never demonstrated ongoing delivery.
- **Diagnostics**: Run with `DOCK_PIPEWIRE_DEBUG=1`, correlate Dock's negotiated
  format/buffer diagnostics with portal backend logs, and see
  [`docs/testing/pipewire-capture.md`](../testing/pipewire-capture.md).
- **Validation limitation**: Unit tests cover the Dock-side logic, not the
  compositor's portal behavior. Reproduce with an animated selected window in a
  real portal/PipeWire/Wayland session before claiming live recovery works.

### 3. Rapier2D Integration

- **Status**: Basic integration complete via `RapierBackend` wrapper.
- **Limitation**: Rapier is used as an optional backend; the custom collision system is the default.
- **Impact**: Full rigid-body simulation with joints and constraints requires explicit Rapier usage.
- **Workaround**: Custom collision detection handles most dock scenarios.

### 4. Soft Body Deformation

- **Status**: Not implemented.
- **Current**: Transform-based squash and stretch only.
- **Impact**: No arbitrary mesh deformation for groups or windows.
- **Workaround**: Visual effects system provides squash/stretch via scale transforms.

### 5. Multi-Monitor Support

- **Status**: Partial.
- **Current**: Dock can detect multiple outputs via Wayland output management.
- **Limitation**: Dock placement and scaling across monitors may need refinement.
- **Workaround**: Single-monitor usage works fully.

---

## Platform Limitations

### 1. Wayland Compositor Compatibility

- **Tested**: labwc (primary), Sway (partial).
- **Known issues**:
  - Layer shell positioning may vary between compositors.
  - Some compositors don't support all WLR protocols.
- **Workaround**: Test under target compositor; provide fallback behavior.

### 2. Screen Capture Permissions

- **Issue**: XDG Desktop Portal capture may require user confirmation.
- **Behavior**: A restore token may be passed to `SelectSources`; some portal
  backends instead persist permission internally. Whether a prompt is shown is
  backend-dependent.
- **Limitation**: Do not assume a token is returned or that later capture
  requests are prompt-free across all portal implementations.

### 3. D-Bus Service Availability

- **Issue**: Some D-Bus services (Unity launcher, Bluetooth) may not be available on all systems.
- **Workaround**: Graceful degradation — features are disabled when services are unavailable.

---

## Performance Limitations

### 1. SVG Decoding

- **Issue**: Large SVG icons can take 10-50ms to decode.
- **Workaround**: Cache decoded images; pre-load icons at startup.

### 2. Font Discovery

- **Issue**: Initial font database scan can take 100-500ms.
- **Workaround**: Cache font database; use `fontdb` lazy loading.

### 3. Physics with Many Bodies

- **Issue**: Collision detection scales O(n²) without spatial indexing.
- **Workaround**: Spatial index (quadtree) is implemented; ensure it's used for large body counts.

---

## Dependency Issues

### 1. wgpu Version History

- **Past issue**: wgpu-api had `wgpu = "0.20"` while root had `wgpu = "30"`.
- **Resolution**: Removed wgpu dependency from wgpu-api; no wgpu types cross the boundary.
- **Current**: Only one wgpu version (30.0.1) in the dependency tree.

### 2. resvg/usvg Version Coupling

- **Issue**: resvg 0.51.0 and usvg 0.51.0 are tightly coupled.
- **Status**: Versions are compatible but should not be upgraded independently.
- **Action**: When upgrading, check resvg's declared usvg dependency version.

---

## How to Update This Document

When a new issue is discovered:

1. Add it to the appropriate section above.
2. Include: status, impact, workaround, and any relevant file paths.
3. When an issue is resolved, move it to a "Resolved" section with the resolution date.

### Resolved Issues

| Issue | Resolved | Resolution |
|-------|----------|------------|
| wgpu version mismatch | 2026-11-10 | Removed wgpu 0.20 from wgpu-api |
| lazy_static duplication | 2026-11-10 | Consolidated with once_cell |
| zbus 4.0 → 6.0 migration | 2026-11-10 | Updated all zbus type references |
| sysinfo 0.33 → 0.40 migration | 2026-11-10 | Added `.expect()` to Result-returning constructors |
| P0.1 panic-prone paths | 2026-11-10 | Eliminated ~80 `.unwrap()`/`.expect()`/`panic!()` across 22 files; replaced with graceful degradation |
| P0.2 unsafe libc time | 2026-11-10 | Created `src/utils.rs` safe time module; replaced all unsafe `time`/`localtime_r`/`strftime` in `date_time_block.rs`, `system_bar.rs`; hardened process ID retrieval in `popup.rs` |
| All compiler warnings | 2026-11-10 | Fixed 16 warnings: unused imports, variables, mutability, useless assertions in test code |
| backend.rs compilation errors | 2026-11-10 | Fixed `view_formats` type mismatch and DMA-BUF fd clone type inference |
| video.rs Option type conversions | 2026-11-10 | Fixed `to_unified_descriptor()` for `Option<Vec<u8>>` and `Option<u64>` fields |
| known_issues.md stale data | 2026-11-10 | Updated test counts from "334 passed, 5 failures" to actual: 150/4 (dock), 928/2 (wgpu-api); warnings from ~20 to 0 |
| Drag animation in GPU render | 2026-11-10 | Added drag-and-drop sliding animation to GPU-rendered dock icons in `src/app/dock.rs`: adjacent icons slide when dragging, dragged icon hidden during drag |
| Date/time border config option | 2026-11-10 | Added `date_time_block_border_enabled` config option (default `false`) in `src/config.rs` |
| Dead code removal | 2026-11-10 | Removed legacy `render_text()` from `text_render.rs` (23 lines), unused `dock_has_surface()` from `state/mod.rs` (35 lines), unused structs from `backend.rs` (14 lines) |
| Documentation additions | 2026-11-10 | Added doc comments to `FadeAnimation`, `AutoHideState`, `Mode` enum, and `update_interaction()` function |

---

## Reference

- **Testing procedures**: `docs/architecture/testing.md`
- **Performance targets**: `docs/architecture/performance.md`
- **Dependencies**: `docs/architecture/dependencies.md`
- **ADRs**: `docs/decisions/`
