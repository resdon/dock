//! Background service modules.
//!
//! - [`pipewire_capture`] — PipeWire window capture service for the dock's
//!   window list popup. Captures live video frames from all open Wayland
//!   windows via XDG Desktop Portal and provides RGBA thumbnails.
//! - [`resource_monitor`] — default off-thread process CPU/RSS/PSS/GPU/VRAM telemetry.
//! - [`cpu_profiler`] — opt-in CPU creep detection and scoped phase attribution.
//! - [`browser_tabs`] — optional Firefox/Chromium native-messaging tab snapshots and controls.
//! - [`mounted_volumes`] — background mount and filesystem-capacity snapshots.
//! - [`connected_devices`] — low-frequency USB device snapshots from Linux sysfs.
//! - [`notifications`] — independent desktop notification service and bounded history.
//! - [`system_monitor`] — off-thread process and host resource snapshots for the standalone monitor.

pub mod browser_tabs;
pub(crate) mod capture;
pub mod connected_devices;
pub mod cpu_profiler;
pub mod lifecycle;
pub mod mounted_volumes;
pub mod notifications;
pub mod pipewire_capture;
pub mod resource_monitor;
pub mod system_monitor;
