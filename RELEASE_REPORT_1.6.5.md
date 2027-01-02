# Dock 1.6.5 Architecture and Verification Report

**Review date:** 2027-01-02

**Baseline:** branch `1.6.4`, commit `51e497c` (`Harden runtime resource lifecycles`)
**Release scope reviewed:** the existing worktree delta from 1.6.4, plus the
portal panic fix and PipeWire lint fix made during this review.

## Executive summary

The 1.6.5 worktree is a substantial, incremental PipeWire/frame-boundary
extraction. It adds a workspace `pipewire-api` crate with pure data/format
contracts and checked owned-frame copying, splits Dock capture policy and
portal helpers into smaller internal modules, and introduces normalized frame
metadata/validation scaffolding in `wgpu-api`. The existing Dock capture service
still owns PipeWire transport/workers, and the renderer-facing video manager is
not wired into live capture.

The 1.6.5 release metadata was prepared in this review, and all automated
workspace/renderer checks listed below passed. Live compositor, portal,
PipeWire, GPU visual, and performance validation were not performed. The larger
state-ownership, identity, output, and platform-boundary roadmap remains open;
see [`docs/architecture/dock-architecture-roadmap.md`](docs/architecture/dock-architecture-roadmap.md).

## Work included in the 1.6.5 worktree

### PipeWire and capture boundary

- Added `pipewire-api/` to the root workspace without moving the live PipeWire
  runtime into it yet.
- Added renderer-neutral owned-frame contracts and checked mapped-buffer copy
  logic covering dimensions, crop, row stride, offset, and wrapped chunks.
- Added raw-video SPA offer serialization and negotiated-format parsing with
  malformed/non-video POD rejection and preferred-size fallback.
- Added stream configuration/state/error contracts and a nonblocking
  single-slot `LatestFrameStore` with monotonically increasing sequence values.
- Split Dock-specific frame packing/black-border handling, title matching,
  preview refresh policy, silent-stream health decisions, session cleanup, and
  portal ScreenCast helpers into `src/services/capture/` modules. The existing
  capture service remains the compatibility façade and still owns live
  transport, workers, and recovery coordination.
- Updated PipeWire architecture, threading/lifetime, renderer, reference, and
  known-issue docs; added the video-frame contract and ADR-010 for the
  frame/import boundary.

### Renderer-facing video scaffolding

- Expanded `wgpu-api/src/video.rs` with normalized frame metadata, format and
  memory descriptors, validation of dimensions/crops/plane spans/shared-memory
  ranges/FD indices, and importer/lease interfaces.
- Kept GPU allocation and actual texture ownership inside the renderer. The
  public types are scaffolding: no concrete lease broker, renderer import path,
  or active PipeWire adapter is present.
- Updated error exports, crate exports, and local API guidance. The separate
  `wgpu-api` crate remains outside the root Cargo workspace.

### Review fixes and release metadata

- Replaced the portal session helper's `unique_name().unwrap()` with a checked
  error path and added tests for valid, missing, and empty D-Bus names.
- Removed two redundant `u32` casts identified by strict Clippy in
  `pipewire-api/src/negotiation.rs`.
- Prepared package metadata for `1.6.5` in `Cargo.toml`, `Cargo.lock`,
  `PKGBUILD`, the CI branch filters, README badge, and testing docs.
- Added this report and the staged architecture roadmap. The existing
  untracked `TEST_REPORT.md`, `nohup.out`, and `scripts/__pycache__/` were not
  overwritten or included in this report's changes.

## Changes still required

### In-flight API work

- `pipewire-api` still lacks process-wide initialization/runtime ownership,
  per-node stream setup, callback buffer acquire/return, worker supervision,
  explicit signal-and-join shutdown, and live-worker integration of the frame
  store.
- Portal D-Bus operations remain in Dock; there is no `xdg-portal-api` crate.
- `VideoManager` and the normalized frame contracts have no concrete adapter to
  the active Dock capture path. DMA-BUF import, GPU conversion, explicit sync,
  and completion-based buffer release remain future work.

### Core architecture

- `AppState` remains a broad composition/state owner despite existing state
  submodules; no manager-level ownership decomposition is complete.
- `WindowId` and `OutputId` still wrap Wayland `ObjectId`, and protocol handles
  remain connected to domain state. The logical-ID mapping is not implemented.
- `AppId`, `ApplicationIdentity`, `ApplicationRecord`, and `SystemRegistry`
  already provide useful application/domain foundations. What remains is an
  explicit alias-oriented identity index and consolidation of service-local
  identity forms, not inventing those model types from scratch.
- No independent `OutputManager`, full hotplug/reassignment behavior, or
  capability-status model is implemented; `SystemRegistry` already stores
  `OutputRecord`s but does not own per-output runtime resources.
- No `wayland-api`, managed service runtime, process observer, or
  renderer-independent `dock-ui-core` exists. Wayland responsibilities among
  `wgpu-api/src/wayland.rs`, `src/gui/wayland.rs`, and
  `src/listeners/wayland/` still need a documented ownership map before adding
  another overlapping adapter.
- Asset/cache unification, end-to-end command/effect routing, recovery state
  machines, and the compositor integration harness remain follow-up work.
- Architecture contract drift and ignored compositor placeholders need a
  separate cleanup/verification pass.

The recommended order is to finish the in-flight transport boundary, then
refactor state ownership, introduce platform-neutral application/window/output
identity, and establish per-output ownership before adding more crates. The
full checklist and exit criteria are in the architecture roadmap.

## Verification

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | Passed. |
| `cargo fmt --manifest-path wgpu-api/Cargo.toml -- --check` | Passed. |
| `cargo check --workspace --all-targets --all-features --locked` | Passed after the 1.6.5 metadata update. |
| `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` | Passed. |
| `cargo clippy -p pipewire-api --all-targets --all-features --locked -- -D warnings` | Passed. |
| `cargo clippy --manifest-path wgpu-api/Cargo.toml --all-targets --all-features --locked -- -D warnings` | Passed. |
| `cargo test -p dock --lib services::capture::portal::tests --locked` | Passed: 3 tests. |
| `cargo test -p dock --lib --locked` | Passed: 675 tests. |
| `cargo test -p pipewire-api --locked` | Passed: 15 tests before the cast-only cleanup; the post-cleanup all-feature workspace suite also passed. |
| `cargo test --workspace --all-features --locked` | Passed; Dock library reported 680 tests, and workspace/doc-test suites completed with no failures. Compositor-dependent tests were ignored. |
| `cargo test --manifest-path wgpu-api/Cargo.toml --locked` | Passed: 928 unit tests; doc tests reported 9 passed and 4 ignored. |
| `git diff --check` | Passed. |

Two earlier broad test invocations were cancelled before returning results;
they are not counted as evidence. The later complete workspace test command
above finished successfully.

## Environment and runtime limits

- OS/kernel: Linux `7.3.11-zen1-2-zen`, x86_64.
- Rust: `rustc 1.95.0 (59807616e 2026-04-14)`.
- Session: Wayland (`WAYLAND_DISPLAY=wayland-0`); compositor identity was not
  captured.
- GPU, Vulkan driver, and display refresh rate were not captured in this review.
- No live portal capture, compositor compatibility matrix, GPU visual check,
  resource soak, benchmark, or comparable CPU/RAM/frame-age measurement was
  performed. No performance or cross-compositor support improvement is claimed.

## Release state and conclusion

Commit `de3813e` is on branch `1.6.5` and was pushed to `origin/1.6.5`; upstream
tracking is configured. The remote had no `1.6.5` branch at the initial check.
No version tag or release archive was created, and the GitHub Actions run status
was not checked. Local automated checks passed, but live Wayland/GPU/capture
validation is outstanding.

**Conclusion: INCOMPLETE** — the source branch is published and local automated
checks are green, but live runtime validation remains outstanding.