//! What a person can do with a piece of advice.

use std::time::Duration;

use havn_types::ByteSize;
use havn_ui_core::data::advice::{
    Advice, Change, Cmd, Schedule, Status, Unfit, check_apply, check_undo, nothing_to_change,
};
use havn_ui_core::data::apps::{App, Process};
use havn_ui_core::data::{Outcome, Receipt, Refusal, Why};
use havn_ui_core::format;

use super::{MEASURE_SECS, kept, set_replicas, wanted, withdraw};
use crate::World;

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    let now = world.now();
    let by = world.actor.name.clone();
    match command {
        Cmd::Apply { id } => apply(world, id),
        Cmd::Snooze { id } => world.data.advice.snooze(id, by, now),
        Cmd::Dismiss { id } => world.data.advice.dismiss(id, by, now),
        Cmd::Undo { id } => undo(world, id),
    }
}

// ---- applying ----

fn apply(world: &mut World, id: u32) -> Outcome {
    let advice = world.data.advice.to_apply(id)?.clone();
    let done = match change(world, &advice) {
        Ok(done) => done,
        Err(unfit) => {
            if let Some(why) = unfit.withdrawn {
                withdraw(world, id, &why);
            }
            return Err(unfit.refusal);
        }
    };
    let now = world.now();
    let by = world.actor.name.clone();
    world.data.advice.applied(id, by, now);
    let kept = world.advice.kept.entry(id).or_default();
    kept.measure_at = Some(now.plus(Duration::from_secs(MEASURE_SECS)));
    Ok(Receipt::note(format!(
        "{done} Havn reads the figures again in {MEASURE_SECS} s to see whether it helped."
    )))
}

/// Makes the change and says what it did, as those below do.
fn change(world: &mut World, advice: &Advice) -> Result<String, Unfit> {
    let (app, process) = check_apply(&world.data, advice)?;
    let (app, process) = (app.clone(), process.clone());
    match &advice.change {
        Change::Replicas { from, to } => {
            change_replicas(world, advice, &app, &process, (*from, *to))
        }
        Change::Memory { from, to } => change_memory(world, advice, (*from, *to)),
        Change::Cpu { from, to } => Ok(change_cpu(world, advice, (*from, *to))),
        Change::Schedule { .. } => follow_schedule(world, advice, &app, &process),
        Change::Move {
            container,
            from,
            to,
        } => move_replica(world, advice, &process, container, (from, to)),
        Change::Nothing => Err(nothing_to_change().into()),
    }
}

fn change_replicas(
    world: &mut World,
    advice: &Advice,
    app: &App,
    process: &Process,
    (from, to): (u32, u32),
) -> Result<String, Unfit> {
    if to > from
        && let Err(reasons) = world.data.place(app, process)
    {
        return Err(advice.no_room(&reasons).into());
    }
    set_replicas(world, &advice.app, &advice.process, to);
    Ok(format!(
        "{} now wants {to} replicas instead of {from}.",
        advice.subject()
    ))
}

fn change_memory(
    world: &mut World,
    advice: &Advice,
    (from, to): (ByteSize, ByteSize),
) -> Result<String, Unfit> {
    advice.check_memory(&world.data, from, to)?;
    let leaks = (advice.app.clone(), advice.process.clone());
    world.advice.kept.entry(advice.id).or_default().leaked = world.flaky.contains(&leaks);
    world.flaky.retain(|flaky| *flaky != leaks);
    set_memory(world, &advice.app, &advice.process, to);
    Ok(format!(
        "{} now gets {} each instead of {}. Its replicas restart one at a time to take it.",
        advice.subject(),
        format::bytes(to),
        format::bytes(from)
    ))
}

fn change_cpu(world: &mut World, advice: &Advice, (from, to): (f64, f64)) -> String {
    set_cpu(world, &advice.app, &advice.process, to);
    format!(
        "{} may now use {} cores each instead of {}.",
        advice.subject(),
        format::cores(to),
        format::cores(from)
    )
}

fn follow_schedule(
    world: &mut World,
    advice: &Advice,
    app: &App,
    process: &Process,
) -> Result<String, Unfit> {
    let subject = advice.subject();
    let Change::Schedule {
        busy,
        quiet,
        from_hour,
        to_hour,
        ..
    } = advice.change
    else {
        return Err(nothing_to_change().into());
    };
    if busy > process.max || quiet < process.min {
        let refusal = Refusal::new(
            Why::Refused,
            format!(
                "The schedule needs {quiet} to {busy} replicas, and {subject} may have {} to {}. Change the bounds first.",
                process.min, process.max
            ),
        );
        return Err(refusal.into());
    }
    let target = wanted(busy, quiet, from_hour, to_hour, world.now());
    if target > process.replicas
        && let Err(reasons) = world.data.place(app, process)
    {
        return Err(advice.no_room(&reasons).into());
    }
    world.data.advice.schedules.push(Schedule {
        app: advice.app.clone(),
        process: advice.process.clone(),
        busy,
        quiet,
        from_hour,
        to_hour,
        wanted: target,
    });
    set_replicas(world, &advice.app, &advice.process, target);
    Ok(format!(
        "{subject} now follows the schedule. Right now that means {target} replicas."
    ))
}

fn move_replica(
    world: &mut World,
    advice: &Advice,
    process: &Process,
    container: &str,
    (from, to): (&str, &str),
) -> Result<String, Unfit> {
    let Some(old) = world.data.container(container) else {
        return Err(advice.outdated(&format!("{container} is gone")));
    };
    if old.node != from {
        return Err(advice.outdated(&format!("{container} is on {} now", old.node)));
    }
    let release = old.release;
    let Some(target) = world.data.node(to) else {
        return Err(advice.outdated(&format!("{to} is gone")));
    };
    if !target.state.takes_work() {
        let refusal = Refusal::new(
            Why::Refused,
            format!(
                "{to} takes no new containers right now. Nothing was changed; the advice stays open."
            ),
        );
        return Err(refusal.into());
    }
    if world.free_memory(target) < process.memory.bytes() {
        let reason = (to.to_owned(), "has too little memory free".to_owned());
        return Err(advice.no_room(&[reason]).into());
    }
    // The new one first, so nothing is missing in between.
    let started = world.start_container(&advice.app, process, release, to);
    world.stop_container(container);
    Ok(format!(
        "{started} is starting on {to}; {container} stops once its requests are done."
    ))
}

fn set_memory(world: &mut World, app: &str, process: &str, memory: ByteSize) {
    if let Ok(found) = world.app_mut(app)
        && let Some(found) = found.processes.iter_mut().find(|p| p.name == process)
    {
        found.memory = memory;
    }
    // A memory limit takes effect when the container starts, so each
    // replica restarts, one at a time.
    let mut ids = Vec::new();
    for container in world
        .data
        .cluster
        .containers
        .iter_mut()
        .filter(|c| c.app == app && c.process == process)
    {
        container.memory_limit = memory;
        ids.push(container.id.clone());
    }
    world.restarts.extend(ids);
}

fn set_cpu(world: &mut World, app: &str, process: &str, cpu: f64) {
    if let Ok(found) = world.app_mut(app)
        && let Some(found) = found.processes.iter_mut().find(|p| p.name == process)
    {
        found.cpu = cpu;
    }
    for container in world
        .data
        .cluster
        .containers
        .iter_mut()
        .filter(|c| c.app == app && c.process == process)
    {
        container.cpu_limit = cpu;
    }
}

// ---- undoing ----

fn undo(world: &mut World, id: u32) -> Outcome {
    let now = world.now();
    let by = world.actor.name.clone();
    let advice = world.data.advice.to_undo(id)?.clone();
    if !matches!(advice.status, Status::Applied { .. }) {
        world.advice.kept.entry(id).or_default().last_held = now;
        if let Some(entry) = world.data.advice.get_mut(id) {
            entry.status = Status::Open;
        }
        return Ok(Receipt::note("It is open again."));
    }
    let note = revert(world, &advice)?;
    let kept = world.advice.kept.entry(id).or_default();
    kept.measure_at = None;
    kept.last_held = now;
    world.data.advice.undone(id, &by);
    Ok(Receipt::note(note))
}

/// Undoes what applying `advice` changed, if the world still is as the
/// advice left it.
pub(super) fn revert(world: &mut World, advice: &Advice) -> Result<String, Refusal> {
    let subject = advice.subject();
    let app = world.app(&advice.app)?.clone();
    let process = check_undo(&world.data, advice, &app)?;
    match advice.change {
        Change::Replicas { from, to } => {
            if from > to && world.data.place(&app, process).is_err() {
                return Err(advice.no_room_to_undo());
            }
            set_replicas(world, &advice.app, &advice.process, from);
            Ok(format!("{subject} is back at {from} replicas."))
        }
        Change::Memory { from, .. } => {
            set_memory(world, &advice.app, &advice.process, from);
            if kept(world, advice.id).leaked {
                let leaks = (advice.app.clone(), advice.process.clone());
                world.flaky.push(leaks);
            }
            Ok(format!(
                "{subject} is back at {} each. If it was being killed for memory before, it will be again.",
                format::bytes(from)
            ))
        }
        Change::Cpu { from, .. } => {
            set_cpu(world, &advice.app, &advice.process, from);
            Ok(format!(
                "{subject} may use {} cores again.",
                format::cores(from)
            ))
        }
        Change::Schedule { from, .. } => {
            let schedules = &mut world.data.advice.schedules;
            let Some(at) = schedules
                .iter()
                .position(|s| s.app == advice.app && s.process == advice.process)
            else {
                return Refusal::err(
                    Why::Conflict,
                    format!("{subject} follows no schedule any more."),
                );
            };
            if process.replicas != schedules[at].wanted {
                return Err(advice.changed_again(process));
            }
            schedules.remove(at);
            set_replicas(world, &advice.app, &advice.process, from);
            Ok(format!(
                "The schedule is gone and {subject} is back at {from} replicas."
            ))
        }
        Change::Move { .. } => Refusal::err(
            Why::Refused,
            "A move is not undone: either server is a fine place for the replica. Move it by hand if it has to go back.",
        ),
        Change::Nothing => Err(nothing_to_change()),
    }
}
