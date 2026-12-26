# ADR 007: Native Application Launch Manager

**Status:** Accepted

**Date:** 2026-12-25

## Context

Dock previously reduced a pin to an app-ID string and launched a general-purpose
shell script. That mixed pin identity, activation selection, and window
observation, depended on custom desktop `Exec` parsing, and made it difficult
to distinguish an accepted request from a process or window. A delayed or
missing window must not cause an automatic duplicate launch.

## Decision

- Define portable request, target, capability, result, pin, and lifecycle
  contracts in the standalone `launch-core` crate. Keep the Wayland Dock UI and
  future Windows/macOS/BSD launch adapters out of this migration.
- Use one `LaunchManager` for Dock-originated application launches. Use Rust GIO
  on Linux for desktop-entry parsing/activation, `DBusActivatable` semantics,
  launch context, and URI dispatch. Direct targets use validated argv without a
  shell.
- Keep `PinId` distinct from desktop/application identity. Migrate ordered
  string arrays to schema v3 while preserving unresolved entries as explicit
  compatibility targets and preserving the existing UI projection.
- Select only a backend that can honor required request capabilities. Report
  unsupported environment, cwd, file, and activation-context requirements.
  Keep the existing scale behavior explicit; D-Bus activation may not inherit
  process environment overrides.
- Track accepted dispatch, child process, application, and window observations
  separately. Use click-derived xdg-activation tokens best-effort. Never launch
  again merely because no window appeared; permit a compatibility route only
  before dispatch when resolution definitively cannot find a legacy target.
- Keep StatusNotifier item activation and menu operations on their protocol
  endpoint. Normalize migrated WezTerm pins to the typed desktop-entry target
  and launch them through GIO; only remove inherited mux context and provide a
  default warning log level when not overridden. Forward warnings/errors from
  newly created WezTerm runtime logs asynchronously. Do not bypass desktop-entry
  semantics to inject renderer or window-system command-line flags. The later
  Labwc-matched WezTerm command path is a scoped amendment recorded in ADR 008.

## Consequences

- Existing pins are upgraded losslessly when the file is writable; state and
  rendering retain the string projection during transition.
- Linux desktop entry behavior follows GIO rather than Dock's whitespace-based
  `Exec` cleanup. The Linux backend adds a GIO/GLib link dependency; Arch
  packaging already provides `glib2` and `pkgconf`.
- A successful activation request is not proof of process startup or a visible
  window. The manager reports timeout and weak matches honestly.
- Cross-platform launch contracts are reusable, but Dock's Wayland, PipeWire,
  renderer, and window tracking remain Linux-specific.

## Validation

Core, resolver, persistence, async tracker, route-selection, and lifecycle tests
are deterministic and do not require launching real apps or a live session bus.
Linux package/build verification covers the GIO native dependencies. Actual
Windows/macOS/BSD backends and broad application compatibility matrices remain
future work.