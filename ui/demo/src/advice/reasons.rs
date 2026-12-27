//! The reasons for advice: what each rule finds in the figures as they are
//! now.

use havn_types::ByteSize;
use havn_ui_core::data::advice::{Change, Kind};
use havn_ui_core::data::apps::{App, Process};
use havn_ui_core::data::cluster::ContainerState;
use havn_ui_core::format;

use super::{HOT, restarted_lately};
use crate::World;

/// The share of its CPU limit a process should stay under with one replica
/// fewer.
const ROOMY: f64 = 0.55;
/// A CPU limit is too generous when the peak stays under this share of it.
const IDLE: f64 = 0.30;
/// Memory the cluster's promises grow by each week, in GiB. Six weeks of
/// history say so; the simulation does not go back that far.
const GROWTH_GIB_A_WEEK: f64 = 6.2;
const CAPACITY_WEEKS: f64 = 12.0;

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
    let mut found = Vec::new();
    let watched: Vec<&str> = world
        .data
        .advice
        .watching
        .iter()
        .map(|watching| watching.app.as_str())
        .collect();

    for app in &world.data.apps {
        if !app.runs() {
            continue;
        }
        for process in &app.processes {
            restarts(world, app, process, &mut found);
            // Advice about load needs enough unbroken figures; a process
            // that keeps dying does not.
            if watched.contains(&app.name.as_str()) || world.data.active_deploy(&app.name).is_some()
            {
                continue;
            }
            let figures = load(world, &app.name, &process.name);
            if figures.unknown || !figures.full || figures.running == 0 {
                continue;
            }
            pressure(app, process, &figures, &mut found);
            spread(world, app, process, &mut found);
        }
    }
    capacity(world, &mut found);
    found
}

fn restarts(world: &World, app: &App, process: &Process, found: &mut Vec<Found>) {
    let looping = world
        .data
        .cluster
        .of_process(&app.name, &process.name)
        .filter(|c| c.restarts >= 3 && restarted_lately(world, &c.id))
        .max_by_key(|c| c.restarts);
    let Some(container) = looping else { return };
    let subject = format!("{} / {}", app.name, process.name);
    let used = match container.memory.last() {
        Some(bytes) => format!(
            "{} of {} just now",
            format::bytes(ByteSize(bytes as u64)),
            format::bytes(process.memory)
        ),
        None => format!(
            "at its limit of {} each time it was killed",
            format::bytes(process.memory)
        ),
    };
    let memory_trend: Vec<f64> = container
        .memory
        .0
        .iter()
        .map(|bytes| bytes / container.memory_limit.bytes().max(1) as f64 * 100.0)
        .collect();

    if container.last_exit == Some(137) {
        let to = ByteSize(process.memory.bytes() * 2);
        found.push(Found {
            kind: Kind::MoreMemory,
            app: app.name.clone(),
            process: process.name.clone(),
            severity: f64::from(container.restarts),
            title: format!("Give {subject} more memory"),
            why: format!(
                "It keeps being killed for using more memory than it may. Each time it starts again, fills up and is killed again; with {} it would have room.",
                format::bytes(to)
            ),
            evidence: vec![
                ("Restarts".to_owned(), format!("{}, each ending with exit code 137: out of memory", container.restarts)),
                ("Memory".to_owned(), used),
                ("Meanwhile".to_owned(), "Whatever it was working on when it is killed is started over.".to_owned()),
            ],
            trend: memory_trend,
            trend_label: format!("Memory of {}, last minute", container.id),
            trend_unit: "% of limit".to_owned(),
            trend_limit: Some(100.0),
            change: Change::Memory {
                from: process.memory,
                to,
            },
            urgent: true,
            before: format!("{} restarts, killed for memory", container.restarts),
        });
    } else {
        let code = container
            .last_exit
            .map_or("an unknown code".to_owned(), |code| format!("code {code}"));
        found.push(Found {
            kind: Kind::RestartLoop,
            app: app.name.clone(),
            process: process.name.clone(),
            severity: f64::from(container.restarts),
            title: format!("{subject} keeps restarting"),
            why: format!(
                "It exits by itself with {code} and is started again. More memory or more replicas will not help: the reason is in its own output."
            ),
            evidence: vec![
                ("Restarts".to_owned(), format!("{}, the last with exit {code}", container.restarts)),
                ("Memory".to_owned(), "Within its limit, so it is not being killed for memory".to_owned()),
            ],
            trend: Vec::new(),
            trend_label: String::new(),
            trend_unit: String::new(),
            trend_limit: None,
            change: Change::Nothing,
            urgent: true,
            before: format!("{} restarts, exit {code}", container.restarts),
        });
    }
}

fn pressure(app: &App, process: &Process, figures: &Load, found: &mut Vec<Found>) {
    let subject = format!("{} / {}", app.name, process.name);
    let replicas = process.replicas;
    let cpu_card =
        |kind, severity, title: String, why: String, evidence, change, urgent, before| Found {
            kind,
            app: app.name.clone(),
            process: process.name.clone(),
            severity,
            title,
            why,
            evidence,
            trend: figures.cpu_trend.clone(),
            trend_label: format!("CPU of {subject}, last minute"),
            trend_unit: "% of limit".to_owned(),
            trend_limit: Some(100.0),
            change,
            urgent,
            before,
        };

    if figures.mean >= HOT {
        let at_most = replicas >= process.max;
        found.push(cpu_card(
            Kind::ScaleOut,
            figures.mean,
            format!("Run one more replica of {subject}"),
            if at_most {
                format!(
                    "Its replicas run close to their CPU limit, and {replicas} is the most its bounds allow. Raise the upper bound under Scaling and health, and this advice can be applied."
                )
            } else {
                "Its replicas run close to their CPU limit, so requests wait. One more replica spreads the same work thinner.".to_owned()
            },
            vec![
                ("CPU".to_owned(), format!("{} of the limit on average, {} at the peak", format::percent(figures.mean), format::percent(figures.peak))),
                ("Replicas".to_owned(), format!("{replicas} now, {} at most", process.max)),
                (
                    "With one more".to_owned(),
                    format!("about {} each, if the load stays as it is", format::percent(figures.mean * f64::from(replicas) / f64::from(replicas + 1))),
                ),
            ],
            if at_most {
                Change::Nothing
            } else {
                Change::Replicas {
                    from: replicas,
                    to: replicas + 1,
                }
            },
            true,
            format!("CPU at {} of the limit", format::percent(figures.mean)),
        ));
        return;
    }

    let fewer = f64::from(replicas.saturating_sub(1).max(1));
    let projected = figures.mean * f64::from(replicas) / fewer;
    if replicas > process.min
        && replicas >= 2
        && projected < ROOMY
        && figures.running as u32 == replicas
    {
        found.push(cpu_card(
            Kind::ScaleIn,
            1.0 - projected,
            format!("Run one replica fewer of {subject}"),
            "Its replicas have little to do. One fewer would still leave plenty of room, and frees what the spare one holds.".to_owned(),
            vec![
                ("CPU".to_owned(), format!("{} of the limit on average, {} at the peak", format::percent(figures.mean), format::percent(figures.peak))),
                ("Replicas".to_owned(), format!("{replicas} now, {} at least", process.min)),
                ("With one fewer".to_owned(), format!("about {} each", format::percent(projected))),
                ("Frees".to_owned(), format!("{} of memory", format::bytes(process.memory))),
            ],
            Change::Replicas {
                from: replicas,
                to: replicas - 1,
            },
            false,
            format!("CPU at {} of the limit", format::percent(figures.mean)),
        ));
        return;
    }

    if process.cpu >= 0.5 && figures.peak < IDLE {
        // Twice the peak, in quarter cores, and never more than it has.
        let needed = (figures.peak * process.cpu * 2.0 * 4.0).ceil() / 4.0;
        let to = needed.clamp(0.25, process.cpu / 2.0);
        found.push(cpu_card(
            Kind::LessCpu,
            1.0 - figures.peak,
            format!("Lower the CPU limit of {subject}"),
            "It never comes near the CPU it is allowed. A lower limit leaves the rest to other containers on the same server; a limit changes at once, nothing restarts.".to_owned(),
            vec![
                (
                    "CPU".to_owned(),
                    format!(
                        "{} cores at the peak, of {} allowed",
                        format::cores(figures.peak * process.cpu),
                        format::cores(process.cpu)
                    ),
                ),
                ("New limit".to_owned(), format!("{} cores: twice the peak", format::cores(to))),
            ],
            Change::Cpu { from: process.cpu, to },
            false,
            format!("Peak {} of the limit", format::percent(figures.peak)),
        ));
    }
}

/// All replicas on one server, while another could take one.
fn spread(world: &World, app: &App, process: &Process, found: &mut Vec<Found>) {
    if process.replicas < 2 {
        return;
    }
    let containers: Vec<_> = world
        .data
        .cluster
        .of_process(&app.name, &process.name)
        .filter(|c| c.state == ContainerState::Running)
        .collect();
    let Some(first) = containers.first() else {
        return;
    };
    if containers.len() < 2 || containers.iter().any(|c| c.node != first.node) {
        return;
    }
    let target = world
        .data
        .cluster
        .nodes
        .iter()
        .filter(|node| {
            node.name != first.node
                && node.state.takes_work()
                && node.os.is_windows() == app.windows
        })
        .filter(|node| world.free_memory(node) >= process.memory.bytes())
        .max_by_key(|node| world.free_memory(node));
    let Some(target) = target else { return };
    let moving = containers.last().map_or(first.id.clone(), |c| c.id.clone());
    let subject = format!("{} / {}", app.name, process.name);
    found.push(Found {
        kind: Kind::Rebalance,
        app: app.name.clone(),
        process: process.name.clone(),
        severity: 1.0,
        title: format!("Spread {subject} over two servers"),
        why: format!(
            "All {} replicas run on {}. If that server stops, the app stops with it, although {} has room for one.",
            containers.len(),
            first.node,
            target.name
        ),
        evidence: vec![
            ("Now".to_owned(), format!("{} replicas on {}, none anywhere else", containers.len(), first.node)),
            (
                "Room".to_owned(),
                format!("{} has {} free", target.name, format::bytes(ByteSize(world.free_memory(target)))),
            ),
            ("How".to_owned(), format!("A new replica starts on {} first; {moving} stops once it runs.", target.name)),
        ],
        trend: Vec::new(),
        trend_label: String::new(),
        trend_unit: String::new(),
        trend_limit: None,
        change: Change::Move {
            container: moving,
            from: first.node.clone(),
            to: target.name.clone(),
        },
        urgent: false,
        before: format!("All replicas on {}", first.node),
    });
}

/// The cluster as a whole: how long until nothing new fits.
fn capacity(world: &World, found: &mut Vec<Found>) {
    let linux: Vec<_> = world
        .data
        .cluster
        .nodes
        .iter()
        .filter(|node| !node.os.is_windows())
        .collect();
    if linux.is_empty() || world.data.apps.is_empty() {
        return;
    }
    let total: u64 = linux.iter().map(|node| node.memory.bytes()).sum();
    let free: u64 = linux.iter().map(|node| world.free_memory(node)).sum();
    let weeks = gib(free) / GROWTH_GIB_A_WEEK;
    if weeks >= CAPACITY_WEEKS {
        return;
    }
    let mut evidence = vec![
        (
            "Free now".to_owned(),
            format!(
                "{:.0} of {:.0} GiB on the Linux servers",
                gib(free),
                gib(total)
            ),
        ),
        (
            "Growing by".to_owned(),
            format!("{GROWTH_GIB_A_WEEK} GiB a week, averaged over the last six weeks"),
        ),
        (
            "Full in".to_owned(),
            format!("about {:.0} weeks at that rate", weeks.max(1.0)),
        ),
    ];
    let stuck = world
        .data
        .apps
        .iter()
        .filter(|app| !app.windows && !app.stopped && app.live.is_some())
        .find_map(|app| {
            app.processes
                .iter()
                .find(|process| world.data.place(app, process).is_err())
                .map(|process| {
                    format!(
                        "{} / {} ({} each)",
                        app.name,
                        process.name,
                        format::bytes(process.memory)
                    )
                })
        });
    if let Some(stuck) = stuck {
        evidence.push((
            "Already".to_owned(),
            format!("{stuck} cannot get another replica: no server has that much free"),
        ));
    }
    // Six weeks back from now, at the rate above.
    let promised = gib(total - free);
    let trend = (0..7)
        .map(|week| (promised - GROWTH_GIB_A_WEEK * f64::from(6 - week)).max(0.0))
        .collect();
    found.push(Found {
        kind: Kind::Capacity,
        app: String::new(),
        process: String::new(),
        severity: 1.0 / weeks.max(0.1),
        title: "Add a server before the memory runs out".to_owned(),
        why: "More memory is promised to containers and services every week. Before long a deploy or a scale-out will find no server with room, and a server that fails will have nowhere to send its containers.".to_owned(),
        evidence,
        trend,
        trend_label: "Memory promised on the Linux servers, last six weeks".to_owned(),
        trend_unit: "GiB".to_owned(),
        trend_limit: Some(gib(total)),
        change: Change::Nothing,
        urgent: false,
        before: format!("{:.0} GiB free", gib(free)),
    });
}

/// What a process's replicas are doing, from the last minute of figures.
pub(super) struct Load {
    pub running: usize,
    /// Mean and peak CPU over the minute, as a share of the limit.
    pub mean: f64,
    pub peak: f64,
    /// The mean over the last quarter of a minute: what it does right now.
    pub recent: f64,
    /// A whole minute of figures is there.
    pub full: bool,
    /// Mean share of the CPU limit per second, in percent.
    pub cpu_trend: Vec<f64>,
    /// A replica sits on a silent server: the figures have a hole.
    pub unknown: bool,
}

pub(super) fn load(world: &World, app: &str, process: &str) -> Load {
    let containers: Vec<_> = world.data.cluster.of_process(app, process).collect();
    let unknown = containers
        .iter()
        .any(|c| c.state == ContainerState::Unknown);
    let running: Vec<_> = containers
        .into_iter()
        .filter(|c| c.state == ContainerState::Running)
        .collect();
    let length = running.iter().map(|c| c.cpu.0.len()).min().unwrap_or(0);
    let mut cpu_trend = vec![0.0; length];
    let mut peak: f64 = 0.0;
    for container in &running {
        let limit = container.cpu_limit.max(0.001);
        let skip = container.cpu.0.len() - length;
        for (index, value) in container.cpu.0.iter().skip(skip).enumerate() {
            cpu_trend[index] += value / limit * 100.0 / running.len() as f64;
            peak = peak.max(value / limit);
        }
    }
    let mean = if length == 0 {
        0.0
    } else {
        cpu_trend.iter().sum::<f64>() / length as f64 / 100.0
    };
    let last: Vec<f64> = cpu_trend.iter().rev().take(15).copied().collect();
    let recent = if last.is_empty() {
        0.0
    } else {
        last.iter().sum::<f64>() / last.len() as f64 / 100.0
    };
    Load {
        running: running.len(),
        mean,
        peak,
        recent,
        full: length >= 60,
        cpu_trend,
        unknown,
    }
}

fn gib(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}
