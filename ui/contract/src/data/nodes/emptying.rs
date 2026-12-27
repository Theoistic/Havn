//! A server that is being emptied. Its containers move a few at a time: the
//! replacement of each starts on another server first, and the container goes
//! once that serves, so an app goes on answering also with one replica.

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

use super::{Data, Move};
use crate::data::Snapshot;
use crate::data::cluster::{Container, ContainerState};

/// How many containers of a server move at a time.
pub const MOVE_AT_ONCE: usize = 2;
/// How many names a line in a server's history has at most.
const MOST_NAMED: usize = 6;

/// A server whose containers are being moved away.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Emptying {
    pub node: String,
    /// Set when it is taken out of the cluster afterwards: the containers that
    /// had nowhere to go when that was asked for. They stop then. With any
    /// other one left on it, it stays.
    pub then_remove: Option<Vec<String>>,
    /// Those on their way.
    pub moving: Vec<Moving>,
    /// Those that stay because their replacement did not work, and why, which
    /// ends a sentence.
    pub failed: Vec<(String, String)>,
}

/// A container that goes once its replacement serves.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moving {
    pub container: String,
    pub replacement: String,
    pub since: Timestamp,
}

impl Data {
    /// How far emptying `node` has got, while it is being emptied.
    pub fn emptying(&self, node: &str) -> Option<&Emptying> {
        self.emptying.iter().find(|emptying| emptying.node == node)
    }

    pub fn emptying_mut(&mut self, node: &str) -> Option<&mut Emptying> {
        let mut all = self.emptying.iter_mut();
        all.find(|emptying| emptying.node == node)
    }

    /// Emptying `node` is over, or called off. A replacement that has not come
    /// up yet is one replica too many from now on.
    pub fn end_emptying(&mut self, node: &str) {
        self.emptying.retain(|emptying| emptying.node != node);
    }

    /// Whether `container` goes as soon as what stands in for it serves. Then
    /// it does not count as a replica.
    pub fn is_moving(&self, container: &str) -> bool {
        let mut moving = self.emptying.iter().flat_map(|emptying| &emptying.moving);
        moving.any(|moving| moving.container == container) || self.is_back_for_now(container)
    }
}

/// `one` or `many`, as `count` asks for.
fn plural(count: usize, one: &'static str, many: &'static str) -> &'static str {
    if count == 1 { one } else { many }
}

impl Snapshot {
    /// `node` is being emptied from now on. With `then_remove` it is taken out
    /// afterwards.
    pub fn begin_emptying(&mut self, node: &str, then_remove: bool) {
        let then_remove = then_remove.then(|| self.stuck_on(node));
        match self.nodes.emptying_mut(node) {
            Some(emptying) => emptying.then_remove = then_remove,
            None => self.nodes.emptying.push(Emptying {
                node: node.to_owned(),
                then_remove,
                moving: Vec::new(),
                failed: Vec::new(),
            }),
        }
    }

    /// Which containers of `node`, which is being emptied, start their
    /// replacement now, and where.
    pub fn next_moves(&self, node: &str) -> Vec<Move> {
        let under_way = self.nodes.emptying(node).map_or(0, |e| e.moving.len());
        let moves = self.moves_off(node).into_iter();
        let ready = moves.filter(|one| {
            let container = self.container(&one.container);
            one.to.is_some()
                && container.is_some_and(|container| self.is_of_live_release(container))
        });
        ready.take(MOVE_AT_ONCE.saturating_sub(under_way)).collect()
    }

    /// Whether everything has left `node` that can: nothing is on its way, and
    /// what is there still has nowhere to go.
    pub fn is_emptied(&self, node: &str) -> bool {
        let mut there = self.cluster.on_node(node);
        // A container of another release goes with the deploy that is under
        // way, or comes to stay.
        there.all(|c| {
            c.state != ContainerState::Stopping
                && self.is_of_live_release(c)
                && !self.nodes.is_moving(&c.id)
        }) && self.next_moves(node).is_empty()
    }

    fn is_of_live_release(&self, container: &Container) -> bool {
        let app = self.app(&container.app);
        app.is_some_and(|app| app.live == Some(container.release))
    }

    /// The containers on `node` that have nowhere to go, as things are.
    pub fn stuck_on(&self, node: &str) -> Vec<String> {
        let moves = self.moves_off(node).into_iter();
        let stuck = moves.filter(|one| one.to.is_none());
        stuck.map(|one| one.container).collect()
    }

    /// Whether `node`, which is emptied, can be taken out as it was asked:
    /// nothing is left on it but what was known to stop. A container whose
    /// replacement did not work was to go on.
    pub fn may_leave(&self, node: &str) -> bool {
        let emptying = self.nodes.emptying(node);
        let stops = emptying.and_then(|emptying| emptying.then_remove.as_ref());
        stops.is_some_and(|stops| self.cluster.on_node(node).all(|c| stops.contains(&c.id)))
    }

    /// The databases and the volumes of apps on `node`, which are not moved.
    /// Those that are lost are not there.
    pub fn stays_on(&self, node: &str) -> Vec<String> {
        let databases = self.databases.list.iter();
        let databases = databases
            .filter(|database| database.node == node && !database.lost)
            .map(|database| format!("the database {}", database.name));
        let volumes = self.config.apps.iter().flat_map(|config| {
            let volumes = config.volumes.iter();
            let volumes = volumes.filter(|volume| volume.node == node && !volume.lost);
            volumes.map(|volume| format!("the volume {} of {}", volume.name, config.app))
        });
        databases.chain(volumes).collect()
    }

    /// What is written down once `node` is emptied: what is on it still, and
    /// why.
    pub fn emptied(&self, node: &str) -> String {
        let moves = self.moves_off(node);
        let left: Vec<String> = moves
            .iter()
            .map(|one| format!("{} ({})", one.container, one.why_not))
            .collect();
        let mut line = match left.len() {
            0 => "Emptied. Nothing runs here now.".to_owned(),
            count => format!(
                "Emptied as far as possible: {count} {} could not move and still {} here: {}.",
                plural(count, "container", "containers"),
                plural(count, "runs", "run"),
                named(&left)
            ),
        };
        let stays = self.stays_on(node);
        if !stays.is_empty() {
            line.push_str(&format!(" Not moved: {}.", named(&stays)));
        }
        line
    }
}

/// A few of `names`, then how many more.
fn named(names: &[String]) -> String {
    let shown = names[..names.len().min(MOST_NAMED)].join(", ");
    match names.len().saturating_sub(MOST_NAMED) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}
