# Standalone Status and Media Widgets

## Network Snapshot

`src/app/network.rs` samples the default-route interface for the standalone
`network-widget`. IPv4 routing is preferred, with IPv6 used when there is no
IPv4 default route. A connected, non-loopback interface is used as a display
fallback when no default route exists, but it is not reported as online.

The sampler reads byte, drop, error, and carrier counters from `/sys/class/net`,
route tables from `/proc/net`, wireless signal from `/proc/net/wireless`, wired
negotiated speed from sysfs, and interface addresses using `getifaddrs`. Traffic
is shown as per-second receive/transmit rates, not lifetime totals. The fault row
is present only when drops/errors or carrier transitions have been observed in
the trailing 60 seconds. DNS and gateway probes are not performed.

Signal strength and Ethernet speed are best-effort kernel values; unsupported
values remain unavailable. Interfaces with common VPN/tunnel names or a tun
sysfs marker are labeled accordingly. No new runtime crate is required.

## Keyboard Status Panel

`keyboard-widget` listens to `xkb-monitor -n` on a worker thread. If the helper
cannot be started or exits, the panel reports the layout as unavailable rather
than inferring it from a multi-layout configuration. On labwc the panel is
read-only: the compositor does not expose a client API for querying or changing
the active layout. The widget intentionally does not inject synthetic key events
or modify compositor configuration.

## Threading and Resource Ownership

The network sampler and optional keyboard helper run off the Wayland thread.
They publish capacity-one channel updates and signal an eventfd; rendering,
Wayland proxies, DMA-BUF creation, and buffer release remain on the UI thread.
The renderer owns its cached background texture, and the Wayland host retains at
most three in-flight DMA-BUF buffers. Updates only redraw when their visible
snapshot changes.

The network and keyboard panels use non-exclusive `wlr-layer-shell` surfaces
and require compositor DMA-BUF support. Direct launches default to the top-right
of the first output; launches from the dock place the panel beside the clicked
status strip on that output. The network surface presents seven fields by
default and adds the fault row only while its recent fault count is non-zero.

## Audio Mixer

`audio-widget` consumes `AudioSnapshot` and `AudioAction` from the existing
PipeWire/WirePlumber monitor. It shows the default output and input controls and
up to three active application streams; volume sliders and mute controls target
PipeWire node IDs through the monitor, and the full-mixer button requests its
existing `LaunchMixer` action. Audio snapshots stay off the Wayland thread and
are polled by the host at up to one-second intervals; rapid slider actions are
coalesced by the audio service.

## Bluetooth Devices

`bluetooth-widget` consumes `BluetoothSnapshot` and sends `BluetoothAction`
values to the existing BlueZ system-D-Bus monitor. Its controls toggle adapter
power and this widget's own discovery session, then pair/connect/disconnect
visible devices by their BlueZ object paths. It displays up to five devices and
keeps D-Bus calls off the Wayland/render thread. When BlueZ is unavailable, the
panel reports that state rather than inventing device data.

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