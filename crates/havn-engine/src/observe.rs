//! What the servers report, read once a second and handed to the tick.

use std::collections::{BTreeMap, BTreeSet};

use havn_runtime_api::{
    ContainerInfo, ContainerRuntime, ListFilter, RuntimeCaps, RuntimeInfo, labels,
};
use havn_types::{ContainerId, ContainerState, HealthState, Timestamp};
use havn_ui_contract::data::cluster::Container;

use crate::config::volumes;
use crate::engine::Usage;
use crate::host::HostReport;
use crate::ops::Finished;
use crate::work::Heard;
use crate::{builds, chores, scan, tls};

/// Everything a tick learns from outside.
#[derive(Clone, Debug, Default)]
pub struct Observation {
    /// When the tick began to ask.
    pub began: Timestamp,
    /// When everything that was waited for had answered.
    pub now: Timestamp,
    /// What each server said since the last tick, by its name.
    pub servers: BTreeMap<String, Reading>,
    /// Figures handed out earlier that were written since the last tick.
    pub written: Vec<chores::Written>,
    /// What builds and looks at branches learnt since the last tick.
    pub builds: Vec<builds::News>,
    /// What scans of images learnt since the last tick.
    pub scans: Vec<scan::News>,
    /// What looking names up and asking for certificates learnt.
    pub certs: Vec<tls::News>,
}

impl Observation {
    /// What `container`, which was seen as `seen`, used when it was last
    /// sampled, if that was since the last tick. A figure that is no number
    /// is left out.
    pub fn usage_of(&self, container: &Container, seen: &Seen) -> Option<Usage> {
        let reading = self.servers.get(&container.node)?;
        let usage = reading.usage.get(&seen.runtime_id)?;
        Some(Usage {
            cores: usage.cores.filter(|cores| cores.is_finite()),
            memory: usage.memory.filter(|memory| memory.is_finite()),
        })
    }
}

/// What one server said since the last tick.
#[derive(Clone, Debug, Default)]
pub struct Reading {
    /// The number of the connection it was read over, `None` if there is none.
    pub connection: Option<u64>,
    /// What its runtime can do.
    pub caps: RuntimeCaps,
    /// Its engine and host, when the runtime last said.
    pub host: Option<RuntimeInfo>,
    pub listing: Listing,
    /// What its containers wrote since they were last listed.
    pub heard: Heard,
    /// Ops handed out earlier that had ended when its containers were
    /// listed.
    pub finished: Vec<Finished>,
    /// The containers of ops that did not work because the connection they
    /// went out on was gone. They were listed over a newer one.
    pub cut_off: Vec<String>,
    /// The latest load figures, by the runtime's container id.
    pub usage: BTreeMap<ContainerId, Usage>,
    /// What its operating system says.
    pub report: HostReport,
    /// Chores handed out earlier that have ended since the last tick.
    pub chores: Vec<chores::Done>,
}

/// What a server said of its containers.
#[derive(Clone, Debug, Default)]
pub enum Listing {
    /// Nothing yet: what it said before still counts.
    #[default]
    Awaited,
    /// It is not connected. Why, as the end of a sentence.
    Silent(String),
    /// It is connected, and its container engine does not answer. This is
    /// what that said last: what serves visitors there may do so still.
    Mute(Listed),
    Said(Listed),
}

impl Listing {
    /// Why nothing is known of what runs there, as the end of a sentence.
    pub fn silence(&self) -> Option<&str> {
        match self {
            Self::Silent(why) => Some(why),
            Self::Mute(_) => Some("the container engine does not answer"),
            Self::Awaited | Self::Said(_) => None,
        }
    }

    /// The containers that are there as far as Havn can say.
    pub fn listed_mut(&mut self) -> Option<&mut Listed> {
        match self {
            Self::Mute(listed) | Self::Said(listed) => Some(listed),
            Self::Awaited | Self::Silent(_) => None,
        }
    }
}

/// What the containers of each server that is connected looked like when it
/// last said.
#[derive(Clone, Debug, Default)]
pub struct Sightings(BTreeMap<String, Sight>);

#[derive(Clone, Debug)]
struct Sight {
    containers: BTreeMap<String, Seen>,
    /// It does not answer now, so nothing is known of what runs there.
    is_mute: bool,
}

impl Sightings {
    /// `server` said that these containers are there, by their id in the
    /// snapshot.
    pub fn take_in(&mut self, server: &str, containers: BTreeMap<String, Seen>) {
        self.keep(server, containers, false);
    }

    /// `server` does not answer, and these are the containers it had.
    pub fn mute(&mut self, server: &str, containers: BTreeMap<String, Seen>) {
        self.keep(server, containers, true);
    }

    fn keep(&mut self, server: &str, containers: BTreeMap<String, Seen>, is_mute: bool) {
        let sight = Sight {
            containers,
            is_mute,
        };
        self.0.insert(server.to_owned(), sight);
    }

    pub fn forget(&mut self, server: &str) {
        self.0.remove(server);
    }

    pub fn answers(&self, server: &str) -> bool {
        self.on(server).is_some()
    }

    /// Whether any server answers at all.
    pub fn any(&self) -> bool {
        self.0.values().any(|sight| !sight.is_mute)
    }

    /// The containers on `server`, unless it does not answer.
    pub fn on(&self, server: &str) -> Option<&BTreeMap<String, Seen>> {
        let sight = self.0.get(server).filter(|sight| !sight.is_mute)?;
        Some(&sight.containers)
    }

    pub fn on_mut(&mut self, server: &str) -> Option<&mut BTreeMap<String, Seen>> {
        let sight = self.0.get_mut(server).filter(|sight| !sight.is_mute)?;
        Some(&mut sight.containers)
    }

    /// What its server says about `container`.
    pub fn of(&self, container: &Container) -> Option<&Seen> {
        self.on(&container.node)?.get(&container.id)
    }

    /// The volumes that containers were made with.
    pub fn volumes(&self) -> BTreeSet<String> {
        let containers = self.0.values().flat_map(|sight| sight.containers.values());
        containers.flat_map(|seen| seen.volumes.clone()).collect()
    }

    /// What its server said last about `container`, which may be out of date:
    /// it is connected, and need not answer.
    pub fn last_of(&self, container: &Container) -> Option<&Seen> {
        self.0.get(&container.node)?.containers.get(&container.id)
    }
}

/// One container as the runtime sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    /// The runtime's id for it.
    pub runtime_id: ContainerId,
    pub running: bool,
    /// Made, and never started.
    pub created: bool,
    pub endpoint: Option<std::net::SocketAddr>,
    pub health: HealthState,
    /// Why it did not pass Havn's own check, if that is what it failed.
    pub unfit: Option<String>,
    /// Set once it has exited.
    pub exit_code: Option<i64>,
    /// The names of the volumes it was made with.
    pub volumes: Vec<String>,
    /// It carries this installation's id, so it can be removed when nothing
    /// knows it. An earlier Havn gave none: that one may be another's.
    pub ours: bool,
}

/// The label that ties a runtime container to its container in the
/// snapshot. Containers without it are not Havn's and are left alone.
pub const CONTAINER_LABEL: &str = "havn.container";

/// The label that says which volumes a container was made with, and where
/// each appears ([`volumes::label`]). None is as good as an empty one.
pub const VOLUMES_LABEL: &str = "havn.volumes";

/// The label that ties a one-off container (a job run, a command) to its
/// record. These are not containers of a process and are not mirrored.
pub const ONCE_LABEL: &str = havn_runtime_api::labels::ONCE;

/// The name a container gets in the runtime: prefixed, so it cannot clash
/// with containers that are not Havn's.
pub fn runtime_name(id: &str) -> String {
    format!("havn-{id}")
}

/// The containers Havn made, read in one go.
#[derive(Clone, Debug, Default)]
pub struct Listed {
    /// Containers of processes, by their id in the snapshot.
    pub containers: BTreeMap<String, Seen>,
    /// One-off containers, by their key.
    pub onces: BTreeMap<String, Seen>,
}

/// The containers Havn made, or why the runtime could not say.
pub async fn containers(runtime: &dyn ContainerRuntime) -> Result<Listed, String> {
    let filter = ListFilter {
        has_label: Some(labels::APP.to_owned()),
        include_stopped: true,
        ..ListFilter::default()
    };
    let listed = runtime
        .list(&filter)
        .await
        .map_err(|error| error.to_string())?;
    let mut found = Listed::default();
    for info in listed {
        if let Some((id, seen)) = seen(&info, CONTAINER_LABEL) {
            found.containers.insert(id, seen);
        } else if let Some((key, seen)) = seen(&info, ONCE_LABEL) {
            found.onces.insert(key, seen);
        }
    }
    Ok(found)
}

/// What the container's [`VOLUMES_LABEL`] says.
pub fn volumes_label(info: &ContainerInfo) -> &str {
    info.labels.get(VOLUMES_LABEL).map_or("", String::as_str)
}

fn seen(info: &ContainerInfo, label: &str) -> Option<(String, Seen)> {
    let id = info.labels.get(label)?.clone();
    // An app label is there too on everything Havn starts; requiring both
    // keeps a stray label on someone else's container from being enough.
    info.labels.get(labels::APP)?;
    Some((
        id,
        Seen {
            runtime_id: info.id.clone(),
            running: info.state.is_running(),
            created: info.state == ContainerState::Created,
            endpoint: info.endpoint,
            health: info.health,
            unfit: None,
            exit_code: info.exit_code,
            volumes: volumes::named_in(volumes_label(info)),
            // Another installation's is not even listed.
            ours: info.labels.contains_key(labels::INSTALLATION),
        },
    ))
}
