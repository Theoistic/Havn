//! How long people stay signed in, and ending every session at once.

use crate::data::admin::{Cmd, SESSION_HOURS};
use crate::data::{Command, Outcome};
use crate::kit::{Button, Card, Choice, ChoiceOption, Dialog, Page, Text, facts, text};
use crate::route::AdminTab;
use crate::ui::{Cx, View};

#[derive(Clone, Debug, Default)]
pub struct State {
    /// "Sign everyone out?" is open.
    pub asking: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Hours(u32),
    AskEveryoneOut,
    Yes,
    No,
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::Hours(hours) => cx.send(Cmd::SetSessionHours(hours)),
        Msg::AskEveryoneOut => state.asking = true,
        Msg::No => state.asking = false,
        Msg::Yes => {
            if std::mem::take(&mut state.asking) {
                cx.send(Cmd::SignEveryoneOut);
            }
        }
    }
}

pub fn done(_state: &mut State, _command: &Command, _outcome: &Outcome, _cx: &mut Cx) {}

pub fn view(state: &State, v: &View) -> Page {
    let saved = &v.data.admin.sessions;
    let busy = v.sending(|command| matches!(command, Command::Admin(Cmd::SetSessionHours(_))));
    let length = Choice {
        label: "A session lasts".to_owned(),
        options: SESSION_HOURS
            .into_iter()
            .map(|hours| ChoiceOption {
                on: saved.hours == hours,
                button: Button::send(
                    match hours {
                        hours if hours < 48 => format!("{hours} hours"),
                        hours => format!("{} days", hours / 24),
                    },
                    Msg::Hours(hours),
                )
                .busy_if(busy),
            })
            .collect(),
    };
    let last = match &saved.everyone_out {
        Some((who, at)) => text(format!("{}, by {who}", v.at(*at))),
        None => Text::new().muted("Never."),
    };

    super::admin_page(AdminTab::Sessions)
        .summary("People sign in with a passkey. This page decides how long that lasts.")
        .with(
            Card::new("Session length")
                .with(length)
                .with(facts([(
                    "When it ends",
                    text("The person signs in again and lands where they were. What they had typed is kept. A new length holds for sessions that start after the change."),
                )])),
        )
        .with(
            Card::new("Sign everyone out")
                .with(facts([
                    ("Use it when", text("A device was lost, or someone who should not have been was signed in.")),
                    ("Last done", last),
                ]))
                .with(vec![Button::new("Sign everyone out", Msg::AskEveryoneOut).danger()]),
        )
        .dialog(state.asking.then(|| Dialog {
            title: "Sign everyone out?".to_owned(),
            body: vec![facts([
                (
                    "Ends now",
                    text(format!(
                        "Every session of all {} people, yours included. You are asked to sign in again right away.",
                        v.data.admin.people.len()
                    )),
                ),
                (
                    "Not touched",
                    text("Tokens for machines and agents, and deploys and jobs that are running."),
                ),
            ])],
            confirm: Button::send("Sign everyone out", Msg::Yes).danger(),
            cancel: Button::new("Cancel", Msg::No),
        }))
}
