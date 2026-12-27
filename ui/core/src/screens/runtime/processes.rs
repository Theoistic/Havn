//! Which processes an app has, and what each runs.

use super::{Asking, Msg, State, cancel};
use crate::data::Command;
use crate::data::apps::{App, Process, ProcessChange, command_text, process_name_problem};
use crate::data::config::{AppConfig, Cmd};
use crate::data::deploys::stop_first::takes_over;
use crate::kit::{
    Block, Button, Card, Dialog, Field, Form, Notice, Row, Table, Text, Tone, facts, text,
};
use crate::screens::IN_A_SHELL;
use crate::ui::{Cx, View};

/// A process being added, or the command of one being changed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommandDraft {
    pub app: String,
    /// Whether it is a new process, whose name is typed too.
    pub new: bool,
    pub process: String,
    pub command: String,
    pub refused: Option<String>,
}

impl CommandDraft {
    /// Why it cannot be sent, if anything.
    fn problem(&self, app: &App) -> Option<String> {
        let (process, command) = (self.process.trim(), self.command.trim());
        if process.is_empty() {
            return Some("Give it a name first.".to_owned());
        }
        let changed = if self.new {
            app.with_process(process, command)
        } else {
            app.with_command(process, command)
        };
        if let Err(refusal) = changed {
            return Some(refusal.message);
        }
        let now = app.process(process);
        now.is_some_and(|now| now.command == command)
            .then(|| "Nothing is changed yet.".to_owned())
    }
}

pub(super) fn send(state: &State, cx: &mut Cx) {
    if let Some(draft) = &state.command
        && let Some(app) = cx.data.app(&draft.app)
        && draft.problem(app).is_none()
    {
        let (app, process) = (draft.app.clone(), draft.process.trim().to_owned());
        let command = draft.command.trim().to_owned();
        cx.send(if draft.new {
            Cmd::AddProcess {
                app,
                process,
                command,
            }
        } else {
            Cmd::SetCommand {
                app,
                process,
                command,
            }
        });
    }
}

/// What holds up any change of `app`'s processes now.
fn held_up(app: &App, v: &View) -> Option<String> {
    if v.data.active_deploy(&app.name).is_some() {
        return Some(ProcessChange::Added(String::new()).while_deploying(&app.name));
    }
    let (window, until) = crate::screens::freeze(v).filter(|_| app.runs())?;
    Some(format!("Deploys are frozen until {until}: {window}."))
}

pub(super) fn processes(state: &State, app: &App, config: &AppConfig, v: &View) -> Block {
    let name = app.name.as_str();
    let draft = state.command.as_ref().filter(|draft| draft.app == name);
    let removing = v.sending(
        |command| matches!(command, Command::Config(Cmd::RemoveProcess { app: a, .. }) if a == name),
    );
    let rows = app.processes.iter().map(|process| {
        let stays = app.without_process(&process.name, &config.volumes).err();
        Row::new(process.name.clone())
            .cell(Text::new().mono(process.name.clone()))
            .cell(if process.web {
                "Web requests"
            } else {
                "Background work"
            })
            .cell(crate::screens::command(&process.command))
            .cell(vec![
                Button::new(
                    "Change command",
                    Msg::EditCommand {
                        app: name.to_owned(),
                        process: process.name.clone(),
                    },
                )
                .unless(
                    draft.is_some_and(|draft| !draft.new && draft.process == process.name),
                    "The form is open below.",
                ),
                Button::new(
                    "Remove",
                    Msg::Ask {
                        app: name.to_owned(),
                        what: Asking::RemoveProcess(process.name.clone()),
                    },
                )
                .busy_if(removing)
                .blocked_by(held_up(app, v))
                .blocked_by(stays.map(|refusal| refusal.message)),
            ])
    });
    let mut card = Card::new("Processes")
        .aside(Text::new().muted("Each runs in containers of its own, from the same image"))
        .action(
            Button::new(
                "Add a process",
                Msg::AddProcess {
                    app: name.to_owned(),
                },
            )
            .unless(
                draft.is_some_and(|draft| draft.new),
                "The form is open below.",
            ),
        )
        .with(Table::new(["Process", "Does", "Runs", ""]).rows(rows));
    if let Some(draft) = draft {
        card = card.with(form(draft, app, v));
    }
    card.into()
}

fn form(draft: &CommandDraft, app: &App, v: &View) -> Block {
    let sending = v.sending(|command| {
        matches!(command, Command::Config(Cmd::AddProcess { app: a, .. } | Cmd::SetCommand { app: a, .. }) if *a == app.name)
    });
    let typed = draft.process.trim();
    let mut fields = Vec::new();
    if draft.new {
        fields.push(
            Field::new("Name", draft.process.clone(), |typed| {
                Msg::ProcessName(typed).into()
            })
            .placeholder("worker")
            .error(process_name_problem(typed).filter(|_| !typed.is_empty())),
        );
    }
    fields.push(
        Field::new("Runs", draft.command.clone(), |typed| {
            Msg::ProcessCommand(typed).into()
        })
        .placeholder("bin/worker")
        .help(format!(
            "{}{IN_A_SHELL} Start the last program of a longer line with exec, so that it hears when it has to stop.",
            if draft.new {
                ""
            } else {
                "Leave it empty for the image's own command and entrypoint. "
            }
        )),
    );
    let mut card = Card::new(if draft.new {
        "Add a process".to_owned()
    } else {
        format!("Change what {} runs", draft.process)
    });
    if let Some(refused) = &draft.refused {
        card = card.with(Notice::new(Tone::Bad, refused.clone()));
    }
    card.with(Form {
        fields,
        submit: Button::send(if draft.new { "Add" } else { "Save" }, Msg::SendCommand)
            .primary()
            .busy_if(sending)
            .blocked_by(draft.problem(app))
            .blocked_by(held_up(app, v)),
        cancel: Some(Button::new("Cancel", Msg::CancelCommand).quiet()),
        note: Some(text(match (app.runs(), draft.new) {
            (false, _) => "The app is not running, so this applies when it next starts.",
            (true, true) => {
                "It starts with a release of its own. A process beside web gets no web requests and no port, and counts as healthy when it stays up."
            }
            (true, false) => {
                takes_over(v.data.config.stops_first(&app.name))
            }
        })),
    })
    .into()
}

pub(super) fn question(process: &str, app: &App) -> Option<Dialog> {
    let found: &Process = app.process(process)?;
    let mut lines = vec![(
        "Stops",
        text(if app.runs() {
            format!(
                "Every replica of {process}, once a release without it is live. The other processes get new containers with that release."
            )
        } else {
            format!("Nothing: {} is not running.", app.name)
        }),
    )];
    lines.push((
        "To have it back",
        Text::new()
            .and("Add it again. It runs ")
            .mono(command_text(&found.command))
            .and(" now, and starts out with common limits then."),
    ));
    Some(Dialog {
        title: format!("Remove {process} from {}?", app.name),
        body: vec![facts(lines)],
        confirm: Button::send("Remove the process", Msg::Yes).danger(),
        cancel: cancel(),
    })
}
