//! One container: its figures over time, its logs, its details.
//!
//! The last minute comes with every snapshot and is always there. Anything
//! longer is asked for and arrives a moment later, so the page has a
//! loading state and a "could not be loaded" state for it.

use havn_types::Timestamp;

use crate::clock::{self, Clock};
use crate::data::apps::{ReleaseState, command_text};
use crate::data::cluster::{Container, ContainerState};
use crate::data::nodes::{Cmd, Range, Series as Loaded};
use crate::data::work::Level;
use crate::data::{Command, Outcome};
use crate::format;
use crate::kit::{
    Block, Button, Card, Chart, Chip, Choice, ChoiceOption, Empty, Field, FieldKind, Form, LogLine,
    Mark, Notice, Page, Row, Series, Table, Text, Tone, facts, text,
};
use crate::route::{AppTab, Route};
use crate::ui::{Cx, View};

/// What the lower part of the page shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Logs,
    /// The lines of the container that ran in its place before.
    Before,
    Inspect,
    Terminal,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    /// The stretch of time shown. `None` is the live last minute.
    pub range: Option<Range>,
    /// Where the stretch ends. Fixed when it is asked for, so the answer
    /// can be told apart from the answer to an earlier question.
    pub end: Option<Timestamp>,
    pub tab: Tab,
    /// What is typed into "go to a date", and what is wrong with it.
    pub goto: String,
    pub goto_error: Option<String>,
    pub command: String,
    pub command_error: Option<String>,
    pub filter: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Live,
    Range { container: String, range: Range },
    Earlier { container: String },
    Later { container: String },
    Now { container: String },
    Goto(String),
    Go { container: String },
    Tab(Tab),
    Filter(String),
    Command(String),
    Run { container: String },
}

fn load(state: &mut State, cx: &mut Cx, container: String, range: Range, end: Timestamp) {
    state.range = Some(range);
    state.end = Some(end);
    state.goto_error = None;
    cx.send(Cmd::LoadSeries {
        container,
        range,
        end,
    });
}

fn shifted(moment: Timestamp, millis: i64) -> Timestamp {
    Timestamp::from_millis(moment.as_millis() + millis)
}

/// The oldest moment figures are kept for.
fn oldest(now: Timestamp) -> Timestamp {
    shifted(now, -(Range::KEPT_SECS as i64) * 1_000)
}

/// Reads `2026-12-19T14:00` (or with a space, or with seconds) as a time
/// on the person's own clock.
pub fn parse_local(typed: &str, clock: Clock) -> Option<Timestamp> {
    let typed = typed.trim();
    let (date, time) = typed.split_once(['T', ' '])?;
    let mut date = date.split('-').map(str::parse::<i64>);
    let (year, month, day) = (date.next()?.ok()?, date.next()?.ok()?, date.next()?.ok()?);
    let mut time = time.split(':').map(str::parse::<i64>);
    let (hour, minute) = (time.next()?.ok()?, time.next()?.ok()?);
    let plausible = (1970..=9999).contains(&year)
        && (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && (0..=23).contains(&hour)
        && (0..=59).contains(&minute)
        && date.next().is_none();
    if !plausible {
        return None;
    }
    let as_utc = clock::utc(
        year,
        month as u32,
        day as u32,
        hour as u32,
        minute as u32,
        0,
    );
    Some(shifted(
        as_utc,
        -i64::from(clock.zone.offset_minutes(as_utc)) * 60_000,
    ))
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    let now = cx.now();
    match msg {
        Msg::Live => {
            state.range = None;
            state.end = None;
            state.goto_error = None;
        }
        Msg::Range { container, range } => load(state, cx, container, range, now),
        Msg::Earlier { container } => {
            if let (Some(range), Some(end)) = (state.range, state.end) {
                let span = range.seconds() as i64 * 1_000;
                // Never further back than is kept.
                let floor = shifted(oldest(now), span);
                let to = shifted(end, -span).max(floor.min(end));
                load(state, cx, container, range, to);
            }
        }
        Msg::Later { container } => {
            if let (Some(range), Some(end)) = (state.range, state.end) {
                let to = shifted(end, range.seconds() as i64 * 1_000).min(now);
                load(state, cx, container, range, to);
            }
        }
        Msg::Now { container } => {
            if let Some(range) = state.range {
                load(state, cx, container, range, now);
            }
        }
        Msg::Goto(typed) => {
            state.goto = typed;
            state.goto_error = None;
        }
        Msg::Go { container } => match parse_local(&state.goto, cx.data.session.clock) {
            None => {
                state.goto_error =
                    Some("Write a date and a time, like 2026-12-19T14:00.".to_owned());
            }
            Some(moment) if moment > now => {
                state.goto_error =
                    Some("That has not happened yet, so there are no figures for it.".to_owned());
            }
            Some(moment) if moment < oldest(now) => {
                state.goto_error =
                    Some("Figures are kept for 13 months. That is further back.".to_owned());
            }
            Some(moment) => {
                // The moment asked for sits in the middle of the stretch.
                let range = state.range.unwrap_or(Range::Hour);
                let end = shifted(moment, range.seconds() as i64 * 500).min(now);
                load(state, cx, container, range, end);
            }
        },
        Msg::Tab(tab) => state.tab = tab,
        Msg::Filter(filter) => state.filter = filter,
        Msg::Command(command) => {
            state.command = command;
            state.command_error = None;
        }
        Msg::Run { container } => {
            let command = state.command.trim().to_owned();
            if command.is_empty() {
                state.command_error = Some("Type a command first.".to_owned());
            } else {
                cx.send(Cmd::Run { container, command });
            }
        }
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, _cx: &mut Cx) {
    if let Command::Nodes(Cmd::Run { command, .. }) = command
        && *command == state.command.trim()
    {
        match outcome {
            Ok(_) => state.command.clear(),
            Err(refusal) => state.command_error = Some(refusal.message.clone()),
        }
    }
}

/// The app a container id belongs to, going by its name.
fn app_of<'a>(id: &str, v: &View<'a>) -> Option<&'a str> {
    v.data
        .apps
        .iter()
        .map(|app| app.name.as_str())
        .filter(|name| {
            id.strip_prefix(name)
                .is_some_and(|rest| rest.starts_with('-'))
        })
        .max_by_key(|name| name.len())
}

fn gone(id: &str, v: &View) -> Page {
    let mut empty = Empty::new(
        "This container no longer exists",
        text(
            "A deploy or a move to another server puts new containers with names of their own in the place of the old ones, and fewer replicas means fewer containers. Its log lines are kept with its app; its CPU and memory figures went with it.",
        ),
    );
    empty = match app_of(id, v) {
        Some(app) => empty.action(Button::go(format!("Open {app}"), Route::app(app))),
        None => empty.action(Button::go("Go to the fleet", Route::Fleet)),
    };
    Page::new(format!("No container called {id}"))
        .crumb("Fleet", Route::Fleet)
        .with(empty)
        .missing()
}

pub fn view(state: &State, id: &str, v: &View) -> Page {
    let data = v.data;
    let Some(c) = data.container(id) else {
        return gone(id, v);
    };
    // When its server went quiet, if it has: figures are from then.
    let stale = data
        .node(&c.node)
        .and_then(|node| node.state.silent_since());
    let chip = match c.state {
        ContainerState::Running => Chip::new(Tone::Good, "running"),
        ContainerState::Unknown => Chip::new(Tone::Warn, "unknown"),
        other => Chip::new(Tone::Info, other.label()),
    };
    // Its app can be deleted while the container is still being stopped.
    let has_app = data.app(&c.app).is_some();
    let mut page = Page::new(id)
        .crumb("Fleet", Route::Fleet)
        .status(chip)
        .summary(
            app_name(Text::new().and(format!("{} of ", c.process)), c, v)
                .and(format!(", v{}, on ", c.release))
                .link(c.node.clone(), Route::Node(c.node.clone()))
                .and(format!(". Started {}.", v.at(c.started))),
        );
    if has_app {
        page = page
            .crumb(c.app.clone(), Route::app(&c.app))
            .action(Button::go(
                "Logs of the whole app",
                Route::App(c.app.clone(), AppTab::Logs),
            ));
    } else {
        page = page.notice(Notice::new(
            Tone::Info,
            format!("The app {} was deleted. This container is what is left of it, and is being stopped.", c.app),
        ));
    }

    if let Some(since) = stale {
        page = page.notice(
            Notice::new(
                Tone::Warn,
                Text::new()
                    .toned(Tone::Warn, format!("{} has not reported since {}. ", c.node, v.at(since)))
                    .and("Whether this container still runs is not known. The figures below are the last its server sent."),
            )
            .action(Button::go(format!("Open {}", c.node), Route::Node(c.node.clone()))),
        );
    }
    if c.restarts > 0 {
        page = page.notice(Notice::new(
            Tone::Warn,
            Text::new()
                .toned(Tone::Warn, format!("Restarted {} times. ", c.restarts))
                .and(match c.last_exit {
                    Some(137) => {
                        "The last exit code was 137: it was killed for going over its memory limit."
                            .to_owned()
                    }
                    Some(code) => format!("The last exit code was {code}."),
                    None => "The exit code was not recorded.".to_owned(),
                }),
        ));
    }

    page.with(figures(state, c, stale, v)).with(Block::Columns {
        wide: vec![lower(state, c, stale, v)],
        side: vec![details(c, v), events(c, stale, v)],
    })
}

/// The app's name: a link while the app exists, plain once it is deleted.
fn app_name(words: Text, c: &Container, v: &View) -> Text {
    if v.data.app(&c.app).is_some() {
        words.link(c.app.clone(), Route::app(&c.app))
    } else {
        words.mono(c.app.clone())
    }
}

/// "the app's Logs page", as a link while the app exists.
fn app_logs(words: Text, c: &Container, v: &View) -> Text {
    if v.data.app(&c.app).is_some() {
        words.link("app's Logs page", Route::App(c.app.clone(), AppTab::Logs))
    } else {
        words.and("app's Logs page, had the app not been deleted")
    }
}

fn option(on: bool, button: Button) -> ChoiceOption {
    ChoiceOption { on, button }
}

fn figures(state: &State, c: &Container, stale: Option<Timestamp>, v: &View) -> Block {
    let id = c.id.clone();
    let now = v.now();
    let clock = v.clock();
    let loading = |range: Option<Range>| {
        v.sending(|command| {
            matches!(command, Command::Nodes(Cmd::LoadSeries { container, range: asked, .. })
                if *container == id && range.is_none_or(|range| range == *asked))
        })
    };

    let mut ranges = Choice::new("Time");
    ranges.options.push(option(
        state.range.is_none(),
        Button::new("Live", Msg::Live),
    ));
    for range in Range::ALL {
        let button = Button::send(
            range.label(),
            Msg::Range {
                container: id.clone(),
                range,
            },
        );
        ranges.options.push(option(
            state.range == Some(range),
            button.busy_if(loading(Some(range))),
        ));
    }
    let mut card = Card::new("Figures").with(ranges);

    let loaded = v.data.nodes.series.as_ref().filter(|series| {
        series.container == id && Some(series.range) == state.range && Some(series.end) == state.end
    });

    match (state.range, state.end) {
        (Some(range), Some(end)) => {
            let span = range.seconds() as i64 * 1_000;
            let start = shifted(end, -span);
            let at_now = end.as_millis() >= now.as_millis() - 1_000;
            let at_oldest = start.as_millis() <= oldest(now).as_millis();
            card = card
                .with(vec![
                    Button::send(
                        "Earlier",
                        Msg::Earlier {
                            container: id.clone(),
                        },
                    )
                    .unless(
                        at_oldest,
                        "Figures are kept for 13 months. This is as far back as they go.",
                    ),
                    Button::send(
                        "Later",
                        Msg::Later {
                            container: id.clone(),
                        },
                    )
                    .unless(at_now, "This is the present."),
                    Button::send(
                        "Now",
                        Msg::Now {
                            container: id.clone(),
                        },
                    )
                    .unless(at_now, "This is the present."),
                ])
                .with(Text::new().muted(format!(
                    "From {} to {}. Each point is the average of {}.",
                    clock.short(now, start),
                    clock.short(now, end),
                    clock::span(range.seconds() / Range::POINTS as u64)
                )));
            match loaded {
                Some(series) => {
                    card = card.with_all(charts_of(series, c, start, span, v));
                    for note in &series.notes {
                        card = card.with(Text::new().muted(note.clone()));
                    }
                }
                None if loading(None) => {
                    card = card.with(Notice::new(
                        Tone::Info,
                        format!("Loading {} of figures…", range.label()),
                    ));
                }
                None => {
                    card = card.with(
                        Notice::new(Tone::Warn, "These figures could not be loaded. The last minute is still under Live.")
                            .action(Button::send("Load again", Msg::Range { container: id.clone(), range })),
                    );
                }
            }
        }
        _ => {
            let tone = if stale.is_some() {
                Tone::Quiet
            } else {
                Tone::Info
            };
            let end = stale.unwrap_or(now);
            let ago = |index: usize, count: usize| {
                clock.time_s(shifted(end, -((count - 1 - index) as i64) * 1_000))
            };
            let live = |title: &str, unit: &str, values: Vec<f64>, limit: f64| {
                let count = values.len();
                Block::Chart(Chart {
                    title: title.to_owned(),
                    unit: unit.to_owned(),
                    point_times: (0..count).map(|index| ago(index, count)).collect(),
                    times: vec![
                        clock.time_s(shifted(end, -(count.max(1) as i64 - 1) * 1_000)),
                        clock.time_s(end),
                    ],
                    series: vec![Series {
                        label: title.to_owned(),
                        points: values.into_iter().map(Some).collect(),
                        tone,
                    }],
                    limit: Some(limit),
                    marks: Vec::new(),
                })
            };
            card = card
                .with(Text::new().muted(match stale {
                    Some(since) => format!(
                        "The last minute its server reported, up to {}. Nothing has arrived since.",
                        clock.time_s(since)
                    ),
                    None => "The last minute, a point a second.".to_owned(),
                }))
                .with(live("CPU", "cores", c.cpu.values(), c.cpu_limit))
                .with(live(
                    "Memory",
                    "MiB",
                    c.memory
                        .values()
                        .into_iter()
                        .map(|bytes| bytes / MIB)
                        .collect(),
                    c.memory_limit.bytes() as f64 / MIB,
                ));
        }
    }

    card.with(Form {
        fields: vec![
            Field::new("Go to a date and time", state.goto.clone(), |typed| {
                Msg::Goto(typed).into()
            })
            .kind(FieldKind::DateTime)
            .placeholder("2026-12-19T14:00")
            .help(format!(
                "On your clock: {}. Figures are kept for 13 months.",
                clock.zone.label()
            ))
            .error(state.goto_error.clone()),
        ],
        submit: Button::send(
            "Go",
            Msg::Go {
                container: id.clone(),
            },
        ),
        cancel: None,
        note: None,
    })
    .into()
}

const MIB: f64 = 1_048_576.0;

fn charts_of(series: &Loaded, c: &Container, start: Timestamp, span: i64, v: &View) -> Vec<Block> {
    let clock = v.clock();
    let now = v.now();
    let count = series.cpu.len().max(1) as i64;
    let moment = |index: i64| shifted(start, span * (index + 1) / count);
    let point_times: Vec<String> = (0..count)
        .map(|index| clock.short(now, moment(index)))
        .collect();
    let times: Vec<String> = [0, count / 3, 2 * count / 3, count - 1]
        .into_iter()
        .map(|index| clock.short(now, moment(index)))
        .collect();
    let marks: Vec<Mark> = series
        .marks
        .iter()
        .map(|(at, label)| Mark {
            at: (*at).min(series.cpu.len().saturating_sub(1)),
            label: label.clone(),
            tone: Tone::Warn,
        })
        .collect();
    let chart = |title: &str, unit: &str, points: Vec<Option<f64>>, limit: f64| {
        Block::Chart(Chart {
            title: title.to_owned(),
            unit: unit.to_owned(),
            series: vec![Series {
                label: title.to_owned(),
                points,
                tone: Tone::Info,
            }],
            limit: Some(limit),
            marks: marks.clone(),
            times: times.clone(),
            point_times: point_times.clone(),
        })
    };
    vec![
        chart("CPU", "cores", series.cpu.clone(), c.cpu_limit),
        chart(
            "Memory",
            "MiB",
            series
                .memory
                .iter()
                .map(|point| point.map(|bytes| bytes / MIB))
                .collect(),
            c.memory_limit.bytes() as f64 / MIB,
        ),
    ]
}

fn details(c: &Container, v: &View) -> Block {
    let release = v.data.app(&c.app).and_then(|app| app.release(c.release));
    Card::new("Details")
        .with(facts([
            ("App", app_name(Text::new(), c, v)),
            ("Process", Text::new().mono(c.process.clone())),
            (
                "Release",
                match release {
                    Some(release) => text(format!("v{}: {}", release.version, release.note)),
                    None => text(format!("v{}", c.release)),
                },
            ),
            (
                "Image",
                match release {
                    Some(release) => Text::new().mono(release.image.clone()),
                    None => Text::new().muted("not known any more"),
                },
            ),
            (
                "Server",
                Text::new().link(c.node.clone(), Route::Node(c.node.clone())),
            ),
            (
                "State",
                text(format!("{} since {}", c.state.label(), v.at(c.since))),
            ),
            (
                "May use",
                text(format!(
                    "{} cores, {} of memory",
                    format::cores(c.cpu_limit),
                    format::bytes(c.memory_limit)
                )),
            ),
        ]))
        .into()
}

fn events(c: &Container, stale: Option<Timestamp>, v: &View) -> Block {
    let mut list: Vec<(Timestamp, Text)> = vec![(
        c.started,
        text(format!("Started on {} with v{}.", c.node, c.release)),
    )];
    if let Some(deploy) = v
        .data
        .deploys
        .iter()
        .find(|deploy| deploy.app == c.app && deploy.release == c.release)
    {
        list.push((
            deploy.started,
            Text::new()
                .link(
                    format!("Deploy {}", deploy.id),
                    Route::Deploy(c.app.clone(), deploy.id),
                )
                .and(format!(" by {}: {}.", deploy.by, deploy.source)),
        ));
    }
    if let Some(restarted) = c.restarted {
        list.push((
            restarted,
            text(format!("Restarted, for the {} time.", ordinal(c.restarts))),
        ));
    }
    match (c.state, stale) {
        (ContainerState::Unknown, _) => list.push((
            c.since,
            text(format!(
                "{} stopped reporting. What this container does is not known.",
                c.node
            )),
        )),
        (ContainerState::Stopping, _) => list.push((
            c.since,
            text("Asked to stop. It finishes its requests first."),
        )),
        (_, Some(since)) => list.push((since, text(format!("{} went quiet.", c.node)))),
        _ => {}
    }
    list.sort_by_key(|(at, _)| std::cmp::Reverse(at.as_millis()));
    let rows = list
        .into_iter()
        .enumerate()
        .map(|(index, (at, what))| Row::new(index.to_string()).cell(v.at(at)).cell(what));
    Card::new("What happened to it")
        .with(Table::new(["When", "What"]).rows(rows).empty(Empty::new(
            "Nothing recorded",
            text("Nothing has happened to it yet."),
        )))
        .into()
}

fn ordinal(count: u32) -> String {
    let suffix = match (count % 10, count % 100) {
        (1, n) if n != 11 => "st",
        (2, n) if n != 12 => "nd",
        (3, n) if n != 13 => "rd",
        _ => "th",
    };
    format!("{count}{suffix}")
}

/// The id of the container that ran in this one's place under the release
/// before, if there was a release before that ran.
fn before(c: &Container, v: &View) -> Option<String> {
    let app = v.data.app(&c.app)?;
    let earlier = app
        .releases
        .iter()
        .filter(|release| !matches!(release.state, ReleaseState::Failed | ReleaseState::Pending))
        .map(|release| release.version)
        .filter(|version| *version < c.release)
        .max()?;
    let replica = c.id.rsplit('-').next()?;
    Some(format!("{}-{}-r{earlier}-{replica}", c.app, c.process))
}

fn lines_of(container: &str, needle: &str, v: &View) -> (usize, Vec<LogLine>) {
    const SHOWN: usize = 200;
    let clock = v.clock();
    let all: Vec<&crate::data::work::LogLine> = v
        .data
        .work
        .logs
        .iter()
        .filter(|line| line.container == container)
        .collect();
    let total = all.len();
    let matching: Vec<LogLine> = all
        .into_iter()
        .filter(|line| needle.is_empty() || line.text.to_lowercase().contains(needle))
        .map(|line| LogLine {
            time: clock.time_s(line.at),
            source: line.process.clone(),
            tone: match line.level {
                Level::Info => Tone::Plain,
                Level::Warn => Tone::Warn,
                Level::Error => Tone::Bad,
            },
            text: line.text.clone(),
        })
        .collect();
    let skip = matching.len().saturating_sub(SHOWN);
    (total, matching.into_iter().skip(skip).collect())
}

fn lower(state: &State, c: &Container, stale: Option<Timestamp>, v: &View) -> Block {
    let id = c.id.as_str();
    let tabs = Choice::new("Show")
        .option("Logs", state.tab == Tab::Logs, Msg::Tab(Tab::Logs))
        .option(
            "The one before",
            state.tab == Tab::Before,
            Msg::Tab(Tab::Before),
        )
        .option("Inspect", state.tab == Tab::Inspect, Msg::Tab(Tab::Inspect))
        .option(
            "Terminal",
            state.tab == Tab::Terminal,
            Msg::Tab(Tab::Terminal),
        );
    let card = Card::new("Inside").with(tabs);
    let needle = state.filter.trim().to_lowercase();
    let filter = || {
        Field::new("Find in these lines", state.filter.clone(), |typed| {
            Msg::Filter(typed).into()
        })
        .kind(FieldKind::Search)
        .placeholder("A word or a phrase")
    };
    let log = |container: &str, nothing: Empty| -> Vec<Block> {
        let (total, lines) = lines_of(container, &needle, v);
        if total == 0 {
            vec![nothing.into()]
        } else if lines.is_empty() {
            vec![
                filter().into(),
                Empty::new(
                    "No line matches",
                    Text::new()
                        .and("None of its lines at hand contains ")
                        .mono(state.filter.trim())
                        .and("."),
                )
                .action(Button::new("Show all lines", Msg::Filter(String::new())))
                .into(),
            ]
        } else {
            vec![filter().into(), Block::Log(lines)]
        }
    };

    match state.tab {
        Tab::Logs => card
            .with_all(log(
                id,
                Empty::new(
                    "No lines at hand",
                    app_logs(
                        Text::new().and("Havn holds no line from this container right now. It may have written nothing yet. Older lines, and the lines of every replica together, are on the "),
                        c,
                        v,
                    )
                    .and("."),
                ),
            ))
            .with(app_logs(Text::new().muted("The newest lines of this container alone. To search further back or across replicas, use the "), c, v).muted(".")),
        Tab::Before => match before(c, v) {
            Some(earlier) => card.with(Text::new().and("The container that ran in this place before was ").mono(earlier.clone()).and(". It is gone; what it wrote is kept.")).with_all(log(
                &earlier,
                Empty::new(
                    "None of its lines are at hand",
                    app_logs(Text::new().and("Lines of containers that are gone are kept with the app. Look for them on the "), c, v).and("."),
                ),
            )),
            None => card.with(Empty::new(
                "There was none before",
                text(format!("v{} is the first release of {}, so this container replaced nothing.", c.release, c.app)),
            )),
        },
        Tab::Inspect => card.with(Block::Code(inspect(c, v))).with(Text::new().muted("What the engine was told when it started this container. Values of secrets are never shown here.")),
        Tab::Terminal => terminal(card, state, c, stale, v),
    }
    .into()
}

fn inspect(c: &Container, v: &View) -> String {
    let app = v.data.app(&c.app);
    let image = app
        .and_then(|app| app.release(c.release))
        .map_or("unknown", |release| release.image.as_str());
    [
        format!("name:      {}", c.id),
        format!("image:     {image}"),
        format!("command:   {}", command_text(&c.command)),
        format!("server:    {}", c.node),
        format!("state:     {}", c.state.label()),
        format!("restarts:  {}", c.restarts),
        format!("cpu:       {} cores at most", format::cores(c.cpu_limit)),
        format!("memory:    {} at most", format::bytes(c.memory_limit)),
        format!(
            "volumes:   {}",
            if c.volumes.is_empty() {
                "none".to_owned()
            } else {
                c.volumes.join(", ")
            }
        ),
        "labels:".to_owned(),
        format!("  havn.app:      {}", c.app),
        format!("  havn.process:  {}", c.process),
        format!("  havn.release:  v{}", c.release),
        "environment: set from the app's variables; values hidden".to_owned(),
    ]
    .join("\n")
}

fn terminal(card: Card, state: &State, c: &Container, stale: Option<Timestamp>, v: &View) -> Card {
    let id = c.id.clone();
    let sending = v.sending(
        |command| matches!(command, Command::Nodes(Cmd::Run { container, .. }) if *container == id),
    );
    let run = Button::send(
        "Run",
        Msg::Run {
            container: id.clone(),
        },
    )
    .primary()
    .busy_if(sending)
    .unless(
        stale.is_some(),
        format!("{} is not reporting, so nothing can be run there.", c.node),
    )
    .unless(
        c.state != ContainerState::Running,
        format!(
            "The container is {}. Commands run only while it is running.",
            c.state.label()
        ),
    );
    let mut card = card.with(Form {
        fields: vec![
            Field::new("Command", state.command.clone(), |typed| Msg::Command(typed).into())
                .placeholder("ls")
                .help("Runs inside this container, as the user the app runs as.")
                .error(state.command_error.clone()),
        ],
        submit: run,
        cancel: None,
        note: Some(text("Every command is written to the audit log with your name. Anything it changes is gone when the container is replaced, at the next deploy or restart.")),
    });
    let ran: Vec<_> = v
        .data
        .nodes
        .ran
        .iter()
        .filter(|ran| ran.container == id)
        .take(5)
        .collect();
    if ran.is_empty() {
        // A server keeps what commands print in memory only.
        return card.with(Text::new().muted(if v.data.capabilities.server {
            "Nothing was run in this container since Havn started."
        } else {
            "Nothing was run in this container yet."
        }));
    }
    for ran in ran {
        let output = if ran.output.is_empty() {
            "(printed nothing)".to_owned()
        } else {
            ran.output.clone()
        };
        card = card
            .with(Block::Code(format!("$ {}\n{output}", ran.command)))
            .with(Text::new().muted(format!(
                "Exit code {}, run by {} at {}.",
                ran.exit,
                ran.by,
                v.clock().time_s(ran.at)
            )));
    }
    card
}
