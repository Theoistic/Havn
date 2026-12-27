//! The console: made-up tables, and answers to the few statements the
//! simulation understands.

use havn_ui_core::data::databases::{Answer, Database, Kind, ROW_LIMIT, statement};

use crate::World;

/// The tables a database is pretended to hold: name, rows, columns.
fn tables(database: &Database) -> Vec<(&'static str, u64, Vec<&'static str>)> {
    match database.user.as_str() {
        "shop" | "shop_restored" => vec![
            (
                "orders",
                48_210,
                vec!["id", "customer_id", "total", "state", "placed_at"],
            ),
            (
                "customers",
                9_304,
                vec!["id", "email", "country", "created_at"],
            ),
            ("products", 1_212, vec!["id", "sku", "name", "price"]),
        ],
        "booking" | "booking_restored" => vec![
            (
                "bookings",
                212_044,
                vec!["id", "guest_id", "room_id", "from_day", "to_day", "state"],
            ),
            ("guests", 51_730, vec!["id", "name", "email"]),
            ("rooms", 86, vec!["id", "label", "beds"]),
        ],
        "crm" | "crm_restored" => vec![
            ("contacts", 18_902, vec!["id", "name", "company", "owner"]),
            (
                "invoices",
                64_118,
                vec!["id", "contact_id", "amount", "due"],
            ),
        ],
        // A new or a scratch database holds nothing yet.
        _ => Vec::new(),
    }
}

fn cell(column: &str, table: &str, row: u64) -> String {
    let pick = |salt: u64, most: u64| {
        (World::noise(&format!("{table}.{column}"), row * 31 + salt) * most as f64) as u64
    };
    match column {
        "id" => (row + 1).to_string(),
        "email" => format!("user{}@example.com", pick(1, 90_000)),
        "name" | "label" => format!("{table}-{}", pick(2, 9_000)),
        "state" => ["open", "paid", "shipped", "cancelled"][pick(3, 4).min(3) as usize].to_owned(),
        "country" => ["FO", "DK", "IS", "NO"][pick(4, 4).min(3) as usize].to_owned(),
        "total" | "price" | "amount" => format!("{}.{:02}", pick(5, 900) + 5, pick(6, 100)),
        name if name.ends_with("_at") || name.ends_with("_day") || name == "due" => {
            format!("2026-{:02}-{:02}", pick(7, 12) + 1, pick(8, 28) + 1)
        }
        _ => pick(9, 9_000).to_string(),
    }
}

/// The word after `keyword` in `words`, without quotes and punctuation.
fn word_after<'a>(words: &[&'a str], keyword: &str) -> Option<&'a str> {
    let at = words
        .iter()
        .position(|word| word.eq_ignore_ascii_case(keyword))?;
    words
        .get(at + 1)
        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric() && c != '_'))
}

pub(super) fn answer(database: &Database, sql: &str, write: bool) -> Answer {
    if let Some(problem) = database.query_problem(sql, write) {
        return Answer::Error(problem);
    }
    // Several run in order, up to one that fails, and the last one answers.
    let mut last = Answer::Changed { rows: 0 };
    for sql in statement(sql).split(';') {
        last = answer_one(database, sql, write);
        if matches!(last, Answer::Error(_)) {
            break;
        }
    }
    last
}

fn answer_one(database: &Database, sql: &str, write: bool) -> Answer {
    let sql = statement(sql);
    let words: Vec<&str> = sql.split_whitespace().collect();
    let first = words.first().copied().unwrap_or_default();
    let verb = first.to_lowercase();
    match verb.as_str() {
        "select" | "show" | "explain" | "with" | "table" => look(database, sql, &words, &verb),
        "insert" | "update" | "delete" | "create" | "drop" | "alter" | "truncate" if write => {
            change(database, &words, &verb)
        }
        "insert" | "update" | "delete" | "create" | "drop" | "alter" | "truncate" => {
            Answer::Error(format!(
                "This session only reads. Switch on writing to run {}.",
                verb.to_uppercase()
            ))
        }
        _ => {
            let shown: String = first.chars().take(40).collect();
            Answer::Error(format!("Syntax error at or near \"{shown}\"."))
        }
    }
}

fn unknown(database: &Database, table: &str) -> Answer {
    let shown: String = table.chars().take(40).collect();
    Answer::Error(match database.kind {
        Kind::MySql => format!("Table '{}.{shown}' doesn't exist.", database.user),
        _ => format!("Relation \"{shown}\" does not exist."),
    })
}

/// How many of `rows` a statement is about: a WHERE matches a seventh.
fn matching(words: &[&str], rows: u64) -> u64 {
    if words.iter().any(|word| word.eq_ignore_ascii_case("where")) {
        rows / 7
    } else {
        rows
    }
}

/// The answer to a statement that changes something.
fn change(database: &Database, words: &[&str], verb: &str) -> Answer {
    let table = ["from", "into", "update", "table"]
        .iter()
        .find_map(|keyword| word_after(words, keyword));
    let Some(table) = table else {
        return Answer::Error(format!(
            "Syntax error at the end of the {} statement.",
            verb.to_uppercase()
        ));
    };
    let known = tables(database)
        .into_iter()
        .find(|(name, ..)| name.eq_ignore_ascii_case(table));
    match (verb, known) {
        ("create", None) => Answer::Changed { rows: 0 },
        ("create", Some(_)) => Answer::Error(format!("Relation \"{table}\" already exists.")),
        (_, None) => unknown(database, table),
        ("insert", Some(_)) => Answer::Changed { rows: 1 },
        ("delete" | "update", Some((_, rows, _))) => Answer::Changed {
            rows: matching(words, rows),
        },
        (_, Some(_)) => Answer::Changed { rows: 0 },
    }
}

/// The answer to a statement that only reads.
fn look(database: &Database, sql: &str, words: &[&str], verb: &str) -> Answer {
    let known = tables(database);
    let lower = sql.to_lowercase();
    if verb == "show" || lower.contains("information_schema") || lower.contains("pg_tables") {
        return Answer::Rows {
            columns: vec!["table".to_owned(), "rows".to_owned()],
            total: known.len() as u64,
            rows: known
                .iter()
                .map(|(name, rows, _)| vec![(*name).to_owned(), rows.to_string()])
                .collect(),
        };
    }
    let one = |column: &str, value: String| Answer::Rows {
        columns: vec![column.to_owned()],
        rows: vec![vec![value]],
        total: 1,
    };
    let table = word_after(words, "from").or_else(|| {
        (verb == "table")
            .then(|| word_after(words, "table"))
            .flatten()
    });
    let Some(table) = table else {
        // No table: an expression such as `select version()`.
        let expression = sql[verb.len()..].trim();
        return one(
            "?column?",
            if expression.to_lowercase().starts_with("version") {
                format!("{} {}", database.kind.label(), database.version)
            } else {
                expression.chars().take(60).collect()
            },
        );
    };
    let Some((name, rows, columns)) = known
        .iter()
        .find(|(name, ..)| name.eq_ignore_ascii_case(table))
    else {
        return unknown(database, table);
    };
    if lower.contains("count(") {
        return one("count", rows.to_string());
    }
    let mut total = matching(words, *rows);
    if let Some(limit) = word_after(words, "limit").and_then(|limit| limit.parse::<u64>().ok()) {
        total = total.min(limit);
    }
    let shown = total.min(ROW_LIMIT as u64);
    Answer::Rows {
        columns: columns.iter().map(|column| (*column).to_owned()).collect(),
        rows: (0..shown)
            .map(|row| {
                columns
                    .iter()
                    .map(|column| cell(column, name, row))
                    .collect()
            })
            .collect(),
        total,
    }
}
