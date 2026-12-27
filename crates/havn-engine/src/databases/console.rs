//! The console: a query typed on a database's page, run by the database's
//! own client inside its container. Reading sessions are kept from writing
//! by the database itself (a read-only transaction, in PostgreSQL as a role
//! that is no superuser), not by guessing from the first word; only what
//! could get round that is refused here. The answer is kept for the one who
//! asked, who sees it in the `console` slot.

use std::time::Duration;

use havn_types::{ByteSize, Timestamp};
use havn_ui_contract::data::databases::{Answer, CELL_LIMIT, QueryResult, ROW_LIMIT, statement};
use havn_ui_contract::data::{Outcome, Receipt};
use havn_ui_contract::format;

use super::containers::{self, Purpose, Target};
use super::{find, passwords, plugin};
use crate::services::{Done, Failure, OUTPUT_LIMIT};
use crate::world::World;

/// The database ends a query of its own after a minute.
const QUERY_LIMIT: Duration = Duration::from_secs(90);

/// A query, and whose it is.
#[derive(Clone, Debug)]
pub(crate) struct Asked {
    /// Who gets the answer: it comes on a later tick, when nobody asks.
    viewer: String,
    sql: String,
    by: String,
    at: Timestamp,
}

pub(super) fn query(world: &mut World, name: &str, sql: String, write: bool) -> Outcome {
    let asked = Asked {
        viewer: world.viewer(),
        by: world.actor.name.clone(),
        at: world.now(),
        sql,
    };
    let sql = &asked.sql;
    let database = find(world, name)?;
    let early = match database.reachable(&world.data) {
        Err(refusal) => Some(refusal.message),
        Ok(()) => database.query_problem(sql, write),
    };
    if let Some(message) = early {
        keep(world, name, asked, 0, Answer::Error(message));
        return Ok(Receipt::silent());
    }
    let statement = statement(sql).to_owned();
    match containers::command(world, name, |plugin, instance| {
        plugin.query(instance, &statement, write)
    }) {
        Some(exec) => {
            containers::run(
                world,
                name,
                Target::Own,
                exec,
                QUERY_LIMIT,
                Vec::new(),
                Purpose::Query(asked),
            );
        }
        None => keep(
            world,
            name,
            asked,
            0,
            Answer::Error(passwords::unreadable(name)),
        ),
    }
    Ok(Receipt::silent())
}

/// Keeps an answer for the one who asked.
fn keep(world: &mut World, name: &str, asked: Asked, millis: u32, answer: Answer) {
    let Asked {
        viewer,
        sql,
        by,
        at,
    } = asked;
    world.databases.answers.entry(viewer).or_default().insert(
        name.to_owned(),
        QueryResult {
            sql,
            at,
            by,
            millis,
            answer,
        },
    );
}

/// One value of an answer, cut when it is very long: a page shows a table,
/// not a document.
fn shown(cell: String) -> String {
    match cell.char_indices().nth(CELL_LIMIT) {
        Some((end, _)) => format!(
            "{}… (cut: {CELL_LIMIT} of {} characters)",
            &cell[..end],
            cell.chars().count()
        ),
        None => cell,
    }
}

/// The answer to a query has come back.
pub(super) fn answered(
    world: &mut World,
    name: &str,
    asked: Asked,
    outcome: &Result<Done, Failure>,
) {
    let Ok(database) = find(world, name) else {
        return;
    };
    let kind = database.kind;
    let (millis, answer) = match outcome {
        Err(Failure::Missing) => (
            0,
            Answer::Error(format!(
                "{name} does not answer right now: its container is not running."
            )),
        ),
        Err(failure) => (
            0,
            Answer::Error(format!("The query could not be run: {}.", failure.words())),
        ),
        Ok(done) if done.truncated => (
            done.millis,
            Answer::Error(format!(
                "The answer is larger than {}, so it is not shown. Ask for less, for example with LIMIT.",
                format::bytes(ByteSize(OUTPUT_LIMIT as u64))
            )),
        ),
        Ok(done) => (
            done.millis,
            match plugin(kind).answer(&containers::output(done)) {
                havn_services::Answer::Rows { columns, mut rows } => {
                    let total = rows.len() as u64;
                    rows.truncate(ROW_LIMIT);
                    Answer::Rows {
                        columns,
                        rows: rows
                            .into_iter()
                            .map(|row| row.into_iter().map(shown).collect())
                            .collect(),
                        total,
                    }
                }
                havn_services::Answer::Changed { rows } => Answer::Changed { rows },
                havn_services::Answer::ReadOnly { verb } => {
                    let verb = if verb.is_empty() {
                        asked
                            .sql
                            .split_whitespace()
                            .next()
                            .unwrap_or_default()
                            .to_uppercase()
                    } else {
                        verb
                    };
                    Answer::Error(format!(
                        "This session only reads. Switch on writing to run {verb}."
                    ))
                }
                havn_services::Answer::Error(message) => Answer::Error(message),
            },
        ),
    };
    keep(world, name, asked, millis, answer);
}
