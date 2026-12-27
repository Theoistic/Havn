//! The incident list behind the analytics screen: what happened in the
//! months before, and what happens while the simulation runs.

use std::collections::BTreeMap;
use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_core::clock;
use havn_ui_core::data::alerts::causes::{LOOP_WINDOW_SECS, Restarted};
use havn_ui_core::data::analytics::{
    Cause, Effect, Impact, Incident, Ongoing, TRAFFIC_KEPT_HOURS, TrafficHour, going_on,
};
use havn_ui_core::data::apps::App;
use havn_ui_core::data::cluster::{Container, ContainerState};
use havn_ui_core::data::deploys::DeployState;

use crate::World;

/// Share of the CPU limit at which an app answers slowly.
const SLOW_AT: f64 = 0.9;
/// Seconds after a release before its response times are compared.
const IMPACT_AFTER_SECS: i64 = 60;

/// The bookkeeping behind the incident list.
#[derive(Clone, Debug, Default)]
pub struct Keep {
    last_id: u32,
    /// Things that look wrong but not yet for long enough, and since when.
    suspects: BTreeMap<String, Timestamp>,
    /// Deploys already looked at once they ended.
    seen_deploys: Vec<u32>,
    /// How often each container had restarted when it was last looked at.
    restart_counts: Vec<(String, u32)>,
    /// The restarts seen lately: the app, the process and when.
    restart_times: Vec<(String, String, Timestamp)>,
}

fn usual_ms(app: &str) -> u32 {
    120 + (World::noise(app, 7) * 300.0) as u32
}

const HOUR_MS: i64 = 3_600_000;

/// What the simulated proxy measured: an hour of requests for each app,
/// for every hour of the last week that has none yet.
fn measure(world: &mut World) {
    let Some(since) = world.data.analytics.measuring_since else {
        return;
    };
    let now = world.now().as_millis();
    let from = (now - TRAFFIC_KEPT_HOURS as i64 * HOUR_MS).max(since.as_millis());
    let first = from - from.rem_euclid(HOUR_MS);
    let current = now - now.rem_euclid(HOUR_MS);
    let usual = world.data.analytics.response_ms.clone();
    let traffic = &mut world.data.analytics.traffic;
    traffic.retain(|hour| {
        hour.hour.as_millis() >= first && usual.iter().any(|(app, _)| *app == hour.app)
    });
    for (app, usual) in usual {
        let measured = |hour: i64| {
            traffic
                .iter()
                .any(|kept| kept.app == app && kept.hour.as_millis() == hour)
        };
        if measured(current) {
            continue;
        }
        let missing: Vec<i64> = (0..)
            .map(|step| first + step * HOUR_MS)
            .take_while(|hour| *hour <= current)
            .filter(|hour| !measured(*hour))
            .collect();
        for hour in missing {
            let noise = World::noise(&app, hour as u64);
            let requests = 400 + (noise * 2_000.0) as u64;
            traffic.push(TrafficHour {
                app: app.clone(),
                hour: Timestamp::from_millis(hour),
                requests,
                errors: if noise > 0.9 { requests / 200 } else { 0 },
                p95_ms: Some((f64::from(usual) * (0.9 + 0.2 * noise)) as u32),
            });
        }
    }
    traffic.sort_by_key(|hour| hour.hour);
}

/// Notes every restart with its time, so "three within ten minutes" can
/// be counted.
fn note_restarts(world: &mut World) {
    let now = world.now();
    let containers: Vec<(String, String, String, u32)> = world
        .data
        .cluster
        .containers
        .iter()
        .map(|c| (c.id.clone(), c.app.clone(), c.process.clone(), c.restarts))
        .collect();
    let analytics = &mut world.analytics;
    analytics
        .restart_counts
        .retain(|(id, _)| containers.iter().any(|(known, ..)| known == id));
    for (id, app, process, count) in containers {
        match analytics
            .restart_counts
            .iter_mut()
            .find(|(known, _)| *known == id)
        {
            Some((_, seen)) => {
                for _ in *seen..count {
                    analytics
                        .restart_times
                        .push((app.clone(), process.clone(), now));
                }
                *seen = count;
            }
            None => analytics.restart_counts.push((id, count)),
        }
    }
    analytics
        .restart_times
        .retain(|(_, _, at)| (now.as_millis() - at.as_millis()) / 1_000 <= LOOP_WINDOW_SECS);
}

/// The processes that restarted lately, by name.
pub(crate) fn restarted(world: &World) -> Vec<Restarted> {
    let mut times: BTreeMap<(&str, &str), Vec<Timestamp>> = BTreeMap::new();
    for (app, process, at) in &world.analytics.restart_times {
        times.entry((app, process)).or_default().push(*at);
    }
    let last_exit = |app, process| {
        let containers = world.data.cluster.of_process(app, process);
        containers.filter_map(|c| c.last_exit).last()
    };
    times
        .into_iter()
        .map(|((app, process), times)| Restarted {
            app: app.to_owned(),
            process: process.to_owned(),
            in_all: times.len(),
            times: times.len(),
            since: times.into_iter().min().unwrap_or(world.now()),
            exit: last_exit(app, process),
        })
        .collect()
}

/// CPU over the last ten seconds, as a share of the limit.
fn recent(container: &Container) -> f64 {
    let last: Vec<f64> = container.cpu.0.iter().rev().take(10).copied().collect();
    if last.is_empty() {
        return 0.0;
    }
    last.iter().sum::<f64>() / last.len() as f64 / container.cpu_limit.max(0.001)
}

/// An app that answers slowly: requests wait when its web replicas run flat
/// out. A real server measures no response times yet, so this is the
/// simulation's own.
fn slow(world: &World, app: &App) -> Option<Ongoing> {
    if app.live.is_none()
        || app.stopped
        || app.maintenance
        || world.data.active_deploy(&app.name).is_some()
    {
        return None;
    }
    let web: Vec<f64> = world
        .data
        .cluster
        .of_app(&app.name)
        .filter(|c| c.state == ContainerState::Running)
        .filter(|c| app.process(&c.process).is_some_and(|process| process.web))
        .map(recent)
        .collect();
    if web.is_empty() || web.iter().sum::<f64>() / (web.len() as f64) < SLOW_AT {
        return None;
    }
    Some(Ongoing {
        key: format!("slow:{}", app.name),
        cause: Cause::Slow,
        what: format!(
            "{} answered slowly: its replicas ran at their CPU limit",
            app.name
        ),
        server: None,
        affected: vec![(app.name.clone(), Effect::Slow)],
        since: world.now(),
        restarts: 0,
    })
}

pub fn tick(world: &mut World) {
    let now = world.now();
    if world.data.analytics.since.is_none() {
        // A fresh installation: figures begin now.
        world.data.analytics.since = Some(now);
        world.data.analytics.measuring_since = Some(now);
        world.data.analytics.load = load_by_hour();
        world.analytics.seen_deploys = world.data.deploys.iter().map(|deploy| deploy.id).collect();
    }
    let apps: Vec<String> = world.data.apps.iter().map(|app| app.name.clone()).collect();
    for app in &apps {
        if !world
            .data
            .analytics
            .response_ms
            .iter()
            .any(|(name, _)| name == app)
        {
            world
                .data
                .analytics
                .response_ms
                .push((app.clone(), usual_ms(app)));
        }
    }
    world
        .data
        .analytics
        .response_ms
        .retain(|(name, _)| apps.contains(name));
    measure(world);
    note_restarts(world);

    let mut found = going_on(&world.data, &restarted(world));
    found.extend(world.data.apps.iter().filter_map(|app| slow(world, app)));
    let keep = &mut world.analytics;
    let data = &mut *world.data;
    let analytics = &mut data.analytics;
    analytics.track(found, now, &mut keep.suspects, &mut keep.last_id);

    // Deploys that ended since the last look.
    for deploy in &data.deploys {
        if deploy.state.is_active() || keep.seen_deploys.contains(&deploy.id) {
            continue;
        }
        keep.seen_deploys.push(deploy.id);
        let ended = deploy.ended.unwrap_or(now);
        if let Some(failed) = Ongoing::failed_deploy(deploy) {
            analytics.record(failed, Some(ended), &mut keep.last_id);
        } else if deploy.state == DeployState::Succeeded {
            let usual = analytics
                .response_ms
                .iter()
                .find(|(name, _)| *name == deploy.app);
            let impact = Impact {
                app: deploy.app.clone(),
                version: deploy.release,
                at: ended,
                before_ms: usual.map_or(200, |(_, ms)| *ms),
                after_ms: None,
            };
            analytics.impacts.insert(0, impact);
        }
    }

    // Releases that have run long enough to compare.
    for impact in &mut analytics.impacts {
        if impact.after_ms.is_none()
            && (now.as_millis() - impact.at.as_millis()) / 1_000 >= IMPACT_AFTER_SECS
        {
            let change = 0.8 + 0.4 * World::noise(&impact.app, u64::from(impact.version));
            let after = (f64::from(impact.before_ms) * change) as u32;
            impact.after_ms = Some(after);
            if let Some((_, usual)) = analytics
                .response_ms
                .iter_mut()
                .find(|(name, _)| *name == impact.app)
            {
                *usual = after;
            }
        }
    }
}

/// Busy on weekdays between seven and seven, quiet otherwise.
fn load_by_hour() -> Vec<Vec<f64>> {
    (0..7u64)
        .map(|day| {
            (0..24u64)
                .map(|hour| {
                    let weekday = day < 5;
                    let base = match (weekday, hour) {
                        (true, 9..=15) => 0.82,
                        (true, 7..=8 | 16..=18) => 0.55,
                        (true, _) => 0.12,
                        (false, 10..=20) => 0.28,
                        (false, _) => 0.08,
                    };
                    (base + 0.18 * World::noise("load", day * 24 + hour)).min(1.0)
                })
                .collect()
        })
        .collect()
}

/// An incident from before the simulation began: when it started and how
/// many minutes it lasted.
fn incident(
    world: &mut World,
    cause: Cause,
    what: &str,
    server: Option<&str>,
    affected: &[(&str, Effect)],
    (from, minutes): (Timestamp, u64),
    restarts: u32,
) {
    world.analytics.last_id += 1;
    let id = world.analytics.last_id;
    world.data.analytics.incidents.push(Incident {
        id,
        key: format!("past:{id}"),
        cause,
        what: what.to_owned(),
        server: server.map(str::to_owned),
        affected: affected
            .iter()
            .map(|(app, effect)| ((*app).to_owned(), *effect))
            .collect(),
        from,
        to: Some(from.plus(Duration::from_secs(minutes * 60))),
        restarts,
    });
}

pub fn seed(world: &mut World) {
    let now = world.now();
    // Havn was installed here two hundred days ago.
    world.data.analytics.since = Some(world.ago(200 * 86_400));
    world.data.analytics.measuring_since = world.data.analytics.since;
    world.data.analytics.load = load_by_hour();
    world.analytics.seen_deploys = world.data.deploys.iter().map(|deploy| deploy.id).collect();
    let apps: Vec<String> = world.data.apps.iter().map(|app| app.name.clone()).collect();
    for app in apps {
        let usual = usual_ms(&app);
        world.data.analytics.response_ms.push((app, usual));
    }
    measure(world);

    // Newest first. The worker of booking-api began dying six minutes ago,
    // and that one is still going on.
    let dying: Vec<(String, String, String, u32)> = world
        .data
        .cluster
        .containers
        .iter()
        .filter(|c| c.restarts > 0)
        .map(|c| (c.id.clone(), c.app.clone(), c.process.clone(), c.restarts))
        .collect();
    for (id, app, process, count) in dying {
        world.analytics.restart_counts.push((id, count));
        for index in 0..count {
            let at = world.ago(360_u64.saturating_sub(u64::from(index) * 130));
            world
                .analytics
                .restart_times
                .push((app.clone(), process.clone(), at));
        }
    }
    for process in restarted(world) {
        let last_id = &mut world.analytics.last_id;
        let going = Ongoing::restart_loop(&process);
        world.data.analytics.record(going, None, last_id);
    }
    let failed: Vec<_> = world
        .data
        .deploys
        .iter()
        .filter(|deploy| matches!(deploy.state, DeployState::Failed { .. }))
        .cloned()
        .collect();
    for deploy in failed {
        let kept = deploy
            .from
            .map_or("nothing was live before".to_owned(), |from| {
                format!("v{from} stayed live")
            });
        let what = format!(
            "The deploy of {} v{} failed; {kept}.",
            deploy.app, deploy.release
        );
        incident(
            world,
            Cause::DeployFailed,
            &what,
            None,
            &[],
            (deploy.started, 1),
            0,
        );
    }
    let at = clock::utc;
    incident(
        world,
        Cause::Slow,
        "booking-api answered slowly: a report query held its database for 19 minutes",
        None,
        &[("booking-api", Effect::Slow)],
        (at(2026, 12, 15, 14, 2, 0), 19),
        0,
    );
    incident(
        world,
        Cause::ServerSilent,
        "win-1 stopped reporting: the host rebooted for updates outside its planned window",
        Some("win-1"),
        &[("intranet", Effect::NoData)],
        (at(2026, 12, 9, 11, 31, 0), 14),
        0,
    );
    incident(
        world,
        Cause::ServerSilent,
        "tor-2 stopped reporting: a switch was restarted",
        Some("tor-2"),
        &[("reports", Effect::NoData), ("crm-sync", Effect::NoData)],
        (at(2026, 11, 28, 3, 10, 0), 6),
        0,
    );
    incident(
        world,
        Cause::AppDown,
        "docs had nothing running after a release with a broken start command; it was rolled back",
        None,
        &[("docs", Effect::Down)],
        (at(2026, 11, 14, 9, 42, 0), 4),
        0,
    );
    incident(
        world,
        Cause::RestartLoop,
        "shop / web kept restarting until a bad variable was put right",
        None,
        &[("shop", Effect::Slow)],
        (at(2026, 10, 21, 16, 5, 0), 11),
        9,
    );
    incident(
        world,
        Cause::AppDown,
        "legacy-export had nothing running: its certificate had expired and its health check failed",
        None,
        &[("legacy-export", Effect::Down)],
        (at(2026, 9, 22, 7, 15, 0), 41),
        0,
    );
    incident(
        world,
        Cause::AppDown,
        "old-wiki had nothing running after its volume filled up",
        None,
        &[("old-wiki", Effect::Down)],
        (at(2026, 8, 30, 22, 40, 0), 12),
        0,
    );
    incident(
        world,
        Cause::Slow,
        "shop answered slowly while tor-2's disk was nearly full",
        Some("tor-2"),
        &[("shop", Effect::Slow)],
        (at(2026, 8, 4, 13, 20, 0), 33),
        0,
    );

    // What the releases that are live did to response times.
    let live: Vec<(String, u32, Timestamp)> = world
        .data
        .apps
        .iter()
        .filter_map(|app| {
            app.live_release()
                .map(|release| (app.name.clone(), release.version, release.at))
        })
        .collect();
    for (app, version, released) in live {
        let after = usual_ms(&app);
        let change = 0.8 + 0.4 * World::noise(&app, u64::from(version));
        let measured = (now.as_millis() - released.as_millis()) / 1_000 >= 15 * 60;
        world.data.analytics.impacts.push(Impact {
            app,
            version,
            at: released,
            before_ms: (f64::from(after) / change) as u32,
            after_ms: measured.then_some(after),
        });
    }
    world
        .data
        .analytics
        .impacts
        .sort_by_key(|impact| std::cmp::Reverse(impact.at));
}

/// Analytics only reads; it has no switches of its own.
pub fn scenarios() -> crate::Switches {
    Vec::new()
}
