//! What is known about each server beyond its load, what can be done to a
//! server, and what can be asked about one container: its figures over a
//! longer time, and a command run inside it.

mod cleaning;
mod emptying;
mod left_here;
mod returned;
pub mod words;

use havn_types::{ByteSize, Timestamp};
use serde::{Deserialize, Serialize};

use super::cluster::{Container, ContainerState, Node, NodeState};
use super::deploys::DeployState;
use super::{Describe, Described, Refusal, Snapshot, Why};
pub use cleaning::Cleaning;
pub use emptying::{Emptying, MOVE_AT_ONCE, Moving};
pub use returned::Back;

/// A stretch of time a container's figures can be asked for. The last
/// minute is not here: it comes with every snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Range {
    Hour,
    Day,
    Week,
    Month,
    /// Thirteen months: everything that is kept.
    Year,
}

impl Range {
    pub const ALL: [Range; 5] = [Self::Hour, Self::Day, Self::Week, Self::Month, Self::Year];
    /// How far back figures are kept, in seconds: thirteen months.
    pub const KEPT_SECS: u64 = 396 * 86_400;
    /// Points in one answer.
    pub const POINTS: usize = 60;

    pub const fn label(self) -> &'static str {
        match self {
            Self::Hour => "1 h",
            Self::Day => "24 h",
            Self::Week => "7 d",
            Self::Month => "30 d",
            Self::Year => "13 mo",
        }
    }

    pub const fn seconds(self) -> u64 {
        match self {
            Self::Hour => 3_600,
            Self::Day => 86_400,
            Self::Week => 7 * 86_400,
            Self::Month => 30 * 86_400,
            Self::Year => Self::KEPT_SECS,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Temperature {
    pub sensor: String,
    pub celsius: f64,
    /// Where the hardware starts to protect itself.
    pub limit: f64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServiceState {
    Running,
    /// Stopped with an error, which is kept.
    Failed(String),
}

/// A service of the server's own operating system.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Service {
    pub name: String,
    pub what: String,
    pub state: ServiceState,
    pub since: Timestamp,
}

/// A program on the server that is not a container.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HostProcess {
    pub pid: u32,
    pub name: String,
    pub user: String,
    /// The command line, or what it is for. Empty for a token: a command
    /// line can hold a password.
    pub what: String,
    /// Cores in use right now.
    pub cpu: f64,
    pub memory: ByteSize,
    pub since: Timestamp,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Disk {
    pub mount: String,
    pub what: String,
    pub size: ByteSize,
    pub used: ByteSize,
}

/// A kind of leftover that can be removed without losing anything in use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Junk {
    Images,
    BuildCache,
    Stopped,
}

impl Junk {
    pub const ALL: [Junk; 3] = [Self::Images, Self::BuildCache, Self::Stopped];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Images => "Unused images",
            Self::BuildCache => "Build cache",
            Self::Stopped => "Stopped containers",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Leftover {
    pub kind: Junk,
    /// What would be removed, with the size of each.
    pub items: Vec<(String, ByteSize)>,
}

impl Leftover {
    pub fn size(&self) -> ByteSize {
        ByteSize(self.items.iter().map(|(_, size)| size.bytes()).sum())
    }
}

/// A volume no container uses. Holds data, so it only goes by name.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Volume {
    pub name: String,
    /// Unknown until it is measured, which can take a while.
    pub size: Option<ByteSize>,
    pub last_used: Timestamp,
    pub what: String,
}

/// Operating-system updates that wait for a reboot.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Updates {
    pub waiting: u32,
    /// When the reboot is planned, in words.
    pub window: String,
}

/// Where one container would go if its server were emptied now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Move {
    pub container: String,
    pub app: String,
    /// The server that has room for it, if any has.
    pub to: Option<String>,
    /// Why no server can take it, when none can.
    pub why_not: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Happened {
    pub at: Timestamp,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Detail {
    pub node: String,
    /// Model, processor, memory, disks, network: `(what, value)`.
    pub hardware: Vec<(String, String)>,
    pub booted: Timestamp,
    /// Share of each core in use, 0 to 1.
    pub cores: Vec<f64>,
    /// Empty where the agent cannot read sensors.
    pub temperatures: Vec<Temperature>,
    pub services: Vec<Service>,
    pub processes: Vec<HostProcess>,
    pub disks: Vec<Disk>,
    pub leftovers: Vec<Leftover>,
    pub volumes: Vec<Volume>,
    /// How fast the disk fills, per day.
    pub fills_per_day: ByteSize,
    pub updates: Option<Updates>,
    /// The server's answer to "what if this server were emptied now".
    pub moves: Vec<Move>,
    /// What happened to this server, newest first.
    pub log: Vec<Happened>,
}

impl Detail {
    pub fn leftover(&self, kind: Junk) -> Option<&Leftover> {
        self.leftovers.iter().find(|leftover| leftover.kind == kind)
    }
}

/// What a new server needs to join.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JoinToken {
    pub token: String,
    pub expires: Timestamp,
    /// Where the new server reaches Havn, with the scheme.
    pub address: String,
}

impl JoinToken {
    /// Whether another server can reach Havn there: only over https, since
    /// everything it runs passes that way.
    pub fn is_reachable(&self) -> bool {
        self.address.starts_with("https://")
    }

    /// The two things the new server needs, as they are handed to whoever
    /// makes the token.
    pub fn handed(&self) -> String {
        format!("{} {}", self.address, self.token)
    }
}

/// A container's figures over a stretch of time: the answer to
/// [`Cmd::LoadSeries`]. There is one slot for each person looking; a new
/// answer replaces their last.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Series {
    pub container: String,
    pub range: Range,
    pub end: Timestamp,
    /// Cores. `None` is a moment with no data.
    pub cpu: Vec<Option<f64>>,
    /// Bytes.
    pub memory: Vec<Option<f64>>,
    /// Things that happened: the point they belong to, and what.
    pub marks: Vec<(usize, String)>,
    /// Why data is missing, a line per reason.
    pub notes: Vec<String>,
}

/// A command that was run inside a container, and what it printed.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ran {
    pub container: String,
    pub command: String,
    pub output: String,
    pub exit: i32,
    pub at: Timestamp,
    pub by: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Data {
    pub details: Vec<Detail>,
    pub join: Option<JoinToken>,
    pub series: Option<Series>,
    /// Commands run inside containers, newest first. Only shown to people:
    /// what a command printed can hold secrets.
    pub ran: Vec<Ran>,
    /// Servers being rebooted, from the moment it was asked for until they
    /// are back.
    pub reboots: Vec<String>,
    /// Servers whose containers are being moved away.
    #[serde(default)]
    pub emptying: Vec<Emptying>,
    /// Containers of servers that were given up on and are back, which go once
    /// the others of their process do without them.
    #[serde(default)]
    pub returned: Vec<String>,
    /// How the servers are kept from filling up.
    #[serde(default)]
    pub cleaning: Cleaning,
}

impl Data {
    pub fn detail(&self, node: &str) -> Option<&Detail> {
        self.details.iter().find(|detail| detail.node == node)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Cmd {
    /// Restart the server. With `empty_first` its containers are moved
    /// away before it goes down.
    Reboot {
        node: String,
        empty_first: bool,
    },
    /// Stop placing new containers on the server.
    Close {
        node: String,
    },
    /// Place containers there again. Also ends emptying it.
    Open {
        node: String,
    },
    /// Move its containers to other servers.
    Empty {
        node: String,
    },
    /// Take the server out of the cluster.
    Remove {
        node: String,
    },
    /// Stop counting on a silent server: start what it ran elsewhere.
    GiveUpOn {
        node: String,
    },
    CleanUp {
        node: String,
        kind: Junk,
    },
    /// When Havn cleans up by itself, and what is kept.
    SetCleaning(Cleaning),
    DeleteVolume {
        node: String,
        volume: String,
    },
    StartService {
        node: String,
        service: String,
    },
    NewJoinToken,
    /// A container's figures for `range` ending at `end`.
    LoadSeries {
        container: String,
        range: Range,
        end: Timestamp,
    },
    /// Run a command inside a container.
    Run {
        container: String,
        command: String,
    },
}

impl Describe for Cmd {
    fn describe(&self) -> Described {
        match self {
            Cmd::Reboot { node, empty_first } => Described::new(
                "reboot_node",
                if *empty_first {
                    format!("{node}, emptied first")
                } else {
                    node.clone()
                },
            )
            .destructive(),
            Cmd::Close { node } => Described::new("close_node", node),
            Cmd::Open { node } => Described::new("open_node", node),
            Cmd::Empty { node } => Described::new("empty_node", node).destructive(),
            Cmd::Remove { node } => Described::new("remove_node", node).destructive(),
            Cmd::GiveUpOn { node } => Described::new("give_up_on_node", node).destructive(),
            Cmd::CleanUp { node, kind } => Described::new(
                "clean_up_node",
                format!("{node}, {}", kind.label().to_lowercase()),
            )
            .destructive(),
            Cmd::SetCleaning(cleaning) => Described::new(
                "set_cleaning",
                if cleaning.on {
                    format!(
                        "from {}% full, builds kept: {}",
                        cleaning.from, cleaning.keep
                    )
                } else {
                    format!("off, builds kept: {}", cleaning.keep)
                },
            ),
            Cmd::DeleteVolume { node, volume } => {
                Described::new("delete_volume", format!("{volume} on {node}")).destructive()
            }
            Cmd::StartService { node, service } => {
                Described::new("start_service", format!("{service} on {node}"))
            }
            Cmd::NewJoinToken => Described::new("new_join_token", ""),
            Cmd::LoadSeries {
                container, range, ..
            } => Described::new("load_series", format!("{container}, {}", range.label())).reading(),
            Cmd::Run { container, command } => {
                Described::new("run_in_container", format!("{container}: {command}"))
            }
        }
    }
}

/// What happened to the container within the stretch: its start, its last
/// restart, and deploys of its app. Each at the point it is drawn at.
pub fn marks(
    data: &Snapshot,
    container: &Container,
    range: Range,
    end: Timestamp,
) -> Vec<(usize, String)> {
    let span = range.seconds() as i64 * 1_000;
    let step = span / Range::POINTS as i64;
    let first = end.as_millis() - span;
    let mut marks = Vec::new();
    let mut mark = |at: Timestamp, what: String| {
        let since = at.as_millis() - first;
        if since > 0 && at <= end {
            marks.push(((since / step).min(Range::POINTS as i64 - 1) as usize, what));
        }
    };
    mark(
        container.started,
        format!("Started with v{}", container.release),
    );
    if let Some(restarted) = container.restarted {
        let exit = container
            .last_exit
            .map_or(String::new(), |code| format!(", exit {code}"));
        mark(restarted, format!("Restarted{exit}"));
    }
    for deploy in data.deploys.iter().filter(|d| d.app == container.app) {
        mark(
            deploy.started,
            format!("Deploy {} of v{}", deploy.id, deploy.release),
        );
    }
    marks.sort_by_key(|(point, _)| *point);
    marks
}

/// The longest command that can be run inside a container.
const LONGEST_COMMAND: usize = 500;

/// What stands in the way of `command` as far as the snapshot says it: the
/// refusals that hold for whoever carries it out. Emptying a server, giving
/// up on one and the like may meet more on the way.
pub fn check(data: &Snapshot, command: &Cmd) -> Result<(), Refusal> {
    let find = |node: &str| data.cluster.known_node(node);
    match command {
        Cmd::NewJoinToken => Ok(()),
        Cmd::Reboot { node, .. } | Cmd::StartService { node, .. } => find(node).map(|_| ()),
        Cmd::Close { node } => check_close(find(node)?),
        Cmd::Open { node } => check_open(data, find(node)?),
        Cmd::Empty { node } => check_empty(data, find(node)?),
        Cmd::Remove { node } => check_remove(data, find(node)?),
        Cmd::GiveUpOn { node } => check_give_up(data, find(node)?),
        Cmd::CleanUp { node, kind } => check_clean_up(data, find(node)?, *kind),
        Cmd::SetCleaning(cleaning) => cleaning.check(),
        Cmd::DeleteVolume { node, volume } => check_volume(data, find(node)?, volume),
        Cmd::LoadSeries { container, end, .. } => check_series(data, container, *end),
        Cmd::Run { container, command } => check_run(data, container, command.trim()),
    }
}

/// Refuses when a deploy is starting or stopping containers on the server:
/// taking the server away under it would leave the deploy with nothing.
pub fn not_mid_deploy(data: &Snapshot, node: &str) -> Result<(), Refusal> {
    let busy = data.cluster.on_node(node).find(|container| {
        data.active_deploy(&container.app)
            .is_some_and(|deploy| deploy.state != DeployState::Queued)
    });
    let Some(container) = busy else {
        return Ok(());
    };
    Refusal::err(
        Why::Conflict,
        format!(
            "A deploy of {} is using {node} right now. Wait for it, or cancel it first.",
            container.app
        ),
    )
}

fn check_close(node: &Node) -> Result<(), Refusal> {
    let name = &node.name;
    match node.state {
        NodeState::Ready => Ok(()),
        NodeState::Cordoned | NodeState::Draining => {
            Refusal::err(Why::Conflict, format!("{name} already takes nothing new."))
        }
        NodeState::Rebooting { .. } | NodeState::NotReporting { .. } => Refusal::err(
            Why::Refused,
            format!(
                "{name} is not reporting; nothing is placed there anyway. Close it once it is back."
            ),
        ),
    }
}

fn check_open(data: &Snapshot, node: &Node) -> Result<(), Refusal> {
    let name = &node.name;
    if data.nodes.reboots.contains(name) {
        return Refusal::err(
            Why::Conflict,
            format!("{name} is being rebooted. It opens again once it is back."),
        );
    }
    if !matches!(node.state, NodeState::Cordoned | NodeState::Draining) {
        return Refusal::err(Why::Conflict, format!("{name} is not closed."));
    }
    Ok(())
}

fn check_empty(data: &Snapshot, node: &Node) -> Result<(), Refusal> {
    let name = &node.name;
    if !node.state.is_reporting() {
        return Refusal::err(
            Why::Refused,
            format!("{name} is not reporting, so it cannot be told to let go of anything."),
        );
    }
    if node.state == NodeState::Draining {
        return Refusal::err(Why::Conflict, format!("{name} is already being emptied."));
    }
    if data.cluster.nodes.len() < 2 {
        return Refusal::err(
            Why::NoRoom,
            "There is no other server to move its containers to.",
        );
    }
    not_mid_deploy(data, name)
}

fn check_remove(data: &Snapshot, node: &Node) -> Result<(), Refusal> {
    let name = &node.name;
    if node.control_plane {
        return Refusal::err(
            Why::Refused,
            format!(
                "{name} runs Havn itself, so it cannot be removed. To move Havn, restore a backup of it on another server with `havn restore`."
            ),
        );
    }
    if data.nodes.reboots.contains(name) {
        return Refusal::err(
            Why::Conflict,
            format!("{name} is being rebooted. Wait until it is back."),
        );
    }
    let emptying = data.nodes.emptying(name);
    let leaves = emptying.is_some_and(|emptying| emptying.then_remove.is_some());
    if leaves && node.state.is_reporting() {
        return Refusal::err(
            Why::Conflict,
            format!("{name} is being emptied already, and removed after that."),
        );
    }
    if data.went_quiet(node) {
        return Refusal::err(
            Why::Conflict,
            format!(
                "{name} stopped reporting a moment ago and may be back at once. Removed now, what it runs would not be moved first. Ask again in a minute."
            ),
        );
    }
    not_mid_deploy(data, name)
}

impl Snapshot {
    /// Whether `node` has been silent for less time than a broken connection
    /// may last, with something on it that a removal would cut off.
    pub fn went_quiet(&self, node: &Node) -> bool {
        let name = &node.name;
        let is_used = self.cluster.on_node(name).next().is_some()
            || !self.stays_on(name).is_empty()
            || self.work.going_on(name) > 0;
        !node.state.is_reporting() && !self.is_out_of_sight(name) && is_used
    }
}

/// Goes by where its containers would go, so [`Detail::moves`] is to be
/// up to date.
fn check_give_up(data: &Snapshot, node: &Node) -> Result<(), Refusal> {
    let name = &node.name;
    if node.state.is_reporting() {
        return Refusal::err(
            Why::Conflict,
            format!("{name} is reporting again, so there is nothing to give up on."),
        );
    }
    let detail = data.nodes.detail(name);
    let moves = detail.map(|d| d.moves.as_slice()).unwrap_or_default();
    if moves.iter().any(|one| one.to.is_some()) || data.work.going_on(name) > 0 {
        return Ok(());
    }
    Refusal::err(
        Why::NoRoom,
        if moves.is_empty() {
            format!("{name} ran nothing, so there is nothing to start elsewhere.")
        } else {
            format!(
                "Nothing {name} ran fits on another server. Its containers stay unknown until it reports or a server has room."
            )
        },
    )
}

fn check_clean_up(data: &Snapshot, node: &Node, kind: Junk) -> Result<(), Refusal> {
    let name = &node.name;
    if !node.state.is_reporting() {
        return Refusal::err(
            Why::Refused,
            format!("{name} is not reporting, so nothing can be removed there now."),
        );
    }
    let leftover = data.nodes.detail(name).and_then(|d| d.leftover(kind));
    if leftover.is_none_or(|leftover| leftover.items.is_empty()) {
        return Err(nothing_to_remove(name, kind));
    }
    Ok(())
}

pub fn nothing_to_remove(node: &str, kind: Junk) -> Refusal {
    Refusal::new(
        Why::Conflict,
        format!(
            "There are no {} on {node} to remove. Someone may have cleaned up already.",
            kind.label().to_lowercase()
        ),
    )
}

fn check_volume(data: &Snapshot, node: &Node, volume: &str) -> Result<(), Refusal> {
    let name = &node.name;
    if !node.state.is_reporting() {
        return Refusal::err(
            Why::Refused,
            format!("{name} is not reporting, so nothing can be deleted there now."),
        );
    }
    let detail = data.nodes.detail(name);
    if detail.is_some_and(|d| d.volumes.iter().any(|unused| unused.name == volume)) {
        return Ok(());
    }
    Refusal::err(
        Why::Missing,
        format!(
            "There is no unused volume called {volume} on {name}. It may be deleted already, or in use again."
        ),
    )
}

fn check_series(data: &Snapshot, container: &str, end: Timestamp) -> Result<(), Refusal> {
    if data.container(container).is_none() {
        return Refusal::err(
            Why::Missing,
            format!("{container} no longer exists, so its figures cannot be loaded."),
        );
    }
    let (end, now) = (end.as_millis(), data.now.as_millis());
    if end > now + 60_000 {
        return Refusal::err(
            Why::Invalid,
            "That time has not come yet, so there are no figures for it.",
        );
    }
    if end < now - Range::KEPT_SECS as i64 * 1_000 {
        return Refusal::err(
            Why::Invalid,
            "Figures are kept for 13 months. That is further back.",
        );
    }
    Ok(())
}

fn check_run(data: &Snapshot, container: &str, command: &str) -> Result<(), Refusal> {
    let Some(found) = data.container(container) else {
        return Refusal::err(
            Why::Missing,
            format!("{container} no longer exists, so nothing can be run in it."),
        );
    };
    if found.state != ContainerState::Running {
        return Refusal::err(
            Why::Refused,
            format!(
                "{container} is {}, so nothing can be run in it right now.",
                found.state.label()
            ),
        );
    }
    if command.is_empty() {
        return Refusal::err(Why::Invalid, "There is no command to run.");
    }
    if command.chars().count() > LONGEST_COMMAND {
        return Refusal::err(
            Why::Invalid,
            "That command is longer than 500 characters. Put it in a script in the image.",
        );
    }
    Ok(())
}
