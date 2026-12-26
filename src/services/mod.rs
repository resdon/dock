//! Background service modules.
//!
//! - [`pipewire_capture`] — PipeWire window capture service for the dock's
//!   window list popup. Captures live video frames from all open Wayland
//!   windows via XDG Desktop Portal and provides RGBA thumbnails.
//! - [`resource_monitor`] — default off-thread process CPU/RSS/PSS/GPU/VRAM telemetry.
//! - [`cpu_profiler`] — opt-in CPU creep detection and scoped phase attribution.
//! - [`browser_tabs`] — optional Firefox/Chromium native-messaging tab snapshots and controls.
//! - [`mounted_volumes`] — background mount and filesystem-capacity snapshots.
//! - [`system_monitor`] — off-thread process and host resource snapshots for the standalone monitor.

pub mod browser_tabs;
pub mod cpu_profiler;
pub mod mounted_volumes;
pub mod pipewire_capture;
pub mod resource_monitor;
pub mod system_monitor;
