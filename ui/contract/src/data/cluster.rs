//! Servers and the containers on them.

use std::collections::VecDeque;

use havn_types::{ByteSize, Timestamp};
use serde::{Deserialize, Serialize};

use super::{Refusal, Why, databases};
use crate::clock;

/// How long a server may be silent before what waits for it gives up. An
/// agent whose connection broke is back sooner, and so is a container engine
/// that is started again.
pub const OUT_OF_SIGHT_SECS: i64 = 60;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Cluster {
    pub name: String,
    pub nodes: Vec<Node>,
    pub containers: Vec<Container>,
    /// Replicas that are wanted but have nowhere to run.
    pub unplaced: Vec<Unplaced>,
}

impl Cluster {
    /// The server `name`, or the refusal when there is none.
    pub fn known_node(&self, name: &str) -> Result<&Node, Refusal> {
        let mut nodes = self.nodes.iter();
        nodes.find(|node| node.name == name).ok_or_else(|| {
            Refusal::new(
                Why::Missing,
                format!("There is no server called {name}. It may have been removed."),
            )
        })
    }

    pub fn on_node<'a>(&'a self, node: &'a str) -> impl Iterator<Item = &'a Container> {
        self.containers
            .iter()
            .filter(move |container| container.node == node)
    }

    pub fn of_app<'a>(&'a self, app: &'a str) -> impl Iterator<Item = &'a Container> {
        self.containers
            .iter()
            .filter(move |container| container.app == app)
    }

    pub fn of_process<'a>(
        &'a self,
        app: &'a str,
        process: &'a str,
    ) -> impl Iterator<Item = &'a Container> {
        self.of_app(app)
            .filter(move |container| container.process == process)
    }

    /// Bytes of memory on `node` not promised to anything. Every container
    /// on it counts: one that exited is started again, and one that is
    /// stopping has its memory until it is gone. So does every database,
    /// with all it was promised: what it holds of that is not in
    /// [`Node::host_memory`].
    pub fn free_memory(&self, node: &Node, databases: &databases::Data) -> u64 {
        let promised: u64 = self
            .on_node(&node.name)
            .map(|container| container.memory_limit.bytes())
            .sum();
        node.memory
            .bytes()
            .saturating_sub(node.host_memory.bytes())
            .saturating_sub(databases.promised_on(&node.name))
            .saturating_sub(promised)
    }

    /// The most cores any server has, and so any replica can use.
    pub fn most_cores(&self) -> u32 {
        let cores = self.nodes.iter().map(|node| node.cores);
        cores.max().unwrap_or(64)
    }

    /// The most memory any server has.
    pub fn most_memory(&self) -> ByteSize {
        let memory = self.nodes.iter().map(|node| node.memory);
        memory.max().unwrap_or(ByteSize::gib(64))
    }

    /// The apps that run on `node` and nowhere else, by name.
    pub fn only_on<'a>(&'a self, node: &'a str) -> Vec<&'a str> {
        let mut apps: Vec<&str> = self
            .on_node(node)
            .map(|container| container.app.as_str())
            .filter(|app| self.of_app(app).all(|other| other.node == node))
            .collect();
        apps.sort_unstable();
        apps.dedup();
        apps
    }
}

/// The last minute or so of a measurement, oldest first.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct History(pub VecDeque<f64>);

impl History {
    pub const LENGTH: usize = 60;

    pub fn push(&mut self, value: f64) {
        if self.0.len() == Self::LENGTH {
            self.0.pop_front();
        }
        self.0.push_back(value);
    }

    pub fn last(&self) -> Option<f64> {
        self.0.back().copied()
    }

    pub fn values(&self) -> Vec<f64> {
        self.0.iter().copied().collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Os {
    Linux { distro: String, kernel: String },
    Windows { version: String, build: String },
}

impl Os {
    pub fn is_windows(&self) -> bool {
        matches!(self, Os::Windows { .. })
    }

    pub fn family(&self) -> &'static str {
        if self.is_windows() {
            "Windows"
        } else {
            "Linux"
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeState {
    Ready,
    /// Keeps what it runs, takes nothing new.
    Cordoned,
    /// Its containers are being moved away.
    Draining,
    Rebooting {
        since: Timestamp,
    },
    /// Its agent stopped answering. What its containers do is not known.
    NotReporting {
        since: Timestamp,
    },
}

impl NodeState {
    /// Whether new containers may be placed here.
    pub fn takes_work(self) -> bool {
        self == NodeState::Ready
    }

    /// Whether the node's figures are current.
    pub fn is_reporting(self) -> bool {
        self.silent_since().is_none()
    }

    /// The state in words that need no colour beside them.
    pub fn describe(self) -> String {
        match self {
            NodeState::Ready => "ready".to_owned(),
            NodeState::Cordoned => "keeps what it runs, takes nothing new".to_owned(),
            NodeState::Draining => "its containers are being moved away".to_owned(),
            NodeState::Rebooting { since } => format!("restarting since {}", clock::iso(since)),
            NodeState::NotReporting { since } => {
                format!("not reporting since {}", clock::iso(since))
            }
        }
    }

    /// Since when nothing has been heard from it, if so.
    pub fn silent_since(self) -> Option<Timestamp> {
        match self {
            NodeState::NotReporting { since } | NodeState::Rebooting { since } => Some(since),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Node {
    pub name: String,
    pub os: Os,
    /// The server Havn itself runs on.
    pub control_plane: bool,
    pub agent_version: String,
    pub state: NodeState,
    pub cores: u32,
    pub memory: ByteSize,
    pub disk: ByteSize,
    pub disk_used: ByteSize,
    /// Cores in use, containers and host together.
    pub cpu: History,
    /// Memory in use by the host itself, outside containers.
    pub host_memory: ByteSize,
    pub labels: Vec<String>,
    /// Whether images can be built here.
    pub builds: bool,
}

impl Node {
    /// The space left on its disk. `None` while no one has reported the
    /// disk: an unknown amount is not the same as none.
    pub fn free_disk(&self) -> Option<ByteSize> {
        let free = self.disk.bytes().saturating_sub(self.disk_used.bytes());
        (self.disk.bytes() > 0).then_some(ByteSize(free))
    }

    /// How full its disk is. `None` while no one has reported the disk.
    pub fn percent_full(&self) -> Option<u32> {
        let share = self.disk_used.bytes() as f64 / self.disk.bytes() as f64;
        (self.disk.bytes() > 0).then_some((share * 100.0).min(100.0) as u32)
    }

    /// In how many days the disk is full if it goes on filling by
    /// `per_day`. `None` while it does not fill.
    pub fn days_until_full(&self, per_day: ByteSize) -> Option<f64> {
        let free = self.disk.bytes().saturating_sub(self.disk_used.bytes());
        (per_day.bytes() > 0).then(|| free as f64 / per_day.bytes() as f64)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContainerState {
    Starting,
    Running,
    /// Finishing its requests before it stops.
    Stopping,
    Exited,
    /// Its node is not reporting. Never shown as "down".
    Unknown,
}

impl ContainerState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Exited => "exited",
            Self::Unknown => "unknown",
        }
    }

    /// Counts towards the replicas a process wants.
    pub const fn is_wanted(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Unknown)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Container {
    /// `booking-api-web-r14-0`: app, process, release, replica.
    pub id: String,
    pub app: String,
    pub process: String,
    /// What it runs instead of the image's own command, if not empty. Its
    /// process may have another one by now.
    #[serde(default)]
    pub command: String,
    pub release: u32,
    pub node: String,
    pub state: ContainerState,
    /// When it entered its current state.
    pub since: Timestamp,
    /// The names of the volumes it was made with. Its process may have
    /// others by now.
    #[serde(default)]
    pub volumes: Vec<String>,
    /// When it was made. A restart does not move it.
    pub started: Timestamp,
    /// How often it was started again after it stopped by itself, and when
    /// last.
    pub restarts: u32,
    #[serde(default)]
    pub restarted: Option<Timestamp>,
    /// The exit code of the last restart, if it restarted.
    pub last_exit: Option<i32>,
    /// Cores in use.
    pub cpu: History,
    pub cpu_limit: f64,
    /// Bytes in use.
    pub memory: History,
    pub memory_limit: ByteSize,
}

impl Container {
    pub fn cpu_ratio(&self) -> Option<f64> {
        let used = self.cpu.last()?;
        (self.cpu_limit > 0.0).then_some(used / self.cpu_limit)
    }

    pub fn memory_ratio(&self) -> Option<f64> {
        let used = self.memory.last()?;
        let limit = self.memory_limit.bytes() as f64;
        (limit > 0.0).then_some(used / limit)
    }
}

/// A replica that should exist and does not, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unplaced {
    pub app: String,
    pub process: String,
    /// One line per node: why it cannot take the replica.
    pub reasons: Vec<(String, String)>,
}

/// The reasons no server could take a replica, as a person reads them:
/// `one is not reporting; two has 1 GiB free, 1 GiB short`. There are none
/// while no server is known, which is so until the first one has reported.
pub fn reasons_text(reasons: &[(String, String)]) -> String {
    if reasons.is_empty() {
        return "no server has reported to Havn yet".to_owned();
    }
    let said: Vec<String> = reasons
        .iter()
        .map(|(node, why)| format!("{node} {why}"))
        .collect();
    said.join("; ")
}
