# ADR 008: Match WezTerm Launches to the Labwc Binding

**Status:** Superseded by ADR 009

**Date:** 2026-12-26

**Supersedes:** The WezTerm-specific activation choice in ADR 007 only.

This ADR records the temporary container test route. ADR 009 supersedes that
route with the confirmed Mesa-selected host launch.

## Context

The user's Labwc keybind runs `wezterm` directly. Dock previously dispatched
WezTerm's desktop entry through GIO, whose `Exec` command is
`wezterm start --cwd .` and whose launch context can differ from the compositor
keybind. The user's working comparison showed that the exact launch path
matters; renderer flags or an automatic second launch would be speculative and
could create duplicate WezTerm instances.

## Decision

- Temporarily use the previously successful isolated container route as the
  normal WezTerm icon behavior so the user can test it again. Dock does not
  first launch host WezTerm; missing Podman/image/socket prerequisites fail
  diagnostically and do not fall back to the host.
- Keep `org.wezfurlong.wezterm.desktop` as the canonical persisted pin identity
  and continue using `LaunchManager` for request tracking and diagnostics.
- For an ordinary WezTerm icon activation, represent the exact Labwc command as
  the explicit argv `["wezterm"]`, without a shell, desktop-entry arguments,
  GIO launch context, or an `xdg-activation-v1` token, then run that command in
  the prepared rootless Podman image as container UID/GID `0:0`. This is root
  inside Podman's user namespace; Podman itself remains unprivileged on the
  host.
- Do not pass the host home, WezTerm configuration, D-Bus, GPU devices, or
  inherited session environment into the container. Expose only the active
  Wayland socket and minimum display/runtime variables; use the image's private
  home and `WEZTERM_LOG` setting. Unsupported per-pin environment, cwd, or
  activation requirements fail diagnostically rather than being dropped.
- Keep file-open requests and named desktop actions on the GIO desktop-entry
  route. Do not inject renderer, XWayland, opacity, or other app-specific CLI
  flags, and do not retry a container launch because no window appears.
- Retain bounded host WezTerm runtime-log forwarding and exact EGL `BAD_DISPLAY`
  detection for eligible host-dispatched requests; the ordinary icon route no
  longer depends on those diagnostics to select the container.
- Require a user-prepared local image; never pull or build an image during a
  Dock click. Setup and runtime select Podman's `vfs` driver with the same
  Dock-private graphroot/runroot, separate from the user's default Podman store.
  Setup avoids Buildah's build-context overlay path by running the shared
  package preparation script in a temporary container and committing the result
  to the private image store.

## Consequences

- Ordinary WezTerm launches match Labwc's command text but run in an isolated
  Arch image instead of the host environment; host configuration, GPU access,
  and customizations are intentionally unavailable for this test route.
- The process runs as container root (`0:0`) under rootless Podman, not as host
  root; the host-side Podman process remains owned by the Dock user.
- This explicit argv route does not use desktop-entry `DBusActivatable`
  semantics for ordinary icon clicks; this exception is limited to WezTerm and
  does not alter desktop/URI launching for other applications.
- The container uses its private home as the working directory. File opens and
  named desktop actions retain host GIO behavior.
- A successful spawn remains distinct from an observed WezTerm window. Existing
  no-duplicate and observation-timeout behavior remains in force.
- The current normal icon route requires Podman and
  `localhost/dock-wezterm-isolation:1` must be prepared with
  `scripts/setup-wezterm-container.sh`. If unavailable, Dock reports the
  prerequisite failure and does not try the host launch or silently fetch an
  image. The image is stored in Dock's dedicated VFS graphroot, so the setup
  script must be rerun once to populate that store. This is a user-requested
  test mode and should be reevaluated after the user reports its result.

## Validation

Deterministic tests cover canonical-pin-to-argv mapping, shell-free container
route selection, retained GIO routing for file requests and desktop actions,
capability rejection, activation-token suppression, and bounded host
runtime-log forwarding. Tests additionally cover exact runtime-error
classification, PID-scoped log selection, fallback trigger gating, late-window
cancellation, one-shot dispatch, and container argument isolation. Live
compositor/window creation is not inferred from a successful command spawn.