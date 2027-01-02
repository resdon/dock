//! Internal capture components extracted from the PipeWire service façade.
//!
//! These modules are application-internal and do not yet define the planned
//! `pipewire-api` crate boundary.

pub(crate) mod frame;
pub(crate) mod matching;
pub(crate) mod portal;
pub(crate) mod preview_policy;
pub(crate) mod session;
pub(crate) mod stream_health;
