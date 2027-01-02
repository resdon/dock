# Wayland Integration Architecture

## Purpose

The Wayland module provides a high-level abstraction over Wayland client protocols for creating windows, popups, and handling input events. It works with `labwc` (and other Wayland compositors) without implementing a compositor itself.

## Location

`wgpu-api/src/wayland.rs` (~1400 lines)

## Architecture

```mermaid
flowchart TD
    subgraph Dock["Dock (wgpu-api)"]
        A[Application Code] --> B[Wayland Abstraction]
        B --> C[Window management]
        B --> D[Popup management]
        B --> E[Input handling]
        C --> F[Scene graph]
        D --> F
        E --> G[Interaction system]
    end

    subgraph Compositor["Wayland Compositor (labwc)"]
        H[Surface positioning]
        I[Surface stacking]
        J[Input routing]
        K[Popup placement]
    end

    F --> L[Surface presentation]
    L --> H
    L --> I
    J --> E
    K --> D
```

## Responsibilities

| Responsibility | Owner |
|----------------|-------|
| Window positioning, stacking, decorations | **Compositor (labwc)** |
| Input routing | **Compositor (labwc)** |
| Toplevel management | **Compositor (labwc)** |
| Popup placement | **Compositor (labwc)** |
| Rendering pixels inside windows | **Dock (wgpu-api)** |
| Scene graph management | **Dock (wgpu-api)** |
| Animations | **Dock (wgpu-api)** |
| Video rendering | **Dock (wgpu-api)** |

## Active Keyboard Layout

The system-bar layout indicator reads the active group from `wl_keyboard` and
resolves its index against the compositor-provided XKB keymap. Static XKB
configuration such as `XKB_DEFAULT_LAYOUT` or `setxkbmap -query` cannot identify
the active group when multiple layouts are configured, so it is only a startup
fallback. If a compositor does not deliver live keyboard modifier/group events
to the dock, the optional `xkb-monitor -n` helper can provide updates instead.
Unknown active groups are not guessed from the first configured layout.

## System Bar Clock

The system-bar clock displays local time in a 12-hour format with an explicit
uppercase `AM` or `PM` suffix. Its time string is refreshed by the system-bar
sampler alongside the date and status indicators. The clock reserves extra
right-edge width for the full meridiem marker, and the dock date/time block uses
shaped-line measurement to keep that marker on the same line as the time.

## Running Application Grid

Each output has a separate layer surface for the expandable background-app
grid, positioned beside the keyboard-layout block. It combines registered
StatusNotifier items with a bounded set of supported process-discovered apps,
keeps user-arranged slots, and reuses the renderer's cached icon textures. The
first three app slots retain their collapsed-grid coordinates while the tray is
expanded; newly revealed slots occupy additional rows in vertical layouts. The
grid unmaps while the main dock is fully hidden. After unmapping, it sends a
bufferless remap commit and waits for a new layer-shell configure before
attaching another DMA-BUF.

## Browser Tab Entries

Wayland foreign-toplevel management reports application windows, not the tabs
inside a browser. The optional browser integration is documented in
[`browser-tabs.md`](browser-tabs.md): Firefox and Chromium-family extensions
publish bounded tab snapshots through `dock-browser-bridge` to Dock's private
`XDG_RUNTIME_DIR` datagram socket. The snapshot contains tab/window IDs, title,
active/audible/mute state, and supported media volume; it intentionally omits
URLs. Tab close and activation actions return through the same browser-specific
native-messaging host. The extension's HTML `audio`/`video` control is
best-effort and does not claim per-tab control over WebAudio-only or browser
internal pages. A separate native tab-mute action covers browser audio regardless
of whether HTML media volume is available. Native application tabs remain
undiscoverable unless that application supplies its own integration.

## Dock Visibility Handle

Each output has a small, rounded shared-memory subsurface at the screen edge
nearest its dock: top/bottom handles are horizontally centered on the main dock,
and left/right handles sit on the corresponding side. The grip and settings
icon are placed against that same screen edge. The handle stays visible while
the dock is hidden. Auto-hide applies the same fade opacity to the main icon row
and its side surfaces, ending fully transparent while leaving only the edge
trigger region active. A left click toggles the explicit visibility
override without changing the configured auto-hide policy; hiding also clears
input from the main dock and the separate shortcut/background-app surfaces so
invisible controls cannot intercept input. The handle is attached to the main
dock surface and its position is recalculated when the dock geometry changes.
Only pixels with nonzero rendered grip coverage toggle visibility; hit testing
uses the same antialiased pixel coverage as the shared-memory renderer. The
Settings gear is rendered and hit-tested at 8 logical pixels.

The system-settings SVG occupies a separate hit target beside the visibility
grip and opens the standalone `settings-widget` adjacent to the handle. The
panel edits Dock position, auto-hide, date/time and
status-icon visibility, dock icon size, and the desktop-grid enabled state.
Apply writes the Dock config and, when changed, the separate desktop config, then
sends a reconfigure datagram to the originating Dock process over a per-process Unix socket in
`XDG_RUNTIME_DIR`. Dock restarts itself with its original command-line
arguments so startup-only settings take effect; a directly launched Settings
panel can save configuration but cannot restart Dock.

## Two Popup Concepts

| Concept | Description | Use Case |
|---------|-------------|----------|
| **Visual popup** | Group of nodes drawn inside an existing window. No separate Wayland surface. | Tooltips, dropdowns within a window |
| **Wayland popup** | Separate Wayland surface managed by the compositor, with popup positioning, dismissal, and parent relationships. | Contextual menus extending outside the parent window |

## Key Types

| Type | Purpose |
|------|---------|
| `WaylandWindow` | A Wayland toplevel window |
| `WaylandWindowId` | Opaque window handle |
| `WaylandPopup` | A Wayland popup surface |
| `WaylandPopupId` | Opaque popup handle |
| `WaylandConnection` | Wayland client connection |
| `WindowState` | Window state (maximized, fullscreen, etc.) |
| `WindowType` | Window type (normal, tooltip, menu, etc.) |
| `InputEvent` | Unified input event (pointer, keyboard, touch) |
| `PointerEvent` | Pointer button/motion/scroll event |
| `KeyEvent` | Keyboard key press/release event |
| `TouchEvent` | Touch start/move/end/cancel event |
| `VisualPopup` | In-window popup (no separate surface) |
| `OutputInfo` | Display output information |

## Coordinate Space

- **Wayland surface coordinates**: Surface-relative, may differ from logical pixels due to scale factor
- **Logical pixels**: UI coordinates used by the scene graph
- **Conversion**: Viewport handles scale factor transformation

## Invariants

1. **Dock does not implement compositor functionality.** Window management is delegated to the compositor.
2. **Wayland surfaces are managed by the compositor.** Dock creates and configures surfaces; the compositor positions and stacks them.
3. **Input events are delivered by the compositor.** Dock receives and processes them; it does not route them.
4. **Popup surfaces have parent relationships.** A popup is dismissed when its parent is closed.

## Dependencies

- **Depends on**: `geometry` (Size, Point, Rect), `viewport` (scale factor)
- **Depended on by**: Application layer, renderer (for surface presentation)
- **External**: `wayland-client`, `wayland-protocols`, `smithay-client-toolkit`

## Safe to Modify

- Adding new window types
- Adding new popup configurations
- Adding new input event types
- Adding new output info fields

## Requires Caution

- Changing surface lifecycle management
- Modifying input event delivery
- Altering popup parent relationships
- Changing coordinate space conversions
