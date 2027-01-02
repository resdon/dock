# WAYDOCK — Testing and Quality Control

This directory contains Dock testing procedures, tooling, and validation status.

## Testing tools and execution status

| Layer | Description | Files |
|-------|-------------|-------|
| Testing protocol | Required agent verification guidance; it is not itself an automated test suite | `TESTING_PROTOCOL.md` |
| Static analysis | Local check script; CI runs root formatting, compilation, Clippy, tests, and release build | `../../scripts/check.sh`, `../../.github/workflows/ci.yml` |
| Profiling | Optional local CPU/RAM measurement procedures | `profiling.md` |
| GPU validation | Manual GPU/Vulkan debugging procedures; no GPU device is provided by standard CI | `gpu-validation.md` |
| PipeWire capture | Portal, stream, frame-update, and resource-soak troubleshooting; requires a real desktop session for live capture | `pipewire-capture.md`, `../architecture/pipewire.md` |
| Compositor compatibility | Four ignored placeholder tests; actual compositor behavior needs the manual matrix | `compositor-compatibility.md`, `../../tests/compatibility.rs` |
| Visual regression | Manual screenshot comparison procedures | `visual-regression.md` |
| Rendered screen positions | OCR measurement of actual on-screen text bounds and corner gaps | `screen-layout-diagnostic.md` |
| Fuzzing | Optional fuzz targets and stress procedures | `fuzzing.md` |
| Independent audit | Human/agent review checklist | `AI_AUDIT.md` |
| CI pipeline | Automated checks on pushes/PRs to `1.6.5` | `../../.github/workflows/ci.yml` |

## Testing Protocol

See [TESTING_PROTOCOL.md](TESTING_PROTOCOL.md) for the **mandatory 22-phase testing protocol** that every AI agent must follow. This includes:

- Repository inspection and static analysis
- Dependency and security checks
- Automated tests with required coverage
- Shader validation and GPU/Vulkan testing
- Wayland surface and widget integration tests
- Visual regression testing
- CPU, RAM, and VRAM profiling
- Responsiveness and frame timing
- Stress and stability tests
- Fuzzing and safety checks
- Performance regression comparison
- Git safety procedures
- Mandatory testing report template
- Three testing gates (Build correctness, Runtime correctness, Performance acceptance)

## Quick Start

```bash
# Run all static analysis checks
./scripts/check.sh

# Run with fast mode (skip slow checks)
./scripts/check.sh --fast

# Run CI-mode (fail on first error)
./scripts/check.sh --ci

# Run physics tests
cd wgpu-api && cargo test physics

# Run all workspace tests
cargo test --workspace
```

## Performance Profiling

See [profiling.md](profiling.md) and [memory-profiling.md](memory-profiling.md) for detailed instructions on:

- CPU profiling with `perf` and Tracy
- RAM/heap profiling with `heaptrack`, Valgrind Massif, DHAT, and `/proc/<pid>/smaps_rollup`
- Allocation hotspot analysis and process memory accounting (RSS/PSS/shared mappings)
- Performance test scenarios (idle, hover, animation, image load, orientation switch)
- Performance report template

## GPU Validation

See [gpu-validation.md](gpu-validation.md) for:

- wgpu error scope usage
- Vulkan validation layer setup
- RenderDoc frame capture
- MangoHud FPS monitoring
- GPU resource lifetime tests

## Visual Regression Testing

See [visual-regression.md](visual-regression.md) for:

- Reference screenshot creation
- ImageMagick comparison with tolerance
- Custom Rust comparison code
- Tolerance settings per scenario

## Fuzzing

See [fuzzing.md](fuzzing.md) for:

- cargo-fuzz setup
- Fuzz targets (config, scene, geometry, animation, texture, input)
- Stress tests (many icons, rapid pointer, popup open/close)
- Miri for memory safety checks

## AI Code Audit

See [AI_AUDIT.md](AI_AUDIT.md) for the independent code audit template covering:

- Architecture audit
- CPU and memory audit
- GPU audit
- Wayland and widget integration audit
- Rust safety audit
- Performance audit with measurement template

## CI Pipeline

The single GitHub Actions workflow (`../../.github/workflows/ci.yml`) runs on pushes
and pull requests to `1.6.5`, and contains these independent jobs:

1. **Rust Static Analysis** — root formatting, check, strict Clippy, workspace
   tests, browser extension tests, dependency baseline, and release binaries.
2. **MSRV Compatibility** — root and standalone `wgpu-api` checks with Rust 1.89.0.
3. **Dependency Security** — `cargo audit` for both independent lockfiles.
4. **wgpu-api Tests** — standalone formatting, check, strict Clippy, and tests.
5. **Build Documentation** — root and standalone `wgpu-api` rustdoc builds.

The four tests in `tests/compatibility.rs` are ignored placeholders, not live
integration tests. Standard GitHub-hosted CI does not provide a compositor or a
representative DMA-BUF GPU setup, so GPU/Wayland behavior requires the manual
procedure or a suitably provisioned self-hosted runner.

For live window-preview capture, use [pipewire-capture.md](pipewire-capture.md).
It describes how to separate portal/backend errors from Dock stream, frame
packing, and renderer failures, and what evidence to collect during a soak.

## Testing Stack Summary

| Category | Tool |
|----------|------|
| Compilation | Cargo |
| Static analysis | Clippy |
| Formatting | rustfmt |
| Dependency security | cargo-audit |
| Dependency cleanup | cargo-machete |
| Unit tests | cargo-nextest |
| CPU profiling | perf |
| RAM profiling | heaptrack |
| GPU profiling | Tracy |
| GPU debugging | RenderDoc |
| Vulkan validation | Validation Layers |
| FPS monitoring | MangoHud |
| Fuzzing | cargo-fuzz |
| Unsafe-code checks | Miri |
| Visual regression | Screenshot comparison |
| AI review | Independent coding agent |
