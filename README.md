# Dock

[![Rust CI](https://github.com/resdon/dock/actions/workflows/ci.yml/badge.svg?branch=1.6.5)](https://github.com/resdon/dock/actions/workflows/ci.yml)

A GPU-accelerated Wayland dock and application launcher written in Rust.

## Features

- **A configurable Wayland dock**: Anchor it to the top, bottom, left, or right edge; tune size, spacing, appearance, hover outlines, animations, and auto-hide. The edge handle can toggle visibility.
- **Application launch and organization**: Discover Linux desktop applications and Steam entries, show running/focused indicators, pin or unpin apps, reorder pins by dragging, and drop files onto app icons to open them with that application. App context menus provide focus, new-instance, minimize, desktop-entry actions, pin/unpin, and quit controls as applicable.
- **Window list and previews**: Hover an app to inspect its open windows, activate or close a window, and view a live PipeWire capture preview when the portal/compositor provides one. Matching windows expose their own audio-stream controls rather than repeating every app mixer on every row.
- **Optional browser tabs**: Firefox and Chromium-family extensions can show individual tabs in the window list, activate or close a tab, and control supported HTML audio/video volume or the browser tab's mute state. The extension does not send page URLs; setup is described below.
- **Desktop file grid**: Display files, folders, and launchers with MIME-aware icons on an interactive desktop surface. Configure icon size, grid dimensions, wallpaper, and Trash visibility; saved item positions persist across scans. Select and move groups, move items to Trash, and use context actions to open, open with another app, open the containing folder, rename, or create files, folders, and symlinks.
- **System tray and status**: Integrate StatusNotifier tray items and a running-app grid, and show active keyboard layout, network traffic/link type, local date/time, and a clickable user menu for sleep, log out, reboot, and power off.
- **Tabbed settings**: Configure Dock, layout, app tray, system tray, time/date, user row, desktop, effects, and standalone widget options. Desktop grid and wallpaper settings have their own panel and saved configuration.
- **Standalone utilities**: Separate launchable panels provide network status, keyboard layout, process/system monitoring, mounted-volume capacity, audio mixing, Bluetooth management, connected USB-device inventory, and notification history. They share Dock's visual style but can run independently.
- **Wayland/GPU rendering**: Uses Wayland layer-shell and foreign-toplevel protocols with a `wgpu` renderer. Surface placement and protocol behavior remain compositor-dependent; the current verification status is listed in the [compatibility matrix](docs/testing/compositor-compatibility.md).

## Wayland compositor compatibility

Dock requires the `wlr-layer-shell-unstable-v1` and
`wlr-foreign-toplevel-management-unstable-v1` protocols for its main dock and
window list. Protocol presence alone does not establish compositor compatibility.
`labwc` is the documented development target; compositor-specific runtime
verification is tracked in the [compatibility matrix](docs/testing/compositor-compatibility.md).

The matrix lists `labwc`, `Sway`, `Hyprland`, `Wayfire`, `river`, and `COSMIC`
as candidates to test. Do not treat them as verified support until their matrix
entries have recorded a successful manual run.

## Prerequisites & Dependencies

### Rust Version
- **Cargo / Rustc**: `1.89.0` or higher (Rust Edition 2021)

### System Dependencies

Ensure the following build tools and development libraries are installed on your system:

- **Build Tools**: `make`, a C toolchain, `pkg-config`, and `clang`/`libclang`
- **Wayland & graphics development libraries**: Wayland protocols, XKB, Vulkan,
  Fontconfig, GLib/GIO, and PipeWire/SPA headers
- **Runtime integrations**: Wayland, D-Bus, and PipeWire; WirePlumber/`wpctl`,
  BlueZ, and `nethogs` are needed only for their corresponding optional controls

#### Installing Dependencies on Arch Linux:
```bash
sudo pacman -S --needed base-devel cargo clang wayland wayland-protocols libxkbcommon fontconfig dbus mesa pipewire
```

#### Installing Dependencies on Ubuntu / Debian:
```bash
sudo apt update
sudo apt install -y build-essential cargo pkg-config clang libclang-dev libwayland-dev wayland-protocols libxkbcommon-dev libfontconfig1-dev libdbus-1-dev libglib2.0-dev libegl1-mesa-dev libvulkan-dev libpipewire-0.3-dev libspa-0.2-dev pipewire
```

## Installation

### Build and install from source

### 1. Clone the Repository
```bash
git clone https://github.com/resdon/dock.git
cd dock
```

### 2. Build and Install
By default, `make install` builds the required dock, widget, and browser-bridge
binaries and installs them under `$HOME/.local`, including assets under
`${XDG_DATA_HOME:-$HOME/.local/share}/dock`. It honors `DESTDIR` for staging
and accepts `PREFIX`, `BINDIR`, and `DATADIR` overrides. When using a
nonstandard data directory, set `DOCK_DATA_DIR` to that directory when running
Dock. No prebuilt
GitHub release archive is currently published; `make dist` only creates a local
archive and does not upload it.

```bash
make install
```

For quicker local iteration, `make install BUILD_PROFILE=release-fast` uses an
opt-in profile with ThinLTO disabled and 16 codegen units. The default remains
the normal optimized `release` profile; use it for release builds and runtime
performance comparisons. Both profiles build only the dock, browser bridge,
and widget binaries installed by this target (not the standalone `test` and
`monitor` binaries), and use the checked-in lockfile.

*Alternatively, build Dock alone manually via Cargo:*
```bash
cargo build --release --locked --bin dock
```

When running Dock from a debug build, build every binary before launching it:

```bash
cargo build --bins --locked
cargo run --locked --bin dock
```

`cargo run --bin dock` alone builds only Dock. The status strip starts the
standalone widget executables as sibling binaries, so they must also be built.

### Browser tab rows (optional)

Wayland exposes browser windows but not their internal tabs. To show individual
Firefox or Chromium-family tabs in the window list, register Dock's native
messaging host and load the matching unpacked extension. From a source checkout,
build the native host and register it with:

```bash
cargo build --release --locked --bin dock-browser-bridge
DOCK_BROWSER_BRIDGE="$PWD/target/release/dock-browser-bridge" \
  bash scripts/install-browser-tabs.sh
```

For an installed package, run `/usr/share/dock/scripts/install-browser-tabs.sh`;
for `make install`, run
`DOCK_BROWSER_BRIDGE="$HOME/.local/bin/dock-browser-bridge" bash "$HOME/.local/share/dock/scripts/install-browser-tabs.sh"`.
The script registers the native host but does not install or enable an extension.
The installer prints the installed extension directories. In Firefox open
`about:debugging`, choose **This Firefox → Load Temporary Add-on**, and select
the printed `firefox/manifest.json`; in Chromium-family browsers open
`chrome://extensions`, enable **Developer mode**, choose **Load unpacked**, and
select the printed `chromium/` directory. Restart the browser after registering
the native host. Firefox's temporary add-on must be loaded again after a browser
restart.

When a browser has tab rows, tabs marked active in their browser window are
listed before background tabs; each row's slider changes only that tab's
supported HTML audio/video elements. Restricted pages and WebAudio-only playback
display volume as unavailable. URLs are not sent to Dock; arbitrary native
applications with private tab models are not discoverable through a universal
Wayland API.

### Launching the Dock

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

### Configure the desktop file grid

Right-click an empty area of the desktop and choose **Settings** to open the
desktop-specific panel. It controls desktop icon size, grid columns and rows,
Trash visibility, and an optional wallpaper image. The grid supports MIME-aware
icons, saved item positions, marquee selection and group dragging, and moving
selected files to Trash. A file's context menu can open it with its default or
another application, open its containing folder, rename it, or move it to Trash;
the empty-space menu can create a file or folder, or open a `zenity` picker for a
symlink target. **Apply** saves these settings separately in
`~/.config/dock/desktop.json` and asks Dock to reconfigure. Wallpaper selection
uses the optional `zenity` package; Dock copies the selected image into its
configuration directory so it remains available if the original is moved.

### Open Dock Settings

Click the gear beside the dock's visibility handle. The tabbed panel includes
Dock appearance and behavior, element positions and spacing, app and system
trays, time/date, the username row, desktop enablement, effects, and supported
options for each standalone widget. Dock-level changes are saved in
`~/.config/dock/config.json`; applying settings requests Dock to reload them.
The **User** controls can hide or show the account row and set its text size and
offsets. Clicking the row opens a menu with sleep, log out, reboot, and power-off
actions. The panel can also be opened independently with
`cargo run --bin settings-widget`; without Dock running it saves settings but
cannot restart Dock to apply startup-only changes.

Desktop Settings can also be launched independently with
`cargo run --bin desktop-settings-widget`.

### Run the standalone mounted-drive widget

Build and run the separate Wayland layer-shell app with:

```bash
cargo run --bin volume-widget
```

The Arch package and `make install` provide `volume-widget` and a **Mounted
Drives** desktop entry. Its 420×360 logical-pixel panel shows mounted-volume
icons, used/total/free capacity, and usage meters; it filters kernel
pseudo-filesystems, supports scrolling for longer lists, and double-clicking a
row opens the mount point in the default file manager. It refreshes every second
by default and has manual-refresh and close controls. It requires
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

### Connected USB devices

```bash
cargo run --bin devices-widget
```

The read-only panel lists connected USB devices from Linux sysfs, classifies
common cameras, keyboards, mice, controllers, printers, and storage devices, and
uses the corresponding bundled Papirus icons. It refreshes every two seconds
while open; Bluetooth devices remain in the separate BlueZ widget. The Arch
package and `make install` provide a **Connected Devices** desktop entry.

### Notifications

The independent `notification-widget` utility runs a small session service and
stores a bounded history at `$XDG_STATE_HOME/dock/notifications.json` (or the
user state directory selected by `dirs`). It records standard desktop
notifications, USB and default-network transitions, and MPRIS playback start/
stop events. Email and download categories are inferred from standard app
notification text and source names; apps that do not send desktop notifications
cannot be detected generically. Playback requires an MPRIS player.

The service starts from the installed XDG autostart entry and when the history
widget is opened. Its settings button controls whether Dock requests replacement
of an existing notification daemon. D-Bus only permits replacement when that
daemon allows it; Dock does not kill another process. If Dock cannot own
`org.freedesktop.Notifications`, the widget still shows Dock-observed events and
history but external application notifications continue going to the other
daemon.

### Widget configuration

Bundled JSON templates for every standalone widget are in `config/widgets/` and
are installed under `$HOME/.local/share/dock/widgets` by the default
`make install` target. To override a widget, copy its
template to `~/.config/dock/widgets/<widget-name>.json`; user values are merged
over the bundled defaults, and omitted keys retain their defaults. Values are
validated and bounded before use.

| Widget | Supported settings |
| --- | --- |
| `network-widget` | `panel_width`, `panel_height`, `panel_margin`, `corner_radius`, `refresh_interval_ms`, `font_scale` |
| `keyboard-widget` | `panel_margin`, `corner_radius`, `font_scale`, `layout_helper`, `layout_helper_args` |
| `audio-widget` | `panel_margin`, `corner_radius`, `font_scale`, `max_visible_items` |
| `bluetooth-widget` | `panel_margin`, `corner_radius`, `font_scale`, `max_visible_items` |
| `devices-widget` | `panel_margin`, `corner_radius`, `font_scale`, `max_visible_items` |
| `notification-widget` | `panel_margin`, `corner_radius`, `font_scale`, `max_visible_items` |
| `monitor-widget` | `panel_margin`, `refresh_interval_ms`, `sort_debounce_ms`, `font_scale` |
| `volume-widget` | `panel_margin`, and `mounted_volumes_widget` button visibility, size, gap, colors, and refresh interval |

Dimensions, margins, and corner radii use logical pixels; intervals use
milliseconds; `font_scale` is a multiplier where `1.0` preserves the default.
The mounted-volume widget continues to read `mounted_volumes_widget` from
`~/.config/dock/config.json` when no dedicated `volume-widget.json` override is
present.

The dashed status-icon strip beside the dock launches the network, system monitor,
mounted-drives, connected USB devices, volume-mixer, notifications, and Bluetooth
standalone widgets. Each widget also has its own application launcher; the
mounted-volume launcher is named **Volume**, and **Desktop Settings** can be
launched independently as well. Click the keyboard-layout flag to open the
keyboard status panel. Click an icon again to close its panel; selecting a
different icon replaces the currently launched panel. Dock-launched panels
appear beside the status strip on the output that was clicked; direct launches
retain their default top-right placement. Widget binaries are resolved beside
the dock executable or from `PATH`.

## Repository Structure

```text
dock/
├── assets/          # Bundled fonts, SVGs, browser extensions, and artwork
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

Dock's original source code is licensed under the [MIT License](LICENSE).
Bundled fonts and other assets may have separate terms; see the
[asset-licensing audit](docs/asset-licensing.md). The unresolved asset
provenance listed there must be cleared before redistributing binaries.


## Rendering and resource use

The main dock and GPU-backed popup/widget surfaces use `wgpu`; Wayland
DMA-BUF presentation depends on the compositor and graphics stack. Some
auxiliary surfaces use cached Wayland shared-memory buffers, so not every pixel
is rendered through the GPU. See the [renderer architecture](docs/architecture/renderer.md)
and [GPU validation guide](docs/testing/gpu-validation.md) for implementation
details and runtime checks. CPU, RAM, frame rate, and process VRAM vary by
workload and hardware; optional `[RESOURCE]` telemetry can be enabled with
`DOCK_RESOURCE_PROFILE=1` rather than relying on fixed performance claims.

## In-dock controls

The system area includes a StatusNotifier tray, a running-app grid, and the
keyboard/network/date-time indicators. The keyboard flag opens its layout panel;
the speaker opens a quick mixer for default input/output volume and mute plus
active application streams, while the Bluetooth icon opens controls for the adapter and
known or nearby devices. The account row above the clock opens the sleep, log-out,
reboot, and power-off menu. These controls are separate from the independently
launchable widgets described above. For surface placement and input behavior,
see the [layout](docs/architecture/layout.md) and
[interaction](docs/architecture/interaction.md) guides.

## Reporting problems

Report reproducible issues on the [GitHub issue tracker](https://github.com/resdon/dock/issues).
Include the Dock version, compositor/version, GPU and driver, output scale, the
steps that reproduce the problem, and relevant sanitized logs. Do not attach
private configuration, browser URLs, or unredacted process information.

## Further technical documentation

The [architecture index](docs/architecture/SYSTEM_MAP.md) and
[known-issues list](docs/architecture/known_issues.md) contain engineering
details and current limitations; they are maintained separately from this
user-facing overview.
