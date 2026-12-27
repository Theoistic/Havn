//! Databases: how they are, their backups, and a look at their data.

use havn_ui_contract::clock::iso;
use havn_ui_contract::data::Snapshot;
use havn_ui_contract::data::databases::{
    self, Backup, BackupState, Cmd, Database, KEEP_DAYS, QueryResult, ROW_LIMIT, missing,
};
use havn_ui_contract::format;
use serde::Serialize;
use tokio::time::Instant;

use super::super::answer::{Answer, Cuts, Reply, short};
use super::super::args::{Kind, Param};
use super::{Call, Effect, PATIENCE, REASON, Run, Tool};

const MOST: usize = 100;
const MOST_BACKUPS: usize = 10;

const DATABASE: Param = Param::needed(
    "database",
    Kind::Text,
    "The database's name, as list_databases gives it.",
);

const VERSION: Param = Param::needed(
    "version",
    Kind::Text,
    "The version to go to, one of the newer_versions that list_databases gives.",
);

pub(super) const LIST: Tool = Tool {
    name: "list_databases",
    title: "List databases",
    says: "Every database with its kind, what it is busy with and how the last thing ended, the apps linked to it, its disk, its newest backups and the versions it can be upgraded to.",
    params: &[],
    effect: Effect::Reads,
    run: Run::AtOnce(list),
};

pub(super) const BACK_UP: Tool = Tool {
    name: "back_up_database",
    title: "Take a backup",
    says: "Takes a backup of a database now, beside the nightly ones. The database goes on serving. list_databases shows when it is done.",
    params: &[DATABASE],
    effect: Effect::Changes,
    run: Run::AtOnce(back_up),
};

pub(super) const QUERY: Tool = Tool {
    name: "query_database",
    title: "Query a database",
    says: "Runs one SQL statement that only reads in a PostgreSQL or MySQL database, and answers with at most 100 rows. The database itself refuses to change anything. Needs a token with full scope. Write a LIMIT and name the columns you need.",
    params: &[
        DATABASE,
        Param::needed(
            "sql",
            Kind::Text,
            "One SELECT, WITH, SHOW or EXPLAIN statement, without a semicolon inside it.",
        ),
    ],
    effect: Effect::Reads,
    run: Run::Waits(|call| Box::pin(query(call))),
};

pub(super) const CHECK_UPGRADE: Tool = Tool {
    name: "check_database_upgrade",
    title: "Check an upgrade",
    says: "Looks at what an upgrade of a database to a newer version would run into: starts an empty server of that version beside it, compares the extensions, and changes nothing. list_databases shows what it found, as upgrade_check.",
    params: &[DATABASE, VERSION],
    effect: Effect::Changes,
    run: Run::AtOnce(check_upgrade),
};

pub(super) const UPGRADE: Tool = Tool {
    name: "upgrade_database",
    title: "Upgrade a database",
    says: "Upgrades a database to a newer version, after a backup. The apps linked to it cannot use it meanwhile, and there is no going back to the old version but a restore into a copy. Use check_database_upgrade first. Waits for a person to approve it. list_databases shows how it ended.",
    params: &[DATABASE, VERSION, REASON],
    effect: Effect::Interrupts,
    run: Run::AtOnce(upgrade),
};

#[derive(Serialize)]
struct Databases<'a> {
    databases: Vec<Line<'a>>,
    /// Where backups go, if anywhere.
    backups_go_to: Option<&'a str>,
}

#[derive(Serialize)]
struct Line<'a> {
    name: &'a str,
    kind: &'static str,
    version: &'a str,
    server: &'a str,
    state: String,
    apps: &'a [String],
    memory: String,
    disk: String,
    nightly_backups: bool,
    newest_backups: Vec<BackupLine>,
    newer_versions: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    upgrade_check: Option<UpgradeCheck<'a>>,
    /// How the last thing it was busy with ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    last_ended: Option<String>,
}

#[derive(Serialize)]
struct UpgradeCheck<'a> {
    version: &'a str,
    at: String,
    /// Empty when nothing stands in the way.
    problems: Vec<String>,
    /// A guess.
    would_not_answer_for: String,
}

#[derive(Serialize)]
struct BackupLine {
    backup: u32,
    at: String,
    kind: &'static str,
    state: String,
    size: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    restore_tested: Option<bool>,
}

fn list(call: &Call<'_>) -> Reply {
    let data = call.see();
    call.check_shown(&data, "databases")?;
    let mut cuts = Cuts::default();
    let lines = data.databases.list.iter().map(|database| Line {
        name: &database.name,
        kind: database.kind.label(),
        version: &database.version,
        server: &database.node,
        state: match &database.operation {
            _ if database.lost => {
                "its data is not on its server any more; a backup can be restored as a copy"
                    .to_owned()
            }
            _ if database.is_left_behind(&data) => {
                "its server was removed, with the data on its disks".to_owned()
            }
            _ if database.is_silent(&data) => "its server does not report".to_owned(),
            Some(operation) => match &operation.trouble {
                Some(trouble) => short(trouble),
                None => operation.work.label(),
            },
            None => "ready".to_owned(),
        },
        apps: &database.apps,
        memory: format::bytes(database.memory),
        disk: format!(
            "{} of {} used",
            format::bytes(database.used),
            format::bytes(database.disk)
        ),
        nightly_backups: database.nightly,
        newest_backups: database
            .backups
            .iter()
            .take(MOST_BACKUPS)
            .map(backup)
            .collect(),
        newer_versions: database.kind.newer_than(&database.version),
        upgrade_check: database.precheck.as_ref().map(|check| UpgradeCheck {
            version: &check.to,
            at: iso(check.at),
            problems: check.problems.iter().map(|text| short(text)).collect(),
            would_not_answer_for: check.downtime(),
        }),
        last_ended: database.finished.as_ref().map(|ended| short(&ended.text)),
    });
    let body = Databases {
        databases: cuts.first("databases", lines, MOST),
        backups_go_to: data.databases.target.as_deref(),
    };
    let all: u64 = data.databases.list.iter().map(backups_of).sum();
    let shown = data.databases.list.iter().map(backups_of);
    let shown: u64 = shown.map(|count| count.min(MOST_BACKUPS as u64)).sum();
    cuts.note(
        &format!("backups, which are kept for {KEEP_DAYS} days"),
        shown,
        all,
    );
    Answer::new(&data, body).cut(cuts).reply()
}

fn backups_of(database: &Database) -> u64 {
    database.backups.len() as u64
}

fn backup(backup: &Backup) -> BackupLine {
    BackupLine {
        backup: backup.id,
        at: iso(backup.at),
        kind: backup.kind.label(),
        state: match &backup.state {
            BackupState::Done => "done".to_owned(),
            BackupState::Running => "running".to_owned(),
            BackupState::Failed(why) => format!("failed: {}", short(why)),
            BackupState::Missed(why) => format!("missed: {}", short(why)),
        },
        size: format::bytes(backup.size),
        restore_tested: backup.tested,
    }
}

fn back_up(call: &Call<'_>) -> Reply {
    let name = call.args.text(DATABASE.name).to_owned();
    call.order(Cmd::Backup { name }, "The backup is being taken.")
}

fn check_upgrade(call: &Call<'_>) -> Reply {
    let name = call.args.text(DATABASE.name).to_owned();
    let to = call.args.text(VERSION.name).to_owned();
    call.order(
        Cmd::Precheck { name, to },
        "The upgrade is being checked. list_databases shows what was found.",
    )
}

fn upgrade(call: &Call<'_>) -> Reply {
    let name = call.args.text(DATABASE.name);
    let to = call.args.text(VERSION.name);
    let command = Cmd::Upgrade {
        name: name.to_owned(),
        to: to.to_owned(),
    };
    call.ask_if(command, |data| {
        let database = data.databases.get(name).ok_or_else(|| missing(name));
        let begins = database.and_then(|database| database.may_upgrade(data, to));
        begins.map(drop).map_err(|refusal| refusal.message)
    })
}

#[derive(Serialize)]
struct Rows {
    columns: Vec<String>,
    rows: Vec<Vec<String>>,
    took_ms: u32,
}

/// Sends the query as the database's page does, and waits for the answer to
/// be there.
async fn query(call: &Call<'_>) -> Reply {
    let name = call.args.text(DATABASE.name);
    let sql = call.args.text("sql");
    let _turn = call.turn().await?;
    let answer_to_last = |data: &Snapshot| {
        let database = data.databases.get(name)?;
        database.console.clone()
    };
    let last = answer_to_last(&call.see());
    call.send(Cmd::Query {
        name: name.to_owned(),
        sql: sql.to_owned(),
        write: false,
    })?;

    loop {
        let (seen, data) = call.engine.view(call.actor);
        let answer = answer_to_last(&data);
        if let Some(answer) = answer.filter(|answer| answer.sql == sql)
            && last.as_ref() != Some(&answer)
        {
            return told(&data, answer);
        }
        let left = call.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!(
                "No answer after {} seconds, so nobody waits for it any more. The database ends the query by itself. Ask for less, for example with LIMIT or a narrower WHERE.",
                PATIENCE.as_secs()
            ));
        }
        call.engine.changed_after(seen, left).await;
    }
}

fn told(data: &Snapshot, result: QueryResult) -> Reply {
    let (mut columns, mut rows, total) = match result.answer {
        databases::Answer::Rows {
            columns,
            rows,
            total,
        } => (columns, rows, total),
        databases::Answer::Changed { .. } => (Vec::new(), Vec::new(), 0),
        databases::Answer::Error(message) => {
            return Err(format!(
                "The query gave no answer. The database wrote: {}",
                short(&message)
            ));
        }
    };
    for text in columns.iter_mut().chain(rows.iter_mut().flatten()) {
        *text = short(text);
    }
    let mut cuts = Cuts::default();
    // As many columns as the first row has room for, with their names. The
    // other rows are left out where there is none for them.
    let first = rows.first();
    let wide = columns.iter().enumerate();
    let wide = wide.map(|(at, name)| (name, first.and_then(|row| row.get(at))));
    let shown = cuts.first("columns", wide, usize::MAX).len();
    columns.truncate(shown);
    for row in &mut rows {
        row.truncate(shown);
    }
    let rows: Vec<Vec<String>> = Cuts::default().first("rows", rows, ROW_LIMIT);
    cuts.note("rows", rows.len() as u64, total);
    let body = Rows {
        columns,
        rows,
        took_ms: result.millis,
    };
    Answer::new(data, body)
        .outside("columns and rows are what apps and their users stored in the database")
        .cut(cuts)
        .reply()
}
