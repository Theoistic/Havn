//! Servers that are taken out of the cluster, and silent ones Havn stops
//! counting on.
//!
//! What a silent server runs cannot be stopped. Havn remembers which
//! containers it gave up there, so that no other gets the name of one of them,
//! and looks at them again should the server come back, also when it joins
//! again ([`super::returned`]).
//!
//! The databases and the volumes of apps on a server that is removed stay on
//! its disks and on record. They are looked for when a server joins under the
//! same name ([`super::left_here`]).

use std::collections::BTreeSet;

use havn_ui_contract::data::cluster::{Container, History};
use havn_ui_contract::data::nodes::words;
use havn_ui_contract::data::{Outcome, audit};

use super::{emptying, list_details, note};
use crate::observe::Listed;
use crate::world::World;
use crate::{builds, cluster, databases, volumes, work};

/// Takes `node` out of the cluster: at once when it is silent or has nothing
/// on it, and else after moving away what it runs.
pub(super) fn remove(world: &mut World, node: &str) -> Outcome {
    let by = world.actor.name.clone();
    if world.answers(node) && !is_at_rest(world, node) {
        emptying::begin(world, node, true);
        note(world, node, format!("Removing asked for by {by}."));
        return Ok(words::leaving(node));
    }
    let ran = take_out(world, node);
    Ok(words::removed(node, ran))
}

/// Whether nothing of an app or a database runs on `node`.
fn is_at_rest(world: &World, node: &str) -> bool {
    let mut databases = world.data.databases.list.iter();
    world.data.cluster.on_node(node).next().is_none()
        && !databases.any(|database| database.node == node)
        && !is_working(world, node)
}

/// Whether something is under way on `node` that is to end by itself.
fn is_working(world: &World, node: &str) -> bool {
    world.work.runs_on(node)
        || volumes::work_on(world, node)
        || world.scans.runs_on(node)
        || builds::is_needed(world, node)
}

/// What could go has left `node`, which is to be removed: the rest stops, and
/// then it is taken out. What is under way there ends first.
pub(super) fn leave(world: &mut World, node: &str) {
    let on_it = world.data.cluster.on_node(node);
    let left: Vec<String> = on_it.map(|container| container.id.clone()).collect();
    for id in &left {
        world.stop_container(id);
    }
    if left.is_empty() && !is_working(world, node) && databases::let_go(world, node) {
        let stays = world.data.stays_on(node);
        take_out(world, node);
        let detail = if stays.is_empty() {
            "Nothing was left on it.".to_owned()
        } else {
            format!("Left on its disks: {}.", stays.join(", "))
        };
        world.audit("remove_node", node, audit::Result::Succeeded, &detail);
    }
}

/// Takes `node` out of the cluster now, and answers how many containers were
/// on it. Its credential opens nothing from here on.
fn take_out(world: &mut World, node: &str) -> usize {
    let ran = forget_containers(world, |container| container.node == node, node);
    work::server_removed(world, node);
    databases::server_removed(world, node);
    world.forget_server(node);
    emptying::end(world, node);
    world.servers.joined.remove(node);
    world.servers.closed.remove(node);
    world.servers.removed.insert(node.to_owned());
    cluster::list_servers(world);
    list_details(world);
    ran
}

/// Stops counting on what the silent `node` ran and has room elsewhere, and
/// waiting for what was to end there. The replacements are started like any
/// replica that is missing.
pub(super) fn give_up(world: &mut World, node: &str) -> Outcome {
    let moves = world.data.moves_off(node);
    let stay = moves.iter().filter(|one| one.to.is_none()).count();
    let go: BTreeSet<String> = moves
        .into_iter()
        .filter(|one| one.to.is_some())
        .map(|one| one.container)
        .collect();
    let gone = forget_containers(world, |container| go.contains(&container.id), node);
    let ended = work::give_up(world, node);
    let by = world.actor.name.clone();
    note(world, node, words::given_up(&by, gone, ended));
    Ok(words::gave_up(node, gone, stay, ended))
}

/// Takes the containers that `go` off the list and remembers that `node` may
/// have them still. Answers how many those are.
fn forget_containers(world: &mut World, go: impl Fn(&Container) -> bool, node: &str) -> usize {
    let containers = &mut world.data.cluster.containers;
    let gone: Vec<(String, Container)> = containers
        .extract_if(.., |container| go(container))
        .map(|container| {
            // Its figures are kept elsewhere.
            let (cpu, memory) = (History::default(), History::default());
            let kept = Container {
                cpu,
                memory,
                ..container
            };
            (kept.id.clone(), kept)
        })
        .collect();
    let count = gone.len();
    world.data.keep_returned();
    if count > 0 {
        let given_up = world.servers.given_up.entry(node.to_owned());
        given_up.or_default().extend(gone);
    }
    count
}

/// `node` said what it has: how many of those are containers Havn had given
/// up and nothing wants. They are being removed ([`crate::cluster`]), and
/// forgotten once they are gone.
pub(super) fn still_has(world: &mut World, node: &str, listed: &Listed) -> usize {
    let Some(given_up) = world.servers.given_up.get_mut(node) else {
        return 0;
    };
    given_up.retain(|id, _| listed.containers.contains_key(id));
    let count = given_up.len();
    if count == 0 {
        world.servers.given_up.remove(node);
    }
    count
}

/// Forgets the names of removed servers that nothing is on record of.
pub(super) fn forget_removed(world: &mut World) {
    let databases = &world.data.databases.list;
    let config = &world.data.config;
    world.servers.removed.retain(|name| {
        databases.iter().any(|database| database.node == *name)
            || config.volumes().any(|volume| volume.node == *name)
    });
}
