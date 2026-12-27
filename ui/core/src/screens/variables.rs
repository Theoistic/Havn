//! An app's variables and secrets.
//!
//! A change is saved as pending, by anyone, and pending changes go live
//! together as a release. Nothing here takes effect by typing.

use crate::data::apps::App;
use crate::data::config::{
    AppConfig, Change, Cmd, EnvLine, REVEALED_FOR_SECS, Staged, Variable, looks_secret, parse_env,
    variable_name_problem,
};
use crate::data::deploys::stop_first::MEANWHILE;
use crate::data::{Command, Outcome, Why};
use crate::kit::{
    Block, Button, Card, Cell, Dialog, Empty, Field, FieldKind, Form, Notice, Page, Row, Table,
    Text, Tone, facts, text,
};
use crate::route::{AppTab, Route};
use crate::ui::{Cx, View};

/// The form for a new variable, or for changing one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    pub app: String,
    /// The variable being changed; `None` for a new one.
    pub original: Option<String>,
    pub name: String,
    pub value: String,
    pub secret: bool,
    /// What the server said when it refused to save this.
    pub refused: Option<String>,
}

impl Draft {
    /// What saving it asks for.
    fn change(&self) -> Change {
        Change::Set {
            name: self.name.clone(),
            value: self.value.clone(),
            secret: self.secret,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub draft: Option<Draft>,
    /// The app and the `.env` text pasted for it, while importing.
    pub importing: Option<(String, String)>,
    /// The app whose release is being asked about.
    pub asking: Option<String>,
    /// The app and the count of its pending changes this person last
    /// acted on. A release names it, so it is refused if someone else
    /// changed the pending list since.
    pub seen: Option<(String, u32)>,
    /// The app whose release was refused because of that.
    pub conflict: Option<String>,
    pub show_theirs: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Add { app: String },
    Edit { app: String, name: String },
    Name(String),
    Value(String),
    Secret(String),
    Save,
    CancelDraft,
    Remove { app: String, name: String },
    TakeBack { app: String, name: String },
    Reveal { app: String, name: String },
    Import { app: String },
    ImportText(String),
    SaveImport,
    CancelImport,
    AskRelease { app: String },
    Yes,
    No,
    ReleaseBoth { app: String },
    ShowTheirs,
    DropMine { app: String },
}

/// The most `.env` text read in one go.
const IMPORT_LIMIT: usize = 64 * 1024;

/// Whether saving `change` would leave everything as it is.
fn changes_nothing(change: &Change, config: &AppConfig) -> bool {
    config.staged(change.name()).is_none() && config.is_pointless(change)
}

/// Why `draft` cannot be saved as it stands: what is wrong with the name
/// (shown at the field), and anything else (shown at the button).
fn draft_problems(draft: &Draft, config: &AppConfig) -> (Option<String>, Option<String>) {
    let live = config.variable(&draft.name);
    let name = if draft.original.is_some() {
        None
    } else if draft.name.is_empty() {
        // Not called out before anything is typed; the button says it.
        None
    } else if let Some(problem) = variable_name_problem(&draft.name) {
        Some(problem)
    } else if let Some(reason) = live.and_then(|variable| variable.managed.as_ref()) {
        Some(format!("{} cannot be set here. {reason}", draft.name))
    } else if live.is_some()
        && !matches!(
            config.staged(&draft.name).map(|s| &s.change),
            Some(Change::Remove { .. })
        )
    {
        Some(format!(
            "{} already exists. Change it with Edit in the table.",
            draft.name
        ))
    } else {
        None
    };
    let other = if draft.original.is_none() && draft.name.is_empty() {
        Some("Give it a name first.".to_owned())
    } else if name.is_some() {
        Some("Fix the name first.".to_owned())
    } else if draft.secret && draft.value.is_empty() {
        Some(if draft.original.is_some() {
            "Type the new value. To take the secret away, remove it instead.".to_owned()
        } else {
            "A secret needs a value.".to_owned()
        })
    } else if draft.original.is_some() && changes_nothing(&draft.change(), config) {
        Some(match config.coming(&draft.name) {
            Some(_) => "That is the value that is being released.".to_owned(),
            None => "That is the value it has now.".to_owned(),
        })
    } else {
        None
    };
    (name, other)
}

/// What a pasted line would do, or why it is left out.
enum Imported {
    Take {
        change: Change,
        note: String,
    },
    Skip {
        line: usize,
        shown: String,
        why: String,
    },
}

fn read_import(text: &str, config: &AppConfig) -> Vec<Imported> {
    parse_env(text)
        .into_iter()
        .map(|line| match line {
            EnvLine::Problem { line, text, why } => Imported::Skip {
                line,
                shown: text,
                why,
            },
            EnvLine::Set { line, name, value } => {
                let live = config.variable(&name);
                let secret = config.is_kept_secret(&name);
                let skip = |why: String| Imported::Skip {
                    line,
                    shown: name.clone(),
                    why,
                };
                let change = Change::Set {
                    name: name.clone(),
                    value,
                    secret,
                };
                if live.is_some_and(|live| live.managed.is_some()) {
                    skip(format!("{name} is set by Havn itself."))
                } else if matches!(&change, Change::Set { secret: true, value, .. } if value.is_empty())
                {
                    skip("A secret needs a value.".to_owned())
                } else if changes_nothing(&change, config) {
                    skip("It already has this value.".to_owned())
                } else {
                    let note = match (live.is_some(), secret) {
                        (true, true) => "replaces the secret",
                        (true, false) => "replaces the value",
                        (false, true) if looks_secret(&name) => {
                            "new, kept secret: the name looks like one"
                        }
                        (false, true) => "new, kept secret like the pending one",
                        (false, false) => "new",
                    };
                    Imported::Take {
                        change,
                        note: note.to_owned(),
                    }
                }
            }
        })
        .collect()
}

fn current_rev(cx: &Cx, app: &str) -> u32 {
    cx.data.config.of(app).map_or(0, |config| config.staged_rev)
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::Add { app } => {
            state.importing = None;
            state.draft = Some(Draft {
                app,
                ..Draft::default()
            });
        }
        Msg::Edit { app, name } => {
            let config = cx.data.config.get(&app);
            let Some(live) = config.variable(&name) else {
                return;
            };
            // Carry on from a pending value if there is one, or from the one
            // that is being released.
            let staged = config.staged(&name).map(|staged| &staged.change);
            let value = match staged.or(config.coming(&name)) {
                Some(Change::Set { secret: true, .. }) => String::new(),
                Some(Change::Set { value, .. }) => value.clone(),
                _ => live.value.clone(),
            };
            let secret = config.is_kept_secret(&name);
            state.importing = None;
            state.draft = Some(Draft {
                app,
                original: Some(name.clone()),
                name,
                value,
                secret,
                refused: None,
            });
        }
        Msg::Name(name) => {
            if let Some(draft) = &mut state.draft
                && draft.original.is_none()
            {
                draft.name = name.trim().to_owned();
                draft.refused = None;
            }
        }
        Msg::Value(value) => {
            if let Some(draft) = &mut state.draft {
                draft.value = value;
                draft.refused = None;
            }
        }
        Msg::Secret(on) => {
            if let Some(draft) = &mut state.draft {
                draft.secret = on == "true";
                draft.refused = None;
            }
        }
        Msg::Save => {
            if let Some(draft) = &state.draft {
                let config = cx.data.config.get(&draft.app);
                if draft_problems(draft, &config) == (None, None) {
                    cx.send(Cmd::Stage {
                        app: draft.app.clone(),
                        changes: vec![draft.change()],
                    });
                }
            }
        }
        Msg::CancelDraft => state.draft = None,
        Msg::Remove { app, name } => cx.send(Cmd::Stage {
            app,
            changes: vec![Change::Remove { name }],
        }),
        Msg::TakeBack { app, name } => cx.send(Cmd::Unstage { app, name }),
        Msg::Reveal { app, name } => cx.send(Cmd::Reveal { app, name }),
        Msg::Import { app } => {
            state.draft = None;
            state.importing = Some((app, String::new()));
        }
        Msg::ImportText(typed) => {
            if let Some((_, text)) = &mut state.importing {
                *text = typed;
            }
        }
        Msg::SaveImport => {
            if let Some((app, text)) = &state.importing
                && text.len() <= IMPORT_LIMIT
            {
                let config = cx.data.config.get(app);
                let changes: Vec<Change> = read_import(text, &config)
                    .into_iter()
                    .filter_map(|line| match line {
                        Imported::Take { change, .. } => Some(change),
                        Imported::Skip { .. } => None,
                    })
                    .collect();
                if !changes.is_empty() {
                    cx.send(Cmd::Stage {
                        app: app.clone(),
                        changes,
                    });
                }
            }
        }
        Msg::CancelImport => state.importing = None,
        Msg::AskRelease { app } => {
            // The question lists what is pending now; the answer is for
            // exactly that list and is refused if it changes meanwhile.
            state.seen = Some((app.clone(), current_rev(cx, &app)));
            state.asking = Some(app);
        }
        Msg::No => state.asking = None,
        Msg::Yes => {
            if let Some(app) = state.asking.take() {
                let seen = match &state.seen {
                    Some((known, rev)) if *known == app => *rev,
                    _ => current_rev(cx, &app),
                };
                cx.send(Cmd::Release { app, seen });
            }
        }
        Msg::ReleaseBoth { app } => {
            // Having looked at the other person's change, the release is
            // asked again, this time for the list as it is now.
            state.seen = Some((app.clone(), current_rev(cx, &app)));
            state.conflict = None;
            state.asking = Some(app);
        }
        Msg::ShowTheirs => state.show_theirs = !state.show_theirs,
        Msg::DropMine { app } => cx.send(Cmd::DropMine { app }),
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, cx: &mut Cx) {
    let Command::Config(command) = command else {
        return;
    };
    match command {
        Cmd::Stage { app, changes } => match outcome {
            Ok(_) => {
                state.seen = Some((app.clone(), current_rev(cx, app)));
                state.asking = None;
                let saves = |name: &str| {
                    changes
                        .iter()
                        .any(|change| matches!(change, Change::Set { name: n, .. } if n == name))
                };
                if state
                    .draft
                    .as_ref()
                    .is_some_and(|draft| draft.app == *app && saves(&draft.name))
                {
                    state.draft = None;
                } else if changes
                    .iter()
                    .any(|change| matches!(change, Change::Set { .. }))
                    && state
                        .importing
                        .as_ref()
                        .is_some_and(|(known, _)| known == app)
                {
                    state.importing = None;
                }
            }
            Err(refusal) => {
                if let Some(draft) = &mut state.draft {
                    draft.refused = Some(refusal.message.clone());
                }
            }
        },
        Cmd::Unstage { app, .. } | Cmd::DropMine { app } => {
            if outcome.is_ok() {
                state.seen = Some((app.clone(), current_rev(cx, app)));
                state.asking = None;
                if matches!(command, Cmd::DropMine { .. }) {
                    state.conflict = None;
                    state.show_theirs = false;
                }
            }
        }
        Cmd::Release { app, .. } => match outcome {
            Ok(_) => {
                state.conflict = None;
                state.seen = None;
                state.show_theirs = false;
            }
            Err(refusal) if refusal.why == Why::Conflict => state.conflict = Some(app.clone()),
            Err(_) => {}
        },
        _ => {}
    }
}

pub fn view(state: &State, name: &str, v: &View) -> Page {
    let data = v.data;
    let Some(app) = data.app(name) else {
        return super::missing("app", name, ("Apps", Route::Apps));
    };
    let config = data.config.get(name);
    let me = data.session.name.as_str();
    let runs = app.runs();

    let mut page = super::app_page(name, AppTab::Variables).summary(
        "What the app's processes see as environment variables. A change is saved as pending first; pending changes go live together, as a release.",
    );
    if let Some(releasing) = &config.releasing {
        let count = releasing.changes.len();
        page = page.notice(
            Notice::new(
                Tone::Info,
                format!(
                    "{} being released as v{}. Until that is done the table shows the values that are live.",
                    if count == 1 { "1 change is".to_owned() } else { format!("{count} changes are") },
                    releasing.release
                ),
            )
            .action(Button::go("Watch it", Route::Deploy(name.to_owned(), releasing.deploy))),
        );
    }
    if let Some(failed) = &config.failed {
        let mut notice = Notice::new(
            Tone::Warn,
            Text::new()
                .toned(Tone::Warn, "The last release of changes did not go live. ")
                .and(format!(
                    "{name} runs with the old values. What is still wanted of the changes is pending again. {}",
                    failed.reason
                )),
        );
        if data.deploy(name, failed.deploy).is_some() {
            notice = notice.action(Button::go(
                "See the deploy",
                Route::Deploy(name.to_owned(), failed.deploy),
            ));
        }
        page = page.notice(notice);
    }
    if !runs {
        page = page.notice(Notice::new(
            Tone::Info,
            format!(
                "{name} is not running. Changes you release are stored, and used when it {}.",
                if app.live.is_none() {
                    "is first deployed"
                } else {
                    "is started"
                }
            ),
        ));
    }

    let mut wide = Vec::new();
    if !config.staged.is_empty() {
        wide.push(pending(state, app, &config, me, v));
    }
    wide.push(table(state, app, &config, v));
    if let Some(draft) = state.draft.as_ref().filter(|draft| draft.app == name) {
        wide.push(draft_form(draft, &config, me, v));
    }
    if let Some((_, pasted)) = state.importing.as_ref().filter(|(known, _)| known == name) {
        wide.push(import_form(pasted, &config, v));
    }

    page.with(Block::Columns {
        wide,
        side: vec![
            Card::new("How variables work")
                .with(facts([
                    (
                        "Secrets",
                        Text::new().and(format!(
                            "Stored encrypted and hidden here. Showing one lasts {REVEALED_FOR_SECS} seconds and is written to the audit log."
                        )),
                    ),
                    (
                        "Releases",
                        text("Every release remembers its variables. Rolling back to a release brings its variables back."),
                    ),
                    (
                        "Set by Havn",
                        Text::new()
                            .mono("PORT")
                            .and(" for web, ")
                            .mono("HAVN_APP")
                            .and(", ")
                            .mono("HAVN_PROCESS")
                            .and(" and ")
                            .mono("HAVN_RELEASE")
                            .and(" in every container, ")
                            .mono("DATABASE_URL")
                            .and(" or ")
                            .mono("REDIS_URL")
                            .and(" with a linked database, and names that begin with ")
                            .mono("S3_")
                            .and(" and ")
                            .mono("AWS_")
                            .and(" with a linked bucket. They cannot be changed here."),
                    ),
                    (
                        "Two people",
                        text("Never overwrite each other in silence. The same holds when the CLI or an agent made the other change."),
                    ),

                ]))
                .into(),
        ],
    })
    .dialog(dialog(state, app, &config, me))
}

fn shown(value: &str) -> Text {
    if value.is_empty() {
        Text::new().muted("(empty)")
    } else {
        Text::new().mono(value)
    }
}

/// What a pending change does, in words.
fn describe(staged: &Staged, config: &AppConfig) -> Text {
    let live = config.variable(staged.change.name());
    match (&staged.change, live) {
        (Change::Remove { .. }, _) => Text::new().toned(Tone::Warn, "removed"),
        (Change::Set { secret: true, .. }, None) => text("new secret"),
        (Change::Set { secret: true, .. }, Some(live)) => text(if live.secret {
            "new secret value"
        } else {
            "new value, kept secret from now on"
        }),
        (Change::Set { value, .. }, None) => {
            Text::new()
                .and("new: ")
                .mono(if value.is_empty() { "(empty)" } else { value })
        }
        (Change::Set { value, .. }, Some(live)) if live.secret => Text::new()
            .and("no longer a secret: ")
            .mono(if value.is_empty() { "(empty)" } else { value }),
        (Change::Set { value, .. }, Some(live)) => Text::new()
            .mono(if live.value.is_empty() {
                "(empty)"
            } else {
                &live.value
            })
            .and(" becomes ")
            .mono(if value.is_empty() { "(empty)" } else { value }),
    }
}

fn pending(state: &State, app: &App, config: &AppConfig, me: &str, v: &View) -> Block {
    let name = app.name.as_str();
    let rows = config.staged.iter().map(|staged| {
        let who = if staged.by == me { "you".to_owned() } else { staged.by.clone() };
        let through = match staged.via {
            crate::data::audit::Via::WebUi => String::new(),
            other => format!(" through the {}", other.label()),
        };
        let variable = staged.change.name().to_owned();
        let taking = v.sending(|command| {
            matches!(command, Command::Config(Cmd::Unstage { app: a, name: n }) if a == name && *n == variable)
        });
        Row::new(variable.clone())
            .cell(Text::new().mono(variable.clone()))
            .cell(describe(staged, config))
            .cell(format!("{who}{through}, {}", crate::data::config::fine_ago(v.now(), staged.at)))
            .cell(
                Button::send(
                    "Take back",
                    Msg::TakeBack {
                        app: name.to_owned(),
                        name: variable,
                    },
                )
                .busy_if(taking),
            )
    });
    let count = config.staged.len();
    let mut card = Card::new("Pending changes")
        .aside(Text::new().muted("Saved, not live. Anyone can release them."))
        .with(
            Table::new(["Variable", "Change", "By", ""])
                .rows(rows)
                .empty(Empty::new(
                    "Nothing is pending",
                    text("Every change has been released or taken back."),
                )),
        );

    // Releasing to an app that runs is a deploy: it waits for the one under
    // way and for the end of a freeze.
    let deploying = v.data.active_deploy(name).is_some();
    let frozen = super::freeze(v)
        .filter(|_| app.runs())
        .map(|(window, until)| {
            format!("Deploys are frozen until {until}: {window}. The changes stay pending.")
        });
    let release = |label: String, msg: Msg| {
        Button::new(label, msg)
            .primary()
            .unless(
                deploying,
                format!("A deploy of {name} is running. The changes stay pending; release them once it is done."),
            )
            .blocked_by(frozen)
    };

    let theirs: Vec<&Staged> = config.theirs(me).collect();
    // Someone changed the pending list since this person last acted on it:
    // seen here before releasing, or told by the server on releasing.
    let moved =
        matches!(&state.seen, Some((known, rev)) if known == name && *rev != config.staged_rev);
    if state.conflict.as_deref() == Some(name) || moved {
        let mine = config.staged.len() - theirs.len();
        let first = theirs.first().map(|staged| {
            staged
                .by
                .split_whitespace()
                .next()
                .unwrap_or("their")
                .to_owned()
        });
        let mut notice = Notice::new(
            Tone::Warn,
            Text::new()
                .toned(
                    Tone::Warn,
                    match config.others_text(me, v.now()) {
                        Some(others) => format!("{others}. "),
                        None => "The pending list changed since you last looked at it. ".to_owned(),
                    },
                )
                .and(if mine > 0 && !theirs.is_empty() {
                    "Your changes are still pending, and nothing is released until you say which."
                } else {
                    "Look at the list above, then release."
                }),
        )
        .action(release(
            if mine > 0 && !theirs.is_empty() {
                "Release both"
            } else {
                "Release them"
            }
            .to_owned(),
            Msg::ReleaseBoth {
                app: name.to_owned(),
            },
        ));
        if let Some(first) = first {
            let all_one = theirs.iter().all(|staged| staged.by == theirs[0].by);
            let whose = if all_one {
                format!("{first}'s")
            } else {
                "the others'".to_owned()
            };
            let what = if theirs.len() == 1 {
                "change"
            } else {
                "changes"
            };
            notice = notice.action(Button::new(
                format!(
                    "{} {whose} {what}",
                    if state.show_theirs { "Hide" } else { "Show" }
                ),
                Msg::ShowTheirs,
            ));
        }
        let dropping = v.sending(
            |command| matches!(command, Command::Config(Cmd::DropMine { app: a }) if a == name),
        );
        notice = notice.action(
            Button::send(
                "Drop mine",
                Msg::DropMine {
                    app: name.to_owned(),
                },
            )
            .busy_if(dropping)
            .unless(mine == 0, "None of the pending changes are yours."),
        );
        card = card.with(notice);
        if state.show_theirs {
            card = card.with(facts(theirs.iter().map(|staged| {
                (
                    staged.change.name().to_owned(),
                    describe(staged, config).and(format!(", by {}", staged.by)),
                )
            })));
        }
    } else {
        card = card.with(vec![release(
            if count == 1 {
                "Release 1 change".to_owned()
            } else {
                format!("Release {count} changes")
            },
            Msg::AskRelease {
                app: name.to_owned(),
            },
        )]);
    }
    card.into()
}

fn table(state: &State, app: &App, config: &AppConfig, v: &View) -> Block {
    let name = app.name.as_str();
    let revealed = v
        .data
        .config
        .revealed
        .as_ref()
        .filter(|revealed| revealed.app == name);
    let rows = config.variables.iter().map(|variable| {
        let value = if !variable.secret {
            shown(&variable.value)
        } else if let Some(open) = revealed.filter(|revealed| revealed.name == variable.name) {
            Text::new().mono(open.value.clone()).muted(format!(
                "  hidden again at {}",
                v.clock().time_s(open.until)
            ))
        } else {
            Text::new().muted("hidden")
        };
        let mut lines = vec![value];
        if let Some(staged) = config.staged(&variable.name) {
            lines.push(
                Text::new()
                    .toned(Tone::Info, "pending: ")
                    .and(describe(staged, config).plain()),
            );
        }
        Row::new(variable.name.clone())
            .cell(Text::new().mono(variable.name.clone()))
            .cell(Cell::Lines(lines))
            .cell(if variable.managed.is_some() {
                Text::new().muted("set by Havn")
            } else {
                text(format!(
                    "{}, {}",
                    variable.changed_by,
                    v.ago(variable.changed_at)
                ))
            })
            .cell(row_buttons(
                variable,
                config,
                name,
                revealed.is_some_and(|open| open.name == variable.name),
                v,
            ))
    });

    let adding = state
        .draft
        .as_ref()
        .is_some_and(|draft| draft.app == name && draft.original.is_none());
    let importing = state
        .importing
        .as_ref()
        .is_some_and(|(known, _)| known == name);
    Card::new("Variables")
        .aside(Text::new().muted(format!("{} live", config.variables.len())))
        .action(
            Button::new(
                "Add a variable",
                Msg::Add {
                    app: name.to_owned(),
                },
            )
            .unless(adding, "The form is open below."),
        )
        .action(
            Button::new(
                "Import from .env",
                Msg::Import {
                    app: name.to_owned(),
                },
            )
            .unless(importing, "The form is open below."),
        )
        .with(
            Table::new(["Name", "Value", "Changed", ""])
                .rows(rows)
                .empty(Empty::new(
                    "No variables yet",
                    Text::new().and("Add one here or paste a .env file."),
                )),
        )
        .into()
}

fn row_buttons(
    variable: &Variable,
    config: &AppConfig,
    app: &str,
    is_shown: bool,
    v: &View,
) -> Vec<Button> {
    let name = variable.name.clone();
    let managed = variable.managed.clone();
    let leaving = matches!(
        config.staged(&name).map(|staged| &staged.change),
        Some(Change::Remove { .. })
    );
    let guard = |button: Button| button.blocked_by(managed.clone());
    let mut buttons = Vec::new();
    if variable.secret {
        let asking = v.sending(|command| {
            matches!(command, Command::Config(Cmd::Reveal { app: a, name: n }) if a == app && *n == name)
        });
        buttons.push(
            Button::send(
                "Show",
                Msg::Reveal {
                    app: app.to_owned(),
                    name: name.clone(),
                },
            )
            .busy_if(asking)
            .unless(is_shown, "It is shown now and hides itself again."),
        );
    }
    buttons.push(guard(Button::new(
        "Edit",
        Msg::Edit {
            app: app.to_owned(),
            name: name.clone(),
        },
    )));
    let removing = v.sending(|command| {
        matches!(command, Command::Config(Cmd::Stage { app: a, changes }) if a == app && changes.iter().any(|change| matches!(change, Change::Remove { name: n } if *n == name)))
    });
    buttons.push(
        guard(Button::send(
            "Remove",
            Msg::Remove {
                app: app.to_owned(),
                name,
            },
        ))
        .busy_if(removing)
        .unless(
            leaving,
            "Its removal is already pending. Take that back above to keep it.",
        ),
    );
    buttons
}

fn draft_form(draft: &Draft, config: &AppConfig, me: &str, v: &View) -> Block {
    let (name_problem, other) = draft_problems(draft, config);
    let sending = v.sending(
        |command| matches!(command, Command::Config(Cmd::Stage { app, .. }) if *app == draft.app),
    );
    let mut fields = Vec::new();
    if draft.original.is_none() {
        fields.push(
            Field::new("Name", draft.name.clone(), |typed| Msg::Name(typed).into())
                .placeholder("LOG_LEVEL")
                .help("Letters, digits and underscores, not starting with a digit.")
                .error(name_problem),
        );
    }
    let live_secret = config.variable(&draft.name).is_some_and(|live| live.secret);
    let spaced = draft.value != draft.value.trim();
    fields.push(
        Field::new("Value", draft.value.clone(), |typed| {
            Msg::Value(typed).into()
        })
        .kind(if draft.secret {
            FieldKind::Secret
        } else if draft.value.contains('\n') {
            // A line to type in would lose the breaks of an imported value.
            FieldKind::Area
        } else {
            FieldKind::Text
        })
        .help(if spaced {
            "The value starts or ends with a space. It is saved exactly as typed."
        } else if draft.original.is_some() && live_secret {
            "The current value is not shown. Type the new one."
        } else if draft.secret {
            "Shown as dots here and hidden once saved."
        } else {
            "An empty value is allowed: the variable then exists and is empty."
        })
        .error(draft.refused.clone()),
    );
    fields.push(
        Field::new(
            "Keep it secret",
            if draft.secret { "true" } else { "false" },
            |typed| Msg::Secret(typed).into(),
        )
        .kind(FieldKind::Check)
        .help("A secret is stored encrypted and hidden on this page. Where a build, the release command or a one-off command prints its value as it is, Havn shows [hidden] instead, unless it is shorter than 6 characters. What the app and its jobs print is not searched: do not log it."),
    );
    let submit = Button::send("Save as pending", Msg::Save)
        .primary()
        .busy_if(sending)
        .blocked_by(other);
    let mut card = Card::new(match &draft.original {
        Some(name) => format!("Change {name}"),
        None => "New variable".to_owned(),
    });
    // Nothing of anyone else's is replaced without it being said first.
    if let Some(theirs) = config.staged(&draft.name).filter(|staged| staged.by != me) {
        card = card.with(Notice::new(
            Tone::Warn,
            Text::new()
                .toned(
                    Tone::Warn,
                    format!("{} has a pending change to {}: ", theirs.by, draft.name),
                )
                .and(describe(theirs, config).plain())
                .and(". Saving yours takes its place."),
        ));
    }
    if draft.original.is_some() && config.variable(&draft.name).is_none() {
        card = card.with(Notice::new(
            Tone::Warn,
            format!(
                "{} was removed while this form was open. Saving adds it again.",
                draft.name
            ),
        ));
    }
    card.with(Form {
        fields,
        submit,
        cancel: Some(Button::new("Cancel", Msg::CancelDraft).quiet()),
        note: Some(text(
            "Saving changes nothing that runs. It goes live when the pending changes are released.",
        )),
    })
    .into()
}

fn import_form(pasted: &str, config: &AppConfig, v: &View) -> Block {
    let too_long = pasted.len() > IMPORT_LIMIT;
    let lines = if too_long {
        Vec::new()
    } else {
        read_import(pasted, config)
    };
    let takes = lines
        .iter()
        .filter(|line| matches!(line, Imported::Take { .. }))
        .count();
    let sending = v.sending(
        |command| matches!(command, Command::Config(Cmd::Stage { app, .. }) if *app == config.app),
    );

    let rows = lines.iter().enumerate().map(|(index, line)| match line {
        Imported::Take { change, note } => {
            let (name, value, secret) = match change {
                Change::Set {
                    name,
                    value,
                    secret,
                } => (name.as_str(), value.as_str(), *secret),
                Change::Remove { name } => (name.as_str(), "", false),
            };
            Row::new(format!("{index}-{name}"))
                .cell(Text::new().mono(name))
                .cell(if secret {
                    Text::new().muted("hidden")
                } else {
                    shown(value)
                })
                .cell(note.clone())
        }
        Imported::Skip { line, shown, why } => Row::new(format!("{index}-line-{line}"))
            .cell(Text::new().mono(shown.clone()))
            .cell(Text::new().muted(format!("line {line}")))
            .cell(Text::new().toned(Tone::Warn, "left out: ").and(why.clone()))
            .tone(Tone::Quiet),
    });

    Card::new("Import from .env")
        .with(Form {
            fields: vec![
                Field::new("Paste the text", pasted, |typed| Msg::ImportText(typed).into())
                    .kind(FieldKind::Area)
                    .placeholder("LOG_LEVEL=info\nQUEUE_CONCURRENCY=4")
                    .help("One NAME=value per line. Blank lines, comments that start with # and quotes around a value are left out. Between quotes a value may have several lines, and between double quotes \\n is a line break.")
                    .error(too_long.then(|| "That is more than 64 KiB. Paste it in pieces.".to_owned())),
            ],
            submit: Button::send(
                if takes == 1 { "Save 1 as pending".to_owned() } else { format!("Save {takes} as pending") },
                Msg::SaveImport,
            )
            .primary()
            .busy_if(sending)
            .unless(takes == 0, "Nothing to save yet: paste lines like NAME=value."),
            cancel: Some(Button::new("Cancel", Msg::CancelImport).quiet()),
            note: Some(text(
                "Lines with a problem are left out and the rest are saved together. A name that looks like a secret (KEY, TOKEN, PASSWORD and the like) is kept secret.",
            )),
        })
        .with(Table::new(["Name", "Value", "What happens"]).rows(rows).empty(Empty::new(
            "Nothing read yet",
            text("What the pasted lines would do shows here before anything is saved."),
        )))
        .into()
}

fn dialog(state: &State, app: &App, config: &AppConfig, me: &str) -> Option<Dialog> {
    let name = app.name.as_str();
    if state.asking.as_deref() != Some(name) || config.staged.is_empty() {
        return None;
    }
    // The question was about the list as it was then. If the list changed
    // since, the question is withdrawn and the page says what changed.
    if !matches!(&state.seen, Some((known, rev)) if known == name && *rev == config.staged_rev) {
        return None;
    }
    let count = config.staged.len();
    let what = if count == 1 {
        "1 change".to_owned()
    } else {
        format!("{count} changes")
    };
    let runs = app.runs();
    let next = app
        .releases
        .iter()
        .map(|release| release.version)
        .max()
        .unwrap_or(0)
        + 1;

    let mut body =
        vec![facts(config.staged.iter().map(|staged| {
            (staged.change.name().to_owned(), describe(staged, config))
        }))];
    let mut notes: Vec<(&str, Text)> = Vec::new();
    if runs {
        notes.push((
            "Makes",
            text(format!(
                "A new release, v{next}, from the image that is live now. Nothing is built and the release command does not run."
            )),
        ));
        notes.push((
            "How",
            if config.stop_first {
                text(format!("The old replicas stop, and then new ones start with the new values. {MEANWHILE} If it never is, the old release starts again and the changes are pending again."))
            } else {
                text("New replicas start with the new values beside the old ones, and visitors move over once they are healthy. If they never are, the old ones keep serving and the changes are pending again.")
            },
        ));
    } else {
        notes.push((
            "When",
            text(format!("{name} is not running: the values are stored and used when it next starts. No release is made.")),
        ));
    }
    let lost: Vec<&str> = config
        .staged
        .iter()
        .filter(|staged| {
            config
                .variable(staged.change.name())
                .is_some_and(|live| live.secret)
        })
        .map(|staged| staged.change.name())
        .collect();
    if !lost.is_empty() {
        notes.push((
            "Not shown again",
            Text::new()
                .toned(
                    Tone::Warn,
                    format!("The current value of {}. ", lost.join(", ")),
                )
                .and(match app.live {
                    Some(live) if runs => format!("Rolling back to v{live} brings it back."),
                    _ => "Note it down first if you may need it.".to_owned(),
                }),
        ));
    }
    let theirs: Vec<String> = config
        .theirs(me)
        .map(|staged| format!("{} by {}", staged.change.name(), staged.by))
        .collect();
    if !theirs.is_empty() {
        notes.push((
            "Not only yours",
            text(format!("This releases {} as well.", theirs.join(", "))),
        ));
    }
    body.push(facts(notes));

    Some(Dialog {
        title: format!("Release {what} to {name}?"),
        body,
        confirm: Button::send(format!("Release {what}"), Msg::Yes).primary(),
        cancel: Button::new("Cancel", Msg::No),
    })
}
