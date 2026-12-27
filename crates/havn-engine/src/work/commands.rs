//! One-off commands: run once in a fresh container of the live release,
//! their output on the page as it is written, stopped on request or after
//! an hour.

use havn_ui_contract::clock::span;
use havn_ui_contract::data::work::{OneOff, OutputLine, RunState};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};

use super::next_id;
use super::once::{self, Ending, Purpose, Task};
use crate::hidden::Hidden;
use crate::world::{Through, World};

/// A one-off command still going after this long is stopped.
const LONGEST_SECS: i64 = 3_600;
/// The most output kept with a command, in lines and in bytes. It is part of
/// the state every page is sent, and the end is what says how it went.
const OUTPUT_LINES: usize = 2_000;
const OUTPUT_BYTES: usize = 256 << 10;

pub fn run(world: &mut World, app: &str, command: &str) -> Outcome {
    let me = world.actor.name.clone();
    let now = world.now();
    let command = command.trim().to_owned();
    let found = world.app(app)?.clone();
    let release = world.data.work.check_command(&found, &command)?.clone();
    let node = once::room_for(world, &found).map_err(|reasons| {
        Refusal::new(
            Why::NoRoom,
            format!("It did not start: {}.", once::no_room(&reasons)),
        )
    })?;
    let id = next_id(world);
    let key = format!("{app}-command-{id}");
    once::start(
        world,
        node.clone(),
        &found,
        &release,
        Task {
            key,
            purpose: Purpose::Command(id),
            command: &command,
            longest_secs: LONGEST_SECS,
        },
    );
    world.data.work.commands.insert(
        0,
        OneOff {
            id,
            app: app.to_owned(),
            command,
            by: me,
            by_token: world.actor.through == Through::Token,
            release: release.version,
            node,
            started: now,
            ended: None,
            state: RunState::Running,
            output: Vec::new(),
            dropped: 0,
            withheld: false,
        },
    );
    world.data.work.trim_commands();
    Ok(Receipt::silent())
}

pub fn stop(world: &mut World, id: u64) -> Outcome {
    let me = world.actor.name.clone();
    let now = world.now();
    let command = world.data.work.going_command_mut(id)?;
    say(command, now, format!("Stopped by {me}."), true);
    command.state = RunState::Stopped { by: me };
    command.ended = Some(now);
    once::stop(world, Purpose::Command(id));
    Ok(Receipt::note(
        "Stopped. Whatever it had changed stays changed.",
    ))
}

fn command_mut(world: &mut World, purpose: Purpose) -> Option<&mut OneOff> {
    let Purpose::Command(id) = purpose else {
        return None;
    };
    world
        .data
        .work
        .commands
        .iter_mut()
        .find(|command| command.id == id && command.state.is_running())
}

fn say(command: &mut OneOff, at: havn_types::Timestamp, text: String, is_error: bool) {
    write(command, vec![OutputLine { at, text, is_error }]);
}

/// Takes in what the command `id` printed, without the values of the app's
/// secrets.
pub fn print(world: &mut World, id: u64, mut lines: Vec<OutputLine>) {
    let mut commands = world.data.work.commands.iter();
    let Some(command) = commands.find(|command| command.id == id) else {
        return;
    };
    let hidden = Hidden::of(world, &command.app, command.release);
    for line in &mut lines {
        line.text = hidden.out_of(&line.text);
    }
    let mut commands = world.data.work.commands.iter_mut();
    if let Some(command) = commands.find(|command| command.id == id) {
        write(command, lines);
    }
}

/// Adds `lines` to a command's output, and lets its oldest lines go when
/// that makes it more than is kept.
fn write(command: &mut OneOff, lines: Vec<OutputLine>) {
    command.output.extend(lines);
    let mut bytes = 0;
    let kept = command
        .output
        .iter()
        .rev()
        .take(OUTPUT_LINES)
        .take_while(|line| {
            bytes += line.text.len();
            bytes <= OUTPUT_BYTES
        })
        .count();
    let gone = command.output.len() - kept;
    command.output.drain(..gone);
    command.dropped += gone as u64;
}

/// Commands whose container the runtime now shows: they have started.
pub fn started(world: &mut World, purposes: &[Purpose]) {
    let now = world.now();
    for purpose in purposes {
        if let Some(command) = command_mut(world, *purpose) {
            let line = format!(
                "Started a fresh container of v{} on {}.",
                command.release, command.node
            );
            say(command, now, line, false);
            let line = format!("$ {}", command.command);
            say(command, now, line, false);
        }
    }
}

/// Every ten seconds at first, then every five minutes, a running command
/// says it is still going: enough to see it is alive without filling the
/// page.
pub fn still_running(world: &mut World, running: &[(Purpose, i64)]) {
    let now = world.now();
    for (purpose, secs) in running {
        let secs = *secs;
        let due = secs > 0 && secs % 10 == 0 && (secs < 60 || secs % 300 == 0);
        if !due {
            continue;
        }
        if let Some(command) = command_mut(world, *purpose) {
            say(
                command,
                now,
                format!("still running, {} in", span(secs.unsigned_abs())),
                false,
            );
        }
    }
}

/// Records how commands ended.
pub fn ended(world: &mut World, endings: &[(Purpose, Ending)]) {
    let now = world.now();
    for (purpose, ending) in endings {
        let Some(command) = command_mut(world, *purpose) else {
            continue;
        };
        let (state, line, is_error) = match ending {
            Ending::Exited(0) => (RunState::Succeeded, "Done.".to_owned(), false),
            Ending::Exited(code) => (
                RunState::Failed {
                    exit: i32::try_from(*code).unwrap_or(i32::MAX),
                },
                format!("The command exited with code {code}."),
                true,
            ),
            Ending::TimedOut => (
                RunState::TimedOut,
                "Stopped by Havn: a one-off command may run for an hour at most.".to_owned(),
                true,
            ),
            Ending::DidNotStart(why) => (
                RunState::Missed {
                    why: format!("it did not start: {why}"),
                },
                format!("It did not start: {why}."),
                true,
            ),
            Ending::Vanished { by } => (
                RunState::Stopped {
                    by: (*by).to_owned(),
                },
                format!("Its container went away before it ended, taken by {by}."),
                true,
            ),
            Ending::Lost { server } => {
                (RunState::lost_with(server), OneOff::lost_line(server), true)
            }
        };
        say(command, now, line, is_error);
        command.state = state;
        command.ended = Some(now);
    }
}
