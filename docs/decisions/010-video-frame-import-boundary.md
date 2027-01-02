# ADR-010: Unified Video Frame Import Boundary

**Status**: Accepted for the staged PipeWire/Vulkan pipeline; implementation is incremental
**Date**: 2027-01-02
**Context**: Normalize PipeWire frames while preserving renderer ownership and safe fallbacks

## Problem

The application capture service currently validates and copies packed RGB data
from borrowed PipeWire buffers, while `wgpu-api/src/video.rs` has separate
legacy frame and DMA-BUF placeholder types. A future importer needs a stable
boundary for packed and multi-plane frames without exposing PipeWire or GPU
backend types to application consumers. DMA-BUF import additionally requires
format/modifier negotiation, synchronization, and retaining the producer buffer
until GPU reads are complete.

## Decision

Introduce a normalized, transport-independent frame contract between capture
and renderer-owned import/upload paths. The contract is defined in
[`docs/contracts/video-frame.md`](../contracts/video-frame.md).

1. Capture adapters own PipeWire objects and never pass a `pw_buffer`, raw SPA
   pointer, or borrowed mapped slice across the capture boundary.
2. A `UnifiedVideoFrame` composes `UnifiedFrameDescriptor` with stable source
   identity/kind, sequence, and a timestamp with clock domain. The descriptor
   carries dimensions, pixel format, validated plane layouts, crop/orientation,
   generation, and available color metadata.
3. `UnifiedFrameMemory` contains owned CPU bytes or owned DMA-BUF descriptors. A
   `BufferToken` routes producer-buffer release back to its capture owner; a
   `GpuCompletion` reports completion without exposing wgpu/Vulkan types.
4. The renderer remains the sole owner of GPU resources. Import, conversion,
   texture reuse, and retirement happen through renderer/backend-owned APIs.
5. DMA-BUF is an optional path, not a startup requirement. A supported CPU/SHM
   copy-and-upload path remains mandatory. Unsupported format, modifier, or
   synchronization falls back to negotiated SHM where possible, otherwise the
   individual stream fails recoverably with diagnostics.
6. DMA-BUF producer buffers remain leased until GPU completion is observed and
   are released by the PipeWire-owning context. FD duplication alone is not a
   safe buffer-release condition. In-flight frames and completion/release
   queues must be bounded, and the render thread must not block waiting for
   completion.

This decision establishes the target boundary only. It does not enable
PipeWire-to-wgpu DMA-BUF import, alter current format negotiation, or change the
existing CPU-copy runtime path. Implementation and verification are tracked in
[`pipewire-vulkan-wgpu-milestones.md`](../architecture/pipewire-vulkan-wgpu-milestones.md).

## Consequences

**Positive**:
- PipeWire lifetime rules remain isolated from application and renderer code.
- SHM capture continues to work on systems without compatible external-memory
  capabilities.
- Format, plane, color, and synchronization metadata have one explicit contract
  before import/conversion code is introduced.
- GPU completion can be routed asynchronously without blocking Wayland.

**Negative**:
- Normalization and adapters add an API migration step before existing capture
  code can use the new contract.
- DMA-BUF import cannot safely be enabled until capability negotiation,
  synchronization, completion-based release, and fallback tests exist.
- Multi-plane YUV support requires explicit color handling and renderer-owned
  conversion pipelines.

## Alternatives Considered

- **Pass PipeWire/SPA buffers to the renderer**: Rejected because it exposes
  borrowed lifetimes and backend-specific types across subsystem boundaries.
- **Treat duplicated DMA-BUF FDs as independent frame ownership**: Rejected
  because producer reuse and GPU synchronization still govern pixel validity.
- **Make DMA-BUF mandatory**: Rejected because systems may lack a compatible
  modifier, external-memory support, or synchronization path; SHM is the required
  fallback.
- **Keep format-specific parsing in each consumer**: Rejected because it
  duplicates validation and risks inconsistent plane/crop/color interpretation.

## Verification gates

The M0 contract is documentation-only. M1 must compile opaque descriptor,
memory, and lease scaffolding and test metadata/lease transitions. DMA-BUF
import must not be marked complete until producer/consumer capability checks,
GPU-completion release ordering, bounded in-flight accounting, and SHM fallback
are tested. Real compositor/GPU validation is required for end-to-end import.