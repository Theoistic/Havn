//! The plug-in boundary between Havn and container engines.
//!
//! [`ContainerRuntime`] drives the containers of one host. Every backend
//! (Docker, the mock, later Podman) is a separate crate that implements it
//! and maps its engine's API to the types in this crate. Nothing engine-specific may appear in a signature here, and no
//! other Havn crate may name an engine: callers ask [`RuntimeCaps`] what a
//! node can do.
//!
//! A new backend is done when it passes the suite in `havn-conformance`.

mod build;
mod container;
mod disk;
mod error;
mod event;
mod exec;
pub mod labels;
mod logs;
mod registry;
mod runtime;
mod spec;
mod stats;

pub use build::{ArchiveStream, BuildContext, BuildEvent, BuildStream};
pub use container::{ContainerInfo, ListFilter};
pub use disk::{ContainerUsage, DiskUsage, ImageUsage, VolumeUsage};
pub use error::{BoxError, Result, RuntimeError};
pub use event::{Event, EventKind, EventStream};
pub use exec::{ExecEvent, ExecInput, ExecSession, ExecSpec, TtySize};
pub use logs::{LogLine, LogOpts, LogSource, LogStream};
pub use registry::{RuntimeConfig, RuntimeFactory, RuntimeRegistry};
pub use runtime::{ContainerRuntime, RuntimeCaps, RuntimeInfo};
pub use spec::{
    ContainerSpec, HealthCheck, ImageRef, Mount, MountSource, PortBinding, Protocol, RegistryAuth,
    Resources, RestartPolicy,
};
pub use stats::{StatsSample, StatsStream};
