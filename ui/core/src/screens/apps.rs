//! Every app and where it stands, and making a new one.

use crate::data::apps::{App, AppState, Cmd, name_problem};
use crate::data::cluster::ContainerState;
use crate::data::{Command, Outcome, Why};
use crate::kit::{
    Block, Button, Card, Chip, Empty, Field, FieldKind, Form, Page, Row, Table, Text, Tone, facts,
    text,
};
use crate::route::Route;
use crate::ui::{Cx, View};

/// The form for a new app, while it is open.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    pub name: String,
    /// What the server said was wrong with the name, if it refused.
    pub refused: Option<String>,
    /// Create was pressed; from then on an empty name is called out.
    pub tried: bool,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub search: String,
    pub draft: Option<Draft>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Search(String),
    New,
    Name(String),
    Create,
    Cancel,
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::Search(search) => state.search = search,
        Msg::New => state.draft = Some(Draft::default()),
        Msg::Name(name) => {
            if let Some(draft) = &mut state.draft {
                // Names are lower case; typing a capital should not be an error.
                draft.name = name.to_lowercase();
                draft.refused = None;
            }
        }
        Msg::Create => {
            if let Some(draft) = &mut state.draft {
                draft.tried = true;
                // Space around a pasted name is forgiven; space inside it
                // is not a name, and is said so rather than removed.
                draft.name = draft.name.trim().to_owned();
                if name_problem(&draft.name, &cx.data.apps).is_none() {
                    cx.send(Cmd::Create {
                        name: draft.name.clone(),
                    });
                }
            }
        }
        Msg::Cancel => state.draft = None,
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, cx: &mut Cx) {
    let Command::Apps(Cmd::Create { name, .. }) = command else {
        return;
    };
    match outcome {
        Ok(_) => {
            state.draft = None;
            cx.go(Route::app(name));
        }
        // Someone else took the name between typing and sending.
        Err(refusal) => {
            if let Some(draft) = &mut state.draft
                && matches!(refusal.why, Why::Conflict | Why::Invalid)
            {
                draft.refused = Some(refusal.message.clone());
            }
        }
    }
}

pub fn state_chip(state: AppState) -> Chip {
    let tone = match state {
        AppState::Running => Tone::Good,
        AppState::Deploying | AppState::WaitingForApproval | AppState::Maintenance => Tone::Info,
        AppState::DeployFailed | AppState::Degraded | AppState::Unknown => Tone::Warn,
        AppState::NeverDeployed | AppState::Stopped => Tone::Quiet,
    };
    Chip::new(tone, state.label())
}

pub fn view(state: &State, v: &View) -> Page {
    let data = v.data;
    let needle = state.search.trim().to_lowercase();
    let rows: Vec<Row> = data
        .apps
        .iter()
        .filter(|app| needle.is_empty() || app.name.contains(&needle))
        .map(|app| row(app, v))
        .collect();

    let mut page = Page::new("Apps").summary(match data.apps.len() {
        0 => format!("Create an app in {} to get started.", data.cluster.name),
        1 => format!("1 app in {}.", data.cluster.name),
        n => format!("{n} apps in {}.", data.cluster.name),
    });
    if state.draft.is_none() {
        page = page.action(Button::new("New app", Msg::New).primary());
    }
    page = page.action(Button::go("Marketplace", Route::Market(None)));
    if let Some(draft) = &state.draft {
        page = page.with(create_form(draft, v));
        if data.apps.is_empty() {
            return page;
        }
    }

    if data.apps.is_empty() {
        return page.with(Empty::new(
            "No apps yet",
            Text::new()
                .and("Choose New app to name your app, or run ")
                .mono("havn apps:create <name>")
                .and(" in your terminal. You can deploy code or an image next. The marketplace has programs that are ready to install."),
        ));
    }

    page.with(
        Card::new("All apps")
            .with(
                Field::new("Search", state.search.clone(), |typed| {
                    Msg::Search(typed).into()
                })
                .kind(FieldKind::Search)
                .placeholder("Search apps by name"),
            )
            .with(
                Table::new(["App", "State", "Live release", "Replicas", "Last deploy"])
                    .rows(rows)
                    .empty(Empty::new(
                        "No app matches",
                        if needle.is_empty() {
                            text("There are no apps.")
                        } else {
                            text("No app has that in its name.")
                        },
                    )),
            ),
    )
    .with(Card::new("Command line").with(facts([
        ("Create", Text::new().mono("havn apps:create <name>")),
        (
            "Deploy",
            Text::new().mono("havn deploy <name> --image <image>"),
        ),
        ("List", Text::new().mono("havn apps:list")),
    ])))
}

fn row(app: &App, v: &View) -> Row {
    let data = v.data;
    let state = data.app_state(app);
    let wanted: u32 = if state == AppState::Stopped {
        0
    } else {
        app.processes.iter().map(|process| process.replicas).sum()
    };
    let running = data
        .cluster
        .of_app(&app.name)
        .filter(|c| c.state == ContainerState::Running)
        .count();
    let replicas = match (app.live, running as u32 == wanted) {
        (None, _) => Text::new().muted("none"),
        (Some(_), true) => text(format!("{running}")),
        (Some(_), false) => Text::new().toned(Tone::Warn, format!("{running} of {wanted}")),
    };
    let last = data
        .deploys
        .iter()
        .filter(|deploy| deploy.app == app.name)
        .max_by_key(|deploy| deploy.id);
    let name = match &app.preview_of {
        Some(of) => Text::new()
            .link(app.name.clone(), Route::app(&app.name))
            .muted(format!("  preview of {of}")),
        None => Text::new().link(app.name.clone(), Route::app(&app.name)),
    };

    Row::new(app.name.clone())
        .cell(name)
        .cell(state_chip(state))
        .cell(match app.live {
            Some(version) => text(format!("v{version}")),
            None => Text::new().muted("none"),
        })
        .cell(replicas)
        .cell(match last {
            Some(deploy) => Text::new().link(
                v.ago(deploy.started),
                Route::Deploy(app.name.clone(), deploy.id),
            ),
            None => Text::new().muted("never"),
        })
}

fn create_form(draft: &Draft, v: &View) -> Block {
    let sending = v.sending(|command| matches!(command, Command::Apps(Cmd::Create { .. })));
    // Nothing is called out before the person has typed or tried.
    let problem = if draft.name.is_empty() && !draft.tried {
        None
    } else {
        draft
            .refused
            .clone()
            .or_else(|| name_problem(&draft.name, &v.data.apps))
    };

    Card::new("New app")
        .with(Form {
            fields: vec![
                Field::new("Name", draft.name.clone(), |typed| Msg::Name(typed).into())
                    .placeholder("booking-api")
                    .help("Lower-case letters, digits and dashes, 30 at most. It becomes part of the app's address and cannot be changed later.")
                    .error(problem),
            ],
            submit: Button::send("Create app", Msg::Create).primary().busy_if(sending),
            cancel: Some(Button::new("Cancel", Msg::Cancel).quiet()),
            note: Some(
                Text::new()
                    .and("Creating an app starts nothing. It runs once you send it code or an image. Or take one that is ready ")
                    .link("from the marketplace", Route::Market(None))
                    .and("."),
            ),
        })
        .into()
}
