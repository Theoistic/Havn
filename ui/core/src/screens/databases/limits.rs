//! What a database may use, and the version it runs: the cards that change
//! them.

use havn_types::ByteSize;

use super::restore::meanwhile;
use super::{Asking, Msg, State, disk_meter, node_link};
use crate::data::Command;
use crate::data::databases::{Cmd, DISK_GIB, Database, MEMORY_MIB, NO_WAY_BACK, Way};
use crate::format;
use crate::kit::{
    Block, Button, Card, Field, FieldKind, Form, Meter, Notice, Text, Tone, facts, text,
};
use crate::screens::number;
use crate::ui::View;

/// What is wrong with new limits as typed: of the memory, and of the disk.
pub(super) fn limits_problem(
    memory: &str,
    disk: &str,
    database: &Database,
) -> (Option<String>, Option<String>) {
    let memory_problem = number(memory, &MEMORY_MIB, "MiB").err();
    let disk_problem = match number(disk, &DISK_GIB, "GiB") {
        Err(problem) => Some(problem),
        Ok(gib) if ByteSize::gib(gib) < database.used => Some(format!(
            "It holds {}, so the disk cannot go below that.",
            format::bytes(database.used)
        )),
        Ok(_) => None,
    };
    (memory_problem, disk_problem)
}

pub(super) fn limits(
    state: &State,
    database: &Database,
    block: &Option<String>,
    v: &View,
) -> Block {
    let name = &database.name;
    let mut card = Card::new("Limits")
        .with(facts([
            (
                "Server",
                node_link(&database.node, v).muted("  its disk is there; it does not move"),
            ),
            ("Memory", text(format::bytes(database.memory))),
            ("Created", text(v.at(database.created))),
            (
                "Extensions",
                if database.extensions.is_empty() {
                    Text::new().muted("none")
                } else {
                    text(database.extensions.join(", "))
                },
            ),
        ]))
        .with(Block::Meter(Meter {
            label: format!("Disk: {}", disk_meter(database).label),
            ..disk_meter(database)
        }));
    match &state.limits {
        None => {
            card = card.with(vec![
                Button::new("Change limits", Msg::EditLimits { name: name.clone() })
                    .blocked_by(block.clone()),
            ]);
        }
        Some((memory, disk)) => {
            let sending = v.sending(|command| matches!(command, Command::Databases(Cmd::Resize { name: n, .. }) if n == name));
            let (memory_problem, disk_problem) = limits_problem(memory, disk, database);
            let restarts = number(memory, &MEMORY_MIB, "MiB")
                .is_ok_and(|mib| ByteSize::mib(mib) != database.memory);
            let save = Button::send("Save limits", Msg::SaveLimits { name: name.clone() });
            card = card.with(Form {
                fields: vec![
                    Field::new("Memory, in MiB", memory.clone(), |typed| Msg::LimitMemory(typed).into())
                        .kind(FieldKind::Number)
                        .error(memory_problem),
                    Field::new("Disk, in GiB", disk.clone(), |typed| Msg::LimitDisk(typed).into())
                        .kind(FieldKind::Number)
                        .error(disk_problem),
                ],
                submit: if restarts { save.danger() } else { save.primary() }
                    .busy_if(sending)
                    .blocked_by(block.clone()),
                cancel: Some(Button::new("Cancel", Msg::CancelLimits).quiet()),
                note: Some(text(
                    "More disk applies at once. New memory restarts the database: it does not answer for some seconds, and the apps using it get errors for that long.",
                )),
            });
        }
    }
    card.into()
}

/// The version to upgrade to: the one picked, or the next one up.
fn upgrade_target(state: &State, database: &Database) -> Option<String> {
    let newer = database.kind.newer_than(&database.version);
    newer
        .iter()
        .find(|version| **version == state.upgrade_to)
        .or(newer.last())
        .map(|version| (*version).to_owned())
}

/// What an upgrade of `database` to `to` means while it runs.
pub(super) fn during_upgrade(database: &Database, to: &str, v: &View) -> String {
    let apps = v.data.still_there(&database.apps);
    let version = &database.version;
    match database.kind.way(version, to) {
        Way::Copy => format!(
            "{to} cannot use the files of {version}, so everything is copied into new ones. {}",
            meanwhile(&apps, v)
        ),
        Way::Rebuild => format!(
            "{to} runs on the files of {version}. It may sort text in another way, and then builds all indexes on it again. {}",
            meanwhile(&apps, v)
        ),
        Way::Restart if apps.is_empty() => {
            "It does not answer while it starts again. No app uses it, so nobody notices."
                .to_owned()
        }
        Way::Restart => format!(
            "It does not answer while it starts again. {} get errors for that long.",
            apps.join(" and ")
        ),
    }
}

pub(super) fn upgrade(
    state: &State,
    database: &Database,
    block: &Option<String>,
    v: &View,
) -> Block {
    let name = &database.name;
    let newer = database.kind.newer_than(&database.version);
    let Some(to) = upgrade_target(state, database) else {
        return Card::new("Upgrade")
            .with(text(format!(
                "{} {} is the newest version Havn offers. There is nothing to upgrade to.",
                database.kind.label(),
                database.version
            )))
            .into();
    };
    let checking = v.sending(
        |command| matches!(command, Command::Databases(Cmd::Precheck { name: n, .. }) if n == name),
    );
    let check = database.precheck.as_ref().filter(|check| check.to == to);

    let mut card = Card::new("Upgrade")
        .aside(Text::new().muted(format!("Now on {}", database.version)))
        .with(
            Field::new("Upgrade to", to.clone(), |typed| {
                Msg::UpgradeTo(typed).into()
            })
            .select(
                newer
                    .iter()
                    .map(|version| (*version, format!("{} {version}", database.kind.label()))),
            ),
        )
        .with(facts([
            ("First", text("A backup, so there is a way back.")),
            ("While it runs", text(during_upgrade(database, &to, v))),
            (
                "Going back",
                text("Means restoring that backup into a copy. What was written after the upgrade is not in it."),
            ),
        ]));
    match check {
        None => {
            card = card.with(Text::new().muted(format!("The check starts an empty {to} beside it, says what would stand in the way, and changes nothing.")));
        }
        Some(check) if check.problems.is_empty() => {
            card = card.with(Notice::new(
                Tone::Good,
                format!(
                    "Checked {}: nothing stands in the way. Expect {} without the database, which is a guess.",
                    v.at(check.at),
                    check.downtime()
                ),
            ));
        }
        Some(check) => {
            for problem in &check.problems {
                card = card.with(Notice::new(Tone::Bad, problem.clone()));
            }
        }
    }
    let no_target = v.data.databases.target.is_none();
    card.with(vec![
        Button::send(
            "Check first",
            Msg::Check {
                name: name.clone(),
                to: to.clone(),
            },
        )
        .busy_if(checking)
        .blocked_by(block.clone()),
        Button::new(
            format!("Upgrade to {to}"),
            Msg::Ask {
                name: name.clone(),
                what: Asking::Upgrade(to.clone()),
            },
        )
        .danger()
        .unless(check.is_none(), "Run the check first.")
        .unless(
            check.is_some_and(|check| !check.problems.is_empty()),
            "The check found something that stands in the way.",
        )
        .unless(no_target, NO_WAY_BACK)
        .blocked_by(block.clone()),
    ])
    .into()
}
