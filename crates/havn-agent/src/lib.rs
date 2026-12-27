//! The Havn agent: everything that happens on a node.
//!
//! An agent talks to the node's [`havn_runtime_api::ContainerRuntime`] and
//! to nothing engine-specific. So far it does one job: the [`Sampler`]
//! reads container stats, turns them into the cores and the memory each
//! container uses, and hands those to a [`MetricsSink`].
//!
//! It runs in the process of `havn server`, for that server and for every
//! other: the runtime of another server is the same trait over the connection
//! that `havn agent` keeps open there, so nothing is measured while that is
//! down. The sink hands the figures to the engine.

mod rate;
mod sampler;

pub use rate::{RateTracker, Sample};
pub use sampler::{MetricsSink, Sampler, SinkError};
