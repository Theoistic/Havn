//! The server side of the UI contract.
//!
//! The web UI (`havn-ui-core`) reads a [`Snapshot`] and sends [`Command`]s;
//! `havn-ui-demo` answers them with a simulation, and this crate answers
//! them for real. [`Engine`] owns the installation's truth as a snapshot
//! plus a little private state, carries out commands on a
//! [`havn_runtime_api::ContainerRuntime`], lets time pass a second at a
//! time, writes the audit log, and keeps everything in a file so a restart
//! loses nothing.
//!
//! # How it is organised
//!
//! Exactly like `ui/demo/src`, on purpose: one module per area of the
//! product, each with `exec` (carry out that area's commands) and `tick`
//! (one second passes). The simulation is the specification: where an area
//! is real here, its validation and its refusals are the simulation's,
//! ported.
//!
//! Every area is real: the cluster and this server ([`host`], [`chores`]),
//! apps, deploys (with the rules and freeze windows of `rules.rs`, a
//! second admin's approval, the traffic step through the proxy's routing
//! table, `routes.rs`, images built from Git repositories and from what is
//! pushed to Havn, [`builds`], and images scanned before they run, [`scan`]),
//! app settings, logs and jobs, databases
//! ([`services`]), alerts, the advisor and analytics, people, tokens and
//! agent requests ([`Engine::admit`]), the audit log (appended to
//! `audit.jsonl`), and Havn's own settings: its key ([`secrets`], which
//! locks every secret any area keeps), its backups ([`backup`]) and image
//! registries, its updates ([`update`]), and object storage (whose objects an
//! [`ObjectStore`] keeps). What a person asked to see for a moment is
//! theirs alone ([`Engine::view`]), and so is a file they asked for
//! ([`Engine::download`]). What cannot be done yet (compose files, and the rest
//! `website/docs/limits.md` lists) is refused with [`Why::Refused`] in words
//! that say what to do instead, and nothing on the snapshot is made up.
//!
//! # Effects
//!
//! `exec` and `tick` are plain functions over a [`world::World`]; they never
//! wait. What they want done to containers they write down as [`ops::Op`]s.
//! The [`Engine`] carries those out on the runtime after the step, in the
//! background on a server and one after another in tests, and hands the
//! results to the next tick, together with what the runtime reports
//! ([`observe::Observation`]). Every op can be repeated safely, so a
//! result that arrives late or twice does no harm.
//!
//! Rules for this crate (checked by `tools/arch-check`): it names no
//! container engine, no HTTP framework and no UI framework.

mod access;
mod account;
mod admin;
mod advice;
mod alerts;
mod analytics;
mod apps;
mod audit_log;
pub mod backup;
pub mod builds;
mod carry;
pub mod chores;
mod cluster;
mod config;
mod container_history;
mod copies;
mod databases;
mod deploys;
mod downloads;
mod earlier;
mod engine;
mod hidden;
pub mod host;
mod identity;
mod insight;
mod invitations;
mod market;
mod metrics;
mod nodes;
pub mod notify;
pub mod observe;
pub mod ops;
mod own;
mod passkeys;
pub mod probe;
mod process_history;
mod readiness;
pub mod remote;
mod routes;
mod rules;
pub mod scan;
pub mod secrets;
mod servers;
mod services;
mod session;
mod storage;
mod store;
mod system;
pub mod tls;
pub mod update;
mod volumes;
mod work;
pub mod world;

pub use access::{Admission, Arrival, Proof, UNKNOWN_TOKEN};
pub use builds::{GitRemote, Repositories};
pub use downloads::{Contents, Offer};
pub use engine::{
    Clock, Config, Engine, EngineError, OwnAddress, ProxyPorts, Settle, SystemClock, Usage,
};
pub use host::{Host, HostLoad, HostProbe, HostReport, HostSource, Lookout};
pub use identity::secret;
pub use insight::InsightSettings;
pub use nodes::Joining;
pub use notify::Notifier;
pub use passkeys::{Begun, Enrolment, Signed};
pub use probe::RegistryProbe;
pub use remote::Remote;
pub use servers::{Access, Peer, Way};
pub use services::SERVICE_LABEL;
pub use storage::{ObjectStore, Objects, StoreRefusal};
pub use store::{Names, StoreError, replace_file, replace_file_with, sync_folder};
pub use update::{Restarted, Updater, Updates};
pub use world::{Actor, Through};

#[cfg(doc)]
use havn_ui_contract::data::{Command, Snapshot, Why};

/// Bytes in one MiB, for figures kept in whole MiB.
const MIB: u64 = 1024 * 1024;

/// Why something failed, said as a sentence.
fn said(why: &str) -> String {
    let end = if why.ends_with(['.', '?', '!']) {
        ""
    } else {
        "."
    };
    format!("{why}{end}")
}

/// Does file work on a thread where waiting for the disk holds up nobody.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(format!("the work stopped unexpectedly: {error}")))
}
