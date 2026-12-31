# Wayland Compositor Compatibility

Dock is a Wayland client, not a compositor. Its main dock uses
`zwlr_layer_shell_v1`; application-window tracking uses
`zwlr_foreign_toplevel_manager_v1`. A compositor implementing those protocols
is a prerequisite, not proof that Dock's surfaces, input regions, scaling, or
DMA-BUF paths work correctly on that compositor.

## Verification status

The repository's `tests/compatibility.rs` contains ignored placeholder tests,
not an executable compositor integration harness. `TEST_REPORT.md` records a
`labwc:wlroots` session and a short live mounted-volume widget smoke test, but
does not document the full dock compatibility checklist below. This is partial
labwc evidence, not a complete compatibility pass.

| Compositor | Project status | Runtime verification |
| --- | --- | --- |
| labwc | Documented development target | Partial: mounted-volume widget smoke test only; full dock checklist not recorded |
| Sway | Candidate; confirm both required protocols | Not verified |
| Hyprland | Candidate; confirm both required protocols | Not verified |
| Wayfire | Candidate; confirm both required protocols | Not verified |
| river | Candidate; confirm both required protocols | Not verified |
| COSMIC | Candidate; confirm both required protocols | Not verified |

Do not describe a row as supported until the manual procedure below has been
completed and the compositor/version, GPU, and observations have been recorded.

## Manual verification procedure

Repeat this checklist independently in each compositor session:

1. Record the compositor and version, GPU/driver, output scale, and session
   environment. Use `wayland-info` to confirm that both required protocol
   globals are advertised.
2. Launch `dock` in the foreground and check startup logs. Confirm the dock is
   visible, auto-hide/reveal responds, and application windows populate the
   window list.
3. Pin, reorder, and launch an application; verify window activation, close,
   drag-and-drop, and desktop actions. Open and dismiss the context menu and
   window-list popups.
4. Add and remove enough pinned/running applications to resize the dock row.
   Verify the newest icon receives clicks before and after a hide/show cycle;
   repeat with horizontal and vertical anchors if available.
5. Register and unregister a StatusNotifier item, open and close each available
   standalone widget, and verify input remains confined to visible surfaces.
6. Resize the output and test fractional/integer scaling, output hotplug, and
   suspend/resume when supported. Check for stale surfaces, blank frames, or
   input regions that no longer match the visible content.
7. Record the outcome and relevant logs. A missing protocol or a failure in a
   required behavior must be reported as unsupported or partial, not silently
   counted as a pass.

The regular GitHub-hosted CI jobs cover compilation and unit tests but do not
provide a compositor session or representative GPU/DMA-BUF device. They cannot
replace this manual runtime pass. The ignored compatibility tests are not a
substitute for the checklist until they are backed by a real integration
harness.