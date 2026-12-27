//! Tables and what their cells hold.

use dioxus::prelude::*;
use havn_ui_core::kit::{Align, Cell, Row, Table};

use super::{Send, blocks, controls, text, tone};

const fn align(align: Align) -> &'static str {
    match align {
        Align::Start => "start",
        Align::End => "end",
    }
}

/// A table with column labels for the narrow layout. Keep the real column
/// headers in both layouts so assistive technology can navigate the table.
pub(crate) fn table(table: &Table, on: Send) -> Element {
    rsx! {
        div { class: "table-wrap",
            div { class: "table-box",
                table { class: "table", role: "table",
                    thead {
                        tr {
                            for column in table.columns.iter() {
                                th { scope: "col", "data-align": align(column.align), "{column.label}" }
                            }
                        }
                    }
                    tbody { role: "rowgroup",
                        for entry in table.rows.iter() {
                            {row(entry, table, on)}
                        }
                    }
                }
                if table.rows.is_empty() {
                    if let Some(empty) = &table.empty {
                        div { class: "table-empty", {controls::empty(empty, on)} }
                    }
                }
            }
            if let Some(foot) = &table.foot {
                div { class: "table-foot", {controls::notice(foot, on)} }
            }
        }
    }
}

fn row(row: &Row, table: &Table, on: Send) -> Element {
    let width = table.columns.len().max(1);
    rsx! {
        Fragment { key: "{row.key}",
            tr { role: "row", "data-tone": tone(row.tone),
                for (index , entry) in row.cells.iter().enumerate() {
                    td {
                        role: "cell",
                        "data-align": table.columns.get(index).map_or("start", |column| align(column.align)),
                        "data-label": table.columns.get(index).map(|column| column.label.as_str()),
                        div { class: "cell-value", {cell(entry, on, &menu_id(table, row, index))} }
                    }
                }
            }
            if !row.detail.is_empty() {
                tr { class: "row-detail", "data-tone": tone(row.tone),
                    td { colspan: "{width}",
                        div { class: "blocks", {blocks::blocks(&row.detail, on)} }
                    }
                }
            }
        }
    }
}

/// A name for the actions menu of one cell that no other cell on the page
/// shares: the table's columns, the row's key and the column tell it apart.
fn menu_id(table: &Table, row: &Row, column: usize) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for column in &table.columns {
        column.label.hash(&mut hasher);
    }
    row.key.hash(&mut hasher);
    column.hash(&mut hasher);
    format!("actions-{:x}", hasher.finish())
}

fn cell(cell: &Cell, on: Send, menu: &str) -> Element {
    match cell {
        Cell::Text(words) => text::text(words, on),
        Cell::Lines(lines) => rsx! {
            div { class: "lines",
                for line in lines.iter() {
                    div { class: "line", {text::text(line, on)} }
                }
            }
        },
        Cell::Chip(chip) => controls::chip(chip),
        Cell::Meter(meter) => controls::meter(meter),
        Cell::Spark(spark) => controls::spark(spark),
        Cell::Stepper(stepper) => controls::stepper(stepper, on),
        Cell::Buttons(buttons) => controls::row_actions(buttons, menu, on),
    }
}
