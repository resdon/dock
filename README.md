# Dock

[![Rust CI](https://github.com/resdon/dock/actions/workflows/ci.yml/badge.svg?branch=1.5.0)](https://github.com/resdon/dock/actions/workflows/ci.yml)

A lightweight, high-performance Wayland dock written in Rust

![Dock Demo](showcase.gif)

## Features

- **Auto-hide**: Remains hidden until the cursor hovers near the screen edge, sliding smoothly into view.
- **Smart focus**: Click an application icon to switch focus, bring its window to the foreground, or background.
- **Window list**: Hover over an icon to see open windows; Firefox and Chromium can show individual browser tabs when their optional extensions are installed. Click a row to activate it or its red close box to close it.
- **Drag&Drop**: Drag files directly onto dock icons to pass context or launch them with specific applications.
- **Context Menu**: Right-click an icon to access app-specific actions (e.g., "Open in Incognito Mode").
- **Pins**: Pin or unpin applications, and drag-and-drop icons to reorder them anywhere on the dock.
- **Wayland Native**: Built with Layer Shell and Foreign Toplevel protocols for smooth integration.
- **Fast & Transparent**: Low resource consumption with seamless transparent animations.
- **RAM & CPU**: ~152 MB PSS (exclusive) | ~6–13% CPU (0.1 cores), ~70 FPS continuous rendering.
- **Desktop & Steam Integration**: Resolves application icons, `.desktop` files, and Steam game launcher shortcuts dynamically.
- **D-Bus Support**: Integrates with system protocols for dynamic window management, drag-and-drop handling, and running status indicators.
- **Mounted-drive widget**: A separate 240×240 top-right Wayland panel displays mounted-volume icons, used/total/free capacity, and usage meters.
- **Standalone media widgets**: Separate volume-mixer and Bluetooth panels provide audio sliders/mute controls, Bluetooth scanning, and device pairing/connection actions.
- **Dock Settings**: Click the system icon beside the bottom visibility handle to configure dock position, auto-hide, date/time and status icons, and dock icon size; Apply saves the settings and restarts Dock to apply them.

## Supported Compositors (Wayland)

`dock` works on any Wayland compositor supporting `wlr-layer-shell-unstable-v1` and `wlr-foreign-toplevel-management-unstable-v1`:

- **labwc** (Primary target / recommended)
- **Sway**
- **Hyprland**
- **Wayfire**
- **river**
- **COSMIC**

## Prerequisites & Dependencies

### Rust Version
- **Cargo / Rustc**: `1.75.0` or higher (Rust Edition 2021 recommended)

### System Dependencies

Ensure the following build tools and development libraries are installed on your system:

- **Build Tools**: `make`, `gcc`, `pkg-config`
- **Wayland Libraries**: `wayland-client`, `wayland-protocols`
- **Input & Graphics**: `libxkbcommon`, `fontconfig`, `mesa` (Vulkan)
- **System Services**: `dbus`, `pipewire`

#### Installing Dependencies on Arch Linux:
```bash
sudo pacman -S --needed base-devel cargo wayland wayland-protocols libxkbcommon fontconfig dbus mesa pipewire
```

#### Installing Dependencies on Ubuntu / Debian:
```bash
sudo apt update
sudo apt install -y build-essential cargo pkg-config libwayland-dev wayland-protocols libxkbcommon-dev libfontconfig1-dev libdbus-1-dev libegl1-mesa-dev pipewire
```

## Installation

### Pre-compiled Binary
Download and extract the [latest release archive](https://github.com/resdon/dock/releases/latest/download/dock-linux-amd64.tar.gz):
```bash
tar -xzf dock-linux-amd64.tar.gz
cd dock-linux-amd64
make install
```
Or download via terminal:
```bash
curl -sSL https://github.com/resdon/dock/releases/latest/download/dock-linux-amd64.tar.gz | tar -xz
cd dock-linux-amd64
make install
```

### Building From Source

### 1. Clone the Repository
```bash
git clone https://github.com/resdon/dock.git
cd dock
```

### 2. Build and Install
Compile the binary in release mode and install it to system PATH (`/usr/local/bin`):

```bash
make install
```

*Alternatively, build manually via Cargo:*
```bash
cargo build --release
```

When running Dock from a debug build, build every binary before launching it:

```bash
cargo build --bins
cargo run --bin dock
```

`cargo run --bin dock` alone builds only Dock. The status strip starts the
standalone widget executables as sibling binaries, so they must also be built.

### Browser tab rows (optional)

Wayland exposes browser windows but not their internal tabs. To show individual
Firefox or Chromium-family tabs in the window list, register Dock's native
messaging host and load the matching unpacked extension. From a source checkout,
build the native host and register it with:

```bash
cargo build --release --bin dock-browser-bridge
DOCK_BROWSER_BRIDGE="$PWD/target/release/dock-browser-bridge" \
  bash scripts/install-browser-tabs.sh
```

For an installed package, run `/usr/share/dock/scripts/install-browser-tabs.sh`;
for `make install`, run
`DOCK_BROWSER_BRIDGE="$HOME/.local/bin/dock-browser-bridge" bash "$HOME/.local/share/dock/scripts/install-browser-tabs.sh"`.
The script registers the native host but does not install or enable an extension.
Then load the matching extension folder: in Firefox open `about:debugging`,
choose **This Firefox → Load Temporary Add-on**, and select
`assets/browser-tabs/firefox/manifest.json`; in Chromium-family browsers open
`chrome://extensions`, enable **Developer mode**, choose **Load unpacked**, and
select `assets/browser-tabs/chromium/`. Restart the browser after registering
the native host. Firefox's temporary add-on must be loaded again after a browser
restart.

When a browser has tab rows, tabs marked active in their browser window are
listed before background tabs; each row's slider changes only that tab's
supported HTML audio/video elements. Restricted pages and WebAudio-only playback
display volume as unavailable. URLs are not sent to Dock; arbitrary native
applications with private tab models are not discoverable through a universal
Wayland API.

### 3. Launching the Dock

#### Run in Background (CLI):
```bash
nohup dock &
```

#### Autostarting on `labwc`:
Add the following line to `~/.config/labwc/autostart`:
```bash
dock &
```

#### Autostarting on `Sway` / `Hyprland`:
- **Sway** (`~/.config/sway/config`):
  ```sway
  exec dock
  ```
- **Hyprland** (`~/.config/hypr/hyprland.conf`):
  ```ini
  exec-once = dock
  ```

### Run the standalone mounted-drive widget

Build and run the separate Wayland layer-shell app with:

```bash
cargo run --bin volume-widget
```

The Arch package and `make install` provide `volume-widget` and a `Mounted
Drives` desktop entry.
It refreshes mounted drives and capacity every second by default, with a header
button for immediate refresh and another to close the widget. Refresh cadence and
button appearance/visibility are configurable under `mounted_volumes_widget` in
`~/.config/dock/config.json`. It filters kernel pseudo-filesystems and supports
scrolling when more than five storage volumes are mounted. It requires
`wlr-layer-shell` and compositor DMA-BUF support.

### Run the standalone system monitor

Run the separate process and host-resource monitor with:

```bash
cargo run --bin monitor-widget
```

The monitor opens a 440×284 logical-pixel Wayland panel with application name,
CPU, PSS, GPU, VRAM, and a per-row Kill button. A direct launch defaults to the
top-right; launching it from the dock's status strip places it beside the strip
on the clicked output. Per-app disk and network columns are omitted.
Only applications with visible installed XDG desktop entries are listed; helper
processes are folded into their owning app when they descend from its launcher
process. Native executable entries and Flatpak app IDs are recognized, while
unrelated daemons and apps without a visible desktop entry are omitted. Rows
aggregate process usage by app, with one 28-pixel-high row per application and five
rows visible at a time. Long app lists can be scrolled with the wheel or draggable
scrollbar. Kill sends `SIGTERM` to the app's sampled process leaders, excluding the
monitor itself. Its compact footer shows host CPU/GPU temperatures,
CPU/RAM/GPU/VRAM totals, and separate disk and network down/up rates. The table
initially sorts by RAM; clicking a sortable column header toggles its direction
after a one-second debounce. It refreshes about once per second and can be closed from its
top-right button. GPU metrics use `nvidia-smi` when
available and AMD sysfs telemetry otherwise. The footer's host network rates are
read from procfs and do not depend on `nethogs`; the optional per-app network
attribution is not displayed in the table. The Arch
package and `make install` provide `monitor-widget` and a **System Monitor**
desktop entry. It requires `wlr-layer-shell` and compositor DMA-BUF support.

### Run the standalone network widget

```bash
cargo run --bin network-widget
```

The compact 163×192 panel shows the default-route interface and link status, live
receive/transmit rates, Wi-Fi signal strength or Ethernet link speed when the
kernel exposes it, and internet ping. A direct launch defaults to the top-right;
launching it from the dock's status strip places it beside the strip on the
clicked output. It adds a fault row only for
drops, errors, or carrier changes observed in the last minute. Network sampling
runs off the Wayland thread; the panel requires `wlr-layer-shell` and DMA-BUF
support. The Arch package and `make install` provide a **Network Status** desktop
entry.

### Run the standalone keyboard status widget

```bash
cargo run --bin keyboard-widget
```

The keyboard panel shows available layouts and the currently selected layout.
When opened from Dock it uses the active Wayland XKB keymap and receives live
selection updates; direct launches use `xkb-monitor -n` for live selection when
available. Clicking an available flag cycles to that layout using the configured
XKB group-toggle shortcut through `ydotool`; this requires a running `ydotool`
daemon and permission to access `/dev/uinput`. The Arch package and `make install`
provide a **Keyboard Layout** desktop entry.

### Run the standalone volume mixer

```bash
cargo run --bin audio-widget
```

The panel controls the default output and input volumes, mute states, and up to
three active application streams. Sliders and mute buttons send changes through
the existing PipeWire/WirePlumber monitor; **Open full mixer** launches the
desktop mixer when available. It requires `wlr-layer-shell`, compositor DMA-BUF
support, and a working PipeWire/WirePlumber session. The Arch package and
`make install` provide a **Volume Mixer** entry with an audio icon.

### Run the standalone Bluetooth widget

```bash
cargo run --bin bluetooth-widget
```

The panel can toggle adapter power and scanning, and pair, connect, or disconnect
up to five nearby/known devices through the existing BlueZ system-D-Bus monitor.
It shows an unavailable state if BlueZ is not accessible and never takes ownership
of a discovery session started by another client. It requires `wlr-layer-shell`,
compositor DMA-BUF support, and BlueZ. The Arch package and `make install` provide
a **Bluetooth Devices** desktop entry with a Bluetooth icon.

### Widget configuration

Bundled JSON templates for every standalone widget are in `config/widgets/` and
are installed under `/usr/share/dock/widgets/`. To override a widget, copy its
template to `~/.config/dock/widgets/<widget-name>.json`; user values are merged
over the bundled defaults, and omitted keys retain their defaults. Values are
validated and bounded before use.

| Widget | Supported settings |
| --- | --- |
| `network-widget` | `panel_width`, `panel_height`, `panel_margin`, `corner_radius`, `refresh_interval_ms`, `font_scale` |
| `keyboard-widget` | `panel_margin`, `corner_radius`, `font_scale`, `layout_helper`, `layout_helper_args` |
| `audio-widget` | `panel_margin`, `corner_radius`, `font_scale`, `max_visible_items` |
| `bluetooth-widget` | `panel_margin`, `corner_radius`, `font_scale`, `max_visible_items` |
| `monitor-widget` | `panel_margin`, `refresh_interval_ms`, `sort_debounce_ms`, `font_scale` |
| `volume-widget` | `panel_margin`, and `mounted_volumes_widget` button visibility, size, gap, colors, and refresh interval |

Dimensions, margins, and corner radii use logical pixels; intervals use
milliseconds; `font_scale` is a multiplier where `1.0` preserves the default.
The mounted-volume widget continues to read `mounted_volumes_widget` from
`~/.config/dock/config.json` when no dedicated `volume-widget.json` override is
present.

The dashed status-icon strip beside the dock launches the network, system monitor,
mounted-drives, volume-mixer, and Bluetooth standalone widgets. Click the
keyboard-layout flag to open the keyboard status panel. Click an icon again to
close its panel; selecting a different icon replaces the currently launched
panel. Dock-launched panels appear beside the status strip on the output that was
clicked; direct launches retain their default top-right placement. Widget
binaries are resolved beside the dock executable or from `PATH`.

## Repository Structure

```text
dock/
├── assets/          # Bundled fonts and connection indicator icons
├── scripts/         # Launcher and icon listing scripts
├── src/             # Core Rust source files
│   ├── app/         # Dock widgets, popups, and GPU draw command builders
│   ├── events/      # Wayland event handling
│   ├── handlers/    # Popup interaction and click handlers
│   ├── interaction/ # Proximity, motion, and hover routines
│   ├── listeners/   # Wayland protocol and D-Bus listeners
│   ├── render/      # DMA-BUF texture pool and GPU utilities
│   ├── resolvers/   # Desktop file parser, icon, and Steam app resolver
│   ├── services/    # PipeWire capture, resource monitoring, system services
│   ├── state/       # Application state management
│   └── ...          # Config, models, frame scheduler, etc
├── wgpu-api/        # GPU rendering library (wgpu backend, text, video, physics)
├── docs/            # Architecture docs, ADRs, contracts, and diagrams
├── Cargo.toml       # Cargo package manifest
├── Makefile         # Build & installation targets
└── PKGBUILD         # Arch Linux packaging file
```

## License

Distributed under the MIT License.


## Rendering Architecture

The dock uses **100% GPU rendering** via wgpu with DMA-BUF zero-copy sharing to the Wayland compositor. All surfaces — main dock, popups, side bars, and status panels — render through `DrawCommand`-based GPU pipelines. There is no CPU pixel buffer rendering or Slint dependency.

### GPU Features
- **Persistent vertex buffers** — eliminates per-primitive GPU buffer allocation (~3,750/sec reduced to 2/sec)
- **Cross-frame text cache** — skips cosmic-text shaping for static text, reducing CPU usage by ~20%
- **Content-hash caching** — skips render passes for static popups (context menu, Bluetooth)
- **Format-aware video upload** — BGRx/BGRA frames upload directly without intermediate copies
- **Lazy TextManager** — defers GPU font loading until first popup needs text rendering

### Performance

CPU, RAM, frame rate, and driver-reported process VRAM vary with compositor,
hardware, output configuration, and active animations. Use the periodic
`[RESOURCE]` telemetry when enabled for measurements from the current workload
rather than treating historical point estimates as a fixed baseline. It is off
by default; set `DOCK_RESOURCE_PROFILE=1` to enable it.

## Tray and status strip

The dock supports StatusNotifierItem (SNI) clients and renders the tray in a dedicated box to the left of the centered application dock. Right-clicking a tray icon opens a dock-native GPU-rendered context menu. The bottom status panel shows keyboard layout, network throughput, and date/time.

Application icons are loaded at 512px source resolution when possible and downsampled using SIMD-optimized Lanczos-3 filtering via `fast_image_resize`. Icon cache format version 4 ensures older low-resolution cache entries are reloaded.

### PipeWire audio mixer

A speaker control opens an in-dock quick mixer for output/input volume, mute,
default device selection, and active application stream volume. It uses
WirePlumber's `wpctl` from a background worker; `pavucontrol` is an optional
launch target for its full mixer UI. See [AUDIO_WIDGET.md](AUDIO_WIDGET.md) for
runtime requirements and troubleshooting.
### Bluetooth device manager

A Bluetooth glyph next to the speaker opens a compact BlueZ device panel. It
shows the local adapter power state, connected devices first, paired devices,
and newly discovered devices. The panel can power the adapter, start/stop its
own discovery session, pair new devices, and connect or disconnect known ones.
BlueZ D-Bus calls run in a dedicated worker thread so pairing and connection
operations do not block the Wayland event loop. See [BLUETOOTH_WIDGET.md](BLUETOOTH_WIDGET.md)
for the agent requirement and troubleshooting.

### Tray and system widget sidecar

The Rclone, process, PipeWire audio, and Bluetooth controls are rendered in a
separate compact subsurface immediately to the right of the main dock. Its
position follows the negotiated dock width as running applications are added
or removed; it does not contribute to the main app-row width. StatusNotifierItem
registration supports both freedesktop and KDE watcher names, including a
compatibility watcher when a Wayland session exposes only one. Right-clicking a
tray icon opens the dock's action menu. See [`TRAY_AND_WIDGET_BAR.md`](TRAY_AND_WIDGET_BAR.md)
for diagnostics and implementation notes.


### Sidecar status layout

The native tray icons occupy a separate 76×72 rounded box to the left of the centered application dock. Steam and qBittorrent icons are laid out in a two-column grid, matching the right-hand 76×72 utility box. The right box contains Rclone, Processes, Audio, and Bluetooth. Keyboard layout, network throughput, and date/time are displayed in a 34px-high, 360px-minimum panel centered below the app row. These sidecars do not affect the main dock's width, and both side boxes follow the dock whenever the app row resizes. The bottom status panel is click-through; the layer surface remains overlay-only with exclusive zone 0.


## Three-region dock status layout

The application dock remains a compact centered app row. Native StatusNotifierItem
icons (including Steam and qBittorrent when they register with the session watcher)
render in a separate rounded tray box immediately to the left. Rclone, process,
audio, and Bluetooth shortcuts render in a matching box immediately to the right.
Both side boxes follow the current app-row geometry and do not contribute to the
main layer-surface width. Keyboard layout, network transfer rates, and date/time
render in a centered passive strip directly below the app row. The bottom strip
is click-through; the dock's visible input region is limited to the app row and
the side boxes retain their own input regions.


### Recent layout and launcher fixes

- The left SNI tray now uses the same 76×72 rounded box footprint as the right widget panel, arranging icons in a two-column grid.
- Additional SNI icons wrap into extra rows instead of stretching the tray horizontally.
- Application clicks, middle-click new-instance requests, file drops, and desktop actions go through `LaunchManager`. Linux desktop entries and URI targets use GIO; explicit command argv is never shell-parsed. `DBusActivatable` entries retain GIO semantics, and required environment/cwd/file/activation behavior is checked against backend capabilities. Ordinary WezTerm icon launches use Labwc's exact shell-free host command `wezterm` with Mesa's EGL vendor manifest selected; file opens and desktop actions remain GIO requests.
- In Labwc sessions, Dock propagates the valid `QT_QPA_PLATFORMTHEME` assignment from `labwc/environment` to application launch routes so Qt apps use the same platform theme as Labwc keybind launches. Only plain `KEY=VALUE` lines are read (not shell `export` syntax); explicit per-pin environment set/remove values take precedence. D-Bus-activated services may not receive per-request environment overrides.
- Ordered legacy pin arrays migrate to `~/.config/dock/pins.json` schema v3 with stable pin IDs and a compatibility target for unresolved app IDs. The UI continues to use an app-ID projection while the persistent target remains distinct from window/application identity.
- The normalized GTK/Qt scale behavior is an explicit launch policy (opt out with `DOCK_PRESERVE_APP_SCALE=1`). WezTerm's bare host command keeps the Labwc-compatible scale policy and skips Dock's activation token; only its EGL vendor selection is changed, while its user configuration and other inherited launch environment remain available. The Mesa vendor override applies only to ordinary WezTerm icon activation, not file opens or desktop actions. Runtime errors and missing-window timeouts are diagnostic only and never trigger a second launch. Unsupported per-pin environment, cwd, or activation requirements are reported rather than silently discarded. GIO D-Bus activation may not inherit per-process environment overrides; Dock reports that limitation instead of silently retrying with a second process.
- `scripts/launcher.sh` is an explicit compatibility adapter for unresolved legacy pins, not the general desktop-entry launch path. Source builds resolve it from `CARGO_MANIFEST_DIR`; installed Arch builds use `/usr/share/dock/launcher.sh`.
- WezTerm pins retain the canonical `org.wezfurlong.wezterm.desktop` identity. Ordinary icon launches use the bare host `wezterm` command with `__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json`; Dock does not force llvmpipe or override WezTerm's renderer/configuration. The previously tested container workaround is no longer part of Dock, packaging, or runtime requirements. File opens and desktop actions remain GIO desktop-entry requests.
- Launch failures, unsupported capabilities, process exits, and no-window observation timeouts are reported through Dock's warning/error tracing. `DOCK_LAUNCH_DEBUG=1` additionally enables detailed output capture for the legacy launcher adapter; it does not change native GIO dispatch. Debug logs are written to `~/.local/state/dock/launch.log` (or `$XDG_STATE_HOME/dock/launch.log`); override the path with `DOCK_LAUNCH_DEBUG_LOG`. The file is user-only readable and may grow while debug mode is enabled, so unset the variable after reproducing an issue.
- Dock and each GPU-backed standalone widget can print a `[RESOURCE]` process snapshot to stderr after startup and every 10 seconds: CPU, RSS/PSS, process GPU utilization, and process VRAM when the driver exposes those counters. Telemetry is disabled by default; set `DOCK_RESOURCE_PROFILE=1` to enable it, and use `DOCK_RESOURCE_INTERVAL_SECS=5` to sample every five seconds. PSS is proportional accounting, and GPU metrics show `N/A` rather than substituting device-wide values when per-process counters are unavailable.
