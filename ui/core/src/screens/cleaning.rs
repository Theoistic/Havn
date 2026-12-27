//! What fills the disks of the servers and could go, and when Havn removes it
//! by itself: a card on the page of the servers.

use crate::data::cluster::Node;
use crate::data::nodes::{Cleaning, Cmd, Leftover};
use crate::data::{Command, Outcome};
use crate::kit::{
    Block, Button, Card, Empty, Field, FieldKind, Form, Meter, Row, Switch, Table, Text, Tone, text,
};
use crate::route::Route;
use crate::ui::{Cx, View};
use crate::{Pressure, format};

use super::number;

/// The numbers as they are typed.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    from: String,
    keep: String,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    /// The numbers being changed, while that form is open.
    pub draft: Option<Draft>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Switch(bool),
    Edit,
    From(String),
    Keep(String),
    Save,
    Cancel,
}

fn from(draft: &Draft) -> Result<u64, String> {
    number(&draft.from, &Cleaning::FROM, "percent")
}

fn keep(draft: &Draft) -> Result<u64, String> {
    number(&draft.keep, &Cleaning::KEEP, "builds")
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    let now = cx.data.nodes.cleaning;
    match msg {
        Msg::Switch(on) => cx.send(Cmd::SetCleaning(Cleaning { on, ..now })),
        Msg::Edit => {
            state.draft = Some(Draft {
                from: now.from.to_string(),
                keep: now.keep.to_string(),
            });
        }
        Msg::From(typed) => {
            if let Some(draft) = &mut state.draft {
                draft.from = typed;
            }
        }
        Msg::Keep(typed) => {
            if let Some(draft) = &mut state.draft {
                draft.keep = typed;
            }
        }
        Msg::Save => {
            if let Some(draft) = &state.draft
                && let (Ok(from), Ok(keep)) = (from(draft), keep(draft))
            {
                cx.send(Cmd::SetCleaning(Cleaning {
                    from: from as u32,
                    keep: keep as u32,
                    ..now
                }));
            }
        }
        Msg::Cancel => state.draft = None,
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, _cx: &mut Cx) {
    // The form closes once the numbers are in; a refusal leaves it open.
    if matches!(command, Command::Nodes(Cmd::SetCleaning(_))) && outcome.is_ok() {
        state.draft = None;
    }
}

/// The card for the page of the servers.
pub fn card(state: &State, v: &View) -> Block {
    let cleaning = v.data.nodes.cleaning;
    let sending = v.sending(|command| matches!(command, Command::Nodes(Cmd::SetCleaning(_))));
    let mut card = Card::new("Disk space")
        .aside(Text::new().muted("Old images, stopped containers and what is left of builds"))
        .with(
            Table::new(["Disk of", "In use", "Can be removed", ""])
                .numbers(&[2])
                .rows(v.data.cluster.nodes.iter().map(|node| row(node, v)))
                .empty(Empty::new(
                    "No servers",
                    text("Havn has not heard from its own server yet."),
                )),
        )
        .with(Switch {
            on: cleaning.on,
            button: Button::send("Clean up when a disk gets full", Msg::Switch(!cleaning.on))
                .busy_if(sending),
            note: Some(text(if cleaning.on {
                format!(
                    "{} It never removes a volume that way, nor an image that no app here has used.",
                    cleaning.says()
                )
            } else {
                cleaning.says()
            })),
        });
    card = match &state.draft {
        None => card.with(vec![Button::new("Change the numbers", Msg::Edit)]),
        Some(draft) => card.with(Form {
            fields: vec![
                Field::new("Clean up from (% full)", draft.from.clone(), |typed| {
                    Msg::From(typed).into()
                })
                .kind(FieldKind::Number)
                .error(from(draft).err()),
                Field::new("Builds kept for each app", draft.keep.clone(), |typed| {
                    Msg::Keep(typed).into()
                })
                .kind(FieldKind::Number)
                .help("Images that Havn built are in no registry. You can go back to a release only while its image is kept. This holds for cleaning up by hand too.")
                .error(keep(draft).err()),
            ],
            submit: Button::send("Save", Msg::Save).primary().busy_if(sending),
            cancel: Some(Button::new("Cancel", Msg::Cancel).quiet()),
            note: None,
        }),
    };
    card.into()
}

fn row(node: &Node, v: &View) -> Row {
    let detail = v.data.nodes.detail(&node.name);
    let leftovers = detail.map(|detail| detail.leftovers.as_slice());
    let size: u64 = leftovers
        .unwrap_or_default()
        .iter()
        .map(|leftover| Leftover::size(leftover).bytes())
        .sum();
    let page = Route::Node(node.name.clone());
    let row = Row::new(node.name.clone()).cell(Text::new().link(node.name.clone(), page.clone()));
    let row = match node.percent_full() {
        None => row.cell(Text::new().muted("not known yet")),
        Some(percent) => {
            let ratio = f64::from(percent) / 100.0;
            row.cell(Meter {
                ratio,
                label: format!(
                    "{} of {}",
                    format::bytes(node.disk_used),
                    format::bytes(node.disk)
                ),
                tone: if node.state.is_reporting() {
                    Pressure::of(Some(ratio)).tone()
                } else {
                    Tone::Quiet
                },
            })
        }
    };
    row.cell(if size == 0 {
        Text::new().muted("nothing")
    } else {
        text(format::bytes(havn_types::ByteSize(size)))
    })
    .cell(vec![
        Button::go("See and remove", page).unless(size == 0, "There is nothing to remove."),
    ])
}
