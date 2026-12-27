//! One deploy as it runs: its steps, its log, its outcome.

mod scan;

use crate::clock;
use crate::data::apps::App;
use crate::data::deploys::stop_first::MEANWHILE;
use crate::data::deploys::{Cmd, Deploy, DeployState, REPLACED_BY, StepKind, StepProgress};
use crate::data::{Command, Outcome};
use crate::kit::{
    Block, Button, Card, Chip, Dialog, Empty, LogLine, Meter, Notice, Page, Step, StepState, Text,
    Tone, facts, text,
};
use crate::route::{AppTab, Route};
use crate::ui::{Cx, View};

/// A question that is open on the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asking {
    Cancel,
    Deny,
    /// Deploy the image that its scan stopped after all.
    Anyway,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    /// The deploy the question is about, and the question.
    pub asking: Option<(u32, Asking)>,
    /// The deploy "Run again" or "Deploy anyway" was pressed for. Its new run
    /// is opened when the answer comes, unless the person has gone elsewhere
    /// by then.
    pub again: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Ask { id: u32, what: Asking },
    Yes,
    No,
    Approve { id: u32 },
    Again { id: u32 },
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::Ask { id, what } => state.asking = Some((id, what)),
        Msg::No => state.asking = None,
        Msg::Yes => {
            if let Some((id, what)) = state.asking.take() {
                cx.send(match what {
                    Asking::Cancel => Cmd::Cancel { id },
                    Asking::Deny => Cmd::Deny { id },
                    Asking::Anyway => {
                        state.again = Some(id);
                        Cmd::Anyway { id }
                    }
                });
            }
        }
        Msg::Approve { id } => cx.send(Cmd::Approve { id }),
        Msg::Again { id } => {
            state.again = Some(id);
            cx.send(Cmd::Retry { id });
        }
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, cx: &mut Cx) {
    let Command::Deploys(Cmd::Retry { id } | Cmd::Anyway { id }) = command else {
        return;
    };
    if state.again.take() != Some(*id) || outcome.is_err() {
        return;
    }
    // The run that was just made is the newest of the same app.
    let app = cx
        .data
        .deploys
        .iter()
        .find(|deploy| deploy.id == *id)
        .map(|deploy| deploy.app.clone());
    let newest = app.and_then(|app| {
        cx.data
            .deploys
            .iter()
            .filter(|deploy| deploy.app == app)
            .max_by_key(|deploy| deploy.id)
    });
    if let Some(newest) = newest.filter(|newest| newest.id != *id) {
        cx.go(Route::Deploy(newest.app.clone(), newest.id));
    }
}

/// How a deploy stands, as a word and a colour.
pub fn state_chip(state: &DeployState) -> Chip {
    match state {
        DeployState::Queued => Chip::new(Tone::Info, "Waiting its turn"),
        DeployState::Running => Chip::new(Tone::Info, "Running"),
        DeployState::WaitingForApproval => Chip::new(Tone::Warn, "Waiting for approval"),
        DeployState::Succeeded => Chip::new(Tone::Good, "Succeeded"),
        DeployState::Failed { .. } => Chip::new(Tone::Bad, "Failed"),
        DeployState::Cancelled { by } if by == REPLACED_BY => Chip::new(Tone::Quiet, "Replaced"),
        DeployState::Cancelled { .. } => Chip::new(Tone::Quiet, "Cancelled"),
        DeployState::Denied { .. } => Chip::new(Tone::Quiet, "Denied"),
    }
}

/// How long a deploy took, or has taken so far.
pub fn took(deploy: &Deploy, v: &View) -> String {
    let end = deploy.ended.unwrap_or(v.now());
    clock::span(end.duration_since(deploy.started).as_secs())
}

pub fn view(state: &State, name: &str, id: u32, v: &View) -> Page {
    let data = v.data;
    let Some(app) = data.app(name) else {
        return super::missing("app", name, ("Apps", Route::Apps));
    };
    let Some(deploy) = data.deploy(name, id) else {
        return no_such_deploy(name, id, v);
    };

    let mut page = super::app_page(name, AppTab::Deploy)
        .crumb("Deploy", Route::App(name.to_owned(), AppTab::Deploy))
        .status(state_chip(&deploy.state))
        .summary(format!(
            "v{} from {}, started by {} at {}.",
            deploy.release,
            deploy.source,
            deploy.by,
            v.at(deploy.started)
        ));
    page.title = format!("Deploy {id} of {name}");
    page = page.notice(outcome(app, deploy, v));

    let active = deploy.state.is_active();
    if active {
        page = page.action(
            Button::new("Cancel the deploy", Msg::Ask { id, what: Asking::Cancel })
                .danger()
                .unless(
                    deploy.traffic >= 100,
                    "The switchover has finished. Wait for the deployment to complete before rolling back.",
                ),
        );
    }

    let mut wide = vec![steps(deploy, v)];
    wide.extend(scan::card(deploy, v));
    wide.push(log(deploy, v));
    page.with(Block::Columns {
        wide,
        side: vec![traffic(deploy, v), changes(deploy)],
    })
    .dialog(dialog(state, deploy, v))
}

fn no_such_deploy(app: &str, id: u32, v: &View) -> Page {
    let elsewhere = v.data.deploys.iter().find(|deploy| deploy.id == id);
    let mut empty = Empty::new(
        format!("{app} has no deploy {id}"),
        match elsewhere {
            Some(other) => Text::new()
                .and(format!("Deploy {id} belongs to "))
                .mono(other.app.clone())
                .and(". Deploys are numbered for the whole installation, not per app."),
            None => text(
                "Deploys are numbered for the whole installation. This number has not been used, or its app was deleted.",
            ),
        },
    );
    empty = empty.action(match elsewhere {
        Some(other) => Button::go(
            format!("Open deploy {id} of {}", other.app),
            Route::Deploy(other.app.clone(), id),
        ),
        None => Button::go(
            format!("See the deploys of {app}"),
            Route::App(app.to_owned(), AppTab::Deploy),
        ),
    });
    Page::new(format!("No deploy {id} of {app}"))
        .crumb("Apps", Route::Apps)
        .crumb(app, Route::app(app))
        .with(empty)
        .missing()
}

/// What still serves, said after a deploy that did not go through.
fn still_serves(deploy: &Deploy, migrated: bool) -> String {
    let Some(from) = deploy.from else {
        return "Nothing was live before, and nothing is now.".to_owned();
    };
    match (deploy.stopped_old(), migrated) {
        (false, false) => format!("The deployment left v{from} in place."),
        (true, false) => format!("v{from} was stopped for it, and starts again."),
        (stopped, true) => format!(
            "v{from} {}, against a database the release command may already have changed.",
            if stopped {
                "starts again"
            } else {
                "still serves"
            }
        ),
    }
}

/// The one thing to know about the deploy, said at the top.
fn outcome(app: &App, deploy: &Deploy, v: &View) -> Notice {
    let id = deploy.id;
    let me = v.data.session.name.as_str();
    let migrated = deploy.release_command_ran();
    let again = |words: &str| {
        Button::send(words, Msg::Again { id })
            .busy_if(v.sending(
                |c| matches!(c, Command::Deploys(Cmd::Retry { id: other }) if *other == id),
            ))
            .blocked_by(
                v.data
                    .may_run_again(deploy)
                    .err()
                    .map(|refusal| refusal.message),
            )
    };

    match &deploy.state {
        DeployState::Queued => {
            let ahead =
                v.data.deploys.iter().find(|other| {
                    other.app == deploy.app && other.id != id && other.state.is_active()
                });
            let waits_for = match v.data.held_back(&deploy.app) {
                Some(why) => format!("{why} This deploy starts by itself when that ends."),
                None => "An app has one deploy at a time. This one starts by itself when the one before it ends, whether that one succeeds or not.".to_owned(),
            };
            let mut notice = Notice::new(
                Tone::Info,
                Text::new()
                    .toned(Tone::Info, "Waiting its turn. ")
                    .and(waits_for)
                    .and(" If another deploy is started meanwhile, it takes this one's place."),
            );
            if let Some(ahead) = ahead {
                notice = notice.action(Button::go(
                    format!("Watch deploy {}", ahead.id),
                    Route::Deploy(ahead.app.clone(), ahead.id),
                ));
            }
            notice
        }
        DeployState::Running => {
            let step = deploy.current().map_or("starting".to_owned(), |step| {
                step.kind.label().to_lowercase()
            });
            Notice::new(
                Tone::Info,
                Text::new()
                    .toned(Tone::Info, format!("Running: {step}. "))
                    .and(if deploy.traffic >= 100 {
                        format!(
                            "v{} has reached the end of the traffic switch.",
                            deploy.release
                        )
                    } else {
                        serving(deploy)
                    }),
            )
        }
        DeployState::WaitingForApproval => {
            let own = deploy.by == me;
            let sending = v.sending(|c| matches!(c, Command::Deploys(Cmd::Approve { id: other } | Cmd::Deny { id: other }) if *other == id));
            Notice::new(
                Tone::Warn,
                Text::new()
                    .toned(Tone::Warn, "Waiting for a second admin. ")
                    .and(if was_built(deploy) { "The image is built. " } else { "" })
                    .and(scan::waiting(deploy, v))
                    .and(format!(
                        "Nothing has touched the database or the traffic yet, and {} meanwhile. ",
                        deploy.from.map_or("nothing is live".to_owned(), |from| format!("v{from} serves"))
                    ))
                    .and(match deploy.from {
                        Some(from) if deploy.stops_first() => {
                            format!("Then v{from} stops before the new release starts. {MEANWHILE} ")
                        }
                        _ => String::new(),
                    })
                    .and(if own { "You started it, so the yes has to come from someone else." } else { "Approving lets it carry on from here." }),
            )
            .action(
                Button::send("Approve", Msg::Approve { id })
                    .primary()
                    .busy_if(sending)
                    .unless(own, "You started this deploy, so someone else has to approve it."),
            )
            .action(Button::new("Deny", Msg::Ask { id, what: Asking::Deny }).unless(own, "You started this deploy. Cancel it instead."))
        }
        DeployState::Succeeded => {
            let text = if app.live == Some(deploy.release) {
                Text::new()
                    .toned(Tone::Good, format!("v{} is live. ", deploy.release))
                    .and(format!("It took {}.", took(deploy, v)))
            } else {
                Text::new()
                    .toned(Tone::Good, format!("v{} went live. ", deploy.release))
                    .and(match app.live {
                        Some(live) => format!("It has since been replaced by v{live}."),
                        None => "Nothing of it is live now.".to_owned(),
                    })
            };
            Notice::new(Tone::Good, text).action(Button::go(
                format!("Open {}", app.name),
                Route::app(&app.name),
            ))
        }
        DeployState::Failed { reason } => {
            let notice = Notice::new(
                Tone::Bad,
                Text::new()
                    .toned(Tone::Bad, "It failed. ")
                    .and(format!("{reason} "))
                    .and(still_serves(deploy, migrated)),
            )
            .action(again("Run again"));
            if v.data.stopped_by_scan(deploy).is_none() {
                return notice;
            }
            let what = Asking::Anyway;
            notice.action(
                Button::new("Deploy anyway", Msg::Ask { id, what }).busy_if(v.sending(
                    |c| matches!(c, Command::Deploys(Cmd::Anyway { id: other }) if *other == id),
                )),
            )
        }
        DeployState::Cancelled { by } if by == REPLACED_BY => {
            let newer = v
                .data
                .deploys
                .iter()
                .filter(|other| other.app == deploy.app && other.id > id)
                .min_by_key(|other| other.id);
            let mut notice = Notice::new(
                Tone::Plain,
                Text::new()
                    .strong("It never started. ")
                    .and("A newer deploy was started while this one waited its turn, and took its place. Nothing was built and nothing changed."),
            );
            if let Some(newer) = newer {
                notice = notice.action(Button::go(
                    format!("Open deploy {}", newer.id),
                    Route::Deploy(newer.app.clone(), newer.id),
                ));
            }
            notice
        }
        DeployState::Cancelled { by } => Notice::new(
            Tone::Plain,
            Text::new()
                .strong(format!("Cancelled by {by}. "))
                .and(still_serves(deploy, migrated))
                .and(match deploy.step(StepKind::ReleaseCommand) {
                    Some(step) if migrated && step.progress == StepProgress::Skipped => {
                        " The release command was stopped before it ended; what it had changed stays changed."
                    }
                    _ if migrated => {
                        " The release command had already run; what it changed stays changed."
                    }
                    _ => "",
                }),
        )
        .action(again("Run again")),
        DeployState::Denied { by } => Notice::new(
            Tone::Plain,
            Text::new()
                .strong(format!("Denied by {by}. "))
                .and(still_serves(deploy, false))
                .and(if was_built(deploy) {
                    " Nothing but the image was made."
                } else {
                    " Nothing was made."
                }),
        )
        .action(again("Ask again")),
    }
}

/// What serves while it runs.
fn serving(deploy: &Deploy) -> String {
    let Some(from) = deploy.from else {
        return "Nothing is live yet until the new release is healthy.".to_owned();
    };
    if deploy.stopped_old() {
        format!("v{from} was stopped first. {MEANWHILE}")
    } else if deploy.stops_first() {
        format!("v{from} serves until it is stopped, before the new release starts.")
    } else {
        format!("v{from} remains the current release until the new release is healthy.")
    }
}

/// Whether its image was built here, and not made elsewhere or before.
fn was_built(deploy: &Deploy) -> bool {
    let build = deploy.step(StepKind::Build);
    build.is_some_and(|step| step.progress == StepProgress::Done)
}

fn steps(deploy: &Deploy, v: &View) -> Block {
    let shown = deploy.steps.iter().map(|step| {
        let time = match (step.started, step.ended) {
            (Some(started), Some(ended)) => Some(format!(
                "{}, {}",
                v.clock().time_s(started),
                clock::span(ended.duration_since(started).as_secs())
            )),
            (Some(started), None) => Some(format!("since {}", v.clock().time_s(started))),
            _ => None,
        };
        Step {
            title: step.kind.label().to_owned(),
            state: match step.progress {
                StepProgress::Waiting => StepState::Waiting,
                StepProgress::Running => StepState::Now,
                StepProgress::Done => StepState::Done,
                StepProgress::Failed => StepState::Failed,
                StepProgress::Skipped => StepState::Skipped,
            },
            detail: (!step.detail.is_empty()).then(|| text(step.detail.clone())),
            time,
        }
    });
    Card::new("Steps")
        .aside(Text::new().muted(if deploy.ended.is_some() {
            format!("Took {}", took(deploy, v))
        } else {
            format!("{} so far", took(deploy, v))
        }))
        .with(shown.collect::<Vec<Step>>())
        .into()
}

const fn short(kind: StepKind) -> &'static str {
    match kind {
        StepKind::Build => "build",
        StepKind::Scan => "scan",
        StepKind::ReleaseCommand => "release",
        StepKind::Start => "start",
        StepKind::HealthCheck => "health",
        StepKind::SwitchTraffic => "traffic",
        StepKind::StopOld => "stop old",
    }
}

fn log(deploy: &Deploy, v: &View) -> Block {
    let card = Card::new("Log").aside(Text::new().muted("Kept for each app's newest 20 deploys"));
    if deploy.log.is_empty() {
        return card
            .with(Empty::new(
                "Nothing logged yet",
                if deploy.state == DeployState::Queued {
                    text("It has not started.")
                } else {
                    text("The first lines come within a second or two.")
                },
            ))
            .into();
    }
    card.with(Block::Log(
        deploy
            .log
            .iter()
            .map(|entry| LogLine {
                time: v.clock().time_s(entry.at),
                source: short(entry.step).to_owned(),
                tone: if entry.is_error {
                    Tone::Bad
                } else {
                    Tone::Plain
                },
                text: entry.text.clone(),
            })
            .collect(),
    ))
    .into()
}

fn traffic(deploy: &Deploy, v: &View) -> Block {
    let caps = &v.data.capabilities;
    if caps.server {
        let mut card = Card::new("Routing now");
        if !caps.proxy {
            return card
                .with(text("Proxy off. Havn is not routing requests."))
                .into();
        }
        if v.data.app(&deploy.app).is_some_and(|app| app.maintenance) {
            return card.with(text("Maintenance mode is on.")).into();
        }
        let targets = match caps.proxy_targets.get(&deploy.app) {
            Some(0) => "No ready targets".to_owned(),
            Some(1) => "1 proxy target".to_owned(),
            Some(n) => format!("{n} proxy targets"),
            None => "Routing unknown".to_owned(),
        };
        card = card.with(text(targets));
        if deploy.state == DeployState::Running
            && deploy
                .current()
                .is_some_and(|step| step.kind == StepKind::SwitchTraffic)
        {
            card = card.with(Block::Meter(Meter {
                ratio: f64::from(deploy.traffic) / 100.0,
                label: format!(
                    "Planned share for v{} is {}%",
                    deploy.release, deploy.traffic
                ),
                tone: Tone::Info,
            }));
        }
        return card.into();
    }
    let card = Card::new("Requests");
    let Some(from) = deploy.from else {
        return card
            .with(text(
                "This is the app's first release, so there is no traffic to move: it serves as soon as it is healthy.",
            ))
            .into();
    };
    if deploy.stops_first() {
        return card
            .with(text(format!(
                "There is no traffic to move: v{from} stops before the new containers start. The new release serves as soon as it is healthy."
            )))
            .into();
    }
    let share = if deploy.state == DeployState::Succeeded {
        100
    } else {
        deploy.traffic
    };
    card.with(Block::Meter(Meter {
        ratio: f64::from(share) / 100.0,
        label: format!(
            "{share}% go to v{}, {}% to v{from}",
            deploy.release,
            100 - share
        ),
        tone: Tone::Info,
    }))
    .with(
        Text::new().muted(match (&deploy.state, share) {
            (DeployState::Succeeded, _) => "All of them moved over.".to_owned(),
            (state, 0) if state.is_active() => {
                format!("v{from} answers everything until the new containers are healthy.")
            }
            (state, _) if state.is_active() => {
                "Moving over a share at a time. Requests under way finish where they started."
                    .to_owned()
            }
            _ => format!("None moved: v{from} answered throughout."),
        }),
    )
    .into()
}

fn changes(deploy: &Deploy) -> Block {
    let from = deploy
        .from
        .map_or("nothing".to_owned(), |from| format!("v{from}"));
    Card::new("What changes")
        .aside(Text::new().muted(format!("From {from} to v{}", deploy.release)))
        .with(facts(deploy.changes.iter().map(
            |line| match line.split_once(": ") {
                Some((what, how)) => (what.to_owned(), text(how.to_owned())),
                None => ("Also".to_owned(), text(line.clone())),
            },
        )))
        .into()
}

fn dialog(state: &State, deploy: &Deploy, v: &View) -> Option<Dialog> {
    let (id, what) = state.asking?;
    if id != deploy.id {
        return None;
    }
    match what {
        Asking::Anyway => {
            let scan = v.data.stopped_by_scan(deploy)?;
            Some(scan::anyway_dialog(deploy, scan, v))
        }
        // A deploy that ended while the question was open needs no answer.
        _ if !deploy.state.is_active() => None,
        Asking::Cancel => Some(cancel_dialog(deploy)),
        Asking::Deny => Some(deny_dialog(deploy)),
    }
}

/// What stays live when `deploy` is stopped before its end.
fn stays(deploy: &Deploy) -> String {
    deploy.from.map_or(
        "Nothing was live, and nothing will be.".to_owned(),
        |from| {
            if deploy.stopped_old() {
                format!("v{from} stays the current release, and starts again.")
            } else {
                format!("The current release stays at v{from}.")
            }
        },
    )
}

fn cancel_dialog(deploy: &Deploy) -> Dialog {
    let id = deploy.id;
    let release_command = deploy.step(StepKind::ReleaseCommand);
    Dialog {
        title: format!("Cancel deploy {id}?"),
        body: vec![facts([
            (
                "Stops",
                text(format!(
                    "The build or the new containers of v{}.",
                    deploy.release
                )),
            ),
            ("Stays", text(stays(deploy))),
            (
                "Not undone",
                match release_command.map(|step| step.progress) {
                    Some(StepProgress::Done) => Text::new()
                        .toned(Tone::Warn, "The release command has already run. ")
                        .and("What it changed in the database stays changed."),
                    Some(StepProgress::Running) if deploy.release_command_ran() => Text::new()
                        .toned(Tone::Warn, "The release command is running. ")
                        .and("It is stopped where it is. What it changed in the database stays changed."),
                    Some(StepProgress::Running) => {
                        text("Nothing yet: the release command has not begun. If it does before it is called off, the log says so, and what it changed in the database stays changed.")
                    }
                    Some(StepProgress::Waiting) => {
                        text("Nothing: the release command has not run.")
                    }
                    _ => text("Nothing: this deploy runs no release command."),
                },
            ),
        ])],
        confirm: Button::send("Cancel the deploy", Msg::Yes).danger(),
        cancel: Button::new("Keep it running", Msg::No),
    }
}

fn deny_dialog(deploy: &Deploy) -> Dialog {
    let (id, serving) = (deploy.id, stays(deploy));
    Dialog {
        title: format!("Deny deploy {id}?"),
        body: vec![
            text(format!(
                "It is cancelled where it stands, and its page says who denied it. {serving} {}",
                deploy.not_again().unwrap_or("It can be asked for again.")
            ))
            .into(),
        ],
        confirm: Button::send("Deny it", Msg::Yes).danger(),
        cancel: Button::new("Not now", Msg::No),
    }
}
