# Connected Devices Widget

The connected-devices panel is a standalone status widget launched from the
dashed status strip. It uses the shared status-widget renderer, theme, close
control, and positioning logic; the fourth top-row tray icon opens
`devices-widget`.

## Discovery and lifecycle

The widget scans `/sys/bus/usb/devices` on a worker thread every two seconds
while its panel is open. It excludes hubs and USB interface entries, then uses
device/interface class and protocol descriptors (with a product-name fallback)
to categorize common cameras, keyboards, mice, other HID devices, printers, and
mass-storage devices. Snapshots are sorted by display name and the panel shows
up to five entries. Device labels are best-effort sysfs descriptors; missing
descriptors fall back to the USB vendor/product IDs.

This is a read-only USB inventory, not a general list of Bluetooth, network, or
all kernel devices. It requires no additional service or privilege. The worker
stops after the widget's receiving channel is dropped. Its one-slot channel
prevents snapshots from accumulating if the Wayland loop is busy, and the panel
redraws only when the received device list changes.

The panel maps each category to a bundled icon under `assets/svg/devices/`.
Those files are tracked in the asset provenance inventory; the widget does not
duplicate artwork or create GPU resources outside the shared renderer.

## Wallpaper persistence

The desktop settings picker copies a selected, validated wallpaper to
`desktop-wallpaper.<extension>` in `$XDG_CACHE_HOME/dock/` (or the user cache
directory selected by `dirs`) using a same-directory temporary file and atomic
rename. The `desktop.json` setting stores this cached path, and startup migrates
older wallpaper paths into the cache before the desktop surface loads them. The
source file is never modified.