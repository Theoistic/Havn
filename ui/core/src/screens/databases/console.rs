//! The SQL console of a database.

use super::{Asking, Msg, State};
use crate::data::Command;
use crate::data::databases::{Answer, Cmd, Database, ROW_LIMIT};
use crate::kit::{
    Block, Button, Card, Empty, Field, FieldKind, Form, Notice, Row, Switch, Table, Text, Tone,
    text,
};
use crate::ui::View;

pub(super) fn console(state: &State, database: &Database, v: &View) -> Block {
    let name = &database.name;
    if !database.kind.speaks_sql() {
        return Card::new("Console")
            .with(text(format!(
                "{} is not a SQL database, so there is no query console for it here. Use redis-cli from a one-off command of an app that is linked to it.",
                database.kind.label()
            )))
            .into();
    }
    let writing = state.writing.as_deref() == Some(name.as_str());
    let sending = v.sending(
        |command| matches!(command, Command::Databases(Cmd::Query { name: n, .. }) if n == name),
    );

    let mut card = Card::new("SQL console")
        .aside(Text::new().muted(format!(
            "Shows the first {ROW_LIMIT} rows. Every query is written to the audit log."
        )))
        .with(Form {
            fields: vec![
                Field::new("Query", state.sql.clone(), |typed| Msg::Sql(typed).into())
                    .kind(FieldKind::Area)
                    .placeholder("select count(*) from orders"),
            ],
            submit: Button::send("Run", Msg::Run { name: name.clone() })
                .primary()
                .busy_if(sending)
                .unless(state.sql.trim().is_empty(), "Type a query first."),
            cancel: None,
            note: None,
        })
        .with(Switch {
            on: writing,
            button: if writing {
                Button::new("Allow changing data", Msg::StopWriting)
            } else {
                Button::new(
                    "Allow changing data",
                    Msg::Ask {
                        name: name.clone(),
                        what: Asking::AllowWriting,
                    },
                )
            },
            note: Some(if writing {
                Text::new()
                    .toned(Tone::Warn, "On until you leave this page. ")
                    .and("INSERT, UPDATE, DELETE and the rest run for real. Of several statements, the answer of the last is shown.")
            } else {
                text("Off: the console only reads. Anything that would change data is refused.")
            }),
        });

    if let Some(result) = &database.console {
        card = card
            .with(
                Text::new()
                    .mono(result.sql.chars().take(200).collect::<String>())
                    .muted(format!(
                        "  {}, by {}, {} ms",
                        v.at(result.at),
                        result.by,
                        result.millis
                    )),
            )
            .with(answer(&result.answer));
    }
    card.into()
}

fn answer(answer: &Answer) -> Block {
    match answer {
        Answer::Error(error) => Notice::new(Tone::Bad, error.clone()).into(),
        Answer::Changed { rows } => {
            Notice::new(Tone::Good, format!("Done. {rows} rows changed.")).into()
        }
        Answer::Rows {
            columns,
            rows,
            total,
        } => {
            let mut table = Table::new(columns.iter().cloned())
                .rows(rows.iter().enumerate().map(|(index, cells)| {
                    cells.iter().fold(Row::new(index.to_string()), |row, cell| {
                        row.cell(Text::new().mono(cell.clone()))
                    })
                }))
                .empty(Empty::new(
                    "No rows",
                    text("The query ran and matched nothing."),
                ));
            if *total > rows.len() as u64 {
                table = table.foot(Notice::new(
                    Tone::Plain,
                    format!(
                        "Showing the first {} of {total} rows. Add a LIMIT or a WHERE to see others.",
                        rows.len()
                    ),
                ));
            }
            table.into()
        }
    }
}
