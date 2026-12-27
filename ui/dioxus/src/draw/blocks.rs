//! Everything a page can hold.

use dioxus::prelude::*;
use havn_ui_core::kit::{Bars, Block, Card, Fact, LogLine, Step, StepState, Strip, Tile};

use super::{ChartView, Send, Shared, controls, table, text, tone};
use crate::browser;

pub(crate) fn blocks(blocks: &[Block], on: Send) -> Element {
    rsx! {
        for entry in blocks.iter() {
            {block(entry, on)}
        }
    }
}

fn block(block: &Block, on: Send) -> Element {
    match block {
        Block::Tiles(tiles) => rsx! {
            div { class: "tiles",
                for entry in tiles.iter() {
                    {tile(entry, on)}
                }
            }
        },
        Block::Card(card) => self::card(card, on),
        Block::Columns { wide, side } => rsx! {
            div { class: "columns",
                div { class: "wide blocks", {blocks(wide, on)} }
                div { class: "side blocks", {blocks(side, on)} }
            }
        },
        Block::Grid(cells) => rsx! {
            div { class: "grid", {blocks(cells, on)} }
        },
        Block::Table(entry) => table::table(entry, on),
        Block::Facts(entries) => facts(entries, on),
        Block::Note(notice) => controls::notice(notice, on),
        Block::Para(words) => rsx! {
            p { class: "para", {text::text(words, on)} }
        },
        Block::Buttons(buttons) => rsx! {
            div { class: "buttons",
                for button in buttons.iter() {
                    {controls::button(button, on)}
                }
            }
        },
        Block::Form(form) => controls::form(form, on),
        Block::Field(field) => controls::field(field, on, false),
        Block::Choice(choice) => controls::choice(choice, on),
        Block::Switch(switch) => controls::switch(switch, on),
        Block::Meter(meter) => controls::meter(meter),
        Block::Bars(entry) => bars(entry),
        Block::Strips(entries) => rsx! {
            div { class: "strips",
                for entry in entries.iter() {
                    {strip(entry, on)}
                }
            }
        },
        Block::Chart(chart) => rsx! {
            ChartView { chart: Shared::new(chart.clone()) }
        },
        Block::Steps(entries) => rsx! {
            ol { class: "steps",
                for entry in entries.iter() {
                    {step(entry, on)}
                }
            }
        },
        Block::Code(code) => self::code(code),
        Block::Log(lines) => log(lines),
        Block::Empty(empty) => controls::empty(empty, on),
    }
}

fn tile(tile: &Tile, on: Send) -> Element {
    let inside = rsx! {
        div { class: "tile-label",
            "{tile.label}"
            if tile.to.is_some() {
                {super::icon("M6 18 18 6M6 6h12v12")}
            }
        }
        div { class: "tile-value", "{tile.value}" }
        if let Some(note) = &tile.note {
            // A tile that is a link cannot hold another link.
            div { class: "tile-note",
                if tile.to.is_some() {
                    {text::plain(note)}
                } else {
                    {text::text(note, on)}
                }
            }
        }
    };
    match &tile.to {
        Some(route) => rsx! {
            div { class: "tile", "data-tone": tone(tile.tone), {text::link(route, "tile-link", on, inside)} }
        },
        None => rsx! {
            div { class: "tile", "data-tone": tone(tile.tone), {inside} }
        },
    }
}

fn card(card: &Card, on: Send) -> Element {
    rsx! {
        section { class: "card", "data-tone": tone(card.tone), aria_label: "{card.title}",
            header { class: "card-head",
                h2 { class: "card-title", "{card.title}" }
                if let Some(aside) = &card.aside {
                    span { class: "card-aside", {text::text(aside, on)} }
                }
                if !card.actions.is_empty() {
                    div { class: "card-actions",
                        for action in card.actions.iter() {
                            {controls::button(action, on)}
                        }
                    }
                }
            }
            div { class: "blocks", {blocks(&card.body, on)} }
        }
    }
}

fn facts(facts: &[Fact], on: Send) -> Element {
    rsx! {
        dl { class: "facts",
            for fact in facts.iter() {
                dt { "{fact.label}" }
                dd { {text::text(&fact.value, on)} }
            }
        }
    }
}

fn bars(bars: &Bars) -> Element {
    rsx! {
        div { class: "bars",
            div { class: "bars-label", "{bars.label}" }
            div { class: "bars-row", role: "img", aria_label: "{bars.label}",
                for bar in bars.bars.iter() {
                    div { class: "bar", "data-tone": tone(bar.tone), title: "{bar.label}",
                        div {
                            class: "bar-fill",
                            height: "{share(bar.ratio):.1}%",
                        }
                    }
                }
            }
        }
    }
}

/// A ratio as a percentage a bar can be drawn with.
fn share(ratio: f64) -> f64 {
    if ratio.is_finite() {
        ratio.clamp(0.0, 1.0) * 100.0
    } else {
        0.0
    }
}

fn strip(strip: &Strip, on: Send) -> Element {
    rsx! {
        div { class: "strip",
            div { class: "strip-label", {text::text(&strip.label, on)} }
            div { class: "strip-cells", role: "img", aria_label: "{strip.note}",
                for cell in strip.cells.iter() {
                    span { class: "strip-cell", "data-tone": tone(*cell) }
                }
            }
            div { class: "strip-note", "{strip.note}" }
        }
    }
}

fn step(step: &Step, on: Send) -> Element {
    // The state in a word too, for whoever cannot see the mark.
    let (state, word) = match step.state {
        StepState::Done => ("done", "Done"),
        StepState::Now => ("now", "Now"),
        StepState::Waiting => ("waiting", "To come"),
        StepState::Failed => ("failed", "Failed"),
        StepState::Skipped => ("skipped", "Skipped"),
    };
    rsx! {
        li { class: "step", "data-state": state,
            span { class: "step-mark", aria_hidden: "true" }
            div { class: "step-body",
                div { class: "step-title",
                    span { class: "sr", "{word}: " }
                    span { "{step.title}" }
                    if let Some(time) = &step.time {
                        span { class: "step-time", "{time}" }
                    }
                }
                if let Some(detail) = &step.detail {
                    div { class: "step-detail", {text::text(detail, on)} }
                }
            }
        }
    }
}

/// A command or a piece of configuration, with a button that copies it.
fn code(code: &str) -> Element {
    let script = format!(
        "navigator.clipboard.writeText({});",
        browser::js_string(code)
    );
    rsx! {
        div { class: "code",
            pre { tabindex: "0", "{code}" }
            button {
                class: "btn",
                r#type: "button",
                "data-look": "quiet",
                onclick: move |_| {
                    document::eval(&script);
                },
                "Copy"
            }
        }
    }
}

fn log(lines: &[LogLine]) -> Element {
    rsx! {
        div { class: "log", role: "log", tabindex: "0",
            for line in lines.iter() {
                div { class: "log-line", "data-tone": tone(line.tone),
                    span { class: "log-time", "{line.time}" }
                    span { class: "log-source", "{line.source}" }
                    span { class: "log-text", "{line.text}" }
                }
            }
        }
    }
}
