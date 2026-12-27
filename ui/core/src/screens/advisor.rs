//! What the advisor suggests, and what became of earlier advice.
//!
//! Advice, not autopilot: a card says what it would change and shows the
//! figures behind it. Nothing changes until a person applies it.

use crate::clock;
use crate::data::advice::{
    Advice, Change, Cmd, Kind, Status, Verdict, WATCH_SECS, Waiting, not_now,
};
use crate::data::deploys::stop_first::takes_limit;
use crate::data::{Command, Outcome};
use crate::format;
use crate::kit::{
    Block, Button, Card, Chart, Chip, Choice, Empty, Field, FieldKind, Form, Meter, Notice, Row,
    Series, Table, Text, Tone, facts, text,
};
use crate::route::{AdminTab, AppTab, Route};
use crate::ui::{Cx, View};

/// Which earlier advice the history shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Outcomes {
    #[default]
    All,
    Applied,
    Dismissed,
    Snoozed,
    Withdrawn,
}

impl Outcomes {
    const ALL: [Outcomes; 5] = [
        Self::All,
        Self::Applied,
        Self::Dismissed,
        Self::Snoozed,
        Self::Withdrawn,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Applied => "Applied",
            Self::Dismissed => "Dismissed",
            Self::Snoozed => "Snoozed",
            Self::Withdrawn => "Withdrawn",
        }
    }

    fn holds(self, status: &Status) -> bool {
        match self {
            Self::All => true,
            Self::Applied => matches!(status, Status::Applied { .. }),
            Self::Dismissed => matches!(status, Status::Dismissed { .. }),
            Self::Snoozed => matches!(status, Status::Snoozed { .. }),
            Self::Withdrawn => matches!(status, Status::Withdrawn { .. }),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    /// Advice acted on during this visit. Its card stays where it was, with
    /// what happened and a way back, until the person leaves the page.
    pub acted: Vec<u32>,
    pub outcomes: Outcomes,
    /// Only advice with this verdict; `None` shows every verdict.
    pub verdict: Option<Verdict>,
    pub search: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Apply(u32),
    Snooze(u32),
    Dismiss(u32),
    Undo(u32),
    Outcomes(Outcomes),
    Verdict(Option<Verdict>),
    Search(String),
    ClearFilters,
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    let mut act = |state: &mut State, id: u32, command: Cmd| {
        if !state.acted.contains(&id) {
            state.acted.push(id);
        }
        cx.send(command);
    };
    match msg {
        Msg::Apply(id) => act(state, id, Cmd::Apply { id }),
        Msg::Snooze(id) => act(state, id, Cmd::Snooze { id }),
        Msg::Dismiss(id) => act(state, id, Cmd::Dismiss { id }),
        Msg::Undo(id) => act(state, id, Cmd::Undo { id }),
        Msg::Outcomes(outcomes) => state.outcomes = outcomes,
        Msg::Verdict(verdict) => state.verdict = verdict,
        Msg::Search(search) => state.search = search,
        Msg::ClearFilters => {
            state.outcomes = Outcomes::All;
            state.verdict = None;
            state.search.clear();
        }
    }
}

pub fn done(_state: &mut State, _command: &Command, _outcome: &Outcome, _cx: &mut Cx) {}

/// The subject as text, linked to the app while the app still exists.
fn subject(advice: &Advice, v: &View) -> Text {
    if advice.app.is_empty() {
        return Text::new().and("The cluster");
    }
    let name = advice.subject();
    if v.data.app(&advice.app).is_some() {
        Text::new().link(name, Route::app(&advice.app))
    } else {
        Text::new().mono(name).muted(" (no longer exists)")
    }
}

/// What applying changes, in a sentence.
fn change_words(advice: &Advice, v: &View) -> String {
    let subject = advice.subject();
    // On a server a new limit is a release of its own.
    let limits = |simulated| {
        if v.data.capabilities.server {
            takes_limit(v.data.config.stops_first(&advice.app))
        } else {
            simulated
        }
    };
    match &advice.change {
        Change::Replicas { from, to } => {
            format!("{subject} goes from {from} to {to} replicas. Nothing restarts.")
        }
        Change::Memory { from, to } => format!(
            "Each replica of {subject} may use {} instead of {}. {}",
            format::bytes(*to),
            format::bytes(*from),
            limits("They restart one at a time to take the new limit.")
        ),
        Change::Cpu { from, to } => format!(
            "Each replica of {subject} may use {} cores instead of {}. {}",
            format::cores(*to),
            format::cores(*from),
            limits("The limit changes at once; nothing restarts.")
        ),
        Change::Schedule {
            busy,
            quiet,
            from_hour,
            to_hour,
            ..
        } => format!(
            "{subject} runs {busy} replicas on weekdays from {from_hour:02}:00 to {to_hour:02}:00 and {quiet} otherwise, in the cluster's own time. A change made by hand holds until the next of those hours."
        ),
        Change::Move {
            container,
            from,
            to,
        } => {
            format!(
                "A new replica starts on {to}. Once it runs, {container} on {from} finishes its requests and stops."
            )
        }
        Change::Nothing => "Nothing: this is for a person to act on.".to_owned(),
    }
}

/// Why Apply cannot be pressed right now, if it cannot.
fn blocked(advice: &Advice, v: &View) -> Option<String> {
    if advice.app.is_empty() {
        return None;
    }
    let Some(app) = v.data.app(&advice.app) else {
        return Some(format!(
            "{} no longer exists. This advice is being withdrawn.",
            advice.app
        ));
    };
    if app.process(&advice.process).is_none() {
        return Some(format!(
            "{} no longer exists. This advice is being withdrawn.",
            advice.subject()
        ));
    }
    not_now(v.data, app).map(|refusal| refusal.message)
}

fn sending(v: &View, id: u32) -> bool {
    v.sending(|command| {
        matches!(
            command,
            Command::Advice(Cmd::Apply { id: sent } | Cmd::Snooze { id: sent } | Cmd::Dismiss { id: sent } | Cmd::Undo { id: sent })
                if *sent == id
        )
    })
}

/// What was done with a piece of advice, in a line.
fn settled_words(advice: &Advice, v: &View) -> Text {
    match &advice.status {
        Status::Open => text("Open"),
        Status::Snoozed { until, by } => {
            Text::new().and(format!("Snoozed by {by} until {}", v.at(*until)))
        }
        Status::Applied { at, by } => {
            let who = if advice.by_itself {
                "by itself".to_owned()
            } else {
                format!("by {by}")
            };
            Text::new().and(format!("Applied {who}, {}", v.at(*at)))
        }
        Status::Dismissed { at, by } => {
            Text::new().and(format!("Dismissed by {by}, {}", v.at(*at)))
        }
        Status::Withdrawn { at, why } => Text::new()
            .and(format!("Withdrawn {}: ", v.at(*at)))
            .muted(why.clone()),
    }
}

fn verdict_chip(verdict: Verdict) -> Chip {
    let tone = match verdict {
        Verdict::Helped => Tone::Good,
        Verdict::Measuring => Tone::Info,
        Verdict::Worse | Verdict::CameTrue => Tone::Warn,
        Verdict::NoChange | Verdict::NotMeasured => Tone::Quiet,
    };
    Chip::new(tone, verdict.label())
}

/// Whether an applied change can still be taken back from here.
fn undo_button(advice: &Advice, v: &View) -> Option<Button> {
    let label = match &advice.status {
        Status::Applied { .. } => "Undo",
        Status::Snoozed { .. } | Status::Dismissed { .. } => "Reopen",
        Status::Open | Status::Withdrawn { .. } => return None,
    };
    let applied = matches!(advice.status, Status::Applied { .. });
    let newer = !applied
        && v.data.advice.advice.iter().any(|other| {
            other.id != advice.id
                && other.status.is_pending()
                && (other.kind, &other.app, &other.process)
                    == (advice.kind, &advice.app, &advice.process)
        });
    let gone = !advice.app.is_empty()
        && v.data
            .app(&advice.app)
            .and_then(|app| app.process(&advice.process))
            .is_none();
    Some(
        Button::send(label, Msg::Undo(advice.id))
            .busy_if(sending(v, advice.id))
            .unless(
                newer,
                "There is newer advice about the same thing. Decide on that one.",
            )
            .unless(
                applied && advice.verdict == Verdict::Worse,
                "Havn already undid this, because it made things worse.",
            )
            .unless(
                applied && matches!(advice.change, Change::Move { .. }),
                "A move is not undone: either server is a fine place for the replica.",
            )
            .unless(
                applied && advice.change == Change::Nothing,
                "This advice changed nothing.",
            )
            .unless(
                applied && gone,
                format!(
                    "{} no longer exists, so there is nothing to put back.",
                    advice.subject()
                ),
            )
            .unless(
                applied && !gone && v.data.active_deploy(&advice.app).is_some(),
                format!(
                    "A deploy of {} is running. Undo this once it is done.",
                    advice.app
                ),
            ),
    )
}

fn card(advice: &Advice, v: &View) -> Block {
    let mut card = Card::new(advice.title.clone()).aside(
        Text::new()
            .toned(
                if advice.urgent {
                    Tone::Warn
                } else {
                    Tone::Info
                },
                advice.kind.label(),
            )
            .muted(format!("  since {}", v.at(advice.raised))),
    );
    if !advice.note.is_empty() {
        card = card.with(Notice::new(Tone::Info, advice.note.clone()));
    }
    card = card.with(text(advice.why.clone()));
    let mut figures: Vec<(String, Text)> = vec![("About".to_owned(), subject(advice, v))];
    figures.extend(
        advice
            .evidence
            .iter()
            .map(|(label, value)| (label.clone(), text(value.clone()))),
    );
    figures.push(("Applying it".to_owned(), text(change_words(advice, v))));
    card = card.with(facts(figures));
    if advice.trend.len() >= 2 {
        card = card.with(Chart {
            title: advice.trend_label.clone(),
            unit: advice.trend_unit.clone(),
            series: vec![Series {
                label: advice.trend_label.clone(),
                points: advice.trend.iter().map(|value| Some(*value)).collect(),
                tone: if advice.urgent {
                    Tone::Warn
                } else {
                    Tone::Info
                },
            }],
            limit: advice.trend_limit,
            marks: Vec::new(),
            times: Vec::new(),
            point_times: Vec::new(),
        });
    }

    let busy = sending(v, advice.id);
    let buttons = match &advice.status {
        Status::Open | Status::Snoozed { .. } => {
            let mut buttons = Vec::new();
            match (&advice.change, advice.kind) {
                (Change::Nothing, Kind::Capacity) => {
                    buttons
                        .push(Button::go("Add a server", Route::Admin(AdminTab::Nodes)).primary());
                }
                (Change::Nothing, Kind::ScaleOut) if v.data.app(&advice.app).is_some() => {
                    buttons.push(
                        Button::go(
                            "Change the bounds",
                            Route::App(advice.app.clone(), AppTab::Runtime),
                        )
                        .primary(),
                    );
                }
                (Change::Nothing, _) if v.data.app(&advice.app).is_some() => {
                    buttons.push(
                        Button::go(
                            "Open its logs",
                            Route::App(advice.app.clone(), AppTab::Logs),
                        )
                        .primary(),
                    );
                }
                (Change::Nothing, _) => {}
                _ => {
                    let reason = blocked(advice, v);
                    buttons.push(
                        Button::send("Apply", Msg::Apply(advice.id))
                            .primary()
                            .busy_if(busy)
                            .blocked_by(reason),
                    );
                }
            }
            if advice.status == Status::Open {
                buttons
                    .push(Button::send("Snooze for a day", Msg::Snooze(advice.id)).busy_if(busy));
            } else {
                buttons.push(Button::send("Reopen", Msg::Undo(advice.id)).busy_if(busy));
            }
            buttons.push(
                Button::send("Dismiss", Msg::Dismiss(advice.id))
                    .quiet()
                    .busy_if(busy),
            );
            if let Status::Snoozed { .. } = advice.status {
                card = card.with(Notice::new(Tone::Quiet, settled_words(advice, v)));
            }
            buttons
        }
        _ => {
            let tone = match advice.status {
                Status::Applied { .. } => Tone::Good,
                _ => Tone::Quiet,
            };
            let mut said = settled_words(advice, v);
            match advice.verdict {
                Verdict::Measuring => {
                    said = said.and(". Havn is reading the figures to see whether it helped.");
                }
                Verdict::NotMeasured => said = said.and("."),
                verdict => {
                    said = said.and(format!(
                        ". {}: {}.",
                        verdict.label(),
                        advice.after.trim_end_matches('.')
                    ));
                }
            }
            card = card.with(Notice::new(tone, said));
            undo_button(advice, v).into_iter().collect()
        }
    };
    if !buttons.is_empty() {
        card = card.with(buttons);
    }
    card.into()
}

/// Open advice, and advice acted on during this visit, the urgent first.
pub(super) fn open(state: &State, v: &View) -> Vec<Block> {
    let mut shown: Vec<&Advice> = v
        .data
        .advice
        .advice
        .iter()
        .filter(|a| a.status == Status::Open || state.acted.contains(&a.id))
        .collect();
    // What is going wrong now comes before what could be better.
    shown.sort_by(|a, b| {
        b.urgent
            .cmp(&a.urgent)
            .then(b.raised.cmp(&a.raised))
            .then(b.id.cmp(&a.id))
    });
    shown.into_iter().map(|a| card(a, v)).collect()
}

/// How many pieces of advice are snoozed.
pub(super) fn snoozed_count(v: &View) -> usize {
    v.data
        .advice
        .advice
        .iter()
        .filter(|a| matches!(a.status, Status::Snoozed { .. }))
        .count()
}

/// The apps the advisor cannot advise on yet, and why.
pub(super) fn watching(v: &View) -> Option<Block> {
    let advice = &v.data.advice;
    if advice.watching.is_empty() {
        return None;
    }
    {
        let rows = advice.watching.iter().map(|watching| {
            let seconds = v.now().duration_since(watching.since).as_secs().min(WATCH_SECS);
            let (why, progress) = match &watching.why {
                Waiting::New => (
                    text("It has not run long enough. Advice about load needs 15 minutes of figures."),
                    Some(seconds),
                ),
                Waiting::AfterGap => (
                    text("Its figures had a hole. The advisor does not advise across one, so it starts counting again."),
                    Some(seconds),
                ),
                Waiting::Gap { node } => (
                    Text::new()
                        .mono(node.clone())
                        .and(" is not reporting, so its figures have a hole right now. No advice until they are whole again."),
                    None,
                ),
            };
            let app = if v.data.app(&watching.app).is_some() {
                Text::new().link(watching.app.clone(), Route::app(&watching.app))
            } else {
                Text::new().mono(watching.app.clone())
            };
            Row::new(watching.app.clone()).cell(app).cell(why).cell(match progress {
                Some(seconds) => crate::kit::Cell::Meter(Meter {
                    ratio: seconds as f64 / WATCH_SECS as f64,
                    label: format!("{} of {} minutes", seconds / 60, WATCH_SECS / 60),
                    tone: Tone::Info,
                }),
                None => crate::kit::Cell::Text(Text::new().muted("waiting for the server")),
            })
        });
        Some(
            Card::new("Still watching")
                .aside(Text::new().muted("A process that keeps dying is reported at once; everything else waits for enough figures."))
                .with(
                    Table::new(["App", "Why there is no advice yet", "Figures so far"])
                        .rows(rows)
                        .empty(Empty::new("Nothing is being watched", "Every app has enough figures.")),
                )
                .into(),
        )
    }
}

/// Whether advice counts as history: it is not waiting to be decided, or
/// it is snoozed, which is a decision too.
fn is_history(advice: &Advice) -> bool {
    advice.status != Status::Open
}

/// What became of earlier advice: a line that sums it up, and the list.
pub(super) fn earlier(state: &State, v: &View) -> (Option<String>, Vec<Block>) {
    let all: Vec<&Advice> = v
        .data
        .advice
        .advice
        .iter()
        .filter(|a| is_history(a))
        .collect();
    let count = |test: &dyn Fn(&Advice) -> bool| all.iter().filter(|a| test(a)).count();
    let applied = count(&|a| matches!(a.status, Status::Applied { .. }));
    let by_itself = count(&|a| matches!(a.status, Status::Applied { .. }) && a.by_itself);
    let helped = count(&|a| a.verdict == Verdict::Helped);
    let undone = count(&|a| a.verdict == Verdict::Worse);
    let dismissed = count(&|a| matches!(a.status, Status::Dismissed { .. }));
    let came_true = count(&|a| a.verdict == Verdict::CameTrue);

    if all.is_empty() {
        return (
            None,
            vec![
                Empty::new(
                    "No advice has been settled yet",
                    "Advice that is applied, snoozed, dismissed or withdrawn is kept here, with what the figures said afterwards.",
                )
                .into(),
            ],
        );
    }
    let by_itself = if by_itself > 0 {
        format!(" ({by_itself} by Havn itself)")
    } else {
        String::new()
    };
    let summary = format!(
        "Of {} pieces of advice: {applied} applied{by_itself}, {helped} helped, {undone} undone because it made things worse, {dismissed} dismissed ({came_true} of them came true).",
        all.len()
    );

    let needle = state.search.trim().to_lowercase();
    let mut matching: Vec<&Advice> = all
        .into_iter()
        .filter(|a| state.outcomes.holds(&a.status))
        .filter(|a| state.verdict.is_none_or(|verdict| a.verdict == verdict))
        .filter(|a| {
            needle.is_empty()
                || a.title.to_lowercase().contains(&needle)
                || a.subject().to_lowercase().contains(&needle)
        })
        .collect();
    let when = |a: &Advice| match &a.status {
        Status::Applied { at, .. }
        | Status::Dismissed { at, .. }
        | Status::Withdrawn { at, .. } => *at,
        Status::Snoozed { .. } | Status::Open => a.raised,
    };
    matching.sort_by(|a, b| when(b).cmp(&when(a)).then(b.id.cmp(&a.id)));

    let rows = matching.iter().map(|a| {
        let mut what = vec![
            Text::new().strong(a.title.clone()),
            subject(a, v).muted(format!("  {}", a.kind.label())),
        ];
        if !a.note.is_empty() {
            what.push(Text::new().muted(a.note.clone()));
        }
        let figures = if a.after.is_empty() {
            vec![text(a.before.clone())]
        } else {
            vec![
                Text::new().muted("Before: ").and(a.before.clone()),
                Text::new().muted("After: ").and(a.after.clone()),
            ]
        };
        Row::new(a.id.to_string())
            .cell(v.at(when(a)))
            .cell(crate::kit::Cell::Lines(what))
            .cell(settled_words(a, v))
            .cell(crate::kit::Cell::Lines(figures))
            .cell(verdict_chip(a.verdict))
            .cell(undo_button(a, v).into_iter().collect::<Vec<Button>>())
    });

    let mut outcomes = Choice::new("What was done");
    for option in Outcomes::ALL {
        outcomes = outcomes.option(
            option.label(),
            state.outcomes == option,
            Msg::Outcomes(option),
        );
    }
    let mut verdicts =
        Choice::new("Verdict").option("Any", state.verdict.is_none(), Msg::Verdict(None));
    for verdict in [
        Verdict::Helped,
        Verdict::NoChange,
        Verdict::Worse,
        Verdict::CameTrue,
        Verdict::Measuring,
    ] {
        verdicts = verdicts.option(
            verdict.label(),
            state.verdict == Some(verdict),
            Msg::Verdict(Some(verdict)),
        );
    }
    let filtering =
        state.outcomes != Outcomes::All || state.verdict.is_some() || !needle.is_empty();

    let (load, memory) = (
        v.data.advice.measure_secs,
        v.data.advice.measure_memory_secs,
    );
    let mut measured = clock::span(load);
    if memory != load {
        measured = format!("{measured} (memory: {})", clock::span(memory));
    }
    let card = Card::new("Earlier advice")
        .aside(Text::new().muted(format!(
            "Measured {measured} after applying. A snooze lasts {}.",
            clock::span(crate::data::advice::SNOOZE_SECS)
        )))
        .with(Form {
            fields: vec![
                Field::new("Search", state.search.clone(), |typed| {
                    Msg::Search(typed).into()
                })
                .kind(FieldKind::Search)
                .placeholder("App or advice"),
            ],
            submit: Button::new("Clear filters", Msg::ClearFilters).quiet(),
            cancel: None,
            note: None,
        })
        .with(outcomes)
        .with(verdicts)
        .with(
            Table::new(["When", "Advice", "What was done", "Figures", "Verdict", ""])
                .rows(rows)
                .empty(
                    Empty::new(
                        "No advice matches",
                        if filtering {
                            "Nothing was settled that way. Try other filters."
                        } else {
                            "Nothing has been settled yet."
                        },
                    )
                    .action(Button::new("Show everything", Msg::ClearFilters)),
                ),
        );
    (Some(summary), vec![card.into()])
}
