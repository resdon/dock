# Generic GUI Models

## Purpose and Boundary

`src/gui/` contains declarative models plus a built-in `wgpu-api` command adapter,
a pointer/keyboard runtime, and a Wayland surface registry. Models describe layout,
texture references, animation specifications, dynamic values, bindings, and
interaction routes. The adapter renders the built-in button, read-only
label/image/progress-meter, text-field, table, popup-menu, section, header, and
footer variants into renderer-neutral
`wgpu-api::DrawCommand`s. The runtime performs hit testing and input state updates,
then returns actions for the host to execute.

The host still creates/configures/maps/destroys Wayland surfaces, owns the
`wgpu-api::Renderer` and GPU resources, resolves texture keys, submits and presents
frames, supplies application data, advances declarative animations, interprets
dynamic bindings, and executes actions. Models do not create external resources.

The model has no persistence or wire-format contract. Applications that load or
save these values must choose a format and validate decoded data before use; the
GUI module does not silently repair malformed input.

## Composition

- `GenericWindow<Section, Footer>` holds root geometry, capabilities, an optional
  `WindowHeader`, ordered sections, and an optional footer. Sections and footers
  are generic so hosts can provide their own component types.
- `WindowSection` and `WindowFooter` hold typed elements. The built-in
  `WindowElement` composes buttons, read-only labels and images, progress meters,
  text fields, tables, and popup menus. A progress meter uses a normalized
  fraction and theme surface/accent colors.
- `WindowHeader` holds a title and optional controls. Built-in component and
  header-control IDs must be unique within the containing window.
- Buttons keep a stable interaction `id` separate from their displayed `label`;
  the constructor defaults the label to the ID for compatibility. A button can
  override its label color and use a logical-pixel corner radius; the default
  remains theme-colored text and square corners.
- `ElementBehavior` carries shared visibility, enablement, opacity, hit testing,
  layout, texture states, animation descriptions, bindings, event routes, focus,
  accessibility, and application-defined metadata.

IDs are local references, not globally registered identities across the
application. The built-in window validator requires component and header-control
IDs to be unique within one window, including buttons attached to table columns.
Table row and column IDs, and nested popup-menu item IDs, also participate in the
window-wide interactive ID scope so focus and action lookup remain unambiguous.
Hosts must check cross-window references and any broader uniqueness rules their
application requires.

## Coordinates, Units, and Resource Ownership

- Positions and dimensions use logical pixels relative to the owning parent.
- Drag-selection anchors, updates, and bounds use that same parent-relative
  logical-pixel space.
- Texture UVs are normalized in `[0, 1]`; valid texture regions have positive
  width and height.
- Animation durations and delays are seconds; keyframe offsets are normalized
  timeline positions in `[0, 1]`.
- Text-field cursor and selection indices count Unicode scalar values, not
  grapheme clusters or UTF-8 bytes.

`CustomTexture` stores an application-defined key and UV region only. It does not
load, own, or validate the existence of the referenced asset. Renderers resolve
keys and own their GPU resources. Animation, event, and command descriptions are
also inert until the host interprets them.

## Layout, Stacking, and Accessibility

`LayoutPolicy::resolve_size(preferred, available)` resolves each component's
preferred dimensions using its fixed, content, fill, or percentage mode and
clamps the result to min/max bounds. It is a single-component sizing helper, not a
parent layout engine: the host computes content sizes, distributes `grow` and
`shrink` weights, assigns positions, and writes the resolved geometry into the
model before rendering. The built-in renderer does not apply flex allocation.

For built-in siblings within a window, larger `layout.z_index` values are drawn
later and therefore appear above lower values; equal values retain model order.
Pointer hit-testing uses the same ordering and picks the last-painted eligible
target. The policy applies independently to window children and section/footer
elements; it does not define ordering between separate Wayland surfaces.

`GuiWindowRuntime::accessibility_snapshot()` returns a fresh, validated semantic
tree with roles, labels, descriptions, logical-pixel bounds, inherited enabled
state, focus, selection, text values, and checked state. Built-in labels and roles
are fallbacks; explicit `AccessibilityMetadata` overrides them. Hosts may expose
the snapshot through their platform accessibility bridge. Route focus or
activation requests with `perform_accessibility_action()` (or its
`GuiSurfaceRegistry` surface wrapper); activation follows the same hit-testing
and event/action queue as pointer input. Hosts still drain and execute queued
actions. The runtime does not itself implement AT-SPI or Wayland accessibility
protocols.

For keyboard traversal, positive `ElementBehavior::tab_index` values are visited
first in ascending order; zero and unspecified entries follow in model order;
negative entries are omitted from Tab traversal. A direct accessibility focus
request may still focus a node with a negative tab index if the node is otherwise
focusable and enabled.

## Validation and Failure Handling

Simple value types expose `is_valid()` checks for finite geometry, ordered bounds,
non-empty identifiers, valid normalized UVs, bounded opacity, animation timing,
dynamic values, and nested metadata. Constructors establish useful defaults but
do not make later direct public-field mutations safe; consumers should validate
models after construction or updates and before applying them.

`Table::validation_errors()` and `PopupMenu::validation_errors()` return
`GuiValidationError` values with a path relative to the validated object and a
human-readable reason. They check structural relationships in addition to leaf
values:

- Every table row has one cell per column; row and column IDs are unique; a
  single-selection table has no more than one selected row.
- Popup IDs are unique through nested submenus, submenu nesting is bounded to 32
  levels, and an active item refers to a visible, enabled, non-separator entry.
- Two-way bindings must read from a writable model path or element property;
  literal values and command arguments are read-only sources.

Validation is observational: it reports errors and never mutates the input.
There is no general-purpose fixer because replacing IDs, changing layout, or
truncating user data would require application-specific policy. Interaction
helpers clamp text cursor/range positions and reject drag updates whose bounds
would overflow, leaving the last valid selection unchanged.

`build_draw_commands()` validates on each call for safety. For repeated frames
where the model is unchanged, create a `ValidatedGuiWindow` and call its
`draw_commands()` method; its immutable borrow prevents ordinary safe mutation
while it skips the repeated structural validation pass. Drop the wrapper before
updating the model, then validate again.

Visibility and enablement are inherited constraints: a visible/enabled child
cannot override a hidden/disabled ancestor. Opacity is a multiplier and composes
through the window, section, and child hierarchy. Renderer output and runtime
hit-testing use the same parent visibility and enablement rules.

Generic windows default to a 12-logical-pixel rounded background and outline.
`corner_radius` is validated as finite and non-negative, then clamped to half the
smaller window dimension during rendering. If a custom background texture is
used, the host should provide matching transparent rounded corners; child
content is not masked to the rounded contour, so keep it inset from the corner
area where it could otherwise draw over the rounded frame. A section background
whose bounds exactly match the root window inherits its corner radius, preventing
the full-panel section fill from covering the rounded window background with
square corners; smaller sections keep their normal rectangular backgrounds.

Tables default to 1-logical-pixel continuous borders around the viewport,
headers, rows, and cells. `TableBorders` can select dashed, continuous, or no
border treatment, choose all/horizontal/vertical sides, and override thickness
at table, row, and column scope; top-only and bottom-only sides are available
for non-overlapping separators. A row border applies to the row perimeter;
column borders apply to header/cell edges. `TableRow::font_size` optionally
overrides the derived cell-text size in logical pixels.

Validation of generic containers is intentionally shallow. `GenericWindow` checks
its own fields and optional header but cannot inspect arbitrary section/footer
types. `WindowSection<Element>` and `WindowFooter<Element>` validate their own
metadata, not generic element payloads. Validate each built-in `WindowElement`
and application-specific element explicitly. The GUI module does not check
whether binding targets, command IDs, texture keys, or font names exist in the
host environment.

## Consumer Responsibilities

`AppState` owns a `GuiSurfaceRegistry` at `generic_gui`. The registry retains the
surface proxy and runtime until it is unregistered or the registry is dropped;
unregister surfaces as part of their Wayland destruction lifecycle. Register an
existing `WlSurface` and a validated built-in `GuiWindow` with the registry.
Dock routes pointer events for registered surfaces from `PointerHandler` and keyboard focus,
press, repeat, and release events from the Wayland keyboard handler. These events
are removed from the ordinary dock/desktop-file handlers once claimed by a GUI
surface. Focused-key input is consumed by that GUI runtime.

Pointer processing returns whether model or rendered visual state requires a
redraw; pointer-position bookkeeping alone does not. Key-press processing returns
whether built-in navigation/editing handled the key, while key release reports
whether it was delivered to a focused component. These return values do not
guarantee that no action was emitted when they are false. Registry routing reports
whether an event belonged to a registered/focused surface; pointer routing also
separately reports whether a redraw is needed. Hosts should drain queued actions
independently of redraw scheduling.

To render a registered surface, call `GuiSurfaceRegistry::draw_commands` with the
surface, theme, and a texture-key resolver. Submit the returned commands using the
host-owned `wgpu-api::Renderer`, then attach/commit/present its output through the
host's existing Wayland surface lifecycle. Drain actions with
`GuiSurfaceRegistry::take_actions`; action payloads identify built-in operations
or host command IDs and are never executed by the registry.

The consuming UI must additionally:

1. Validate root and nested models at input/update boundaries, and present or log
   `GuiValidationError` paths where available.
2. Resolve texture keys and fonts using renderer-owned resources; handle missing
   resources without assuming the model can detect them.
3. Supply application-specific layout/data, resolve dynamic bindings, animate
   declarative animation specs, and execute or handle returned actions. The
   built-in runtime handles basic pointer/keyboard hit-testing, focus, text entry,
   table selection/sorting/scroll offsets, and window move/resize requests; it does
   not implement arbitrary data-source evaluation or animation playback.
4. Define serialization/versioning and any safe migration or repair policy.
5. Convert coordinate spaces explicitly when communicating with a renderer or
   window system that uses a different space.

## Review and Verification Scope

The model, renderer-adapter, and runtime unit tests cover validation, command
generation, hit testing, focus, editing, menu/table interactions, and action
creation. They do not create real Wayland surfaces or prove compositor input,
focus, presentation, or GPU texture resolution; those integration paths require a
live host/compositor test. The generic GUI registry is application infrastructure
and is not currently used to create Dock's existing popup surfaces automatically.

## Standalone Mounted-Volume Widget

`src/bin/volume_widget.rs` is a separate executable (`volume-widget`) that uses
the generic GUI models and renderer without starting Dock's `AppState`. Run it
with `cargo run --bin volume-widget`; the installed package also provides a
`Volume` desktop entry. The separate `desktop-settings-widget` binary has its
own `Desktop Settings` desktop entry as well. The volume panel creates a
420×360 logical-pixel `wlr-layer-shell` surface. A direct launch defaults to
the top-right of the first discovered output; a dock launch positions it beside
the clicked status strip on that output. The panel is non-exclusive and occupies
its own top layer. Its rows keep the 50%-larger vertical spacing from the
240×240 design, while horizontal content scales to fit the 420-pixel width. The
five visible rows remain available through
the existing scrollbar and wheel controls.

`services::mounted_volumes` scans Linux mountinfo and queries eligible local
block, optical, and supported remote filesystems with `statvfs` every second by
default. Kernel pseudo-filesystems are filtered out. Storage I/O stays on a
worker thread; changed snapshots signal the Wayland event loop through a bounded
channel and eventfd. The header's refresh control wakes that worker for an
immediate scan; the close control exits the standalone widget. Network, Keyboard,
Audio Mixer, and Bluetooth use a matching top-right red close square; it closes
only when the pointer is released inside the control. Each row shows a
36-pixel icon, the volume title followed by
`|` and its mount path (for example, `System drive | /`), used/total/free
capacity, and a normalized usage bar. The 420×360 logical-pixel panel gives
drive labels a wider text column and retains up to 64 characters of each title.
The panel background uses an 18-logical-pixel rounded corner radius with transparent pixels outside
its silhouette. When more than five volumes are mounted, a vertical scrollbar
appears; its thumb can be dragged, and the wheel remains available for scrolling.
Usage bars are about 323.8 logical pixels wide, with 10 pixels between each
thumbnail and its title, capacity text, and usage bar. The system mount remains first;
remaining rows are grouped as local disks, removable drives, optical media, then
remote/cloud mounts, with names sorted alphabetically within each group.
Double-clicking a visible volume row opens its mount point with the user's default
file manager through `xdg-open`; a single click does not launch anything. Capacity
is best-effort: inaccessible or zero-sized mounts have no meter value.
Mounted-volume text uses the bundled `Noto Serif` font and the shared widget
palette: the heading and volume names are light blue, capacity/usage text and
meters are green, empty/scanning states are yellow, and unavailable capacity or
scan errors are red. The row layout and controls are unchanged. Shared typography
and semantic color tokens are maintained in `src/bin/shared/widget_style.rs` for
reuse by standalone widgets.

The standalone Dock Settings panel reuses this status-widget renderer and the
bundled Noto Serif font. A left-side tab list separates Dock, Layout, App Tray,
Systray, Time, Date, User, Desktop, Effects, and each standalone widget. Layout
controls adjust the dock edge margin and icon spacing plus the gaps for the
status strip, running-app grid, system tray, and time/date block. Each position
value has a numeric text field and decrement/increment controls; numeric fields
accept bounded integer input and commit it with Enter. The User tab controls
whether the username row and account menu are shown, its font size, and its
horizontal and vertical offsets relative to the date/time surface; the default
horizontal offset is 12 logical pixels. The Time and Date tabs each expose
independent horizontal and vertical text offsets. These placement settings are
persistent and included in the clock render cache key so edits redraw
immediately.
Settings-window drag motion is coalesced to the final pointer position in each
Wayland pointer frame, computed from the current window origin, and clamped to
the output bounds; invalid or out-of-surface pointer coordinates are ignored.
Dock-level changes continue to save the complete existing `DockConfig` and
request reconfiguration;
widget presentation and sampling values are saved to the corresponding
`~/.config/dock/widgets/<widget-name>.json` file. Widget changes apply when that
widget is reopened. Desktop grid dimensions, wallpaper, icon size, and Trash
visibility remain in the dedicated Desktop Settings panel, opened from its tab.
The widget pages expose only options already consumed by their runtime, such as
panel spacing, text scale, network/monitor refresh, network dimensions, and
visible device or notification counts.

The widget reads button and scan settings from `mounted_volumes_widget` in
`~/.config/dock/config.json` unless a dedicated
`~/.config/dock/widgets/volume-widget.json` file exists; the dedicated file takes
precedence. Existing main config files receive defaults automatically. Button
visibility, square size (16–40 logical pixels), spacing, normal/hover colors, and
automatic refresh interval (250–60,000 milliseconds) are configurable:

```json
{
  "mounted_volumes_widget": {
    "close_button_enabled": true,
    "refresh_button_enabled": true,
    "button_size": 24,
    "button_gap": 6,
    "button_color": "#263244",
    "button_hover_color": "#40536C",
    "refresh_interval_ms": 1000
  }
}
```

The standalone host owns its `wgpu-api::Renderer`, Wayland layer surface, and
at most three in-flight DMA-BUF buffers; buffers are destroyed on compositor
release. GPU resources are created only through the renderer API. This widget
requires a Wayland compositor with `wlr-layer-shell` and DMA-BUF support; it does
not perform mount, unmount, or filesystem operations.

## Standalone Audio Mixer Widget

`src/bin/audio_widget.rs` builds the `audio-widget` panel. Application-stream rows
resolve the stream's application name through Dock's existing desktop/icon
resolver and load the matching icon as a renderer-owned texture; the bundled
`audio-card.svg` remains the fallback when no app icon is found. Rows reserve a
left icon column before their labels. PipeWire channel-route nodes such as
`output_FL > …`, bare numbered ports such as `input_1`, and portal capture nodes
named `xdg-desktop-portal-wlr:capture_*` are plumbing rather than application
playback streams and are omitted from the application mixer list. The initial
audio sample starts while the renderer and Wayland connection are initialized;
the panel does not draw its unavailable/zero default state and uses an eventfd
wakeup to render as soon as the first snapshot is available. The Dock audio
snapshot retains all active application streams for window-list matching, while
the standalone Mixer continues to display only its configured number of rows.
The monitor refreshes periodically and takes one debounced snapshot 120ms after
the last user action, rather than re-running full device, stream, and media
discovery during slider drags. Slider and mute actions update the widget's local
snapshot immediately for responsive feedback; the audio worker still coalesces
control commands and later refreshes the actual PipeWire state. The first three
streams receive individual `wpctl get-volume` reads for compatibility with
`wpctl` status output that omits volume; other streams use the values from the
status snapshot. Output/input and application-stream mute controls use the
bundled speaker or microphone SVG that corresponds to the current mute state;
activating an icon toggles the matching PipeWire target and updates the panel
immediately.

## Standalone System Monitor Widget

`src/bin/monitor_widget.rs` builds the independent `monitor-widget` executable;
run it with `cargo run --bin monitor-widget`. It does not initialize Dock's
application state. The non-exclusive 440×284 logical-pixel layer surface renders
the shared GUI `Table` through its own renderer. A direct launch defaults to the
top-right of the first output; a dock launch positions it beside the clicked
status strip on that output. Its six columns show application name, CPU, PSS,
GPU, VRAM, and a per-row Kill button; per-app disk and network columns are
omitted. Clicking Kill sends `SIGTERM` to the process leaders attributed to that
application in the latest snapshot, excluding the monitor process itself. It
lists only applications with visible installed XDG desktop entries; a process
matching a desktop entry's executable (including a `-gui` companion executable)
or Flatpak ID identifies the app, and descendant helpers are aggregated into
that app instead of displayed as separate rows. When multiple desktop entries
launch the same executable, an entry whose ID exactly matches the executable
(for example, `pcmanfm-qt.desktop`) takes precedence over settings or helper
entries that reuse it.
The monitor widget excludes its own process and descendants from application
attribution so its monitoring helpers cannot inflate or invalidate an app row.
Processes without a recognized app ancestor may also join an app when they share
an unambiguous app-specific systemd unit: `app-*` or `snap.*` scopes and dedicated
`.service` units are accepted. Broad login/session scopes and `/proc/<pid>/comm`
fallback matching are intentionally excluded so unrelated processes are not
counted as app memory. Unmatched daemons are omitted.
CPU, RAM, GPU/VRAM, and disk rates are summed across each app row. App RAM uses
Linux proportional set size (PSS) from `/proc/<pid>/smaps_rollup`, so pages shared
with helper processes or other applications are apportioned rather than counted
in full for every process. Linux task IDs are filtered using both sysinfo thread
metadata and `/proc/<pid>/status` `Tgid`, so each address space contributes once.
It never falls back to RSS: if any still-running member process in an app row has
no readable PSS value, that row displays `N/A` rather than a misleading partial
total. Processes that exit or become zombies between enumeration and PSS sampling
are omitted from that snapshot. An aggregate greater than host `MemTotal` is also
invalid and displays `N/A`. Set `DOCK_MONITOR_DEBUG=1` when launching the widget
to log each attributed process PID, app ID, PSS bytes, inaccessible/malformed
`smaps_rollup` reads, and any impossible app total for diagnosis. The host RAM footer remains
`MemTotal - MemAvailable` from `/proc/meminfo`. The title
shows the number of listed apps. The table starts RAM-descending; each sortable
header toggles its own sort direction, and requested sorts are applied after a
one-second debounce. Its 440×284 layout uses a wider 150-pixel application-name
column, 28-pixel rows, and shows five
complete rows with no empty placeholder row; long app lists can be scrolled with
the wheel or the draggable vertical scrollbar. The three-row host summary footer
uses compact `|`-separated labels in a 3×3 table, with 18-pixel rows and 10-pixel
text; it has no row or column separators. App icons from the XDG icon resolver appear
to the left of names with a five-pixel text gap; only visible-row icons are
uploaded, and off-screen icon textures are released when the table scrolls. The process table has a continuous
1-logical-pixel perimeter and horizontal separators between its header and rows
and between data rows; it has no vertical column dividers. Hovering an application
row draws a dashed perimeter around that row.
The panel ends at the stats table with no explanatory text or extra space below
it. The Kill buttons use black labels and rounded corners. The
panel background and renderer outline use a 12-logical-pixel
corner radius, with transparent pixels outside the rounded silhouette; the
top-right close button has no text glyph and remains clickable. Only visible
application rows and their Kill buttons are included in each render model,
keeping command-buffer size bounded even when the host has many processes. The
close button exits the executable.
The monitor follows the shared standalone-widget style template in
`src/bin/shared/widget_style.rs`: it uses the bundled `Noto Serif` font, light
blue title/table headings, red Kill heading, and yellow unavailable values.

`services::system_monitor` samples process CPU/RAM using `sysinfo`, process disk
I/O from `/proc/<pid>/io`, and host CPU, memory, disk, and network counters from
procfs. CPU/GPU temperatures are best-effort sysfs readings; NVIDIA host and
per-process GPU utilization/VRAM use `nvidia-smi`; AMD host GPU telemetry uses
the DRM sysfs interface. Unsupported driver data is rendered as `N/A`. Linux
task entries that represent threads are excluded; their TIDs share the process
address space and repeating their `/proc/<tid>/smaps_rollup` PSS would count the
same memory once per thread. Only process leaders and their distinct child
processes contribute to app totals. Per-app network down/up rates come from the
optional `nethogs` trace utility (`-t -d 1 -C`), mapped by PID and aggregated
under the app row; a fresh snapshot reports zero for an idle app. `nethogs` must
be installed and have packet-capture permissions (typically `CAP_NET_ADMIN` and
`CAP_NET_RAW`); missing, denied, exited, or stale capture displays `N/A` rather
than copying host-wide traffic into every row. The footer continues to show
aggregate non-loopback interface rates from procfs. Sampling, driver
queries, desktop-entry discovery, and process grouping run off-thread and notify the
Wayland loop through a bounded channel and eventfd. The catalog is read once at
startup; apps installed while the widget is running are recognized after restart.
The UI thread owns rendering, sorting, table scrolling, and all Wayland/DMA-BUF
lifetimes. `monitor-widget` requires `wlr-layer-shell` and DMA-BUF support and is
installed with a **System Monitor** desktop entry.