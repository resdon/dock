# Async & Concurrency Reference

This reference covers Dock's async runtime, future combinators, synchronization,
and cross-thread communication patterns. `once_cell` and `lazy_static` notes are
historical; they are not direct dependencies in the current manifests.

---

## 1. tokio

**Version:** `1.54` (explicit runtime, sync, timer, and macro features; defaults disabled)

### Official Documentation

| Resource | URL |
|----------|-----|
| API Documentation | https://docs.rs/tokio |
| Guide | https://tokio.rs/tokio/tutorial |
| GitHub Repository | https://github.com/tokio-rs/tokio |

### Architecture in Dock

tokio provides the async runtime for Dock's D-Bus communication and widget
services. The direct dependency disables default features and enables the
runtime, synchronization, timer, and macro features used by the application;
`zbus` enables additional runtime/network features transitively. Inspect the
resolved set with `cargo tree -e features -i tokio --locked`.

#### Key Concepts

- **Runtime**: The async executor. Dock uses a multi-threaded runtime.
- **Task**: An async unit of work, scheduled by the runtime.
- **Channel**: Async message passing between tasks (`mpsc`, `oneshot`).
- **Sync**: Synchronization primitives (`Mutex`, `RwLock`, `Semaphore`).
- **Timer**: Async timers and timeouts.

#### Usage in Dock

tokio is used for:
- D-Bus client and server communication via `zbus`
- Runtime, timers, and async channels in widget services
- Background tasks coordinated with the Wayland/application threads

#### Integration Notes

- The tokio runtime runs on a separate thread from the main Wayland event loop.
- Use `tokio::task::spawn_blocking()` for CPU-bound work to avoid blocking the async runtime.
- Channels are used to communicate between async tasks and the main thread.
- PipeWire stream callbacks run on dedicated per-stream PipeWire worker threads,
  not through `spawn_blocking()`. They must return borrowed buffers promptly,
  copy only the selected frame or due preview snapshot, and avoid portal D-Bus,
  Wayland, or GPU work. Portal requests and capture monitoring are async Tokio
  tasks; see [`../architecture/pipewire.md`](../architecture/pipewire.md).

---

## 2. futures-util

**Version:** `0.3`

### Official Documentation

| Resource | URL |
|----------|-----|
| API Documentation | https://docs.rs/futures-util |
| GitHub Repository | https://github.com/rust-lang/futures-rs |

### Architecture in Dock

futures-util provides combinators and utilities for working with async futures. Dock uses it for:
- Chaining async operations
- Stream processing and transformation
- Future polling and execution

#### Integration Notes

- futures-util is part of the `futures` ecosystem, which tokio is built on.
- Use for composing async operations without blocking.

---

## 3. parking_lot

**Version:** `0.12`

### Official Documentation

| Resource | URL |
|----------|-----|
| API Documentation | https://docs.rs/parking_lot |
| GitHub Repository | https://github.com/Amanieu/parking_lot |

### Architecture in Dock

parking_lot provides improved synchronization primitives. Dock uses it for:
- Short-lived/nonblocking locks for shared capture frame state; a contended
  PipeWire callback skips a frame rather than waiting on the UI thread.
- RwLock for read-heavy shared state.
- Condvar for thread coordination.

#### Key Concepts

| Primitive | Purpose |
|-----------|---------|
| `Mutex` | Mutual exclusion with timeout support |
| `RwLock` | Read-write lock for shared state |
| `Condvar` | Condition variable for thread signaling |
| `Semaphore` | Limit concurrent access |

#### Integration Notes

- parking_lot's `Mutex` is faster than `std::sync::Mutex`.
- Use `try_lock()` or bounded `try_lock_for()` on latency-sensitive paths, as
  appropriate to the call site; the capture callback specifically uses
  nonblocking lock attempts.

---

## 4. Concurrent collections are not a current dependency

`dashmap` and `crossbeam` are not direct dependencies and are not used by
current application source. Dock uses explicit ownership, standard-library
channels, Tokio channels, and `parking_lot` where those primitives fit. Do not
add a concurrent map solely to match historical cache documentation.

---

## 5. Lazy initialization

`once_cell` and `lazy_static` are not direct dependencies in the current
manifests. For new process-local lazy initialization, prefer the standard
library's `OnceLock` or `LazyLock` when their semantics fit and the value's
ownership is genuinely process-wide. PipeWire portal sessions, stream workers,
and frame payloads are service/stream-owned; they should not be hidden in a
global singleton.

---

## 6. Rust Async and Concurrency References

These are essential references for understanding Rust's async model, concurrency primitives, and unsafe code patterns.

### The Rust Async Book

| Resource | URL |
|----------|-----|
| The Rust Async Book | https://rust-lang.github.io/async-book |
| GitHub Repository | https://github.com/rust-lang/async-book |

**Relevance to Dock:** Comprehensive guide to Rust async/await, covering futures, executors, streams, and async I/O. Essential for understanding how tokio, futures-util, and async D-Bus/PipeWire operations work together.

### The Rustonomicon

| Resource | URL |
|----------|-----|
| The Rustonomicon | https://doc.rust-lang.org/nomicon |
| Raw Pointers | https://doc.rust-lang.org/nomicon/raw-pointers.html |
| Undefined Behavior | https://doc.rust-lang.org/nomicon/undefined-behavior.html |
| FFI Omnibus | https://doc.rust-lang.org/nomicon/ffi.html |

**Relevance to Dock:** Reference for unsafe Rust code patterns. Dock uses unsafe code for:
- FFI with PipeWire, Wayland, and libc
- GPU buffer management with bytemuck
- Memory-mapped file I/O with memmap2
- Direct memory access in video frame handling

### Rust Concurrency Documentation

| Resource | URL |
|----------|-----|
| Rust Concurrency (The Book Ch. 16) | https://doc.rust-lang.org/book/ch16-00-concurrency.html |
| std::sync Module | https://doc.rust-lang.org/std/sync |
| std::thread Module | https://doc.rust-lang.org/std/thread |
| Fearless Concurrency Guide | https://doc.rust-lang.org/book/ch16-00-concurrency.html |

**Relevance to Dock:** Dock uses multiple threads for:
- Main thread: Wayland event loop and rendering
- Async runtime: D-Bus, PipeWire, file I/O
- Background services: system monitoring, icon loading
- Understanding Rust's ownership model for thread safety is essential for correct synchronization.

---

## Dependency Compatibility

| Library | Version | Notes |
|---------|---------|-------|
| tokio | `1.54` | Async runtime (full features) |
| futures-util | `0.3` | Future combinators |
| parking_lot | `0.12` | Sync primitives |
| once_cell | `1.21` | Lazy static init (replaces lazy_static) |

## Common Issues

| Issue | Cause | Solution |
|-------|-------|----------|
| Deadlock | Lock held across await point | Use `tokio::sync::Mutex` for async code |
| PipeWire freeze | Blocking call on async thread | Use `spawn_blocking()` |
| Cache miss | Stale key or invalidation path | Check cache ownership and key normalization |
| Static init race | Multiple threads initializing | Use once_cell for thread-safe init |

## Testing

- **Async changes**: Run with `tokio` runtime, check for deadlocks
- **Concurrency changes**: Stress test with multiple threads
- **Cache changes**: Verify concurrent read/write behavior
