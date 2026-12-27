//! The advisor: it looks at the figures, says what it would change and
//! why, and changes nothing until someone applies it.
//!
//! Its lifecycle is that of `ui/demo/src/advice.rs`, the specification; what
//! needs only the advice itself is shared in the contract
//! ([`havn_ui_contract::data::advice`]). The rules are `havn-advisor`'s, run
//! on the engine's real figures ([`crate::process_history`]) and real restarts.
//!
//! A rule finds a reason; a reason about load that holds for
//! [`InsightSettings::sustain`] becomes advice (a process that keeps dying
//! is reported at once); advice whose reason has been gone for
//! [`InsightSettings::withdraw_after`] is withdrawn. Applying goes through
//! the same code as a person's own change (`apps` for replicas, `config`
//! for limits), so it is refused for the same reasons. Applied advice is
//! judged after [`InsightSettings::measure_after`] on the figures since,
//! and undone by Havn if it made things worse.
//!
//! What is not produced, because it needs what one server and the figures
//! kept here cannot give: moving a replica to another server, scaling by
//! the clock (weeks of history and a scheduler), and the capacity forecast
//! (weeks of memory promises). Nor does the advisor apply anything by
//! itself yet.
//!
//! [`InsightSettings::sustain`]: crate::insight::InsightSettings::sustain
//! [`InsightSettings::withdraw_after`]: crate::insight::InsightSettings::withdraw_after
//! [`InsightSettings::measure_after`]: crate::insight::InsightSettings::measure_after

mod commands;
mod reasons;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_contract::clock;
use havn_ui_contract::data::advice::{
    Advice, Change, Kind, SNOOZE_SECS, Status, Verdict, Waiting, Watching, key,
};
use havn_ui_contract::data::audit;
use havn_ui_contract::data::cluster::ContainerState;
use havn_ui_contract::format;
use serde::{Deserialize, Serialize};

use crate::process_history::{Minute, minutes_kept};
use crate::world::{World, bring_back};
pub use commands::exec;
use commands::revert;
use reasons::Found;

/// How much of the time after a change must have figures before it is
/// judged: less, and the judgement waits.
const MEASURED_ENOUGH: f64 = 0.9;
/// How much settled advice is kept, the newest first.
const SETTLED_KEPT: usize = 200;
/// Exit code of a process killed for using too much memory.
const KILLED_FOR_MEMORY: i32 = 137;

/// The advisor's bookkeeping.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Book {
    next_id: u32,
    /// Reasons that hold but not yet for long enough, and since when.
    holding: BTreeMap<String, Timestamp>,
    /// Apps whose figures had a hole, and when it ended.
    gap_ended: BTreeMap<String, Timestamp>,
    /// Apps with a replica on a silent server right now.
    in_gap: BTreeSet<String>,
    /// What is known of each piece of advice beyond what the page shows.
    kept: BTreeMap<u32, Kept>,
}

/// The server's clock was ahead: nothing holds since a time that is still to
/// come, and what was decided by that clock counts from now.
pub fn clock_set_back(world: &mut World) {
    let now = world.now();
    let book = &mut world.insight.advice;
    bring_back(book.holding.values_mut(), now);
    bring_back(book.gap_ended.values_mut(), now);
    for kept in book.kept.values_mut() {
        kept.last_held = kept.last_held.min(now);
        if let Some(applied) = kept.applied.filter(|applied| *applied > now) {
            let measure_at = kept.measure_at;
            kept.measure_at = measure_at.map(|at| now.plus(at.duration_since(applied)));
            kept.applied = Some(now);
        }
    }
    let snoozed_until = now.plus(Duration::from_secs(SNOOZE_SECS));
    for advice in &mut world.data.advice.advice {
        match &mut advice.status {
            Status::Snoozed { until, .. } => *until = (*until).min(snoozed_until),
            Status::Dismissed { at, .. } => *at = (*at).min(now),
            _ => {}
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Kept {
    /// How bad things were when it was last looked at.
    severity: f64,
    /// When its reason was last seen to hold.
    last_held: Timestamp,
    /// When it was applied, and when the figures since are judged.
    applied: Option<Timestamp>,
    measure_at: Option<Timestamp>,
}

fn secs(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

pub fn tick(world: &mut World, gap: bool) {
    let settings = &world.setting.insight;
    world.data.advice.measure_secs = settings.measure_after.as_secs();
    world.data.advice.measure_memory_secs = settings.measure_memory_after.as_secs();
    watch(world, gap);
    advise(world);
    measure(world);
    forget(world);
}

// ---- watching ----

/// Works out which apps the advisor cannot speak about yet, and why. A hole
/// in the figures (a silent server, or a `gap` between two ticks) starts the
/// wait for unbroken figures again.
fn watch(world: &mut World, gap: bool) {
    let now = world.now();
    let watch = secs(world.setting.insight.watch);
    let mut watching = Vec::new();
    let mut in_gap = BTreeSet::new();
    let mut gap_ended = std::mem::take(&mut world.insight.advice.gap_ended);
    for app in &world.data.apps {
        let Some(live_since) = app.first_live() else {
            continue;
        };
        if !app.runs() {
            continue;
        }
        let silent = world
            .data
            .cluster
            .of_app(&app.name)
            .find(|c| c.state == ContainerState::Unknown);
        if let Some(container) = silent {
            in_gap.insert(app.name.clone());
            watching.push(Watching {
                app: app.name.clone(),
                why: Waiting::Gap {
                    node: container.node.clone(),
                },
                since: now,
            });
            continue;
        }
        if gap || world.insight.advice.in_gap.contains(&app.name) {
            gap_ended.insert(app.name.clone(), now);
        }
        let (since, why) = match gap_ended.get(&app.name) {
            Some(ended) if *ended > live_since => (*ended, Waiting::AfterGap),
            _ => (live_since, Waiting::New),
        };
        if world.since(since) < watch {
            watching.push(Watching {
                app: app.name.clone(),
                why,
                since,
            });
        }
    }
    gap_ended.retain(|name, _| world.data.app(name).is_some());
    let book = &mut world.insight.advice;
    book.gap_ended = gap_ended;
    book.in_gap = in_gap;
    world.data.advice.watching = watching;
}

// ---- the lifecycle ----

fn raise(world: &mut World, found: Found, note: String) -> u32 {
    let now = world.now();
    let book = &mut world.insight.advice;
    book.next_id += 1;
    let id = book.next_id;
    book.kept.insert(
        id,
        Kept {
            severity: found.severity,
            last_held: now,
            applied: None,
            measure_at: None,
        },
    );
    world.data.advice.advice.insert(
        0,
        Advice {
            id,
            kind: found.kind,
            app: found.app,
            process: found.process,
            title: found.title,
            why: found.why,
            evidence: found.evidence,
            trend: found.trend,
            trend_label: found.trend_label,
            trend_unit: found.trend_unit,
            trend_limit: found.trend_limit,
            change: found.change,
            urgent: found.urgent,
            raised: now,
            status: Status::Open,
            by_itself: false,
            before: found.before,
            after: String::new(),
            verdict: Verdict::NotMeasured,
            note,
        },
    );
    id
}

fn withdraw(world: &mut World, id: u32, why: &str) {
    let now = world.now();
    if let Some(advice) = world.data.advice.get_mut(id) {
        advice.status = Status::Withdrawn {
            at: now,
            why: why.to_owned(),
        };
    }
}

fn kept(world: &World, id: u32) -> Option<&Kept> {
    world.insight.advice.kept.get(&id)
}

/// Turns reasons into advice, keeps open advice current and withdraws
/// advice whose reason is gone.
fn advise(world: &mut World) {
    let now = world.now();
    let settings = world.setting.insight.clone();
    let found = reasons::find(world);
    let keys: Vec<String> = found
        .iter()
        .map(|found| key(found.kind, &found.app, &found.process))
        .collect();
    let holding = &mut world.insight.advice.holding;
    holding.retain(|key, _| keys.contains(key));
    for key in &keys {
        holding.entry(key.clone()).or_insert(now);
    }

    for found in found {
        let key = key(found.kind, &found.app, &found.process);
        let held = world
            .insight
            .advice
            .holding
            .get(&key)
            .map_or(0, |since| world.since(*since));

        // Advice that is waiting for a decision stays what was offered; only
        // its figures move. If it no longer fits, it goes and new advice comes.
        let pending = world
            .data
            .advice
            .advice
            .iter_mut()
            .find(|advice| advice.status.is_pending() && advice.key() == key);
        if let Some(advice) = pending {
            let id = advice.id;
            if advice.change.same_offer(&found.change) {
                // These two name the target, so they stay with the one offered.
                if advice.change == found.change {
                    advice.evidence = found.evidence;
                    advice.why = found.why;
                }
                if !found.trend.is_empty() {
                    advice.trend = found.trend;
                }
                advice.before = found.before;
                if let Some(kept) = world.insight.advice.kept.get_mut(&id) {
                    kept.severity = found.severity;
                    kept.last_held = now;
                }
            } else {
                withdraw(
                    world,
                    id,
                    "What it would change was changed by hand since. Newer advice follows if there is still a reason.",
                );
            }
            continue;
        }

        let settled: Vec<&Advice> = world
            .data
            .advice
            .advice
            .iter()
            .filter(|advice| advice.key() == key)
            .collect();
        // While earlier advice is being measured, nothing new is said.
        if settled
            .iter()
            .any(|advice| advice.verdict == Verdict::Measuring)
        {
            continue;
        }
        let dismissed = settled
            .iter()
            .find(|advice| matches!(&advice.status, Status::Dismissed { at, .. } if world.since(*at) < SNOOZE_SECS as i64))
            .map(|advice| (advice.id, advice.status.clone()));
        let mut note = String::new();
        if let Some((id, status)) = dismissed {
            // A "no" holds for a day, unless things get clearly worse.
            let Some(margin) = found.kind.worse_by() else {
                continue;
            };
            let severity = kept(world, id).map_or(0.0, |kept| kept.severity);
            if found.severity < severity + margin {
                continue;
            }
            if let Status::Dismissed { by, .. } = status {
                note = format!(
                    "{by} dismissed this before. It has become worse since: {}.",
                    found.before.to_lowercase()
                );
            }
            let after = found.before.clone();
            if let Some(earlier) = world.data.advice.get_mut(id) {
                earlier.verdict = Verdict::CameTrue;
                earlier.after = after;
            }
        }
        // A process that keeps dying is reported at once; advice about
        // load waits until the reason has held for a while.
        let at_once = found.urgent && matches!(found.kind, Kind::MoreMemory | Kind::RestartLoop);
        if at_once || held >= secs(settings.sustain) {
            raise(world, found, note);
        }
    }

    // Advice whose reason is gone.
    let mut gone: Vec<(u32, String)> = Vec::new();
    for advice in &world.data.advice.advice {
        if !advice.status.is_pending() {
            continue;
        }
        let exists = world
            .data
            .app(&advice.app)
            .is_some_and(|app| advice.process.is_empty() || app.process(&advice.process).is_some());
        let last_held = kept(world, advice.id).map_or(now, |kept| kept.last_held);
        if !exists {
            gone.push((advice.id, format!("{} no longer exists.", advice.subject())));
        } else if !keys.contains(&advice.key())
            && world.since(last_held) >= secs(settings.withdraw_after)
        {
            gone.push((advice.id, advice.reason_gone().to_owned()));
        }
    }
    for (id, why) in gone {
        withdraw(world, id, &why);
    }
    world.data.advice.end_snoozes(now);
}

/// CPU over the minutes since `from`, as a share of the limit, and whether
/// enough of that time has figures to judge by.
fn cpu_since(world: &World, advice: &Advice, from: Timestamp) -> Option<f64> {
    let track = world.insight.history.track(&advice.app, &advice.process)?;
    // Only minutes that began after the change: the one that straddles it
    // says little about either side.
    let minutes: Vec<&Minute> = track
        .minutes_since(from.plus(Duration::from_secs(60)))
        .collect();
    let expected = (world.now().as_millis() - from.as_millis()) / 60_000 - 1;
    if minutes.is_empty() || (minutes.len() as f64) < expected as f64 * MEASURED_ENOUGH {
        return None;
    }
    Some(minutes.iter().map(|minute| minute.cpu_share()).sum::<f64>() / minutes.len() as f64)
}

/// Reads the figures after advice was applied, and undoes what made
/// things worse.
fn measure(world: &mut World) {
    let now = world.now();
    let hot = world.setting.insight.thresholds.scale_out_cpu;
    let due: Vec<(Advice, Timestamp)> = world
        .data
        .advice
        .advice
        .iter()
        .filter(|advice| advice.verdict == Verdict::Measuring)
        .filter_map(|advice| {
            let kept = kept(world, advice.id)?;
            (kept.measure_at? <= now)
                .then(|| (advice.clone(), kept.applied.unwrap_or(advice.raised)))
        })
        .collect();
    for (advice, applied) in due {
        let process = world
            .data
            .app(&advice.app)
            .and_then(|app| app.process(&advice.process))
            .cloned();
        let Some(process) = process else {
            settle(
                world,
                advice.id,
                Verdict::NotMeasured,
                format!(
                    "{} was deleted before it could be measured",
                    advice.subject()
                ),
                None,
            );
            continue;
        };
        if world.data.active_deploy(&advice.app).is_some() {
            // It may be bringing the change, or taking it back: wait.
            continue;
        }
        if !advice.change.in_place(&process) {
            settle(
                world,
                advice.id,
                Verdict::NotMeasured,
                "The change is no longer in place".to_owned(),
                None,
            );
            continue;
        }
        if world
            .data
            .cluster
            .of_process(&advice.app, &advice.process)
            .any(|c| c.state == ContainerState::Unknown)
        {
            // No judgement across a hole in the figures: wait.
            continue;
        }
        let killed_since = world
            .insight
            .restarts
            .within(&advice.app, &advice.process, now, world.since(applied))
            .filter(|restart| restart.exit == Some(KILLED_FOR_MEMORY))
            .count();
        let (verdict, after) = match &advice.change {
            Change::Replicas { .. } | Change::Cpu { .. } => {
                let Some(share) = cpu_since(world, &advice, applied) else {
                    // The oldest are let go from then on, so what is
                    // missing never comes.
                    let kept = minutes_kept(&world.setting.insight.thresholds);
                    if world.since(applied) > kept as i64 * 60 {
                        settle(
                            world,
                            advice.id,
                            Verdict::NotMeasured,
                            "There were not enough figures to judge it".to_owned(),
                            None,
                        );
                    }
                    continue;
                };
                let cpu = format!("CPU at {} of the limit", format::percent(share));
                match advice.change {
                    Change::Replicas { from, to } if to > from => {
                        if share < hot {
                            (Verdict::Helped, cpu)
                        } else {
                            (Verdict::NoChange, format!("{cpu}: still too hot"))
                        }
                    }
                    _ if share >= hot => (Verdict::Worse, format!("{cpu}: too hot")),
                    _ => (Verdict::Helped, format!("{cpu}: still plenty of room")),
                }
            }
            Change::Memory { from, to } => match (to > from, killed_since) {
                (_, 0) => (
                    Verdict::Helped,
                    format!(
                        "No restarts since, with {} each",
                        format::bytes(process.memory)
                    ),
                ),
                (true, killed) => (
                    Verdict::NoChange,
                    format!("{killed} restarts: still being killed"),
                ),
                (false, killed) => (Verdict::Worse, format!("Killed for memory {killed} times")),
            },
            Change::Schedule { .. } | Change::Move { .. } | Change::Nothing => {
                (Verdict::NotMeasured, String::new())
            }
        };
        if verdict != Verdict::Worse {
            settle(world, advice.id, verdict, after, None);
            continue;
        }
        // Worse is said only of what Havn really put back.
        match revert(world, &advice) {
            Ok(_) => {
                let after = format!("{after}, so Havn put it back");
                world.audit(
                    "undo_advice",
                    &advice.title,
                    audit::Result::Succeeded,
                    &after,
                );
                let note = format!(
                    "Undone by Havn {} after it was applied.",
                    clock::span(u64::try_from(world.since(applied)).unwrap_or(0))
                );
                settle(world, advice.id, Verdict::Worse, after, Some(note));
            }
            Err(refusal) => {
                let after = format!(
                    "{after}, and Havn could not put it back: {}",
                    refusal.message
                );
                settle(world, advice.id, Verdict::NoChange, after, None);
            }
        }
    }
}

fn settle(world: &mut World, id: u32, verdict: Verdict, after: String, note: Option<String>) {
    if let Some(kept) = world.insight.advice.kept.get_mut(&id) {
        kept.measure_at = None;
    }
    if let Some(entry) = world.data.advice.get_mut(id) {
        entry.verdict = verdict;
        entry.after = after;
        if let Some(note) = note {
            entry.note = note;
        }
    }
}

/// Lets go of advice that was settled long ago, and of what is known about
/// it: every piece kept goes into each snapshot and each save.
fn forget(world: &mut World) {
    let now = world.now();
    let advice = &mut world.data.advice.advice;
    let mut settled = 0;
    advice.retain(|advice| {
        if advice.status.is_pending() || advice.verdict == Verdict::Measuring {
            return true;
        }
        settled += 1;
        settled <= SETTLED_KEPT
    });
    world.insight.advice.kept.retain(|id, kept| {
        advice.iter().any(|a| {
            a.id == *id
                && (a.status.is_pending()
                    || a.verdict == Verdict::Measuring
                    || (now.as_millis() - kept.last_held.as_millis()) / 1_000
                        < 2 * SNOOZE_SECS as i64)
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_advice_is_kept_and_only_the_newest_settled() {
        let mut world = World::new(Timestamp::from_millis(1_797_695_880_000));
        let found = |process: String| Found {
            kind: Kind::RestartLoop,
            app: "shop".to_owned(),
            process,
            severity: 3.0,
            title: String::new(),
            why: String::new(),
            evidence: Vec::new(),
            trend: Vec::new(),
            trend_label: String::new(),
            trend_unit: String::new(),
            trend_limit: None,
            change: Change::Nothing,
            urgent: true,
            before: String::new(),
        };
        let open = raise(&mut world, found("web".to_owned()), String::new());
        for index in 0..=SETTLED_KEPT {
            let id = raise(&mut world, found(format!("worker-{index}")), String::new());
            withdraw(&mut world, id, "It stopped restarting.");
        }
        forget(&mut world);
        assert_eq!(world.data.advice.advice.len(), SETTLED_KEPT + 1);
        assert!(world.data.advice.get(open).is_some(), "open advice stays");
        assert!(world.data.advice.get(open + 1).is_none(), "the oldest goes");
        assert_eq!(world.insight.advice.kept.len(), SETTLED_KEPT + 1);
    }
}
