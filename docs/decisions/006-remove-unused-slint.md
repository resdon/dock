# ADR 006: Remove the Unused Slint Integration

- **Status**: Accepted
- **Date**: 2026-12-25
- **Scope**: Widget rendering, `wgpu-api` public surface, build dependencies
- **Supersedes**: Slint integration details in ADR 005

## Context

The running dock and standalone widgets are implemented in Rust and rendered through the existing wgpu/Wayland paths. The Slint bridge, mirrored widget types, UI definition files, optional crate feature, and no-op build script have no runtime callers and are not part of the current rendering architecture.

## Decision

- Remove the unused Slint bridge module and its public re-exports.
- Remove the optional Slint dependency and feature from `wgpu-api`.
- Remove the unused `.slint` source files, no-op root build script, and Slint reference guide.
- Keep the existing Rust widget models, rendering, and interaction code; do not introduce a replacement UI framework.
- Update current architecture and testing documentation to describe the Rust/wgpu/Wayland paths.

## Consequences

- Builds no longer carry Slint dependencies or compile an unused UI bridge.
- Widget behavior and rendering remain owned by the existing Rust application and renderer subsystems.
- Downstream consumers of the removed `wgpu-api` Slint bridge types must migrate to the supported renderer-neutral API; removing those re-exports is a public API change.

## Alternatives Considered

1. **Keep the bridge as a future compatibility layer**: Rejected because it has no integration callers, duplicates widget models, and misrepresents the live architecture.
2. **Replace Slint with another UI framework**: Rejected because the existing Rust widget and GPU rendering paths already provide the required functionality.