//! Finding reasons for advice: what the rules of `havn-advisor` say about
//! each process's figures, put into words for the page.

use havn_advisor::{Action, ProcessProfile, Recommendation, Rule, Usage, evaluate};
use havn_types::{AppName, MilliCpu, ProcessName};
use havn_ui_contract::data::advice::{Change, Kind};
use havn_ui_contract::data::apps::{App, Process};
use havn_ui_contract::data::cluster::ContainerState;
use havn_ui_contract::format;

use super::{KILLED_FOR_MEMORY, secs};
use crate::insight::most_of_one;
use crate::process_history::{Minute, Track};
use crate::world::World;

/// Minutes of trend shown on a piece of advice.
const TREND_MINUTES: usize = 60;

/// A reason for advice, found in the figures as they are now.
pub(super) struct Found {
    pub kind: Kind,
    pub app: String,
    pub process: String,
    pub severity: f64,
    pub title: String,
    pub why: String,
    pub evidence: Vec<(String, String)>,
    pub trend: Vec<f64>,
    pub trend_label: String,
    pub trend_unit: String,
    pub trend_limit: Option<f64>,
    pub change: Change,
    pub urgent: bool,
    pub before: String,
}

/// Every reason for advice that holds right now.
pub(super) fn find(world: &World) -> Vec<Found> {
    let watched: Vec<&str> = world
        .data
        .advice
        .watching
        .iter()
        .map(|watching| watching.app.as_str())
        .collect();
    let mut found = Vec::new();
    for app in &world.data.apps {
        if !app.runs() {
            continue;
        }
        // Advice about load needs enough unbroken figures; a process that
        // keeps dying does not.
        let load =
            !watched.contains(&app.name.as_str()) && world.data.active_deploy(&app.name).is_none();
        for process in &app.processes {
            found.extend(reasons_for(world, app, process, load));
        }
    }
    found
}

fn reasons_for(world: &World, app: &App, process: &Process, load: bool) -> Vec<Found> {
    let (Ok(app_name), Ok(process_name)) =
        (AppName::parse(&app.name), ProcessName::parse(&process.name))
    else {
        return Vec::new();
    };
    let now = world.now();
    let thresholds = &world.setting.insight.thresholds;
    let restarts: Vec<_> = world
        .insight
        .restarts
        .within(
            &app.name,
            &process.name,
            now,
            secs(thresholds.restart_window),
        )
        .collect();
    let containers: Vec<_> = world
        .data
        .cluster
        .of_process(&app.name, &process.name)
        .collect();
    let running: Vec<&str> = containers
        .iter()
        .filter(|c| c.state == ContainerState::Running)
        .map(|c| c.id.as_str())
        .collect();
    let whole = load
        && !running.is_empty()
        && !containers
            .iter()
            .any(|c| c.state == ContainerState::Unknown);
    let track = world.insight.history.track(&app.name, &process.name);
    let window = |span| {
        track
            .filter(|_| whole)
            .and_then(|t| t.cpu_window(now, span, &running))
    };
    let of_one = most_of_one(&restarts);
    let usage = Usage {
        cpu_short: window(thresholds.scale_out_window),
        cpu_long: window(thresholds.scale_in_window),
        memory: track
            .filter(|_| whole)
            .and_then(|t| t.memory_window(now, thresholds.memory_window)),
        request_rate_flat: None,
        oom_kills: restarts
            .iter()
            .filter(|restart| restart.exit == Some(KILLED_FOR_MEMORY))
            .count() as u32,
        recent_restarts: of_one.len() as u32,
        last_exit_code: of_one
            .last()
            .and_then(|restart| restart.exit)
            .map(i64::from),
    };
    let profile = ProcessProfile {
        app: app_name,
        process: process_name,
        stateful: false,
        replicas: process.replicas,
        min_replicas: process.min,
        max_replicas: process.max,
        cpu_limit: Some(MilliCpu((process.cpu * 1_000.0).round() as u32)),
        memory_limit: Some(process.memory),
        usage,
    };
    let recommendations = evaluate(&profile, thresholds);
    let killed = recommendations
        .iter()
        .any(|r| matches!(r.action, Action::SetMemoryLimit(to) if to > process.memory));
    let mut found = Vec::new();
    let mut load_said = false;
    for recommendation in recommendations {
        // Memory fixes a process killed for memory; more is not said.
        if killed && recommendation.rule == Rule::RestartLoop {
            continue;
        }
        // One change to how many or how big at a time: the first that fires.
        if matches!(
            recommendation.rule,
            Rule::ScaleOut | Rule::ScaleIn | Rule::RightSizeCpu
        ) {
            if load_said {
                continue;
            }
            load_said = true;
        }
        if let Some(reason) = translate(&profile, &recommendation, process, track) {
            found.push(reason);
        }
    }
    found
}

/// A recommendation of the rules as advice on the page.
fn translate(
    profile: &ProcessProfile,
    recommendation: &Recommendation,
    process: &Process,
    track: Option<&Track>,
) -> Option<Found> {
    let subject = format!("{} / {}", profile.app, profile.process);
    let evidence: Vec<(String, String)> = recommendation
        .evidence
        .iter()
        .map(|evidence| (evidence.label.clone(), evidence.value.clone()))
        .collect();
    let minutes: Vec<&Minute> = track
        .map(|track| track.last_minutes(TREND_MINUTES).collect())
        .unwrap_or_default();
    let cpu_trend: Vec<f64> = minutes.iter().map(|m| m.cpu_share() * 100.0).collect();
    let memory_trend: Vec<f64> = minutes.iter().map(|m| m.memory_share() * 100.0).collect();
    let busiest = |window: &Option<havn_advisor::CpuWindow>| {
        window.as_ref().map_or(0.0, |w| {
            w.p95_cores_per_replica.iter().copied().fold(0.0, f64::max) / process.cpu.max(0.001)
        })
    };
    let restarts = profile.usage.recent_restarts;
    let card =
        |kind, severity, title: String, why: String, change, urgent, before: String, cpu: bool| {
            Found {
                kind,
                app: profile.app.to_string(),
                process: profile.process.to_string(),
                severity,
                title,
                why,
                evidence: evidence.clone(),
                trend: if cpu {
                    cpu_trend.clone()
                } else {
                    memory_trend.clone()
                },
                trend_label: format!(
                    "{} of {subject}, last hour",
                    if cpu { "CPU" } else { "Memory" }
                ),
                trend_unit: "% of limit".to_owned(),
                trend_limit: Some(100.0),
                change,
                urgent,
                before,
            }
        };
    Some(match recommendation.action {
        Action::SetReplicas(to) if to > process.replicas => {
            let share = busiest(&profile.usage.cpu_short);
            card(
                Kind::ScaleOut,
                share,
                format!("Run one more replica of {subject}"),
                "Its replicas run close to their CPU limit, so requests wait. One more replica spreads the same work thinner.".to_owned(),
                Change::Replicas { from: process.replicas, to },
                true,
                format!("CPU at {} of the limit", format::percent(share)),
                true,
            )
        }
        Action::SetReplicas(to) => {
            let share = busiest(&profile.usage.cpu_long);
            card(
                Kind::ScaleIn,
                1.0 - share,
                format!("Run one replica fewer of {subject}"),
                "Its replicas have little to do. One fewer would still leave plenty of room, and frees what the spare one holds.".to_owned(),
                Change::Replicas { from: process.replicas, to },
                false,
                format!("CPU at {} of the limit", format::percent(share)),
                true,
            )
        }
        Action::SetMemoryLimit(to) if to > process.memory => card(
            Kind::MoreMemory,
            f64::from(profile.usage.oom_kills),
            format!("Give {subject} more memory"),
            format!(
                "It keeps being killed for using more memory than it may. Each time it starts again, fills up and is killed again; with {} it would have room.",
                format::bytes(to)
            ),
            Change::Memory {
                from: process.memory,
                to,
            },
            true,
            format!("{restarts} restarts, killed for memory"),
            false,
        ),
        Action::SetMemoryLimit(to) => {
            let peak = profile.usage.memory.map_or(0.0, |w| {
                w.peak.bytes() as f64 / process.memory.bytes().max(1) as f64
            });
            card(
                Kind::MoreMemory,
                1.0 - peak,
                format!("Lower the memory limit of {subject}"),
                format!(
                    "It never comes near the memory it is allowed. {} leaves room above what it has needed, and the rest goes back to other containers.",
                    format::bytes(to)
                ),
                Change::Memory {
                    from: process.memory,
                    to,
                },
                false,
                format!("Peak memory at {} of the limit", format::percent(peak)),
                false,
            )
        }
        Action::SetCpuLimit(to) => {
            let share = busiest(&profile.usage.cpu_long);
            card(
                Kind::LessCpu,
                1.0 - share,
                format!("Lower the CPU limit of {subject}"),
                "It never comes near the CPU it is allowed. A lower limit leaves the rest to other containers on the same server.".to_owned(),
                Change::Cpu { from: process.cpu, to: to.cores() },
                false,
                format!("Peak {} of the limit", format::percent(share)),
                true,
            )
        }
        Action::Investigate => {
            let code = profile
                .usage
                .last_exit_code
                .map_or("an unknown code".to_owned(), |code| format!("code {code}"));
            Found {
                trend: Vec::new(),
                trend_label: String::new(),
                trend_unit: String::new(),
                trend_limit: None,
                ..card(
                    Kind::RestartLoop,
                    f64::from(restarts),
                    format!("{subject} keeps restarting"),
                    format!(
                        "It exits by itself with {code} and is started again. More memory or more replicas will not help: the reason is in its own output."
                    ),
                    Change::Nothing,
                    true,
                    format!("{restarts} restarts, exit {code}"),
                    false,
                )
            }
        }
    })
}
