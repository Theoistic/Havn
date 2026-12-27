//! Log lines: taken in from what the collector heard, kept at hand in the
//! snapshot and in the store, and searched for the log page's longer
//! ranges.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use havn_runtime_api::LogSource;
use havn_types::{ByteSize, Timestamp};
use havn_ui_contract::clock;
use havn_ui_contract::data::deploys::{LogEntry, StepKind};
use havn_ui_contract::data::work::{
    Before, Level, LogFilter, LogLine, LogRange, Older, OutputLine,
};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};
use havn_ui_contract::format;

use super::commands;
use super::level::{Entry, MOST_LINES_IN_ONE};
use super::once::{self, Purpose};
use super::store::{Pages, shelf_of};
use crate::deploys;
use crate::downloads::Contents;
use crate::observe::{Listed, Listing, Observation};
use crate::world::World;

/// Lines kept at hand for one app, and for all apps together.
pub const AT_HAND_PER_APP: usize = 120;
pub const AT_HAND: usize = 600;
/// The most bytes of lines in one file. It waits in memory to be fetched.
const FILE_MOST: usize = 16 << 20;
/// How often old lines are let go.
const SWEEP_EVERY_SECS: i64 = 3_600;

/// Where a line goes.
enum Writer {
    /// Into the logs of an app.
    App {
        app: String,
        process: String,
        container: String,
    },
    /// Onto the page of a one-off command.
    Command(u64),
    /// Into the log of a deploy whose release command it is.
    Deploy(u32),
}

/// Takes in the lines the collector heard, and marks restarts.
pub fn take(world: &mut World, observation: &Observation) {
    let now = world.now();
    for (server, reading) in &observation.servers {
        if let Listing::Said(listed) = &reading.listing {
            forget_cursors_of_gone_containers(world, server, listed);
        }
    }

    let mut new_lines = restart_lines(world);
    // Where in `new_lines` each container's last entry is.
    let mut last_of: BTreeMap<String, usize> = BTreeMap::new();
    let mut output: BTreeMap<u64, Vec<OutputLine>> = BTreeMap::new();
    let mut of_deploys: BTreeMap<u32, Vec<LogEntry>> = BTreeMap::new();
    let servers = observation.servers.iter();
    let heard = servers.flat_map(|(server, reading)| {
        let lines = reading.heard.lines.iter();
        lines.map(move |heard| (server, heard))
    });
    for (server, heard) in heard {
        let read = world.work.cursors.entry(server.clone()).or_default();
        let read = read
            .entry(heard.runtime_id.as_str().to_owned())
            .or_insert(0);
        if heard.position < *read {
            continue;
        }
        *read = heard.position + 1;
        match writer(world, server, &heard.container) {
            Some(Writer::App {
                app,
                process,
                container,
            }) => {
                let entries = &mut world.work.entries;
                let last = entries.get_mut(&container);
                let level = match last.filter(|entry| entry.continues_with(&heard.text)) {
                    Some(entry) => {
                        entry.add(&heard.text);
                        let line = last_of.get(&container);
                        let line = line.and_then(|index| new_lines.get_mut(*index));
                        if let Some(line) =
                            line.filter(|line| line.text.lines().count() < MOST_LINES_IN_ONE)
                        {
                            line.text.push('\n');
                            line.text.push_str(&heard.text);
                            line.level = entry.level;
                            continue;
                        }
                        // It is full, or was kept by the last tick already.
                        // The rest is a line beside it, as serious.
                        entry.level
                    }
                    None => {
                        let entry = Entry::new(&heard.text);
                        let level = entry.level;
                        entries.insert(container.clone(), entry);
                        level
                    }
                };
                last_of.insert(container.clone(), new_lines.len());
                new_lines.push(LogLine {
                    at: now,
                    app,
                    process,
                    container,
                    level,
                    text: heard.text.clone(),
                    event: None,
                });
            }
            Some(Writer::Command(id)) => output.entry(id).or_default().push(OutputLine {
                at: now,
                text: heard.text.clone(),
                is_error: heard.source == LogSource::Stderr,
            }),
            Some(Writer::Deploy(id)) => of_deploys.entry(id).or_default().push(LogEntry {
                at: now,
                step: StepKind::ReleaseCommand,
                text: heard.text.clone(),
                is_error: heard.source == LogSource::Stderr,
            }),
            None => {}
        }
    }
    for (id, lines) in output {
        commands::print(world, id, lines);
    }
    for (id, lines) in of_deploys {
        deploys::write(world, id, lines);
    }
    let onces = &world.work.onces;
    world.work.entries.retain(|container, _| {
        world.data.container(container).is_some() || onces.iter().any(|once| once.key == *container)
    });
    keep(world, new_lines);
}

/// Who wrote the lines of `container` on `server`, which may be a one-off
/// container.
fn writer(world: &World, server: &str, container: &str) -> Option<Writer> {
    let found = world.data.container(container);
    if let Some(found) = found.filter(|found| found.node == server) {
        return Some(Writer::App {
            app: found.app.clone(),
            process: found.process.clone(),
            container: container.to_owned(),
        });
    }
    match once::purpose_of(world, server, container)? {
        // A job's output is part of its app's logs, under the job's name.
        Purpose::Run(id) => {
            let run = world.data.work.runs.iter().find(|run| run.id == id)?;
            Some(Writer::App {
                app: run.app.clone(),
                process: run.job.clone(),
                container: container.to_owned(),
            })
        }
        // A command's output stays with the command, and is not kept as
        // long as logs are: it may hold what someone looked up by hand.
        Purpose::Command(id) => Some(Writer::Command(id)),
        Purpose::Release(id) => Some(Writer::Deploy(id)),
    }
}

/// Positions are only remembered for containers the runtime still has. A
/// runtime that starts empty (the mock, after a restart of Havn) may reuse
/// ids, and must not have its new containers' lines skipped.
fn forget_cursors_of_gone_containers(world: &mut World, server: &str, listed: &Listed) {
    let all = listed.containers.values().chain(listed.onces.values());
    let present: BTreeSet<&str> = all.map(|seen| seen.runtime_id.as_str()).collect();
    if let Some(read) = world.work.cursors.get_mut(server) {
        read.retain(|id, _| present.contains(id.as_str()));
    }
}

/// A line for each container that restarted since the last tick, saying
/// why.
fn restart_lines(world: &mut World) -> Vec<LogLine> {
    let now = world.now();
    let mut lines = Vec::new();
    let mut marked = BTreeMap::new();
    for container in &world.data.cluster.containers {
        let before = world.work.restarts_marked.get(&container.id).copied();
        // The first sight of a container is not a restart.
        if before.is_some_and(|before| container.restarts > before) {
            let text = match container.last_exit {
                Some(137) => {
                    "restarted: it was killed for running out of memory (exit 137)".to_owned()
                }
                Some(code) => format!("restarted: it exited with code {code}"),
                None => "restarted".to_owned(),
            };
            lines.push(LogLine {
                at: now,
                app: container.app.clone(),
                process: container.process.clone(),
                container: container.id.clone(),
                level: Level::Error,
                text,
                event: Some("restarted".to_owned()),
            });
        }
        marked.insert(container.id.clone(), container.restarts);
    }
    world.work.restarts_marked = marked;
    lines
}

/// Puts new lines into the store and at hand, and keeps at hand only the
/// newest.
fn keep(world: &mut World, lines: Vec<LogLine>) {
    if !lines.is_empty() {
        let mut by_shelf: BTreeMap<String, Vec<LogLine>> = BTreeMap::new();
        for line in &lines {
            if let Some(app) = world.data.app(&line.app) {
                by_shelf
                    .entry(shelf_of(&app.name, app.created))
                    .or_default()
                    .push(line.clone());
            }
        }
        let mut failure = None;
        for (shelf, lines) in by_shelf {
            if let Err(error) = world.work.store.append(&shelf, &lines) {
                failure = Some(error);
            }
        }
        report(world, failure);
    }

    world.data.work.logs.extend(lines);
    trim(world);
}

/// Says once when the store stops taking lines, and once when it takes
/// them again.
fn report(world: &mut World, failure: Option<std::io::Error>) {
    match failure {
        Some(error) if !world.work.store_failing => {
            tracing::error!(%error, "log lines could not be kept on disk");
            world.work.store_failing = true;
        }
        None if world.work.store_failing => {
            tracing::info!("log lines are kept on disk again");
            world.work.store_failing = false;
        }
        _ => {}
    }
}

/// Keeps the newest lines at hand: so many per app, so many in all. When
/// there are too many in all, the apps with the most give up their oldest
/// first, so a very large app does not push the others' lines out. An app
/// that is gone takes its lines with it.
fn trim(world: &mut World) {
    let apps: BTreeSet<&str> = world
        .data
        .apps
        .iter()
        .map(|app| app.name.as_str())
        .collect();
    let logs = &mut world.data.work.logs;
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for line in logs.iter().filter(|line| apps.contains(line.app.as_str())) {
        *counts.entry(line.app.as_str()).or_default() += 1;
    }
    let share = share(&counts.into_values().collect::<Vec<_>>());
    let mut kept: BTreeMap<String, usize> = BTreeMap::new();
    let mut keep = vec![false; logs.len()];
    for (index, line) in logs.iter().enumerate().rev() {
        if !apps.contains(line.app.as_str()) {
            continue;
        }
        let count = kept.entry(line.app.clone()).or_default();
        if *count < share {
            *count += 1;
            keep[index] = true;
        }
    }
    let mut keep = keep.into_iter();
    logs.retain(|_| keep.next().unwrap_or(false));
}

/// The most lines any one app keeps at hand, given how many each has: as
/// many as fit in all, up to the most for one app.
fn share(counts: &[usize]) -> usize {
    let fits = |share: usize| {
        counts
            .iter()
            .map(|count| (*count).min(share))
            .sum::<usize>()
            <= AT_HAND
    };
    (0..=AT_HAND_PER_APP)
        .rev()
        .find(|share| fits(*share))
        .unwrap_or(0)
}

/// How long lines are kept.
fn kept_for(world: &World) -> Duration {
    Duration::from_secs(u64::from(world.data.work.log_days) * 86_400)
}

/// Lets go of lines older than logs are kept, and of apps that are gone.
/// Once an hour, and at once when an app went.
pub fn sweep(world: &mut World) {
    let now = world.now();
    let shelves: BTreeSet<String> = world
        .data
        .apps
        .iter()
        .map(|app| shelf_of(&app.name, app.created))
        .collect();
    let due = world
        .work
        .swept
        .is_none_or(|swept| (now.as_millis() - swept.as_millis()) / 1_000 >= SWEEP_EVERY_SECS);
    let an_app_went = !world.work.shelves.is_subset(&shelves);
    if !due && !an_app_went {
        world.work.shelves = shelves;
        return;
    }
    let keep_from = now.minus(kept_for(world));
    match world.work.store.sweep(&shelves, keep_from) {
        Ok(Some(trimmed)) => {
            tracing::warn!("the log store was full: lines from before {trimmed:?} were let go");
            world.work.trimmed_until = Some(trimmed);
        }
        Ok(None) => {}
        Err(error) => tracing::error!(%error, "old log lines could not be let go"),
    }
    world.work.swept = Some(now);
    world.work.shelves = shelves;
}

/// Lines to be read from the store for a viewer. That can take seconds, so
/// the engine does it once it has let go of its lock ([`Reading::run`]).
#[derive(Clone, Debug)]
pub struct Reading {
    app: String,
    range: LogRange,
    /// From when, and until when.
    span: (Timestamp, Timestamp),
    pages: Pages,
    into: Into,
}

/// What becomes of the lines.
#[derive(Clone, Debug)]
enum Into {
    /// An answer for the page.
    Page {
        number: u64,
        search: String,
        before: Option<Before>,
        kept_from: Timestamp,
    },
    File(File),
}

/// What was read.
pub enum Read {
    /// An answer for the page, and which search it is of. The numbers count
    /// up, so an answer that is late is known to be.
    Page(u64, Older),
    File(File),
}

/// Lines for a viewer to download: the newest that `filter` lets through.
#[derive(Clone, Debug)]
pub struct File {
    name: String,
    filter: LogFilter,
    /// Only so many, if it says so.
    most: usize,
    lines: VecDeque<String>,
    bytes: usize,
    /// How many lines did not fit into it.
    left_out: usize,
}

/// Makes ready to read what `app` wrote in `range`, up to `until`. Answers
/// from when its lines are still there, too.
fn read(
    world: &World,
    app: &str,
    range: LogRange,
    until: Option<Timestamp>,
    into: impl FnOnce(Timestamp) -> Into,
) -> Result<Reading, Refusal> {
    let found = world.app(app)?;
    let shelf = shelf_of(&found.name, found.created);
    let now = world.now();
    let kept_for = kept_for(world);
    let until = until.map_or(now, |until| until.clamp(now.minus(kept_for), now));
    let kept_from = until.minus(kept_for);
    let kept_from = world
        .work
        .trimmed_until
        .map_or(kept_from, |trimmed| trimmed.max(kept_from));
    let window = Duration::from_secs(range.seconds().max(1));
    let span = (until.minus(window).max(kept_from), until);
    Ok(Reading {
        app: app.to_owned(),
        range,
        span,
        pages: world.work.store.pages(&shelf, span),
        into: into(kept_from),
    })
}

/// Makes ready to answer a request for lines further back than those at
/// hand: the newest that hold `search`, or those before a place in an
/// earlier answer.
pub fn load(
    world: &mut World,
    app: &str,
    range: LogRange,
    search: &str,
    before: Option<Before>,
) -> Outcome {
    let number = world.work.searches + 1;
    let until = before.map(|before| before.as_of);
    let reading = read(world, app, range, until, |kept_from| Into::Page {
        number,
        search: search.trim().to_owned(),
        before,
        kept_from,
    })?;
    world.work.searches = number;
    world.work.reading = Some(reading);
    Ok(Receipt::silent())
}

/// Lines as a file: the newest `lines` that `filter` lets through, up to
/// `until`, of those at hand or of everything written in `range`.
pub fn export(
    world: &mut World,
    app: &str,
    lines: Option<u32>,
    range: LogRange,
    filter: LogFilter,
    until: Option<Timestamp>,
) -> Outcome {
    let day = world.clock().date(world.now());
    let mut file = File {
        name: format!("{app}-{}.log", day.replace(' ', "-").to_lowercase()),
        filter,
        most: lines.map_or(usize::MAX, |lines| lines as usize),
        lines: VecDeque::new(),
        bytes: 0,
        left_out: 0,
    };
    if range != LogRange::Live {
        let reading = read(world, app, range, until, |_| Into::File(file))?;
        world.work.reading = Some(reading);
        return Ok(Receipt::silent());
    }
    world.app(app)?;
    for line in &world.data.work.logs {
        if line.app == app && until.is_none_or(|until| line.at <= until) {
            file.take(line);
        }
    }
    file.offer(world, world.viewer())
}

impl Reading {
    /// Whether it gathers lines without an end to them.
    pub fn is_file(&self) -> bool {
        matches!(self.into, Into::File(_))
    }

    pub fn run(self) -> Result<Read, Refusal> {
        let app = self.app.clone();
        self.read().map_err(|error| {
            Refusal::new(
                Why::Failed,
                format!("The logs of {app} could not be read: {error}."),
            )
        })
    }

    fn read(self) -> std::io::Result<Read> {
        match self.into {
            Into::Page {
                number,
                search,
                before,
                kept_from,
            } => {
                let filter = LogFilter {
                    search,
                    ..LogFilter::default()
                };
                let passes = |line: &LogLine| filter.passes(line);
                let first = |lines| self.pages.search(self.span, passes, lines, Older::MOST);
                let mut found = first(before.map_or(u64::MAX, |before| before.lines))?;
                if let Some(before) = before
                    && let Some(gone @ 1..) = before.total.checked_sub(found.total)
                {
                    // The oldest were let go since: the rest count from there.
                    let lines = before.lines.saturating_sub(gone);
                    found = first(lines.max(Older::MOST as u64))?;
                }
                let older = Older {
                    app: self.app,
                    range: self.range,
                    search: filter.search,
                    as_of: self.span.1,
                    lines: found.lines,
                    total: found.total,
                    earlier: found.earlier,
                    kept_from,
                };
                Ok(Read::Page(number, older))
            }
            Into::File(mut file) => {
                self.pages.read(self.span, |line| file.take(&line))?;
                Ok(Read::File(file))
            }
        }
    }
}

impl File {
    /// Adds `line` if it is to be in it. The oldest give way when there are
    /// too many.
    fn take(&mut self, line: &LogLine) {
        if !self.filter.passes(line) {
            return;
        }
        let line = format!("{} {} {}\n", clock::iso(line.at), line.container, line.text);
        self.bytes += line.len();
        self.lines.push_back(line);
        while self.lines.len() > self.most || self.bytes > FILE_MOST {
            let Some(oldest) = self.lines.pop_front() else {
                break;
            };
            self.bytes -= oldest.len();
            self.left_out += 1;
        }
    }

    /// Has it wait for `viewer`.
    pub fn offer(self, world: &mut World, viewer: String) -> Outcome {
        let count = self.lines.len();
        if count == 0 {
            return Refusal::err(Why::Invalid, "There are no lines to download.");
        }
        let name = &self.name;
        let is_full = self.left_out > 0 && count < self.most;
        let note = if is_full {
            format!(
                "{name} is ready: the newest {count} of {} lines, because a file holds {} at most.",
                count + self.left_out,
                format::bytes(ByteSize(FILE_MOST as u64))
            )
        } else {
            format!("{name} is ready: {count} lines.")
        };
        let text = Contents::Text(self.lines.into_iter().collect());
        let file = world.offer_to(viewer, name, "text/plain; charset=utf-8", text);
        Ok(Receipt::file(note, file))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_has_the_newest_lines_that_fit_and_says_how_many_do_not() {
        let mut world = World::new(Timestamp::from_millis(0));
        let mut file = File {
            name: "shop-1-jan.log".to_owned(),
            filter: LogFilter::default(),
            most: usize::MAX,
            lines: VecDeque::new(),
            bytes: 0,
            left_out: 0,
        };
        let mut line = LogLine {
            at: world.now(),
            app: "shop".to_owned(),
            process: "web".to_owned(),
            container: "shop-web-r1-0".to_owned(),
            level: Level::Info,
            text: String::new(),
            event: None,
        };
        for number in 0..5 {
            line.text = format!("{number}{}", "x".repeat(FILE_MOST / 4));
            file.take(&line);
        }
        assert!(file.lines[0].contains(" 2x"), "0 and 1 gave way");
        let ready = file.offer(&mut world, "ann".to_owned()).unwrap();
        assert_eq!(
            ready.note.unwrap(),
            "shop-1-jan.log is ready: the newest 3 of 5 lines, because a file holds 16 MiB at most."
        );
    }

    #[test]
    fn a_page_goes_on_where_the_last_ended_when_the_oldest_lines_went() {
        let day = 86_400_000;
        let mut world = World::new(Timestamp::from_millis(20_000 * day));
        let create = havn_ui_contract::data::apps::Cmd::Create {
            name: "shop".to_owned(),
        };
        crate::apps::exec(&mut world, create).unwrap();
        // 400 lines, 100 of them a day before the others.
        let lines: Vec<LogLine> = (0..400)
            .map(|n| LogLine {
                at: Timestamp::from_millis((20_000 + i64::from(n >= 100)) * day + n),
                app: "shop".to_owned(),
                process: "web".to_owned(),
                container: "shop-web-r1-0".to_owned(),
                level: Level::Info,
                text: format!("line {n}"),
                event: None,
            })
            .collect();
        let shelf = shelf_of("shop", world.data.apps[0].created);
        world.work.store.append(&shelf, &lines).unwrap();
        world.data.now = Timestamp::from_millis(20_001 * day + 1_000);
        let ask = |world: &mut World, before| {
            load(world, "shop", LogRange::Week, "", before).unwrap();
            let Read::Page(_, older) = world.work.take_reading().unwrap().run().unwrap() else {
                panic!("a page was asked for")
            };
            older
        };
        let first = ask(&mut world, None);
        assert_eq!(
            (first.total, first.lines[0].text.as_str()),
            (400, "line 280")
        );

        let today = Timestamp::from_millis(20_001 * day);
        let shelves = BTreeSet::from([shelf]);
        world.work.store.sweep(&shelves, today).unwrap();
        let second = ask(&mut world, first.before());
        assert_eq!(second.total, 300);
        assert_eq!(second.lines[0].text, "line 160");
        assert_eq!(second.lines.last().unwrap().text, "line 279");
        let third = ask(&mut world, second.before());
        assert_eq!(third.lines[0].text, "line 100", "the oldest there is");
        assert!(third.before().is_none());
    }

    #[test]
    fn a_very_large_app_does_not_push_the_others_out() {
        assert_eq!(share(&[120, 3, 7]), AT_HAND_PER_APP, "all fits");
        // Six apps with a full share each: 720 lines, 600 fit.
        assert_eq!(share(&[120; 6]), 100);
        // The quiet ones keep all theirs; the loud ones share the rest.
        let counts = [120, 120, 120, 120, 120, 20, 10];
        let share = share(&counts);
        assert_eq!(share, 114);
        assert!(
            counts
                .iter()
                .map(|count| (*count).min(share))
                .sum::<usize>()
                <= AT_HAND
        );
    }
}
