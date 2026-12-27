//! The record of who did what.
//!
//! The newest entries are part of what the server sends all the time, so
//! the page moves as things are done elsewhere. Older ones are fetched in
//! pieces. Filters look through what is loaded, and the page always says
//! how much that is, so "nothing matches" is never mistaken for "it never
//! happened".

use crate::data::admin::{AUDIT_PAGE, Cmd};
use crate::data::audit::{self, Entry, Filter, Via};
use crate::data::deploys::scan;
use crate::data::{Command, Outcome, Snapshot};
use crate::kit::{
    Block, Button, Card, Cell, Chip, Empty, Field, FieldKind, Form, Notice, Page, Row, Table, Text,
    Tone, facts, text,
};
use crate::route::{AdminTab, Route};
use crate::ui::{Cx, View};

#[derive(Clone, Debug, Default)]
pub struct State {
    pub filter: Filter,
    /// The entry whose detail is open.
    pub open: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Query(String),
    Who(String),
    Via(String),
    Outcome(String),
    Period(String),
    Clear,
    Open(u64),
    Close,
    Older,
    Export,
}

/// The periods on offer: the value forms carry, the words, the seconds.
const PERIODS: [(&str, &str, Option<u64>); 4] = [
    ("", "Any time", None),
    ("hour", "The last hour", Some(3_600)),
    ("day", "The last 24 hours", Some(86_400)),
    ("week", "The last 7 days", Some(7 * 86_400)),
];

const OUTCOMES: [&str; 4] = ["Succeeded", "Failed", "Waiting", "Denied"];

/// Commands whose target starts with the name of an app.
const ABOUT_AN_APP: [&str; 12] = [
    "create_app",
    "delete_app",
    "deploy",
    scan::PASSED,
    "maintenance_off",
    "maintenance_on",
    "release_variables",
    "restart_process",
    "rollback",
    "scale_process",
    "start_app",
    "stop_app",
];

impl State {
    fn filtering(&self) -> bool {
        let filter = &self.filter;
        !(filter.query.trim().is_empty()
            && filter.who.is_empty()
            && filter.via.is_empty()
            && filter.outcome.is_empty()
            && filter.within_secs.is_none())
    }
}

fn matching<'a>(filter: &Filter, data: &'a Snapshot) -> Vec<&'a Entry> {
    data.audit
        .iter()
        .filter(|entry| filter.lets_through(entry, data.now))
        .collect()
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::Query(query) => state.filter.query = query,
        Msg::Who(who) => state.filter.who = who,
        Msg::Via(via) => state.filter.via = via,
        Msg::Outcome(outcome) => state.filter.outcome = outcome,
        Msg::Period(period) => {
            state.filter.within_secs = PERIODS
                .iter()
                .find(|(value, ..)| *value == period)
                .and_then(|(_, _, seconds)| *seconds);
        }
        Msg::Clear => state.filter = Filter::default(),
        Msg::Open(id) => state.open = Some(id),
        Msg::Close => state.open = None,
        Msg::Older => cx.send(Cmd::LoadOlderAudit),
        Msg::Export => {
            let filter = state.filter.clone();
            let entries = matching(&filter, cx.data).len();
            if entries > 0 {
                cx.send(Cmd::ExportAudit { entries, filter });
            }
        }
    }
}

pub fn done(_state: &mut State, _command: &Command, _outcome: &Outcome, _cx: &mut Cx) {}

/// `18204` as `18 204`.
fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(digit);
    }
    out
}

pub fn view(state: &State, v: &View) -> Page {
    let loaded = v.data.audit.len() as u64;
    let older = v.data.admin.audit_older;
    let shown = matching(&state.filter, v.data);
    let exporting = v.sending(|command| matches!(command, Command::Admin(Cmd::ExportAudit { .. })));

    let summary = if loaded + older == 0 {
        "Nothing has been done yet. Every change will be written here.".to_owned()
    } else if older == 0 {
        format!(
            "{} entries, newest first. All of them are loaded.",
            grouped(loaded)
        )
    } else {
        format!(
            "{} entries in all, newest first. The newest {} are loaded.",
            grouped(loaded + older),
            grouped(loaded)
        )
    };

    super::admin_page(AdminTab::Audit)
        .summary(summary)
        .action(
            Button::send(
                format!(
                    "Export {} {} as CSV",
                    shown.len(),
                    if shown.len() == 1 { "entry" } else { "entries" }
                ),
                Msg::Export,
            )
            .busy_if(exporting)
            .unless(shown.is_empty(), "Nothing is shown, so there is nothing to export."),
        )
        .with(filters(state, v))
        .with(entries(state, &shown, v))
        .with(
            Card::new("How the log is kept").with(facts([
                ("Kept for", text("As long as this installation exists.")),
                (
                    "Cannot be changed",
                    text("Nobody can edit or delete an entry, admins included. Havn only ever adds to it."),
                ),
                (
                    "What is written",
                    text("Every change that a person, a program or an agent asks for, however it arrives. Some of what Havn does by itself is written too, such as a deploy that failed; the runs of scheduled jobs are not. Looking at things is not written, but revealing a secret is. Signing out and choosing how times are shown are not written either."),
                ),
                (
                    "Exports",
                    text("An export holds the loaded entries that the filters show. Making one is written here too."),
                ),
            ])),
        )
}

fn filters(state: &State, v: &View) -> Block {
    let mut people: Vec<&str> = v
        .data
        .audit
        .iter()
        .map(|entry| entry.who.as_str())
        .collect();
    // A name that is filtered on stays on offer even if nothing loaded carries it.
    if !state.filter.who.is_empty() {
        people.push(&state.filter.who);
    }
    people.sort_unstable();
    people.dedup();
    let mut who = vec![(String::new(), "Anyone".to_owned())];
    who.extend(
        people
            .into_iter()
            .map(|name| (name.to_owned(), name.to_owned())),
    );
    let mut via = vec![(String::new(), "Any way".to_owned())];
    let names = Via::ALL.into_iter().map(Via::label);
    via.extend(names.map(|name| (name.to_owned(), name.to_owned())));
    let mut outcome = vec![(String::new(), "Any outcome".to_owned())];
    outcome.extend(OUTCOMES.map(|outcome| (outcome.to_owned(), outcome.to_owned())));
    // A value this page does not know counts as no filter.
    let known = |value: &str, options: &[(String, String)]| {
        if options.iter().any(|(option, _)| option == value) {
            value.to_owned()
        } else {
            String::new()
        }
    };
    let period = PERIODS
        .iter()
        .find(|(_, _, seconds)| *seconds == state.filter.within_secs)
        .map_or("", |(value, ..)| *value);

    Card::new("Find")
        .with(Form {
            fields: vec![
                Field::new("Search", state.filter.query.clone(), |typed| {
                    Msg::Query(typed).into()
                })
                .kind(FieldKind::Search)
                .placeholder("A name, a command, an app"),
                Field::new("Who", known(&state.filter.who, &who), |typed| {
                    Msg::Who(typed).into()
                })
                .select(who),
                Field::new("How it arrived", known(&state.filter.via, &via), |typed| {
                    Msg::Via(typed).into()
                })
                .select(via),
                Field::new("Outcome", known(&state.filter.outcome, &outcome), |typed| {
                    Msg::Outcome(typed).into()
                })
                .select(outcome),
                Field::new("When", period, |typed| Msg::Period(typed).into())
                    .select(PERIODS.map(|(value, label, _)| (value, label))),
            ],
            submit: Button::new("Clear the filters", Msg::Clear)
                .quiet()
                .unless(!state.filtering(), "No filter is set."),
            cancel: None,
            note: None,
        })
        .into()
}

fn entries(state: &State, shown: &[&Entry], v: &View) -> Block {
    let loaded = v.data.audit.len() as u64;
    let older = v.data.admin.audit_older;
    let loading = v.sending(|command| matches!(command, Command::Admin(Cmd::LoadOlderAudit)));

    let empty = if loaded == 0 {
        Empty::new(
            "Nothing has been done yet",
            text(
                "What is changed through the web UI, the CLI, the API, a git push or an agent is written here, with who asked for it and whether Havn did it.",
            ),
        )
    } else {
        Empty::new(
            "Nothing matches",
            if older > 0 {
                text(format!(
                    "None of the {} loaded entries match. That does not mean it never happened: {} older entries have not been looked at.",
                    grouped(loaded),
                    grouped(older)
                ))
            } else {
                text(format!("None of the {} entries match.", grouped(loaded)))
            },
        )
        .action(Button::new("Clear the filters", Msg::Clear))
    };
    let mut table = Table::new(["When", "Who", "How", "Did", "To", "Outcome", ""])
        .rows(shown.iter().map(|entry| row(entry, state, v)))
        .empty(empty);

    if loaded > 0 {
        let count = if state.filtering() {
            format!(
                "{} of the {} loaded entries match.",
                grouped(shown.len() as u64),
                grouped(loaded)
            )
        } else {
            format!("Showing the newest {}.", grouped(loaded))
        };
        table = table.foot(if older > 0 {
            Notice::new(
                Tone::Plain,
                format!(
                    "{count} {} older ones are on the server and have not been looked at.",
                    grouped(older)
                ),
            )
            .action(
                Button::send(format!("Load {} older", older.min(AUDIT_PAGE)), Msg::Older)
                    .busy_if(loading),
            )
        } else {
            Notice::new(Tone::Plain, format!("{count} There are no older ones."))
        });
    }
    Card::new("Entries").with(table).into()
}

fn outcome_cell(result: &audit::Result) -> Cell {
    match result {
        audit::Result::Succeeded => text("Succeeded").into(),
        audit::Result::Waiting => Chip::new(Tone::Warn, "Waiting").into(),
        audit::Result::Failed(reason) => Cell::Lines(vec![
            Text::new().toned(Tone::Bad, "Failed"),
            Text::new().muted(reason.clone()),
        ]),
        audit::Result::Denied(reason) => Cell::Lines(vec![
            Text::new().toned(Tone::Warn, "Denied"),
            Text::new().muted(reason.clone()),
        ]),
    }
}

fn row(entry: &Entry, state: &State, v: &View) -> Row {
    let open = state.open == Some(entry.id);
    let toggle = if open {
        Button::new("Hide", Msg::Close).quiet()
    } else {
        Button::new("Details", Msg::Open(entry.id)).quiet()
    };
    Row::new(entry.id.to_string())
        .cell(v.at(entry.at))
        .cell(entry.who.clone())
        .cell(entry.via.label())
        .cell(Text::new().mono(entry.action.clone()))
        .cell(if entry.target.is_empty() {
            Text::new().muted("the installation")
        } else {
            text(entry.target.clone())
        })
        .cell(outcome_cell(&entry.result))
        .cell(toggle)
        .detail(if open {
            vec![detail(entry, v)]
        } else {
            Vec::new()
        })
}

fn detail(entry: &Entry, v: &View) -> Block {
    let clock = v.clock();
    let mut items = vec![
        (
            "When",
            text(format!(
                "{} {}, {}",
                clock.date(entry.at),
                clock.time_s(entry.at),
                clock.zone.label()
            )),
        ),
        (
            "Who",
            text(format!("{}, through the {}", entry.who, entry.via.label())),
        ),
        ("From", Text::new().mono(entry.address.clone())),
        ("Request", Text::new().mono(format!("req_{:08}", entry.id))),
        (
            "Outcome",
            match &entry.result {
                audit::Result::Succeeded => text("Succeeded."),
                audit::Result::Waiting => text("Waiting for a person to approve."),
                audit::Result::Failed(reason) => text(format!("Failed. {reason}")),
                audit::Result::Denied(reason) => text(format!("Denied. {reason}")),
            },
        ),
    ];
    if !entry.detail.is_empty() {
        items.push(("More", text(entry.detail.clone())));
    }
    if ABOUT_AN_APP.contains(&entry.action.as_str()) {
        let app = entry.target.split([' ', ',']).next().unwrap_or_default();
        items.push((
            "Today",
            if v.data.app(app).is_some() {
                Text::new().link(format!("Open {app}"), Route::app(app))
            } else {
                // The entry outlives what it is about.
                Text::new()
                    .mono(app)
                    .and(" no longer exists. The entry stays exactly as it was written.")
            },
        ));
    }
    facts(items)
}
