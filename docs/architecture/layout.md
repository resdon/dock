# Layout System Architecture

## Purpose

The layout system determines where dock items, widgets, and popups are positioned. It works with the physics engine to provide smooth, spring-based transitions between layout states.

## Location

`wgpu-api/src/layout/` (4 modules)

## Architecture

The layout system has two complementary layers:

1. **Visual layout** (`layout/dock.rs`) — Determines the logical arrangement of dock items
2. **Physical layout** (`physics/dock.rs`) — Provides spring-based animation for layout transitions

```mermaid
flowchart TD
    A[Layout Request] --> B{Type of change?}
    B -->|Add icon| C[Insertion logic]
    B -->|Remove icon| D[Recalculate slots]
    B -->|Reorder| E[Update ordering]
    B -->|Resize| F[Recalculate positions]

    C --> G[Dock Arrangement]
    D --> G
    E --> G
    F --> G

    G --> H[Target Position Calculation]
    H --> I[Physics Dock]

    subgraph Physics["Spring-based Animation"]
        I --> J[Spring forces to targets]
        J --> K[Velocity integration]
        K --> L[Updated positions]
    end

    L --> M[Scene Node Transforms]
    M --> N[Visual Result]
```

## Module Map

| Module | Responsibility |
|--------|----------------|
| `layout.rs` | Layout types (Insets, CornerRadius, Shadow) |
| `dock.rs` | Visual dock layout — item arrangement, spacing, axis |
| `arrangement.rs` | Layout arrangement algorithms |
| `insertion.rs` | Insertion logic — finding slots, making room |
| `projection.rs` | Projection — aligning items to axes/paths |

## Key Types

| Type | Purpose |
|------|---------|
| `Dock` (layout) | Visual dock layout configuration |
| `DockItem` (layout) | Visual dock item with slot and position |
| `DockConfig` (physics) | Physical dock parameters (spacing, springs, interaction) |
| `DockAxis` | Horizontal or vertical dock orientation |
| `DockDragState` | Drag state for dock items |
| `Insets` | Padding/margin values |
| `CornerRadius` | Corner radius for rounded rectangles |
| `Shadow` | Drop shadow configuration |

## Coordinate Space

- **All layout operates in logical pixel coordinates.**
- Layout positions are relative to the dock's origin.

## Application Dock Surface Orientation

`src/app/dock_layout.rs` provides the application layer's anchor-aware row
geometry. Top and bottom docks keep a horizontal surface; left and right docks
use a tall surface whose logical app row is transformed into the physical
surface during drawing. Pointer coordinates are mapped back through the same
axis conversion before hit testing. Popup placement remains in surface space;
pointer state is transformed from the virtual row back to that space for popup
bounds checks, hover feedback, and click selection. Input regions follow the
app row rather than an assumed horizontal strip. Popup surfaces open away from
their parent dock edge, so a top-anchored dock places its window list and
context menus below the dock. Running indicators stay below icons in horizontal
docks; for a left-anchored vertical dock they render on the right side of each
icon. Resizing the row refreshes its Wayland input region even while visible,
so newly added or removed apps do not leave stale click bounds.

The visibility grip and Settings icon remain flush with the screen edge for
every anchor: top/bottom docks use the matching horizontal edge, and vertical
docks use their own left or right edge with the gear beneath the grip. For
top-anchored docks, the date/time surface is aligned to the screen top and the
clock baseline starts at the top of the block; its date and weekday rows are
also laid out from the top. Vertical docks pin the date/time surface to the
corresponding top corner. The dashed status block starts below a vertical dock's
lower end, and its background-app tray starts below that block and stretches to
the output's bottom edge. The original app icons retain their coordinates when
the tray expands; additional slots extend down the vertical surface, with a
matching full-height input region. Initial placement and geometry
resynchronization use the same calculations.

## Invariants

1. **Layout determines target positions; physics animates to them.** Layout does not directly set visual transforms.
2. **Dock items have a logical ordering.** Position is derived from slot index, not stored directly.
3. **Insertion recalculates all target positions.** Neighboring items move aside through spring constraints.
4. **Projection aligns to axes.** Items constrained to the dock's axis cannot leave it.

## Desktop File Grid Settings

The full-output desktop file grid is implemented by `src/app/desktop_files.rs`
and `src/app/screen_grid.rs`. Right-clicking an empty grid cell opens a context
menu with **Settings**, which launches the separately packaged
`desktop-settings-widget` using the shared standalone-widget theme and renderer.

The widget edits `~/.config/dock/desktop.json`, separate from the Dock layout
config. Desktop can be enabled or disabled from the main Settings → Desktop tab.
When disabled, Dock does not create the full-output interactive grid surface or
run its desktop-file scanner. The validated defaults are enabled, 12 logical
pixels for icon size, 20 columns, 13 rows, a visible Trash item, and no
wallpaper; supported bounds are 4–48 pixels, 4–40 columns, and 3–30 rows. Trash uses the bundled `user-trash.svg`
icon and occupies the final grid cell when enabled. The previous Dock-level
desktop icon-size setting is used only when the new file does not exist.
Applying settings saves the file and requests Dock reconfiguration so enabling
or disabling the desktop updates surface and scanner lifecycles.

Desktop file icons use GIO's content-type guess for MIME classification, with
known extensions retained as a fallback when content type is generic or
unrecognized. The corresponding bundled Papirus icons live in
`assets/svg/desktop/mimetypes/` and are decoded once through the desktop icon
cache; an explicit icon from a `.desktop` launcher takes precedence, then the
system icon theme is tried if a bundled asset cannot be loaded. Directories and
the virtual Trash item continue to use `folder-yellow.svg` and `user-trash.svg`.
The MIME artwork is from the Papirus revision recorded in
`docs/asset-licensing.md` and is covered by the included GPL-3.0-only text and
Papirus attribution notice.

Wallpaper selection runs through the optional `zenity` file picker on a worker
thread. After validation, the chosen image is atomically copied into
`$XDG_CACHE_HOME/dock/` (or the user cache directory selected by `dirs`) and
the desktop settings store that managed path, so the source file can later move.
On startup, paths from older settings are copied into Dock's cache and the
settings file is updated; the desktop scanner only decodes the cached copy.
The empty-cell `New Symlink` action uses the same optional `zenity` dependency
to choose a target without blocking the dock event loop; canceling leaves the
desktop unchanged.
The desktop scanner decodes the managed image, rejects images over 32
megapixels, and shares the decoded pixels with output surfaces. Each surface
caches a cover-scaled wallpaper for its physical size so redraws do not resample
the image; grid hit testing, saved capacity, and painting use the same configured
row/column dimensions.

## Dependencies

- **Depends on**: `geometry` (Point, Rect, Size, Vector2D)
- **Depended on by**: Application layer, physics dock model

## Safe to Modify

- Adding new layout algorithms
- Adding new insertion strategies
- Tuning spacing and padding
- Adding new projection types

## Requires Caution

- Changing the slot-to-position calculation
- Modifying the dock axis handling
- Altering the insertion algorithm
