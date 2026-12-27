//! Analytics: the incident list every figure on the page is worked out
//! from, and the weekly load pattern.
//!
//! Incidents are recorded from what really happens: a server not reporting
//! (the runtime not answering), an app with nothing running, a process
//! restarting again and again, a deploy that failed. What counts as one is
//! shared with the simulation ([`going_on`]). The availability strips and
//! tiles are derived from that list by the page itself, so they cannot
//! disagree with it.
//!
//! Requests, failed requests and response times are what the reverse proxy
//! measured, minute by minute ([`record_traffic`]), folded into hours; each
//! app's usual p95 is the middle of its last day's hours. Without the proxy
//! nothing measures them, and the page says "not measured".
//!
//! What is not real yet stays empty rather than made up:
//!
//! - the "slow" incidents and what each release did to response times, so
//!   `impacts` stays empty;
//! - the load pattern is the cores the apps' containers used, hour by
//!   hour, until request counts exist.

use std::collections::{BTreeMap, BTreeSet};

use havn_types::Timestamp;
use havn_types::routing::TrafficMinute;
use havn_ui_contract::data::analytics::{
    Cause, Effect, Incident, Ongoing, TRAFFIC_KEPT_HOURS, TrafficHour, going_on,
};
use havn_ui_contract::data::config::HAVN;
use serde::{Deserialize, Serialize};

use crate::world::{World, bring_back};

/// Incidents are kept for 13 months.
const KEPT_SECS: i64 = 396 * 86_400;

/// The bookkeeping behind the incident list.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Book {
    next_id: u32,
    /// Things that look wrong but not yet for long enough, and since when.
    suspects: BTreeMap<String, Timestamp>,
    /// Deploys already looked at once they ended.
    seen_deploys: BTreeSet<u32>,
    /// The figures the load pattern was last worked out from: the newest
    /// hour, and how many hours in all. The number alone stays the same
    /// once the oldest hours go as new ones come.
    load_from: Option<(i64, usize)>,
    /// The proxy's figures of the last two hours, by app and minute: the
    /// proxy hands over the same minutes more than once, the newest wins.
    minutes: BTreeMap<String, BTreeMap<i64, Measured>>,
}

/// The server's clock was ahead: nothing looks wrong since a time that is
/// still to come, and no figures are of one.
pub fn clock_set_back(world: &mut World) {
    let now = world.now();
    let book = &mut world.insight.analytics;
    bring_back(book.suspects.values_mut(), now);
    for minutes in book.minutes.values_mut() {
        minutes.retain(|at, _| *at <= now.as_millis());
    }
    let analytics = &mut world.data.analytics;
    analytics.traffic.retain(|hour| hour.hour <= now);
}

/// One app's requests in one minute, as the proxy counted them.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct Measured {
    requests: u64,
    errors: u64,
    p95_ms: u32,
}

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;

/// Takes in what the reverse proxy measured, and works out the hours those
/// minutes belong to and each app's usual response time again.
pub fn record_traffic(world: &mut World, minutes: Vec<TrafficMinute>) {
    let now = world.now();
    let analytics = &mut world.data.analytics;
    analytics.measuring_since.get_or_insert(now);
    let book = &mut world.insight.analytics;
    let mut touched = BTreeSet::new();
    for minute in minutes {
        // The proxy serves Havn's own pages too; those are not an app's.
        if minute.app == HAVN {
            continue;
        }
        let at = minute.minute.as_millis().div_euclid(MINUTE_MS) * MINUTE_MS;
        touched.insert((minute.app.clone(), at - at.rem_euclid(HOUR_MS)));
        book.minutes.entry(minute.app).or_default().insert(
            at,
            Measured {
                requests: minute.requests,
                errors: minute.errors,
                p95_ms: minute.p95_ms,
            },
        );
    }
    let kept_from = now.as_millis() - 2 * HOUR_MS;
    book.minutes.retain(|_, minutes| {
        minutes.retain(|at, _| *at >= kept_from);
        !minutes.is_empty()
    });

    for (app, hour) in touched {
        let of_hour = book
            .minutes
            .get(&app)
            .into_iter()
            .flat_map(|minutes| minutes.range(hour..hour + HOUR_MS))
            .map(|(_, measured)| measured);
        let mut figures = TrafficHour {
            app: app.clone(),
            hour: Timestamp::from_millis(hour),
            requests: 0,
            errors: 0,
            p95_ms: None,
        };
        for measured in of_hour {
            figures.requests += measured.requests;
            figures.errors += measured.errors;
            if measured.requests > 0 {
                figures.p95_ms = figures.p95_ms.max(Some(measured.p95_ms));
            }
        }
        let traffic = &mut world.data.analytics.traffic;
        match traffic
            .iter_mut()
            .find(|kept| kept.app == app && kept.hour.as_millis() == hour)
        {
            Some(kept) => *kept = figures,
            None => traffic.push(figures),
        }
    }
    let analytics = &mut world.data.analytics;
    analytics.traffic.sort_by_key(|hour| hour.hour);
    let oldest = now.as_millis() - TRAFFIC_KEPT_HOURS as i64 * HOUR_MS;
    analytics
        .traffic
        .retain(|hour| hour.hour.as_millis() >= oldest);
    analytics.response_ms = usual_response(&analytics.traffic, now);
}

/// Each app's usual p95: the middle of its measured hours of the last day.
fn usual_response(traffic: &[TrafficHour], now: Timestamp) -> Vec<(String, u32)> {
    let day_ago = now.as_millis() - 24 * HOUR_MS;
    let mut by_app: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
    for hour in traffic
        .iter()
        .filter(|hour| hour.hour.as_millis() >= day_ago)
    {
        if let Some(p95) = hour.p95_ms {
            by_app.entry(&hour.app).or_default().push(p95);
        }
    }
    by_app
        .into_iter()
        .map(|(app, mut p95s)| {
            p95s.sort_unstable();
            (app.to_owned(), p95s[p95s.len() / 2])
        })
        .collect()
}

/// `away` is given when Havn was not running until now: the last moment it
/// was.
pub fn tick(world: &mut World, away: Option<Timestamp>) {
    let now = world.now();
    if world.data.analytics.since.is_none() {
        // A fresh installation: figures begin now, and what ended before
        // is not news.
        world.data.analytics.since = Some(now);
        world.insight.analytics.seen_deploys =
            world.data.deploys.iter().map(|deploy| deploy.id).collect();
    }
    // What each release did to response times is not worked out yet.
    world.data.analytics.impacts.clear();
    let apps = &world.data.apps;
    world
        .data
        .analytics
        .traffic
        .retain(|hour| apps.iter().any(|app| app.name == hour.app));

    if let Some(from) = away {
        note_absence(world, from);
    }
    track_incidents(world);
    note_deploys(world);
    world.data.analytics.incidents.retain(|incident| {
        incident
            .to
            .is_none_or(|to| (now.as_millis() - to.as_millis()) / 1_000 <= KEPT_SECS)
    });
    work_out_load(world);
}

/// Nothing is known about the time Havn was not running, so it is an
/// incident of its own, over by now. What an incident from before still
/// covers is not said twice.
fn note_absence(world: &mut World, from: Timestamp) {
    let ongoing: Vec<&Incident> = world
        .data
        .analytics
        .incidents
        .iter()
        .filter(|incident| incident.to.is_none())
        .collect();
    if ongoing
        .iter()
        .any(|incident| incident.cause == Cause::ServerSilent)
    {
        return;
    }
    let affected = world
        .data
        .apps
        .iter()
        .filter(|app| app.runs())
        .filter(|app| {
            !ongoing
                .iter()
                .flat_map(|incident| &incident.affected)
                .any(|(name, _)| *name == app.name)
        })
        .map(|app| (app.name.clone(), Effect::NoData))
        .collect();
    let node = world.setting.node.clone();
    let now = world.now();
    world.data.analytics.record(
        Ongoing {
            key: format!("away:{node}"),
            cause: Cause::ServerSilent,
            what: format!("Havn was not running on {node}"),
            server: Some(node),
            affected,
            since: from,
            restarts: 0,
        },
        Some(now),
        &mut world.insight.analytics.next_id,
    );
}

/// Opens and closes incidents by what is wrong right now.
fn track_incidents(world: &mut World) {
    let now = world.now();
    let restarted = world.insight.restarts.lately(now);
    let found = going_on(&world.data, &restarted);
    let book = &mut world.insight.analytics;
    world
        .data
        .analytics
        .track(found, now, &mut book.suspects, &mut book.next_id);
}

/// A deploy that failed is an incident, over as soon as it is known.
fn note_deploys(world: &mut World) {
    let now = world.now();
    let book = &mut world.insight.analytics;
    for deploy in &world.data.deploys {
        if deploy.state.is_active() || !book.seen_deploys.insert(deploy.id) {
            continue;
        }
        if let Some(failed) = Ongoing::failed_deploy(deploy) {
            let ended = Some(deploy.ended.unwrap_or(now));
            world
                .data
                .analytics
                .record(failed, ended, &mut book.next_id);
        }
    }
    // Deploys that are gone (with their app) need not be remembered.
    let known: BTreeSet<u32> = world.data.deploys.iter().map(|deploy| deploy.id).collect();
    book.seen_deploys.retain(|id| known.contains(id));
}

/// Load by weekday and hour, in the installation's time: the cores all
/// apps used together in each hour of the week, as a share of the busiest.
/// Worked out again whenever another hour of figures is in.
fn work_out_load(world: &mut World) {
    let history = &world.insight.history;
    let newest = history
        .tracks()
        .filter_map(|track| track.hours.back())
        .map(|hour| hour.at.as_millis())
        .max();
    let from = newest.map(|at| (at, history.tracks().map(|track| track.hours.len()).sum()));
    if from == world.insight.analytics.load_from {
        return;
    }
    let mut cores_by_hour: BTreeMap<i64, f64> = BTreeMap::new();
    for track in history.tracks() {
        for hour in &track.hours {
            *cores_by_hour.entry(hour.at.as_millis()).or_default() += f64::from(hour.cores);
        }
    }
    world.insight.analytics.load_from = from;
    if cores_by_hour.is_empty() {
        world.data.analytics.load.clear();
        return;
    }
    let clock = world.clock();
    let mut sums = [[(0.0, 0u32); 24]; 7];
    for (at, cores) in cores_by_hour {
        let civil = clock.civil(Timestamp::from_millis(at));
        let slot = &mut sums[civil.weekday as usize % 7][civil.hour as usize % 24];
        slot.0 += cores;
        slot.1 += 1;
    }
    let means: Vec<Vec<f64>> = sums
        .iter()
        .map(|day| {
            day.iter()
                .map(|(sum, count)| {
                    if *count == 0 {
                        0.0
                    } else {
                        sum / f64::from(*count)
                    }
                })
                .collect()
        })
        .collect();
    let busiest = means.iter().flatten().copied().fold(0.0, f64::max);
    world.data.analytics.load = means
        .into_iter()
        .map(|day| {
            day.into_iter()
                .map(|mean| if busiest > 0.0 { mean / busiest } else { 0.0 })
                .collect()
        })
        .collect();
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;
    use crate::process_history::{Hour, ProcessHistory, Track};

    /// A month of hours from hour `first` on, all alike but for hour 744.
    fn month(first: i64) -> ProcessHistory {
        let mut track = Track::default();
        track.hours = (first..first + 744)
            .map(|hour| Hour {
                at: Timestamp::from_millis(hour * HOUR_MS),
                minutes: 60,
                cores: if hour == 744 { 9.0 } else { 1.0 },
                memory_peak: 0.0,
                memory_p99: 0.0,
            })
            .collect::<VecDeque<_>>();
        serde_json::from_value(serde_json::json!({ "tracks": [track] })).unwrap()
    }

    #[test]
    fn the_load_pattern_still_follows_once_a_month_of_hours_is_kept() {
        let mut world = World::new(Timestamp::from_millis(0));
        world.insight.history = month(0);
        work_out_load(&mut world);
        let before = world.data.analytics.load.clone();
        assert!(before.iter().flatten().all(|share| *share == 1.0));

        // An hour later there are as many hours as before, one of them new.
        world.insight.history = month(1);
        work_out_load(&mut world);
        assert_ne!(world.data.analytics.load, before);
    }
}
