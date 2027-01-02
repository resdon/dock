# PipeWire Window-Capture Testing and Troubleshooting

This guide covers Dock's live window-list previews, which use the XDG Desktop
Portal ScreenCast protocol and PipeWire. It complements
[`docs/architecture/pipewire.md`](../architecture/pipewire.md), which documents
ownership, formats, frame lifetimes, and recovery logic.

## What this guide can and cannot validate

`cargo test` can exercise Dock-side parsing, validation, packing, snapshot,
session-retention, stream-state, and recovery-threshold logic. It cannot prove
that the portal backend selected a window, that PipeWire delivered buffers, or
that a wgpu texture was displayed by a real compositor. Standard CI does not
provide that full desktop environment. Live capture, compositor compatibility,
and long-running CPU/RAM behavior require a suitable Wayland/PipeWire session.

The capture path currently copies mapped SPA data into CPU-owned bytes and then
uploads preview pixels through the renderer. PipeWire DMA-BUF import is not
implemented. Dock's separate `dmabuf_export.rs` path concerns output
presentation, not capture.

## Prerequisites and baseline

Before a live run:

1. Use a running Wayland compositor and session D-Bus.
2. Confirm a PipeWire server is running and the XDG Desktop Portal ScreenCast
   interface is available. Service names vary by distribution and backend; for
   example, inspect the user units with
   `systemctl --user status pipewire.service xdg-desktop-portal.service` and
   inspect the bus owner with
   `busctl --user status org.freedesktop.portal.Desktop`.
3. Identify the portal backend in use. The desktop portal frontend and its
   compositor-specific backend are distinct services; include both versions in
   a bug report.
4. Start Dock with `DOCK_PIPEWIRE_DEBUG=1` in its environment and keep stderr
   available. Diagnostics can include captured window titles, so treat logs as
   potentially sensitive and disable debug output after the run.
5. Use a window with visible, changing content (for example, a clock or video)
   when testing whether frames continue to update. Static windows may only
   deliver frames when their content changes.

To determine whether a failure depends on Dock's background capture requests,
run a separate comparison with `DOCK_DISABLE_WINDOW_CAPTURE=1`. This disables
Dock's ScreenCast connection and workers for that process; live window-list
previews are expected to be unavailable. It is a diagnostic comparison, not a
fix.

## Stage-by-stage diagnosis

### 1. Portal connection and authorization

- Look for portal request/session startup in Dock's logs.
- Check the portal frontend and backend logs using service names provided by
  the target distribution, for example
  `journalctl --user -u xdg-desktop-portal.service -f` and the matching backend
  unit.
- A timeout or chooser failure before a PipeWire node is returned is a portal
  request/source-selection issue, not a pixel-conversion failure.
- `chooser-all.sh` and `/tmp/chooser-*.txt` are Dock-specific integration
  artifacts. Their selection/list output is not part of the portal API; do not
  assume the files describe current portal state after a failed request.
- A restore token is backend-dependent. Some backends persist permission
  without returning a token; do not treat a repeated prompt as proof that a
  token was corrupted.

### 2. PipeWire stream creation and negotiation

- Confirm `Start` returned a node and Dock attempted `OpenPipeWireRemote`.
- In Dock's debug output, record the negotiated `VideoInfoRaw` size and format.
  Requested dimensions and framerate are preferences/bounds; the negotiated
  values control parsing.
- Use `pw-top` or `pw-cli ls Node` where available to inspect graph activity and
  node presence. These tools show PipeWire state, not whether Dock's renderer
  displayed the frame.
- If a node exists but no format is negotiated, investigate the PipeWire
  connection or format negotiation. If negotiation succeeds but no buffers
  arrive, correlate PipeWire activity with portal/backend logs.

### 3. Buffer delivery and CPU frame packing

Dock's rate-limited debug diagnostics include chunk offset, size, stride, crop,
packed dimensions, format, and frame generation. Check that:

- the chunk size can contain the negotiated rows and stride;
- crop coordinates fit within the negotiated frame;
- packed dimensions are non-zero and match the visible content;
- new frame generations appear while the selected content changes.

Invalid/truncated chunk data is dropped for safety. Invalid crop metadata falls
back to the full negotiated image. All-black frames are retained; trimming
removes only consecutive black outer rows/columns and is not a general content
crop. RGB/BGRx/BGRA channel ordering and alpha/padding should not be inferred
from a screenshot alone; use the negotiated format diagnostics.

### 4. Selection, wakeup, and renderer upload

- The selected row must correspond to the stream being observed. Dock prefers a
  stable Wayland toplevel ID binding and uses guarded title matching only for
  unbound streams; duplicate titles can make matching ambiguous.
- With the window-list popup open, the selected stream can publish full-size
  frames. Other streams retain a downscaled snapshot (maximum 320 pixels on
  either dimension), refreshed at most once per second.
- A selected-frame publication should notify the Wayland loop via eventfd when
  available. If the eventfd could not be created, the popup uses a short polling
  timeout instead.
- If frame generations change but the preview does not, inspect frame-fetch,
  conversion, texture-cache, and popup-render diagnostics. A renderer cache miss
  may require an upload even when the generation is unchanged.
- If Dock has no usable frame, the preview block can be absent; negotiated size
  alone is not proof that pixels were delivered.

### 5. Stream recovery behavior

The active Dock recovery path is in `src/services/pipewire_capture.rs`:

- `Error` is terminal; `Unconnected` is terminal only after successful format
  negotiation. `Paused` is not treated as failure.
- The worker is asked to stop. The monitor removes it after the thread exits and
  recaptures only if the portal still lists the window.
- The selected-stream silence watchdog is checked every five seconds while the
  window-list popup is open. It requires buffer delivery to have been observed
  across at least five seconds before 15 seconds of silence triggers shutdown.
- No first-buffer/ongoing-activity evidence means the watchdog does not declare
  a stall. A stream that keeps delivering unusable buffers is also outside this
  watchdog's detection capability.

The generic `src/recovery/capture_recovery.rs` type is not integrated into this
active path; its `RecoveryResult` values do not perform portal recapture.

## Reproducible live-update and soak procedure

1. Record the Dock build/commit, compositor, portal frontend/backend versions,
   PipeWire version, GPU/driver, and whether capture starts with an existing
   restore permission or a new prompt.
2. Start Dock with `DOCK_PIPEWIRE_DEBUG=1`; open the window-list popup and select
   an animated/visibly changing window.
3. Confirm that negotiated format/size and buffer metadata appear, frame
   generations advance, and the displayed preview changes without requiring
   unrelated pointer or window activity.
4. Keep that selected preview visible for at least 10 minutes. Record whether
   buffers continue arriving and whether portal/backend errors recur. If the
   watchdog triggers, preserve the shutdown/recapture messages and confirm
   whether the replacement stream negotiates and resumes frame delivery.
5. Sample Dock and portal CPU/RSS periodically (for example, with
   `ps -p PID -o pid,etimes,%cpu,rss,nlwp` and `/proc/PID/smaps_rollup`,
   replacing `PID` with the process ID) and record the sample interval and
   workload. Do not infer a leak from a short increase alone; distinguish a
   stable plateau from a sustained trend, and account for active windows,
   resolution, scaling, and renderer cache state.
6. Repeat popup close/open and selection changes to check that old workers and
   sessions are retired and that FD counts do not grow monotonically. Record
   portal restarts separately; they can invalidate a run.
7. Re-run with capture disabled as a comparison only if necessary. That run
   should not display live previews and is not a successful capture test.

A soak is inconclusive if the selected content was not visibly changing, no
buffer delivery was confirmed, the portal/backend was repeatedly failing, or
the preview pixels could not be observed. Report those limits instead of
calling it a successful frame-update validation.

## Unit-test coverage

Run the Dock capture-service tests from the repository root:

```bash
cargo test -p dock --lib pipewire_capture --locked
```

For the complete root suite, use the CI-equivalent locked workspace command:

```bash
cargo test --workspace --all-features --locked
```

Passing these tests validates Dock-side logic only. It does not replace the live
portal/PipeWire/Wayland procedure above. For CPU profiling, use
[`profiling.md`](profiling.md); for renderer/GPU investigation, use
[`gpu-validation.md`](gpu-validation.md).

## Evidence to attach to a bug report

- Dock commit/build and relevant `DOCK_PIPEWIRE_DEBUG=1` output, with private
  window titles redacted if needed.
- Portal frontend and backend versions plus their relevant journal messages.
- PipeWire version and observed node/activity state.
- Negotiated frame size/format, last observed buffer generation/time, and
  whether the preview was selected and visible.
- Compositor, GPU/driver, session type, and whether capture was tested with an
  animated window.
- Duration/workload and periodic CPU/RSS/FD observations for any soak report.
- Whether `DOCK_DISABLE_WINDOW_CAPTURE=1` changed the observed behavior.