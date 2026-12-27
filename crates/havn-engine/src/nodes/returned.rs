//! What a server still runs that Havn had given up, once it is back. The
//! containers that are of use serve again, and go once the others of their
//! process do without them
//! ([`Snapshot::next_to_go`](havn_ui_contract::data::Snapshot::next_to_go)).
//! If what was started in the place of one does not work, that goes instead.

use havn_ui_contract::data::cluster::Container;
use havn_ui_contract::data::nodes::{Back, words};

use super::note;
use super::standing_in::{self, StandIn, serves};
use crate::world::{Place, World};

/// Puts those containers back on the list that were given up on `server`,
/// still run there and are of use. The rest goes like any nothing wants
/// ([`crate::cluster`]).
pub(crate) fn take_back(world: &mut World, server: &str) {
    let Some(given_up) = world.servers.given_up.get(server) else {
        return;
    };
    let run_on: Vec<Container> = given_up
        .values()
        .filter(|container| !world.is_busy(server, &container.id))
        .filter(|container| {
            let there = world.seen.on(server).and_then(|all| all.get(&container.id));
            there.is_some_and(|seen| seen.running)
        })
        .cloned()
        .collect();
    for container in run_on {
        let id = container.id.clone();
        let place = Place::of(&container);
        let back = world.data.take_back(container);
        if back == Back::Unwanted {
            continue;
        }
        world.failures.remove(&place);
        if let Some(given_up) = world.servers.given_up.get_mut(server) {
            given_up.remove(&id);
        }
        world.nodes.about_mut(server).came_back.count(back);
    }
}

pub(super) fn tick(world: &mut World) {
    world.data.keep_returned();
    let back: Vec<(Container, usize)> = world
        .data
        .back_for_now()
        .map(|(container, wanted)| (container.clone(), wanted))
        .collect();
    for (container, wanted) in back {
        if let Some((why, instead)) = has_to_stay(world, &container, wanted) {
            world.data.nodes.stays(&container.id);
            note(world, &container.node, words::stays(&container.id, &why));
            if let Some(instead) = instead {
                world.stop_container(&instead);
            }
        }
    }
    let go = world.data.next_to_go(|other| serves(world, other));
    for id in go {
        world.stop_container(&id);
    }
}

/// Why `container`, which serves and whose process is to have `wanted`
/// replicas, stays after all, and the one that goes instead, if one does.
fn has_to_stay(
    world: &World,
    container: &Container,
    wanted: usize,
) -> Option<(String, Option<String>)> {
    if !serves(world, container) {
        return None;
    }
    let mut others = world.data.counted_beside(container);
    let failed = others.find_map(
        |other| match standing_in::judge(world, other, other.since) {
            StandIn::Failed(why) => Some((why, Some(other.id.clone()))),
            StandIn::Serves | StandIn::Waits | StandIn::Lost => None,
        },
    );
    let has_no_place = || {
        let is_needed = world.data.has_no_place_elsewhere(container, wanted);
        is_needed.then(|| (words::NO_ROOM_ELSEWHERE.to_owned(), None))
    };
    failed.or_else(has_no_place)
}
