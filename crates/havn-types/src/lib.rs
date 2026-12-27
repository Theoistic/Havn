//! Shared vocabulary for every Havn crate: identifiers, names and units.
//!
//! Rules for this crate (checked by `tools/arch-check`):
//! - plain data and pure functions only: no I/O, no async, no clocks;
//! - builds for `wasm32-unknown-unknown`, because the web UI uses it too;
//! - depends on no other Havn crate.

mod container;
mod id;
mod name;
mod resource;
pub mod routing;
pub mod storage;
mod time;
pub mod tls;

pub use container::{ContainerState, HealthState};
pub use id::{ContainerId, ImageId};
pub use name::{AppName, InvalidName, ProcessName};
pub use resource::{ByteSize, MilliCpu};
pub use time::Timestamp;
