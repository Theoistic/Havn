//! Load figures: the last minute of each container's cores and memory and
//! of each server's, kept in the snapshot, and each container's figures over
//! thirteen months, kept on disk ([`crate::container_history`]).
//!
//! Container figures come from a sampler (`havn-agent`) for each server,
//! which whoever runs the engine feeds in through
//! [`crate::Engine::record_usage`]; a server's from its own operating system ([`crate::host`]). Only what was
//! measured is shown: a container without figures has an empty history,
//! never a made-up one.

use std::collections::BTreeSet;

use havn_types::ByteSize;
use havn_ui_contract::data::cluster::{ContainerState, Node};

use crate::chores::Writing;
use crate::engine::Usage;
use crate::host::HostLoad;
use crate::observe::Observation;
use crate::world::World;

pub fn tick(world: &mut World, observation: &Observation) {
    // The cores measured in containers on each server, in the order of the
    // servers. A silent one sends nothing: its figures stay where they were.
    let servers: Vec<String> = world
        .data
        .cluster
        .nodes
        .iter()
        .map(|n| n.name.clone())
        .collect();
    let measured: Vec<Option<f64>> = servers
        .iter()
        .map(|server| record(world, server, observation))
        .collect();
    crate::databases::measured(world, observation);
    let containers = world.data.cluster.containers.iter();
    let ids: BTreeSet<&str> = containers.map(|container| container.id.as_str()).collect();
    world.nodes.history.retain(|id| ids.contains(id));
    if let Some(flush) = world.nodes.history.flush_if_due(world.data.now) {
        world.nodes.writings.push(Writing::Figures(flush));
    }
    for (server, measured) in servers.iter().zip(measured) {
        if world.answers(server) {
            let reading = observation.servers.get(server);
            let load = reading.and_then(|reading| reading.report.load.as_ref());
            sum_up(world, server, measured, load);
        }
    }
}

/// Takes in the figures of the containers on `server`. Answers the cores they
/// use together, if any said.
fn record(world: &mut World, server: &str, observation: &Observation) -> Option<f64> {
    let now = world.now();
    let mut measured = None;
    let containers = world.data.cluster.containers.iter_mut();
    for container in containers.filter(|container| container.node == server) {
        if container.state != ContainerState::Running {
            continue;
        }
        let seen = world.seen.of(container);
        let usage = seen.and_then(|seen| observation.usage_of(container, seen));
        let Some(Usage { cores, memory }) = usage else {
            continue;
        };
        if let Some(cores) = cores {
            container.cpu.push(cores);
            *measured.get_or_insert(0.0) += cores;
        }
        if let Some(memory) = memory {
            container.memory.push(memory);
        }
        world
            .nodes
            .history
            .record(&container.id, now, cores, memory);
    }
    measured
}

/// What `server` as a whole uses, by its operating system's own count, or by
/// what was `measured` in its containers.
fn sum_up(world: &mut World, server: &str, measured: Option<f64>, load: Option<&HostLoad>) {
    let cluster = &mut world.data.cluster;
    // What containers hold now, measured or last measured.
    let running = cluster
        .containers
        .iter()
        .filter(|container| container.node == server && container.state == ContainerState::Running);
    let in_containers: f64 = running
        .map(|container| container.memory.last().unwrap_or(0.0))
        .sum();
    let Some(node) = cluster.nodes.iter_mut().find(|node| node.name == server) else {
        return;
    };
    // A host that did not say how many cores it has is not capped.
    let cap = |cores: f64| {
        let most = f64::from(node.cores);
        if most > 0.0 { cores.min(most) } else { cores }
    };
    match load.filter(|load| shares_the_host(node, load)) {
        // The host's own count: containers and everything else together.
        Some(load) => {
            node.cpu.push(cap(load.cores_in_use()));
            // Of a database only what it was promised counts, not also what
            // it holds of that.
            let in_databases = world.data.databases.used_on(server) as f64;
            let outside = load.memory_used.bytes() as f64 - in_containers - in_databases;
            node.host_memory = ByteSize(outside.max(0.0) as u64);
        }
        // Without the host, the containers are all that is known.
        None => {
            if let Some(cores) = measured {
                node.cpu.push(cap(cores));
            }
            node.host_memory = ByteSize(0);
        }
    }
}

/// Whether the containers run on the host itself, so that its programs
/// take from what they can use. Not when the engine runs in a virtual
/// machine (Docker Desktop) or is the mock: the host's load says nothing
/// about the room containers have there, and counting it would leave no
/// room at all.
fn shares_the_host(node: &Node, load: &HostLoad) -> bool {
    let (engine, host) = (node.memory.bytes() as f64, load.memory_total.bytes() as f64);
    load.cores.len() == node.cores as usize && host > 0.0 && (engine - host).abs() <= host * 0.1
}
