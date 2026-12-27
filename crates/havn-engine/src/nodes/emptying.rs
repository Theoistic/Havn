//! Moving the containers off a server, a few at a time, with the apps going
//! on: the replacement of each is started on another server, and the
//! container is stopped once that has stayed up. Which go next, and where, is
//! said by the contract
//! ([`Snapshot::next_moves`](havn_ui_contract::data::Snapshot::next_moves)).
//!
//! How far it has got is part of the state, so it goes on after a restart of
//! Havn and after a silence of the server.

use havn_ui_contract::data::cluster::{ContainerState, NodeState};
use havn_ui_contract::data::made_like;
use havn_ui_contract::data::nodes::{Move, Moving, words};

use super::commands::set_state;
use super::standing_in::{self, StandIn};
use super::{leaving, note};
use crate::databases;
use crate::world::World;

/// Begins to empty `node`, which takes nothing new from now on. With
/// `then_remove` it is taken out afterwards.
pub(super) fn begin(world: &mut World, node: &str, then_remove: bool) {
    world.data.begin_emptying(node, then_remove);
    set_state(world, node, NodeState::Draining);
    world.servers.closed.insert(node.to_owned());
}

/// Emptying `node` is over, or called off. A replacement that has not come up
/// yet is one replica too many from now on, and goes.
pub(super) fn end(world: &mut World, node: &str) {
    world.data.nodes.end_emptying(node);
    databases::keep(world, node);
}

pub(super) fn tick(world: &mut World) {
    let emptying = world.data.nodes.emptying.iter();
    let nodes: Vec<String> = emptying.map(|emptying| emptying.node.clone()).collect();
    for node in nodes {
        if !world.data.cluster.nodes.iter().any(|one| one.name == node) {
            end(world, &node);
            continue;
        }
        follow_up(world, &node);
        // One that is silent goes on once it is back.
        if !world.answers(&node) {
            continue;
        }
        for next in world.data.next_moves(&node) {
            start(world, &node, &next);
        }
        if world.data.is_emptied(&node) && !world.data.just_gone_quiet().is_some() {
            finish(world, &node);
        }
    }
}

/// What has become of a container that is on its way.
enum Became {
    /// Its replacement is not up yet.
    Waits,
    /// Its replacement serves, so it can go.
    Replaced,
    /// It, or its replacement, went for another reason, such as a deploy.
    Settled,
    /// Nothing is known of the replacement any more.
    Lost,
    /// The replacement does not work, for this reason.
    Failed(String),
}

fn follow_up(world: &mut World, node: &str) {
    let Some(emptying) = world.data.nodes.emptying(node) else {
        return;
    };
    for moving in emptying.moving.clone() {
        let became = became(world, &moving);
        if matches!(became, Became::Waits) {
            continue;
        }
        if let Some(emptying) = world.data.nodes.emptying_mut(node) {
            emptying.moving.retain(|one| *one != moving);
        }
        match became {
            Became::Waits | Became::Settled => {}
            Became::Replaced => world.stop_container(&moving.container),
            Became::Lost => world.stop_container(&moving.replacement),
            Became::Failed(why) => {
                world.stop_container(&moving.replacement);
                note(
                    world,
                    node,
                    format!("{} stays here: {why}.", moving.container),
                );
                if let Some(emptying) = world.data.nodes.emptying_mut(node) {
                    emptying.failed.push((moving.container, why));
                }
            }
        }
    }
}

fn became(world: &World, moving: &Moving) -> Became {
    let there = |id: &str| {
        let container = world.data.container(id);
        container.filter(|container| container.state != ContainerState::Stopping)
    };
    let (Some(_), Some(new)) = (there(&moving.container), there(&moving.replacement)) else {
        return Became::Settled;
    };
    match standing_in::judge(world, new, moving.since) {
        StandIn::Serves => Became::Replaced,
        StandIn::Waits => Became::Waits,
        StandIn::Lost => Became::Lost,
        StandIn::Failed(why) => Became::Failed(why),
    }
}

/// Starts the replacement of a container of `node`, made like that is.
fn start(world: &mut World, node: &str, next: &Move) {
    let (Some(container), Some(to)) = (world.data.container(&next.container), &next.to) else {
        return;
    };
    let (app, release) = (container.app.clone(), container.release);
    let process = world
        .data
        .app(&app)
        .and_then(|app| app.process(&container.process));
    let Some(process) = process.map(|process| made_like(container, process)) else {
        return;
    };
    let Some(image) = world.image_of(&app, release) else {
        return;
    };
    let replacement = world.start_container(&app, &process, release, &image, to);
    let moving = Moving {
        container: next.container.clone(),
        replacement,
        since: world.now(),
    };
    if let Some(emptying) = world.data.nodes.emptying_mut(node) {
        emptying.moving.push(moving);
    }
}

/// Everything that can has left `node`.
fn finish(world: &mut World, node: &str) {
    if world.data.may_leave(node) {
        return leaving::leave(world, node);
    }
    let removal = world.data.nodes.emptying(node);
    let removal = removal.is_some_and(|emptying| emptying.then_remove.is_some());
    let line = world.data.emptied(node);
    end(world, node);
    set_state(world, node, NodeState::Cordoned);
    note(world, node, line);
    if removal {
        note(world, node, words::NOT_REMOVED);
    }
}
