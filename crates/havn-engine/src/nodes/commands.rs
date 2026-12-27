//! What a person can do with the server and ask about a container. What
//! stands in the way is said by [`check`], the same as in the simulation;
//! what this version cannot do at all is refused here.

use havn_types::Timestamp;
use havn_ui_contract::data::cluster::NodeState;
use havn_ui_contract::data::nodes::{Cmd, Range, check, words};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};

use super::{cleaning, detail_mut, emptying, joining, leaving, note, series};
use crate::chores::Chore;
use crate::world::World;

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    check(&world.data, &command)?;
    let outcome = carry_out(world, command);
    // Whoever asks next is not to be told what held before it.
    world.data.plan_moves();
    outcome
}

/// What this version cannot do at all.
pub fn impossible(command: &Cmd) -> Option<Refusal> {
    match command {
        Cmd::Reboot { node, .. } => Some(no_reboot(node)),
        Cmd::StartService { node, service } => Some(no_services(node, service)),
        _ => None,
    }
}

fn no_reboot(node: &str) -> Refusal {
    Refusal::new(
        Why::Refused,
        format!(
            "Havn cannot reboot {node} itself yet. Reboot it from its console; Havn notices when it is back."
        ),
    )
}

fn no_services(node: &str, service: &str) -> Refusal {
    Refusal::new(
        Why::Refused,
        format!(
            "Havn does not start operating-system services yet. Start {service} on {node} itself."
        ),
    )
}

fn carry_out(world: &mut World, command: Cmd) -> Outcome {
    match command {
        Cmd::Reboot { node, .. } => Err(no_reboot(&node)),
        Cmd::StartService { node, service } => Err(no_services(&node, &service)),
        Cmd::Empty { node } => empty(world, &node),
        Cmd::Remove { node } => leaving::remove(world, &node),
        Cmd::GiveUpOn { node } => leaving::give_up(world, &node),
        Cmd::NewJoinToken => joining::new_token(world),
        Cmd::Close { node } => close(world, &node),
        Cmd::Open { node } => open(world, &node),
        Cmd::CleanUp { node, kind } => cleaning::by_hand(world, &node, kind),
        Cmd::SetCleaning(setting) => cleaning::set(world, setting),
        Cmd::DeleteVolume { node, volume } => delete_volume(world, &node, &volume),
        Cmd::LoadSeries {
            container,
            range,
            end,
        } => load_series(world, &container, range, end),
        Cmd::Run { container, command } => run(world, container, command.trim()),
    }
}

fn close(world: &mut World, node: &str) -> Outcome {
    set_state(world, node, NodeState::Cordoned);
    world.servers.closed.insert(node.to_owned());
    let line = format!("Closed for new containers by {}.", world.actor.name);
    note(world, node, line);
    Ok(Receipt::note(format!(
        "{node} takes no new containers. What runs there keeps running."
    )))
}

fn empty(world: &mut World, node: &str) -> Outcome {
    emptying::begin(world, node, false);
    let line = format!("Emptying started by {}.", world.actor.name);
    note(world, node, line);
    Ok(words::emptying(node))
}

fn open(world: &mut World, node: &str) -> Outcome {
    emptying::end(world, node);
    set_state(world, node, NodeState::Ready);
    world.servers.closed.remove(node);
    let line = format!("Opened for new containers by {}.", world.actor.name);
    note(world, node, line);
    Ok(Receipt::note(format!("{node} takes new containers again.")))
}

pub(super) fn set_state(world: &mut World, name: &str, state: NodeState) {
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

fn delete_volume(world: &mut World, node: &str, volume: &str) -> Outcome {
    let by = world.actor.name.clone();
    if let Some(detail) = detail_mut(world, node)
        && let Some(position) = detail.volumes.iter().position(|one| one.name == volume)
    {
        let found = detail.volumes.remove(position);
        let chore = Chore::DeleteVolume {
            name: found.name,
            size: found.size.unwrap_or_default(),
            by,
        };
        world.nodes.ask(node, chore);
        world.nodes.ask(node, Chore::Survey);
    }
    Ok(Receipt::note(format!(
        "Deleting the volume {volume}. Its data is gone for good."
    )))
}

fn load_series(world: &mut World, container: &str, range: Range, end: Timestamp) -> Outcome {
    if let Some(container) = world.data.container(container) {
        let answer = series::answer(world, container, range, end);
        world.nodes.series.insert(world.viewer(), answer);
    }
    Ok(Receipt::silent())
}

fn run(world: &mut World, container: String, command: &str) -> Outcome {
    let node = world.data.container(&container).map(|c| c.node.clone());
    let node = node.unwrap_or_default();
    if !world.nodes.about(&node).caps.exec {
        return Refusal::err(
            Why::Refused,
            "This container engine cannot run commands inside containers.",
        );
    }
    let Some(runtime_id) = world.seen(&container).map(|seen| seen.runtime_id.clone()) else {
        return Refusal::err(
            Why::Failed,
            "The container engine did not answer, so nothing can be run right now.",
        );
    };
    let found = world.data.container(&container);
    let windows = found
        .and_then(|found| world.data.app(&found.app))
        .is_some_and(|app| app.windows);
    let shell: &[&str] = if windows {
        &["cmd", "/S", "/C"]
    } else {
        &["sh", "-c"]
    };
    let argv = shell.iter().chain([&command]).map(|&part| part.to_owned());
    let chore = Chore::Run {
        container,
        runtime_id,
        line: command.to_owned(),
        argv: argv.collect(),
        by: world.actor.name.clone(),
        at: world.now(),
    };
    world.nodes.ask(&node, chore);
    Ok(Receipt::silent())
}
