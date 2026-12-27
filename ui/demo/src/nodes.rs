//! Servers: what each one is made of and runs beside its containers, and
//! what can be done to one: reboot, close, empty, remove, clean up. Also
//! what can be asked about a single container: its figures over a longer
//! time, and a command run inside it.

mod commands;
mod emptying;
mod returned;
mod seed;
mod series;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use havn_types::{ByteSize, Timestamp};
use havn_ui_core::data::cluster::{Container, History, NodeState};
use havn_ui_core::data::config::Volume;
use havn_ui_core::data::nodes::{Detail, Happened};
use havn_ui_core::format;

use crate::{Scenario, World, databases};
pub use commands::exec;
pub use seed::seed;
use seed::{detail_for, new_token};

/// Seconds a server is away when it reboots.
pub const REBOOT_SECS: u64 = 20;
/// Seconds between being told to reboot and going down.
const GOES_DOWN_AFTER_SECS: u64 = 2;
/// Events kept per server, and commands kept per installation.
const KEPT: usize = 20;

/// What the simulation keeps to itself about servers.
#[derive(Clone, Debug, Default)]
pub(crate) struct Keep {
    /// Reboots under way, by server.
    reboots: BTreeMap<String, Reboot>,
    /// Servers a person closed for new containers. Kept apart from the
    /// server's state so that a silence or a reboot does not open them.
    closed: BTreeSet<String>,
    /// Servers that were silent a second ago.
    were_silent: BTreeSet<String>,
    /// Containers given up on while their server was silent.
    given_up: BTreeMap<String, Vec<Container>>,
    /// When a question was last answered.
    answered_at: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug)]
struct Reboot {
    phase: Phase,
    /// It took nothing new before, and should not after.
    stays_closed: bool,
    /// Havn itself went away with it, and the UI was told so.
    took_havn_away: bool,
}

/// Where a reboot stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Moving containers away first.
    Emptying,
    GoesDownAt(Timestamp),
    BackAt(Timestamp),
}

fn detail_mut<'a>(world: &'a mut World, node: &str) -> Option<&'a mut Detail> {
    world
        .data
        .nodes
        .details
        .iter_mut()
        .find(|detail| detail.node == node)
}

/// The volume of an app is gone, and its space is free again.
pub(crate) fn volume_deleted(world: &mut World, volume: &Volume, by: &str) {
    let size = volume.used.unwrap_or(ByteSize(0));
    commands::free_disk(world, &volume.node, size);
    note(
        world,
        &volume.node,
        format!(
            "{by} deleted the volume {}, {}.",
            volume.name,
            format::bytes(size)
        ),
    );
}

/// The names of the containers that were given up and may run still.
pub(crate) fn given_up(world: &World) -> impl Iterator<Item = &String> {
    let all = world.nodes.given_up.values().flatten();
    all.map(|container| &container.id)
}

/// Writes a line into the server's own history.
fn note(world: &mut World, node: &str, text: impl Into<String>) {
    let at = world.now();
    if let Some(detail) = detail_mut(world, node) {
        detail.log.insert(
            0,
            Happened {
                at,
                text: text.into(),
            },
        );
        detail.log.truncate(KEPT);
    }
}

fn set_state(world: &mut World, name: &str, state: NodeState) {
    if let Some(node) = world
        .data
        .cluster
        .nodes
        .iter_mut()
        .find(|node| node.name == name)
    {
        node.state = state;
    }
}

fn set_closed(world: &mut World, node: &str, closed: bool) {
    if closed {
        world.nodes.closed.insert(node.to_owned());
    } else {
        world.nodes.closed.remove(node);
    }
}

/// The reboot of `node` is over, or called off.
fn end_reboot(world: &mut World, node: &str) {
    world.data.nodes.end_emptying(node);
    world.nodes.reboots.remove(node);
    world.data.nodes.reboots.retain(|name| name != node);
}

// ---- time passing ----

pub fn tick(world: &mut World) {
    refresh(world);
    load(world);
    returned::tick(world);
    emptying::tick(world);
    commands::clean_up_when_full(world);
    reboot(world);
}

/// Brings every server's details in step with the cluster.
fn refresh(world: &mut World) {
    // Details for servers that joined, none for servers that left.
    let nodes = world.data.cluster.nodes.clone();
    world
        .data
        .nodes
        .details
        .retain(|detail| nodes.iter().any(|node| node.name == detail.node));
    let here = |name: &str| nodes.iter().any(|node| node.name == name);
    world.nodes.were_silent.retain(|name| here(name));
    world.nodes.given_up.retain(|name, _| here(name));
    for node in &nodes {
        if world.data.nodes.detail(&node.name).is_none() {
            let detail = detail_for(world, node);
            world.data.nodes.details.push(detail);
        }
    }
    for node in &nodes {
        let silent = matches!(node.state, NodeState::NotReporting { .. });
        let was_silent = world.nodes.were_silent.contains(&node.name);
        if silent && !was_silent {
            note(world, &node.name, "Stopped reporting.");
        }
        if !silent && was_silent {
            let line = returned::take_back(world, &node.name).line();
            note(
                world,
                &node.name,
                line.unwrap_or_else(|| {
                    "Reported again. Its containers carried on as before.".to_owned()
                }),
            );
        }
        if silent {
            world.nodes.were_silent.insert(node.name.clone());
        } else {
            world.nodes.were_silent.remove(&node.name);
        }
        // A server a person closed is closed again once it is back.
        let rebooting = world.data.nodes.reboots.contains(&node.name);
        let was_emptied = world.data.nodes.emptying(&node.name).is_some();
        if node.state == NodeState::Ready && !rebooting && was_emptied {
            set_state(world, &node.name, NodeState::Draining);
        } else if node.state == NodeState::Ready
            && !rebooting
            && world.nodes.closed.contains(&node.name)
        {
            set_state(world, &node.name, NodeState::Cordoned);
            note(
                world,
                &node.name,
                "Closed for new containers again, as it was before it went quiet.",
            );
        }
    }
    world.data.plan_moves();
}

/// What a program beside the containers takes: its usual share of the
/// host's own load, and the cores it uses on top of that when it runs away.
fn appetite(program: &str) -> (f64, f64) {
    match program {
        "dockerd" => (0.30, 0.0),
        "containerd" => (0.10, 0.0),
        "havn-agent" => (0.15, 0.0),
        "systemd-journald" => (0.05, 0.0),
        "havn" => (0.25, 0.0),
        "postgres" => (0.35, 0.0),
        "dockerd.exe" => (0.25, 0.0),
        "HavnAgent.exe" => (0.15, 0.0),
        "MsMpEng.exe" => (0.35, 0.0),
        "System" => (0.10, 0.0),
        "rsync" => (0.0, 2.8),
        _ => (0.0, 0.0),
    }
}

/// Once a second: the load of what runs beside the containers, per process
/// and per core.
fn load(world: &mut World) {
    let second = world.second;
    for node in world.data.cluster.nodes.clone() {
        let node = &node;
        if !node.state.is_reporting() {
            // A silent server sends nothing: its details stay as they were.
            continue;
        }

        // What runs beside the containers is part of the server's load.
        let extra: f64 = world.data.nodes.detail(&node.name).map_or(0.0, |detail| {
            let programs = detail.processes.iter();
            programs.map(|program| appetite(&program.name).1).sum()
        });
        let containers: f64 = world
            .data
            .cluster
            .on_node(&node.name)
            .filter_map(|container| container.cpu.last())
            .sum();
        let mut total = 0.0;
        if let Some(found) = world
            .data
            .cluster
            .nodes
            .iter_mut()
            .find(|other| other.name == node.name)
            && let Some(last) = found.cpu.0.back_mut()
        {
            *last = (*last + extra).min(f64::from(found.cores));
            total = *last;
        }
        let host = (total - containers - extra).max(0.05);
        let Some(detail) = detail_mut(world, &node.name) else {
            continue;
        };
        let weights: f64 = detail
            .processes
            .iter()
            .map(|process| appetite(&process.name).0)
            .sum::<f64>()
            .max(0.01);
        for process in &mut detail.processes {
            let (weight, extra) = appetite(&process.name);
            process.cpu = host * weight / weights + extra;
        }
        // The load is spread unevenly over the cores, and shifts slowly.
        let cores = detail.cores.len().max(1);
        let shares: Vec<f64> = (0..cores)
            .map(|core| 0.4 + World::noise(&format!("{}{core}", node.name), second / 5))
            .collect();
        let sum: f64 = shares.iter().sum();
        detail.cores = shares
            .into_iter()
            .map(|share| (total * share / sum).clamp(0.0, 1.0))
            .collect();
    }
}

/// Whether a command was carried out in this very moment. Cutting the
/// connection now would lose its answer.
fn just_answered(world: &World) -> bool {
    let now = world.now();
    world
        .data
        .audit
        .first()
        .is_some_and(|entry| entry.at == now)
        || world.nodes.answered_at == Some(now)
}

fn reboot(world: &mut World) {
    let now = world.now();
    for (name, reboot) in world.nodes.reboots.clone() {
        let Some(node) = world.data.node(&name).cloned() else {
            end_reboot(world, &name);
            continue;
        };
        let before_going_down = !matches!(reboot.phase, Phase::BackAt(_));
        if before_going_down && matches!(node.state, NodeState::NotReporting { .. }) {
            // It cannot be told to reboot any more.
            end_reboot(world, &name);
            note(
                world,
                &name,
                "The reboot was called off: the server stopped reporting before it went down.",
            );
            continue;
        }
        match reboot.phase {
            Phase::Emptying => {}
            Phase::GoesDownAt(at) if now.as_millis() >= at.as_millis() => {
                set_state(world, &name, NodeState::Rebooting { since: now });
                // What still runs there goes down with it.
                let ids: Vec<String> = world
                    .data
                    .cluster
                    .on_node(&name)
                    .map(|container| container.id.clone())
                    .collect();
                for id in ids {
                    world.stop_container(&id);
                }
                note(world, &name, "Went down for the reboot.");
                if let Some(reboot) = world.nodes.reboots.get_mut(&name) {
                    reboot.phase = Phase::BackAt(now.plus(Duration::from_secs(REBOOT_SECS)));
                }
            }
            Phase::BackAt(at) if now.as_millis() >= at.as_millis() => {
                let closed = reboot.stays_closed || world.nodes.closed.contains(&name);
                set_state(
                    world,
                    &name,
                    if closed {
                        NodeState::Cordoned
                    } else {
                        NodeState::Ready
                    },
                );
                let installed = detail_mut(world, &name).and_then(|detail| {
                    detail.booted = now;
                    detail.updates.take()
                });
                note(
                    world,
                    &name,
                    match installed {
                        Some(updates) => format!(
                            "Back after the reboot. {} Windows updates were installed.",
                            updates.waiting
                        ),
                        None => "Back after the reboot.".to_owned(),
                    },
                );
                end_reboot(world, &name);
                if node.control_plane {
                    world.apply(Scenario::ConnectionBack);
                }
            }
            Phase::BackAt(_) => {
                // Havn itself is on this server: nobody reaches it meanwhile.
                // Said once; "Try now" in the demo may bring it back early.
                if node.control_plane && !reboot.took_havn_away && !just_answered(world) {
                    world.apply(Scenario::ConnectionLost);
                    if let Some(reboot) = world.nodes.reboots.get_mut(&name) {
                        reboot.took_havn_away = true;
                    }
                }
            }
            Phase::GoesDownAt(_) => {}
        }
    }
}

// ---- things that can be made to happen ----

fn win_goes_silent(world: &mut World) {
    world.apply(Scenario::NodeStopsReporting("win-1".to_owned()));
}

fn win_returns(world: &mut World) {
    world.apply(Scenario::NodeReturns("win-1".to_owned()));
}

fn another_server_joins(world: &mut World) {
    joins(world, "tor-3");
}

/// Another computer than the one that was removed: nothing of that one's
/// databases and volumes is on it.
fn empty_server_takes_a_name(world: &mut World) {
    if world.data.node("tor-2").is_some() {
        return;
    }
    joins(world, "tor-2");
    if let Some(line) = world.data.looked_for_data("tor-2", |_| false, |_| false) {
        note(world, "tor-2", line);
    }
    databases::end_lost(world, "tor-2");
}

fn joins(world: &mut World, name: &str) {
    if world.data.node(name).is_some() {
        return;
    }
    let Some(mut node) = world
        .data
        .cluster
        .nodes
        .iter()
        .find(|node| !node.os.is_windows())
        .cloned()
    else {
        return;
    };
    let now = world.now();
    let version = world
        .data
        .cluster
        .nodes
        .iter()
        .find(|other| other.control_plane)
        .map(|other| other.agent_version.clone());
    node.name = name.to_owned();
    node.control_plane = false;
    node.state = NodeState::Ready;
    node.host_memory = ByteSize::gib(2);
    node.disk_used = ByteSize::gib(14);
    node.cpu = History::default();
    node.agent_version = version.unwrap_or(node.agent_version);
    world.data.cluster.nodes.push(node);
    // Its token lets no other server in.
    world.data.nodes.join = None;
    refresh(world);
    if let Some(detail) = detail_mut(world, name) {
        detail.booted = now;
        detail.log = vec![Happened {
            at: now,
            text: "Joined.".to_owned(),
        }];
    }
}

fn join_token_expires(world: &mut World) {
    let past = world.ago(2 * 3_600);
    if let Some(join) = &mut world.data.nodes.join {
        join.expires = past;
    }
}

fn copy_job_finishes(world: &mut World) {
    if let Some(detail) = detail_mut(world, "tor-1") {
        detail.processes.retain(|process| process.name != "rsync");
    }
}

fn fan_fails(world: &mut World) {
    if let Some(sensor) =
        detail_mut(world, "tor-2").and_then(|detail| detail.temperatures.first_mut())
    {
        sensor.celsius = 91.0;
    }
    note(world, "tor-2", "The processor reached 91 °C.");
}

/// Havn cleans up there by itself, unless that is switched off.
fn disk_nearly_full(world: &mut World) {
    let mut nodes = world.data.cluster.nodes.iter_mut();
    let Some(node) = nodes.find(|node| node.name == "tor-1") else {
        return;
    };
    let used = ByteSize(node.disk.bytes() / 100 * 88);
    let more = used.bytes().saturating_sub(node.disk_used.bytes());
    node.disk_used = used;
    if let Some(disk) = detail_mut(world, "tor-1").and_then(|detail| detail.disks.last_mut()) {
        disk.used = ByteSize(disk.used.bytes() + more);
    }
}

pub fn scenarios() -> crate::Switches {
    vec![
        ("win-1 stops reporting", win_goes_silent),
        ("win-1 reports again", win_returns),
        ("tor-3 joins the cluster", another_server_joins),
        (
            "An empty server joins as tor-2, which was removed",
            empty_server_takes_a_name,
        ),
        ("The join token expires", join_token_expires),
        ("The rsync on tor-1 finishes", copy_job_finishes),
        ("A fan fails on tor-2", fan_fails),
        ("The disk of tor-1 is nearly full", disk_nearly_full),
    ]
}
