//! What a person can do with a server and ask about a container. What
//! stands in the way is said by [`check`], the same as on a real server;
//! what only the simulation can do has its own refusals here.

use std::time::Duration;

use havn_types::{ByteSize, Timestamp};
use havn_ui_core::clock;
use havn_ui_core::data::cluster::{Container, NodeState};
use havn_ui_core::data::nodes::{
    Cmd, Junk, Leftover, Ran, Range, ServiceState, check, not_mid_deploy, words,
};
use havn_ui_core::data::{Outcome, Receipt, Refusal, Why};
use havn_ui_core::format;

use super::{
    GOES_DOWN_AFTER_SECS, KEPT, Phase, REBOOT_SECS, Reboot, detail_mut, emptying, new_token, note,
    refresh, series, set_closed, set_state,
};
use crate::World;

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    if let Cmd::LoadSeries { .. } = command {
        world.nodes.answered_at = Some(world.now());
    }
    check(&world.data, &command)?;
    let outcome = carry_out(world, command);
    world.data.plan_moves();
    outcome
}

fn carry_out(world: &mut World, command: Cmd) -> Outcome {
    let who = world.actor.name.clone();
    match command {
        Cmd::Reboot { node, empty_first } => reboot(world, &node, empty_first, &who),
        Cmd::Close { node } => {
            set_state(world, &node, NodeState::Cordoned);
            set_closed(world, &node, true);
            note(world, &node, format!("Closed for new containers by {who}."));
            Ok(Receipt::note(format!(
                "{node} takes no new containers. What runs there keeps running."
            )))
        }
        Cmd::Open { node } => {
            world.data.nodes.end_emptying(&node);
            set_state(world, &node, NodeState::Ready);
            set_closed(world, &node, false);
            note(world, &node, format!("Opened for new containers by {who}."));
            Ok(Receipt::note(format!("{node} takes new containers again.")))
        }
        Cmd::Empty { node } => {
            emptying::begin(world, &node, false);
            note(world, &node, format!("Emptying started by {who}."));
            Ok(words::emptying(&node))
        }
        Cmd::Remove { node } => remove(world, &node, &who),
        Cmd::GiveUpOn { node } => give_up(world, &node, &who),
        Cmd::CleanUp { node, kind } => clean_up(world, &node, kind, &who),
        Cmd::SetCleaning(cleaning) => {
            world.data.nodes.cleaning = cleaning;
            Ok(cleaning.saved())
        }
        Cmd::DeleteVolume { node, volume } => delete_volume(world, &node, &volume, &who),
        Cmd::StartService { node, service } => start_service(world, &node, &service, &who),
        Cmd::NewJoinToken => {
            world.data.nodes.join = Some(new_token(world));
            Ok(Receipt::note(
                "New join token made. It lets one server in, once, within a day.",
            ))
        }
        Cmd::LoadSeries {
            container,
            range,
            end,
        } => load_series(world, &container, range, end),
        Cmd::Run { container, command } => run(world, &container, command.trim(), who),
    }
}

fn reboot(world: &mut World, node: &str, empty_first: bool, who: &str) -> Outcome {
    let state = world.data.node(node).map(|node| node.state);
    if matches!(state, Some(NodeState::Rebooting { .. })) {
        return Refusal::err(Why::Conflict, format!("{node} is already rebooting."));
    }
    if matches!(state, Some(NodeState::NotReporting { .. })) {
        return Refusal::err(
            Why::Refused,
            format!(
                "{node} is not reporting, so it cannot be told to reboot. Use the console of whoever hosts it."
            ),
        );
    }
    if world.data.nodes.reboots.iter().any(|name| name == node) {
        return Refusal::err(
            Why::Conflict,
            format!("A reboot of {node} is already under way."),
        );
    }
    not_mid_deploy(&world.data, node)?;

    let runs_havn = world.data.node(node).is_some_and(|node| node.control_plane);
    let phase = if empty_first {
        emptying::begin(world, node, false);
        Phase::Emptying
    } else {
        Phase::GoesDownAt(world.now().plus(Duration::from_secs(GOES_DOWN_AFTER_SECS)))
    };
    world.data.nodes.reboots.push(node.to_owned());
    world.nodes.reboots.insert(
        node.to_owned(),
        Reboot {
            phase,
            stays_closed: state == Some(NodeState::Cordoned),
            took_havn_away: false,
        },
    );
    let first = if empty_first {
        ", emptying it first"
    } else {
        ""
    };
    note(world, node, format!("Reboot asked for by {who}{first}."));
    Ok(Receipt::note(if empty_first {
        format!("Moving containers off {node}. It reboots when that is done.")
    } else if runs_havn {
        format!(
            "Rebooting {node}. Havn is away for about {REBOOT_SECS} seconds; apps on other servers keep running."
        )
    } else {
        format!("Rebooting {node}. It is back in about {REBOOT_SECS} seconds.")
    }))
}

fn remove(world: &mut World, node: &str, who: &str) -> Outcome {
    let reports = world.data.node(node);
    let reports = reports.is_some_and(|node| node.state.is_reporting());
    if reports && world.data.cluster.on_node(node).next().is_some() {
        emptying::begin(world, node, true);
        note(world, node, format!("Removing asked for by {who}."));
        return Ok(words::leaving(node));
    }
    let ran = take_out(world, node);
    Ok(words::removed(node, ran))
}

/// What could go has left `node`, which is to be removed: the rest stops, and
/// then it is taken out.
pub(super) fn leave(world: &mut World, node: &str) {
    let on_it = world.data.cluster.on_node(node);
    let left: Vec<String> = on_it.map(|container| container.id.clone()).collect();
    for id in &left {
        world.stop_container(id);
    }
    if left.is_empty() {
        take_out(world, node);
    }
}

/// Takes `node` out of the cluster now, and answers how many containers were
/// on it.
fn take_out(world: &mut World, node: &str) -> usize {
    set_closed(world, node, false);
    world.data.nodes.end_emptying(node);
    let cluster = &mut world.data.cluster;
    let before = cluster.containers.len();
    cluster.nodes.retain(|other| other.name != node);
    cluster
        .containers
        .retain(|container| container.node != node);
    let ran = before - cluster.containers.len();
    refresh(world);
    ran
}

fn give_up(world: &mut World, node: &str, who: &str) -> Outcome {
    let detail = world.data.nodes.detail(node);
    let moves = detail.map(|d| d.moves.as_slice()).unwrap_or_default();
    let movable: Vec<String> = moves
        .iter()
        .filter(|m| m.to.is_some())
        .map(|m| m.container.clone())
        .collect();
    let (go, stay) = (movable.len(), moves.len() - movable.len());
    // Havn stops counting on them; the reconciler starts the replacements
    // at the next second.
    let containers = &mut world.data.cluster.containers;
    let gone: Vec<Container> = containers
        .extract_if(.., |container| movable.contains(&container.id))
        .collect();
    let given_up = world.nodes.given_up.entry(node.to_owned());
    given_up.or_default().extend(gone);
    let ended = crate::work::give_up(world, node);
    note(world, node, words::given_up(who, go, ended));
    Ok(words::gave_up(node, go, stay, ended))
}

/// Cleans up each server whose disk is too full, as Havn does by itself.
pub(super) fn clean_up_when_full(world: &mut World) {
    for node in world.data.cluster.nodes.clone() {
        let Some(percent) = world.data.nodes.cleaning.is_due(&node) else {
            continue;
        };
        for kind in Junk::ALL {
            let detail = world.data.nodes.detail(&node.name);
            let leftover = detail.and_then(|detail| detail.leftover(kind));
            if leftover.is_some_and(|leftover| !leftover.items.is_empty()) {
                let who = format!("The disk was {percent}% full, so Havn");
                // It is told in the server's history, and nobody waits for it.
                let _ = clean_up(world, &node.name, kind, &who);
            }
        }
    }
}

fn clean_up(world: &mut World, node: &str, kind: Junk, who: &str) -> Outcome {
    let mut freed = ByteSize(0);
    let mut gone = Vec::new();
    let detail = detail_mut(world, node);
    let found = detail.and_then(|d| d.leftovers.iter_mut().find(|l| l.kind == kind));
    if let Some(leftover) = found {
        freed = Leftover::size(leftover);
        gone = std::mem::take(&mut leftover.items);
    }
    let built = gone
        .iter()
        .map(|(name, _)| format!("registry.havn.internal/{name}"));
    let built: Vec<String> = built.collect();
    let releases = world.data.apps.iter_mut().flat_map(|app| &mut app.releases);
    for release in releases.filter(|release| built.contains(&release.image)) {
        release.image_removed = true;
    }
    free_disk(world, node, freed);
    let what = format!(
        "{} of {}",
        format::bytes(freed),
        kind.label().to_lowercase()
    );
    note(world, node, format!("{who} removed {what}."));
    Ok(Receipt::note(format!("Removed {what} from {node}.")))
}

fn delete_volume(world: &mut World, node: &str, volume: &str, who: &str) -> Outcome {
    let mut size = ByteSize(0);
    if let Some(detail) = detail_mut(world, node)
        && let Some(position) = detail.volumes.iter().position(|one| one.name == volume)
    {
        size = detail.volumes.remove(position).size.unwrap_or_default();
    }
    free_disk(world, node, size);
    let size = format::bytes(size);
    note(
        world,
        node,
        format!("{who} deleted the volume {volume}, {size}."),
    );
    Ok(Receipt::note(format!(
        "Deleted the volume {volume}. Its {size} are gone for good."
    )))
}

fn start_service(world: &mut World, node: &str, service: &str, who: &str) -> Outcome {
    let now = world.now();
    if world
        .data
        .node(node)
        .is_some_and(|node| !node.state.is_reporting())
    {
        return Refusal::err(
            Why::Refused,
            format!("{node} is not reporting, so its services cannot be started from here."),
        );
    }
    let Some(found) = detail_mut(world, node)
        .and_then(|detail| detail.services.iter_mut().find(|s| s.name == service))
    else {
        return Refusal::err(
            Why::Missing,
            format!("{node} has no service called {service}."),
        );
    };
    if found.state == ServiceState::Running {
        return Refusal::err(
            Why::Conflict,
            format!("{service} is already running on {node}."),
        );
    }
    found.state = ServiceState::Running;
    found.since = now;
    note(
        world,
        node,
        format!("{who} started the service {service} again."),
    );
    Ok(Receipt::note(format!(
        "{service} is running again on {node}."
    )))
}

fn load_series(world: &mut World, container: &str, range: Range, end: Timestamp) -> Outcome {
    if let Some(container) = world.data.container(container) {
        world.data.nodes.series = Some(series::answer(world, container, range, end));
    }
    Ok(Receipt::silent())
}

fn run(world: &mut World, container: &str, command: &str, by: String) -> Outcome {
    if let Some(found) = world.data.container(container) {
        let (output, exit) = output(world, found, command);
        let ran = Ran {
            container: container.to_owned(),
            command: command.to_owned(),
            output,
            exit,
            at: world.now(),
            by,
        };
        world.data.nodes.ran.insert(0, ran);
        world.data.nodes.ran.truncate(KEPT);
    }
    Ok(Receipt::silent())
}

/// Gives back disk space on the server and on the disk that holds images.
pub(super) fn free_disk(world: &mut World, name: &str, freed: ByteSize) {
    if let Some(node) = world
        .data
        .cluster
        .nodes
        .iter_mut()
        .find(|node| node.name == name)
    {
        node.disk_used = ByteSize(node.disk_used.bytes().saturating_sub(freed.bytes()));
    }
    if let Some(disk) = detail_mut(world, name).and_then(|detail| detail.disks.last_mut()) {
        disk.used = ByteSize(disk.used.bytes().saturating_sub(freed.bytes()));
    }
}

/// What a command prints inside a container. Enough to feel real.
fn output(world: &World, container: &Container, command: &str) -> (String, i32) {
    let mut words = command.split_whitespace();
    let program = words.next().unwrap_or_default();
    let argument = words.next().unwrap_or_default();
    let process_command = world
        .data
        .app(&container.app)
        .and_then(|app| app.process(&container.process))
        .map_or("bin/server", |process| process.command.as_str());
    match program {
        "pwd" => ("/app".to_owned(), 0),
        "whoami" => ("app".to_owned(), 0),
        "ls" | "dir" => ("bin\nconfig\nlog\npublic\ntmp".to_owned(), 0),
        "ps" => (
            format!("PID   TIME   COMMAND\n  1   0:42   {process_command}\n 87   0:00   {command}"),
            0,
        ),
        "env" | "printenv" => (
            format!(
                "HAVN_APP={}\nHAVN_PROCESS={}\nHAVN_RELEASE=v{}\nPORT=8080\n(secrets are not printed here; see the app's Variables page)",
                container.app, container.process, container.release
            ),
            0,
        ),
        "date" => (world.data.session.clock.stamp(world.now()), 0),
        "uptime" => (
            format!(
                "up {}",
                clock::span(world.since(container.started).max(0) as u64)
            ),
            0,
        ),
        "echo" => (command.trim_start_matches("echo").trim().to_owned(), 0),
        "true" | "exit" => (String::new(), 0),
        "false" => (String::new(), 1),
        "cat" | "tail" | "head" | "less" => (
            format!("{program}: {argument}: No such file or directory"),
            1,
        ),
        other => (format!("sh: 1: {other}: not found"), 127),
    }
}
