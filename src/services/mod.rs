//! Background service modules.
//!
//! - [`pipewire_capture`] — PipeWire window capture service for the dock's
//!   window list popup. Captures live video frames from all open Wayland
//!   windows via XDG Desktop Portal and provides RGBA thumbnails.
//! - [`resource_monitor`] — CPU and memory usage monitoring.
//! - [`cpu_profiler`] — opt-in CPU creep detection and scoped phase attribution.

pub mod pipewire_capture;
pub mod cpu_profiler;
pub mod resource_monitor;
