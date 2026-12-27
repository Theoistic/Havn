//! The lines containers write: made up as they go, the newest kept at hand,
//! and made up again for whoever looks further back.

use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_core::data::cluster::ContainerState;
use havn_ui_core::data::work::{Before, Data, Level, LogLine, LogRange, Older};
use havn_ui_core::data::{Outcome, Receipt, Refusal, Why};

use super::EPOCH;
use crate::World;

/// The share of seconds in which a running container writes a line.
const LINE_RATE: f64 = 0.25;
/// Lines kept at hand for one app, and for all apps together.
const AT_HAND_PER_APP: usize = 120;
const AT_HAND: usize = 600;
/// Seconds of the past a search walks through before it scales up.
const OLDER_SCAN_SECS: u64 = 3_600;

pub fn load(
    world: &mut World,
    app: &str,
    range: LogRange,
    search: &str,
    before: Option<Before>,
) -> Outcome {
    world.app(app)?;
    world.data.work.older = Some(older(world, app, range, search, before));
    Ok(Receipt::silent())
}

/// `lines` is how many there are, if the page knows.
pub fn export(world: &World, app: &str, lines: Option<u32>) -> Outcome {
    world.app(app)?;
    if lines == Some(0) {
        return Err(Refusal::new(
            Why::Invalid,
            "There are no lines to download.",
        ));
    }
    let day = world.data.session.clock.date(world.now());
    let day = day.replace(' ', "-").to_lowercase();
    let count = lines.map_or(String::new(), |lines| format!(": {lines} lines"));
    Ok(Receipt::note(format!(
        "{app}-{day}.log is ready{count}. The simulated cluster has no file to hand over; a real server sends it to the browser here."
    )))
}

/// What `container` writes at `moment`, if anything. The same container
/// and moment always give the same line, so the past can be read again.
fn line_for(container: &str, web: bool, moment: u64) -> Option<(Level, String)> {
    if World::noise(container, moment) > LINE_RATE {
        return None;
    }
    let pick = World::noise(container, moment.wrapping_mul(31).wrapping_add(7));
    let number =
        |salt: u64, most: f64| (World::noise(container, moment.wrapping_add(salt)) * most) as u64;
    Some(if web {
        let path = [
            "/api/bookings",
            "/api/bookings/4821",
            "/",
            "/api/availability",
            "/assets/app.css",
        ][number(1, 5.0) as usize % 5];
        match pick {
            p if p < 0.55 => (Level::Info, format!("GET {path} 200 {}ms", 4 + number(2, 60.0))),
            p if p < 0.80 => (Level::Info, format!("POST /api/bookings 201 {}ms", 20 + number(3, 90.0))),
            p if p < 0.90 => (Level::Info, "GET /healthz 200 1ms".to_owned()),
            p if p < 0.965 => (
                Level::Warn,
                format!("GET /api/search?q=t%C3%B3rshavn 200 {}ms slow request (over 1000ms)", 1_100 + number(4, 900.0)),
            ),
            p if p < 0.99 => (
                Level::Error,
                "POST /api/bookings 500 the database did not answer within 5000ms".to_owned(),
            ),
            _ => (
                Level::Error,
                "Unhandled error: connection reset by peer\n    at Pool.acquire (pool.js:118)\n    at BookingRepo.find (repo.js:42)\n    at handler (routes/bookings.js:17)"
                    .to_owned(),
            ),
        }
    } else {
        let job = 4_000 + number(5, 900.0);
        match pick {
            p if p < 0.70 => (
                Level::Info,
                format!(
                    "Processed job confirmation_email#{job} in {}ms",
                    80 + number(6, 400.0)
                ),
            ),
            p if p < 0.90 => (
                Level::Info,
                format!(
                    "Queue depth {}, oldest job {}s",
                    number(7, 30.0),
                    number(8, 12.0)
                ),
            ),
            p if p < 0.97 => (
                Level::Warn,
                format!(
                    "Job invoice_sync#{job} tried again (attempt 2 of 5): upstream answered 429"
                ),
            ),
            _ => (
                Level::Error,
                format!("Job invoice_sync#{job} failed: upstream answered 503 five times"),
            ),
        }
    })
}

/// Adds a line written by `from`: its app, process and container.
pub fn write(
    data: &mut Data,
    at: Timestamp,
    from: (&str, &str, &str),
    level: Level,
    text: String,
    event: Option<&str>,
) {
    let (app, process, container) = from;
    data.logs.push(LogLine {
        at,
        app: app.to_owned(),
        process: process.to_owned(),
        container: container.to_owned(),
        level,
        text,
        event: event.map(str::to_owned),
    });
}

/// One second of every running container's output, written as of `at`.
pub fn write_all(world: &mut World, moment: u64, at: Timestamp) {
    /// A very large app does not get to flood the rest.
    const MOST_PER_APP_A_SECOND: usize = 12;
    let mut written: Vec<(String, usize)> = Vec::new();
    let mut lines = Vec::new();
    let mut restarted = Vec::new();
    for container in &world.data.cluster.containers {
        // The first sight of a container is not a restart.
        let seen = world
            .work
            .restarts_seen
            .insert(container.id.clone(), container.restarts);
        if seen.is_some_and(|seen| seen != container.restarts) {
            restarted.push((
                container.app.clone(),
                container.process.clone(),
                container.id.clone(),
                container.last_exit,
            ));
        }
        if container.state != ContainerState::Running {
            continue;
        }
        let web = world
            .data
            .app(&container.app)
            .and_then(|app| app.process(&container.process))
            .is_none_or(|process| process.web);
        let Some((level, text)) = line_for(&container.id, web, moment) else {
            continue;
        };
        let count = match written.iter_mut().find(|(app, _)| *app == container.app) {
            Some((_, count)) => count,
            None => {
                written.push((container.app.clone(), 0));
                &mut written.last_mut().expect("just pushed").1
            }
        };
        if *count >= MOST_PER_APP_A_SECOND {
            continue;
        }
        *count += 1;
        lines.push((
            container.app.clone(),
            container.process.clone(),
            container.id.clone(),
            level,
            text,
        ));
    }

    // A container near its memory limit says so before it is killed.
    for (app, process) in world.flaky.clone() {
        for container in world.data.cluster.of_process(&app, &process) {
            let share = container.memory_ratio().unwrap_or(0.0);
            if container.state == ContainerState::Running && share > 0.9 && moment.is_multiple_of(5)
            {
                lines.push((
                    app.clone(),
                    process.clone(),
                    container.id.clone(),
                    Level::Warn,
                    format!("Memory at {:.0}% of its limit", share * 100.0),
                ));
            }
        }
    }

    let data = &mut world.data.work;
    for (app, process, container, exit) in restarted {
        let why = match exit {
            Some(137) => "restarted: it was killed for running out of memory (exit 137)".to_owned(),
            Some(code) => format!("restarted: it exited with code {code}"),
            None => "restarted".to_owned(),
        };
        write(
            data,
            at,
            (&app, &process, &container),
            Level::Error,
            why,
            Some("restarted"),
        );
    }
    for (app, process, container, level, text) in lines {
        write(data, at, (&app, &process, &container), level, text, None);
    }
}

/// Keeps the newest lines: so many per app, so many in all.
pub fn trim(world: &mut World) {
    let apps: Vec<String> = world.data.apps.iter().map(|app| app.name.clone()).collect();
    let data = &mut *world.data;
    let containers = data.cluster.containers.iter();
    let live: Vec<&str> = containers.map(|c| c.id.as_str()).collect();
    let data = &mut data.work;
    world
        .work
        .restarts_seen
        .retain(|id, _| live.contains(&id.as_str()));
    let mut kept: Vec<(String, usize)> = Vec::new();
    let mut keep = vec![false; data.logs.len()];
    for (index, line) in data.logs.iter().enumerate().rev() {
        // An app that is gone takes its lines with it.
        if !apps.contains(&line.app) {
            continue;
        }
        let count = match kept.iter_mut().find(|(app, _)| *app == line.app) {
            Some((_, count)) => count,
            None => {
                kept.push((line.app.clone(), 0));
                &mut kept.last_mut().expect("just pushed").1
            }
        };
        if *count < AT_HAND_PER_APP {
            *count += 1;
            keep[index] = true;
        }
    }
    let mut index = 0;
    data.logs.retain(|_| {
        index += 1;
        keep[index - 1]
    });
    let excess = data.logs.len().saturating_sub(AT_HAND);
    data.logs.drain(..excess);
}

/// Answers a request for lines further back than what is kept at hand: the
/// newest, or those before a place in an earlier answer.
fn older(world: &World, app: &str, range: LogRange, search: &str, before: Option<Before>) -> Older {
    let now = world.now();
    let as_of = before.map_or(now, |before| before.as_of);
    let kept_secs = u64::from(world.data.work.log_days) * 86_400;
    let window = range.seconds().min(kept_secs).max(1);
    let needle = search.trim().to_lowercase();
    let containers: Vec<(String, String, bool)> = world
        .data
        .cluster
        .of_app(app)
        .map(|c| {
            let web = world
                .data
                .app(app)
                .and_then(|found| found.process(&c.process))
                .is_none_or(|process| process.web);
            (c.id.clone(), c.process.clone(), web)
        })
        .collect();

    let since = now.duration_since(as_of).as_secs();
    let moment = (world.second + EPOCH).saturating_sub(since);
    let of_second = |back: u64| {
        let (needle, containers) = (&needle, &containers);
        containers.iter().filter_map(move |(id, process, web)| {
            let (level, text) = line_for(id, *web, moment.saturating_sub(back))?;
            let is_match =
                needle.is_empty() || text.to_lowercase().contains(needle) || id.contains(needle);
            is_match.then(|| LogLine {
                at: as_of.minus(Duration::from_secs(back)),
                app: app.to_owned(),
                process: process.clone(),
                container: id.clone(),
                level,
                text,
                event: None,
            })
        })
    };
    // What the part that is walked through says about the whole.
    let scanned = window.min(OLDER_SCAN_SECS);
    let total = before.map_or_else(
        || (0..scanned).flat_map(of_second).count() as u64 * window / scanned,
        |before| before.total,
    );
    let newer = before.map_or(0, |before| total.saturating_sub(before.lines));
    // Someone who goes on is led past that part.
    let walked = before.map_or(scanned, |_| window);
    let mut lines: Vec<LogLine> = (0..walked)
        .flat_map(of_second)
        .skip(newer as usize)
        .take(Older::MOST + 1)
        .collect();
    let goes_on = lines.len() > Older::MOST;
    lines.truncate(Older::MOST);
    lines.reverse();
    // The total is an estimate until the last page, which no line follows.
    let so_far = newer + lines.len() as u64;
    let total = if before.is_some() && !goes_on {
        so_far
    } else {
        total.max(so_far + u64::from(goes_on))
    };
    Older {
        app: app.to_owned(),
        range,
        search: search.trim().to_owned(),
        as_of,
        earlier: total.saturating_sub(so_far),
        lines,
        total,
        kept_from: as_of.minus(Duration::from_secs(kept_secs)),
    }
}
