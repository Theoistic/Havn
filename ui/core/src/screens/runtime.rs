//! How an app runs: scaling bounds, health checks, storage, access, removal.

use crate::data::apps::{self, App};
use crate::data::config::{Access, AppConfig, Cmd};
use crate::data::databases::KEPT_AFTER_DELETE_DAYS;
use crate::data::{Command, Outcome};
use crate::kit::{
    Block, Button, Card, Dialog, Field, Notice, Page, Switch, Text, Tone, facts, text,
};
use crate::route::{AppTab, Route};
use crate::ui::{Cx, View};

mod access;
mod health;
mod processes;
mod scaling;
mod volumes;

pub use access::{AccessDraft, Kind};
pub use health::HealthDraft;
pub use processes::CommandDraft;
pub use scaling::ProcessDraft;
pub use volumes::{VolumeDraft, still_there};

/// A question that is open on the page.
#[derive(Clone, Debug, PartialEq)]
pub enum Asking {
    /// Save bounds or limits that change what runs right now.
    Process,
    Access,
    MaintenanceOn,
    RemoveProcess(String),
    DeleteVolume(String),
    DeleteApp,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub command: Option<CommandDraft>,
    pub process: Option<ProcessDraft>,
    pub health: Option<HealthDraft>,
    pub volume: Option<VolumeDraft>,
    pub access: Option<AccessDraft>,
    /// The app the question is about, and the question.
    pub asking: Option<(String, Asking)>,
    /// What is typed to confirm deleting the app.
    pub typed: String,
    /// The app this page asked to delete, until the answer is in.
    pub deleting: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    AddProcess {
        app: String,
    },
    EditCommand {
        app: String,
        process: String,
    },
    ProcessName(String),
    ProcessCommand(String),
    SendCommand,
    CancelCommand,
    EditProcess {
        app: String,
        process: String,
    },
    Min(String),
    Max(String),
    Cpu(String),
    Memory(String),
    SendProcess,
    CancelProcess,
    AdvisorApplies {
        app: String,
        process: String,
        on: bool,
    },
    EditHealth {
        app: String,
    },
    HealthPath(String),
    HealthInterval(String),
    HealthTimeout(String),
    HealthFailures(String),
    HealthGrace(String),
    SendHealth,
    CancelHealth,
    AddVolume {
        app: String,
    },
    VolumeProcess(String),
    VolumeMount(String),
    VolumeSize(String),
    SendVolume,
    CancelVolume,
    EditAccess {
        app: String,
    },
    AccessKind(Kind),
    Addresses(String),
    CancelAccess,
    Ask {
        app: String,
        what: Asking,
    },
    Typed(String),
    Yes,
    No,
    MaintenanceOff {
        app: String,
    },
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::AddProcess { app } => {
            state.command = Some(CommandDraft {
                app,
                new: true,
                ..CommandDraft::default()
            });
        }
        Msg::EditCommand { app, process } => {
            if let Some(found) = cx.data.app(&app).and_then(|found| found.process(&process)) {
                state.command = Some(CommandDraft {
                    command: found.command.clone(),
                    app,
                    process,
                    ..CommandDraft::default()
                });
            }
        }
        Msg::ProcessName(typed) => edit_command(state, |draft| draft.process = typed),
        Msg::ProcessCommand(typed) => edit_command(state, |draft| draft.command = typed),
        Msg::SendCommand => processes::send(state, cx),
        Msg::CancelCommand => state.command = None,

        Msg::EditProcess { app, process } => {
            let Some(found) = cx.data.app(&app).and_then(|found| found.process(&process)) else {
                return;
            };
            let was = scaling::process_fields(found);
            let [min, max, cpu, memory] = was.clone();
            state.process = Some(ProcessDraft {
                app,
                process,
                min,
                max,
                cpu,
                memory,
                refused: None,
                was,
            });
        }
        Msg::Min(typed) => edit_process(state, |draft| draft.min = typed),
        Msg::Max(typed) => edit_process(state, |draft| draft.max = typed),
        Msg::Cpu(typed) => edit_process(state, |draft| draft.cpu = typed),
        Msg::Memory(typed) => edit_process(state, |draft| draft.memory = typed),
        Msg::SendProcess => send_process(state, cx),
        Msg::CancelProcess => state.process = None,
        Msg::AdvisorApplies { app, process, on } => {
            cx.send(Cmd::SetAdvisorApplies { app, process, on })
        }

        Msg::EditHealth { app } => {
            let health = cx.data.config.get(&app).health;
            state.health = Some(HealthDraft {
                app,
                path: health.path.clone(),
                interval: health.interval.to_string(),
                timeout: health.timeout.to_string(),
                failures: health.failures.to_string(),
                grace: health.grace.to_string(),
                was: health,
            });
        }
        Msg::HealthPath(typed) => edit_health(state, |draft| draft.path = typed),
        Msg::HealthInterval(typed) => edit_health(state, |draft| draft.interval = typed),
        Msg::HealthTimeout(typed) => edit_health(state, |draft| draft.timeout = typed),
        Msg::HealthFailures(typed) => edit_health(state, |draft| draft.failures = typed),
        Msg::HealthGrace(typed) => edit_health(state, |draft| draft.grace = typed),
        Msg::SendHealth => {
            if let Some(draft) = &state.health
                && let Ok(health) = health::read_health(draft)
            {
                cx.send(Cmd::SetHealth {
                    app: draft.app.clone(),
                    health,
                });
            }
        }
        Msg::CancelHealth => state.health = None,

        Msg::AddVolume { app } => {
            state.volume = Some(VolumeDraft {
                app,
                size: "10".to_owned(),
                ..VolumeDraft::default()
            });
        }
        Msg::VolumeProcess(typed) => edit_volume(state, |draft| draft.process = typed),
        Msg::VolumeMount(typed) => edit_volume(state, |draft| draft.mount = typed),
        Msg::VolumeSize(typed) => edit_volume(state, |draft| draft.size = typed),
        Msg::SendVolume => {
            if let Some(draft) = &state.volume
                && let Some(app) = cx.data.app(&draft.app)
                && let Some(process) = volumes::volume_process(app, draft)
                && volumes::volume_problems(draft, &process, &cx.data.config.get(&draft.app))
                    .2
                    .is_none()
                && let Ok(size_gib) = draft.size.trim().parse()
            {
                cx.send(Cmd::AddVolume {
                    app: draft.app.clone(),
                    process,
                    mount: draft.mount.trim().to_owned(),
                    size_gib,
                });
            }
        }
        Msg::CancelVolume => state.volume = None,

        Msg::EditAccess { app } => {
            let (kind, addresses) = match cx.data.config.get(&app).access {
                Access::Public => (Kind::Public, String::new()),
                Access::SignIn => (Kind::SignIn, String::new()),
                Access::Addresses(list) => (Kind::Addresses, list.join("\n")),
            };
            state.access = Some(AccessDraft {
                app,
                kind,
                addresses,
            });
        }
        Msg::AccessKind(kind) => {
            if let Some(draft) = &mut state.access {
                draft.kind = kind;
            }
        }
        Msg::Addresses(typed) => {
            if let Some(draft) = &mut state.access {
                draft.addresses = typed;
            }
        }
        Msg::CancelAccess => state.access = None,

        Msg::Ask { app, what } => {
            state.typed.clear();
            state.asking = Some((app, what));
        }
        Msg::Typed(typed) => state.typed = typed,
        Msg::No => state.asking = None,
        Msg::Yes => {
            let Some((app, what)) = state.asking.take() else {
                return;
            };
            match what {
                Asking::Process => send_process(state, cx),
                Asking::Access => {
                    if let Some(draft) = state.access.as_ref().filter(|draft| draft.app == app)
                        && let Ok(access) = access::read_access(draft)
                    {
                        cx.send(Cmd::SetAccess { app, access });
                    }
                }
                Asking::MaintenanceOn => cx.send(apps::Cmd::Maintenance { app, on: true }),
                Asking::RemoveProcess(process) => cx.send(Cmd::RemoveProcess { app, process }),
                Asking::DeleteVolume(name) => cx.send(Cmd::RemoveVolume { app, name }),
                Asking::DeleteApp => {
                    if state.typed.trim() == app {
                        state.deleting = Some(app.clone());
                        cx.send(apps::Cmd::Delete { app });
                    } else {
                        // The name was not typed: the question stays open.
                        state.asking = Some((app, Asking::DeleteApp));
                    }
                }
            }
        }
        Msg::MaintenanceOff { app } => cx.send(apps::Cmd::Maintenance { app, on: false }),
    }
}

fn edit_command(state: &mut State, edit: impl FnOnce(&mut CommandDraft)) {
    if let Some(draft) = &mut state.command {
        edit(draft);
        draft.refused = None;
    }
}

fn edit_process(state: &mut State, edit: impl FnOnce(&mut ProcessDraft)) {
    if let Some(draft) = &mut state.process {
        edit(draft);
        draft.refused = None;
    }
}

fn edit_health(state: &mut State, edit: impl FnOnce(&mut HealthDraft)) {
    if let Some(draft) = &mut state.health {
        edit(draft);
    }
}

fn edit_volume(state: &mut State, edit: impl FnOnce(&mut VolumeDraft)) {
    if let Some(draft) = &mut state.volume {
        edit(draft);
        draft.refused = None;
    }
}

fn send_process(state: &mut State, cx: &mut Cx) {
    if let Some(draft) = &state.process
        && let Ok(limits) = scaling::read_process(draft, cx.data)
    {
        cx.send(Cmd::SetProcess {
            app: draft.app.clone(),
            process: draft.process.clone(),
            min: limits.min,
            max: limits.max,
            cpu_millis: limits.cpu_millis,
            memory_mib: limits.memory_mib,
        });
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, cx: &mut Cx) {
    match (command, outcome) {
        (Command::Config(Cmd::AddProcess { .. } | Cmd::SetCommand { .. }), Ok(_)) => {
            state.command = None;
        }
        (Command::Config(Cmd::AddProcess { .. } | Cmd::SetCommand { .. }), Err(refusal)) => {
            if let Some(draft) = &mut state.command {
                draft.refused = Some(refusal.message.clone());
            }
        }
        (Command::Config(Cmd::SetProcess { .. }), Ok(_)) => state.process = None,
        (Command::Config(Cmd::SetProcess { .. }), Err(refusal)) => {
            if let Some(draft) = &mut state.process {
                draft.refused = Some(refusal.message.clone());
            }
        }
        (Command::Config(Cmd::SetHealth { .. }), Ok(_)) => state.health = None,
        (Command::Config(Cmd::AddVolume { .. }), Ok(_)) => state.volume = None,
        (Command::Config(Cmd::AddVolume { .. }), Err(refusal)) => {
            if let Some(draft) = &mut state.volume {
                draft.refused = Some(refusal.message.clone());
            }
        }
        (Command::Config(Cmd::SetAccess { .. }), Ok(_)) => state.access = None,
        (Command::Apps(apps::Cmd::Delete { app }), _) if state.deleting.as_deref() == Some(app) => {
            state.deleting = None;
            if outcome.is_ok() {
                cx.go(Route::Apps);
            }
        }
        _ => {}
    }
}

pub fn view(state: &State, name: &str, v: &View) -> Page {
    let data = v.data;
    let Some(app) = data.app(name) else {
        return super::missing("app", name, ("Apps", Route::Apps));
    };
    let config = data.config.get(name);
    // A server cannot limit who reaches an app yet.
    let mut page = super::app_page(name, AppTab::Runtime).summary(if data.capabilities.server {
        "What runs, how many replicas and how large, how they are checked, what they keep on disk, maintenance, and deleting the app."
    } else {
        "What runs, how many replicas and how large, how they are checked, what they keep on disk, and who can reach them."
    });
    if let Some(of) = &app.preview_of {
        page = page.notice(Notice::new(
            Tone::Info,
            format!("This is a preview of {of}. It started with {of}'s settings as they were then; changes here do not go back to {of}."),
        ));
    }
    if app.stopped {
        page = page.notice(Notice::new(
            Tone::Info,
            format!("{name} is stopped. Settings saved here apply when it is started."),
        ));
    }
    if let Some((change, failed)) = &config.process_failed {
        let (happened, so) = change.taken_back();
        let mut notice = Notice::new(
            Tone::Warn,
            Text::new()
                .toned(Tone::Warn, format!("{happened} "))
                .and(format!("{so} {}", failed.reason)),
        );
        if data.deploy(name, failed.deploy).is_some() {
            notice = notice.action(Button::go(
                "See the deploy",
                Route::Deploy(name.to_owned(), failed.deploy),
            ));
        }
        page = page.notice(notice);
    }

    let mut side = vec![maintenance(app, v), danger(app, v)];
    if !v.data.capabilities.server {
        side.insert(0, access::access(state, app, &config));
    }
    page.with(Block::Columns {
        wide: vec![
            processes::processes(state, app, &config, v),
            scaling::scaling(state, app, &config, v),
            health::health(state, app, &config, v),
            volumes::volumes(state, app, &config, v),
        ],
        side,
    })
    .dialog(dialog(state, app, &config, v))
}

fn maintenance(app: &App, v: &View) -> Block {
    let name = app.name.as_str();
    let sending = v.sending(|command| matches!(command, Command::Apps(apps::Cmd::Maintenance { app: a, .. }) if a == name));
    let button = if app.maintenance {
        Button::send(
            "Maintenance page",
            Msg::MaintenanceOff {
                app: name.to_owned(),
            },
        )
    } else {
        Button::new(
            "Maintenance page",
            Msg::Ask {
                app: name.to_owned(),
                what: Asking::MaintenanceOn,
            },
        )
        .unless(
            app.live.is_none(),
            "Nothing is deployed, so there are no visitors to show it to.",
        )
    };
    Card::new("Maintenance")
        .with(Switch {
            on: app.maintenance,
            button: button.busy_if(sending).unless(v.data.capabilities.server && !v.data.capabilities.proxy, "Start Havn with --proxy to serve a maintenance page."),
            note: Some(Text::new().muted(if app.maintenance {
                "On. Every visitor gets the maintenance page with status 503. Switching it off lets them in again at once."
            } else {
                "Off. Switching it on shows every visitor a maintenance page instead of the app, until it is switched off."
            })),
        })
        .into()
}

fn danger(app: &App, v: &View) -> Block {
    let name = app.name.as_str();
    let refused = v.data.may_delete(name).err();
    let sending = v.sending(
        |command| matches!(command, Command::Apps(apps::Cmd::Delete { app: a }) if a == name),
    );
    Card::new("Delete this app")
        .tone(Tone::Bad)
        .with(text(
            "Removes the app with its containers, releases, variables, domains, jobs, logs and pushed code, and its volumes with all that is on those. Backups of its volumes stay for a while. Stopping it, on the overview, keeps all of that.",
        ))
        .with(vec![
            Button::new(
                format!("Delete {name}"),
                Msg::Ask {
                    app: name.to_owned(),
                    what: Asking::DeleteApp,
                },
            )
            .danger()
            .busy_if(sending)
            .blocked_by(refused.map(|refusal| refusal.message)),
        ])
        .into()
}

fn dialog(state: &State, app: &App, config: &AppConfig, v: &View) -> Option<Dialog> {
    let (asked, what) = state.asking.as_ref()?;
    if *asked != app.name {
        return None;
    }
    match what {
        Asking::Process => scaling::question(state, app, v),
        Asking::Access => access::question(state, app, config),
        Asking::MaintenanceOn => Some(maintenance_question(&app.name)),
        Asking::RemoveProcess(process) => processes::question(process, app),
        Asking::DeleteVolume(volume) => volumes::question(volume, config, v),
        Asking::DeleteApp => Some(delete_question(state, app, config, v)),
    }
}

fn cancel() -> Button {
    Button::new("Cancel", Msg::No)
}

fn maintenance_question(name: &str) -> Dialog {
    Dialog {
        title: format!("Put {name} in maintenance?"),
        body: vec![facts([
            (
                "At once",
                text(
                    "Every visitor gets the maintenance page, with status 503, instead of the app.",
                ),
            ),
            (
                "Keeps running",
                text(
                    "Its containers, scheduled jobs and one-off commands. Only web requests are held back.",
                ),
            ),
            (
                "Until",
                text("Someone switches it off here. It does not end by itself."),
            ),
        ])],
        confirm: Button::send("Switch maintenance on", Msg::Yes).danger(),
        cancel: cancel(),
    }
}

fn delete_question(state: &State, app: &App, config: &AppConfig, v: &View) -> Dialog {
    let name = app.name.as_str();
    let mut lines: Vec<(&str, Text)> = vec![
        (
            "Gone at once",
            Text::new()
                .toned(
                    Tone::Bad,
                    "Its containers, releases, variables, domains, certificates, jobs, logs and the code pushed to Havn",
                )
                .and(if config.volumes.is_empty() {
                    "."
                } else {
                    ", and its volumes with the data on them."
                }),
        ),
        (
            "Not deleted",
            text(if config.volumes.is_empty() {
                "Databases linked to it, and their backups. They lose this app and nothing else."
                    .to_owned()
            } else {
                format!(
                    "Databases linked to it, and their backups. They lose this app and nothing else. The backups of its volumes stay for {KEPT_AFTER_DELETE_DAYS} days, under Databases."
                )
            }),
        ),
    ];
    lines.extend(config.volumes.iter().filter_map(|volume| {
        let why = v.data.only_on_record(volume)?;
        let line = format!("The volume {}. {why}", volume.name);
        Some(("Off the record", text(line)))
    }));
    if let Some(of) = &app.preview_of {
        lines.push((
            "A preview",
            text(format!(
                "It is a copy of {of} made for a pull request. Deleting it does not touch {of}."
            )),
        ));
    }
    let previews: Vec<&str> = v
        .data
        .apps
        .iter()
        .filter(|other| other.preview_of.as_deref() == Some(name))
        .map(|other| other.name.as_str())
        .collect();
    if !previews.is_empty() {
        lines.push((
                    "Its previews",
                    text(if previews.len() == 1 {
                        format!(
                            "{} is a preview of it. It is not deleted with it, and keeps running until it is deleted itself.",
                            previews[0]
                        )
                    } else {
                        format!(
                            "{} are previews of it. They are not deleted with it, and keep running until deleted themselves.",
                            previews.join(", ")
                        )
                    }),
                ));
    }
    lines.push((
                "Cannot be undone",
                text("There is no bin to bring it back from. An agent that asks for this waits for a person to approve."),
            ));
    let typed = state.typed.trim() == name;
    Dialog {
        title: format!("Delete {name}?"),
        body: vec![
            facts(lines),
            Field::new(
                format!("Type {name} to confirm"),
                state.typed.clone(),
                |typed| Msg::Typed(typed).into(),
            )
            .placeholder(name)
            .into(),
        ],
        confirm: Button::send(format!("Delete {name} for good"), Msg::Yes)
            .danger()
            .unless(
                !typed,
                "Type the app's name exactly as it is written above.",
            ),
        cancel: cancel(),
    }
}
