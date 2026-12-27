//! The logs of a whole app, across its processes and replicas.

use std::time::Duration;

use havn_types::Timestamp;

use crate::data::apps::App;
use crate::data::cluster::ContainerState;
use crate::data::work::{Before, Cmd, Level, Levels, LogFilter, LogLine, LogRange, Older};
use crate::data::{Command, Outcome, Snapshot};
use crate::kit::{
    self, Block, Button, Card, Choice, ChoiceOption, Empty, Field, FieldKind, Notice, Page, Switch,
    Text, Tone, facts, text,
};
use crate::route::{AppTab, Route};
use crate::ui::{Cx, View};

/// Lines on screen per piece of a long list.
pub const PAGE: usize = 100;

#[derive(Clone, Debug)]
pub struct State {
    pub filter: LogFilter,
    pub range: LogRange,
    /// Set while the list holds still: lines written later are kept back.
    pub held: Option<Timestamp>,
    pub shown: usize,
}

impl Default for State {
    fn default() -> Self {
        Self {
            filter: LogFilter::default(),
            range: LogRange::Live,
            held: None,
            shown: PAGE,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Process(String),
    Replica(String),
    Levels(Levels),
    Search(String),
    /// Look this far back. Anything but live is fetched from the server.
    Range {
        app: String,
        range: LogRange,
    },
    /// Have the server search the whole range, not just what is loaded.
    SearchAll {
        app: String,
    },
    /// Go on to older or newer lines of the search that was made.
    Turn {
        app: String,
        search: String,
        before: Before,
    },
    Hold,
    Follow,
    ShowMore,
    Clear,
    Download {
        app: String,
        /// How many there are, if the page has them all.
        lines: Option<u32>,
        until: Timestamp,
    },
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::Process(process) => {
            state.filter.process = process;
            // A replica of another process would leave the list empty.
            state.filter.replica.clear();
            state.shown = PAGE;
        }
        Msg::Replica(replica) => {
            state.filter.replica = replica;
            state.shown = PAGE;
        }
        Msg::Levels(levels) => {
            state.filter.levels = levels;
            state.shown = PAGE;
        }
        Msg::Search(search) => {
            state.filter.search = search;
            state.shown = PAGE;
        }
        Msg::Range { app, range } => {
            state.range = range;
            state.held = None;
            state.shown = PAGE;
            if range != LogRange::Live {
                cx.send(Cmd::LoadLogs {
                    app,
                    range,
                    search: state.filter.search.trim().to_owned(),
                    before: None,
                });
            }
        }
        Msg::SearchAll { app } => cx.send(Cmd::LoadLogs {
            app,
            range: state.range,
            search: state.filter.search.trim().to_owned(),
            before: None,
        }),
        Msg::Turn {
            app,
            search,
            before,
        } => cx.send(Cmd::LoadLogs {
            app,
            range: state.range,
            search,
            before: Some(before),
        }),
        Msg::Hold => state.held = Some(cx.now()),
        Msg::Follow => state.held = None,
        Msg::ShowMore => state.shown += PAGE,
        Msg::Clear => {
            *state = State {
                range: state.range,
                held: state.held,
                ..State::default()
            };
        }
        Msg::Download { app, lines, until } => cx.send(Cmd::ExportLogs {
            app,
            lines,
            range: state.range,
            filter: state.filter.clone(),
            until: Some(until),
        }),
    }
}

pub fn done(_state: &mut State, _command: &Command, _outcome: &Outcome, _cx: &mut Cx) {}

/// Where the lines on screen come from.
enum Pool<'a> {
    /// What the server keeps at hand and keeps sending.
    Live(Vec<&'a LogLine>),
    /// The server's answer for a longer range.
    Loaded(&'a Older),
    /// Asked for, not answered yet.
    Loading,
    /// Asked for and never arrived.
    NotLoaded,
}

fn filtering(state: &State) -> bool {
    let filter = &state.filter;
    !filter.process.is_empty()
        || !filter.replica.is_empty()
        || filter.levels != Levels::All
        || !filter.search.trim().is_empty()
}

/// A container's id without the app's name in front: `web-r14-0`.
fn replica_name<'a>(app: &str, container: &'a str) -> &'a str {
    container
        .strip_prefix(app)
        .and_then(|rest| rest.strip_prefix('-'))
        .unwrap_or(container)
}

/// Whether the container that wrote a line is no longer there. A run of a
/// job has one of its own, which is not among those of the processes.
fn is_gone(data: &Snapshot, container: &str) -> bool {
    let mut runs = data.work.runs.iter();
    data.container(container).is_none()
        && !runs.any(|run| run.state.is_running() && run.is_in(container))
}

pub fn view(state: &State, name: &str, v: &View) -> Page {
    let data = v.data;
    let Some(app) = data.app(name) else {
        return super::missing("app", name, ("Apps", Route::Apps));
    };
    let work = &data.work;
    let asked = |c: &Command| matches!(c, Command::Work(Cmd::LoadLogs { app, range, .. }) if app == name && *range == state.range);
    let pool = if state.range == LogRange::Live {
        Pool::Live(
            work.logs
                .iter()
                .filter(|line| line.app == name && state.held.is_none_or(|held| line.at <= held))
                .collect(),
        )
    } else if v.sending(asked) {
        Pool::Loading
    } else {
        match &work.older {
            Some(older) if older.app == name && older.range == state.range => Pool::Loaded(older),
            _ => Pool::NotLoaded,
        }
    };
    let lines: Vec<&LogLine> = match &pool {
        Pool::Live(lines) => lines.clone(),
        Pool::Loaded(older) => older.lines.iter().collect(),
        Pool::Loading | Pool::NotLoaded => Vec::new(),
    };
    let matching: Vec<&LogLine> = lines
        .iter()
        .copied()
        .filter(|line| state.filter.passes(line))
        .collect();

    let mut page = super::app_page(name, AppTab::Logs).summary(format!(
        "Everything the containers of {name} write, newest at the bottom. Kept for {} days.",
        work.log_days
    ));
    let silent: Vec<&str> = {
        let mut nodes: Vec<&str> = data
            .cluster
            .of_app(name)
            .filter(|c| c.state == ContainerState::Unknown)
            .map(|c| c.node.as_str())
            .collect();
        nodes.sort_unstable();
        nodes.dedup();
        nodes
    };
    if !silent.is_empty() {
        page = page.notice(Notice::new(
            Tone::Warn,
            Text::new()
                .toned(Tone::Warn, format!("{} is not reporting. ", silent.join(" and ")))
                .and("Lines from the containers on it stop where it went quiet. That is a gap in what Havn has heard, not a sign that they wrote nothing."),
        ));
    }

    page.with(Block::Columns {
        wide: vec![list(state, app, &pool, &matching, v)],
        side: vec![filters(state, app, &lines, v), kept(work.log_days)],
    })
}

fn filters(state: &State, app: &App, lines: &[&LogLine], v: &View) -> Block {
    let name = &app.name;
    let filter = &state.filter;
    let mut range = Choice::new("How far back");
    for option in LogRange::ALL {
        let msg = Msg::Range {
            app: name.clone(),
            range: option,
        };
        range.options.push(ChoiceOption {
            on: state.range == option,
            // Live is already here; anything longer is asked of the server.
            button: if option == LogRange::Live {
                Button::new(option.label(), msg)
            } else {
                Button::send(option.label(), msg)
            },
        });
    }

    let mut process = Choice::new("Process").option(
        "All",
        filter.process.is_empty(),
        Msg::Process(String::new()),
    );
    for known in &app.processes {
        process = process.option(
            known.name.clone(),
            filter.process == known.name,
            Msg::Process(known.name.clone()),
        );
    }

    // Replicas that exist, then ones that only live on in their lines.
    let mut replicas: Vec<(String, String)> = vec![(String::new(), "All replicas".to_owned())];
    for container in v.data.cluster.of_app(name) {
        if filter.process.is_empty() || container.process == filter.process {
            replicas.push((
                container.id.clone(),
                replica_name(name, &container.id).to_owned(),
            ));
        }
    }
    for line in lines {
        let fits = filter.process.is_empty() || line.process == filter.process;
        if fits && !replicas.iter().any(|(id, _)| *id == line.container) {
            let gone = if is_gone(v.data, &line.container) {
                " (gone)"
            } else {
                ""
            };
            replicas.push((
                line.container.clone(),
                format!("{}{gone}", replica_name(name, &line.container)),
            ));
        }
    }
    if !replicas.iter().any(|(id, _)| *id == filter.replica) {
        replicas.push((
            filter.replica.clone(),
            format!("{} (no lines here)", replica_name(name, &filter.replica)),
        ));
    }

    let mut card = Card::new("Show")
        .with(range)
        .with(process)
        .with(
            Field::new("Replica", filter.replica.clone(), |typed| {
                Msg::Replica(typed).into()
            })
            .select(replicas),
        )
        .with(
            Choice::new("Level")
                .option(
                    "Everything",
                    filter.levels == Levels::All,
                    Msg::Levels(Levels::All),
                )
                .option(
                    "Warnings and errors",
                    filter.levels == Levels::Warnings,
                    Msg::Levels(Levels::Warnings),
                )
                .option(
                    "Errors",
                    filter.levels == Levels::Errors,
                    Msg::Levels(Levels::Errors),
                ),
        )
        .with(
            Field::new("Search", filter.search.clone(), |typed| {
                Msg::Search(typed).into()
            })
            .kind(FieldKind::Search)
            .placeholder("Words in a line, or a replica")
            .help(if state.range == LogRange::Live {
                "Filters the live lines as you type."
            } else {
                "Filters the lines that are loaded. \"Search the whole range\" asks the server."
            }),
        );
    let mut buttons = Vec::new();
    if state.range != LogRange::Live {
        buttons.push(Button::send(
            "Search the whole range",
            Msg::SearchAll { app: name.clone() },
        ));
    }
    if filtering(state) {
        buttons.push(Button::new("Clear the filters", Msg::Clear).quiet());
    }
    if !buttons.is_empty() {
        card = card.with(buttons);
    }
    if state.range == LogRange::Live {
        let following = state.held.is_none();
        let waiting = state.held.map_or(0, |held| {
            v.data
                .work
                .logs
                .iter()
                .filter(|line| line.app == *name && line.at > held)
                .count()
        });
        card = card.with(Switch {
            on: following,
            button: Button::new("Follow new lines", if following { Msg::Hold } else { Msg::Follow }),
            note: Some(match state.held {
                None => Text::new().muted("On: new lines appear as they are written."),
                Some(held) => Text::new().muted(format!(
                    "Holding still at {}. {waiting} lines have been written since and are kept back.",
                    v.clock().time_s(held)
                )),
            }),
        });
    }
    card.into()
}

fn list(state: &State, app: &App, pool: &Pool, matching: &[&LogLine], v: &View) -> Block {
    let name = &app.name;
    let range = state.range;
    let total = matching.len();
    let shown = match pool {
        Pool::Live(_) => &matching[total.saturating_sub(state.shown)..],
        _ => matching,
    };
    let mut card = Card::new("Lines").aside(Text::new().muted(match pool {
        Pool::Loading => "Fetching".to_owned(),
        Pool::NotLoaded => "Not loaded".to_owned(),
        _ if total > shown.len() => format!("The last {} of {total}", shown.len()),
        _ => format!("{total} lines"),
    }));

    match pool {
        Pool::Loading => {
            return card
                .with(Notice::new(
                    Tone::Info,
                    format!("Fetching the lines of {} from the server.", range.words()),
                ))
                .into();
        }
        Pool::NotLoaded => {
            return card
                .with(
                    Notice::new(
                        Tone::Warn,
                        format!("The lines of {} are not here: they were not asked for, or the answer did not arrive.", range.words()),
                    )
                    .action(Button::send("Fetch them", Msg::Range { app: name.clone(), range })),
                )
                .into();
        }
        Pool::Loaded(older) => {
            let about = if older.search.is_empty() {
                String::new()
            } else {
                format!(" that mention \"{}\"", older.search)
            };
            let count = older.lines.len() as u64;
            let mut notice = Notice::new(
                Tone::Plain,
                if older.total > count {
                    format!(
                        "As of {}: the server holds {} lines{about} from {}. These are {} to {}, counted from the oldest.",
                        v.clock().time_s(older.as_of),
                        older.total,
                        range.words(),
                        older.earlier + 1,
                        older.earlier + count
                    )
                } else {
                    format!(
                        "As of {}: all lines{about} from {}, {count} in all.",
                        v.clock().time_s(older.as_of),
                        range.words()
                    )
                },
            );
            for (label, before) in [
                ("Older lines", older.before()),
                ("Newer lines", older.after()),
            ] {
                if let Some(before) = before {
                    let (app, search) = (name.clone(), older.search.clone());
                    notice = notice.action(Button::send(
                        label,
                        Msg::Turn {
                            app,
                            search,
                            before,
                        },
                    ));
                }
            }
            card = card.with(notice.action(Button::send(
                "Fetch again",
                Msg::Range {
                    app: name.clone(),
                    range,
                },
            )));
            if older.kept_from > older.as_of.minus(Duration::from_secs(range.seconds())) {
                card = card.with(Notice::new(
                    Tone::Warn,
                    format!(
                        "The logs of all apps together took up too much room, so this only reaches back to {}. What was written before that is gone.",
                        v.clock().date(older.kept_from)
                    ),
                ));
            }
        }
        Pool::Live(_) => {}
    }

    // Of a longer range the page has only a part.
    let (label, lines, until) = match pool {
        Pool::Loaded(older) => (
            if filtering(state) {
                format!("Download every match from {}", range.words())
            } else {
                format!("Download all lines from {}", range.words())
            },
            None,
            older.as_of,
        ),
        _ => (
            format!("Download these {total} lines"),
            Some(total as u32),
            // What is written from now on is not on screen.
            state.held.unwrap_or(v.now()),
        ),
    };
    let download = Button::send(
        label,
        Msg::Download {
            app: name.clone(),
            lines,
            until,
        },
    )
    .busy_if(v.sending(|c| matches!(c, Command::Work(Cmd::ExportLogs { app, .. }) if app == name)));

    if shown.is_empty() {
        let (title, why) = if filtering(state) {
            (
                "No line matches",
                match pool {
                    Pool::Loaded(older) if !older.lines.is_empty() => {
                        "None of the lines loaded here passes these filters.".to_owned()
                    }
                    _ => format!("Nothing from {} passes these filters.", range.words()),
                },
            )
        } else if app.live.is_none() {
            (
                "Nothing has run yet",
                format!("{name} has never been deployed, so it has written nothing."),
            )
        } else if app.stopped {
            (
                "No lines",
                format!("{name} is stopped and wrote nothing in this time."),
            )
        } else if range == LogRange::Live {
            (
                "No lines yet",
                "Its containers have written nothing so far. Lines appear here as they are written.".to_owned(),
            )
        } else {
            (
                "No lines",
                format!("Nothing was written in {}.", range.words()),
            )
        };
        let mut empty = Empty::new(title, text(why));
        if filtering(state) {
            empty = empty.action(Button::new("Clear the filters", Msg::Clear));
        }
        card = card.with(empty);
        if matches!(pool, Pool::Loaded(older) if !older.lines.is_empty()) {
            card = card.with(vec![download]);
        }
        return card.into();
    }

    let today = v.clock().date(v.now());
    card = card.with(Block::Log(
        shown
            .iter()
            .map(|line| {
                let gone = is_gone(v.data, &line.container);
                let day = v.clock().date(line.at);
                kit::LogLine {
                    time: if day == today {
                        v.clock().time_s(line.at)
                    } else {
                        format!("{day} {}", v.clock().time_s(line.at))
                    },
                    source: format!(
                        "{}{}",
                        replica_name(name, &line.container),
                        if gone { " (gone)" } else { "" }
                    ),
                    tone: match (&line.event, line.level) {
                        (Some(_), _) => Tone::Warn,
                        (None, Level::Error) => Tone::Bad,
                        (None, Level::Warn) => Tone::Warn,
                        (None, Level::Info) => Tone::Plain,
                    },
                    text: line.text.clone(),
                }
            })
            .collect(),
    ));
    if total > shown.len() {
        card = card.with(
            Notice::new(
                Tone::Plain,
                format!("Showing the last {} of {total} that pass the filters. Narrow the time or search, or show more.", shown.len()),
            )
            .action(Button::new(format!("Show {PAGE} more"), Msg::ShowMore)),
        );
    }
    card.with(vec![download]).into()
}

fn kept(days: u32) -> Block {
    Card::new("How long lines are kept")
        .with(facts([
            ("Live", text("The newest lines of every replica are sent as they are written.")),
            ("Kept", text(format!("{days} days, on the server Havn runs on. Then they are deleted."))),
            ("After a restart", text("A replica's earlier lines stay, with a line where it restarted and why.")),
            ("Gone replicas", text(format!("Lines of a container that no longer exists are kept the same {days} days and marked \"gone\"."))),
            ("Longer", text("Only by sending them elsewhere as they are written. Nothing brings back a line once it is deleted.")),
        ]))
        .into()
}
