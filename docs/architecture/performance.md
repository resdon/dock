# Performance Targets and Optimization

## FPS Targets

| Component | Target | Measurement |
|-----------|--------|-------------|
| Dock rendering | 60 FPS minimum, 120+ FPS on capable hardware | Frame time ≤ 16.67 ms |
| Physics simulation | 120 Hz fixed timestep | Step time ≤ 8.33 ms |
| Video capture | Match source frame rate (typically 30-60 FPS) | Frame acquisition + upload ≤ 33 ms |
| Input response | < 16 ms from event to first frame | End-to-end latency |

### Frame Budget Breakdown (60 FPS target)

```
Total: 16.67 ms
├── Wayland event dispatch: 1-2 ms
├── Physics step: 1-2 ms
├── Scene graph traversal: 0.5-1 ms
├── GPU command encoding: 1-2 ms
├── GPU rendering: 4-8 ms (varies by complexity)
├── Video frame upload: 1-3 ms (if active)
└── Remaining frame budget: scheduling and presentation overhead
```

## Latency Budgets

### Input-to-Display Latency

Target: **< 33 ms** (two frames at 60 Hz)

```
Input event → Wayland dispatch → Interaction processing → Physics step → Render → Display
    0ms          ~1ms              ~1ms             ~8ms         ~5ms       ~1-2ms
```

### Physics Latency

- Physics runs at **fixed 120 Hz** (~8.33 ms per step).
- Input events are incorporated at simulation boundaries.
- Visual state is **interpolated** between physics steps for smooth rendering.
- Drag operations use spring-based pointer following, not direct teleportation.

## Caching Strategies

### Icon Cache

- **Problem**: Repeated icon lookups and SVG decoding are expensive.
- **Solution**: Cache resolved icon paths and decoded images.
- **Implementation**: Persistent icon storage and indexing live under `src/cache/`.
- **Eviction**: Clean up when icons are removed; consider LRU for bounded growth.
- Steam game icons are resolved for the specific window: the associated process
  tree is checked first, followed by an exact app-ID/title match against installed
  Steam manifests. The loader looks up `steam_icon_<appid>` and caches the result
  under that window's app key; it does not guess from unrelated running games.

### Image Decode Cache

- **Problem**: Raster decoding and SVG parsing/rasterization are CPU-intensive.
- **Solution**: Reuse the existing versioned icon/SVG cache paths; profile before
  adding another in-memory decoded-image cache.
- **Size**: Keep persistent and in-memory caches bounded and versioned.

### Font Cache

- **Problem**: Font discovery and glyph outline extraction is slow.
- **Solution**: `fontdb::Database` caches font metadata; `swash` caches glyph outlines.
- **Lifetime**: Fonts loaded once per session.

### GPU Resource Cache

- **Problem**: Pipeline and shader compilation is expensive.
- **Solution**: wgpu caches pipelines automatically; ensure consistent pipeline descriptors.
- **Strategy**: Pre-create pipelines at initialization, not per-frame.

### Standalone Widget Startup

- Standalone widgets initialize their wgpu renderer on a temporary startup
  worker while the main thread connects to Wayland, reads widget configuration,
  and starts the widget's initial monitor.
- The completed renderer is transferred to the main thread before the widget
  is constructed; Wayland dispatch and all subsequent rendering stay on that
  thread. The worker exists only during startup and does not add steady-state
  CPU or memory work.

### Dock App-State Cache

- The ordered dock app list and running-window grouping are invalidated only when pinned or window state changes.
- Cache lookups refresh only the requested value when its slot is empty; temporarily taking the other cache must not trigger a recomputation.
- The main loop reads the cached dock item count without cloning app IDs.

### Desktop Grid Selection

- The full-output Desktop grid skips rendering when its visual revision is unchanged.
- During marquee movement, rectangle fills use clipped scanlines and directly write
  premultiplied color over transparent pixels, avoiding per-channel alpha math for
  the mostly transparent desktop background. Filename glyph buffers are reused
  across cells within a frame to avoid per-file temporary allocations.

## Optimization Techniques

### 1. Batch GPU Commands

- Group draw calls by pipeline state to minimize state changes.
- Use render bundles for repeated scene elements.
- Minimize texture bindings by atlas-ing small textures.

### 2. Physics Optimization

- Use spatial indexing (quadtree) for collision detection.
- Limit physics bodies to interactive elements only.
- Use fixed timestep to avoid variable simulation costs.

### 3. Image Resize Optimization

- Use `image::imageops::FilterType::Lanczos3` for the current icon scaling path.
- Pre-compute resize parameters to avoid per-frame allocation.
- Cache resized images when multiple sizes are needed.

### 4. DMA-BUF Zero-Copy

- Use DMA-BUF sharing for Wayland surface presentation.
- Avoid CPU copies between wgpu textures and Wayland buffers.
- Negotiate format and modifier at surface creation.

### 5. Allocation Reduction

- Keep the default allocator unless profiling demonstrates a measurable benefit from changing it.
- Pre-allocate vectors and arenas for per-frame data.
- Benchmark synchronization changes before adding a new concurrency dependency.

## Benchmarking with Criterion

The project now includes `criterion` for benchmarking:

```rust
// In wgpu-api/benches/
use criterion::{criterion_group, criterion_main, Criterion};

fn bench_physics_step(c: &mut Criterion) {
    c.bench_function("physics_120hz_step", |b| {
        b.iter(|| {
            // Set up physics world and step
            let mut world = PhysicsWorld::new();
            // Add bodies...
            world.step(1.0 / 120.0);
        });
    });
}

criterion_group!(benches, bench_physics_step);
criterion_main!(benches);
```

Run with: `cargo bench`

### What to Benchmark

| Operation | Why |
|-----------|-----|
| Physics step | Ensure 120 Hz target is met |
| Icon resolution | Cache effectiveness |
| SVG decoding | Decode time and cache hit rate |
| Image resize | Quality and CPU cost across source/target sizes |
| Text layout | Shaping and rasterization time |
| Scene traversal | Graph depth and node count impact |

## Profiling with Tracing

The project now includes `tracing` for structured logging and performance tracing:

```rust
use tracing::{info, warn, error, trace, instrument, Span};
use tracing_subscriber::{layer::SubscriberExt, EnvFilter};

// Initialize once at startup
tracing_subscriber::registry()
    .with(EnvFilter::from_default_env())
    .with(tracing_subscriber::fmt::layer())
    .init();

// Instrument functions
#[instrument(skip(self))]
pub fn render_frame(&mut self) {
    trace!("Rendering frame");
    // ...
}

// Time specific blocks
let _span = tracing::info_span!("physics_step").entered();
world.step(dt);
```

Set `RUST_LOG=dock=trace,wgpu_api=debug` for detailed logging.

## Optional Process Resource Telemetry

Dock and each GPU-backed standalone widget can start a low-frequency resource
sampler after renderer initialization. It is disabled by default; set
`DOCK_RESOURCE_PROFILE=1` to enable it. When enabled, it writes one
`[RESOURCE]` line to stderr after a one-second warm-up and every 10 seconds
thereafter; sampling runs on a dedicated worker and never blocks Wayland
dispatch or rendering. `DOCK_RESOURCE_INTERVAL_SECS` adjusts the interval
(clamped to 2–60 seconds).

`cpu` is process CPU utilization and can exceed 100% when multiple threads run
in parallel. `ram_rss` is resident physical memory; `ram_pss` is proportional
resident memory from `/proc/self/smaps_rollup` and is a shared-page accounting
measure, not an exact prediction of memory reclaimed on process exit. NVIDIA
per-process GPU utilization and framebuffer memory come from `nvidia-smi pmon`;
other Linux DRM drivers may expose process VRAM through `/proc/self/fdinfo`.
Unsupported or unreported GPU values are printed as `N/A`; the sampler never
substitutes device-wide memory for process memory. Driver counters may omit
some allocations, so use `nvtop`/vendor tools to compare total device usage and
Heaptrack or DHAT to investigate CPU heap allocations.

## CPU Creep Monitor and Scoped Attribution

Build and run with `cargo run --features cpu-profiler` to enable the optional
10-second CPU profiler. It samples process CPU-time deltas against monotonic
wall time, establishes a median baseline from the first six windows, and emits
one warning after the median CPU level stays at least 35% (and at least one
percentage point) above baseline for three windows. A single high-CPU interval
does not trigger an alert. The warning includes the baseline, recent CPU level,
short-term slope, and the scoped phases whose CPU share rose from baseline.

`[CPU-PROFILE]` lines report process CPU, exclusive CPU time for instrumented
phases, unscoped CPU, and event counts for DMA-BUF proxy creation and dock-cache
rebuilds. Current scopes cover Wayland dispatch, domain/background updates,
interaction/animation, application drawing, main-dock drawing, GPU texture
render submission, DMA-BUF proxy creation, dock-cache refresh, and the event-loop
poll. The `pipewire=[...]` field always reports acquisition, pixel packing/copy,
RGBA conversion, frame publication, and frame delivery separately; conversion
time only increases on conversion/cache-miss paths. Nested phase times are
exclusive to avoid double-counting parents, including PipeWire conversion nested
inside a frame getter.

The monitor does not automatically attribute arbitrary functions. Process CPU
includes worker threads, while the initial scoped phases are mostly on the main
thread; therefore `unscoped` includes worker CPU and code without a scope. Add a
`cpu_profiler::scope(Phase::...)` around additional regions to extend attribution.
If an alert shows rising unscoped CPU or no rising scoped phase, use a sampling
profiler such as `perf record -g` or the existing Tracy feature to locate
uninstrumented functions. Compare runs with similar workloads.

## Performance Invariants

1. **Frame rendering** must not exceed the frame budget (16.67 ms for 60 FPS).
2. **Physics step** must complete within 8.33 ms (120 Hz target).
3. **Input latency** must be < 33 ms end-to-end.
4. **Cache growth** must be bounded to prevent OOM.
5. **GPU resource creation** must not happen on the critical rendering path.
6. **PipeWire buffer release** must be prompt to avoid stream stalls.

## Reference

- **Memory management**: `docs/architecture/memory.md`
- **Threading**: `docs/architecture/threading.md`
- **Testing**: `docs/architecture/testing.md`
- **GPU rendering**: `docs/reference/gpu-rendering.md`
