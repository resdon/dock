# PipeWire + Vulkan + wgpu Unified Frame Pipeline — Milestones

**Status:** Tracking document (active roadmap)  
**Related:** `docs/architecture/pipewire.md`, `docs/architecture/renderer.md`, `docs/architecture/WAYDOCK_WGPU_BACKEND.md`, `docs/contracts/renderer.md`, ADRs in `docs/decisions/`  
**Scope:** Dock window/screen/camera capture rendering via PipeWire, normalized frame ingestion, Vulkan-backed wgpu rendering/composition, DMA-BUF/CPU-copy import paths, and the planned separation between the Dock capture coordinator and a PipeWire transport crate.

## Purpose

Define an incremental, verifiable implementation plan for a unified video frame pipeline:

- **One normalized frame representation** for supported PipeWire sources (screen, window, camera, other nodes), regardless of transport (DMA-BUF or mapped CPU-copy) or pixel layout (RGB/YUV, single/multi-plane).
- **Vulkan-only, wgpu-centered rendering** where renderer/app code consumes normalized frames/textures, not PipeWire/SPA buffer internals.
- **Explicit buffer lifetime and synchronization** (frame leases, bounded in-flight frames, GPU-completion-aware release for DMA-BUF).
- **Safe fallbacks** (a validated CPU-copy/upload path remains available when zero-copy import is unsupported; prefer negotiated SHM when the producer offers it, and do not claim SHM negotiation unless the SPA data type is constrained and verified).

This document tracks implementation progress from current Dock behavior toward the target architecture.

## Invariants (must hold throughout)

- **Renderer owns GPU resources.** Import/conversion/upload paths create/update textures via renderer/backend-owned APIs only.
- **No raw PipeWire buffers outside capture ownership.** App/renderer never receive `pw_buffer`, raw SPA data pointers, or borrowed SHM slices with unmanaged lifetimes.
- **Prompt producer-buffer release.** Mapped buffers are returned after copying; DMA-BUF leases are held only until GPU read/completion as defined by sync policy.
- **No render-thread blocking.** No subprocesses, no blocking waits on GPU/semaphores in the render loop; bounded async completion/release queues.
- **No steady-state hot-path allocations/churn.** Reuse textures, staging buffers, bind groups, and pipelines; bounded caches and in-flight frames.
- **Event-driven rendering.** Render/composite on new frame or composition change; latest-frame policy per source (drop stale frames).
- **Vulkan-only backend for this pipeline.** Fail clearly on missing Vulkan capabilities instead of silently changing backend semantics.
- **Explicit fallbacks.** Unsupported format/modifier/import/sync path => a supported CPU-copy/conversion fallback (using negotiated SHM when available) with diagnostics, never crash.

## Current baseline (codebase)

| Area | Current state | Notes |
|---|---|---|
| Capture service | `src/services/pipewire_capture.rs`, `src/services/capture/{frame,preview_policy}.rs` | Portal ScreenCast + per-stream PipeWire threads, format negotiation, copied frame packing, preview policy, window binding/monitoring |
| Video API/types | `wgpu-api/src/video.rs` | Legacy stream/frame abstractions plus M1 normalized descriptors/validation and importer/lease interfaces; no live capture adapter |
| GPU backend | `wgpu-api/src/backend.rs`, `wgpu-api/src/renderer.rs`, `wgpu-api/src/texture.rs` | wgpu/Vulkan resource ownership, texture registration/upload/render integration |
| DMA-BUF export | `src/render/dmabuf_export.rs` | Output/export-related path (not PipeWire frame import) |
| Consumers | `src/app/window_list.rs`, `src/render/*` | Popup/thumbnail rendering consumes capture results |

**Known gaps vs target:** A Dock capture coordinator and concrete frame/release broker, live transport ownership in the existing `pipewire-api` crate, isolated Vulkan external-memory importer, explicit GPU-completion-based DMA-BUF release, multi-plane YUV import+GPU conversion pipeline, and a descriptor-driven live negotiation/import/render boundary.

## Planned crate and ownership boundaries

This is a target architecture, **not the current implementation**. The root
`Cargo.toml` currently depends directly on `pipewire`; portal/session handling,
stream workers, and window bindings remain in `src/services/pipewire_capture.rs`.
Pure preview policy and portal helpers have been extracted under
`src/services/capture/`. The root-workspace `pipewire-api` crate now defines
renderer-neutral stream/frame contracts and mapped-buffer copying, but it does
not own the live transport. The migration must preserve the working CPU-copy
path while progressively moving ownership.

| Layer | Planned location | Owns | Must not own |
|---|---|---|---|
| Dock capture coordinator | `src/services/capture/` | XDG ScreenCast D-Bus requests and sessions; portal permissions, remote-FD/node-ID association, window-to-stream matching, selected-window policy, inactive snapshots/downscaling, application-level retry/recapture, service health, and event-loop wakeups | Borrowed PipeWire buffers, PipeWire loop internals, renderer GPU resources |
| PipeWire transport | `pipewire-api/` crate | Target ownership: process/runtime initialization policy, remote-FD connection, PipeWire loops/worker threads, stream creation and shutdown, SPA negotiation, callback buffer acquisition/return, layout validation, owned CPU frame copies, and low-level stream state/errors | XDG portal or D-Bus calls, Dock window/application IDs, popup/selection policy, settings, wgpu/Vulkan resources |
| Renderer/video | `wgpu-api/` | Texture allocation/reuse, uploads, conversion/rendering, GPU synchronization and retirement | Portal sessions, PipeWire streams/workers, Dock window matching |

`pipewire-api` is already a root-workspace member with `launch-core`; `wgpu-api`
remains excluded and retains its independent lockfile. Move the direct
`pipewire` dependency from the root package to `pipewire-api` only when the
transport implementation is migrated and the application façade delegates to
it. `pipewire-api` must not depend on `wgpu-api`, `zbus`, or Wayland crates; keep
its dependency surface to PipeWire/SPA plus only the minimal error/logging
needs. The root lockfile covers `pipewire-api`; do not add a separate lockfile
for that workspace member or merge the existing `wgpu-api` dependency graph.

### Frame and lifecycle boundary

- Start with a small `pipewire-api::CapturedFrame` containing owned pixels and
  validated, renderer-neutral metadata (dimensions, format, stride/planes,
  crop when present, generation, and sequence/timestamp). No `pw_buffer`, SPA
  pointer, `StreamRc`, or PipeWire loop type may escape the crate.
- Keep `pipewire-api` independent of `wgpu-api`: a Dock-side adapter converts
  the crate's owned frame into the existing normalized `wgpu-api` frame types.
  Before implementation, verify that the conversion does not duplicate
  validation rules or copy pixel bytes a second time. If shared frame types
  prove necessary, make that a separately reviewed boundary decision; do not
  introduce an implicit crate dependency to solve it.
- The portal coordinator owns portal sessions and permissions. It transfers an
  owned remote-FD handle and node ID into a transport stream; the transport
  closes only the FD ownership it receives, while the coordinator closes the
  portal session only after its associated streams have stopped. Define whether
  a remote FD is duplicated per stream or shared by one runtime before exposing
  the API.
- Treat PipeWire initialization as process-wide unless the underlying API
  proves otherwise: one runtime owner initializes it, and global shutdown must
  not run until every stream loop and worker is joined. Multiple stream handles
  must not independently race a global init/uninit sequence.
- Expose a latest-frame snapshot and stream status/events, not an unbounded
  frame channel. Slow consumers must observe replacement/drop of stale frames,
  with monotonically changing sequence/generation information and bounded
  retained memory.
- Make stop semantics explicit and idempotent. Explicit shutdown must signal
  and join the worker and release its PipeWire objects/FD; joining must happen
  off the Wayland thread. `Drop` may signal as a fallback but must not block or
  be presented as a substitute for awaited/explicit shutdown. No worker may be
  detached during normal shutdown.
- Keep low-level stream state/negotiation recovery in `pipewire-api`; keep
  portal retries, window re-matching, and recapture policy in Dock. Errors must
  cross the boundary as typed, actionable values, not panic or opaque strings.

`wgpu-api/src/video.rs` is a generic video/rendering API, not the PipeWire
transport. Before integrating it, audit the active semantics of `VideoManager`
and its public users: clarify or rename it to a render/texture manager only if
that accurately describes its ownership and an API-compatibility plan exists.
Do not move PipeWire workers into `wgpu-api` or claim its DMA-BUF scaffolding is
an active capture path.

## Target component mapping

| Target component | Responsibility | Suggested location | Replaces/evolves |
|---|---|---|---|
| Dock capture coordinator / source registry | Portal lifecycle, stable Dock source IDs, window bindings, preview policy, recapture, and event-loop notifications | `src/services/capture/*` | Dock-specific parts of `pipewire_capture.rs` |
| PipeWire runtime / stream | Connection, stream lifecycle, negotiation, callbacks, buffer dequeue/return, stream status | `pipewire-api/src/*` | PipeWire worker/thread/callback logic in `pipewire_capture.rs` |
| Owned frame boundary | Validated frame metadata and owned CPU payload; later, a release token for leased producer memory | `pipewire-api` public types plus a Dock-side adapter to `wgpu-api/src/video.rs` | Implicit raw-buffer handoff |
| Preview policy / frame store | Selected full-resolution frame, inactive snapshots, downscaling, and latest-frame selection | `src/services/capture/*` | App-specific policy currently mixed into stream data |
| Lease/release routing | Bounded producer lease tracking and owner-thread release after GPU completion | PipeWire owner plus renderer completion interface, integrated by Dock | A producer lease owned or released by the renderer thread |
| `VulkanImporter` | DMA-BUF/external memory import, capability checks, unsafe boundary | `wgpu-api/src/gpu/import/*` (or backend import module) | new (currently CPU upload path dominant) |
| `TexturePool` | Reusable imported/normalized/upload textures and bind resources | `wgpu-api/src/gpu/texture_pool.rs` / `wgpu-api/src/texture.rs` | existing cache/reuse patterns |
| `WgpuRenderer` integration | Compose normalized textures only | `wgpu-api/src/renderer.rs`, app render consumers | format-specific handling in consumers |
| Conversion shaders/pipelines | YUV/multi-plane -> RGBA normalization | `wgpu-api/src/shaders/*`, pipeline cache | new |

## Milestone tracker

| ID | Milestone | Status | Dependencies | Exit verification |
|---|---|---|---|---|
| M0 | Architecture/contracts/scaffold alignment | [x] | — | Docs/contracts/ADR drafted, baseline audited, `cargo check` |
| M1 | Normalized frame + lease API scaffolding | [~] | M0 | Types/traits compile, no behavior regression, tests for metadata/lease state |
| M2 | Dock coordinator separation + `pipewire-api` transport extraction | [~] | M1 | Compatibility façade delegates to the new workspace crate; bounded frames, joined workers, no portal/window/GPU leakage, capture regression and stress checks |
| M3 | Canonical mapped CPU-copy fallback + texture pooling | [~] legacy exists | M1,M2 | Correct RGB upload/conversion, texture reuse, no steady-state churn |
| M4 | Single-plane DMA-BUF import (Vulkan interop) | [ ] | M2,M3 | Supported modifiers/formats imported, FD/lifetime safe, deterministic fallback |
| M5 | Multi-plane/YUV formats + GPU conversion | [ ] | M3,(M4 opt.) | NV12/P010/I420/YUY2/UYVY support or safe fallback, correct color handling, cached pipelines |
| M6 | Explicit synchronization + async completion-based release | [ ] | M1,M4 | Bounded in-flight leases, no premature reuse/corruption, implicit/explicit sync policy enforced |
| M7 | Integration, recovery, performance hardening | [ ] | M3–M6 | Hotplug/renegotiation/device-loss recovery, perf/memory budgets met, diagnostics |

Status legend: `[ ]` not started, `[~]` partial/legacy, `[x]` complete.

## Milestone details

### M0 — Architecture/contracts/scaffold alignment
- [x] Audit current buffer acquire/convert/release flow in `src/services/pipewire_capture.rs` and `wgpu-api/src/video.rs`
- [x] Document normalized `FrameDescriptor`/`FrameMemory`/`PlaneLayout`/lease semantics and threading/ownership contract
- [x] Add ADR for unified capture-render import boundary and fallback policy (Vulkan-only renderer, CPU-copy fallback required; negotiated SHM when offered)
- [x] Define capability/negotiation matrix (formats, modifiers, color metadata, sources)
- [x] Verify: `cargo check`, docs cross-links updated

### M1 — Normalized frame + lease API scaffolding
- [x] Introduce/align normalized source, format, plane, descriptor, memory, timestamp, token, completion, and lease interface types in `wgpu-api/src/video.rs`; descriptor/frame validation checks dimensions, crop bounds, plane spans, shared-memory bounds, and DMA-BUF FD indices
- [x] Add `ExternalFrameImporter`/`ImportPath`/`ImportSupport` scaffold interfaces (no runtime behavior change required initially)
- [ ] Add a concrete lease/broker abstraction for latest-frame and owner-thread release dispatch; the current `FrameLease` trait is only an interface
- [ ] Adapt existing capture->video boundary behind adapters (preserve current behavior)
- [~] Verify descriptor, crop, plane-span, shared-memory, and DMA-BUF FD-table validation with unit tests; concrete lease transitions and live capture-adapter behavior remain pending because no broker or adapter is integrated

### M2 — Dock coordinator separation + `pipewire-api` transport extraction

Keep the public `PipewireCaptureService` façade and current CPU-copy behavior
stable while extracting in small, reviewable steps. Do not move the entire
5,000+ line service into a crate in one change, and do not run old and new
capture backends concurrently against the same portal streams.

- [x] Begin internal extraction by moving borrowed-buffer packing, crop handling,
  and black-border trimming into `src/services/capture/frame.rs`; retain the
  service façade and validate unchanged behavior with existing frame tests.
- [x] Characterize exact frame bytes for padded rows with a nonzero chunk offset
  and for valid cropped frames; retain the existing RGB, invalid-crop, and
  exact-black border tests.
- [x] Extract pure selected-frame and inactive-snapshot refresh decisions into
  `src/services/capture/preview_policy.rs`; keep worker shutdown and recovery
  operations in the service while their ownership remains coupled.
- [x] Extract Dock's silent-stream arrival timing and recovery threshold into
  `src/services/capture/stream_health.rs`; keep selected-stream shutdown and
  recapture actions in the capture service.
- [x] Characterize stable Wayland window-ID bindings for two windows with the
  same title, including title changes after binding.
- [ ] Continue separating coordinator and remaining Dock policy from the
  transport; pure policy modules remain Dock-owned and are not transport APIs.
- [x] Extract title normalization and ordered stream-title matching into the
  pure `src/services/capture/matching.rs` policy module. Add deterministic tests
  for escape/hash handling, match precedence, exclusions, app-ID filtering, and
  existing stream bindings; the service façade still owns timeout-protected
  locks and constructs the candidate snapshot.
- [x] Extract bounded portal-session closure and de-duplication of removed
  sessions into `src/services/capture/session.rs`; the Dock coordinator retains
  service lifecycle and determines when sessions can be closed.
- [x] Move portal restore-token persistence and stream-size validation into
  dedicated session/portal helpers while keeping the existing paths, bounds,
  and default capture size unchanged.
- [x] Move ScreenCast session creation, source selection, capture start, and
  remote-FD acquisition into `src/services/capture/portal.rs`; the capture
  façade retains call ordering and owns stream workers.
- [ ] Characterize live unbound-window binding and capture baseline
  CPU/RSS/frame-age and worker/FD counts for a repeatable multi-window scenario.
  Existing tests cover selected preview policy, silence/terminal recovery,
  portal-session cleanup, shutdown, and pure matching. Keep content-based crop
  in Dock policy unless an explicit API decision establishes it as transport
  normalization.
- [ ] Continue splitting Dock policy from transport under
  `src/services/capture/`: coordinator, monitor, frame store, and
  notification/wakeup responsibilities remain in the large service. Keep this
  as an internal refactor with the existing service façade and behavior.
- [x] Create `pipewire-api/` as a root-workspace member (Rust 1.89 MSRV) and
  establish renderer-neutral `CapturedFrame`, `BufferChunk`, `FrameLayout`,
  and `FrameCrop` types plus checked mapped-buffer copying. Keep XDG portal and
  Dock identifiers out of the public API.
- [x] Define renderer-neutral `StreamConfig`, preferred frame dimensions,
  stream state/error vocabulary, and a nonblocking one-slot `LatestFrameStore`
  with monotonically increasing per-stream sequence numbers. These contracts
  are not wired to live workers yet.
- [ ] Implement the concrete stream handle's explicit, idempotent
  signal-and-join shutdown contract; the crate currently owns no PipeWire
  runtime or worker.
- [x] Move raw-video SPA format-offer serialization into `pipewire-api`; verify
  serialized POD validity and preferred-size fallback without changing the
  offered packed formats, size bounds, or frame-rate range.
- [x] Move negotiated raw-video POD validation and width/height/format-ID
  extraction into `pipewire-api`; test malformed and non-video POD rejection
  and preserve the negotiated format ID for Dock's existing frame path.
- [ ] Move PipeWire process initialization/connection, per-node loop and worker
  ownership, stream setup, callback buffer access, checked crop/offset/stride
  handling, and CPU-copy publication into the new crate. Keep capture policy
  and portal D-Bus orchestration in Dock.
- [ ] Define how process-wide initialization and shutdown are serialized across
  streams; the runtime must outlive all stream workers, and repeated start/stop
  must not race global teardown.
- [ ] Move the direct `pipewire` dependency from root `dock` to
  `pipewire-api`; preserve the root workspace lockfile and leave the separate
  `wgpu-api` lockfile/graph untouched. Verify root dependency reporting and
  installation native prerequisites after the move.
- [ ] Add the Dock-side owned-frame adapter to the existing renderer-facing
  representation. Avoid a second pixel copy, repeated validation, or exposing
  PipeWire/SPA/wgpu/Vulkan types across the boundary.
- [x] Add a one-snapshot `LatestFrameStore` with a monotonic sequence and
  nonblocking publication/reads; consumers can retain old snapshots, so their
  ownership must be included in any total-memory budget.
- [ ] Integrate the store and stream-state reporting into each live worker.
  Keep low-level stream failure signaling in the crate and app-level
  recapture/rebinding in Dock.
- [ ] Define shutdown as signal + worker join + FD/stream release; ensure joins
  occur in the blocking pool/off the Wayland thread and test idempotence,
  startup failure, callback failure, disconnect, and repeated start/stop.
- [ ] Audit `wgpu-api/src/video.rs` `VideoManager`/`VideoStream` ownership and
  call sites; document the generic GPU-side role and make any rename a separate
  API decision. Do not include an unused PipeWire dependency in `wgpu-api`.
- [ ] Extend the passing pure format-offer/parser and mapped-copy tests with
  fake/injectable lifecycle tests for FD ownership and worker joins,
  bounded-frame tests under a slow consumer, then a PipeWire integration source
  where available and a real portal multi-window test. Keep portal denial,
  timeout, missing node, format renegotiation, silent stall, terminal stream
  state, and shutdown cases recoverable.
- [ ] Compare the new path to the recorded baseline for frame correctness,
  startup latency, CPU, RSS, retained frame bytes, worker/FD counts, and frame
  age. No migration is complete on compilation alone; require no regressions in
  current previews, and document any measurable trade-off.

### M3 — Canonical mapped CPU-copy fallback + texture pooling
- [ ] Normalize supported packed formats (BGRx/BGRA/RGBA/RGB baseline) to renderer-consumable textures; do not claim a negotiated SHM path unless SPA data-type negotiation is explicitly constrained and verified
- [ ] Reuse persistent textures/staging buffers by `(source,size,format,generation)`; avoid per-frame churn
- [ ] Keep conversion/upload off hot render path where possible; bounded upload queues
- [ ] Preserve downscale/thumbnail behavior for window list if required
- [ ] Verify: visual correctness, resize/renegotiation, steady-state allocation/VRAM behavior, `cargo check`

### M4 — Single-plane DMA-BUF import (Vulkan interop)
- [ ] Probe Vulkan external-memory/modifier capabilities and build validated modifier/format support table
- [ ] Implement isolated unsafe importer (single-plane): FD duplication, modifier/layout validation, import/cache, safe retirement
- [ ] Negotiate DMA-BUF params (mandatory + don't-fixate + supported CPU-copy fallback; use SHM when offered and verified) correctly
- [ ] Integrate with wgpu-compatible texture usage/lifetime; copy-to-owned texture if required by interop constraints
- [ ] Fallback to SHM on unsupported modifier/import failure/device constraints
- [ ] Verify: supported single-plane streams render, import failures fallback cleanly, no FD/resource leaks

### M5 — Multi-plane/YUV formats + GPU conversion
- [ ] Extend negotiation/parsing for NV12, P010, I420/YV12, YUY2/UYVY (capability-driven)
- [ ] Implement GPU conversion path to normalized RGBA (WGSL shader + cached pipelines/bind groups) as baseline
- [ ] (Optional/advanced) Vulkan multi-plane import + YCbCr path behind strict boundary
- [ ] Plumb and apply color metadata (range/matrix/transfer/primaries) with SDR-safe defaults
- [ ] Verify: format correctness (fixtures/visual), pipeline/bind-group reuse, fallback behavior

### M6 — Explicit synchronization + async completion-based release
- [ ] Implement lease registry with in-flight bounds and completion notifications
- [ ] Tie DMA-BUF buffer release to GPU read completion (no CPU blocking in render loop)
- [ ] Support implicit sync baseline; negotiate/use explicit sync timeline metadata when supported by producer/driver/path
- [ ] Document and enforce queue/ownership/layout transition rules at Vulkan-wgpu boundary
- [ ] Verify: soak tests for corruption/reuse hazards, bounded leases, correct release ordering

### M7 — Integration, recovery, performance hardening
- [ ] Integrate unified pipeline into all video consumers (window list/popups/camera/screen as applicable)
- [ ] Device-lost/reset recovery: rebuild caches/importers/pipelines and rebind streams safely
- [ ] Enforce budgets (in-flight frames, textures per source, staging memory, cache eviction)
- [ ] Add diagnostics: import path, fallback reasons, drops, renegotiations, latency/age, FD/lease counts
- [ ] Verify: end-to-end manual matrix (multi-source, hotplug, close/reopen, format changes), perf/memory targets, `cargo check` + relevant tests

## Verification checklist (per milestone where applicable)

- [ ] `cargo check` passes (workspace)
- [ ] Relevant unit/integration tests added or updated and passing
- [ ] No raw PipeWire buffer/FD lifetime escapes capture boundary
- [ ] Mapped buffers released immediately after copy; DMA-BUF leases released only after safe GPU consumption point (M6+)
- [ ] No per-frame texture/pipeline/bind-group/staging allocations in steady state
- [ ] Bounded in-flight frames and bounded caches enforced
- [ ] Unsupported format/modifier/import path falls back with actionable diagnostics
- [ ] Wayland + PipeWire manual validation performed for affected capture/render scenarios
- [ ] Root workspace and Rust 1.89 checks include `pipewire-api`; `wgpu-api` remains separately checked with its own lockfile
- [ ] PipeWire API has no dependency on `wgpu-api`, `zbus`, Wayland, or Dock-specific window types
- [ ] Explicit shutdown joins every worker and closes owned FDs; `Drop` is only a nonblocking signal fallback

## Progress log

- **2027-01-02:** Reviewed the PipeWire crate proposal and added a staged `pipewire-api` extraction plan. The crate now exists with owned-frame copy and lifecycle/frame-store contracts, but portal/window policy remains in Dock, renderer ownership remains in `wgpu-api`, and a live transport plus worker/FD shutdown gates are still required before M2 can be marked complete.
- **2027-01-02:** Began M1 with normalized frame metadata and structural validation in `wgpu-api/src/video.rs`; tests cover valid/truncated CPU storage, empty/missing geometry, stride/span boundaries, crop bounds/overflow, shared-memory indexing, and DMA-BUF FD-table errors. Stable/MSRV checks and both test suites passed. The legacy CPU-copy runtime path remains unchanged; concrete lease/broker and capture adapter are still pending.
- **2027-01-02:** Completed M0. Added the video-frame contract, ADR-010, and PipeWire/renderer/reference cross-links. Audited the active mapped CPU-copy path; no runtime behavior changed. Locked all-target/all-feature workspace check and local Markdown target validation passed.
- **2027-01-02:** Began M2 with an internal extraction of PipeWire frame packing, crop handling, and black-border trimming into `src/services/capture/frame.rs`. The public service façade and runtime behavior are unchanged; all 30 focused capture tests passed. This is an initial module split only; portal/session and transport extraction remain pending.
- **2027-01-02:** Added direct frame-packing characterization for nonzero chunk offsets with padded rows and for exact valid-crop output bytes/ownership. These tests complement existing RGB, invalid-crop, black-border, preview-policy, recovery, session, and shutdown coverage; multi-window resource baselines and transport extraction remain pending.
- **2027-01-02:** Extracted pure selected-frame and inactive-snapshot refresh decisions into `src/services/capture/preview_policy.rs`; worker shutdown/recovery and portal ownership remain in the service. Focused policy and PipeWire tests pass; this is still an internal Dock refactor, not the `pipewire-api` boundary.
- **2027-01-02:** Added a service regression for two same-title windows retaining separate stable window-ID bindings after a title change. Live compositor matching and resource baselines remain unverified.
- **2027-01-02:** Added boundary coverage for a PipeWire chunk that wraps at the mapped-slice boundary and for shared-memory plane offsets, and documented the frame-copy helper's invalid-crop fallback. These tests validate current behavior; they do not establish format-specific plane semantics or a live transport boundary.
- **2027-01-02:** Added `pipewire-api` as a root-workspace member and moved validated mapped-buffer row/crop copying behind its renderer-neutral owned-frame contract. Dock still owns the PipeWire runtime/workers and retains black-border trimming; transport worker implementation, explicit join lifecycle, and live capture baselines remain pending.
- **2027-01-02:** Moved the silent-stream watchdog's monotonic arrival-time tracking and threshold decision into a Dock-owned `stream_health` module, leaving worker shutdown and recapture in the façade. Deterministic threshold/reset tests pass; no live portal behavior or timing was changed.
- **2027-01-02:** Added public `StreamConfig`, `FrameSize`, stream state/error types, and a nonblocking one-slot `LatestFrameStore` to `pipewire-api`. Six new tests cover dimension validation, terminal-state classification, replacement/clear sequencing, lock contention, and sequence exhaustion; the contracts are not yet connected to live workers.
- **2026-11-10:** Created milestone tracking document (`M0` tracking started). Initial baseline mapped to `src/services/pipewire_capture.rs`, `wgpu-api/src/video.rs`, `wgpu-api/src/backend.rs`, and render consumers.
