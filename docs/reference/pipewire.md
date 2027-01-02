# PipeWire & Screen Capture Reference

This reference covers the PipeWire and XDG Desktop Portal ScreenCast integration
used by the root Dock application. The root manifest directly declares
`pipewire = 0.10.1`; `pipewire-sys` and `libspa-sys` are transitive bindings
pulled in by that crate. Exact resolved versions are recorded in the root
`Cargo.lock`. The separate `wgpu-api` graph does not own this portal integration.

---

## 1. pipewire (Rust Bindings)

**Version:** `0.10.1`

### Official Documentation

| Resource | URL |
|----------|-----|
| Rust Bindings Documentation | https://docs.rs/pipewire |
| PipeWire API Documentation | https://docs.pipewire.org |
| PipeWire Design Documentation | https://pipewire.org/docs/ |
| PipeWire Rust GitHub | https://github.com/mvlabat/pipewire-rs |
| PipeWire DMA-BUF Sharing | https://docs.pipewire.org/devel/page_dma_buf.html |

### Architecture in Dock

`src/services/pipewire_capture.rs` is the live application capture service. It
uses the `pipewire` crate for PipeWire main loops, contexts, streams, SPA format
parsing, mapped buffer access, and stream callbacks; it uses `zbus` for portal
requests. `pipewire-api/` is a root-workspace member and currently supplies
renderer-neutral owned-frame types and checked mapped-buffer copying; it does
not own runtime PipeWire connections or workers yet. The callback adapter in
`src/services/capture/frame.rs` maps negotiated SPA metadata to that API,
applies the existing black-border trim, and publishes CPU-owned storage. Pure
selected-stream and snapshot-refresh decisions live in
`src/services/capture/preview_policy.rs`; silent-stream timing policy lives in
`src/services/capture/stream_health.rs`. Application renderer code later
uploads a selected frame or preview snapshot; no borrowed `pw_buffer` reaches
wgpu.
The [video frame contract](../contracts/video-frame.md) defines the normalized
metadata and ownership rules for future import paths; [ADR-010](../decisions/010-video-frame-import-boundary.md)
keeps DMA-BUF optional and requires the CPU/SHM fallback.

One worker thread owns each captured PipeWire stream and its PipeWire loop.
Portal requests and the monitor are asynchronous Tokio work; the Wayland and
renderer work stays on Dock's main thread. A node ID is the stable PipeWire
stream identity; vector indexes are transient and may change when streams are
removed. Window matching prefers stable Wayland toplevel IDs, with a guarded
title fallback for unbound streams.

### ScreenCast request sequence

Dock uses these ScreenCast portal calls over the session bus:

1. `CreateSession` creates a portal session and returns a session object path.
2. `SelectSources` sets source-type mask `3` (monitor `1` plus window `2`),
   allows multiple sources, excludes the cursor, and supplies a saved restore
   token when available. It requests `persist_mode = 2`, which is
   backend-dependent. Dock's configured chooser emits one selected window line
   per invocation; the monitor manages window capture through repeated capture
   operations.
3. `Start` returns the stream list. Dock reads the PipeWire node ID and optional
   size metadata from each stream tuple.
4. `OpenPipeWireRemote` returns a file descriptor for the PipeWire remote; Dock
   creates owned FD clones for the corresponding stream workers.
5. A `Session.Close` call ends a probe/failed session or a session after its
   final worker has stopped. A session backing an active worker must remain
   alive.

The portal's `Response` signals are awaited with bounded timeouts. The
`chooser-all.sh` script and `/tmp/chooser-*.txt` files are a Dock-specific
integration used to enumerate/select window titles; they are not part of the
XDG portal contract.
See [the architecture page](../architecture/pipewire.md) for the call/lifetime
diagram and exact current policies.

### SPA format and buffer contract

Dock requests raw `BGRx`, `BGRA`, `RGBA`, and `RGB` video formats. The preferred
size comes from portal metadata, otherwise 1920×1080 is used as the preference;
the SPA range permits up to 7680×4320. The requested framerate has a 75 fps
upper bound. Negotiated `VideoInfoRaw`, not the preference, is authoritative for
frame dimensions and pixel format.

The callback adapts each SPA chunk's offset, size, stride, and optional
`SPA_META_VideoCrop` rectangle through `src/services/capture/frame.rs` into
`pipewire-api::copy_mapped_frame`. Invalid chunk geometry is dropped; invalid
crop metadata is ignored. The API returns packed CPU-owned bytes, after which
the PipeWire buffer is released as the callback returns. This behavior applies
even if the buffer's storage is shared memory;
the current Dock application path does not import PipeWire DMA-BUFs directly
into a GPU texture.
See the [frame contract](../contracts/video-frame.md) for the future
capability-driven fallback and completion-aware lease rules.

### Current DMA-BUF status

PipeWire's DMA-BUF flow requires both parties to negotiate data type, DRM
format/modifier compatibility, and safe synchronization/lifetime. Most
DMA-BUFs must not be assumed CPU-mappable. The PipeWire-to-wgpu capture import
path is not implemented: `wgpu-api/src/video.rs` contains legacy DMA-BUF
placeholders plus normalized frame/lease/importer scaffolding, while the
application uses CPU copies and renderer uploads. No live capture adapter or
PipeWire DMA-BUF import is present. Conversely, `src/render/dmabuf_export.rs`
is for wgpu-to-Wayland presentation; it is not capture import. Before changing
either path, follow [PipeWire's DMA-BUF documentation](https://docs.pipewire.org/devel/page_dma_buf.html)
and the GPU backend's ownership/synchronization rules.

---

## 2. pipewire-sys

**Version:** `0.10.1`

### Official Documentation

| Resource | URL |
|----------|-----|
| API Documentation | https://docs.rs/pipewire-sys |
| PipeWire C API Reference | https://docs.pipewire.org/devel/group__api__pw.html |

### Architecture in Dock

`pipewire-sys` is a low-level transitive FFI dependency of the high-level
`pipewire` crate. Dock does not directly declare it in the root manifest or
call its raw bindings from `src/services/pipewire_capture.rs`. If a future
change needs direct FFI, first verify that the high-level API cannot express
the required operation and document the unsafe boundary, ownership, and
version-specific API assumptions.

---

## 3. libspa-sys (Simple Plugin API)

**Version:** `0.10.1`

### Official Documentation

| Resource | URL |
|----------|-----|
| API Documentation | https://docs.rs/libspa-sys |
| SPA Documentation | https://docs.pipewire.org/devel/group__spa.html |
| SPA API Reference | https://docs.pipewire.org/devel/group__spa__pod.html |

### Architecture in Dock

SPA (Simple Plugin API) is the underlying framework for PipeWire's format,
buffer, and metadata contracts. The capture service accesses it through
`pipewire::spa`; `libspa-sys` is transitive, not a direct root dependency. Dock
uses SPA types for:

- **Format negotiation**: `SPA_FORMAT_VIDEO` for video frame formats.
- **Buffer/data types**: parsing the data exposed by PipeWire's mapped buffer.
  DMA-BUF import is not implemented by the application capture path.
- **Property dictionaries**: `SPA_POD` (Plain Old Data) for parameter passing.
- **Buffer metadata**: Frame timestamps, dimensions, stride, and optional video-crop information.

#### Key SPA Types

| Type | Meaning | Dock status |
|------|---------|--------------|
| `SPA_POD` | Generic property/parameter data | Used for format and metadata parameters |
| `SPA_FORMAT_VIDEO` | Video format description | Used to negotiate raw video formats |
| `SPA_DATA_MemFd` | PipeWire shared-memory data type | May be exposed by mapped buffers; Dock copies visible bytes |
| `SPA_DATA_DmaBuf` | PipeWire DMA-BUF data type | General SPA type; PipeWire-to-wgpu import is not implemented |
| `SPA_BUFFER_META` | Buffer metadata such as crop and timing | Dock reads negotiated buffer chunk and optional video-crop metadata |

#### Format Negotiation

Video format negotiation uses SPA's POD system:

1. Dock announces raw video format choices and a preferred size range with an
   `SPA_PARAM_EnumFormat` pod.
2. PipeWire negotiates one `SPA_PARAM_Format`; Dock parses it into
   `VideoInfoRaw` and records the actual size and format.
3. The callback reads buffer chunk metadata and optional crop metadata, then
   validates and packs visible pixels for the application preview path.
4. DMA-BUF data types and modifiers are relevant to a future import path only;
   the current code does not announce a DRM-modifier support list.

#### DMA-BUF Format Modifiers

For a future DMA-BUF import path, the client would need to announce supported
DRM format modifiers, for example:

```
SPA_FORMAT_VIDEO_modifier → SPA_CHOICE_Enum of DRM modifiers
```

The producer selects a compatible modifier from negotiated capabilities. Dock
currently does not perform this negotiation for preview capture.

Dock requests `SPA_META_VideoCrop` for captured streams and validates the crop rectangle against the negotiated frame before copying rows. After applying metadata, it removes consecutive outer rows and columns whose RGB channels are all exactly zero, ignoring alpha/padding; fully black frames and frames without black margins retain their dimensions. The effective cropped dimensions are used by both preview upload paths.

---

## 4. Linux Screen Capture

### Official Documentation

| Resource | URL |
|----------|-----|
| XDG Desktop Portal Documentation | https://github.com/flatpak/xdg-desktop-portal |
| ScreenCast Portal | https://flatpak.github.io/xdg-desktop-portal/portals/screenscast.html |
| PipeWire Video Tutorial | https://docs.pipewire.org/en/latest/ |

### Architecture in Dock

Dock's window-list previews use the XDG Desktop Portal ScreenCast protocol,
which authorizes and provisions the PipeWire connection. The portal/backend and
PipeWire daemon are separate services; Dock is a client. The flow is:

```
1. Dock calls `CreateSession`, `SelectSources`, and `Start` on the portal.
2. The chooser integration selects individual window sources and the portal
   returns stream node IDs and optional stream metadata.
3. Dock calls `OpenPipeWireRemote` for the session FD and connects a capture
   stream to each returned node.
4. PipeWire delivers raw video buffers through each stream's process callback.
5. Dock validates/copies the buffer to CPU-owned frame data, then the window
   list asks the renderer to upload the selected frame or cached snapshot.
```

#### D-Bus Integration

The ScreenCast portal is accessed via session D-Bus:

- **Service**: `org.freedesktop.portal.Desktop`
- **Interface**: `org.freedesktop.portal.ScreenCast`
- **Session methods**: `CreateSession`, `SelectSources`, `Start`, and
  `OpenPipeWireRemote`; close the returned session object with `Session.Close`.

Dock uses `zbus` for D-Bus communication with the portal.

#### Permissions

The portal/backend controls authorization and source selection. A first capture
can show a desktop-managed prompt; later prompts may be suppressed by a restore
token or backend permission persistence. The current Dock request sets the
monitor/window source mask, allows multiple sources, and excludes the cursor;
the configured chooser currently selects one window per invocation. Support
for those options and the list of capture sources is backend/compositor
dependent; do not infer working compatibility from the protocol alone.

---

## Dependency and host compatibility

| Item | Dock relationship | Maintenance note |
|---|---|---|
| `pipewire` Rust crate | Direct root dependency, currently `0.10.1`. | Owns the safe PipeWire API used by capture workers. |
| `pipewire-sys` | Transitive binding. | Do not add a direct dependency just to reach APIs already available through `pipewire`. |
| `libspa-sys` | Transitive binding. | SPA access used by Dock is through the high-level crate's SPA module. |
| PipeWire daemon and portal backend | Host runtime services, not Cargo dependencies. | Their protocol behavior, source enumeration, and buffer negotiation can vary by version and compositor. |

Do not infer a supported system PipeWire version range from the Rust crate
version. Check the upstream `pipewire-rs` release notes and the target
distribution's development/runtime package metadata when changing the Rust
bindings or supported host environment.

## Failure isolation

| Symptom | Likely layer | First evidence to collect |
|---|---|---|
| No portal request or no capture session | Session bus / portal service | Check that `org.freedesktop.portal.Desktop` and its ScreenCast interface are available; launch with capture debug enabled. |
| Portal request timeout, chooser failure, or portal `buffer constraint mismatch` | Portal/backend | Record backend/compositor version and portal logs. Dock cannot fix a failure that prevents a usable PipeWire frame from being produced. |
| Node is returned but no negotiated format appears | PipeWire connection or stream negotiation | Check Dock's format debug output and PipeWire node state; compare requested size/formats to the negotiated result. |
| Negotiated format exists but there are no buffer diagnostics | PipeWire graph/backend delivery | Check `pw-top` and portal logs; distinguish an idle/static source from a delivery stall. |
| Buffer diagnostics appear but preview is blank or malformed | Chunk metadata / crop / pixel conversion / renderer | Compare offset, size, stride, crop and packed dimensions; then inspect frame fetch and texture-cache decisions. |
| Preview updates only after pointer or other UI activity | Frame-ready wakeup / event loop | Check eventfd/popup diagnostics and verify the selected stream is the one publishing frames. |
| Preview freezes after previously updating | Stream or portal/backend | The selected-stream watchdog requires at least five seconds of buffer activity followed by 15 seconds of silence while the popup is open. It cannot detect repeated unusable buffers. |
| Wrong window preview | Window-to-stream binding | Verify stable toplevel ID binding and title fallback diagnostics; duplicate titles and transient portal lists need special attention. |

For commands and a staged diagnosis, see
[`docs/testing/pipewire-capture.md`](../testing/pipewire-capture.md).

## Testing boundary

Unit tests can validate format parsing helpers, chunk bounds, crop/stride
packing, snapshot policy, session-retention decisions, and recovery thresholds.
They do not prove that a portal supplies frames or that the GPU/Wayland path
renders them correctly. Portal/session, live update, compositor, GPU, and
long-running resource checks require a real desktop session; the standard CI
runner does not provide that runtime environment. The capture testing guide
lists the manual checklist and evidence to record.

For diagnosing whether Dock's background ScreenCast requests interact with another
application, run Dock with `DOCK_DISABLE_WINDOW_CAPTURE=1`. This skips its XDG
ScreenCast connection and capture workers; window-list live previews are
unavailable for that run. The setting is diagnostic and does not change the
default capture behavior.
