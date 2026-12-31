# Standalone Status and Media Widgets

## Network Snapshot

`src/app/network.rs` samples the default-route interface for the standalone
`network-widget`. IPv4 routing is preferred, with IPv6 used when there is no
IPv4 default route. A connected, non-loopback interface is used as a display
fallback when no default route exists, but it is not reported as online.

The sampler reads byte, drop, error, and carrier counters from `/sys/class/net`,
route tables from `/proc/net`, wireless signal from `/proc/net/wireless`, and
wired negotiated speed from sysfs. Traffic is shown as per-second
receive/transmit rates, not lifetime totals; interface addresses are not
collected or shown. The system `ping` utility probes Cloudflare's public anycast
resolver no more than once every five seconds from the network worker, using
`1.1.1.1` for IPv4 routes or `2606:4700:4700::1111` for IPv6 routes. Anycast
routing generally directs the probe to a nearby network edge, but does not
guarantee the geographically nearest server or the lowest possible RTT. The
panel shows the ICMP round-trip time to that internet endpoint; ICMP filtering
or endpoint unavailability appears as unavailable. The fault row is
present only when drops/errors or carrier transitions have been observed in the
trailing 60 seconds.

For link state, `operstate=unknown` is treated as active when sysfs reports
carrier present; some physical interfaces use that valid state while still
having a default route and reachable gateway.

Signal strength and Ethernet speed are best-effort kernel values; unsupported
values remain unavailable. Interfaces with common VPN/tunnel names or a tun
sysfs marker are labeled accordingly. If `ping` is unavailable or the anycast
endpoint does not reply, latency is shown as unavailable. No new runtime crate
is required.

The system-bar sampler uses the active interface's sysfs `wireless` marker to
select the wired or wireless network shortcut icon in the dock's dashed block.
Network, Keyboard, Audio Mixer, and Bluetooth panels share a red top-right close
square (22 logical pixels on compact panels, 30 on larger panels); a left-button
press closes a panel only when released inside that control.

## Keyboard Status Panel

`keyboard-widget` shows the ordered layouts from Dock's Wayland XKB keymap and
the active group reported by `wl_keyboard`. Dock passes that initial snapshot
when opening the panel and streams later group changes to it. Direct launches
read configured layouts from XKB environment variables, `setxkbmap -query`, or
`/etc/default/keyboard`, and use `xkb-monitor -n` for live selection when the
helper is available; unknown active layouts remain unavailable rather than being
guessed from the first configured layout. Clicking an available flag cycles the
active XKB group with the configured `grp:alt_shift_toggle` shortcut through
`ydotool`; the current selection is updated after the helper succeeds. This
requires the `ydotool` daemon and permission to access `/dev/uinput`. The widget
does not modify compositor configuration. Keyboard text uses the bundled
`Noto Serif` font.

## Threading and Resource Ownership

The network sampler, optional keyboard helper, Dock-to-keyboard-panel input
reader, and synthetic shortcut request run off the Wayland thread. They publish
capacity-one channel updates and signal an eventfd; rendering, Wayland proxies,
DMA-BUF creation, and buffer release remain on the UI thread.
The renderer owns its cached background and close-button textures, and the
Wayland host retains at most three in-flight DMA-BUF buffers. Updates only redraw
when their visible snapshot changes.

Both panels use non-exclusive `wlr-layer-shell` surfaces and require compositor
DMA-BUF support. The network panel is 163×192 logical pixels and uses the bundled
`Noto Serif` font with 22px title and 16px body text to show link and interface
labels, separate receive/transmit rates, link quality, and ping. Its
conditional fault badge shares the title row instead of reserving a separate row. The
`Ping` row reports round-trip time to the family-matched Cloudflare
anycast resolver described above. Direct launches default to the top-right of
the first output; launches from the dock place the panel beside the clicked
status strip on that output.

The keyboard panel is 148×104 logical pixels. It shows available and selected
layouts in the bundled `Noto Serif` font, with available text in light blue,
the selected layout in green, and bundled flag icons for recognized layouts.
Clicking a visible available-layout flag emits the configured XKB group-toggle
chord until that layout is selected; clicking the selected flag does nothing.

The `Network` title and transmit rate use light blue, online status and receive
rate use green, offline/no-route status uses red, and ping uses yellow. Other
network fields retain the standard text color.

## Standalone Widget Configuration

`src/widget_config.rs` loads the JSON defaults compiled from `config/widgets/`
and recursively overlays an optional per-user file at
`$XDG_CONFIG_HOME/dock/widgets/<widget-name>.json` (normally
`~/.config/dock/widgets/`). Missing values inherit the bundled default. Invalid
JSON is ignored, and numeric settings are bounded before use. The README lists
the supported keys for each widget.

Network width and height are configurable but have minimums of 163×192 logical
pixels so the fixed row layout remains visible. Margins and corner radii use
logical pixels; refresh and sort intervals use milliseconds; font scale is a
unitless multiplier. The mounted-volume widget prefers a dedicated
`volume-widget.json` file when present and otherwise retains the legacy
`mounted_volumes_widget` settings in Dock's main config.

## Audio Mixer

`audio-widget` consumes `AudioSnapshot` and `AudioAction` from the existing
PipeWire/WirePlumber monitor. It shows the default output and input controls and
up to three active application streams; volume sliders and mute controls target
PipeWire node IDs through the monitor. Application stream mixers display and
control a linear volume range from 0% to 200%, preserving PipeWire headroom such
as Firefox streams at 153%; the output control supports 0% to 153%, while input
remains capped at 100%. The output slider marks the 100% unity-gain point. The
full-mixer button requests its existing `LaunchMixer` action. Audio
snapshots stay off the Wayland thread and are polled by the host at up to
one-second intervals; rapid slider actions are coalesced by the audio service.
Its panel uses the bundled `Noto Serif` font,
with a light-blue title and output label, green available/input status, yellow
stream heading, and red unavailable-service status, matching the status styling
used by the Network and Keyboard panels. Output and input device identifiers are
shown as short human-readable labels, with their text kept clear of mute buttons.
The Output row uses the bundled speaker icon, switching to headphones when the
default output name identifies a headset; Input uses the microphone icon, and
the application-stream section uses the audio-card icon. These SVGs live in
`assets/svg/systray/audio-widget/`, are rasterized and uploaded through the
renderer-owned texture API, and resolve through Dock's shared asset search:
`DOCK_DATA_DIR`, the source tree for development builds, XDG user data,
`/usr/local/share/dock`, or `/usr/share/dock`.
Their current volume percentages appear below each slider, whose circular thumb
tracks the displayed level. Output is bounded at 153% and input at 100%; streams
remain bounded at 200%.
Application stream labels prefer the stream node's `application.name` and
process binary from `pw-dump`, followed by its owning client and specific node
name. Generic metadata values such as `dock` and `unknown` are rejected during
resolution, and generic `wpctl` fallback labels are omitted rather than shown
as incorrectly attributed application streams.

## Bluetooth Devices

`bluetooth-widget` consumes `BluetoothSnapshot` and sends `BluetoothAction`
values to the existing BlueZ system-D-Bus monitor. Its controls toggle adapter
power and this widget's own discovery session, then pair/connect/disconnect
visible devices by their BlueZ object paths. It displays up to five devices and
keeps D-Bus calls off the Wayland/render thread. When BlueZ is unavailable, the
panel reports that state rather than inventing device data. Its labels use the
bundled `Noto Serif` font with a 22px title and 16px primary text. The title and
available devices use light blue, powered/connected states use green, paired/off
and scanning states use yellow, and service/action errors use red.

## Shared Media Panel Ownership

Both media widgets use the shared `wlr-layer-shell` renderer host and the
existing renderer-owned background texture. Direct launches default to the
top-right; dock launches use the clicked status strip's position and output.
Wayland pointer events are
translated to service actions on the UI thread; audio and Bluetooth monitors do
the PipeWire/D-Bus work in background threads. Updates are sampled by the host
at most once per second, while network and keyboard widgets retain their eventfd
notification path. Desktop entries use the standard `audio-volume-high` and
`bluetooth-active` theme icons, and the Makefile/Arch package install matching
executables and entries.