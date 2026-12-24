# Interaction System Architecture

## Purpose

The interaction system bridges raw input events (mouse, touch, keyboard) to the physics engine and application logic. It provides two layers:

1. **Input normalization** — converts raw Wayland events into standardized input types
2. **Intent-based commands** — high-level semantic operations (drag, push, pull) that the physics engine executes

## Location

- `wgpu-api/src/interaction/` — Input event processing and routing
- `wgpu-api/src/physics/interaction.rs` — High-level `InteractionApi` trait
- `wgpu-api/src/physics/commands.rs` — `InteractionCommand` enum and `InteractionManager`

## Architecture

```mermaid
flowchart TD
    subgraph Input["Raw Input Sources"]
        A1[Mouse events]
        A2[Touch events]
        A3[Keyboard events]
        A4[Gesture events]
        A5[Scripted commands]
    end

    subgraph Normalization["Layer 1: Input Normalization"]
        B1[Pointer event types]
        B2[Touch event types]
        B3[Keyboard event types]
        B4[Gesture recognition]
        B5[Hit testing / picking]
    end

    subgraph Commands["Layer 2: Intent-Based API"]
        C1[InteractionCommand enum]
        C2[InteractionManager]
        C3[Command queue & batching]
        C4[InteractionApi trait]
    end

    subgraph Physics["Physics Execution"]
        D1[Force-based operations]
        D2[Field-based operations]
        D3[Structural operations]
    end

    A1 --> B1
    A2 --> B2
    A3 --> B3
    A4 --> B4
    A5 --> C1
    B1 --> C5[Hit test]
    B2 --> C5
    B4 --> C1
    C5 --> C1
    C1 --> C2
    C2 --> C3
    C3 --> C4
    C4 --> D1
    C4 --> D2
    C4 --> D3
```

## Two-Layer Design

In the dock's window-list popup, left-clicking the PipeWire preview activates
the window represented by that frame. Its top-right close square closes that
same window; both controls use the popup's shared configured close-button
geometry and the preview's first sorted window when the pointer is over the
frame.

The date/time widget is a visual-only layer surface with an empty Wayland input
region. Pointer input passes through its entire surface, including transparent
space above or beside the text; click routing also ignores any date/time
surface events defensively.

### Layer 1: Input Normalization (`wgpu-api/src/interaction/`)

Converts raw Wayland events into standardized types:

| Module | Responsibility |
|--------|----------------|
| `input.rs` | Pointer, touch, keyboard event types and routing |
| `picking.rs` | Hit testing — which body/node is under the pointer |
| `drag.rs` | Drag state tracking |
| `gestures.rs` | Gesture recognition (pan, pinch, rotate) |
| `commands.rs` | Command dispatch from input events |

### Layer 2: Intent-Based API (`wgpu-api/src/physics/`)

High-level semantic operations that abstract away implementation details:

| Operation | Type | Description |
|-----------|------|-------------|
| `drag(target, pointer)` | Force-based | Spring-based pointer following |
| `push(target, direction, strength)` | Force-based | Apply directional force |
| `pull(target, destination, strength)` | Force-based | Apply attraction force |
| `attract(region, strength)` | Field-based | Attraction field in region |
| `repel(region, strength)` | Field-based | Repulsion field in region |
| `insert(target, index)` | Structural | Create slot, neighbors move aside |
| `remove(target)` | Structural | Remove body and adjust layout |
| `cut(group, position)` | Structural | Split group at boundary |
| `merge(group_a, group_b)` | Structural | Combine two groups |
| `concentrate(region, center)` | Field-based | Attraction toward center |
| `disperse(region, strength)` | Field-based | Separation within region |
| `project(target, axis)` | Structural | Align to axis |
| `anchor(target)` | Structural | Pin to fixed position |
| `apply_force(target, force)` | Force-based | Direct force application |
| `apply_impulse(target, impulse)` | Force-based | Instantaneous impulse |

## Key Types

| Type | Purpose |
|------|---------|
| `InteractionApi` | Trait with all semantic operations |
| `InteractionCommand` | Enum covering 25+ interaction variants |
| `InteractionManager` | Command queue, batching, history, replay |
| `PhysicsDragState` | Tracks active drag (target, pointer, spring state) |
| `DragConfig` | Drag parameters (spring stiffness, damping) |
| `PointerInputEvent` | Normalized pointer event |
| `TouchInputEvent` | Normalized touch event |
| `KeyInputEvent` | Normalized keyboard event |

## Separate Widget Surface Input

The date/time block is a separate Wayland layer surface. Its pointer events are
kept out of main-dock icon hit-testing and popup occupancy tracking, so the
block's surface-local coordinates cannot open a dock app's window list.
The dashed keyboard/status block is also an independent layer surface. Its
pointer motion does not enter main-dock icon hit-testing; its dedicated control
clicks continue to use that surface's local coordinates.

The application context menu's `Quit Application` action matches all windows
by their normal app ID and, for Steam games, by the per-window resolved Steam
launch ID. It requests close through the foreign-toplevel handle and only uses
the PID directly associated with each matched window for its existing process
termination fallback.

## Coordinate Space

- **Input events**: Logical pixels (UI coordinates)
- **Physics operations**: Logical pixels (world coordinates)
- **Physical positions**: Device pixels (for high-DPI accuracy)

## Background Tray-App Grid Interaction

The expandable background tray-app grid has a separate Wayland layer surface
and routes its pointer events independently of the main dock's icon hit-testing.
Its entries come from all registered StatusNotifier items, including `Passive`
items, not from applications that happen to have open windows; only explicit
`SystemServices` and `Hardware` categories are excluded, since some clients
omit or use nonstandard categories, except that Steam is retained even if it
reports an unexpected category. Steam can also be discovered by its D-Bus
service name when the watcher registry omits it. The separate conventional tray
panel is not rendered. The tray item's own icon pixels and stable key are used
for rendering and slot reconciliation. The grid remains independent of the
keyboard block's enabled setting. Its dashed outline stays visible when no
eligible tray items are registered; only the icons disappear. The surface is
unmapped while the dock itself is fully hidden.
The grid also discovers a bounded set of known background clients by process
name (Steam, qBittorrent, Transmission, Deluge, Fragments, KTorrent, and
rTorrent) on a four-second worker scan. It resolves their installed desktop
icons and merges them with registered tray apps, preferring the tray entry when
the same app is present in both sources. Ordinary foreground/window processes
are not added. Process-backed icons launch their desktop app on left click and
use the shared app context menu on right click.
It uses two rows of 24-pixel icons in 28-pixel cells: the collapsed 64-pixel-wide
2×2 block shows three item cells and a `<` control in the bottom-right cell;
expanding reveals a `>` control in the same cell and extends the content
leftward to 4×2, revealing up to seven arranged items. Its dashed outline is
hidden by default and can be enabled with
`running_apps_block_border_enabled`; color, thickness, dash length, and dash gap
are independently configured through the other `running_apps_block_*` settings.
The fixed maximum-size surface keeps its compositor configuration stable, while
its input region follows the visible block and the background remains
transparent. Its bottom edge aligns with the StatusNotifier system-tray panel
for each dock anchor.
Dragging an icon to an occupied cell swaps entries, while a drop on an empty
item cell moves the icon there. A left click sends the item's StatusNotifier
`Activate` action (or its context-menu action when the item is menu-only); a
right click opens the shared tray context menu after converting grid-local
coordinates to the dock. Apps that do not register a StatusNotifier item are
not inferred from their processes or windows and will not appear here.
Set `DOCK_TRAY_DEBUG=1` to log watcher discovery counts and whether the grid
surface was mapped or which rendering stage failed; normal runs stay quiet.

## Desktop-File Screen Grid

The independent transparent bottom-layer surface scans visible regular files
and directories directly inside `~/Desktop`, then lays out at most 260 entries
in a 20×13 grid spanning the full output. Its dimensions and input region follow
the output's logical size, while cells, icons, labels, drag thumbnails, and the
context menu scale from a 480×270 reference layout. File icons are rendered
larger than their compact two-line labels, with both sized to fit their cell.
Desktop launchers use the `Icon=` value from their `[Desktop Entry]` section,
resolving absolute icon files or XDG icon-theme names; common document, media,
code, archive, package, and disk-image extensions use matching theme icons.
Steam launchers with `steam_icon_<appid>` values resolve the matching game's
cached icon first, preferring its icon artwork over library artwork.
Pinned Steam game identifiers (`steam_icon_<appid>` and `steam_app_<appid>`)
are passed through to the launcher and invoke Steam's `rungameid` URI. Other
pins resolve desktop entries by ID or an exact `StartupWMClass` match, so
window-class aliases such as `jetbrains-rustrover` launch their installed
desktop entry rather than being treated as an executable name.
Filename labels and inline rename/create text support Russian Cyrillic letters
in the compact bitmap font; other unsupported scripts retain the fallback glyph.
Desktop-grid appearance is configurable with `desktop_grid_lines_enabled`,
`desktop_grid_line_color`, `desktop_grid_line_alpha`, and
`desktop_grid_icon_size`. Marquee and drag-destination rectangles use dashed
borders configured by `desktop_grid_selection_border_color`,
`desktop_grid_selection_border_alpha`, `desktop_grid_drop_border_color`,
`desktop_grid_drop_border_alpha`, `desktop_grid_rectangle_border_thickness`,
`desktop_grid_rectangle_dash_length`, and `desktop_grid_rectangle_dash_gap`.
The marquee fill uses `desktop_grid_selection_fill_color` and
`desktop_grid_selection_fill_alpha`. Border thickness, dash length, and dash
gap are reference logical pixels and scale with the grid contents; color and
fill opacity values use the range 0–255. Cell boundary lines are disabled by
default, while selection and drag feedback remain visible. Enabled cell
boundary lines are temporarily hidden during file or marquee drags, leaving
the dashed drag-target or selection rectangle visible.
The bottom layer keeps
normal application windows above the desktop surface. Directory scanning and
icon decoding run on a worker; pointer events use surface-local
logical coordinates and are kept separate from dock hit-testing. Left-dragging
an entry to an empty cell moves it, while dropping
onto an occupied cell swaps the two entries. The path-to-cell index persists in
`$XDG_CACHE_HOME/dock/desktop_grid_index.json` (using the default user cache
directory when `XDG_CACHE_HOME` is unset); removed files are pruned and new
files take the first free cell. Hidden entries are excluded. A single left click
selects a file, and a second click on that same file within 400 ms opens it with
the XDG default handler; `.desktop` launchers use `gio launch` so their `Exec`
entry runs instead of opening the launcher as a text document. Other files use
`xdg-open`; dragging remains a separate gesture and does not open the file. The
context menu uses a compact 56×40 reference-pixel layout. A right click on a
file offers `Open`, `Open with`,
`Open folder`, `Rename`,
and `Move to Trash` actions. Moving to Trash applies to every currently selected
file when the menu target is selected; otherwise it applies to the clicked file.
Each path is attempted independently through `gio trash` on the scanner worker.
The chooser uses the XDG OpenURI portal (`OpenFile` with `ask=true`); the file
menu requests on-demand keyboard focus before Rename and releases it when the
menu is dismissed or another action is chosen. Rename input is handled by the
focused grid surface and rendered inline beneath the target file's thumbnail,
with a visible caret and entry underline. Press Enter to save or Escape to
cancel; the filesystem operation runs on the scanner worker. Rename refuses
invalid names and never overwrites
an existing item. An empty-cell context menu offers `Open Desktop`, `New File`,
`New Folder`, and `New Symlink`. The creation prompt is
rendered in the clicked cell and uses the grid's on-demand keyboard focus; Enter
creates the item and Escape cancels. New names must be single valid path
components, and existing entries are never overwritten. A symlink prompt asks
for its target path and names the link after the target's basename; relative
targets are relative to the Desktop directory. New entries prefer the clicked
cell when it is available, otherwise they use the first free cell. All creation
operations run on the scanner worker. Paths are passed as process arguments or
file descriptors, without shell expansion. Left-dragging from an empty cell draws a translucent selection box;
files whose cell centers fall inside it are highlighted and remain selected
after release. Clicking an empty cell clears the current selection. Dragging an
item that is part of a multi-selection moves the selected items together while
preserving their relative row and column offsets; dragging an unselected item
moves only that item. If the translated group overlaps unselected files, those
files move into the selected group's vacated cells. A group move that would
place any selected item outside the grid is rejected without changing slots.
During a drag, each selected item is outlined at its prospective destination
cell, using the same row/column translation as the drop operation; outlines are
shown only when the whole group remains within the grid. Pointer motion updates
the preview even within the same cell. The dragged file's icon is rendered as a
translucent thumbnail centered on the surface-local pointer coordinates, and
disappears on release or leave. The selection rectangle and selected-cell
highlights are drawn in the full-output grid surface using surface-local
coordinates.

## Invariants

1. **Input events are converted to interaction commands.** Application code should not directly manipulate physics.
2. **Commands are dispatched through InteractionManager.** Direct physics manipulation bypasses the command system.
3. **Drag uses spring-based pointer following.** The dragged object does not teleport to the pointer.
4. **Force vs structural operations are distinct.** Insert, cut, merge change relationships, not just forces.

## Dependencies

- **Depends on**: `physics` (InteractionApi, PhysicsWorld), `geometry` (Point, Rect)
- **Depended on by**: Application layer, Wayland input handlers

## Safe to Modify

- Adding new InteractionCommand variants
- Adding new InteractionApi methods
- Adding new gesture types
- Tuning drag parameters
- Adding new keyboard shortcuts

## Requires Caution

- Changing the command dispatch order
- Modifying coordinate space conversions
- Altering drag state machine
- Changing the picking/hit test algorithm
