//! Which server a replica goes to, and whether there is room for all that a
//! release starts.
//!
//! A process with volumes runs where they are, and an app that uses a database
//! runs where that is. Of the servers left, the one with the fewest replicas
//! of the process takes the next one, so that a server that goes away takes as
//! few with it as can be; among equals it is the one with the most free
//! memory.

use havn_types::ByteSize;

use super::apps::{App, Process};
use super::cluster::{Container, ContainerState, Node, reasons_text};
use super::config::Volume;
use super::databases::Database;
use super::nodes::Move;
use super::{Refusal, Snapshot, Why};
use crate::format;

/// Which of the servers with room that is, as it is said to people.
pub const FIRST_CHOICE: &str = "the one with the fewest replicas of its process, and among equals the one with the most free memory";

/// Replicas that have a server and are not on it yet.
#[derive(Default)]
struct Placed<'a>(Vec<Replica<'a>>);

struct Replica<'a> {
    app: &'a str,
    process: &'a str,
    memory: ByteSize,
    node: String,
}

impl Placed<'_> {
    fn memory_on(&self, node: &Node) -> u64 {
        let there = self.0.iter().filter(|one| one.node == node.name);
        there.map(|one| one.memory.bytes()).sum()
    }

    fn count(&self, app: &App, process: &Process, node: &Node) -> usize {
        let there = self.0.iter().filter(|one| one.node == node.name);
        let same = there.filter(|one| one.app == app.name && one.process == process.name);
        same.count()
    }
}

/// Which of the replicas that run a new one is kept apart from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Beside {
    /// All of its process.
    All,
    /// None: they belong to the release that goes.
    None,
    /// None, and what runs of the app is gone by then, with its memory.
    Gone,
}

/// What a container of `process` that takes the place of `container` is made
/// with: the same, whatever the next release gets.
pub fn made_like(container: &Container, process: &Process) -> Process {
    Process {
        command: container.command.clone(),
        cpu: container.cpu_limit,
        memory: container.memory_limit,
        ..process.clone()
    }
}

impl Snapshot {
    /// The server a new replica of `process` should go to, or for each
    /// server the reason it cannot take one ([`reasons_text`] says them).
    pub fn place(&self, app: &App, process: &Process) -> Result<String, Vec<(String, String)>> {
        self.place_beside(app, process, &Placed::default(), Beside::All, None)
    }

    /// Where each replica of `app` goes, in the order they start, when a
    /// release of it starts beside what runs now. Or why it cannot start:
    /// what has nowhere to go once those before it have their place.
    pub fn place_all<'a>(&self, app: &'a App) -> Result<Vec<(&'a Process, String)>, String> {
        self.place_release(app, Beside::None)
    }

    /// [`Snapshot::place_all`], when all that runs of `app` is stopped before
    /// the release starts.
    pub fn place_all_instead<'a>(
        &self,
        app: &'a App,
    ) -> Result<Vec<(&'a Process, String)>, String> {
        self.place_release(app, Beside::Gone)
    }

    fn place_release<'a>(
        &self,
        app: &'a App,
        beside: Beside,
    ) -> Result<Vec<(&'a Process, String)>, String> {
        let mut promised = Placed::default();
        let mut placed: Vec<(&Process, String)> = Vec::new();
        for process in &app.processes {
            for number in 1..=process.replicas {
                let node = self
                    .place_beside(app, process, &promised, beside, None)
                    .map_err(|reasons| {
                        let which = if process.replicas > 1 {
                            format!("replica {number} of {}", process.name)
                        } else {
                            process.name.clone()
                        };
                        let when = match (beside, placed.is_empty()) {
                            (Beside::Gone, true) => " once the old release is stopped",
                            (Beside::Gone, false) => " beside the rest of the release",
                            (_, true) => " beside what runs now",
                            (_, false) => " beside what runs now and the rest of the release",
                        };
                        let reasons = reasons_text(&reasons);
                        format!("No server has room for {which}{when}: {reasons}.")
                    })?;
                promised.0.push(Replica {
                    app: &app.name,
                    process: &process.name,
                    memory: process.memory,
                    node: node.clone(),
                });
                placed.push((process, node));
            }
        }
        Ok(placed)
    }

    /// Where each container on the server `from` would go if it had to leave
    /// now, in the order they would. Those on their way already are left out.
    pub fn moves_off(&self, from: &str) -> Vec<Move> {
        let mut promised = Placed::default();
        let mut moves = Vec::new();
        for container in self.cluster.on_node(from) {
            if container.state == ContainerState::Stopping || self.nodes.is_moving(&container.id) {
                continue;
            }
            let Some(app) = self.app(&container.app) else {
                continue;
            };
            let Some(process) = app.process(&container.process) else {
                continue;
            };
            if let Some(why) = self.did_not_move(container) {
                moves.push(Move {
                    container: container.id.clone(),
                    app: container.app.clone(),
                    to: None,
                    why_not: why.to_owned(),
                });
                continue;
            }
            let needs = made_like(container, process);
            let found = self.place_beside(app, &needs, &promised, Beside::All, Some(from));
            let (to, why_not) = match found {
                Ok(to) => {
                    promised.0.push(Replica {
                        app: &app.name,
                        process: &process.name,
                        memory: needs.memory,
                        node: to.clone(),
                    });
                    (Some(to), String::new())
                }
                Err(none) if none.is_empty() => (None, "there is no other server".to_owned()),
                Err(reasons) => (None, reasons_text(&reasons)),
            };
            moves.push(Move {
                container: container.id.clone(),
                app: container.app.clone(),
                to,
                why_not,
            });
        }
        moves
    }

    /// Works out for every server where its containers would go now. Kept with
    /// its details, so that what moves and what cannot is said before anything
    /// is done.
    pub fn plan_moves(&mut self) {
        let nodes = self.cluster.nodes.iter();
        let moves: Vec<Vec<Move>> = nodes.map(|node| self.moves_off(&node.name)).collect();
        for (node, moves) in self.cluster.nodes.iter().zip(moves) {
            let mut details = self.nodes.details.iter_mut();
            if let Some(detail) = details.find(|detail| detail.node == node.name) {
                detail.moves = moves;
            }
        }
    }

    /// Why `container` stays on the server that is being emptied, if its
    /// replacement was tried and did not work.
    fn did_not_move(&self, container: &Container) -> Option<&str> {
        let failed = &self.nodes.emptying(&container.node)?.failed;
        let mut failed = failed.iter().filter(|(id, _)| *id == container.id);
        failed.next().map(|(_, why)| why.as_str())
    }

    /// Refuses `processes` for an `app` that runs when a server has no room
    /// for what they need more: new limits and new processes come with
    /// containers beside the ones that run. Better now than half-way.
    pub(super) fn check_room(&self, app: &App, processes: &[Process]) -> Result<(), Refusal> {
        if !app.runs() {
            return Ok(());
        }
        let grows = |next: &Process| {
            app.process(&next.name)
                .is_none_or(|now| next.memory > now.memory || next.replicas > now.replicas)
        };
        if self.config.stops_first(&app.name) && processes.iter().any(grows) {
            let next = App {
                processes: processes.to_vec(),
                ..app.clone()
            };
            return self.place_all_instead(&next).map(drop).map_err(|reason| {
                Refusal::new(Why::NoRoom, format!("{reason} Nothing was changed."))
            });
        }
        for next in processes {
            if grows(next)
                && let Err(reasons) = self.place(app, next)
            {
                return Refusal::err(
                    Why::NoRoom,
                    format!(
                        "No server has room for a {} replica of {} beside the ones that run: {}. Nothing was changed.",
                        next.name,
                        format::bytes(next.memory),
                        reasons_text(&reasons)
                    ),
                );
            }
        }
        Ok(())
    }

    /// [`Snapshot::place`], when what is `promised` starts before the replica,
    /// on any server but `leaving`.
    fn place_beside(
        &self,
        app: &App,
        process: &Process,
        promised: &Placed<'_>,
        beside: Beside,
        leaving: Option<&str>,
    ) -> Result<String, Vec<(String, String)>> {
        let config = self.config.of(&app.name);
        let volumes = config.into_iter();
        let volumes: Vec<&Volume> = volumes.flat_map(|c| c.volumes_of(&process.name)).collect();
        let databases: Vec<&Database> = self.databases.used_by(&app.name).collect();
        let mut reasons = Vec::new();
        let mut best: Option<(usize, u64, &str)> = None;
        let nodes = self.cluster.nodes.iter();
        for node in nodes.filter(|node| Some(node.name.as_str()) != leaving) {
            let free = self.free_for(app, node, beside);
            let free = free.saturating_sub(promised.memory_on(node));
            if let Some(why) = cannot_take(node, app, process, &volumes, &databases, free) {
                reasons.push((node.name.clone(), why));
                continue;
            }
            let runs = match beside {
                Beside::All => self.replicas_on(app, process, node),
                Beside::None | Beside::Gone => 0,
            };
            let runs = runs + promised.count(app, process, node);
            if best.is_none_or(|(fewest, most, _)| runs < fewest || (runs == fewest && free > most))
            {
                best = Some((runs, free, &node.name));
            }
        }
        best.map(|(_, _, name)| name.to_owned()).ok_or(reasons)
    }

    /// The memory on `node` that nobody has once a replica of `app` starts.
    fn free_for(&self, app: &App, node: &Node, beside: Beside) -> u64 {
        let free = self.cluster.free_memory(node, &self.databases);
        if beside != Beside::Gone {
            return free;
        }
        let own = self.cluster.of_app(&app.name);
        let own = own.filter(|container| container.node == node.name);
        free + own.map(|c| c.memory_limit.bytes()).sum::<u64>()
    }

    /// How many replicas of `process` are on `node` to stay.
    fn replicas_on(&self, app: &App, process: &Process, node: &Node) -> usize {
        let replicas = self.cluster.of_process(&app.name, &process.name);
        let there = replicas.filter(|c| c.node == node.name);
        there
            .filter(|c| c.state != ContainerState::Stopping && !self.nodes.is_moving(&c.id))
            .count()
    }
}

/// Why `node`, which has `free` bytes of memory left, cannot take a replica
/// of `process`, if it cannot. `volumes` are those of the process, all on one
/// server, and `databases` those the app uses.
fn cannot_take(
    node: &Node,
    app: &App,
    process: &Process,
    volumes: &[&Volume],
    databases: &[&Database],
    free: u64,
) -> Option<String> {
    let needed = process.memory.bytes();
    let elsewhere = databases.iter().find(|database| database.node != node.name);
    let mut volumes = volumes.iter();
    let missing = volumes.find(|volume| volume.node != node.name || volume.lost);
    let why = if let Some(volume) = missing {
        format!("does not have its volume {}", volume.name)
    } else if let Some(database) = elsewhere {
        format!(
            "does not have its database {}, which only its own server reaches",
            database.name
        )
    } else if !node.state.is_reporting() {
        "is not reporting".to_owned()
    } else if !node.state.takes_work() {
        "takes no new containers right now".to_owned()
    } else if node.os.is_windows() != app.windows {
        format!(
            "runs {}, and this app is built for {}",
            node.os.family(),
            if app.windows { "Windows" } else { "Linux" }
        )
    } else if free < needed {
        format!(
            "has {} free, {} short",
            format::bytes(ByteSize(free)),
            format::bytes(ByteSize(needed - free))
        )
    } else {
        return None;
    };
    Some(why)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use havn_types::Timestamp;

    use super::*;
    use crate::data::cluster::{History, NodeState, Os};
    use crate::data::databases::Kind;

    fn server(name: &str, gib: u64) -> Node {
        Node {
            name: name.to_owned(),
            os: Os::Linux {
                distro: "Debian 13".to_owned(),
                kernel: String::new(),
            },
            control_plane: name == "one",
            agent_version: "1.0.0".to_owned(),
            state: NodeState::Ready,
            cores: 4,
            memory: ByteSize::gib(gib),
            disk: ByteSize(0),
            disk_used: ByteSize(0),
            cpu: History::default(),
            host_memory: ByteSize(0),
            labels: Vec::new(),
            builds: true,
        }
    }

    fn database(name: &str, kind: Kind, node: &str) -> Database {
        let (memory, disk) = (ByteSize::mib(256), ByteSize::gib(1));
        let version = kind.versions()[0];
        Database::new(
            name,
            kind,
            version,
            node,
            memory,
            disk,
            Timestamp::from_millis(0),
        )
    }

    /// Two servers, the second with the most room, and an app.
    fn two() -> (Snapshot, App) {
        let mut data = Snapshot::empty(Timestamp::from_millis(0));
        data.cluster.nodes = vec![server("one", 8), server("two", 16)];
        let mut app = App {
            name: "shop".to_owned(),
            created: Timestamp::from_millis(0),
            processes: Vec::new(),
            releases: Vec::new(),
            live: None,
            stopped: false,
            maintenance: false,
            preview_of: None,
            windows: false,
        };
        app.ensure_web();
        data.apps.push(app.clone());
        (data, app)
    }

    #[test]
    fn an_app_runs_where_its_database_is_and_nowhere_else() {
        let (mut data, app) = two();
        let web = app.processes[0].clone();
        assert_eq!(data.place(&app, &web).unwrap(), "two", "the most room");
        let mut used = database("pg-shop", Kind::Postgres, "one");
        used.apps.push("shop".to_owned());
        data.databases.list.push(used);
        assert_eq!(data.place(&app, &web).unwrap(), "one");
        data.cluster.nodes[0].state = NodeState::Cordoned;
        let reasons = data.place(&app, &web).unwrap_err();
        assert_eq!(
            reasons_text(&reasons),
            "one takes no new containers right now; two does not have its database pg-shop, which only its own server reaches"
        );
    }

    #[test]
    fn replicas_of_a_process_are_spread_over_the_servers() {
        let (mut data, mut app) = two();
        app.processes[0].replicas = 5;
        let nodes = |data: &Snapshot, app: &App| -> Vec<String> {
            let placed = data.place_all(app).unwrap();
            placed.into_iter().map(|(_, node)| node).collect()
        };
        // The odd one goes to the server with the most room.
        assert_eq!(nodes(&data, &app), ["two", "one", "two", "one", "two"]);
        // One that is full takes no part.
        data.cluster.nodes[0].memory = app.processes[0].memory;
        assert_eq!(nodes(&data, &app), ["two", "one", "two", "two", "two"]);
        data.cluster.nodes[0].state = NodeState::Cordoned;
        assert_eq!(nodes(&data, &app), ["two"; 5]);
    }
}
