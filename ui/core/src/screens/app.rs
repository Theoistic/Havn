//! One app at a glance: its processes, its containers, its releases.

use havn_types::ByteSize;

use crate::data::apps::{App, AppState, Cmd, Process, ReleaseState};
use crate::data::cluster::{Container, ContainerState};
use crate::data::deploys::DeployState;
use crate::data::deploys::stop_first::MEANWHILE;
use crate::data::{Command, Outcome};
use crate::kit::{
    Block, Button, Card, Chip, Dialog, Empty, Meter, Notice, Page, Row, Stepper, Table, Text, Tone,
    facts, text,
};
use crate::route::{AppTab, Route};
use crate::screens::stop_first;
use crate::ui::{Cx, View};
use crate::{Pressure, format};

/// A question that is open on the page.
#[derive(Clone, Debug, PartialEq)]
pub enum Asking {
    Rollback(u32),
    Restart(String),
    Stop,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    /// The app the question is about, and the question. Tied to the app so
    /// it can never be answered on another app's page.
    pub release_limit: usize,
    pub asking: Option<(String, Asking)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    MoreReleases,
    Scale {
        app: String,
        process: String,
        replicas: u32,
    },
    Ask {
        app: String,
        what: Asking,
    },
    Yes,
    No,
    Start {
        app: String,
    },
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::MoreReleases => state.release_limit = state.release_limit.max(6) + 12,
        Msg::Scale {
            app,
            process,
            replicas,
        } => cx.send(Cmd::Scale {
            app,
            process,
            replicas,
        }),
        Msg::Ask { app, what } => state.asking = Some((app, what)),
        Msg::No => state.asking = None,
        Msg::Yes => {
            if let Some((app, what)) = state.asking.take() {
                cx.send(match what {
                    Asking::Rollback(to) => Cmd::Rollback { app, to },
                    Asking::Restart(process) => Cmd::Restart { app, process },
                    Asking::Stop => Cmd::Stop { app },
                });
            }
        }
        Msg::Start { app } => cx.send(Cmd::Start { app }),
    }
}

pub fn done(_state: &mut State, _command: &Command, _outcome: &Outcome, _cx: &mut Cx) {}

pub fn view(state: &State, name: &str, v: &View) -> Page {
    let data = v.data;
    let Some(app) = data.app(name) else {
        return super::missing("app", name, ("Apps", Route::Apps));
    };
    let app_state = data.app_state(app);
    let mut page = super::app_page(name, AppTab::Overview)
        .status(super::apps::state_chip(app_state))
        .summary(summary(app, v))
        .action(Button::go("Deploy", Route::App(name.to_owned(), AppTab::Deploy)).primary());

    if let Some(deploy) = data.active_deploy(name) {
        let what = match deploy.state {
            DeployState::Queued => match data.held_back(name) {
                Some(why) => format!("waits its turn: {}", why.trim_end_matches('.')),
                None => "is waiting for the deploy before it".to_owned(),
            },
            DeployState::WaitingForApproval => {
                "is waiting for a second admin to approve it".to_owned()
            }
            _ => match deploy.current() {
                Some(step) => format!("is running: {}", step.kind.label().to_lowercase()),
                None => "is starting".to_owned(),
            },
        };
        page = page.notice(
            Notice::new(
                Tone::Info,
                format!("Deploy {} of v{} {what}.", deploy.id, deploy.release),
            )
            .action(Button::go(
                "Watch it",
                Route::Deploy(name.to_owned(), deploy.id),
            )),
        );
    }
    if app_state == AppState::DeployFailed
        && let Some(deploy) = data
            .deploys
            .iter()
            .filter(|d| d.app == name)
            .max_by_key(|d| d.id)
    {
        let live = app
            .live
            .map_or("nothing".to_owned(), |version| format!("v{version}"));
        page = page.notice(
            Notice::new(
                Tone::Warn,
                Text::new()
                    .toned(
                        Tone::Warn,
                        format!("The last deploy failed {}. ", v.ago(deploy.started)),
                    )
                    .and(format!("Current release is {live}.")),
            )
            .action(Button::go(
                "See why",
                Route::Deploy(name.to_owned(), deploy.id),
            )),
        );
    }
    if app.maintenance {
        page = page.notice(Notice::new(
            Tone::Info,
            "Maintenance is on: every visitor gets the maintenance page. Switch it off under Scaling and health.",
        ));
    }
    for unplaced in data
        .cluster
        .unplaced
        .iter()
        .filter(|unplaced| unplaced.app == name)
    {
        let mut why = Text::new()
            .toned(
                Tone::Bad,
                format!(
                    "{} wants a replica that has nowhere to run. ",
                    unplaced.process
                ),
            )
            .and("Nothing that runs is touched. ");
        if unplaced.reasons.is_empty() {
            why = why.and("No server has reported to Havn yet. ");
        }
        for (node, reason) in &unplaced.reasons {
            why = why.mono(node.clone()).and(format!(": {reason}. "));
        }
        page = page.notice(
            Notice::new(
                Tone::Bad,
                why.and("Lower the replicas or the memory, free memory, or add a server."),
            )
            .action(Button::go(
                "Change limits",
                Route::App(name.to_owned(), AppTab::Runtime),
            )),
        );
    }

    if app.live.is_none() && data.active_deploy(name).is_none() {
        return page.with(
            Empty::new(
                "Nothing deployed yet",
                Text::new()
                    .and("Deploy an image with ")
                    .mono(format!("havn deploy {name} --image <image>"))
                    .and("."),
            )
            .action(
                Button::go(
                    "Set up deploying",
                    Route::App(name.to_owned(), AppTab::Deploy),
                )
                .primary(),
            ),
        );
    }

    page.with(Block::Columns {
        wide: vec![processes(app, v), containers(app, v)],
        side: super::market::about(name, v)
            .into_iter()
            .chain([
                releases(app, state.release_limit.max(6), v),
                running(app, v),
            ])
            .collect(),
    })
    .dialog(dialog(state, app, v))
}

fn summary(app: &App, v: &View) -> Text {
    match app.live_release() {
        Some(release) => text(format::sentence(format!(
            "v{} is live, deployed {} by {}",
            release.version,
            v.ago(release.at),
            release.by
        ))),
        None => text("Created, never deployed."),
    }
}

fn processes(app: &App, v: &View) -> Block {
    let rows = app.processes.iter().map(|process| {
        let containers: Vec<&Container> = v
            .data
            .cluster
            .of_process(&app.name, &process.name)
            .collect();
        let count = |state: ContainerState| containers.iter().filter(|c| c.state == state).count();
        let mut parts = vec![format!("{} running", count(ContainerState::Running))];
        for (state, words) in [
            (ContainerState::Starting, "starting"),
            (
                ContainerState::Stopping,
                "stopping, finishing their requests",
            ),
            (ContainerState::Unknown, "unknown"),
        ] {
            if count(state) > 0 {
                parts.push(format!("{} {words}", count(state)));
            }
        }
        let settled = count(ContainerState::Running) as u32 == process.replicas && parts.len() == 1;
        let now = if v.data.app_state(app) == AppState::Stopped {
            Text::new().muted("stopped")
        } else if settled {
            text(parts.join(", "))
        } else {
            Text::new().toned(Tone::Info, parts.join(", "))
        };

        Row::new(process.name.clone())
            .cell(Text::new().mono(process.name.clone()))
            .cell(super::command(&process.command))
            .cell(stepper(app, process, v))
            .cell(now)
            .cell(format!(
                "{} cores, {}",
                format::cores(process.cpu),
                format::bytes(process.memory)
            ))
            .cell(
                Button::new(
                    "Restart",
                    Msg::Ask {
                        app: app.name.clone(),
                        what: Asking::Restart(process.name.clone()),
                    },
                )
                .blocked_by(
                    v.data
                        .to_restart(app, &process.name)
                        .err()
                        .map(|refusal| refusal.message),
                ),
            )
    });

    Card::new("Processes")
        .aside(Text::new().muted("Changing replicas takes effect at once; no deploy is needed."))
        .with(Table::new(["Process", "Command", "Replicas", "Now", "Each replica", ""]).rows(rows))
        .into()
}

fn stepper(app: &App, process: &Process, v: &View) -> Stepper {
    let sending = v.sending(|command| {
        matches!(command, Command::Apps(Cmd::Scale { app: a, process: p, .. }) if *a == app.name && *p == process.name)
    });
    let deploying = v.data.active_deploy(&app.name).is_some();
    let to = |replicas: u32| Msg::Scale {
        app: app.name.clone(),
        process: process.name.clone(),
        replicas,
    };
    let bounds = "Change the bounds under Scaling and health.";
    let guard = |button: Button| {
        button
            .busy_if(sending)
            .unless(app.stopped, "The app is stopped. Start it first.")
            .unless(
                deploying,
                "A deploy is running. Replicas can change once it is done.",
            )
    };
    Stepper {
        value: process.replicas.to_string(),
        less: guard(Button::send(
            "Fewer",
            to(process.replicas.saturating_sub(1)),
        ))
        .unless(
            process.replicas <= process.min,
            format!("{} is the fewest allowed. {bounds}", process.min),
        ),
        more: guard(Button::send("More", to(process.replicas + 1))).unless(
            process.replicas >= process.max,
            format!("{} is the most allowed. {bounds}", process.max),
        ),
    }
}

fn containers(app: &App, v: &View) -> Block {
    let rows = v.data.cluster.of_app(&app.name).map(|c| {
        let known = c.state != ContainerState::Unknown;
        let tone = |ratio| {
            if known {
                Pressure::of(ratio).tone()
            } else {
                Tone::Quiet
            }
        };
        Row::new(c.id.clone())
            .cell(Text::new().link(c.id.clone(), Route::Container(c.id.clone())))
            .cell(Text::new().link(c.node.clone(), Route::Node(c.node.clone())))
            .cell(match c.state {
                ContainerState::Running => Chip::new(Tone::Good, "running"),
                ContainerState::Unknown => Chip::new(Tone::Warn, "unknown"),
                other => Chip::new(Tone::Info, other.label()),
            })
            .cell(format!("v{}", c.release))
            .cell(Meter {
                ratio: c.cpu_ratio().unwrap_or(0.0),
                label: format!(
                    "{} of {}",
                    format::cores(c.cpu.last().unwrap_or(0.0)),
                    format::cores(c.cpu_limit)
                ),
                tone: tone(c.cpu_ratio()),
            })
            .cell(Meter {
                ratio: c.memory_ratio().unwrap_or(0.0),
                label: format!(
                    "{} of {}",
                    format::bytes(ByteSize(c.memory.last().unwrap_or(0.0) as u64)),
                    format::bytes(c.memory_limit)
                ),
                tone: tone(c.memory_ratio()),
            })
            .cell(if c.restarts == 0 {
                text("0")
            } else {
                Text::new().toned(Tone::Warn, c.restarts.to_string())
            })
    });

    Card::new("Containers")
        .with(
            Table::new([
                "Container",
                "Server",
                "State",
                "Release",
                "CPU",
                "Memory",
                "Restarts",
            ])
            .numbers(&[6])
            .rows(rows)
            .empty(Empty::new(
                "No containers",
                if app.stopped {
                    text("The app is stopped.")
                } else {
                    text("None are running right now.")
                },
            )),
        )
        .into()
}

fn releases(app: &App, shown: usize, v: &View) -> Block {
    let rows = app.releases.iter().take(shown).map(|release| {
        let chip = match release.state {
            ReleaseState::Live => Chip::new(Tone::Good, "live"),
            ReleaseState::Pending => Chip::new(Tone::Info, "deploying"),
            ReleaseState::Superseded => Chip::new(Tone::Quiet, "earlier"),
            ReleaseState::Failed => Chip::new(Tone::Warn, "never went live"),
        };
        let action = match release.state {
            ReleaseState::Superseded => vec![
                Button::new(
                    "Roll back",
                    Msg::Ask {
                        app: app.name.clone(),
                        what: Asking::Rollback(release.version),
                    },
                )
                .blocked_by(
                    app.check_rollback(release.version)
                        .err()
                        .map(|refusal| refusal.message),
                ),
            ],
            _ => Vec::new(),
        };
        Row::new(release.version.to_string())
            .cell(Text::new().strong(format!("v{}", release.version)))
            .cell(vec_lines(
                text(release.note.clone()),
                Text::new().muted(format!(
                    "{}, {}, {}",
                    release.source,
                    release.by,
                    v.at(release.at)
                )),
            ))
            .cell(chip)
            .cell(action)
    });

    let mut card =
        Card::new("Releases").with(Table::new(["Version", "What", "State", ""]).rows(rows));
    if app.releases.len() > shown {
        card = card.with(vec![Button::new(
            format!("Show older releases ({shown} of {})", app.releases.len()),
            Msg::MoreReleases,
        )]);
    }
    card.into()
}

fn vec_lines(first: Text, second: Text) -> crate::kit::Cell {
    crate::kit::Cell::Lines(vec![first, second])
}

fn running(app: &App, v: &View) -> Block {
    let sending = v.sending(|command| {
        matches!(command, Command::Apps(Cmd::Stop { app: a } | Cmd::Start { app: a }) if *a == app.name)
    });
    let button = if app.stopped {
        let refused = v.data.may_start(app).err();
        Button::send(
            "Start the app",
            Msg::Start {
                app: app.name.clone(),
            },
        )
        .primary()
        .busy_if(sending)
        .unless(
            refused.is_some(),
            refused.map(|refusal| refusal.message).unwrap_or_default(),
        )
    } else {
        Button::new(
            "Stop the app",
            Msg::Ask {
                app: app.name.clone(),
                what: Asking::Stop,
            },
        )
        .danger()
        .busy_if(sending)
        .unless(
            v.data.active_deploy(&app.name).is_some(),
            "A deploy is running or waiting. Cancel it first.",
        )
    };
    Card::new("Running")
        .with(facts([
            (
                "State",
                if app.stopped {
                    text("Stopped by a person. Its releases, variables and domains are kept.")
                } else {
                    text(
                        "Running. Stopping removes every container until the app is started again.",
                    )
                },
            ),
            ("Created", text(v.at(app.created))),
        ]))
        .with(vec![button])
        .into()
}

fn dialog(state: &State, app: &App, v: &View) -> Option<Dialog> {
    let (asked_app, what) = state.asking.as_ref()?;
    if *asked_app != app.name {
        return None;
    }
    let cancel = Button::new("Cancel", Msg::No);
    Some(match what {
        Asking::Rollback(to) => {
            let release = app.release(*to)?;
            let mut how = if stop_first::stops(app, v) {
                format!("Stops the current release, and then starts the new one. {MEANWHILE}")
            } else {
                "Starts a new release beside the current one and checks readiness before switching."
                    .to_owned()
            };
            let ahead = v.data.active_deploy(&app.name);
            // One that waits its turn itself gives way to this one.
            if let Some(ahead) = ahead.filter(|deploy| deploy.state != DeployState::Queued) {
                how.push_str(&format!(" It begins once deploy {} has ended, and takes the place of a deploy that waits its turn.", ahead.id));
            }
            Dialog {
                title: format!("Roll back {} to v{to}?", app.name),
                body: vec![
                    facts([
                        ("Goes back", text(format!("The code and the variables of v{to}: {}.", release.note))),
                        (
                            "Does not go back",
                            Text::new().toned(Tone::Warn, "The database. ").and("Migrations that ran since are not undone; check that the older code can live with them."),
                        ),
                        ("How", text(how)),
                    ]),
                ],
                confirm: Button::send(format!("Roll back to v{to}"), Msg::Yes).danger(),
                cancel,
            }
        }
        Asking::Restart(process) => {
            let replicas = v.data.to_restart(app, process).map_or(0, |ids| ids.len());
            Dialog {
                title: format!("Restart {} / {process}?", app.name),
                body: vec![
                    text(if replicas > 1 {
                        format!("Its {replicas} replicas restart one at a time, so the others keep answering.")
                    } else {
                        "It has one replica, so it does not answer for a few seconds while it restarts.".to_owned()
                    })
                    .into(),
                ],
                confirm: Button::send("Restart", Msg::Yes).danger(),
                cancel,
            }
        }
        Asking::Stop => Dialog {
            title: format!("Stop {}?", app.name),
            body: vec![facts([
                (
                    "Stops",
                    text(
                        "Every container of the app. Visitors get an error until it is started again.",
                    ),
                ),
                (
                    "Kept",
                    text("Releases, variables, domains, certificates and data."),
                ),
            ])],
            confirm: Button::send("Stop the app", Msg::Yes).danger(),
            cancel,
        },
    })
}
