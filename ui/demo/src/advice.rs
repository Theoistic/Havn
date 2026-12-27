//! The advisor: it looks at the figures every second, says what it would
//! change and why, and changes nothing until someone applies it.
//!
//! Each rule finds a reason ("the replicas run at 92% of their CPU limit").
//! A reason that holds long enough becomes a piece of advice; advice whose
//! reason goes away is withdrawn. Applied advice is measured, and undone
//! by Havn itself if it made things worse.

mod commands;
mod reasons;
mod seed;

use std::collections::BTreeMap;

use havn_types::Timestamp;
use havn_ui_core::clock::{Clock, Zone};
use havn_ui_core::data::advice::{
    Advice, Change, Kind, SNOOZE_SECS, Status, Verdict, WATCH_SECS, Waiting, Watching, key,
};
use havn_ui_core::data::audit::{self, Via};
use havn_ui_core::data::cluster::ContainerState;
use havn_ui_core::format;

use crate::World;
pub use commands::exec;
use commands::revert;
use reasons::Found;
pub use seed::seed;

/// A reason must hold this long before it becomes advice.
const SUSTAIN_SECS: i64 = 30;
/// Advice whose reason has been gone this long is withdrawn.
const GONE_SECS: i64 = 30;
/// How long after applying the figures are read again.
pub const MEASURE_SECS: u64 = 45;
/// A restart counts towards a loop for this long.
const RESTART_WINDOW_SECS: i64 = 120;
/// Share of its CPU limit at which a process is too hot.
const HOT: f64 = 0.85;

/// The advisor's bookkeeping.
#[derive(Clone, Debug, Default)]
pub struct Keep {
    next_id: u32,
    /// Reasons that hold but not yet for long enough: a key and since when.
    holding: Vec<(String, Timestamp)>,
    /// Restarts seen per container: its id, the count, when it last rose.
    restarts_seen: Vec<(String, u32, Timestamp)>,
    /// Apps whose figures had a hole, and when it ended.
    gap_ended: Vec<(String, Timestamp)>,
    /// Apps made to idle, and processes made to crash, on request.
    idle: Vec<String>,
    crashing: Vec<(String, String)>,
    /// What is known of each piece of advice beyond what the page shows,
    /// by its id.
    kept: BTreeMap<u32, Kept>,
}

#[derive(Clone, Debug, Default)]
struct Kept {
    /// How bad things were when it was last looked at.
    severity: f64,
    /// When its reason was last seen to hold.
    last_held: Timestamp,
    /// When the figures after applying are read.
    measure_at: Option<Timestamp>,
    /// Whether the process leaked memory before more was given to it.
    leaked: bool,
}

/// Works out which apps the advisor cannot speak about yet, and why.
fn watch(world: &mut World) {
    let now = world.now();
    let was_in_gap: Vec<String> = world
        .data
        .advice
        .watching
        .iter()
        .filter(|watching| matches!(watching.why, Waiting::Gap { .. }))
        .map(|watching| watching.app.clone())
        .collect();

    let mut watching = Vec::new();
    let mut in_gap = Vec::new();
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
            in_gap.push(app.name.clone());
            watching.push(Watching {
                app: app.name.clone(),
                why: Waiting::Gap {
                    node: container.node.clone(),
                },
                since: now,
            });
            continue;
        }
        let gap_ended = world
            .advice
            .gap_ended
            .iter()
            .find(|(name, _)| *name == app.name)
            .map(|(_, at)| *at)
            // The hole closed this very second.
            .or_else(|| was_in_gap.contains(&app.name).then_some(now));
        let (since, why) = match gap_ended {
            Some(ended) if ended > live_since => (ended, Waiting::AfterGap),
            _ => (live_since, Waiting::New),
        };
        if now.duration_since(since).as_secs() < WATCH_SECS {
            watching.push(Watching {
                app: app.name.clone(),
                why,
                since,
            });
        }
    }
    let gap_ended = &mut world.advice.gap_ended;
    for app in was_in_gap {
        if !in_gap.contains(&app) {
            gap_ended.retain(|(name, _)| *name != app);
            gap_ended.push((app, now));
        }
    }
    let apps: Vec<&str> = world
        .data
        .apps
        .iter()
        .map(|app| app.name.as_str())
        .collect();
    gap_ended.retain(|(name, _)| apps.contains(&name.as_str()));
    world.data.advice.watching = watching;
}

/// Notes every restart, so a loop can be told from a single hiccup.
fn note_restarts(world: &mut World) {
    let now = world.now();
    let counts: Vec<(String, u32)> = world
        .data
        .cluster
        .containers
        .iter()
        .map(|c| (c.id.clone(), c.restarts))
        .collect();
    let seen = &mut world.advice.restarts_seen;
    seen.retain(|(id, _, _)| counts.iter().any(|(known, _)| known == id));
    for (id, count) in counts {
        match seen.iter_mut().find(|(known, _, _)| *known == id) {
            Some((_, last, at)) => {
                if count > *last {
                    *last = count;
                    *at = now;
                }
            }
            None if count > 0 => seen.push((id, count, now)),
            None => {}
        }
    }
}

fn restarted_lately(world: &World, container: &str) -> bool {
    world
        .advice
        .restarts_seen
        .iter()
        .any(|(id, _, at)| id == container && world.since(*at) <= RESTART_WINDOW_SECS)
}

fn raise(world: &mut World, found: Found, note: String) -> u32 {
    let now = world.now();
    let book = &mut world.advice;
    book.next_id += 1;
    let id = book.next_id;
    book.kept.insert(
        id,
        Kept {
            severity: found.severity,
            last_held: now,
            ..Kept::default()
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

fn kept(world: &World, id: u32) -> Kept {
    world.advice.kept.get(&id).cloned().unwrap_or_default()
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

/// Turns reasons into advice, keeps open advice current and withdraws
/// advice whose reason is gone.
fn advise(world: &mut World) {
    let now = world.now();
    let found = reasons::find(world);
    let keys: Vec<String> = found
        .iter()
        .map(|found| key(found.kind, &found.app, &found.process))
        .collect();
    let holding = &mut world.advice.holding;
    holding.retain(|(key, _)| keys.contains(key));
    for key in &keys {
        if !holding.iter().any(|(known, _)| known == key) {
            holding.push((key.clone(), now));
        }
    }

    for found in found {
        let key = key(found.kind, &found.app, &found.process);
        let held = world
            .advice
            .holding
            .iter()
            .find(|(known, _)| *known == key)
            .map_or(0, |(_, since)| world.since(*since));

        // Advice that is waiting for a decision stays what was offered; only
        // its figures move. If it no longer fits, it goes and new advice comes.
        let pending = world
            .data
            .advice
            .advice
            .iter_mut()
            .find(|advice| advice.status.is_pending() && advice.key() == key);
        if let Some(advice) = pending {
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
                let kept = world.advice.kept.entry(advice.id).or_default();
                kept.severity = found.severity;
                kept.last_held = now;
            } else {
                let id = advice.id;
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
            if found.severity < kept(world, id).severity + margin {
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
        let needed = match found.kind {
            Kind::MoreMemory | Kind::RestartLoop => 0,
            _ => SUSTAIN_SECS,
        };
        if held >= needed {
            raise(world, found, note);
        }
    }

    // Advice whose reason is gone.
    let mut gone: Vec<(u32, String)> = Vec::new();
    for advice in &world.data.advice.advice {
        if !advice.status.is_pending() {
            continue;
        }
        let exists = advice.app.is_empty()
            || world.data.app(&advice.app).is_some_and(|app| {
                advice.process.is_empty() || app.process(&advice.process).is_some()
            });
        if !exists {
            gone.push((advice.id, format!("{} no longer exists.", advice.subject())));
        } else if advice.kind == Kind::Schedule {
            // Weeks of history gave the reason, so only a schedule ends it.
            let mut schedules = world.data.advice.schedules.iter();
            if schedules.any(|s| s.app == advice.app && s.process == advice.process) {
                gone.push((advice.id, "It already follows a schedule.".to_owned()));
            }
        } else if !keys.contains(&advice.key())
            && world.since(kept(world, advice.id).last_held) >= GONE_SECS
        {
            gone.push((advice.id, advice.reason_gone().to_owned()));
        }
    }
    for (id, why) in gone {
        withdraw(world, id, &why);
    }
    world.data.advice.end_snoozes(now);
}

/// Reads the figures after advice was applied, and undoes what made
/// things worse.
fn measure(world: &mut World) {
    let now = world.now();
    let due: Vec<Advice> = world
        .data
        .advice
        .advice
        .iter()
        .filter(|advice| {
            advice.verdict == Verdict::Measuring
                && kept(world, advice.id)
                    .measure_at
                    .is_some_and(|at| at <= now)
        })
        .cloned()
        .collect();
    for advice in due {
        let Some((mut verdict, mut after)) = judge(world, &advice) else {
            continue;
        };
        world.advice.kept.entry(advice.id).or_default().measure_at = None;
        // Worse is said only of what Havn really put back.
        if verdict == Verdict::Worse {
            match revert(world, &advice) {
                Ok(_) => {
                    after += ", so Havn put it back";
                    world.audit_as(
                        "Havn",
                        Via::Havn,
                        "undo_advice",
                        &advice.title,
                        audit::Result::Succeeded,
                        &after,
                    );
                }
                Err(refusal) => {
                    verdict = Verdict::NoChange;
                    after += &format!(", and Havn could not put it back: {}", refusal.message);
                }
            }
        }
        if let Some(entry) = world.data.advice.get_mut(advice.id) {
            entry.verdict = verdict;
            entry.after = after;
            if verdict == Verdict::Worse {
                entry.note = format!("Undone by Havn {MEASURE_SECS} s after it was applied.");
            }
        }
    }
}

/// What the figures say since `advice` was applied. `None` while it is too
/// early to say.
fn judge(world: &World, advice: &Advice) -> Option<(Verdict, String)> {
    let found = world.data.app(&advice.app);
    let Some(process) = found.and_then(|app| app.process(&advice.process)) else {
        return Some((
            Verdict::NotMeasured,
            format!(
                "{} was deleted before it could be measured",
                advice.subject()
            ),
        ));
    };
    if world.data.active_deploy(&advice.app).is_some() {
        // It may be bringing the change, or taking it back: wait.
        return None;
    }
    if !advice.change.in_place(process) {
        return Some((
            Verdict::NotMeasured,
            "The change is no longer in place".to_owned(),
        ));
    }
    let figures = reasons::load(world, &advice.app, &advice.process);
    if figures.unknown {
        // No judgement across a hole in the figures: wait.
        return None;
    }
    // What it does now, not the minute that straddles the change.
    let cpu = format!("CPU at {} of the limit", format::percent(figures.recent));
    let containers = world.data.cluster.of_process(&advice.app, &advice.process);
    Some(match advice.change {
        Change::Replicas { from, to } if to > from => {
            if figures.recent < HOT {
                (Verdict::Helped, cpu)
            } else {
                (Verdict::NoChange, format!("{cpu}: still too hot"))
            }
        }
        Change::Replicas { .. } | Change::Cpu { .. } => {
            if figures.recent >= HOT {
                (Verdict::Worse, format!("{cpu}: too hot"))
            } else {
                (Verdict::Helped, format!("{cpu}: still plenty of room"))
            }
        }
        Change::Memory { .. } => {
            let restarts = containers.map(|c| c.restarts).max().unwrap_or(0);
            if f64::from(restarts) <= kept(world, advice.id).severity {
                (
                    Verdict::Helped,
                    format!(
                        "No restarts since, with {} each",
                        format::bytes(process.memory)
                    ),
                )
            } else {
                (
                    Verdict::NoChange,
                    format!("{restarts} restarts: still being killed"),
                )
            }
        }
        Change::Schedule { .. } => (
            Verdict::NotMeasured,
            "Judged after a full week of the schedule".to_owned(),
        ),
        Change::Move { .. } => {
            let mut nodes: Vec<&str> = containers.map(|c| c.node.as_str()).collect();
            nodes.sort_unstable();
            nodes.dedup();
            if nodes.len() > 1 {
                (
                    Verdict::Helped,
                    format!("Replicas on {}", nodes.join(" and ")),
                )
            } else {
                (Verdict::NoChange, "Still all on one server".to_owned())
            }
        }
        Change::Nothing => (Verdict::NotMeasured, String::new()),
    })
}

fn weekday_hours(now: Timestamp) -> (bool, u32) {
    // Schedules are kept in the cluster's own time, not the viewer's.
    let civil = Clock {
        zone: Zone::Faroe,
        twelve_hour: false,
    }
    .civil(now);
    (civil.weekday < 5, civil.hour)
}

fn wanted(busy: u32, quiet: u32, from_hour: u32, to_hour: u32, now: Timestamp) -> u32 {
    let (weekday, hour) = weekday_hours(now);
    if weekday && hour >= from_hour && hour < to_hour {
        busy
    } else {
        quiet
    }
}

/// Schedules change the replicas when their hour comes, and only then:
/// a change made by hand in between stays until the next boundary.
fn keep_schedules(world: &mut World) {
    let now = world.now();
    let schedules = world.data.advice.schedules.clone();
    let mut kept = Vec::new();
    for mut schedule in schedules {
        let Some(app) = world.data.app(&schedule.app).cloned() else {
            continue;
        };
        let Some(process) = app.process(&schedule.process).cloned() else {
            continue;
        };
        let target = wanted(
            schedule.busy,
            schedule.quiet,
            schedule.from_hour,
            schedule.to_hour,
            now,
        );
        if target != schedule.wanted {
            schedule.wanted = target;
            let fits = target <= process.replicas || world.data.place(&app, &process).is_ok();
            if fits && !app.stopped && world.data.active_deploy(&app.name).is_none() {
                set_replicas(world, &schedule.app, &schedule.process, target);
                world.audit_as(
                    "Havn",
                    Via::Havn,
                    "scale_process",
                    &format!("{} / {} to {target}", schedule.app, schedule.process),
                    audit::Result::Succeeded,
                    "By its schedule",
                );
            }
        }
        kept.push(schedule);
    }
    world.data.advice.schedules = kept;
}

fn set_replicas(world: &mut World, app: &str, process: &str, replicas: u32) {
    if let Ok(app) = world.app_mut(app)
        && let Some(process) = app.processes.iter_mut().find(|p| p.name == process)
    {
        process.replicas = replicas;
    }
}

/// What the switches below ask for.
fn pretend(world: &mut World) {
    let idle = world.advice.idle.clone();
    let crashing = world.advice.crashing.clone();
    let now = world.now();
    let crash_now = world.second.is_multiple_of(20);
    for container in &mut world.data.cluster.containers {
        if container.state != ContainerState::Running {
            continue;
        }
        if idle.contains(&container.app)
            && let Some(last) = container.cpu.0.back_mut()
        {
            *last = container.cpu_limit
                * (0.04 + 0.04 * World::noise(&container.id, now.as_millis() as u64 / 1_000));
        }
        if crash_now
            && crashing
                .iter()
                .any(|(app, process)| *app == container.app && *process == container.process)
        {
            container.state = ContainerState::Starting;
            container.since = now;
            container.restarts += 1;
            container.restarted = Some(now);
            container.last_exit = Some(1);
        }
    }
}

pub fn tick(world: &mut World) {
    pretend(world);
    note_restarts(world);
    watch(world);
    advise(world);
    measure(world);
    keep_schedules(world);
}

impl World {
    /// Makes every container of `app` do next to nothing, or lets them be.
    pub fn set_idle(&mut self, app: &str, idle: bool) {
        self.advice.idle.retain(|known| known != app);
        if idle {
            self.advice.idle.push(app.to_owned());
        }
    }
}

/// Things the advisor's figures can be made to do on request.
pub fn scenarios() -> crate::Switches {
    vec![
        ("reports goes idle", |world| world.set_idle("reports", true)),
        ("reports is busy again", |world| {
            world.set_idle("reports", false)
        }),
        ("docs starts crashing", |world| {
            let crashing = &mut world.advice.crashing;
            if !crashing.iter().any(|(app, _)| app == "docs") {
                crashing.push(("docs".to_owned(), "web".to_owned()));
            }
        }),
        ("docs stops crashing", |world| {
            world.advice.crashing.retain(|(app, _)| app != "docs")
        }),
        ("Both booking-api web replicas land on tor-1", |world| {
            for container in world
                .data
                .cluster
                .containers
                .iter_mut()
                .filter(|c| c.app == "booking-api" && c.process == "web")
            {
                container.node = "tor-1".to_owned();
            }
        }),
    ]
}
