//! Updating Havn. An update here really runs: it downloads, the control
//! plane restarts (the connection to the UI goes away for twenty seconds and
//! comes back by itself), the new version proves itself, and agents follow
//! one server at a time. It can be told to fail.

use havn_ui_core::data::system::{
    AWAY_SECS, AgentAge, LastUpdate, PROVEN_AFTER_SECS, Update, agent_age,
};
use havn_ui_core::data::{Outcome, Receipt, Refusal, Why};

use crate::{Scenario, World};

/// Seconds each part of an update takes.
const DOWNLOAD_SECS: i64 = 3;
const AGENT_SECS: i64 = 4;

/// Looks whether a newer version exists.
pub fn look(world: &mut World) -> Receipt {
    let now = world.now();
    let system = &mut world.data.system;
    system.checked = Some(now);
    Receipt::note(system.newest())
}

pub fn update(world: &mut World) -> Outcome {
    let now = world.now();
    let me = world.actor.name.clone();
    let data = &mut *world.data;
    let started = (data.system).begin_update(&data.deploys, &world.system.started_by, now)?;
    world.system.started_by = me;
    world.system.link_taken = false;
    world.system.up_for = 0;
    Ok(started)
}

pub fn update_agent(world: &mut World, name: &str) -> Outcome {
    let now = world.now();
    let node = world.data.cluster.known_node(name)?;
    let system = &world.data.system;
    if system.update.is_running() {
        return Refusal::err(
            Why::Conflict,
            "Havn itself is updating, and brings every agent along. Wait for it.",
        );
    }
    if system.agent_updates.iter().any(|(node, _)| node == name) {
        return Refusal::err(
            Why::Conflict,
            format!("The agent on {name} is already being updated."),
        );
    }
    if agent_age(&node.agent_version, &system.version) == AgentAge::Current {
        return Refusal::err(
            Why::Conflict,
            format!("The agent on {name} is already on {}.", system.version),
        );
    }
    if !node.state.is_reporting() && !system.refused_agents.iter().any(|refused| refused == name) {
        return Refusal::err(
            Why::Failed,
            format!(
                "{name} is not reporting, so Havn cannot reach its agent. Run the installer of {} on the server itself.",
                system.version
            ),
        );
    }
    world.data.system.agent_updates.push((name.to_owned(), now));
    Ok(Receipt::note(format!(
        "Updating the agent on {name}. Its containers keep running."
    )))
}

/// The next server after `after` whose agent the running update should
/// bring along. Servers that cannot be reached are noted as skipped.
fn next_agent(world: &mut World, to: &str, after: Option<&str>) -> Option<String> {
    let names: Vec<String> = world
        .data
        .cluster
        .nodes
        .iter()
        .map(|node| node.name.clone())
        .collect();
    let start = after
        .and_then(|name| names.iter().position(|n| n == name))
        .map_or(0, |index| index + 1);
    for name in names.into_iter().skip(start) {
        let Some(node) = world.data.node(&name) else {
            continue;
        };
        if agent_age(&node.agent_version, to) == AgentAge::Current {
            continue;
        }
        let refused = world.data.system.refused_agents.contains(&name);
        if node.state.is_reporting() || refused {
            return Some(name);
        }
        if let Some(last) = &mut world.data.system.last_update {
            last.skipped.push((
                name.clone(),
                "was not reporting, so its agent could not be reached".to_owned(),
            ));
        }
    }
    None
}

fn set_agent_version(world: &mut World, name: &str, version: &str) {
    if let Some(node) = world
        .data
        .cluster
        .nodes
        .iter_mut()
        .find(|node| node.name == name)
    {
        node.agent_version = version.to_owned();
    }
    // A server that was refused for its old agent is heard again.
    if world
        .data
        .system
        .refused_agents
        .iter()
        .any(|refused| refused == name)
    {
        world
            .data
            .system
            .refused_agents
            .retain(|refused| refused != name);
        world.apply(Scenario::NodeReturns(name.to_owned()));
    }
}

pub fn tick(world: &mut World) {
    match world.data.system.update.clone() {
        Update::Idle => {}
        Update::Downloading { to, since } => {
            if world.since(since) >= DOWNLOAD_SECS {
                let since = world.now();
                world.data.system.update = Update::Restarting { to, since };
                world.system.up_for = 0;
            }
        }
        Update::Restarting { to, since } => {
            if world.since(since) >= AWAY_SECS {
                started_again(world, to);
            } else if world.link_up {
                take_link_down(world);
            }
        }
        Update::Proving { to, since } => {
            if world.since(since) >= PROVEN_AFTER_SECS {
                bring_agent_along(world, to, None);
            }
        }
        Update::Agents { to, node, since } => {
            if world.since(since) >= AGENT_SECS {
                set_agent_version(world, &node, &to);
                bring_agent_along(world, to, Some(&node));
            }
        }
    }
    finish_single_agents(world);
    refuse_old_agents(world);
}

/// The control plane is back: with the new version, or with the one it had.
fn started_again(world: &mut World, to: String) {
    let now = world.now();
    let fails = std::mem::take(&mut world.system.fail_next_update);
    let system = &mut world.data.system;
    system.last_update = Some(LastUpdate {
        to: to.clone(),
        at: now,
        by: world.system.started_by.clone(),
        failed: fails.then(|| {
            format!(
                "{to} did not start: its check of the database failed. {} was put back and runs as before. Nothing else changed.",
                system.version
            )
        }),
        skipped: Vec::new(),
    });
    if fails {
        system.update = Update::Idle;
    } else {
        system.version = to.clone();
        system.running_since = now;
        system.available = None;
        system.checked = Some(now);
        system.update = Update::Proving { to, since: now };
    }
    if std::mem::take(&mut world.system.link_taken) {
        world.apply(Scenario::ConnectionBack);
    }
}

/// Updates the agent on the next server after `after`, or ends the update.
fn bring_agent_along(world: &mut World, to: String, after: Option<&str>) {
    let now = world.now();
    let next = next_agent(world, &to, after);
    let system = &mut world.data.system;
    system.update = match next {
        Some(node) => Update::Agents {
            to,
            node,
            since: now,
        },
        None => {
            if let Some(last) = &mut system.last_update {
                last.at = now;
            }
            Update::Idle
        }
    };
}

/// The UI is told the restart begins before the connection goes, and gets
/// the answer to anything it just asked. An answer made in the second the
/// connection goes would never arrive, so the connection waits for a second
/// in which nothing was answered. Audited commands leave an entry; the
/// session and a check for updates are seen by what they changed.
fn take_link_down(world: &mut World) {
    let now = world.now();
    world.system.up_for += 1;
    let audited = world.data.audit.first();
    let answered_just_now = audited.is_some_and(|entry| entry.at == now)
        || format!("{:?}", world.data.session) != world.system.session_seen
        || world.data.system.checked == Some(now);
    if world.system.up_for >= 2 && !answered_just_now {
        world.system.up_for = 0;
        world.system.link_taken = true;
        world.apply(Scenario::ConnectionLost);
    }
}

/// Agents updated on their own.
fn finish_single_agents(world: &mut World) {
    let system = &world.data.system;
    let version = system.version.clone();
    let finished: Vec<String> = system
        .agent_updates
        .iter()
        .filter(|(_, since)| world.since(*since) >= AGENT_SECS)
        .map(|(node, _)| node.clone())
        .collect();
    for node in finished {
        let updates = &mut world.data.system.agent_updates;
        updates.retain(|(name, _)| *name != node);
        set_agent_version(world, &node, &version);
    }
}

/// An agent that is too old is not listened to until it is updated.
/// While Havn itself updates, agents are behind only until their turn.
fn refuse_old_agents(world: &mut World) {
    let system = &world.data.system;
    let being_updated = |name: &str| system.agent_updates.iter().any(|(node, _)| node == name);
    let nodes = world.data.cluster.nodes.iter();
    let too_old: Vec<String> = nodes
        .filter(|node| {
            !system.update.is_running()
                && node.state.is_reporting()
                && agent_age(&node.agent_version, &system.version) == AgentAge::TooOld
                && !being_updated(&node.name)
        })
        .map(|node| node.name.clone())
        .collect();
    for node in too_old {
        world.data.system.refused_agents.push(node.clone());
        world.apply(Scenario::NodeStopsReporting(node));
    }
    let data = &mut *world.data;
    let known = |name: &String| data.cluster.nodes.iter().any(|node| node.name == *name);
    data.system.refused_agents.retain(known);
}
