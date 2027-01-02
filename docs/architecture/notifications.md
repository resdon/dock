# Notification Service and History Widget

## Overview

`notification-widget` is a standalone executable with two modes. Its normal mode
opens the small Wayland history panel; `--daemon` runs the session-bus service
independently of Dock's main process. The installed XDG autostart entry starts
the daemon at login, and opening the history panel starts it on demand if it is
not already running.

The daemon implements `org.freedesktop.Notifications` and exposes a private
control API at `org.resdon.Dock.NotificationCenter`. It requests the standard
notification name at startup. The setting `replace_existing` defaults to `true`
and controls whether Dock includes the D-Bus `REPLACE_EXISTING` request flag.
D-Bus replacement is cooperative: an existing daemon must have allowed
replacement. Dock does not terminate another process. If replacement is refused,
the standalone service still runs and records Dock-observed events, but standard
notifications continue to be delivered to the existing owner.

## Sources and behavior

- Application notifications are accepted using the Freedesktop Notifications
  API and stored in history. Replacement IDs update the matching history item.
- Email and completed-download categories are heuristics based on application
  names and notification text; the service cannot inspect mailboxes or browser
  downloads. Applications must send standard desktop notifications.
- USB connects/disconnects are detected by comparing Linux sysfs snapshots every
  three seconds. Bluetooth connections are compared against BlueZ system-bus
  snapshots at the same interval. Initial snapshots establish baselines and do
  not create a burst of notifications for devices already connected at login.
- Network notifications track whether the default-route interface's link is
  online. A route change between two online interfaces is not currently a
  separate event.
- Playback transitions are polled from MPRIS players. `Playing` and subsequent
  `Stopped` transitions are recorded; a stopped transition does not distinguish
  track completion from a user stopping playback. A player already playing when
  the daemon starts establishes the baseline without an initial start alert.
  Players without MPRIS are not detected.

## History and UI

The service stores at most 200 entries in
`$XDG_STATE_HOME/dock/notifications.json` (or the user state directory selected
by `dirs`). It writes updates through a same-directory temporary file and
replacement rename. Notification text is bounded and treated as plain text.
Dismissal marks an entry as dismissed but keeps it in history; Clear history
removes the saved entries. The replacement preference is stored separately at
`$XDG_CONFIG_HOME/dock/notifications.json` (or the user config directory).

The panel shows five entries per page, provides an individual dismiss control,
pagination, a clear-history button, a service-status message, a replacement
setting, and the shared widget close button. The panel is opened from the
notification icon in the dock status strip; it is not an unsolicited toast
window for every incoming message.

## Lifecycle and resource use

The history widget polls the private control API from a worker thread and only
redraws when its snapshot changes. USB/network monitoring and MPRIS polling run
in the independent daemon, not in the Wayland render loop. The service name
prevents duplicate daemon instances; state is bounded to 200 notifications.
Stopping Dock's history panel does not stop the daemon, so notifications continue
to be collected until the user session ends or the service is explicitly stopped.

Automated tests cover history persistence and bounds, replacement IDs,
dismissal, category classification, popup actions, and the status-strip hit
target. A real session-bus takeover test and compositor/GPU interaction test
still require a live user session; the replacement setting should be tested
alongside the desktop's existing notification daemon before deployment.