# Dock Architecture Roadmap

**Purpose:** Track the ownership and interface work needed to make Dock's domain
independent of Wayland, portals, PipeWire, renderer resources, and host services.
This is a staged plan, not an instruction to move every subsystem or create a
crate for each module.

**Planning baseline:** Dock 1.6.4 (`51e497c`, `Harden runtime resource lifecycles`).
The 1.6.5 worktree already contains an in-progress PipeWire/frame-boundary
extraction; this document records its actual scope and the remaining gates.

## Direction and constraints

- Keep mutable Wayland and UI state owned by the main event-loop thread.
- Keep `DomainEvent` data-only; add commands/effects without coupling protocol
  callbacks to `AppState` mutation.
- Give domain objects logical IDs. Protocol object handles stay in their
  platform adapter and are resolved through explicit mappings.
- Preserve renderer ownership of GPU resources and the `wgpu-api` public API's
  independence from raw `wgpu` types.
- Treat stream, frame, session, worker, and GPU-resource lifetimes separately;
  every long-running worker needs bounded communication and an explicit stop/join
  owner.
- Prefer internal modules until a boundary has a stable contract or an
  independent consumer. Do not create overlapping Wayland abstractions.

## Current 1.6.5 worktree status

- **PipeWire frame boundary — partial:** `pipewire-api` is a workspace member
  with renderer-neutral owned frames, checked mapped-buffer copying, SPA format
  offer/parse helpers, stream-state types, and a one-slot latest-frame store.
  It does not own PipeWire initialization, streams, callbacks, or workers yet.
- **Dock capture decomposition — partial:** frame packing, matching, preview
  policy, stream health, portal-session helpers, and portal operations have
  dedicated Dock modules. The existing capture service still owns transport,
  coordination, and worker lifecycle.
- **Renderer-facing video contract — scaffold:** `wgpu-api/src/video.rs` has
  normalized frame metadata and structural validation. Its generic
  `VideoManager` is not the active PipeWire transport, and concrete lease/broker
  and capture adapters are not integrated.
- **Domain/platform separation — not started:** `WindowId` and `OutputId` still
  wrap Wayland `ObjectId`; the listener and app state retain protocol handles.
- **Existing domain foundations:** `AppId`, `ApplicationIdentity`,
  `ApplicationRecord`, `OutputRecord`, and `SystemRegistry` already exist.
  Alias-oriented identity resolution is not centralized, and output records do
  not yet own per-output runtime resources.
- **Portal crate, managed service runtime, process observer, and
  renderer-independent UI core — not started.**

## Implementation sequence

### 0. Finish the in-flight PipeWire boundary

Continue the existing PipeWire milestones in
[`pipewire-vulkan-wgpu-milestones.md`](pipewire-vulkan-wgpu-milestones.md).

- [ ] Move process-wide PipeWire initialization, stream setup, callbacks,
  buffer acquire/return, and worker ownership behind `pipewire-api` while
  keeping portal and preview policy in Dock.
- [ ] Define runtime ownership and serialized initialization/shutdown; expose an
  idempotent signal-and-join stream handle and test startup failure, disconnect,
  callback failure, repeated start/stop, and bounded latest-frame behavior.
- [ ] Connect owned frames to Dock's existing renderer-facing representation
  without a duplicate copy or leaking SPA/PipeWire/renderer types across the
  boundary.
- [ ] Measure frame age, CPU/RSS, worker/FD counts, and retained-frame memory
  against a repeatable baseline; verify live portal capture before claiming the
  extraction complete.

### 1. Reduce `AppState` to composition and event-loop coordination

- [ ] Inventory every field and mutation in `src/state/mod.rs`; assign each to
  platform, domain, UI, service, or render ownership before moving it.
- [ ] Extract cohesive managers with small interfaces rather than wrapping the
  existing state in another all-owning `DockRuntime`.
- [ ] Preserve one main-thread owner for Wayland/UI mutation; use bounded
  channels for worker results, not a broad `Arc<Mutex<AppState>>` conversion.
- [ ] Add lifecycle and ownership tests for the extracted managers and keep
  `DomainEvent` as the data-only listener boundary.

### 2. Establish application identity and logical IDs

- [ ] Audit the existing `AppId`, `ApplicationIdentity`, `ApplicationRecord`,
  and `SystemRegistry`; formalize alias relationships and typed alias values
  without adding a duplicate canonical-ID type unless migration requires it.
- [ ] Add explicit resolution/indexing for desktop IDs, Wayland app IDs,
  executable names, Flatpak IDs, and Steam IDs; consolidate service-local
  identity representations only where their semantics match.
- [ ] Keep pin, launch-attempt, process, window, and application identities
  distinct; preserve `ResolutionConfidence` and `ResolutionTrace`.
- [ ] Replace `WindowId(ObjectId)` and `OutputId(ObjectId)` with platform-neutral
  IDs and an explicit Wayland-object-to-domain-ID registry. Audit all call sites
  before migration; do not derive domain identity from protocol object IDs.
- [ ] Test stable identity across title changes, duplicate titles, app aliases,
  process reuse, window close, and output removal.

### 3. Introduce independent output ownership

- [ ] Add an `OutputManager` owning per-output descriptions, scale, dock/surface
  contexts, popup placement, layout, animation, and frame scheduling.
- [ ] Remove ambiguous global display dimensions/current buffer state where a
  per-output owner is authoritative.
- [ ] Specify primary-output selection and dock reassignment on hot-unplug.
- [ ] Test add/update/remove/re-add, scale changes, multiple outputs, and cleanup;
  target the existing partial multi-monitor limitation.

### 4. Define the Wayland adapter after domain IDs are neutral

- [ ] First document the non-overlapping responsibilities of
  `wgpu-api/src/wayland.rs`, `src/gui/wayland.rs`, and `src/listeners/wayland/`.
- [ ] Build `wayland-api` around app-friendly snapshots/events and internal
  protocol handles only after steps 1–3 settle their ownership contracts.
- [ ] Keep output, toplevel, surface, input, scaling, activation, and capability
  tracking at the platform edge; translate events into existing domain events.
- [ ] Preserve the compositor boundary: Dock consumes compositor behavior and
  does not implement placement/stacking/input routing.
- [ ] Validate protocol absence and degraded behavior; test against labwc first,
  then add compositors only through an executable harness.

### 5. Separate portal sessions from transport and capture policy

- [ ] Create `xdg-portal-api` for request/response, ScreenCast, OpenURI,
  file-chooser, session, remote-FD, and typed error contracts.
- [ ] Move portal D-Bus session mechanics out of
  `src/services/pipewire_capture.rs` and direct OpenURI calls out of app code;
  keep preview/window selection policy in Dock.
- [ ] Ensure session close and remote-FD ownership are explicit and tested for
  denial, timeout, malformed response, and teardown.
- [ ] Keep portal source selection and `pipewire-api` format negotiation
  independently testable.

### 6. Standardize service lifecycle and commands/effects

- [ ] Add internal `services/runtime` contracts for start, shutdown, health,
  cancellation, bounded snapshots, errors, and explicit restart policy.
- [ ] Adapt synchronous and asynchronous workers without forcing audio,
  Bluetooth, network, notifications, and capture behind one generic D-Bus
  implementation.
- [ ] Add typed commands for externally-effectful UI actions; services/platform
  adapters execute commands and return events/snapshots.
- [ ] Coalesce high-rate pointer, process, audio, and frame notifications while
  retaining the bounded-channel policy in `docs/architecture/threading.md`.
- [ ] Replace or remove `NotImplemented` recovery placeholders only with
  subsystem-owned, testable lifecycle transitions.

### 7. Consolidate process observation and runtime capabilities

- [ ] Inventory all `sysinfo`/procfs scanners and resolvers, then define one
  process snapshot/provider per Dock process; standalone widget processes may
  keep independent providers.
- [ ] Add capability status (available, unavailable, unsupported,
  permission-required, degraded) at the platform/service boundary and provide
  explicit UI-safe fallbacks.
- [ ] Test process identity reuse, stale data, scanner failure, missing portal,
  missing optional services, and absent fractional scaling.

### 8. Extract the UI core and unify asset/cache policy

- [ ] Make GUI input, colors/theme, layout, actions, and accessibility metadata
  renderer/platform neutral before extracting `dock-ui-core`.
- [ ] Replace SCTK input and `wgpu-api::Color` dependencies with neutral UI
  contracts; keep renderer and Wayland adapters outside the core.
- [ ] Consolidate icon/SVG/font CPU assets under XDG cache paths with bounded
  memory, safe/versioned disk keys, atomic writes, and corruption recovery.
- [ ] Keep GPU textures owned by the renderer; do not let an asset manager
  allocate or destroy renderer resources.

### 9. Establish executable integration coverage and fix documentation drift

- [ ] Replace ignored placeholder compatibility tests with a harness that can
  start labwc and exercise startup, output/window lifecycle, scaling, capture,
  suspend/resume, and recovery where CI resources permit.
- [ ] Maintain unit, service/platform integration, and real runtime test layers;
  report tests requiring a compositor/GPU separately from pure tests.
- [ ] Reconcile the renderer/capture ownership contract, stale Rapier references,
  recovery placeholders, dependency docs, and architecture diagrams against
  current code. Keep one authoritative ownership contract per subsystem.
- [ ] Record release tests and unverified runtime/performance conditions without
  claiming unsupported compatibility or performance improvements.

## Release and completion gates

An API boundary is complete only when its dependencies point inward, public
contracts do not expose implementation handles, resources have a defined owner
and shutdown path, failure behavior is typed and testable, and its consumers
actually use the interface. A crate that only duplicates types is scaffolding,
not an extracted subsystem.

Before a release, run root workspace formatting, all-target/all-feature check,
strict Clippy, and all-feature tests, plus the separately locked `wgpu-api`
format/check/test suite. Run live Wayland/portal/PipeWire/GPU validation for
affected runtime behavior when available, and state clearly when that gate was
not performed.