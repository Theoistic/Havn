//! The questions asked before something that cannot be taken back.

use havn_types::Timestamp;

use super::detail::left_behind;
use super::limits::during_upgrade;
use super::restore::meanwhile;
use super::{Asking, Msg, State};
use crate::data::databases::{Database, KEEP_DAYS, OLD_PASSWORD_SECS};
use crate::format;
use crate::kit::{Block, Button, Dialog, Field, Notice, Switch, Text, Tone, facts, text};
use crate::screens::stop_first;
use crate::ui::View;

/// The question that is open about `database`, if there is one.
pub(super) fn dialog(state: &State, database: &Database, v: &View) -> Option<Dialog> {
    let (asked, what) = state.asking.as_ref()?;
    let name = &database.name;
    if asked != name {
        return None;
    }
    let mut dialog = match what {
        Asking::Rotate => rotate(database, v),
        Asking::Upgrade(to) => upgrade(database, to, v),
        Asking::RestoreOver(goal) => restore_over(state, database, goal.to, v),
        Asking::Point(app) => point(database, app),
        Asking::Unlink(app) => unlink(database, app),
        Asking::StopNightly => stop_nightly(name),
        Asking::AllowWriting => allow_writing(name),
        Asking::Delete => delete(state, database, v),
    };
    let restarted = match what {
        Asking::Rotate => v.data.still_there(&database.apps),
        Asking::Point(app) | Asking::Unlink(app) => vec![app.clone()],
        _ => Vec::new(),
    };
    let warning = stop_first::warning(&restarted, v);
    dialog.body.extend(warning.map(Block::from));
    Some(dialog)
}

fn cancel() -> Button {
    Button::new("Cancel", Msg::No)
}

/// The field for the name of the database, typed to confirm.
fn type_name(state: &State, name: &str) -> Block {
    Field::new(
        format!("Type {name} to confirm"),
        state.typed.clone(),
        |typed| Msg::Typed(typed).into(),
    )
    .placeholder(name)
    .into()
}

fn rotate(database: &Database, v: &View) -> Dialog {
    let name = &database.name;
    let apps = v.data.still_there(&database.apps);
    let mut body = vec![facts([
        (
            "Apps",
            if apps.is_empty() {
                text("No app is linked, so nothing restarts.")
            } else {
                text(format!(
                    "The linked apps restart with the new password: {}.",
                    apps.join(" and ")
                ))
            },
        ),
        (
            "The old one",
            text(if database.kind.keeps_old_password() {
                format!(
                    "Keeps working for {} minutes, then stops.",
                    OLD_PASSWORD_SECS / 60
                )
            } else {
                format!(
                    "Stops working at once: {} keeps one password per user. An app cannot open new connections until it has restarted.",
                    database.kind.label()
                )
            }),
        ),
    ])];
    if let Some(outside) = &database.outside_use {
        body.push(
            Notice::new(
                Tone::Warn,
                Text::new()
                    .toned(Tone::Warn, "Something outside Havn uses it: ")
                    .and(format!("{outside}. It is refused once the old password stops, unless you give it the new one.")),
            )
            .into(),
        );
    }
    Dialog {
        title: format!("Change the password of {name}?"),
        body,
        confirm: Button::send("Change the password", Msg::Yes).danger(),
        cancel: cancel(),
    }
}

fn upgrade(database: &Database, to: &str, v: &View) -> Dialog {
    let name = &database.name;
    let downtime = database.check_upgrade(v.data, to).downtime();
    Dialog {
        title: format!("Upgrade {name} to {} {to}?", database.kind.label()),
        body: vec![facts([
            (
                "First",
                text("A backup is taken. If that fails, nothing else happens."),
            ),
            ("Then", text(during_upgrade(database, to, v))),
            (
                "How long",
                text(format!("As a guess, {downtime} without {name}.")),
            ),
            (
                "If it fails",
                text(format!(
                    "{name} runs {} again, with everything it held.",
                    database.version
                )),
            ),
            (
                "No way down",
                text(format!(
                    "{} cannot be downgraded. Going back means restoring the backup into a copy, without what was written since.",
                    database.kind.label()
                )),
            ),
        ])],
        confirm: Button::send(format!("Upgrade to {to}"), Msg::Yes).danger(),
        cancel: cancel(),
    }
}

fn restore_over(state: &State, database: &Database, to: Timestamp, v: &View) -> Dialog {
    let name = &database.name;
    let apps = v.data.still_there(&database.apps);
    Dialog {
        title: format!("Replace what is in {name}?"),
        body: vec![
            facts([
                (
                    "Becomes",
                    text(format!("What {name} held on {}.", v.clock().stamp(to))),
                ),
                (
                    "Lost from it",
                    Text::new()
                        .toned(Tone::Warn, "Everything written after that moment. ")
                        .and("It stays in the safety backup taken first."),
                ),
                ("Meanwhile", text(meanwhile(&apps, v))),
            ]),
            type_name(state, name),
        ],
        confirm: Button::send("Replace the data", Msg::Yes).danger().unless(
            state.typed.trim() != name,
            format!("Type {name} to confirm."),
        ),
        cancel: cancel(),
    }
}

fn point(database: &Database, app: &str) -> Dialog {
    let name = &database.name;
    let from = database
        .restored_from
        .as_ref()
        .map_or("the database it uses now", |(from, _)| from.as_str());
    Dialog {
        title: format!("Point {app} at {name}?"),
        body: vec![facts([
            (
                "Changes",
                text(format!(
                    "{app} gets the address of {name} in place of {from}, and restarts with it."
                )),
            ),
            (
                "From then on",
                text(format!(
                    "{app} reads and writes {name}. What it wrote to {from} after the moment of the copy is not in {name}."
                )),
            ),
            (
                "Stays",
                text(format!(
                    "{from} itself, untouched. Delete it yourself once you are sure."
                )),
            ),
        ])],
        confirm: Button::send(format!("Point {app} at it"), Msg::Yes).danger(),
        cancel: cancel(),
    }
}

fn unlink(database: &Database, app: &str) -> Dialog {
    let name = &database.name;
    Dialog {
        title: format!("Unlink {app} from {name}?"),
        body: vec![facts([
            (
                "Loses",
                text(format!(
                    "{app} loses its {} and restarts without it. If it needs the database, it fails.",
                    database.kind.variable()
                )),
            ),
            ("Kept", text(format!("{name} and everything in it."))),
        ])],
        confirm: Button::send("Unlink", Msg::Yes).danger(),
        cancel: cancel(),
    }
}

fn stop_nightly(name: &str) -> Dialog {
    Dialog {
        title: format!("Stop the nightly backups of {name}?"),
        body: vec![facts([
            (
                "From tonight",
                text("No backup is taken unless someone asks for one."),
            ),
            (
                "Kept",
                text(format!(
                    "The backups there are, until they are {KEEP_DAYS} days old. The newest one stays however old it gets."
                )),
            ),
        ])],
        confirm: Button::send("Stop nightly backups", Msg::Yes).danger(),
        cancel: cancel(),
    }
}

fn allow_writing(name: &str) -> Dialog {
    Dialog {
        title: format!("Let the console change data in {name}?"),
        body: vec![
            text("Until you leave this page, queries that change or delete data run for real, on the live database. Each one is written to the audit log with your name. There is no undo short of a restore.").into(),
        ],
        confirm: Button::new("Allow changing data", Msg::Yes).danger(),
        cancel: cancel(),
    }
}

fn delete(state: &State, database: &Database, v: &View) -> Dialog {
    let name = &database.name;
    let apps = v.data.still_there(&database.apps);
    let mut body = vec![facts([
        (
            "Gone at once",
            Text::new()
                .toned(
                    Tone::Bad,
                    format!("The {} in it. ", format::bytes(database.used)),
                )
                .and("There is no undo."),
        ),
        ("Kept", left_behind(database, v)),
    ])];
    if !apps.is_empty() {
        body.push(
            Notice::new(
                Tone::Warn,
                Text::new()
                    .toned(Tone::Warn, format!("Still linked to {}. ", apps.join(" and ")))
                    .and(format!(
                        "They lose their {} and are restarted without it, so what they need the database for fails. Unlink them first, or say below that they may break.",
                        database.kind.variable()
                    )),
            )
            .into(),
        );
        body.push(
            Switch {
                on: state.may_break,
                button: Button::new(
                    format!("{} may break", apps.join(" and ")),
                    Msg::MayBreak(!state.may_break),
                ),
                note: None,
            }
            .into(),
        );
    }
    body.push(type_name(state, name));
    Dialog {
        title: format!("Delete the database {name}?"),
        body,
        confirm: Button::send("Delete database", Msg::Yes)
            .danger()
            .unless(
                state.typed.trim() != name,
                format!("Type {name} to confirm."),
            )
            .unless(
                !apps.is_empty() && !state.may_break,
                "Unlink the apps first, or say that they may break.",
            ),
        cancel: cancel(),
    }
}
