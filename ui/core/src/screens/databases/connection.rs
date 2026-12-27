//! How apps reach a database: its address and password, and the apps that
//! were given them.

use super::{Asking, Msg, State};
use crate::data::Command;
use crate::data::databases::{Cmd, Database};
use crate::kit::{
    Block, Button, Card, Empty, Field, Form, Notice, Row, Table, Text, Tone, facts, text,
};
use crate::route::Route;
use crate::screens::stop_first;
use crate::ui::View;

pub(super) fn connection(
    state: &State,
    database: &Database,
    block: &Option<String>,
    v: &View,
) -> Block {
    let name = &database.name;
    // A password is only shown on the visit that asked for it.
    let password = database
        .password
        .as_ref()
        .filter(|_| state.revealed.as_deref() == Some(name.as_str()));
    let revealing = v.sending(|command| matches!(command, Command::Databases(Cmd::RevealPassword { name: n }) if n == name));
    let hidden = "••••••••";
    let (user, inside) = database.sign_in();
    let user = Text::new().mono(user);

    let mut card = Card::new("Connecting")
        .aside(Text::new().muted(format!(
            "Linked apps get the address as {} by themselves",
            database.kind.variable()
        )))
        .with(facts([
            ("Host", Text::new().mono(database.host())),
            ("Port", Text::new().mono(database.kind.port().to_string())),
            (
                "User and database",
                if inside == database.user {
                    user
                } else {
                    user.and(" and ").mono(inside)
                },
            ),
            (
                "Password",
                match password {
                    Some(password) => Text::new().mono(password.clone()),
                    None => Text::new().mono(hidden).muted("  hidden"),
                },
            ),
            (
                "Address",
                Text::new().mono(database.url(password.map_or(hidden, String::as_str))),
            ),
            (
                "Reachable from",
                text("Apps in this cluster. It has no address on the internet."),
            ),
        ]));
    let reveal = match password {
        Some(_) => Button::new("Hide the password", Msg::Hide),
        None => Button::send("Show the password", Msg::Reveal { name: name.clone() })
            .busy_if(revealing)
            .unless(
                database.is_new(),
                format!("{name} is still being created. It has no password yet."),
            ),
    };
    card = card.with(vec![
        reveal,
        Button::new(
            "Change the password",
            Msg::Ask {
                name: name.clone(),
                what: Asking::Rotate,
            },
        )
        .blocked_by(block.clone()),
    ]);
    if password.is_some() {
        card = card.with(Text::new().muted(
            "Showing it was written to the audit log. It hides itself again after half a minute.",
        ));
    } else {
        card = card.with(
            Text::new().muted("Showing the password is written to the audit log with your name."),
        );
    }
    if let Some(outside) = &database.outside_use {
        card = card.with(Notice::new(
            Tone::Warn,
            Text::new()
                .toned(Tone::Warn, "Something outside Havn connects to it: ")
                .and(format!("{outside}. Havn cannot give it a new password or a new address; that is on you.")),
        ));
    }
    card.into()
}

/// The apps that could be linked to `database`: not linked already.
fn linkable(database: &Database, v: &View) -> Vec<String> {
    v.data
        .apps
        .iter()
        .map(|app| app.name.clone())
        .filter(|app| !database.apps.contains(app))
        .collect()
}

pub(super) fn apps_card(state: &State, database: &Database, v: &View) -> Block {
    let name = &database.name;
    let rows = v.data.still_there(&database.apps).into_iter().map(|app| {
        Row::new(app.clone())
            .cell(Text::new().link(app.clone(), Route::app(&app)))
            .cell(Button::new(
                "Unlink",
                Msg::Ask {
                    name: name.clone(),
                    what: Asking::Unlink(app),
                },
            ))
    });
    let mut card =
        Card::new("Apps using it").with(Table::new(["App", ""]).rows(rows).empty(Empty::new(
            "No app uses it",
            text(format!(
                "Link one and it gets the address as {} and restarts with it.",
                database.kind.variable()
            )),
        )));
    let candidates = linkable(database, v);
    if candidates.is_empty() {
        return card
            .with(Text::new().muted("Every app is linked to it already, or there are no apps."))
            .into();
    }
    let picked = candidates
        .iter()
        .find(|app| **app == state.link)
        .unwrap_or(&candidates[0])
        .clone();
    let sending = v.sending(
        |command| matches!(command, Command::Databases(Cmd::Link { name: n, .. }) if n == name),
    );
    if let Some(warning) = stop_first::warning(std::slice::from_ref(&picked), v) {
        card = card.with(warning);
    }
    card = card.with(Form {
        fields: vec![
            Field::new("Link an app", picked.clone(), |typed| {
                Msg::PickApp(typed).into()
            })
            .select(candidates.iter().map(|app| (app.clone(), app.clone()))),
        ],
        submit: Button::send(
            "Link",
            Msg::Link {
                name: name.clone(),
                app: picked,
            },
        )
        .busy_if(sending)
        .unless(database.is_new(), format!("{name} is still being created.")),
        cancel: None,
        note: Some(text("The app is restarted to pick the address up.")),
    });
    card.into()
}
