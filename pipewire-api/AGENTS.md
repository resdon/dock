# `pipewire-api` Agent Guide

## Current scope

This crate is a staged, renderer-neutral capture boundary. It owns validated
mapped-buffer row/crop copying, `Arc<[u8]>` frame payloads, typed stream
configuration/state/error contracts, and a nonblocking one-slot latest-frame
store. It depends on PipeWire to serialize raw-video SPA offers and parse
negotiated raw-video PODs, but it does not yet initialize the runtime, own a
stream/worker, call the XDG Desktop Portal, or upload GPU resources. Dock
currently owns those runtime lifecycles; the stream contracts are not yet wired
to live capture.

## Boundaries to preserve

- Do not add dependencies on `wgpu`, `wgpu-api`, Wayland, `zbus`, Dock window
  IDs, or application state.
- Do not retain borrowed PipeWire buffers. Return owned bytes before the
  producer's buffer is released.
- Keep frame metadata renderer-neutral and describe pixel format, dimensions,
  and ownership explicitly.
- Keep `LatestFrameStore` to one published snapshot per stream; its nonblocking
  API may report contention, and consumers that retain older `Arc` snapshots
  are responsible for that additional memory lifetime.
- Keep raw-video offer serialization and negotiated-format parsing in this
  crate. Do not copy the SPA builder/parser back into Dock or expose SPA types
  in the crate's public interfaces.
- Keep low-level future stream state and shutdown independent of portal session
  policy; Dock remains responsible for permissions, window binding, preview
  selection, recapture policy, and UI notifications.
- Worker shutdown must eventually be explicit, idempotent, and joinable away
  from the Wayland thread; do not make `Drop` block.
- Avoid an unbounded frame queue. The planned transport should expose a bounded
  latest-frame snapshot with sequence/status information.

## Validation

Use the root workspace commands for this member:

```sh
cargo test -p pipewire-api --all-features --locked
cargo clippy -p pipewire-api --all-targets --all-features --locked -- -D warnings
```

The crate declares Rust 1.89 MSRV and is validated by the root workspace MSRV
job. Live portal/PipeWire validation is not provided by unit tests and must not
be claimed until a real capture session is exercised.