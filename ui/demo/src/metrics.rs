//! Made-up load. Every container gets a steady level of its own with a
//! slow wave and some jitter on top, the same on every run.

use havn_ui_core::data::cluster::{Container, ContainerState};

use crate::World;

/// Cores and bytes a container uses at `moment`, as shares of its limits.
fn level(world: &World, container: &Container, moment: u64) -> (f64, f64) {
    if container.state != ContainerState::Running {
        // Starting or stopping: barely anything.
        return (0.02, 0.10);
    }
    let id = container.id.as_str();
    let wave = |period: f64, key: &str| {
        (moment as f64 / period + World::noise(key, 0) * std::f64::consts::TAU).sin()
    };
    let mut cpu =
        0.15 + 0.45 * World::noise(id, 1) + 0.12 * wave(17.0, id) + 0.08 * World::noise(id, moment);
    let mut memory = 0.35 + 0.35 * World::noise(id, 2) + 0.03 * wave(41.0, id);

    if world.spike.as_deref() == Some(container.app.as_str()) {
        cpu = 0.92 + 0.08 * World::noise(id, moment);
    }
    if world
        .flaky
        .iter()
        .any(|(app, process)| *app == container.app && *process == container.process)
    {
        // Climbs to the limit, is killed, starts again.
        let lived = (world.since(container.since).max(0) as f64
            / crate::apps::FLAKY_LIFE_SECS as f64)
            .min(1.0);
        memory = 0.70 + 0.30 * lived;
    }
    (cpu.clamp(0.0, 1.0), memory.clamp(0.0, 1.0))
}

fn record(world: &mut World, moment: u64) {
    let levels: Vec<(f64, f64)> = world
        .data
        .cluster
        .containers
        .iter()
        .map(|container| level(world, container, moment))
        .collect();
    let silent: Vec<String> = world
        .data
        .cluster
        .nodes
        .iter()
        .filter(|node| !node.state.is_reporting())
        .map(|node| node.name.clone())
        .collect();

    let mut per_node: Vec<(String, f64)> = world
        .data
        .cluster
        .nodes
        .iter()
        .map(|node| (node.name.clone(), 0.0))
        .collect();
    for (container, (cpu, memory)) in world.data.cluster.containers.iter_mut().zip(levels) {
        // A silent server sends nothing: its figures stay where they were.
        if silent.contains(&container.node) || container.state == ContainerState::Unknown {
            continue;
        }
        let cores = cpu * container.cpu_limit;
        container.cpu.push(cores);
        container
            .memory
            .push(memory * container.memory_limit.bytes() as f64);
        if let Some((_, total)) = per_node
            .iter_mut()
            .find(|(name, _)| *name == container.node)
        {
            *total += cores;
        }
    }
    for node in &mut world.data.cluster.nodes {
        if silent.contains(&node.name) {
            continue;
        }
        let containers = per_node
            .iter()
            .find(|(name, _)| *name == node.name)
            .map_or(0.0, |(_, total)| *total);
        let host = 0.3 + 0.3 * World::noise(&node.name, moment);
        node.cpu
            .push((containers + host).min(f64::from(node.cores)));
    }
}

pub fn tick(world: &mut World) {
    record(world, world.second + WARM_UP);
}

const WARM_UP: u64 = 60;

/// Fills a minute of history, as if the world had been running.
pub fn warm_up(world: &mut World) {
    for moment in 0..WARM_UP {
        record(world, moment);
    }
}
