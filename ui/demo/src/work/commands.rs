//! One-off commands: run once in a fresh container of the live release,
//! printing as they go.

use havn_types::Timestamp;
use havn_ui_core::clock::span;
use havn_ui_core::data::work::{OneOff, OutputLine, RunState};
use havn_ui_core::data::{Outcome, Receipt, Refusal, Why};

use super::{Fate, fate, next_id, no_room, room_for};
use crate::World;

/// A one-off command still going after this long is stopped.
const LONGEST_SECS: i64 = 3_600;

pub fn run(world: &mut World, app: String, command: &str) -> Outcome {
    let command = command.trim().to_owned();
    let found = world.app(&app)?;
    let release = world.data.work.check_command(found, &command)?.version;
    let node = room_for(world, found).map_err(|reasons| {
        Refusal::new(
            Why::NoRoom,
            format!("It did not start: {}.", no_room(&reasons)),
        )
    })?;
    let id = next_id(world);
    world.work.fates.insert(id, fate(&command, &command));
    let now = world.now();
    let mut started = OneOff {
        id,
        app,
        command,
        by: world.actor.name.clone(),
        by_token: false,
        release,
        output: Vec::new(),
        dropped: 0,
        withheld: false,
        node,
        started: now,
        ended: None,
        state: RunState::Running,
    };
    let line = format!(
        "Started a fresh container of v{release} on {}.",
        started.node
    );
    say(&mut started, now, line, false);
    world.data.work.commands.insert(0, started);
    Ok(Receipt::silent())
}

pub fn stop(world: &mut World, id: u64) -> Outcome {
    let (by, now) = (world.actor.name.clone(), world.now());
    let command = world.data.work.going_command_mut(id)?;
    say(command, now, format!("Stopped by {by}."), true);
    command.state = RunState::Stopped { by };
    command.ended = Some(now);
    Ok(Receipt::note(
        "Stopped. Whatever it had changed stays changed.",
    ))
}

fn say(command: &mut OneOff, at: Timestamp, text: String, is_error: bool) {
    command.output.push(OutputLine { at, text, is_error });
}

/// Commands that are going print as they go, and end.
pub fn tick(world: &mut World) {
    let now = world.now();
    let silent = super::silent(world);
    for command in &mut world.data.work.commands {
        if command.state.is_running()
            && let Some(fate) = world.work.fates.get(&command.id)
        {
            // What one on a silent server does is not known.
            let elapsed = (now.as_millis() - command.started.as_millis()) / 1_000;
            match silent.get(&command.node) {
                Some(true) if elapsed >= LONGEST_SECS => end_lost(command, now),
                Some(_) => {}
                None => carry_on(command, *fate, now),
            }
        }
    }
}

/// Ends the commands on the server `node`, which nobody waits for any longer.
pub fn lose(world: &mut World, node: &str) {
    let now = world.now();
    let commands = world.data.work.commands.iter_mut();
    for command in commands.filter(|c| c.state.is_running() && c.node == node) {
        end_lost(command, now);
    }
}

fn end_lost(command: &mut OneOff, now: Timestamp) {
    say(command, now, OneOff::lost_line(&command.node), true);
    command.state = RunState::lost_with(&command.node);
    command.ended = Some(now);
}

fn carry_on(command: &mut OneOff, fate: Fate, now: Timestamp) {
    let elapsed = (now.as_millis() - command.started.as_millis()) / 1_000;
    if elapsed >= LONGEST_SECS {
        let line = "Stopped by Havn: a one-off command may run for an hour at most.";
        say(command, now, line.to_owned(), true);
        command.state = RunState::TimedOut;
        command.ended = Some(now);
    } else if elapsed >= fate.takes_secs {
        let exit = fate.ends_with;
        if exit == 0 {
            say(command, now, "Done.".to_owned(), false);
            command.state = RunState::Succeeded;
        } else {
            let line = format!("The command exited with code {exit}.");
            say(command, now, line, true);
            command.state = RunState::Failed { exit };
        }
        command.ended = Some(now);
    } else if elapsed == 1 {
        let line = format!("$ {}", command.command);
        say(command, now, line, false);
    } else if elapsed % 10 == 0 && (elapsed < 60 || elapsed % 300 == 0) {
        // Every ten seconds at first, then every five minutes: enough to
        // see it is alive without filling the page.
        let line = format!("still running, {} in", span(elapsed.unsigned_abs()));
        say(command, now, line, false);
    }
}
