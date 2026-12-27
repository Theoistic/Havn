//! The backups of a volume, and how they are made.

use super::{Asking, Msg, State, no_backup};
use crate::data::Command;
use crate::data::databases::{Backup, KEEP_DAYS};
use crate::data::volumes::{Backups, Cmd};
use crate::format;
use crate::kit::{Block, Button, Card, Empty, Notice, Row, Switch, Table, Text, Tone, facts, text};
use crate::screens::databases;
use crate::ui::View;

/// Rows shown until all are asked for: a week of nights.
const NEWEST: usize = 7;

pub(super) fn backups(state: &State, held: &Backups, v: &View) -> Block {
    let there = held.deleted.is_none();
    let rows = held.backups.iter();
    let shown = if state.all { usize::MAX } else { NEWEST };
    let mut table = Table::new(["Backup", "When", "Kind", "Size", "State", ""])
        .numbers(&[0])
        .rows(rows.take(shown).map(|backup| row(held, backup, v)))
        .empty(Empty::new(
            "No backups yet",
            text(match (&v.data.databases.target, held.nightly) {
                (None, _) => "No backup target is set up, so none can be taken.",
                (Some(_), true) => "The first one is taken tonight at 03:10, or now if you ask.",
                (Some(_), false) => "None is taken unless you ask for one.",
            }),
        ));
    let all = held.backups.len();
    if shown < all {
        table = table.foot(
            Notice::new(Tone::Plain, format!("The newest {shown} of {all}."))
                .action(Button::new(format!("Show all {all}"), Msg::All)),
        );
    }
    let mut card = Card::new("Backups");
    if there {
        let volume = held.name().to_owned();
        let sending = v.sending(|command| {
            matches!(command, Command::Volumes(Cmd::BackUp { volume: sent }) if *sent == volume)
        });
        let back_up = Msg::BackUp {
            volume: volume.clone(),
        };
        card = card
            .aside(Text::new().muted(format!("Kept {KEEP_DAYS} days")))
            .action(
                Button::send("Back up now", back_up)
                    .busy_if(sending)
                    .blocked_by(no_backup(held, v)),
            )
            .with(nightly(held));
    }
    card.with(table).into()
}

fn nightly(held: &Backups) -> Switch {
    let volume = held.name().to_owned();
    if held.nightly {
        let what = Asking::StopNightly;
        Switch {
            on: true,
            button: Button::new("Nightly backups", Msg::Ask { volume, what }),
            note: Some(text("On: all that is on it, every night at 03:10.")),
        }
    } else {
        Switch {
            on: false,
            button: Button::send("Nightly backups", Msg::NightlyOn { volume }),
            note: Some(
                Text::new()
                    .toned(Tone::Warn, "Off. ")
                    .and("Only backups made by hand protect it."),
            ),
        }
    }
}

fn row(held: &Backups, backup: &Backup, v: &View) -> Row {
    let (volume, id) = (held.name().to_owned(), backup.id);
    let done = backup.state.is_done();
    let download = Msg::Download {
        volume: volume.clone(),
        backup: id,
    };
    let restore = Msg::Restore { volume, backup: id };
    Row::new(id.to_string())
        .cell(id.to_string())
        .cell(v.at(backup.at))
        .cell(backup.kind.label())
        .cell(if done {
            text(format::bytes(backup.size))
        } else {
            Text::new().muted("nothing")
        })
        .cell(databases::backup_state(backup, v))
        .cell(vec![
            Button::new("Restore", restore).unless(
                !done,
                "It did not finish, so there is nothing to restore from it.",
            ),
            Button::send("Download", download)
                .quiet()
                .unless(!done, "It did not finish, so there is nothing to download."),
        ])
}

/// What a backup is worth, and where it is.
pub(super) fn how(held: &Backups, v: &View) -> Block {
    let app = &held.app;
    let kept = match v.data.databases.elsewhere() {
        Some(address) => Text::new()
            .and("At ")
            .mono(address)
            .and(". This server keeps the newest one only, and fetches an older one back when it is wanted."),
        None => Text::new()
            .toned(Tone::Warn, "On this server only. ")
            .and("If its disk fails, the volume and its backups go together."),
    };
    let mut card = Card::new("How it is backed up").with(facts([
        (
            "Copied",
            text("Every file and folder on it, with owners and modes. Not extended attributes."),
        ),
        ("Kept", kept),
        (
            "Checked",
            text("Each backup is read through to its end when it is taken, and again before it is restored."),
        ),
    ]));
    if held.deleted.is_none() {
        let volume = held.name().to_owned();
        let on = !held.pause;
        card = card.with(Switch {
            on: held.pause,
            button: Button::send("Pause the app while copying", Msg::Pause { volume, on }),
            note: Some(text(if held.pause {
                format!("On: {app} is stopped, copied and started again, every night and for each backup by hand. All files are of one moment. Nobody reaches {app} meanwhile.")
            } else {
                format!("Off: {app} goes on, so a file it writes meanwhile can be half old in the backup. That is fine for uploads and caches. Switch it on for what cannot stand it: an SQLite database, a search index.")
            })),
        });
    }
    card.into()
}
