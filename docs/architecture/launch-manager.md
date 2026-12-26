# Application Launch Manager

## Purpose and scope

Dock routes application launches through one `LaunchManager`. The launch core
defines portable pin, request, capability, result, and lifecycle contracts in
`launch-core/`; the Linux adapter in `src/launch/linux.rs` resolves XDG entries
and dispatches them through GIO, or spawns explicit argv targets without a
shell. This does not make the Wayland Dock itself cross-platform; Windows,
macOS, and BSD adapters remain future work.

The framework keeps three concepts separate:

- **Pin identity** (`PinId`) remains stable when a target is resolved or renamed.
- **Launch intent** (`Desktop`, explicit `DesktopFile`, `Uri`, explicit
  `Command`, or a temporary `LegacyAppId`) describes how the user asked the OS
  to activate an app.
- **Observed identity** carries app IDs, desktop IDs, executable evidence, and
  a confidence score; a launcher PID is not assumed to be the application PID.

```mermaid
flowchart LR
  Click[Dock application input] --> Request[Typed LaunchRequest]
  Request --> Manager[LaunchManager]
  Manager --> Worker[Launch worker]
  Worker --> GIO[GIO desktop or URI activation]
  Worker --> Argv[Explicit argv spawn]
  Argv --> WezTerm[Host WezTerm + Mesa EGL vendor]
  Worker --> Compat[Declared legacy adapter]
  GIO --> OS[Desktop / D-Bus / URI handler]
  Argv --> OS
  Compat --> OS
  OS --> Observe[Wayland and process observations]
  Observe --> Tracker[LaunchId tracker]
```

## Dispatch policy

- Desktop entries are resolved using `XDG_DATA_HOME` and ordered
  `XDG_DATA_DIRS`, including nested desktop IDs and `Hidden` overrides. GIO
  parses and launches the winning entry; Dock does not split `Exec` text.
- GIO owns `DBusActivatable` behavior. URI targets go to the selected GIO URI
  handler (file URIs use GIO's content-type default). A selected `.desktop`
  file is parsed/activated directly through GIO. Explicit commands use separate
  argv elements and never pass through a shell.
- A required environment, cwd, files, or activation-context requirement is
  checked against the selected backend before dispatch. Unsupported required
  behavior returns a diagnostic instead of being silently dropped. For GIO
  desktop launches, file arguments are supported when the entry accepts either
  files or URIs; this includes URI-only `%U` entries such as PCManFM-Qt. The
  normalized GTK/Qt scale policy is the default explicit adapter policy.
  PCManFM-Qt desktop and command launches preserve inherited session scale
  variables; other desktop entries keep the existing normalization.
  D-Bus-activated applications may not inherit environment overrides, which is
  reported.
- In a Labwc session, the Linux adapter reads `QT_QPA_PLATFORMTHEME` from
  `$XDG_CONFIG_HOME/labwc/environment` (or `$HOME/.config/labwc/environment`)
  and applies it to GIO desktop/URI launches, explicit commands, and the legacy
  adapter. It reads only plain `KEY=VALUE` assignments; it never sources the
  file or interprets shell syntax such as `export`. This keeps Qt applications
  launched by Dock on the compositor's configured platform theme even when
  Dock was started with a different inherited value. Explicit per-pin set or
  remove overrides take precedence. D-Bus activation may not propagate this
  per-request launch-context environment to the activated service.
- An ordinary PCManFM-Qt pin uses the shell-free `pcmanfm-qt` command, matching
  the working Labwc keybind rather than invoking its desktop entry. It passes no
  implicit folder argument; caller-supplied file arguments are retained.
  Dock also omits the optional activation token for this command to match the
  keybind's launch context. The shared Labwc theme policy applies to this
  command, while inherited `QT_STYLE_OVERRIDE` is preserved. File opens and
  desktop actions remain GIO desktop-entry requests.
  Qt portal-registration and single-instance messages remain application
  diagnostics and are not suppressed by Dock; the portal-registration warning
  alone is not treated as a launch failure or proof of a style mismatch.
- Legacy string pins migrate to stable `PinId` records with a `LegacyAppId`
  target. At runtime, Dock first resolves desktop entries; a missing entry may
  use the declared launcher compatibility adapter. Steam game pins become typed
  `steam://rungameid/...` requests. WezTerm pins retain their canonical
  `org.wezfurlong.wezterm.desktop` identity, but an ordinary icon launch selects
  Labwc's exact command, `wezterm`, as a no-shell host argv target. The request
  sets `__EGL_VENDOR_LIBRARY_FILENAMES` to
  `/usr/share/glvnd/egl_vendor.d/50_mesa.json`; it does not force llvmpipe or
  override the user's WezTerm renderer/configuration. Dock retains the usual
  inherited host session, GPU, and user configuration, aside from its existing
  mux-context cleanup and the request-scoped EGL vendor selection. File opens
  and named desktop actions remain GIO desktop-entry requests.
- The Mesa-selected host route is the only WezTerm icon-launch path. Dock
  forwards new or appended WezTerm warning/error log lines as diagnostics, but
  neither a correlated `BAD_DISPLAY` error nor an observation timeout triggers
  a second route. The user confirmed the host route works with the Mesa EGL
  vendor selection; the previously tested container route has been removed.

## Lifecycle and observation

`Resolving → Dispatching → Accepted` describes only the request. Direct child
metadata is reported separately and identifies whether it is an application
candidate or a compatibility helper. Later process, application, and window
observations are correlated by `LaunchId`; exact process/app/desktop identities
outrank resolver-supported executable evidence, which outranks heuristic
matching. Ambiguous matches are left unassigned.

The optional `xdg-activation-v1` token is requested from the click serial and
surface for backends that use activation context. Dock waits at most 80ms, then
dispatches without a token; late tokens cannot cause a second dispatch. The
Labwc-matched WezTerm and PCManFM-Qt commands deliberately skip token requests
to match their keybind invocation. A missing window after eight seconds changes
the observation status to `ObservationTimedOut`, emits a warning containing
the launch ID, pin ID, and requested target, and never retries the accepted
launch. Recent window events are briefly retained to cover the race where a
compositor announces a new toplevel before the activation worker reports
acceptance.

The manager worker sends events through an eventfd-backed wake path so GIO,
desktop-tree scans, and child waits do not block Wayland dispatch. Window
observations come from `foreign_toplevel`; they do not require a PID. Process
ancestry and executable evidence remain supplemental and confidence-qualified.

## Pin persistence

`pins.json` uses schema version 3 and an ordered `pins` list. Each record has a
stable pin ID, optional display name, platform-scoped target and matching hints,
and explicit cwd/environment set/remove overrides. Future platform keys are
preserved while Linux reads or updates the document. Legacy string arrays are
migrated in place when writable; order, duplicate entries, and unresolved IDs
are retained. Existing UI code continues to use the ordered string app-ID
projection during the migration.

Pin saves use a same-directory temporary file, fsync, atomic rename, and
user-only file permissions. Unsupported schema versions are not overwritten.

## Testing

- `cargo test -p launch-core --locked` covers serialization, migration,
  capabilities, and lifecycle transitions without Wayland or GIO.
- `cargo test --lib launch:: --locked` covers XDG precedence, nested and hidden
  desktop entries, one-route dispatch, token timing, child exits, observation
  timeout, confidence-ranked matching, no-retry behavior, Mesa EGL request
  scoping, Labwc theme parsing and per-pin override precedence, PCManFM-Qt token
  and inherited-style-override policies, diagnostic-only WezTerm runtime
  errors, PID-scoped log forwarding, and GIO file/action preservation.
- `cargo test --lib cache::persistence::tests --locked` covers migration,
  round trips, ordering, metadata preservation, and unknown-schema safety.
- Package prerequisites are Rust/Cargo plus `pkgconf`; runtime GLib/GIO comes
  from the existing `glib2` dependency. WezTerm uses the host command and has no
  Podman/image setup requirement. Other OS launch adapters are deferred.