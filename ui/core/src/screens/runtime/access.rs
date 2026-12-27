//! Who can reach an app.

use super::{Asking, Msg, State, cancel};
use crate::data::apps::App;
use crate::data::config::{Access, AppConfig, parse_addresses};
use crate::kit::{Block, Button, Card, Choice, Dialog, Field, FieldKind, Text, Tone, facts, text};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Public,
    SignIn,
    Addresses,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AccessDraft {
    pub app: String,
    pub kind: Kind,
    pub addresses: String,
}

pub(super) fn read_access(draft: &AccessDraft) -> Result<Access, String> {
    match draft.kind {
        Kind::Public => Ok(Access::Public),
        Kind::SignIn => Ok(Access::SignIn),
        Kind::Addresses => parse_addresses(&draft.addresses).map(Access::Addresses),
    }
}

pub(super) fn access_words(access: &Access) -> Text {
    match access {
        Access::Public => text("Anyone on the internet."),
        Access::SignIn => {
            text("Only people who can sign in to Havn. Everyone else gets the sign-in page.")
        }
        Access::Addresses(list) => Text::new()
            .and("Only these addresses: ")
            .mono(list.join(", "))
            .and(". Everyone else gets a 403."),
    }
}

pub(super) fn access(state: &State, app: &App, config: &AppConfig) -> Block {
    let name = app.name.as_str();
    let has_web = app.processes.iter().any(|process| process.web);
    let draft = state.access.as_ref().filter(|draft| draft.app == name);
    let mut card = Card::new("Who can reach it").action(
        Button::new(
            "Change access",
            Msg::EditAccess {
                app: name.to_owned(),
            },
        )
        .unless(draft.is_some(), "The choices are open below.")
        .unless(
            !has_web,
            "No process of this app receives web requests, so there is nothing to reach.",
        ),
    );
    card = card.with(facts([
        (
            "Now",
            if has_web {
                access_words(&config.access)
            } else {
                text("Nobody: no process of this app receives web requests.")
            },
        ),
        (
            "Applies to",
            text("Every name of the app, its default address included."),
        ),
    ]));
    let Some(draft) = draft else {
        return card.into();
    };

    card = card.with(
        Choice::new("Reachable by")
            .option(
                "Everyone",
                draft.kind == Kind::Public,
                Msg::AccessKind(Kind::Public),
            )
            .option(
                "People signed in to Havn",
                draft.kind == Kind::SignIn,
                Msg::AccessKind(Kind::SignIn),
            )
            .option(
                "Listed addresses",
                draft.kind == Kind::Addresses,
                Msg::AccessKind(Kind::Addresses),
            ),
    );
    let read = read_access(draft);
    if draft.kind == Kind::Addresses {
        card = card.with(
            Field::new("Addresses and ranges", draft.addresses.clone(), |typed| {
                Msg::Addresses(typed).into()
            })
            .kind(FieldKind::Area)
            .placeholder("203.0.113.7\n2001:db8:12::/48")
            .help("One per line: a single address, or a range such as 10.0.0.0/8. Somebody who comes over IPv6 has another address than over IPv4.")
            .error(if draft.addresses.trim().is_empty() {
                None
            } else {
                read.clone().err()
            }),
        );
    }
    let unchanged = read.as_ref().is_ok_and(|access| *access == config.access);
    card.with(vec![
        Button::new(
            "Save",
            Msg::Ask {
                app: name.to_owned(),
                what: Asking::Access,
            },
        )
        .primary()
        .blocked_by(read.clone().err())
        .unless(unchanged, "That is how it is now."),
        Button::new("Cancel", Msg::CancelAccess).quiet(),
    ])
    .into()
}

pub(super) fn question(state: &State, app: &App, config: &AppConfig) -> Option<Dialog> {
    let name = app.name.as_str();
    let draft = state.access.as_ref().filter(|draft| draft.app == name)?;
    let access = read_access(draft).ok()?;
    let at_once = match &access {
        Access::Public => Text::new()
            .toned(Tone::Warn, "Anyone on the internet can reach it. ")
            .and("Nothing else stands in front of the app."),
        Access::SignIn => text(
            "Visitors who are not signed in to Havn get Havn's sign-in page. Other systems that call this app cannot sign in, so they are shut out too.",
        ),
        Access::Addresses(list) => text(format!(
            "Requests from any address not on the list are refused with 403. {} stay allowed. Check that yours is among them.",
            if list.len() == 1 {
                "1 address or range".to_owned()
            } else {
                format!("{} addresses or ranges", list.len())
            }
        )),
    };
    Some(Dialog {
        title: format!("Change who can reach {name}?"),
        body: vec![facts([
            ("Was", access_words(&config.access)),
            ("At once", at_once),
        ])],
        confirm: Button::send("Change access", Msg::Yes).danger(),
        cancel: cancel(),
    })
}
