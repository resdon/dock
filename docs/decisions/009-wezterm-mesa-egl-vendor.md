# ADR 009: Select Mesa EGL for Host WezTerm Launches

**Status:** Accepted

**Date:** 2026-12-26

**Supersedes:** ADR 008's container-as-normal-launch decision.

## Context

Dock launches WezTerm using the same bare `wezterm` command as the user's Labwc
keybind. A controlled host comparison found that the default EGL vendor path
did not produce a WezTerm toplevel, while setting only
`__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json`
caused Labwc to report a WezTerm toplevel. This isolates EGL vendor selection
as the narrowest tested difference; it does not establish that llvmpipe or a
particular renderer is required.

The previously tested rootless Podman route also opened a window, but it
changes the user identity, home/config, session environment, D-Bus, GPU access,
and runtime at once. The user subsequently confirmed the Mesa-selected host
route works, so the container workaround adds unnecessary code and dependencies.

## Decision

- Keep `org.wezfurlong.wezterm.desktop` as the canonical pin identity and
  dispatch an ordinary icon activation as the shell-free host argv
  `['wezterm']` through `LaunchManager`.
- Set only the request-scoped
  `__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json`
  for ordinary WezTerm command launches. Do not force `LIBGL_ALWAYS_SOFTWARE`,
  `MESA_LOADER_DRIVER_OVERRIDE`, renderer flags, XWayland, or opacity changes;
  do not modify the user's WezTerm configuration or other applications'
  environment.
- Preserve existing WezTerm mux-context cleanup and bounded runtime-log
  diagnostics. File opens and named desktop actions continue through GIO and
  are not changed by the command-launch override.
- Do not keep a container recovery route. WezTerm runtime errors are forwarded
  as diagnostics, while dispatch acceptance and window observation remain
  separate; neither `BAD_DISPLAY` nor an observation timeout starts a second
  launch.

## Consequences

- Normal WezTerm launches retain the host user's configuration, GPU/session
  environment, and normal user identity; only EGL vendor selection is
  specialized.
- Mesa EGL initialization can still fail for other reasons. The override is a
  tested vendor-selection workaround, not a guarantee of application/window
  success or a blanket software-rendering policy.
- WezTerm no longer has a Podman runtime dependency, prepared-image prerequisite,
  or container setup path.
- GIO file/action semantics, launch tracking, confidence-based window
  correlation, and the no-duplicate-on-timeout rule remain unchanged.

## Validation

Unit regressions verify that only canonical ordinary WezTerm command requests
receive the Mesa manifest, file opens and desktop actions retain GIO behavior,
runtime errors and observation timeouts do not redispatch, and file/action
requests remain outside the command-only override. The user confirmed that the
Mesa-selected host launch works.