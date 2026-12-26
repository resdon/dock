# Browser Tab Integration

## Purpose and Boundary

Wayland foreign-toplevel protocols expose application windows, not browser tabs.
Dock therefore keeps compositor window discovery as the source for regular
applications and offers an optional browser-extension bridge for tabs. This
integration supports Firefox and Chromium, Chrome, Brave, Vivaldi, and Edge
where their browser branding is exposed to the extension; it does not infer tabs
in arbitrary native applications.

## Data Flow

```mermaid
flowchart LR
    A[Firefox or Chromium extension] <-->|Native Messaging stdio| B[dock-browser-bridge]
    B <-->|Unix datagrams in XDG_RUNTIME_DIR| C[Dock browser-tabs service]
    C --> D[Window-list tab rows]
    D -->|activate, close, set media volume or mute| C
```

The extension reacts to tab and window events, debounces snapshots, and reports
tab/window IDs, title, active/audible/mute flags, and best-effort media volume.
It omits URLs. The browser launches `dock-browser-bridge` using the registered
native-messaging host manifest. The host validates the browser message type and
forwards bounded JSON datagrams between the browser and Dock. Dock owns one
nonblocking `dock-browser-tabs.sock` endpoint in `XDG_RUNTIME_DIR`; it processes
updates on the main event-loop poll and redraws only when tab state changes.

## Window-List Behavior

- When a matching browser snapshot exists, tab rows replace that browser's
  compositor window rows; the preview continues to use the browser window's
  regular foreign-toplevel capture when available.
- Tabs marked active in their browser window are ordered before background tabs,
  keeping their mixer rows easy to find. Left-click activates the tab; the red
  close control and middle-click close only that tab.
- Each tab has a separate volume slider. The extension reads and sets
  `HTMLMediaElement.volume` for audio/video elements in the tab and its injected
  frames. Tabs without a controllable media element show volume as unavailable.
- A speaker icon toggles the browser's native mute state for that tab, including
  pages whose audio is not exposed through controllable HTML media elements.
- Slider changes update immediately; mute icons change only after a browser
  snapshot confirms the native tab mute state. This avoids showing a successful
  mute when the browser rejects the request.
- The volume slider does not control WebAudio-only output, browser-internal
  pages, or audio rendered outside HTML audio/video elements. The native mute
  icon still controls the browser tab's full audio output; app-wide PipeWire
  sliders are intentionally hidden while browser tab rows are shown.

## Permissions and Lifecycle

The optional extension asks for `tabs`, `nativeMessaging`, and HTTP/HTTPS host
access so it can observe tab titles and adjust media elements. It does not read
or transmit page URLs or content. The Firefox native-host manifest restricts
access to `dock-tabs@resdon`; the Chromium manifest restricts access to the
extension ID embedded in its manifest. The Dock socket is created in the
per-user runtime directory with mode `0600`; host socket names are unique per
browser-launched process and validated before accepting updates.

Run `scripts/install-browser-tabs.sh` after installing the bridge binary to
register native-host manifests. The script does not install the extension into
the browser: users load the Firefox extension temporarily through
`about:debugging` or load the unpacked Chromium extension with Developer mode.
If the extension or Dock restarts, the host reconnects and sends a fresh
snapshot. A missing or malformed extension message cannot prevent the main
window list from working; the bridge is optional.

## Implementation and Tests

- Runtime protocol and bounded snapshot handling: `src/services/browser_tabs.rs`
- Native-messaging stdio host: `src/bin/dock_browser_bridge.rs`
- Browser integrations: `assets/browser-tabs/firefox/` and
  `assets/browser-tabs/chromium/`
- Window-list rows, drawing, and hit targets: `src/app/window_list.rs` and
  `src/interaction/click.rs`
- Volume bridge smoke tests: `assets/browser-tabs/tests/content.test.cjs`
- Rust bridge tests: `cargo test --lib services::browser_tabs::tests --locked`

JavaScript syntax and content-volume behavior can be checked with
`node --check` on the extension scripts and
`node --test assets/browser-tabs/tests/content.test.cjs`.