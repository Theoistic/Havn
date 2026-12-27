//! How web replicas are checked, and how long any gets to stop.

use super::{Msg, State};
use crate::data::Command;
use crate::data::apps::App;
use crate::data::config::{AppConfig, Cmd, Health};
use crate::kit::{Block, Button, Card, Field, FieldKind, Form, Notice, Text, Tone, facts, text};
use crate::ui::View;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HealthDraft {
    pub app: String,
    pub path: String,
    pub interval: String,
    pub timeout: String,
    pub failures: String,
    pub grace: String,
    /// What was saved when the form was opened.
    pub was: Health,
}

/// Reads a health form. The errors are per field, in the order of the form.
pub(super) fn read_health(draft: &HealthDraft) -> Result<Health, [Option<String>; 5]> {
    let number = |typed: &str| typed.trim().parse::<u32>().ok();
    let fields = [
        &draft.interval,
        &draft.timeout,
        &draft.failures,
        &draft.grace,
    ]
    .map(|typed| number(typed));
    let health = Health {
        path: draft.path.trim().to_owned(),
        // A field that is no number is reported below; any value will do here.
        interval: fields[0].unwrap_or(10),
        timeout: fields[1].unwrap_or(1),
        failures: fields[2].unwrap_or(1),
        grace: fields[3].unwrap_or(0),
    };
    let mut problems = health.problems();
    for (index, field) in fields.iter().enumerate() {
        if field.is_none() {
            problems[index + 1] = Some("A whole number.".to_owned());
        }
    }
    if problems.iter().all(Option::is_none) {
        Ok(health)
    } else {
        Err(problems)
    }
}

pub(super) fn health(state: &State, app: &App, config: &AppConfig, v: &View) -> Block {
    let name = app.name.as_str();
    let saved = &config.health;
    let draft = state.health.as_ref().filter(|draft| draft.app == name);
    let mut card = Card::new("Health checks and shutdown").action(
        Button::new(
            "Change checks",
            Msg::EditHealth {
                app: name.to_owned(),
            },
        )
        .unless(draft.is_some(), "The form is open below."),
    );
    if v.data.capabilities.server && !v.data.capabilities.http_probes {
        card = card.with(Notice::new(
            Tone::Info,
            "HTTP probes are inactive. This runtime uses container status and uptime.",
        ));
    }
    let Some(draft) = draft else {
        return card
            .with(facts([
                (
                    "Health check",
                    Text::new().and("Each replica is asked for ").mono(saved.path.clone()).and(format!(
                        " every {} s and gets {} s to answer.",
                        saved.interval, saved.timeout
                    )),
                ),
                (
                    "Failed checks",
                    text(format!(
                        "A deploy fails when a new replica fails {} in a row. A replica that serves gets no requests from its first failed check until one passes.",
                        saved.failures
                    )),
                ),
                (
                    "Shutdown",
                    text(if saved.grace == 0 {
                        "A replica is stopped at once, cutting off requests that are under way.".to_owned()
                    } else {
                        format!("A replica that is stopped gets {} s to finish its requests, then it is killed.", saved.grace)
                    }),
                ),
                ("Processes without web", text("Are healthy while they run. Only the shutdown time applies to them.")),
            ]))
            .into();
    };

    if *saved != draft.was {
        card = card.with(Notice::new(
            Tone::Warn,
            Text::new()
                .toned(Tone::Warn, "The checks were changed by someone else while this form was open. ")
                .and(format!(
                    "They now ask {} every {} s, allow {} s, fail a deploy after {} failed checks and give {} s to finish. Saving puts what is typed here in their place.",
                    saved.path, saved.interval, saved.timeout, saved.failures, saved.grace
                )),
        ));
    }
    let read = read_health(draft);
    let [path, interval, timeout, failures, grace] =
        read.as_ref().err().cloned().unwrap_or_default();
    let sending = v.sending(
        |command| matches!(command, Command::Config(Cmd::SetHealth { app: a, .. }) if a == name),
    );
    let abrupt = draft.grace.trim() == "0";
    card = card.with(Form {
        fields: vec![
            Field::new("Path to ask", draft.path.clone(), |typed| {
                Msg::HealthPath(typed).into()
            })
            .help("A replica is healthy when this answers with a status from 200 to 399.")
            .error(path),
            Field::new("Seconds between checks", draft.interval.clone(), |typed| {
                Msg::HealthInterval(typed).into()
            })
            .kind(FieldKind::Number)
            .error(interval),
            Field::new("Seconds to answer", draft.timeout.clone(), |typed| {
                Msg::HealthTimeout(typed).into()
            })
            .kind(FieldKind::Number)
            .error(timeout),
            Field::new(
                "Failed checks before a deploy fails",
                draft.failures.clone(),
                |typed| Msg::HealthFailures(typed).into(),
            )
            .kind(FieldKind::Number)
            .help("In a row, of one new replica. One that serves gets no requests from its first failed check until one passes.")
            .error(failures),
            Field::new(
                "Seconds to finish requests when stopped",
                draft.grace.clone(),
                |typed| Msg::HealthGrace(typed).into(),
            )
            .kind(FieldKind::Number)
            .help(if abrupt {
                "0 stops a replica at once and cuts off requests that are under way."
            } else {
                "Scaling down, deploys and restarts all wait this long."
            })
            .error(grace),
        ],
        submit: Button::send("Save", Msg::SendHealth)
            .primary()
            .busy_if(sending)
            .unless(read.is_err(), "Fix what is marked above first.")
            .unless(
                read.as_ref().is_ok_and(|health| health == saved),
                "Nothing is changed yet.",
            ),
        cancel: Some(Button::new("Cancel", Msg::CancelHealth).quiet()),
        note: Some(text(
            "Replicas that pass keep the checks they started with. New ones, and any that do not pass, use these.",
        )),
    });
    card.into()
}
