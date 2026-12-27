//! What a person can do with a piece of advice.

use havn_types::ByteSize;
use havn_ui_contract::clock;
use havn_ui_contract::data::advice::{
    Advice, Change, Cmd, Status, check_apply, check_undo, nothing_to_change,
};
use havn_ui_contract::data::apps::{self, App, Process};
use havn_ui_contract::data::deploys::stop_first::takes_limit;
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why, config};
use havn_ui_contract::format;

use super::{Kept, withdraw};
use crate::MIB;
use crate::world::World;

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
    let (app, process) = match check_apply(&world.data, &advice) {
        Ok((app, process)) => (app.clone(), process.clone()),
        Err(unfit) => {
            if let Some(why) = unfit.withdrawn {
                withdraw(world, id, &why);
            }
            return Err(unfit.refusal);
        }
    };
    let (done, wait) = match advice.change {
        Change::Replicas { from, to } => (
            change_replicas(world, &advice, &app, &process, (from, to))?,
            world.setting.insight.measure_after,
        ),
        Change::Memory { from, to } => (
            change_memory(world, &advice, &process, (from, to))?,
            world.setting.insight.measure_memory_after,
        ),
        Change::Cpu { from, to } => (
            change_cpu(world, &advice, &process, (from, to))?,
            world.setting.insight.measure_after,
        ),
        // The advisor offers neither yet.
        Change::Schedule { .. } | Change::Move { .. } | Change::Nothing => {
            return Err(nothing_to_change());
        }
    };

    let now = world.now();
    let by = world.actor.name.clone();
    if let Some(kept) = world.insight.advice.kept.get_mut(&id) {
        kept.applied = Some(now);
        kept.measure_at = Some(now.plus(wait));
    }
    world.data.advice.applied(id, by, now);
    Ok(Receipt::note(format!(
        "{done} Havn reads the figures again in {} to see whether it helped.",
        clock::span(wait.as_secs())
    )))
}

/// Makes the change and says what it did, as the two below do.
fn change_replicas(
    world: &mut World,
    advice: &Advice,
    app: &App,
    process: &Process,
    (from, to): (u32, u32),
) -> Result<String, Refusal> {
    if to > from
        && let Err(reasons) = world.data.place(app, process)
    {
        return Err(advice.no_room(&reasons));
    }
    set_replicas(world, &advice.app, &advice.process, to)?;
    Ok(format!(
        "{} now wants {to} replicas instead of {from}.",
        advice.subject()
    ))
}

fn change_memory(
    world: &mut World,
    advice: &Advice,
    process: &Process,
    (from, to): (ByteSize, ByteSize),
) -> Result<String, Refusal> {
    advice.check_memory(&world.data, from, to)?;
    set_limits(world, &advice.app, process, process.cpu, to)?;
    Ok(format!(
        "{} now gets {} each instead of {}. {}",
        advice.subject(),
        format::bytes(to),
        format::bytes(from),
        takes_limit(world.data.config.stops_first(&advice.app))
    ))
}

fn change_cpu(
    world: &mut World,
    advice: &Advice,
    process: &Process,
    (from, to): (f64, f64),
) -> Result<String, Refusal> {
    set_limits(world, &advice.app, process, to, process.memory)?;
    Ok(format!(
        "{} may now use {} cores each instead of {}. {}",
        advice.subject(),
        format::cores(to),
        format::cores(from),
        takes_limit(world.data.config.stops_first(&advice.app))
    ))
}

/// Sets the replicas of a process the way a person does.
fn set_replicas(world: &mut World, app: &str, process: &str, replicas: u32) -> Outcome {
    crate::apps::exec(
        world,
        apps::Cmd::Scale {
            app: app.to_owned(),
            process: process.to_owned(),
            replicas,
        },
    )
}

/// Sets the limits of a process the way a person does, bounds unchanged.
fn set_limits(
    world: &mut World,
    app: &str,
    process: &Process,
    cpu: f64,
    memory: ByteSize,
) -> Outcome {
    crate::config::exec(
        world,
        config::Cmd::SetProcess {
            app: app.to_owned(),
            process: process.name.clone(),
            min: process.min,
            max: process.max,
            cpu_millis: (cpu * 1_000.0).round() as u32,
            memory_mib: memory.bytes().div_ceil(MIB),
        },
    )
}

// ---- undoing ----

fn undo(world: &mut World, id: u32) -> Outcome {
    let by = world.actor.name.clone();
    let advice = world.data.advice.to_undo(id)?.clone();
    if !matches!(advice.status, Status::Applied { .. }) {
        reopen(world, id);
        return Ok(Receipt::note("It is open again."));
    }
    let note = revert(world, &advice)?;
    reopen(world, id);
    world.data.advice.undone(id, &by);
    Ok(Receipt::note(note))
}

/// Open again, as if its reason had just been seen.
fn reopen(world: &mut World, id: u32) {
    let now = world.now();
    let kept = world.insight.advice.kept.entry(id).or_insert(Kept {
        severity: 0.0,
        last_held: now,
        applied: None,
        measure_at: None,
    });
    kept.last_held = now;
    kept.applied = None;
    kept.measure_at = None;
    if let Some(entry) = world.data.advice.get_mut(id) {
        entry.status = Status::Open;
    }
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
            set_replicas(world, &advice.app, &advice.process, from)?;
            Ok(format!("{subject} is back at {from} replicas."))
        }
        Change::Memory { from, .. } => {
            set_limits(world, &advice.app, process, process.cpu, from)?;
            Ok(format!(
                "{subject} is back at {} each. If it was being killed for memory before, it will be again.",
                format::bytes(from)
            ))
        }
        Change::Cpu { from, .. } => {
            set_limits(world, &advice.app, process, from, process.memory)?;
            Ok(format!(
                "{subject} may use {} cores again.",
                format::cores(from)
            ))
        }
        Change::Schedule { .. } | Change::Move { .. } | Change::Nothing => Refusal::err(
            Why::Refused,
            "Havn did not make this change, so it does not undo it.",
        ),
    }
}
