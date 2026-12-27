//! Apps, their processes and their releases.

use havn_types::{AppName, ByteSize, Timestamp};
use serde::{Deserialize, Serialize};

use super::cluster::{Cluster, Node};
use super::deploys::scan::Scan;
use super::market::Install;
use super::{Describe, Described, Refusal, Why};
use crate::format;

mod processes;

pub use processes::{ProcessChange, ProcessRelease, WEB, command_text, process_name_problem};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct App {
    pub name: String,
    pub created: Timestamp,
    pub processes: Vec<Process>,
    /// Newest first.
    pub releases: Vec<Release>,
    /// The version that serves traffic, if any ever went live.
    pub live: Option<u32>,
    /// Stopped by a person: no containers, releases kept.
    pub stopped: bool,
    /// Answering every request with a maintenance page.
    pub maintenance: bool,
    /// A short-lived copy made for a pull request, and the app it copies.
    pub preview_of: Option<String>,
    /// Built for Windows containers, so it runs only on Windows servers.
    pub windows: bool,
}

/// What is wrong with `name` as the name of a new app beside those there
/// are, if anything.
pub fn name_problem(name: &str, taken: &[App]) -> Option<String> {
    if let Err(error) = AppName::parse(name) {
        return Some(error.to_string());
    }
    taken
        .iter()
        .any(|app| app.name == name)
        .then(|| format!("There is already an app called {name}."))
}

impl App {
    pub fn process(&self, name: &str) -> Option<&Process> {
        self.processes.iter().find(|process| process.name == name)
    }

    /// Whether its process `name` gets web requests.
    pub fn serves(&self, name: &str) -> bool {
        self.process(name).is_some_and(|process| process.web)
    }

    pub fn release(&self, version: u32) -> Option<&Release> {
        self.releases
            .iter()
            .find(|release| release.version == version)
    }

    pub fn live_release(&self) -> Option<&Release> {
        self.live.and_then(|version| self.release(version))
    }

    /// Whether containers of it are wanted now.
    pub fn runs(&self) -> bool {
        self.live.is_some() && !self.stopped
    }

    /// The version its next release gets.
    pub fn next_version(&self) -> u32 {
        let versions = self.releases.iter().map(|release| release.version);
        versions.max().unwrap_or(0) + 1
    }

    /// Refuses to build an image for it when no server of `cluster` can: an
    /// image is built on a server of the kind it runs on.
    pub fn check_builder(&self, cluster: &Cluster) -> Result<(), Refusal> {
        let can_build = |node: &Node| node.builds && node.os.is_windows() == self.windows;
        if cluster.nodes.iter().any(can_build) {
            return Ok(());
        }
        Refusal::err(
            Why::Refused,
            if self.windows {
                format!(
                    "{} is built for Windows, and no Windows server here can build images. Deploy an image built elsewhere.",
                    self.name
                )
            } else {
                "No server here can build images. Deploy an image built elsewhere.".to_owned()
            },
        )
    }

    /// What a run of one of its jobs or a one-off command may use: as much
    /// memory as its first process, within bounds.
    pub fn one_off(&self) -> Process {
        let (least, most) = (ByteSize::mib(256), ByteSize::mib(512));
        let memory = self.processes.first().map(|process| process.memory);
        Process {
            name: "run".to_owned(),
            command: String::new(),
            replicas: 1,
            min: 1,
            max: 1,
            cpu: 0.25,
            memory: memory.unwrap_or(least).min(most),
            web: false,
        }
    }

    /// What its release command may use: as much as a replica of the process
    /// that gets its web requests, since a migration usually starts the whole
    /// app. There is room for it wherever that replica finds room.
    pub fn release_one_off(&self) -> Process {
        let one_off = self.one_off();
        match self.processes.iter().find(|process| process.web) {
            Some(web) => Process {
                cpu: web.cpu,
                memory: web.memory,
                ..one_off
            },
            None => one_off,
        }
    }

    /// Its process `name`, or the refusal when it has none.
    pub fn known_process(&self, name: &str) -> Result<&Process, Refusal> {
        self.process(name).ok_or_else(|| {
            Refusal::new(
                Why::Missing,
                format!("{} has no process called {name}.", self.name),
            )
        })
    }

    /// Its process `name`, which may run `replicas` as far as the app goes:
    /// whether a server has room for them is another question.
    pub fn check_scale(&self, name: &str, replicas: u32) -> Result<&Process, Refusal> {
        if self.stopped {
            return Refusal::err(
                Why::Refused,
                format!("{} is stopped. Start it first.", self.name),
            );
        }
        let process = self.known_process(name)?;
        let (min, max) = (process.min, process.max);
        if !(min..=max).contains(&replicas) {
            return Refusal::err(
                Why::Invalid,
                format!("{name} may have {min} to {max} replicas; {replicas} is outside that."),
            );
        }
        Ok(process)
    }

    /// Refuses to go back to release `to` unless it was live once. A stopped
    /// app is started by a person, not by the way.
    pub fn check_rollback(&self, to: u32) -> Result<(), Refusal> {
        if self.stopped {
            return Refusal::err(
                Why::Refused,
                format!("{} is stopped. Start it first.", self.name),
            );
        }
        let release = self.release(to);
        match release.map(|release| release.state) {
            None => Refusal::err(Why::Missing, format!("{} has no release v{to}.", self.name)),
            Some(ReleaseState::Live) => {
                Refusal::err(Why::Conflict, format!("v{to} is already live."))
            }
            Some(ReleaseState::Failed | ReleaseState::Pending) => Refusal::err(
                Why::Refused,
                format!("v{to} never went live, so there is nothing to go back to."),
            ),
            Some(ReleaseState::Superseded) if release.is_some_and(|one| one.image_removed) => {
                Refusal::err(
                    Why::Refused,
                    format!(
                        "The image of v{to} was removed to make room on the disk, and no registry has it. Deploy that code again instead."
                    ),
                )
            }
            Some(ReleaseState::Superseded) => Ok(()),
        }
    }

    /// When it first served, which is when its figures begin.
    pub fn first_live(&self) -> Option<Timestamp> {
        self.releases
            .iter()
            .filter(|release| release.was_live())
            .map(|release| release.at)
            .min()
    }
}

/// There is no app `name`, or none any more.
pub fn no_app(name: &str) -> Refusal {
    Refusal::new(
        Why::Missing,
        format!("There is no app called {name}. It may have been deleted."),
    )
}

/// The most replicas one process may have.
pub const MOST_REPLICAS: u32 = 50;

/// The longest command an app is given to run, in characters.
const LONGEST_COMMAND: usize = 500;

/// What is wrong with `command` as something to run, if anything.
pub fn command_problem(command: &str) -> Option<&'static str> {
    (command.chars().count() > LONGEST_COMMAND)
        .then_some("That is too long for a command: 500 characters at most. Put it in a script.")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Process {
    pub name: String,
    /// What it runs instead of the image's own command, if not empty.
    pub command: String,
    /// How many replicas are wanted.
    pub replicas: u32,
    /// The fewest and the most anyone, the advisor included, may set.
    pub min: u32,
    pub max: u32,
    /// Cores each replica may use.
    pub cpu: f64,
    pub memory: ByteSize,
    /// Whether it receives web requests.
    pub web: bool,
}

impl Process {
    /// The process with new bounds and limits, or why no server of `cluster`
    /// could run it like that. Its replicas move inside the new bounds.
    pub fn resized(
        &self,
        min: u32,
        max: u32,
        cpu_millis: u32,
        memory_mib: u64,
        cluster: &Cluster,
    ) -> Result<Self, Refusal> {
        let invalid = |message: String| Refusal::err(Why::Invalid, message);
        if min < 1 {
            return invalid("At least 1 replica. To run nothing, stop the app.".to_owned());
        }
        if max < min {
            return invalid(format!(
                "The most ({max}) cannot be below the fewest ({min})."
            ));
        }
        if max > MOST_REPLICAS {
            return invalid(format!("At most {MOST_REPLICAS} replicas of one process."));
        }
        let most_cores = cluster.most_cores();
        if cpu_millis < 50 || cpu_millis > most_cores.saturating_mul(1_000) {
            return invalid(format!(
                "Between 0.05 and {most_cores} cores: no server has more."
            ));
        }
        let most_memory = cluster.most_memory();
        let memory = ByteSize::mib(memory_mib.min(u64::MAX / (1024 * 1024)));
        if memory_mib < 32 || memory > most_memory {
            return invalid(format!(
                "Between 32 MiB and {}: no server has more.",
                format::bytes(most_memory)
            ));
        }
        Ok(Self {
            replicas: self.replicas.clamp(min, max),
            min,
            max,
            cpu: f64::from(cpu_millis) / 1_000.0,
            memory,
            ..self.clone()
        })
    }

    /// Whether a replica of it gets as much of a server as one of `other`.
    pub fn same_limits(&self, other: &Self) -> bool {
        (self.cpu - other.cpu).abs() <= 1e-9 && self.memory == other.memory
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReleaseState {
    /// Its deploy has not finished.
    Pending,
    Live,
    /// Was live once; can be rolled back to.
    Superseded,
    /// Never went live: its deploy failed or was cancelled.
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Release {
    pub version: u32,
    pub image: String,
    /// Where it came from: `git 4f2c1a9`, `image`, `rollback to v13`.
    pub source: String,
    pub by: String,
    pub at: Timestamp,
    pub note: String,
    pub state: ReleaseState,
    /// What the scan of its image found, once it was scanned. The rules under
    /// Rules say whether images are.
    #[serde(default)]
    pub scan: Option<Scan>,
    /// Havn built its image and removed it to make room, so there is nothing
    /// to go back to.
    #[serde(default)]
    pub image_removed: bool,
}

impl Release {
    pub fn was_live(&self) -> bool {
        matches!(self.state, ReleaseState::Live | ReleaseState::Superseded)
    }
}

/// Where an app stands, worked out from everything known about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AppState {
    NeverDeployed,
    Running,
    Deploying,
    /// The last deploy failed; the release before it is still live.
    DeployFailed,
    WaitingForApproval,
    /// Fewer replicas answer than are wanted.
    Degraded,
    /// Nothing is known to answer: every replica is on a silent node.
    Unknown,
    Maintenance,
    Stopped,
}

impl AppState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::NeverDeployed => "Never deployed",
            Self::Running => "Running",
            Self::Deploying => "Deploying",
            Self::DeployFailed => "Deploy failed",
            Self::WaitingForApproval => "Waiting for approval",
            Self::Degraded => "Degraded",
            Self::Unknown => "Unknown",
            Self::Maintenance => "Maintenance",
            Self::Stopped => "Stopped",
        }
    }
}

/// What came of restarting an app so that it takes up something new, such
/// as the address of a database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Restart {
    Started,
    /// It follows as soon as the deploy under way has ended.
    AfterDeploy,
    /// Nothing of the app runs.
    NotRunning,
    /// Refused, and why.
    Refused(String),
}

impl Restart {
    /// The end of a sentence about the app. `with` says what is new, such
    /// as "with it".
    pub fn says(&self, with: &str) -> String {
        match self {
            Self::Started => format!("is restarting {with}."),
            Self::AfterDeploy => {
                format!("restarts {with} once the deploy under way has ended.")
            }
            Self::NotRunning => format!("starts {with} when it next runs."),
            Self::Refused(why) => format!("could not be restarted {with}: {why}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Cmd {
    Create {
        name: String,
    },
    /// Makes an app of an entry of the marketplace and deploys it.
    Install(Install),
    Scale {
        app: String,
        process: String,
        replicas: u32,
    },
    Restart {
        app: String,
        process: String,
    },
    Rollback {
        app: String,
        to: u32,
    },
    Stop {
        app: String,
    },
    Start {
        app: String,
    },
    Maintenance {
        app: String,
        on: bool,
    },
    Delete {
        app: String,
    },
}

impl Describe for Cmd {
    fn describe(&self) -> Described {
        match self {
            Cmd::Create { name, .. } => Described::new("create_app", name),
            Cmd::Install(install) => Described::new(
                "install_app",
                format!("{} as {}", install.item, install.name),
            ),
            Cmd::Scale {
                app,
                process,
                replicas,
            } => Described::new("scale_process", format!("{app} / {process} to {replicas}")),
            Cmd::Restart { app, process } => {
                Described::new("restart_process", format!("{app} / {process}"))
            }
            Cmd::Rollback { app, to } => {
                Described::new("rollback", format!("{app} to v{to}")).destructive()
            }
            Cmd::Stop { app } => Described::new("stop_app", app).destructive(),
            Cmd::Start { app } => Described::new("start_app", app),
            Cmd::Maintenance { app, on } => Described::new(
                if *on {
                    "maintenance_on"
                } else {
                    "maintenance_off"
                },
                app,
            ),
            Cmd::Delete { app } => Described::new("delete_app", app).destructive(),
        }
    }
}
