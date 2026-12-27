//! What the UI knows about the installation, and what it can ask for.
//!
//! This is the whole contract between the UI and whatever is behind it:
//! a [`Snapshot`] comes in, [`Command`]s go out, [`Event`]s come back.
//! Two things implement [`Backend`]: the simulated cluster in `ui/demo`,
//! and `ui/http`, which carries the same values as JSON to the server's
//! engine (`crates/havn-engine`). No screen knows which one it talks to.
//!
//! Each area has a file here with its data and its commands, and with the
//! rules both of them go by: what is refused and why, what is raised and
//! when. A rule reads these types and nothing else.

pub mod admin;
pub mod advice;
pub mod alerts;
pub mod analytics;
pub mod apps;
pub mod audit;
pub mod cluster;
pub mod config;
pub mod databases;
pub mod deploys;
pub mod market;
pub mod nodes;
mod place;
pub use place::{FIRST_CHOICE, made_like};
pub mod session;
pub mod storage;
pub mod system;
pub mod target;
pub mod volumes;
pub mod work;

use std::sync::Arc;

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

/// What stands behind the UI, what it can do, and how keeping its state on
/// disk goes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Capabilities {
    pub server: bool,
    pub http_probes: bool,
    pub proxy: bool,
    pub save_failed: bool,
    pub audit_pending: bool,
    pub audit_backlog: usize,
    pub last_saved: Option<Timestamp>,
    pub persistent: bool,
    /// Positive-weight targets in the published proxy table, by visible app.
    pub proxy_targets: std::collections::BTreeMap<String, usize>,
    /// Where code is pushed to: the address under which every app has its
    /// repository. `None`: this server takes no pushes, for it has no git.
    pub pushes: Option<String>,
    /// Whether code can be fetched from repositories elsewhere, which takes
    /// git too.
    pub fetches: bool,
}

impl Capabilities {
    /// The address of `app`'s repository, for `git push`. Havn does not
    /// look at the user name in it. It is there for Git, which keeps one
    /// password for each user of a server: without it the token of one app
    /// would be sent for every other.
    pub fn push_address(&self, app: &str) -> Option<String> {
        let pushes = self.pushes.as_ref()?;
        let (scheme, place) = pushes.split_once("://").unwrap_or(("http", pushes));
        Some(format!("{scheme}://{app}@{place}/{app}.git"))
    }
}

/// Everything the server last told the UI.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(default)]
    pub capabilities: Capabilities,
    /// The server's clock when this was taken. Screens measure "ago" from
    /// here, so a stale snapshot shows stale times rather than wrong ones.
    pub now: Timestamp,
    pub session: session::Session,
    pub cluster: cluster::Cluster,
    pub apps: Vec<apps::App>,
    pub deploys: Vec<deploys::Deploy>,
    pub audit: Vec<audit::Entry>,
    pub config: config::Data,
    pub work: work::Data,
    pub nodes: nodes::Data,
    pub advice: advice::Data,
    pub alerts: alerts::Data,
    pub analytics: analytics::Data,
    pub databases: databases::Data,
    #[serde(default)]
    pub volumes: volumes::Data,
    pub storage: storage::Data,
    pub admin: admin::Data,
    pub system: system::Data,
}

impl Snapshot {
    /// An installation with nothing in it, at `now`.
    pub fn empty(now: Timestamp) -> Self {
        Self {
            capabilities: Capabilities::default(),
            now,
            session: session::Session::default(),
            cluster: cluster::Cluster::default(),
            apps: Vec::new(),
            deploys: Vec::new(),
            audit: Vec::new(),
            config: Default::default(),
            work: Default::default(),
            nodes: Default::default(),
            advice: Default::default(),
            alerts: Default::default(),
            analytics: Default::default(),
            databases: Default::default(),
            volumes: Default::default(),
            storage: Default::default(),
            admin: Default::default(),
            system: Default::default(),
        }
    }

    pub fn app(&self, name: &str) -> Option<&apps::App> {
        self.apps.iter().find(|app| app.name == name)
    }

    /// Refuses `name` for a new app: it is none, or an app has it.
    pub fn check_new_app(&self, name: &str) -> Result<(), Refusal> {
        let Some(problem) = apps::name_problem(name, &self.apps) else {
            return Ok(());
        };
        let taken = self.app(name).is_some();
        Refusal::err(if taken { Why::Conflict } else { Why::Invalid }, problem)
    }

    /// The app `name`, or the refusal when there is none.
    pub fn known_app(&self, name: &str) -> Result<&apps::App, Refusal> {
        self.app(name).ok_or_else(|| apps::no_app(name))
    }

    /// [`Snapshot::known_app`], to change it.
    pub fn known_app_mut(&mut self, name: &str) -> Result<&mut apps::App, Refusal> {
        let mut apps = self.apps.iter_mut();
        apps.find(|app| app.name == name)
            .ok_or_else(|| apps::no_app(name))
    }

    /// Those of `apps` that were not deleted.
    pub fn still_there(&self, apps: &[String]) -> Vec<String> {
        apps.iter()
            .filter(|app| self.app(app).is_some())
            .cloned()
            .collect()
    }

    pub fn node(&self, name: &str) -> Option<&cluster::Node> {
        self.cluster.nodes.iter().find(|node| node.name == name)
    }

    /// Whether nothing has been heard of the server `name` for longer than a
    /// broken connection or a restart of its container engine lasts, or it is
    /// not one of Havn's any more.
    pub fn is_out_of_sight(&self, name: &str) -> bool {
        let Some(node) = self.node(name) else {
            return true;
        };
        let silent = node.state.silent_since();
        silent.is_some_and(|since| {
            self.now.as_millis() - since.as_millis() >= cluster::OUT_OF_SIGHT_SECS * 1_000
        })
    }

    /// A server that went silent a moment ago, if one did. It may be the one
    /// that has room for something, and be back at once.
    pub fn just_gone_quiet(&self) -> Option<&str> {
        let mut names = (self.cluster.nodes.iter())
            .filter(|node| !node.state.is_reporting())
            .map(|node| node.name.as_str());
        names.find(|name| !self.is_out_of_sight(name))
    }

    /// Whether the server `name` was taken out, so that what is on its disks
    /// is on record only. While the server Havn runs on is not listed, the
    /// list says nothing yet.
    pub fn was_removed(&self, name: &str) -> bool {
        let is_whole = self.cluster.nodes.iter().any(|node| node.control_plane);
        is_whole && self.node(name).is_none()
    }

    pub fn container(&self, id: &str) -> Option<&cluster::Container> {
        self.cluster
            .containers
            .iter()
            .find(|container| container.id == id)
    }

    pub fn deploy(&self, app: &str, id: u32) -> Option<&deploys::Deploy> {
        self.deploys
            .iter()
            .find(|deploy| deploy.app == app && deploy.id == id)
    }

    /// The deploy `id`, whichever app it is of, or the refusal when there is
    /// none.
    pub fn known_deploy(&self, id: u32) -> Result<&deploys::Deploy, Refusal> {
        let mut deploys = self.deploys.iter();
        deploys
            .find(|deploy| deploy.id == id)
            .ok_or_else(|| Refusal::new(Why::Missing, format!("There is no deploy {id}.")))
    }

    /// Where `app` stands, from its releases, its deploys and its containers.
    pub fn app_state(&self, app: &apps::App) -> apps::AppState {
        use apps::AppState;
        use cluster::ContainerState;

        // A stopped app stays stopped until its deploy goes live.
        if let Some(deploy) = self.active_deploy(&app.name) {
            return match deploy.state {
                deploys::DeployState::WaitingForApproval => AppState::WaitingForApproval,
                _ => AppState::Deploying,
            };
        }
        if app.stopped {
            return AppState::Stopped;
        }
        let Some(live) = app.live else {
            return AppState::NeverDeployed;
        };
        if app.maintenance {
            return AppState::Maintenance;
        }
        let last_failed = self
            .deploys
            .iter()
            .filter(|deploy| deploy.app == app.name)
            .max_by_key(|deploy| deploy.id)
            .is_some_and(|deploy| matches!(deploy.state, deploys::DeployState::Failed { .. }));
        if last_failed {
            return AppState::DeployFailed;
        }
        let (mut wanted, mut running, mut unknown) = (0, 0, 0);
        for process in &app.processes {
            wanted += process.replicas;
            for container in self.cluster.of_process(&app.name, &process.name) {
                match container.state {
                    ContainerState::Running if container.release == live => running += 1,
                    ContainerState::Unknown => unknown += 1,
                    _ => {}
                }
            }
        }
        if running == 0 && unknown > 0 {
            AppState::Unknown
        } else if running < wanted {
            AppState::Degraded
        } else {
            AppState::Running
        }
    }

    /// The deploy of `app` that has not finished: the one under way, before
    /// one that waits its turn behind it.
    pub fn active_deploy(&self, app: &str) -> Option<&deploys::Deploy> {
        self.deploys
            .iter()
            .filter(|deploy| deploy.app == app && deploy.state.is_active())
            .min_by_key(|deploy| deploy.state == deploys::DeployState::Queued)
    }

    /// Whether `deploy` may be run again. One that was a rollback is a
    /// rollback again.
    pub fn may_run_again(&self, deploy: &deploys::Deploy) -> Result<(), Refusal> {
        deploy.check_again()?;
        match (deploys::rollback_to(&deploy.source), self.app(&deploy.app)) {
            (Some(to), Some(app)) => app.check_rollback(to),
            _ => Ok(()),
        }
    }

    /// Whether `app` may be stopped.
    pub fn may_stop(&self, app: &apps::App) -> Result<(), Refusal> {
        let name = &app.name;
        let why_not = if self.active_deploy(name).is_some() {
            format!("A deploy of {name} is running. Cancel it first.")
        } else if app.stopped {
            format!("{name} is already stopped.")
        } else {
            return Ok(());
        };
        Refusal::err(Why::Conflict, why_not)
    }

    /// Whether the app `name` may be deleted.
    pub fn may_delete(&self, name: &str) -> Result<(), Refusal> {
        if self.active_deploy(name).is_some() {
            return Refusal::err(
                Why::Conflict,
                format!("A deploy of {name} is running. Cancel it first."),
            );
        }
        Ok(())
    }

    /// The containers a restart of `process` takes in turn: those of the live
    /// release. A deploy under way sees to its own.
    pub fn to_restart(&self, app: &apps::App, process: &str) -> Result<Vec<String>, Refusal> {
        let name = &app.name;
        if app.stopped {
            return Refusal::err(
                Why::Refused,
                format!("{name} is stopped, so there is nothing to restart."),
            );
        }
        let containers = self.cluster.of_process(name, process);
        let ids: Vec<String> = containers
            .filter(|container| Some(container.release) == app.live)
            .filter(|container| container.state != cluster::ContainerState::Stopping)
            .map(|container| container.id.clone())
            .collect();
        if ids.is_empty() {
            return Refusal::err(
                Why::Missing,
                format!("{name} / {process} has no containers to restart."),
            );
        }
        Ok(ids)
    }

    /// Whether `me` may release the pending changes of `app`, counted `seen`
    /// ([`config::AppConfig::check_release`]).
    pub fn may_release(&self, app: &str, seen: u32, me: &str) -> Result<(), Refusal> {
        if self.active_deploy(app).is_some() {
            return Refusal::err(
                Why::Refused,
                format!(
                    "A deploy of {app} is running. The changes stay pending; release them once it is done."
                ),
            );
        }
        self.config.get(app).check_release(seen, me, self.now)
    }

    /// Whether the stopped `app` may be started.
    pub fn may_start(&self, app: &apps::App) -> Result<(), Refusal> {
        let name = &app.name;
        let why_not = if !app.stopped {
            format!("{name} is already running.")
        } else if self.active_deploy(name).is_some() {
            format!("A deploy of {name} is running, and starts it once it goes live.")
        } else if let Some(why) = self.held_back(name) {
            format!("{why} Wait for that to finish.")
        } else {
            return self.volumes_are_whole(name);
        };
        Refusal::err(Why::Conflict, why_not)
    }
}

/// Something the UI asks the server to do.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Command {
    Session(session::Cmd),
    Apps(apps::Cmd),
    Deploys(deploys::Cmd),
    Config(config::Cmd),
    Work(work::Cmd),
    Nodes(nodes::Cmd),
    Advice(advice::Cmd),
    Alerts(alerts::Cmd),
    Databases(databases::Cmd),
    Volumes(volumes::Cmd),
    Storage(storage::Cmd),
    Admin(admin::Cmd),
    System(system::Cmd),
}

/// What a command is, in words, for the audit log and for safety rules.
pub struct Described {
    /// The command's name as the API, the CLI and the audit log spell it.
    pub action: &'static str,
    /// What it acts on: `booking-api / web`.
    pub target: String,
    /// Loses data or interrupts service. The UI must ask before sending one.
    pub destructive: bool,
    /// Asks for something to look at and changes nothing: older log lines,
    /// a chart over a longer time. Not written to the audit log.
    pub reads: bool,
}

impl Described {
    pub fn new(action: &'static str, target: impl Into<String>) -> Self {
        Self {
            action,
            target: target.into(),
            destructive: false,
            reads: false,
        }
    }

    pub fn reading(mut self) -> Self {
        self.reads = true;
        self
    }

    pub fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }
}

/// Every area's command type says what each command is.
pub trait Describe {
    fn describe(&self) -> Described;
}

impl Describe for Command {
    fn describe(&self) -> Described {
        match self {
            Command::Session(c) => c.describe(),
            Command::Apps(c) => c.describe(),
            Command::Deploys(c) => c.describe(),
            Command::Config(c) => c.describe(),
            Command::Work(c) => c.describe(),
            Command::Nodes(c) => c.describe(),
            Command::Advice(c) => c.describe(),
            Command::Alerts(c) => c.describe(),
            Command::Databases(c) => c.describe(),
            Command::Volumes(c) => c.describe(),
            Command::Storage(c) => c.describe(),
            Command::Admin(c) => c.describe(),
            Command::System(c) => c.describe(),
        }
    }
}

macro_rules! into_command {
    ($($module:ident => $variant:ident),* $(,)?) => {
        $(impl From<$module::Cmd> for Command {
            fn from(command: $module::Cmd) -> Self {
                Command::$variant(command)
            }
        })*
    };
}
into_command! {
    session => Session, apps => Apps, deploys => Deploys, config => Config, work => Work,
    nodes => Nodes, advice => Advice, alerts => Alerts, databases => Databases,
    volumes => Volumes, storage => Storage, admin => Admin, system => System,
}

/// Why the server said no.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Why {
    /// The request itself is wrong: a bad name, a number out of range.
    Invalid,
    /// It names something that is not there (any more).
    Missing,
    /// It collides with what is there: a taken name, a change made meanwhile.
    Conflict,
    /// No server can run it.
    NoRoom,
    /// A rule forbids it.
    Refused,
    /// The server could not do it; trying again may work.
    Failed,
}

/// A "no" from the server, in words a person can act on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Refusal {
    pub why: Why,
    pub message: String,
}

impl Refusal {
    pub fn new(why: Why, message: impl Into<String>) -> Self {
        Self {
            why,
            message: message.into(),
        }
    }

    /// Whether the request itself is at fault, or what it is about is gone.
    /// Asking for the same once more does not help then.
    pub const fn is_final(&self) -> bool {
        matches!(self.why, Why::Invalid | Why::Missing)
    }

    /// The same as the answer itself: `return Refusal::err(...)`.
    pub fn err<T>(why: Why, message: impl Into<String>) -> Result<T, Self> {
        Err(Self::new(why, message))
    }
}

/// A "yes" from the server. `note` is said to the person when present.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Receipt {
    pub note: Option<String>,
    /// Something made for the person who asked, handed over once with the
    /// answer and kept nowhere the server could show it again: a new
    /// token's secret, an invitation link. Only the page that asked gets
    /// it, so it never travels in a snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// A file made for the person who asked. The browser saves it without
    /// leaving the page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<Download>,
    /// The deploy the command started, for whoever wants to follow it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deploy: Option<u32>,
    /// The request that waits for a person to approve the command. While
    /// this is set, nothing was done yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<u32>,
}

/// Where a file waits. The address works once, for a short while, and only
/// for whoever asked for the file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Download {
    /// A path on the server that answered.
    pub address: String,
    /// What to call the file.
    pub name: String,
}

impl Receipt {
    pub fn silent() -> Self {
        Self::default()
    }

    pub fn note(note: impl Into<String>) -> Self {
        Self {
            note: Some(note.into()),
            ..Self::default()
        }
    }

    /// A note, and `value` for the asker alone.
    pub fn handing(note: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            value: Some(value.into()),
            ..Self::note(note)
        }
    }

    /// A note, and a file for the asker alone.
    pub fn file(note: impl Into<String>, file: Download) -> Self {
        Self {
            file: Some(file),
            ..Self::note(note)
        }
    }

    /// A note, and the deploy that started.
    pub fn deploy(note: impl Into<String>, id: u32) -> Self {
        Self {
            deploy: Some(id),
            ..Self::note(note)
        }
    }

    /// A note, and the request that waits for a person.
    pub fn held(note: impl Into<String>, request: u32) -> Self {
        Self {
            held: Some(request),
            ..Self::note(note)
        }
    }
}

pub type Outcome = Result<Receipt, Refusal>;

/// Something the backend tells the UI.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Event {
    /// The current state of everything. Replaces what the UI had.
    Snapshot(Arc<Snapshot>),
    /// The answer to the command sent with this id.
    Done {
        id: u64,
        outcome: Outcome,
    },
    /// The server cannot be reached. What the UI holds goes stale.
    LinkLost,
    LinkBack,
    /// The server answers, but as another version than this UI: only
    /// loading the page again helps.
    Outdated,
    /// The person must sign in again before anything else is sent.
    SessionEnded,
    SessionStarted,
}

/// What stands behind the UI. Commands go in with an id; time passing
/// brings events out, among them the answer to each command.
pub trait Backend {
    fn submit(&mut self, id: u64, command: Command);

    /// Lets `millis` of time pass and returns what happened meanwhile.
    fn advance(&mut self, millis: u64) -> Vec<Event>;
}
