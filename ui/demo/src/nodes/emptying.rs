//! Moving the containers off a server, as the engine does it: the replacement
//! of each starts on another server, and the container goes once that has
//! stayed up. Here every replacement does.

use std::time::Duration;

use havn_ui_core::data::cluster::{ContainerState, NodeState};
use havn_ui_core::data::made_like;
use havn_ui_core::data::nodes::{Move, Moving, words};

use super::{Phase, commands, note, set_closed, set_state};
use crate::World;

/// Seconds a replacement runs before the container it stands in for goes.
pub(super) const STAYS_UP_SECS: i64 = 2;

pub(super) fn begin(world: &mut World, node: &str, then_remove: bool) {
    world.data.begin_emptying(node, then_remove);
    set_state(world, node, NodeState::Draining);
}

pub(super) fn tick(world: &mut World) {
    let emptying = world.data.nodes.emptying.iter();
    let nodes: Vec<String> = emptying.map(|emptying| emptying.node.clone()).collect();
    for node in nodes {
        let state = world.data.node(&node).map(|node| node.state);
        let Some(state) = state else {
            world.data.nodes.end_emptying(&node);
            continue;
        };
        follow_up(world, &node);
        if !state.is_reporting() {
            continue;
        }
        for next in world.data.next_moves(&node) {
            start(world, &node, &next);
        }
        if world.data.is_emptied(&node) {
            finish(world, &node);
        }
    }
}

fn follow_up(world: &mut World, node: &str) {
    let moving = world.data.nodes.emptying(node);
    for one in moving.map(|e| e.moving.clone()).unwrap_or_default() {
        let there = |id: &str| {
            let container = world.data.container(id)?;
            let is_there = container.state != ContainerState::Stopping;
            is_there.then(|| (container.state, world.since(container.since)))
        };
        let goes = match (there(&one.container), there(&one.replacement)) {
            (Some(_), Some((ContainerState::Starting, _))) => continue,
            (Some(_), Some((ContainerState::Running, up))) if up < STAYS_UP_SECS => continue,
            (Some(_), Some((ContainerState::Running, _))) => Some(&one.container),
            (Some(_), Some(_)) => Some(&one.replacement),
            _ => None,
        };
        if let Some(goes) = goes {
            world.stop_container(goes);
        }
        if let Some(emptying) = world.data.nodes.emptying_mut(node) {
            emptying.moving.retain(|other| *other != one);
        }
    }
}

/// Starts the replacement of a container of `node`, made like that is.
fn start(world: &mut World, node: &str, next: &Move) {
    let (Some(container), Some(to)) = (world.data.container(&next.container), &next.to) else {
        return;
    };
    let (app, release) = (container.app.clone(), container.release);
    let process = world.data.app(&app);
    let process = process.and_then(|app| app.process(&container.process));
    let Some(process) = process.map(|process| made_like(container, process)) else {
        return;
    };
    let moving = Moving {
        container: next.container.clone(),
        replacement: world.start_container(&app, &process, release, to),
        since: world.now(),
    };
    if let Some(emptying) = world.data.nodes.emptying_mut(node) {
        emptying.moving.push(moving);
    }
}

/// Everything that can has left `node`: it reboots, is taken out, or stays
/// closed.
fn finish(world: &mut World, node: &str) {
    if world.data.may_leave(node) {
        return commands::leave(world, node);
    }
    let emptying = world.data.nodes.emptying(node);
    let removal = emptying.is_some_and(|emptying| emptying.then_remove.is_some());
    let line = world.data.emptied(node);
    world.data.nodes.end_emptying(node);
    note(world, node, line);
    if removal {
        note(world, node, words::NOT_REMOVED);
    }
    let rebooting = world.nodes.reboots.get_mut(node);
    if let Some(reboot) = rebooting.filter(|reboot| reboot.phase == Phase::Emptying) {
        reboot.phase = Phase::GoesDownAt(world.data.now.plus(Duration::from_secs(1)));
    } else {
        set_closed(world, node, true);
        set_state(world, node, NodeState::Cordoned);
    }
}
