//! What an app runs once before new code goes live, such as a database
//! migration. Part of the Deploy page.

use crate::data::apps::{App, command_problem};
use crate::data::config::Cmd;
use crate::data::deploys::release_command::LONGEST_SECS;
use crate::data::{Command, Outcome};
use crate::format;
use crate::kit::{Block, Button, Card, Field, Form, Text, Tone, facts, text};
use crate::screens::IN_A_SHELL;
use crate::ui::{Cx, View};

#[derive(Clone, Debug, Default)]
pub struct State {
    /// The app whose release command is being changed, and what is typed.
    pub draft: Option<(String, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Change { app: String },
    Typed(String),
    Save,
    Discard,
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::Change { app } => {
            let command = cx.data.config.get(&app).release_command;
            state.draft = Some((app, command));
        }
        Msg::Typed(typed) => {
            if let Some((_, command)) = &mut state.draft {
                *command = typed;
            }
        }
        Msg::Save => {
            if let Some((app, command)) = &state.draft
                && command_problem(command.trim()).is_none()
            {
                cx.send(Cmd::SetReleaseCommand {
                    app: app.clone(),
                    command: command.trim().to_owned(),
                });
            }
        }
        Msg::Discard => state.draft = None,
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, _cx: &mut Cx) {
    if let Command::Config(Cmd::SetReleaseCommand { app, .. }) = command
        && outcome.is_ok()
        && state.draft.as_ref().is_some_and(|(typed, _)| typed == app)
    {
        state.draft = None;
    }
}

/// The card for `app`'s Deploy page.
pub fn card(state: &State, app: &str, v: &View) -> Block {
    let stored = v.data.config.get(app).release_command;
    let limits = v.data.app(app).map(App::release_one_off);
    let card = Card::new("Release command").with(text(
        "Runs once in a fresh container of the new release, before anything of it goes live. Usually a database migration.",
    ));
    if let Some((_, typed)) = state.draft.as_ref().filter(|(to, _)| to == app) {
        let sending = v.sending(|command| {
            matches!(command, Command::Config(Cmd::SetReleaseCommand { app: to, .. }) if to == app)
        });
        let problem = command_problem(typed.trim());
        return card
            .with(Form {
                fields: vec![
                    Field::new("Command", typed.clone(), |typed| Msg::Typed(typed).into())
                        .placeholder("bin/migrate")
                        .help(format!("Leave it empty to run nothing. {IN_A_SHELL}"))
                        .error(problem.map(str::to_owned)),
                ],
                submit: Button::send("Save", Msg::Save)
                    .primary()
                    .busy_if(sending)
                    .unless(typed.trim() == stored, "Nothing is changed yet.")
                    .blocked_by(problem.map(str::to_owned)),
                cancel: Some(Button::new("Discard", Msg::Discard).quiet()),
                note: Some(text("Saving runs nothing. It applies from the next deploy that starts; one that is under way keeps the command it began with.")),
            })
            .into();
    }
    let runs = if stored.is_empty() {
        Text::new().muted("Nothing. No release command is set.")
    } else {
        Text::new().mono(stored)
    };
    card.action(Button::new(
        "Change the release command",
        Msg::Change {
            app: app.to_owned(),
        },
    ))
    .with(facts([
        ("Runs", runs),
        (
            "When",
            text("With each deploy that brings new code. Not for a rollback or a change of settings."),
        ),
        (
            "Gets",
            text(limits.map_or_else(String::new, |limits| {
                format!(
                    "What a replica of web gets: {} cores and {}.",
                    format::cores(limits.cpu),
                    format::bytes(limits.memory)
                )
            })),
        ),
        (
            "If it fails",
            Text::new()
                .and("The deploy fails and the live release stays. ")
                .toned(Tone::Warn, "Havn cannot undo what it changed.")
                .and(format!(
                    " One that runs longer than {} minutes is stopped and counts as failed.",
                    LONGEST_SECS / 60
                )),
        ),
    ]))
    .into()
}
