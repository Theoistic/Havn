//! The page of one database.

use std::cmp::Ordering;

use super::backups::{backups, test_restore};
use super::connection::{apps_card, connection};
use super::console::console;
use super::dialogs::dialog;
use super::limits::{limits, upgrade};
use super::restore::restore;
use super::{Asking, Msg, NEARLY_FULL, State, away, backup_time, blocked, standing};
use crate::data::Command;
use crate::data::databases::{Cmd, Database, KEPT_AFTER_DELETE_DAYS};
use crate::format;
use crate::kit::{
    Block, Button, Card, Empty, Notice, Page, Row, Step, StepState, Table, Text, Tone, facts, text,
};
use crate::route::Route;
use crate::screens::missing;
use crate::ui::View;

pub fn detail(state: &State, name: &str, v: &View) -> Page {
    let Some(database) = v.data.databases.get(name) else {
        return missing("database", name, ("Databases", Route::Databases));
    };
    let block = blocked(database, v);
    let apps = v.data.still_there(&database.apps);
    let mut page = Page::new(name)
        .crumb("Databases", Route::Databases)
        .status(standing(database, v))
        .summary(format!(
            "{} {} on {}, {} of {} used{}.",
            database.kind.label(),
            database.version,
            database.node,
            format::bytes(database.used),
            format::bytes(database.disk),
            if apps.is_empty() {
                ", used by no app".to_owned()
            } else {
                format!(", used by {}", apps.join(" and "))
            }
        ));

    let notices = [
        lost(database, v),
        out_of_sight(database, v),
        stuck(database),
        copied(database, &block, v),
        finished(database, v),
        test_failed(database, &block, v),
        nearly_full(database, v),
        old_password(database, v),
    ];
    for notice in notices.into_iter().flatten() {
        page = page.notice(notice);
    }

    let mut wide = Vec::new();
    wide.extend(progress(database, v));
    wide.push(connection(state, database, &block, v));
    wide.push(restore(state, database, &block, v));
    wide.push(console(state, database, v));
    wide.push(backups(state, database, &block, v));

    let mut side = vec![
        limits(state, database, &block, v),
        apps_card(state, database, v),
        upgrade(state, database, &block, v),
    ];
    side.extend(copies(database, v));
    // What is lost or left behind can still be taken off the record.
    let removable = database.may_delete(v.data, true).err();
    side.push(removal(
        database,
        removable.map(|refusal| refusal.message),
        v,
    ));

    page.with(Block::Columns { wide, side })
        .dialog(dialog(state, database, v))
}

// ---- what stands out ----

/// Says that its data is gone with its server, and offers the newest backup.
fn lost(database: &Database, v: &View) -> Option<Notice> {
    if !database.lost {
        return None;
    }
    let name = &database.name;
    let said = Text::new().toned(Tone::Bad, format!("{} ", database.lost_words()));
    let Some(newest) = database.newest_backup() else {
        let rest =
            format!("It has no finished backup to restore. Delete {name} and create a new one.");
        return Some(Notice::new(Tone::Bad, said.and(rest)));
    };
    let rest = format!(
        "Restore its newest backup, from {}, as a copy, point the apps at that, and delete {name}.",
        v.clock().stamp(newest.at)
    );
    let restore = Button::send(
        "Restore the newest backup",
        Msg::RestoreNewest { name: name.clone() },
    );
    Some(Notice::new(Tone::Bad, said.and(rest)).action(
        restore.busy_if(v.sending(
            |command| matches!(command, Command::Databases(Cmd::Restore { name: n, .. }) if n == name),
        )),
    ))
}

fn out_of_sight(database: &Database, v: &View) -> Option<Notice> {
    if database.lost {
        return None;
    }
    let name = &database.name;
    let matter = away(database, v)?;
    Some(Notice::new(
        Tone::Warn,
        Text::new()
            .toned(Tone::Warn, format!("{matter}. "))
            .and(format!(
                "Whether {name} answers is not known. It may well be running; Havn cannot check, cannot change it and cannot back it up until {} reports again. Nightly backups in that time are listed as missed.",
                database.node
            )),
    ))
}

/// What it cannot get past, while Havn goes on trying.
fn stuck(database: &Database) -> Option<Notice> {
    let trouble = database.trouble()?;
    Some(Notice::new(Tone::Bad, trouble.to_owned()))
}

/// Says what this is a copy of, and offers it to the apps of the original.
fn copied(database: &Database, block: &Option<String>, v: &View) -> Option<Notice> {
    let (from, at) = database.restored_from.as_ref()?;
    // The original may have been deleted since; then it is only named.
    let original = if v.data.databases.get(from).is_some() {
        Text::new()
            .and("This is a copy of ")
            .link(from.clone(), Route::Database(from.clone()))
    } else {
        Text::new()
            .and("This is a copy of ")
            .mono(from.clone())
            .and(", which has since been deleted,")
    };
    let mut notice = Notice::new(
        Tone::Info,
        original.and(format!(
            " as it was on {}. Nothing uses it until you say so.",
            v.clock().stamp(*at)
        )),
    );
    if let Some(source) = v.data.databases.get(from) {
        for app in v.data.still_there(&source.apps) {
            notice = notice.action(
                Button::new(
                    format!("Point {app} at this copy"),
                    Msg::Ask {
                        name: database.name.clone(),
                        what: Asking::Point(app),
                    },
                )
                .blocked_by(block.clone()),
            );
        }
    }
    Some(notice)
}

fn finished(database: &Database, v: &View) -> Option<Notice> {
    let finished = database.finished.as_ref()?;
    Some(
        Notice::new(
            if finished.ok { Tone::Good } else { Tone::Bad },
            format!("{}: {}", v.at(finished.at), finished.text),
        )
        .action(
            Button::send(
                "Dismiss",
                Msg::Dismiss {
                    name: database.name.clone(),
                },
            )
            .quiet(),
        ),
    )
}

fn test_failed(database: &Database, block: &Option<String>, v: &View) -> Option<Notice> {
    let test = database
        .restore_test
        .as_ref()
        .filter(|_| database.test_failed())?;
    Some(
        Notice::new(
            Tone::Bad,
            Text::new()
                .toned(Tone::Bad, format!("The last restore test failed, {}. ", v.at(test.at)))
                .and(format!(
                    "{} Backups from {} on have not been shown to restore. Test the newest one to know where you stand.",
                    test.note,
                    backup_time(database, test.backup, v)
                )),
        )
        .action(test_restore("Test the newest backup now", database, block, v)),
    )
}

fn nearly_full(database: &Database, v: &View) -> Option<Notice> {
    if database.fullness() < NEARLY_FULL {
        return None;
    }
    Some(Notice::new(
        Tone::Warn,
        Text::new()
            .toned(Tone::Warn, format!("The disk is {} full. ", format::percent(database.fullness())))
            .and(if v.data.capabilities.server {
                "Nothing stops it at 100%: it can grow until the disk of its server is full. Raise the disk limit under Limits, or remove data."
            } else {
                "At 100% it refuses to write, and the apps using it get errors. Raise the disk limit under Limits, or remove data."
            }),
    ))
}

fn old_password(database: &Database, v: &View) -> Option<Notice> {
    let until = database.old_password_until?;
    Some(Notice::new(
        Tone::Info,
        format!(
            "The password was changed. The one before it still works until {}, for anything that was not restarted.",
            v.clock().time(until)
        ),
    ))
}

// ---- its cards ----

/// The steps of an operation that is at step `at`, and what that waits for.
pub(in crate::screens) fn progress_steps(
    titles: Vec<String>,
    at: usize,
    waiting: Option<String>,
) -> Vec<Step> {
    let titles = titles.into_iter().enumerate();
    titles
        .map(|(index, title)| Step {
            title,
            state: match index.cmp(&at) {
                Ordering::Less => StepState::Done,
                Ordering::Equal => StepState::Now,
                Ordering::Greater => StepState::Waiting,
            },
            detail: waiting.clone().filter(|_| index == at).map(text),
            time: None,
        })
        .collect()
}

/// How far the operation under way has got.
fn progress(database: &Database, v: &View) -> Option<Block> {
    let operation = database.operation.as_ref()?;
    let waiting = away(database, v).map(|matter| format!("Waiting: {matter}"));
    let steps = progress_steps(operation.work.steps(), operation.step, waiting);
    Some(
        Card::new(format!("{} is {}", database.name, operation.work.label()))
            .aside(Text::new().muted(format!("Started {}", v.at(operation.started))))
            .with(steps)
            .into(),
    )
}

/// The copies a restore made from this database.
fn copies(database: &Database, v: &View) -> Option<Block> {
    let made: Vec<&Database> = v
        .data
        .databases
        .list
        .iter()
        .filter(|other| {
            other
                .restored_from
                .as_ref()
                .is_some_and(|(from, _)| *from == database.name)
        })
        .collect();
    if made.is_empty() {
        return None;
    }
    let rows = made.into_iter().map(|copy| {
        let at = copy
            .restored_from
            .as_ref()
            .map_or_else(String::new, |(_, at)| v.clock().stamp(*at));
        Row::new(copy.name.clone())
            .cell(Text::new().link(copy.name.clone(), Route::Database(copy.name.clone())))
            .cell(at)
            .cell(standing(copy, v))
    });
    Some(
        Card::new("Copies made by a restore")
            .with(
                Table::new(["Copy", "As it was on", "State"])
                    .rows(rows)
                    .empty(Empty::new("None", text("No copies."))),
            )
            .with(Text::new().muted(
                "A copy takes disk and memory like any database. Delete it when it has served.",
            ))
            .into(),
    )
}

/// What is left of a deleted database, and where.
pub(super) fn left_behind(database: &Database, v: &View) -> Text {
    if database.newest_backup().is_none() {
        return text("Nothing: it has no finished backup.");
    }
    let files = Text::new().and(format!(
        "Its backup files, for {KEPT_AFTER_DELETE_DAYS} days"
    ));
    match &v.data.databases.target {
        Some(target) => files
            .and(", under ")
            .mono(database.name.clone())
            .and(" on ")
            .mono(target.clone()),
        None => files,
    }
    .and(". Havn cannot bring the database back from them by itself.")
}

fn removal(database: &Database, block: Option<String>, v: &View) -> Block {
    Card::new("Delete")
        .tone(Tone::Bad)
        .with(facts([
            (
                "Gone at once",
                text(if database.lost {
                    "Its record: its data is lost already.".to_owned()
                } else {
                    format!("The {} in it.", format::bytes(database.used))
                }),
            ),
            ("Kept", left_behind(database, v)),
        ]))
        .with(vec![
            Button::new(
                "Delete this database",
                Msg::Ask {
                    name: database.name.clone(),
                    what: Asking::Delete,
                },
            )
            .danger()
            .blocked_by(block),
        ])
        .into()
}
