//! Things that need a person: what is wrong, since when, and who was told.

use super::channels;
use crate::clock;
use crate::data::alerts::channels::ChannelKind;
use crate::data::alerts::{
    Alert, BackupsOf, Channel, Cmd, ESCALATE_SECS, Level, Rule, RuleKind, Status, Subject, Told,
};
use crate::data::{Command, Outcome};
use crate::format;
use crate::kit::{
    Block, Button, Card, Chip, Choice, Empty, Field, FieldKind, Form, Notice, Row, Table, Text,
    Tone, facts, text,
};
use crate::route::{AdminTab, AppTab, Route};
use crate::ui::{Cx, View};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Acknowledged,
    Resolved,
}

impl Tab {
    fn holds(self, status: &Status) -> bool {
        matches!(
            (self, status),
            (Tab::Acknowledged, Status::Acknowledged { .. })
                | (Tab::Resolved, Status::Resolved { .. })
        )
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub tab: Tab,
    /// The rule whose number is being changed, and what is typed so far.
    pub editing: Option<(RuleKind, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Tab(Tab),
    Acknowledge(u32),
    Mute(u32),
    Reopen(u32),
    Edit(RuleKind),
    Typed(String),
    Save,
    CancelEdit,
    Rule(RuleKind, bool),
}

/// What is wrong with `typed` as the number of `rule`, if anything.
pub fn number_problem(rule: RuleKind, typed: &str) -> Option<String> {
    let (what, _, least, most) = rule.threshold()?;
    let range = format!("A whole number from {least} to {most}: {what}.");
    match typed.trim().parse::<u32>() {
        Ok(value) if value >= least && value <= most => None,
        Ok(value) if value < least => Some(format!(
            "{value} is too low: the rule would fire all the time and nobody would read it. {range}"
        )),
        Ok(value) => Some(format!(
            "{value} is too high: by then it is long too late. {range}"
        )),
        Err(_) if typed.trim().is_empty() => Some(range),
        Err(_) => Some(format!(
            "\"{}\" is not a whole number. {range}",
            typed.trim()
        )),
    }
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::Tab(tab) => state.tab = tab,
        Msg::Acknowledge(id) => cx.send(Cmd::Acknowledge { id }),
        Msg::Mute(id) => cx.send(Cmd::Mute { id }),
        Msg::Reopen(id) => cx.send(Cmd::Reopen { id }),
        Msg::Edit(rule) => {
            let now = cx.data.alerts.rule(rule).map_or(0, |rule| rule.threshold);
            state.editing = Some((rule, now.to_string()));
        }
        Msg::Typed(typed) => {
            if let Some((_, value)) = &mut state.editing {
                *value = typed;
            }
        }
        Msg::Save => {
            if let Some((rule, typed)) = &state.editing
                && number_problem(*rule, typed).is_none()
                && let Ok(value) = typed.trim().parse()
            {
                cx.send(Cmd::SetThreshold { rule: *rule, value });
            }
        }
        Msg::CancelEdit => state.editing = None,
        Msg::Rule(rule, on) => cx.send(Cmd::SetRule { rule, on }),
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, _cx: &mut Cx) {
    // The form closes once the number is in; a refusal leaves it open.
    if let Command::Alerts(Cmd::SetThreshold { rule, .. }) = command
        && outcome.is_ok()
        && state
            .editing
            .as_ref()
            .is_some_and(|(editing, _)| editing == rule)
    {
        state.editing = None;
    }
}

/// Where an alert leads, while what it is about still exists.
fn link(alert: &Alert, v: &View) -> Option<Button> {
    match &alert.subject {
        Subject::Server(name) => v
            .data
            .node(name)
            .map(|_| Button::go(format!("Open {name}"), Route::Node(name.clone()))),
        Subject::App(app) => {
            let tab = match alert.rule {
                RuleKind::JobFailed => AppTab::Jobs,
                RuleKind::CertificateEnding => AppTab::Domains,
                _ => AppTab::Overview,
            };
            v.data
                .app(app)
                .map(|_| Button::go(format!("Open {app}"), Route::App(app.clone(), tab)))
        }
        Subject::Deploy { app, id } => {
            if v.data.deploy(app, *id).is_some() {
                Some(Button::go(
                    "Open the deploy",
                    Route::Deploy(app.clone(), *id),
                ))
            } else {
                v.data
                    .app(app)
                    .map(|_| Button::go(format!("Open {app}"), Route::app(app)))
            }
        }
        Subject::Nothing => alert.backups_of().map(|what| match what {
            BackupsOf::Havn => Button::go("Open Havn itself", Route::Admin(AdminTab::System)),
            BackupsOf::Databases => Button::go("Open databases", Route::Databases),
            BackupsOf::Buckets => Button::go("Open object storage", Route::Storage),
            BackupsOf::Volumes => Button::go("See the backups of volumes", Route::Databases),
        }),
    }
}

fn sending(v: &View, id: u32) -> bool {
    v.sending(|command| {
        matches!(
            command,
            Command::Alerts(Cmd::Acknowledge { id: sent } | Cmd::Mute { id: sent } | Cmd::Reopen { id: sent }) if *sent == id
        )
    })
}

/// Who was told, in a line a person can check.
fn told(alert: &Alert, v: &View) -> Text {
    if alert.planned {
        return Text::new()
            .muted("It began during planned work, so it is recorded here and nobody was told.");
    }
    if alert.told.is_empty() {
        if v.data
            .alerts
            .channels
            .iter()
            .any(|channel| channel.on && channel.is_set_up())
        {
            return Text::new().toned(Tone::Warn, "Nobody has been told yet.");
        }
        return Text::new()
            .toned(Tone::Warn, "Nobody was told: ")
            .and("no channel was on when it was raised.");
    }
    let mut line = Text::new().muted("Told: ");
    // What went wrong in which channel, and for whom, by email.
    let mut failed: Vec<(&Told, Vec<&str>)> = Vec::new();
    // One entry per person and moment, with the channels it went through.
    let mut reached: Vec<(&str, String, Vec<&str>)> = Vec::new();
    for (index, entry) in alert.told.iter().enumerate() {
        if !entry.failure.is_empty() {
            let arrived_later = alert.told[index..].iter().any(|later| {
                later.failure.is_empty() && later.who == entry.who && later.how == entry.how
            });
            if arrived_later {
                continue;
            }
            match failed
                .iter_mut()
                .find(|(other, _)| other.how == entry.how && other.failure == entry.failure)
            {
                Some((_, people)) if !people.contains(&entry.who.as_str()) => {
                    people.push(&entry.who);
                }
                Some(_) => {}
                None => failed.push((entry, vec![&entry.who])),
            }
            continue;
        }
        let at = v.at(entry.at);
        match reached
            .iter_mut()
            .find(|(who, told_at, _)| *who == entry.who && *told_at == at)
        {
            Some((_, _, how)) => how.push(&entry.how),
            None => reached.push((&entry.who, at, vec![&entry.how])),
        }
    }
    // Those told at the same moment in the same way are named together.
    let mut together: Vec<(Vec<&str>, String, Vec<&str>)> = Vec::new();
    for (who, at, how) in reached {
        match together
            .iter_mut()
            .find(|(_, told_at, ways)| *told_at == at && *ways == how)
        {
            Some((people, _, _)) => people.push(who),
            None => together.push((vec![who], at, how)),
        }
    }
    let reached: Vec<String> = together
        .into_iter()
        .map(|(who, at, how)| format!("{} at {at} through {}", who.join(", "), how.join(", ")))
        .collect();
    line = line.and(if reached.is_empty() {
        "nobody".to_owned()
    } else {
        reached.join("; ")
    });
    line = line.and(".");
    let failed: Vec<String> = failed
        .into_iter()
        .map(|(Told { how, failure, .. }, people)| {
            // Everything else is one message for all.
            if how == ChannelKind::Email.label() {
                format!("{how} to {} ({failure})", people.join(", "))
            } else {
                format!("{how} ({failure})")
            }
        })
        .collect();
    if !failed.is_empty() {
        line = line
            .toned(Tone::Warn, " Not delivered: ")
            .and(format!("{}.", failed.join("; ")));
    }
    if alert.escalated {
        line = line.and(format!(
            " Nobody acknowledged it within {}, so the person on call was phoned.",
            clock::span(ESCALATE_SECS)
        ));
    }
    line
}

fn card(alert: &Alert, v: &View) -> Block {
    let now = v.now();
    let level = match (&alert.status, alert.level) {
        (Status::Resolved { .. }, _) => Tone::Quiet,
        (_, Level::Critical) => Tone::Bad,
        (_, Level::Warning) => Tone::Warn,
    };
    let lasted = |until| clock::span(until_secs(alert, until));
    let when = match &alert.status {
        Status::Resolved { at, .. } => {
            format!("  {} to {}, {}", v.at(alert.since), v.at(*at), lasted(*at))
        }
        _ => format!("  since {}, {}", v.at(alert.since), lasted(now)),
    };
    let mut card = Card::new(alert.title.clone())
        .aside(Text::new().toned(level, alert.level.label()).muted(when));
    card = card.with(text(alert.text.clone()));
    if alert.flapped > 0 {
        card = card.with(Text::new().muted(format!(
            "It went away and came back {} within ten minutes, so it is kept as one alert and nobody was told again.",
            if alert.flapped == 1 { "once".to_owned() } else { format!("{} times", alert.flapped) }
        )));
    }
    card = card.with(told(alert, v));
    match &alert.status {
        Status::Acknowledged { by, at, until } => {
            let muted = until.map_or(String::new(), |until| {
                format!(
                    " Muted until {}; it opens again then if its cause is still there.",
                    v.at(until)
                )
            });
            card = card.with(Notice::new(
                Tone::Info,
                format!(
                    "Acknowledged by {by}, {}. It stays here until its cause is gone.{muted}",
                    v.at(*at)
                ),
            ));
        }
        Status::Resolved { how, .. } => {
            card = card.with(Notice::new(
                Tone::Good,
                format!("Resolved by itself: {how}"),
            ));
        }
        Status::Open => {}
    }

    let busy = sending(v, alert.id);
    let mut buttons: Vec<Button> = link(alert, v).into_iter().collect();
    match alert.status {
        Status::Open => {
            buttons.push(
                Button::send("Acknowledge", Msg::Acknowledge(alert.id))
                    .primary()
                    .busy_if(busy),
            );
            buttons.push(
                Button::send("Mute for a day", Msg::Mute(alert.id))
                    .quiet()
                    .busy_if(busy),
            );
        }
        Status::Acknowledged { .. } => {
            buttons.push(
                Button::send("Reopen", Msg::Reopen(alert.id))
                    .quiet()
                    .busy_if(busy),
            );
        }
        Status::Resolved { .. } => {}
    }
    if !buttons.is_empty() {
        card = card.with(buttons);
    }
    card.into()
}

fn until_secs(alert: &Alert, until: havn_types::Timestamp) -> u64 {
    until.duration_since(alert.since).as_secs().max(1)
}

/// The rules that can fire here. As long as no other server has joined, the
/// only agent runs inside Havn, so it is never behind.
fn rules_here<'a>(v: &View<'a>) -> impl Iterator<Item = &'a Rule> {
    let alone = v.data.capabilities.server && v.data.cluster.nodes.len() < 2;
    let rules = v.data.alerts.rules.iter();
    rules.filter(move |rule| !(alone && rule.kind == RuleKind::AgentBehind))
}

fn rules(state: &State, v: &View) -> Block {
    let rows = rules_here(v).map(|rule| {
        let kind = rule.kind;
        let busy = v.sending(|command| {
            matches!(command, Command::Alerts(Cmd::SetRule { rule: sent, .. } | Cmd::SetThreshold { rule: sent, .. }) if *sent == kind)
        });
        let mut buttons = Vec::new();
        if kind.threshold().is_some() {
            buttons.push(Button::new("Change", Msg::Edit(kind)).unless(!rule.on, "The rule is off. Switch it on to change its number."));
        }
        buttons.push(if rule.on {
            Button::send("Switch off", Msg::Rule(kind, false)).quiet().busy_if(busy)
        } else {
            Button::send("Switch on", Msg::Rule(kind, true)).busy_if(busy)
        });
        let mut row = Row::new(kind.label())
            .cell(Text::new().strong(kind.label()))
            .cell(kind.fires_when(rule.threshold))
            .cell(match kind.level() {
                Level::Critical => Chip::new(Tone::Bad, "Critical"),
                Level::Warning => Chip::new(Tone::Warn, "Warning"),
            })
            .cell(kind.tells())
            .cell(if rule.on { Chip::new(Tone::Good, "On") } else { Chip::new(Tone::Quiet, "Off") })
            .cell(buttons)
            .tone(if rule.on { Tone::Plain } else { Tone::Quiet });
        if let Some((editing, typed)) = &state.editing
            && *editing == kind
            && let Some((what, default, _, _)) = kind.threshold()
        {
            row = row.detail(vec![
                Form {
                    fields: vec![
                        Field::new(format::capitalised(what), typed.clone(), |typed| Msg::Typed(typed).into())
                            .kind(FieldKind::Number)
                            .help(format!("Havn starts with {default}."))
                            .error(number_problem(kind, typed)),
                    ],
                    submit: Button::send("Save", Msg::Save).primary().busy_if(busy),
                    cancel: Some(Button::new("Cancel", Msg::CancelEdit).quiet()),
                    note: None,
                }
                .into(),
            ]);
        }
        row
    });

    Card::new("What raises an alert")
        .aside(Text::new().muted("Rules look at the cluster every second. An alert closes by itself when its rule no longer fires."))
        .with(
            Table::new(["Rule", "Fires when", "Level", "Tells", "State", ""])
                .rows(rows)
                .empty(Empty::new(
                    "The rules are being set up",
                    "A fresh installation gets its rules within a second of starting.",
                )),
        )
        .into()
}

fn by_urgency(alerts: &mut [&Alert]) {
    alerts.sort_by(|a, b| {
        let critical = |alert: &Alert| alert.level == Level::Critical;
        critical(b)
            .cmp(&critical(a))
            .then(b.since.cmp(&a.since))
            .then(b.id.cmp(&a.id))
    });
}

/// Problems with the alerting itself: said before any alert.
pub(super) fn health(v: &View) -> Vec<Notice> {
    let alerts = &v.data.alerts;
    let mut notices = Vec::new();
    // Problems with the alerting itself come before any alert.
    let set_up = alerts.channels.iter().any(Channel::is_set_up);
    if !alerts.rules.is_empty() && !alerts.reaches_someone() {
        notices.push(Notice::new(
            Tone::Bad,
            Text::new().toned(Tone::Bad, "Alerts reach nobody right now. ").and(if !set_up {
                "No channel is set up yet. Alerts are raised and listed here, and that is all."
            } else {
                "Every channel is off or failing. Alerts are raised and listed here, and that is all."
            }),
        ));
    }
    for channel in alerts
        .channels
        .iter()
        .filter(|channel| channel.on && !channel.failing.is_empty())
    {
        if alerts.reaches_someone() {
            notices.push(Notice::new(
                Tone::Warn,
                Text::new()
                    .toned(Tone::Warn, format!("{} is not delivering: ", channel.name))
                    .and(format!(
                        "{}. The other channels still work.",
                        channel.failing
                    )),
            ));
        }
    }
    let (on, off): (Vec<&Rule>, Vec<&Rule>) = rules_here(v).partition(|rule| rule.on);
    if !off.is_empty() {
        let off: Vec<&str> = off.iter().map(|rule| rule.kind.label()).collect();
        notices.push(Notice::new(
            Tone::Warn,
            if on.is_empty() {
                "Every rule is off. Nothing will raise an alert until one is switched on again."
                    .to_owned()
            } else {
                format!(
                    "Switched off, so nothing is raised for: {}.",
                    off.join(", ")
                )
            },
        ));
    }

    notices
}

/// The alerts nobody has taken on yet, the most severe first.
pub(super) fn open(v: &View) -> Vec<Block> {
    let mut shown: Vec<&Alert> = v
        .data
        .alerts
        .alerts
        .iter()
        .filter(|alert| alert.status == Status::Open)
        .collect();
    by_urgency(&mut shown);
    shown.into_iter().map(|alert| card(alert, v)).collect()
}

/// How many alerts someone acknowledged that are still going on.
pub(super) fn acknowledged_count(v: &View) -> usize {
    v.data
        .alerts
        .alerts
        .iter()
        .filter(|alert| Tab::Acknowledged.holds(&alert.status))
        .count()
}

/// Alerts that are acknowledged or muted, and alerts whose cause went away.
pub(super) fn earlier(state: &State, v: &View) -> Vec<Block> {
    let alerts = &v.data.alerts;
    let count = |tab: Tab| {
        alerts
            .alerts
            .iter()
            .filter(|alert| tab.holds(&alert.status))
            .count()
    };
    let mut blocks: Vec<Block> = vec![
        Choice::new("Show")
            .option(
                format!("Acknowledged {}", count(Tab::Acknowledged)),
                state.tab == Tab::Acknowledged,
                Msg::Tab(Tab::Acknowledged),
            )
            .option(
                format!("Resolved {}", count(Tab::Resolved)),
                state.tab == Tab::Resolved,
                Msg::Tab(Tab::Resolved),
            )
            .into(),
    ];
    let mut shown: Vec<&Alert> = alerts
        .alerts
        .iter()
        .filter(|alert| state.tab.holds(&alert.status))
        .collect();
    by_urgency(&mut shown);
    if shown.is_empty() {
        blocks.push(
            match state.tab {
                Tab::Acknowledged => Empty::new(
                    "Nothing is acknowledged",
                    "Alerts you acknowledge or mute wait here until their cause is gone.",
                ),
                Tab::Resolved => Empty::new(
                    "Nothing has resolved yet",
                    "Alerts whose cause went away are kept here.",
                ),
            }
            .into(),
        );
    }
    blocks.extend(shown.into_iter().map(|alert| card(alert, v)));
    blocks
}

/// What raises an alert, where alerts go, and how the noise is kept down.
pub(super) fn settings(state: &State, channels: &channels::State, v: &View) -> Vec<Block> {
    let alerts = &v.data.alerts;
    // Nothing plans work on a real server yet.
    let can_plan = !v.data.capabilities.server;
    let planned = if alerts.planned.is_empty() {
        text("None is planned.")
    } else {
        let mut list = Text::new();
        for plan in &alerts.planned {
            list = list.mono(plan.server.clone()).and(format!(
                ", {} to {}: {}. ",
                v.at(plan.from),
                v.at(plan.to),
                plan.what
            ));
        }
        list
    };
    let on_call = if v.data.capabilities.server {
        text(
            "Havn makes no phone calls. A critical alert is sent like any other, and repeated once a day while it stays open.",
        )
    } else if alerts.on_call.is_empty() {
        text("Nobody is on call, so a critical alert that nobody acknowledges is not escalated.")
    } else {
        text(format!(
            "A critical alert nobody acknowledges within {} is phoned through to the person on call: {} this week.",
            clock::span(ESCALATE_SECS),
            alerts.on_call
        ))
    };

    // One under the other: each table needs the full width to be read.
    vec![
        rules(state, v),
            channels::card(channels, on_call, v),
            Card::new("Keeping the noise down")
                .with(facts(
                    [
                        ("Repeats", text("Ten failing containers of one app make one alert. An alert that stays open is repeated once a day, not more.")),
                        ("The end", text("Ten minutes after its cause is gone, whoever was told of an alert is told that it is over.")),
                        ("Flapping", text("A cause that goes away and comes back within ten minutes stays the same alert, and nobody is told twice.")),
                        ("Deploys", text("Containers replaced by a deploy or a restart you asked for do not count towards a restart loop.")),
                        ("Unknown", text("A server that says nothing is \"not reporting\". Its apps are never called down for that alone.")),
                    ]
                    .into_iter()
                    .chain(can_plan.then_some(("Planned work", planned))),
                ))
                .with_all(can_plan.then(|| Text::new().muted("Alerts that begin during planned work on a server are recorded here and tell nobody.").into()))
                .into(),
    ]
}
