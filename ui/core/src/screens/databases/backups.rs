//! The backups of a database, and the tests that they restore.

use super::{Asking, Msg, State};
use crate::data::Command;
use crate::data::databases::{Backup, BackupState, Cmd, Database, KEEP_DAYS, NOWHERE_TO_BACK_UP};
use crate::format;
use crate::kit::{
    Block, Button, Card, Cell, Chip, Empty, Notice, Row, Switch, Table, Text, Tone, text,
};
use crate::ui::View;

/// Restores the newest backup into a throwaway copy, to see that it can be.
pub(super) fn test_restore(
    label: &str,
    database: &Database,
    block: &Option<String>,
    v: &View,
) -> Button {
    let name = &database.name;
    let sending = v.sending(
        |command| matches!(command, Command::Databases(Cmd::TestRestore { name: n }) if n == name),
    );
    Button::send(label, Msg::TestRestore { name: name.clone() })
        .busy_if(sending)
        .unless(
            database.newest_backup().is_none(),
            format!("{name} has no finished backup to test."),
        )
        .blocked_by(block.clone())
}

pub(super) fn backups(
    state: &State,
    database: &Database,
    block: &Option<String>,
    v: &View,
) -> Block {
    /// Rows shown until all are asked for: a week of nights.
    const NEWEST: usize = 7;
    let name = &database.name;
    let shown = if state.all_backups {
        database.backups.len()
    } else {
        NEWEST.min(database.backups.len())
    };
    let sending = v.sending(
        |command| matches!(command, Command::Databases(Cmd::Backup { name: n }) if n == name),
    );
    let no_target = v.data.databases.target.is_none();
    let rows = database.backups.iter().take(shown);
    let nightly = if database.nightly {
        Button::new(
            "Nightly backups",
            Msg::Ask {
                name: name.clone(),
                what: Asking::StopNightly,
            },
        )
    } else {
        Button::send("Nightly backups", Msg::NightlyOn { name: name.clone() })
    };
    let mut table = Table::new([
        "Backup",
        "When",
        "Kind",
        "Size",
        "State",
        "Restore test",
        "",
    ])
    .numbers(&[0])
    .rows(rows.map(|backup| row(name, backup, v)))
    .empty(Empty::new(
        "No backups yet",
        if no_target {
            text("No backup target is set up, so none can be taken.")
        } else {
            text("The first one is taken tonight at 03:10, or now if you ask.")
        },
    ));
    if shown < database.backups.len() {
        table = table.foot(
            Notice::new(
                Tone::Plain,
                format!("The newest {shown} of {}.", database.backups.len()),
            )
            .action(Button::new(
                format!("Show all {}", database.backups.len()),
                Msg::AllBackups,
            )),
        );
    }
    Card::new("Backups")
        .aside(Text::new().muted(format!("Kept {KEEP_DAYS} days")))
        .action(
            Button::send("Back up now", Msg::BackupNow { name: name.clone() })
                .busy_if(sending)
                .unless(no_target, NOWHERE_TO_BACK_UP)
                .blocked_by(block.clone()),
        )
        .action(test_restore("Test a restore now", database, block, v))
        .with(Switch {
            on: database.nightly,
            button: nightly,
            note: Some(if database.nightly {
                text("On: a full backup every night at 03:10.")
            } else {
                Text::new()
                    .toned(Tone::Warn, "Off. ")
                    .and("Only backups made by hand protect it.")
            }),
        })
        .with(table)
        .into()
}

/// How `backup` went, for its row in a list.
pub(in crate::screens) fn backup_state(backup: &Backup, v: &View) -> Cell {
    match &backup.state {
        BackupState::Done if v.data.databases.awaits_copy(backup) => Cell::Lines(vec![
            Text::new().toned(Tone::Good, "Done"),
            Text::new().muted("not copied yet"),
        ]),
        BackupState::Done => Chip::new(Tone::Good, "Done").into(),
        BackupState::Running => Chip::new(Tone::Info, "Running").into(),
        BackupState::Failed(why) => Cell::Lines(vec![
            Text::new().toned(Tone::Bad, "Failed"),
            Text::new().muted(why.clone()),
        ]),
        BackupState::Missed(why) => Cell::Lines(vec![
            Text::new().toned(Tone::Warn, "Missed"),
            Text::new().muted(why.clone()),
        ]),
    }
}

fn row(name: &str, backup: &Backup, v: &View) -> Row {
    Row::new(backup.id.to_string())
        .cell(format!("{}", backup.id))
        .cell(v.at(backup.at))
        .cell(match &backup.version {
            Some(version) => Cell::Lines(vec![
                text(backup.kind.label()),
                Text::new().muted(format!("taken on {version}")),
            ]),
            None => backup.kind.label().into(),
        })
        .cell(if backup.state.is_done() {
            text(format::bytes(backup.size))
        } else {
            Text::new().muted("nothing")
        })
        .cell(backup_state(backup, v))
        .cell(match backup.tested {
            Some(true) => Text::new().toned(Tone::Good, "restored fine"),
            Some(false) => Text::new().toned(Tone::Bad, "did not restore"),
            None => Text::new().muted("not tried"),
        })
        .cell(
            Button::send(
                "Download",
                Msg::Download {
                    name: name.to_owned(),
                    backup: backup.id,
                },
            )
            .quiet()
            .unless(
                !backup.state.is_done(),
                "It did not finish, so there is nothing to download.",
            ),
        )
}
