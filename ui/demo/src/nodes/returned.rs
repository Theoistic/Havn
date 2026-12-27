//! What a server still runs that was given up, once it is back, as the engine
//! does it: it serves again until the others do without it. Here what was
//! started in its place always works, if it had room.

use havn_ui_core::data::cluster::{Container, ContainerState};
use havn_ui_core::data::nodes::words;

use super::emptying::STAYS_UP_SECS;
use super::note;
use crate::World;

/// Takes in what `node`, which is back, runs still. Answers what became of
/// that.
pub(super) fn take_back(world: &mut World, node: &str) -> words::CameBack {
    let mut came_back = words::CameBack::default();
    let now = world.now();
    for container in world.nodes.given_up.remove(node).unwrap_or_default() {
        came_back.count(world.data.take_back(Container {
            state: ContainerState::Running,
            since: now,
            ..container
        }));
    }
    came_back
}

pub(super) fn tick(world: &mut World) {
    world.data.keep_returned();
    let needed: Vec<(String, String)> = world
        .data
        .back_for_now()
        .filter(|(container, wanted)| world.data.has_no_place_elsewhere(container, *wanted))
        .map(|(container, _)| (container.id.clone(), container.node.clone()))
        .collect();
    for (id, node) in needed {
        world.data.nodes.stays(&id);
        note(world, &node, words::stays(&id, words::NO_ROOM_ELSEWHERE));
    }
    let go = world.data.next_to_go(|other| {
        other.state == ContainerState::Running && world.since(other.since) >= STAYS_UP_SECS
    });
    for id in go {
        world.stop_container(&id);
    }
}
