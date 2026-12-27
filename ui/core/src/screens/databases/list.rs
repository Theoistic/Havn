//! The list of databases, with what is known of their backups.

use super::{Msg, State, backup_time, backup_words, disk_meter, node_link, standing};
use crate::data::Command;
use crate::data::databases::{Backup, Cmd, Data, Database, KEEP_DAYS, KEPT_AFTER_DELETE_DAYS};
use crate::data::market::Category;
use crate::data::target::parse_elsewhere;
use crate::format;
use crate::kit::{
    Block, Button, Card, Chip, Dialog, Empty, Form, Notice, Page, Row, Table, Text, Tone, facts,
    text,
};
use crate::route::Route;
use crate::screens::system::held_back;
use crate::screens::{app_links, target, volumes};
use crate::ui::View;

pub fn view(state: &State, v: &View) -> Page {
    let data = &v.data.databases;
    let mut page = Page::new("Databases")
        .summary(format!(
            "Manage {} {} and review backup and restore history.",
            data.list.len(),
            if data.list.len() == 1 {
                "database"
            } else {
                "databases"
            }
        ))
        .action(Button::go("New database", Route::DatabaseNew(None)).primary())
        .action(Button::go(
            "Marketplace",
            Route::Market(Some(Category::Databases)),
        ))
        .action(Button::go("Object storage", Route::Storage));

    if let Some(notice) = held_back(v) {
        page = page.notice(notice);
    }
    for database in &data.list {
        if let Some(notice) = test_failed(database, v) {
            page = page.notice(notice);
        }
    }
    if let Some(notice) = target_trouble(data, v) {
        page = page.notice(notice);
    }

    page.with(Block::Columns {
        wide: [
            Some(Card::new("All databases").with(all(data, v)).into()),
            recent_backups(data, v),
            kept(data, v),
            volumes::card(v),
        ]
        .into_iter()
        .flatten()
        .collect(),
        side: vec![backup_facts(state, data, v), restore_tests(data, v)],
    })
    .dialog(stop_copying(state, v))
}

fn test_failed(database: &Database, v: &View) -> Option<Notice> {
    let test = database
        .restore_test
        .as_ref()
        .filter(|_| database.test_failed())?;
    let since = backup_time(database, test.backup, v);
    Some(
        Notice::new(
            Tone::Bad,
            Text::new()
                .toned(
                    Tone::Bad,
                    format!("{}: the last restore test failed. ", database.name),
                )
                .and(format!(
                    "{} Until a test passes, do not count on its backups from {since} on.",
                    test.note
                )),
        )
        .action(Button::go(
            format!("Open {}", database.name),
            Route::Database(database.name.clone()),
        )),
    )
}

/// What keeps backups from being made, or from leaving the server.
fn target_trouble(data: &Data, v: &View) -> Option<Notice> {
    if data.target.is_none() {
        return Some(Notice::new(
            Tone::Warn,
            Text::new()
                .toned(Tone::Warn, "No backup target is set up. ")
                .and("Databases can be created and used, but nothing is backed up until there is somewhere to keep backups. Set one below."),
        ));
    }
    let address = data.elsewhere()?;
    if let Some((since, why)) = &data.copy_failing {
        let since = v.at(*since);
        // One that was restored copies nothing until it takes over.
        let (what, meanwhile) = if v.data.system.holds_back() {
            (
                "Havn cannot look at",
                "What the old Havn sent there last is in no list yet. Havn tries again every 10 minutes.",
            )
        } else {
            (
                "Nothing is copied to",
                "Backups are still taken, but the new ones are only on the server Havn runs on. Havn tries again every 10 minutes.",
            )
        };
        let what = format!("{what} {address} since {since}: {why}. ");
        return Some(Notice::new(
            Tone::Bad,
            Text::new().toned(Tone::Bad, what).and(meanwhile),
        ));
    }
    let (since, why) = data.tidying_failing.as_ref()?;
    Some(target::cannot_tidy(address, *since, why, v))
}

fn all(data: &Data, v: &View) -> Table {
    let rows = data.list.iter().map(|database| {
        Row::new(database.name.clone())
            .cell(Text::new().link(
                database.name.clone(),
                Route::Database(database.name.clone()),
            ))
            .cell(format!("{} {}", database.kind.label(), database.version))
            .cell(node_link(&database.node, v))
            .cell(disk_meter(database))
            .cell(app_links(&database.apps, "none", v))
            .cell(standing(database, v))
            .cell(match database.backups.first() {
                Some(backup) => backup_words(backup, v),
                None => Text::new().muted("none yet"),
            })
    });
    Table::new([
        "Database",
        "Kind",
        "Server",
        "Disk",
        "Used by",
        "State",
        "Last backup",
    ])
    .rows(rows)
    .empty(
        Empty::new(
            "No databases yet",
            text("Create PostgreSQL, MySQL or Redis and link it to an app."),
        )
        .action(Button::go("Create the first database", Route::DatabaseNew(None)).primary()),
    )
}

fn recent_backups(data: &Data, v: &View) -> Option<Block> {
    const SHOWN: usize = 8;
    if data.list.is_empty() {
        return None;
    }
    let mut all: Vec<(&Database, &Backup)> = data
        .list
        .iter()
        .flat_map(|database| {
            database
                .backups
                .iter()
                .map(move |backup| (database, backup))
        })
        .collect();
    all.sort_by(|a, b| b.1.at.cmp(&a.1.at).then_with(|| a.0.name.cmp(&b.0.name)));
    let total = all.len();
    let rows = all.into_iter().take(SHOWN).map(|(database, backup)| {
        Row::new(format!("{}-{}", database.name, backup.id))
            .cell(Text::new().link(
                database.name.clone(),
                Route::Database(database.name.clone()),
            ))
            .cell(backup.kind.label())
            .cell(backup_words(backup, v))
            .cell(if backup.state.is_done() {
                text(format::bytes(backup.size))
            } else {
                Text::new().muted("nothing")
            })
    });
    Some(
        Card::new("Recent backups")
            .aside(Text::new().muted(format!("The newest {} of {total}", SHOWN.min(total))))
            .with(
                Table::new(["Database", "Kind", "When", "Size"])
                    .rows(rows)
                    .empty(Empty::new(
                        "No backups yet",
                        text("The first ones are taken tonight at 03:10."),
                    )),
            )
            .into(),
    )
}

fn kept(data: &Data, v: &View) -> Option<Block> {
    if data.kept.is_empty() {
        return None;
    }
    let rows = data.kept.iter().map(|kept| {
        Row::new(kept.name.clone())
            .cell(Text::new().mono(kept.name.clone()))
            .cell(kept.kind.label())
            .cell(v.at(kept.deleted))
            .cell(format!(
                "{} backups, until {}",
                kept.backups,
                v.clock().date(kept.until)
            ))
    });
    Some(
        Card::new("Deleted, backups still kept")
            .aside(Text::new().muted(format!("For {KEPT_AFTER_DELETE_DAYS} days after deleting")))
            .with(
                Table::new(["Database", "Kind", "Deleted", "Kept"])
                    .rows(rows)
                    .empty(Empty::new(
                        "Nothing here",
                        text("No deleted database has backups left."),
                    )),
            )
            .into(),
    )
}

fn backup_facts(state: &State, data: &Data, v: &View) -> Block {
    let server = v.data.capabilities.server;
    let mut rows = vec![
        (
            "Every night",
            text(
                "A full backup at 03:10, for every database and every volume of an app that has nightly backups on.",
            ),
        ),
        (
            "In between",
            text(if server {
                "Nothing is kept of the changes between two backups: a database goes back to the moment of one of them."
            } else {
                "PostgreSQL and MySQL also send every change as it happens, so they can be restored to any moment. Redis keeps the nightly snapshots only."
            }),
        ),
        ("Kept", text(format!("{KEEP_DAYS} days."))),
        (
            "Checked",
            text(if server {
                "Every Sunday the newest backup of each database is restored into a throwaway copy, which must answer a query."
            } else {
                "Every Sunday the newest backup of each database is restored into a throwaway copy and compared."
            }),
        ),
        (
            "Copied to",
            match data.elsewhere() {
                Some(address) => Text::new().mono(address).and(", as soon as each is done"),
                None => Text::new().toned(Tone::Warn, "nowhere yet"),
            },
        ),
    ];
    match (&data.account, &data.target) {
        (Some(account), _) => rows.push(("Way in", target::way_in(account))),
        (None, Some(kept)) => rows.push((
            "Kept on",
            Text::new().and(kept.clone()).and(
                ". If its disk fails, they are lost, together with the databases on that server.",
            ),
        )),
        (None, None) => {}
    }
    Card::new("How backups work")
        .with(facts(rows))
        .with(target_form(state, data, v))
        .into()
}

/// The form for the target, as it opens.
pub(super) fn target_draft(data: &Data) -> target::Draft {
    // A server without a target names its own folder, which is no address.
    let address = data.account.as_ref().and(data.target.as_deref());
    target::Draft::of(address, data.account.as_ref())
}

const NOTE: &str = "Backups already made are copied there too. What is at the old place stays there. They are sent as they are, not locked with the encryption key: whoever can read the target can read them.";

/// The way to change where backups are copied to.
fn target_form(state: &State, data: &Data, v: &View) -> Block {
    let Some(draft) = &state.target else {
        let open = if data.account.is_some() {
            "Change where backups go"
        } else {
            "Set where backups go"
        };
        let mut buttons = vec![Button::new(open, Msg::EditTarget)];
        if data.account.is_some() {
            buttons.push(Button::new("Stop copying", Msg::AskStopCopying).quiet());
        }
        return buttons.into();
    };
    let sending = v.sending(|command| matches!(command, Command::Databases(Cmd::SetTarget { .. })));
    Form {
        fields: draft.fields::<Msg>(
            parse_elsewhere,
            "s3://backups/databases",
            "S3 storage and a path in it, or an SFTP server such as sftp://nas.example.com/databases. Give each installation of Havn a path of its own.",
        ),
        submit: Button::send("Save", Msg::SaveTarget).primary().busy_if(sending),
        cancel: Some(Button::new("Cancel", Msg::CancelTarget).quiet()),
        note: Some(text(match volumes::left_behind(v) {
            Some(left) => format!("{NOTE} If you name another place: {left}"),
            None => NOTE.to_owned(),
        })),
    }
    .into()
}

/// The question before backups are copied nowhere.
fn stop_copying(state: &State, v: &View) -> Option<Dialog> {
    let data = &v.data.databases;
    let address = data.elsewhere().filter(|_| state.stop_copying)?;
    let mut body = format!(
        "New backups stay on the server Havn runs on, and are lost with it. What is at {address} stays there, and Havn no longer deletes the old ones."
    );
    if let Some(left) = volumes::left_behind(v) {
        body.push(' ');
        body.push_str(&left);
    }
    Some(Dialog {
        title: "Stop copying backups?".to_owned(),
        body: vec![text(body).into()],
        confirm: Button::send("Stop copying", Msg::StopCopying).danger(),
        cancel: Button::new("Keep copying", Msg::KeepCopying),
    })
}

fn restore_tests(data: &Data, v: &View) -> Block {
    let rows = data.list.iter().map(|database| {
        let row = Row::new(database.name.clone()).cell(Text::new().link(
            database.name.clone(),
            Route::Database(database.name.clone()),
        ));
        match &database.restore_test {
            Some(test) => row.cell(v.at(test.at)).cell(if test.ok {
                Chip::new(Tone::Good, "Passed")
            } else {
                Chip::new(Tone::Bad, "Failed")
            }),
            None => row
                .cell(Text::new().muted("never"))
                .cell(Chip::new(Tone::Quiet, "Not tested yet")),
        }
    });
    Card::new("Restore tests")
        .aside(Text::new().muted("Restore tests check whether your backups are usable."))
        .with(
            Table::new(["Database", "Last test", "Result"])
                .rows(rows)
                .empty(Empty::new(
                    "Nothing to test",
                    text("There are no databases."),
                )),
        )
        .into()
}
