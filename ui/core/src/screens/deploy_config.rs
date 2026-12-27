//! Where an app's code comes from and how it is built and placed, and
//! the button that deploys it.

use super::{deploy_access, release_command, stop_first};
use crate::data::apps::App;
use crate::data::databases::ONLY_BESIDE;
use crate::data::deploys::stop_first::MEANWHILE;
use crate::data::deploys::{
    Cmd, DeployState, Held, NO_GIT, Setup, SetupField, Source, push_commands, push_password,
    short_commit,
};
use crate::data::{Command, FIRST_CHOICE, Outcome};
use crate::kit::{
    Block, Button, Card, Choice, Dialog, Empty, Field, Form, Notice, Page, Row, Switch, Table,
    Text, Tone, facts, text,
};
use crate::route::{AdminTab, AppTab, Route};
use crate::ui::{Cx, View};

#[derive(Clone, Debug, Default)]
pub struct State {
    /// The set-up as it is being changed, until it is saved or dropped.
    /// It carries the app's name, so it can never be saved onto another.
    pub draft: Option<Setup>,
    /// Save was pressed; from then on what is missing is called out.
    pub tried: bool,
    /// The app "Deploy now" was pressed for. Its run is opened when the
    /// answer comes, unless the person has gone elsewhere by then.
    pub started: Option<String>,
    /// The app the person asked to deploy although deploys are frozen,
    /// while that question is open.
    pub asking_anyway: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Change {
        app: String,
    },
    Source(Source),
    Typed(SetupField, String),
    OnPush(bool),
    Save,
    Discard,
    Deploy {
        app: String,
    },
    /// Ask before deploying during a freeze window.
    AskAnyway {
        app: String,
    },
    Anyway,
    NotNow,
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::Change { app } => {
            let mut setup = cx.data.work.setup(&app);
            if !offered(setup.source, cx.data.capabilities.server) {
                setup.source = Source::Image;
            }
            state.draft = Some(setup);
            state.tried = false;
        }
        Msg::Source(source) => {
            if let Some(draft) = &mut state.draft {
                draft.source = source;
            }
        }
        Msg::Typed(field, typed) => {
            if let Some(draft) = &mut state.draft {
                let typed = typed.trim().to_owned();
                match field {
                    SetupField::Branch => draft.branch = typed,
                    SetupField::Repository => draft.repository = typed,
                    SetupField::Dockerfile => draft.dockerfile = typed,
                    SetupField::Context => draft.context = typed.trim_matches('/').to_owned(),
                    SetupField::Image => draft.image = typed,
                    SetupField::ComposeFile => draft.compose_file = typed,
                }
            }
        }
        Msg::OnPush(on) => {
            if let Some(draft) = &mut state.draft {
                draft.on_push = on;
            }
        }
        Msg::Save => {
            if let Some(draft) = &state.draft {
                state.tried = true;
                if draft.problems().is_empty() {
                    cx.send(Cmd::Configure {
                        setup: draft.clone(),
                    });
                }
            }
        }
        Msg::Discard => {
            state.draft = None;
            state.tried = false;
        }
        Msg::Deploy { app } => deploy(state, app, false, cx),
        Msg::AskAnyway { app } => state.asking_anyway = Some(app),
        Msg::Anyway => {
            if let Some(app) = state.asking_anyway.take() {
                deploy(state, app, true, cx);
            }
        }
        Msg::NotNow => state.asking_anyway = None,
    }
}

fn deploy(state: &mut State, app: String, anyway: bool, cx: &mut Cx) {
    let source = cx.data.work.setup(&app).source_line();
    state.started = Some(app.clone());
    cx.send(Cmd::Start {
        app,
        source,
        anyway,
    });
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, cx: &mut Cx) {
    match command {
        Command::Deploys(Cmd::Configure { setup }) => {
            if outcome.is_ok()
                && state
                    .draft
                    .as_ref()
                    .is_some_and(|draft| draft.app == setup.app)
            {
                state.draft = None;
                state.tried = false;
            }
        }
        Command::Deploys(Cmd::Start { app, .. }) => {
            if state.started.as_deref() != Some(app.as_str()) {
                return;
            }
            state.started = None;
            let newest = cx
                .data
                .deploys
                .iter()
                .filter(|deploy| deploy.app == *app)
                .max_by_key(|deploy| deploy.id);
            if let (Ok(_), Some(deploy)) = (outcome, newest) {
                cx.go(Route::Deploy(app.clone(), deploy.id));
            }
        }
        _ => {}
    }
}

/// The servers that can build an image for this app.
fn builders(app: &App, v: &View) -> Vec<String> {
    v.data
        .cluster
        .nodes
        .iter()
        .filter(|node| node.builds && node.os.is_windows() == app.windows)
        .map(|node| node.name.clone())
        .collect()
}

/// Whether `source` can be chosen here: on the server, only the sources
/// it can really deploy.
fn offered(source: Source, server: bool) -> bool {
    !server || source != Source::Compose
}

/// Whether `setup` builds from code, which this server cannot do.
fn without_git(setup: &Setup, v: &View) -> bool {
    let can = &v.data.capabilities;
    match setup.source {
        Source::GitPush => can.pushes.is_none(),
        Source::Repository => !can.fetches,
        _ => false,
    }
}

fn family(app: &App) -> &'static str {
    if app.windows { "Windows" } else { "Linux" }
}

pub fn view(
    state: &State,
    access: &deploy_access::State,
    release: &release_command::State,
    name: &str,
    v: &View,
) -> Page {
    let data = v.data;
    let Some(app) = data.app(name) else {
        return super::missing("app", name, ("Apps", Route::Apps));
    };
    let setup = data.work.setup(name);
    let draft = state.draft.as_ref().filter(|draft| draft.app == name);
    let mut page = super::app_page(name, AppTab::Deploy).summary(
        "Where the code comes from, how it becomes containers, and the button that does it.",
    );

    if app.live.is_none() && data.active_deploy(name).is_none() {
        page = page.notice(Notice::new(
            Tone::Info,
            "Nothing is deployed yet. The first deploy starts the app's processes.",
        ));
    }
    if app.stopped {
        page = page.notice(Notice::new(
            Tone::Warn,
            Text::new()
                .toned(Tone::Warn, "The app is stopped. ")
                .and("Deploying starts it again, with the new release."),
        ));
    }
    if let Some(active) = data
        .deploys
        .iter()
        .find(|d| d.app == name && d.state.is_active() && d.state != DeployState::Queued)
    {
        let waiting = data
            .deploys
            .iter()
            .find(|d| d.app == name && d.state == DeployState::Queued);
        let what = match waiting {
            Some(waiting) => format!(
                "Deploy {} is under way and deploy {} waits behind it. Another one started now takes the place of deploy {}, which then never runs.",
                active.id, waiting.id, waiting.id
            ),
            None => format!(
                "Deploy {} is under way. An app has one deploy at a time, so one started now waits for it to end and then runs by itself.",
                active.id
            ),
        };
        page = page.notice(Notice::new(Tone::Info, what).action(Button::go(
            format!("Watch deploy {}", active.id),
            Route::Deploy(name.to_owned(), active.id),
        )));
    }

    // The API keeps a source this server cannot deploy as well; the page
    // then asks for another first.
    let offers = offered(setup.source, data.capabilities.server);
    let mut wide = vec![match draft {
        Some(draft) => source_form(state, draft, v),
        None if offers => source(app, &setup, v),
        None => Card::new("Where the code comes from")
            .with(text(
                "Compose files are not available on this server yet. Choose another source.",
            ))
            .action(
                Button::new(
                    "Choose",
                    Msg::Change {
                        app: name.to_owned(),
                    },
                )
                .primary(),
            )
            .into(),
    }];
    let mut side = Vec::new();
    if offers {
        wide.push(deploy_now(state, app, &setup, v));
    }
    wide.push(release_command::card(release, name, v));
    wide.push(stop_first::card(name, v));
    if offers {
        wide.extend(deploy_access::cards(access, name, setup.source, v));
        side.push(build(app, &setup, v));
    }
    wide.push(history(app, v));
    side.extend([placement(app, v), checks(app, v)]);
    page.with(Block::Columns { wide, side })
        .dialog(anyway_dialog(state, name, v))
}

fn anyway_dialog(state: &State, name: &str, v: &View) -> Option<Dialog> {
    // The window ended or was removed meanwhile: nothing to ask.
    let (window, until) = state
        .asking_anyway
        .as_deref()
        .filter(|app| *app == name)
        .and(super::freeze(v))?;
    Some(Dialog {
        title: format!("Deploy {name} during the freeze?"),
        body: vec![facts([
            ("Frozen", text(format!("{window}, until {until}."))),
            (
                "Written down",
                text("The audit log records that you deployed anyway, with your name."),
            ),
            (
                "Instead",
                text("Rolling back, scaling and restarting are never frozen."),
            ),
        ])],
        confirm: Button::send("Deploy anyway", Msg::Anyway).danger(),
        cancel: Button::new("Wait for the window to end", Msg::NotNow),
    })
}

/// What to do to deploy from each source, as commands to copy.
fn how_to(app: &App, setup: &Setup, v: &View) -> Vec<Block> {
    let name = &app.name;
    match setup.source {
        Source::GitPush => match v.data.capabilities.push_address(name) {
            Some(address) => vec![
                Block::Code(push_commands(&address, &setup.branch)),
                Text::new()
                    .and(format!("{} ", push_password(name)))
                    .link("Make a token", Route::Admin(AdminTab::Tokens))
                    .into(),
                Text::new()
                    .muted(format!(
                        "A push of {} is built and deployed, and git shows how that goes. A push of any other branch is accepted and not deployed.",
                        setup.branch
                    ))
                    .into(),
            ],
            None => vec![Notice::new(Tone::Bad, NO_GIT).into()],
        },
        Source::Repository if without_git(setup, v) => vec![Notice::new(Tone::Bad, NO_GIT).into()],
        Source::Repository => vec![
            Block::Code(format!("havn deploy {name} --git {} --branch {}", setup.repository, setup.branch)),
            Text::new()
                .muted(if setup.on_push {
                    format!(
                        "Havn looks at {} every minute and deploys each new commit. One that comes while a deploy runs waits its turn; a newer one takes its place.",
                        setup.branch
                    )
                } else {
                    format!(
                        "New commits are not deployed by themselves. \"Deploy now\" and the deploy hook build the newest commit of {}.",
                        setup.branch
                    )
                })
                .into(),
        ],
        Source::Image => vec![
            Block::Code(format!("havn deploy {name} --image {}", setup.image)),
            Text::new().muted("Havn pulls the image and runs it as it is. Nothing is built here.").into(),
        ],
        Source::Compose => vec![
            Text::new()
                .muted(format!(
                    "Each service in {} becomes a process of {name}. A service that asks for something Havn does not give a container (the engine's socket, host networking) is refused, with its line.",
                    setup.compose_file
                ))
                .into(),
        ],
    }
}

fn source(app: &App, setup: &Setup, v: &View) -> Block {
    let mut rows = vec![("Source", text(setup.source.label()))];
    let mut built_from = vec![
        ("Branch", Text::new().mono(setup.branch.clone())),
        ("Dockerfile", Text::new().mono(setup.dockerfile.clone())),
    ];
    if !setup.context.is_empty() {
        built_from.push(("Build folder", Text::new().mono(setup.context.clone())));
    }
    match setup.source {
        Source::GitPush => {
            rows.extend(built_from);
            let pushed = v.data.work.upstream(&app.name);
            let newest = match (&pushed.trouble, &pushed.head) {
                (Some(trouble), _) => {
                    let text = Text::new();
                    Some(text.toned(Tone::Bad, format!("It could not be read: {trouble}")))
                }
                (None, Some(head)) => Some(Text::new().mono(short_commit(head))),
                (None, None) => pushed.nothing_pushed().then(|| text("Nothing yet")),
            };
            rows.extend(newest.map(|newest| ("Newest push", newest)));
        }
        Source::Repository => {
            rows.push(("Repository", Text::new().mono(setup.repository.clone())));
            rows.extend(built_from);
            rows.push((
                "New commits",
                text(if setup.on_push {
                    "Deployed by themselves"
                } else {
                    "Deployed by hand or by the deploy hook"
                }),
            ));
            let upstream = v.data.work.upstream(&app.name);
            if let (true, Some(looked)) = (setup.on_push, upstream.looked) {
                rows.push((
                    "Last looked",
                    match (&upstream.trouble, &upstream.head) {
                        (Some(trouble), _) => {
                            Text::new().toned(Tone::Bad, format!("{}: {trouble}", v.at(looked)))
                        }
                        (None, Some(head)) => Text::new()
                            .and(format!("{}, at ", v.at(looked)))
                            .mono(short_commit(head)),
                        (None, None) => text(v.at(looked)),
                    },
                ));
            }
        }
        Source::Image => rows.push(("Image", Text::new().mono(setup.image.clone()))),
        Source::Compose => {
            rows.push(("File", Text::new().mono(setup.compose_file.clone())));
            rows.push(("Branch", Text::new().mono(setup.branch.clone())));
        }
    }
    let mut card = Card::new("Where the code comes from")
        .action(Button::new(
            "Change",
            Msg::Change {
                app: app.name.clone(),
            },
        ))
        .with(facts(rows))
        .with_all(how_to(app, setup, v));
    if let Some(warning) = setup.warning() {
        card = card.with(Notice::new(Tone::Warn, warning));
    }
    if setup.source == Source::Repository && setup.on_push {
        card = card.with_all(held(app, v));
    }
    card.into()
}

/// Why the newest commit, which should have been deployed by itself, was not.
fn held(app: &App, v: &View) -> Option<Block> {
    let upstream = v.data.work.upstream(&app.name);
    let commit = short_commit(upstream.head.as_deref()?);
    let (tone, why) = match upstream.held? {
        Held::Freeze => {
            let (window, until) = super::freeze(v)?;
            (
                Tone::Warn,
                format!(
                    "Commit {commit} waits: deploys are frozen until {until} ({window}). Then Havn deploys the newest commit by itself."
                ),
            )
        }
        Held::Refused(why) => (
            Tone::Bad,
            format!(
                "Commit {commit} was not deployed: {why} Havn does not try it again by itself: press \"Deploy now\" when that is solved."
            ),
        ),
    };
    Some(Notice::new(tone, why).into())
}

fn source_form(state: &State, draft: &Setup, v: &View) -> Block {
    let sending = v.sending(
        |c| matches!(c, Command::Deploys(Cmd::Configure { setup }) if setup.app == draft.app),
    );
    let stored = v.data.work.setup(&draft.app);
    // Nothing is called out before Save was pressed, except what was typed.
    let problems = draft.problems();
    let problem = |field: SetupField, value: &str| {
        problems
            .iter()
            .find(|(known, _)| *known == field)
            .filter(|_| state.tried || !value.is_empty())
            .map(|(_, problem)| problem.clone())
    };

    let mut choice = Choice::new("Source");
    for option in Source::ALL {
        if offered(option, v.data.capabilities.server) {
            choice = choice.option(option.label(), draft.source == option, Msg::Source(option));
        }
    }
    let branch = |label| {
        Field::new(label, draft.branch.clone(), |typed| {
            Msg::Typed(SetupField::Branch, typed).into()
        })
        .placeholder("main")
        .error(problem(SetupField::Branch, &draft.branch))
    };
    let dockerfile = Field::new("Dockerfile", draft.dockerfile.clone(), |typed| {
        Msg::Typed(SetupField::Dockerfile, typed).into()
    })
    .placeholder("Dockerfile")
    .help("Its path inside the build folder.")
    .error(problem(SetupField::Dockerfile, &draft.dockerfile));
    let folder = Field::new("Build folder", draft.context.clone(), |typed| {
        Msg::Typed(SetupField::Context, typed).into()
    })
    .placeholder("The top of the repository")
    .help("Where the build starts, for a repository that holds several apps. Empty: the top.")
    .error(problem(SetupField::Context, &draft.context));
    let fields = match draft.source {
        Source::GitPush => vec![
            branch("Branch").help("The branch that is deployed when it is pushed. Others are accepted and left alone."),
            dockerfile,
            folder,
        ],
        Source::Repository => vec![
            Field::new("Repository", draft.repository.clone(), |typed| Msg::Typed(SetupField::Repository, typed).into())
                .placeholder("https://github.com/acme/booking-api")
                .help("Its HTTPS address. A token for a private repository is given apart, once this is saved.")
                .error(problem(SetupField::Repository, &draft.repository)),
            branch("Branch or tag").help("Each deploy builds the newest commit it points at."),
            dockerfile,
            folder,
        ],
        Source::Image => vec![
            Field::new("Image", draft.image.clone(), |typed| Msg::Typed(SetupField::Image, typed).into())
                .placeholder("ghcr.io/acme/booking-api:4.2")
                .help("With its tag or digest. The registry must be one Havn may pull from.")
                .error(problem(SetupField::Image, &draft.image)),
        ],
        Source::Compose => vec![
            Field::new("Compose file", draft.compose_file.clone(), |typed| Msg::Typed(SetupField::ComposeFile, typed).into())
                .placeholder("compose.yaml")
                .help("Its path inside the repository.")
                .error(problem(SetupField::ComposeFile, &draft.compose_file)),
            branch("Branch"),
        ],
    };

    let mut card = Card::new("Where the code comes from").with(choice);
    if v.data.capabilities.server {
        card = card.with(Text::new().muted("Compose files are not available on this server yet."));
    }
    if draft.source == Source::Repository {
        card = card.with(Switch {
            on: draft.on_push,
            button: Button::new("Deploy when the branch changes", Msg::OnPush(!draft.on_push)),
            note: Some(Text::new().muted("Havn looks at the branch every minute. Off: deploys start by hand or from the deploy hook.")),
        });
    }
    // Keep the form in the same position while the optional tag warning
    // appears and disappears, so the browser retains focus and selection.
    card = card.with(Form {
        fields,
        submit: Button::send("Save", Msg::Save)
            .primary()
            .busy_if(sending)
            .unless(*draft == stored, "Nothing is changed yet."),
        cancel: Some(Button::new("Discard", Msg::Discard).quiet()),
        note: Some(text(
            "Saving deploys nothing. It applies from the next deploy.",
        )),
    });
    if without_git(draft, v) {
        card = card.with(Notice::new(Tone::Bad, NO_GIT));
    }
    if let Some(warning) = draft.warning() {
        card = card.with(Notice::new(Tone::Warn, warning));
    }
    card.into()
}

fn deploy_now(state: &State, app: &App, setup: &Setup, v: &View) -> Block {
    let name = &app.name;
    let sending =
        v.sending(|c| matches!(c, Command::Deploys(Cmd::Start { app, .. }) if app == name));
    let editing = state.draft.as_ref().is_some_and(|draft| draft.app == *name);
    let problem = setup
        .problems()
        .into_iter()
        .next()
        .map(|(_, problem)| problem);
    let no_builder = setup.source.builds() && builders(app, v).is_empty();
    let no_git = without_git(setup, v);
    let nothing_pushed =
        setup.source == Source::GitPush && v.data.work.upstream(name).nothing_pushed();
    let what = match setup.source {
        Source::GitPush | Source::Repository => format!("the newest commit of {}", setup.branch),
        Source::Image => format!("the image {}", setup.image),
        Source::Compose => format!("{} as it is on {}", setup.compose_file, setup.branch),
    };

    let stops_first = stop_first::stops(app, v);
    let description = if problem.is_some() {
        "Choose a valid deployment source before starting a release.".to_owned()
    } else if stops_first {
        format!("Stops the current release, and then starts {what}.")
    } else if !v.data.capabilities.proxy {
        format!(
            "Starts {what} and checks readiness before replacing the current release. The proxy is off, so Havn will not route requests."
        )
    } else {
        format!(
            "Starts {what} beside the current release. Only ready web containers can receive traffic."
        )
    };
    let mut card = Card::new("Deploy").with(text(description));
    if stops_first {
        card = card.with(Notice::new(Tone::Warn, MEANWHILE));
    }
    if no_builder {
        card = card.with(Notice::new(
            Tone::Bad,
            Text::new()
                .toned(Tone::Bad, format!("No {} server here can build images. ", family(app)))
                .and(format!(
                    "{name} is built for {}, so a deploy that needs a build has nowhere to be built. Change the source to an image built elsewhere.",
                    family(app)
                )),
        ));
    }
    let frozen = super::freeze(v);
    if let Some((window, until)) = &frozen {
        card = card.with(Notice::new(
            Tone::Info,
            Text::new()
                .toned(
                    Tone::Info,
                    format!("Deploys are frozen until {until}: {window}. "),
                )
                .and(
                    "You can still deploy anyway; that is written to the audit log with your name.",
                ),
        ));
    }
    let blocked = editing || no_builder || no_git || nothing_pushed || problem.is_some();
    let mut buttons = vec![
        Button::send("Deploy now", Msg::Deploy { app: name.clone() })
            .primary()
            .busy_if(sending)
            .unless(editing, "Save or discard the change to the source first.")
            .unless(
                no_builder,
                format!("No {} server here can build images.", family(app)),
            )
            .unless(no_git, NO_GIT)
            .unless(nothing_pushed, setup.nothing_pushed())
            .blocked_by(problem)
            .unless(
                frozen.is_some(),
                "Deploys are frozen. Deploy anyway, or wait for the window to end.",
            ),
    ];
    if frozen.is_some() && !blocked {
        buttons.push(
            Button::new("Deploy anyway", Msg::AskAnyway { app: name.clone() }).busy_if(sending),
        );
    }
    card.with(buttons).into()
}

fn history(app: &App, v: &View) -> Block {
    const SHOWN: usize = 10;
    let mut deploys: Vec<_> = v
        .data
        .deploys
        .iter()
        .filter(|deploy| deploy.app == app.name)
        .collect();
    deploys.sort_by_key(|deploy| std::cmp::Reverse(deploy.id));
    let total = deploys.len();
    let rows = deploys.into_iter().take(SHOWN).map(|deploy| {
        Row::new(deploy.id.to_string())
            .cell(Text::new().link(
                format!("Deploy {}", deploy.id),
                Route::Deploy(app.name.clone(), deploy.id),
            ))
            .cell(format!("v{}", deploy.release))
            .cell(Text::new().mono(deploy.source.clone()))
            .cell(deploy.by.clone())
            .cell(v.at(deploy.started))
            .cell(if deploy.state == DeployState::Queued {
                "not started".to_owned()
            } else {
                super::deploy_run::took(deploy, v)
            })
            .cell(super::deploy_run::state_chip(&deploy.state))
    });
    let mut card = Card::new("Deploys so far").with(
        Table::new([
            "Deploy", "Release", "From", "By", "Started", "Took", "Outcome",
        ])
        .rows(rows)
        .empty(Empty::new(
            "No deploys yet",
            text("The first one shows up here the moment it starts."),
        )),
    );
    if total > SHOWN {
        card = card.with(Text::new().muted(format!("The newest {SHOWN} of {total}.")));
    }
    card.into()
}

fn build(app: &App, setup: &Setup, v: &View) -> Block {
    let card = Card::new("How it is built");
    if !setup.source.builds() {
        return card.with(text("It is not: the image is pulled and run as it is. What is in it is decided where it was built.")).into();
    }
    let builders = builders(app, v);
    let built_on = match builders.as_slice() {
        [] => Text::new().toned(
            Tone::Bad,
            format!("No {} server here can build.", family(app)),
        ),
        [only] => text(format!("{only}.")),
        several => text(format!(
            "{}: the one that web runs on if it can, or else the first of them.",
            several.join(" or ")
        )),
    };
    let from = if setup.source.has_dockerfile() {
        let folder = if setup.context.is_empty() {
            "the top of the repository"
        } else {
            &setup.context
        };
        Text::new()
            .and("The ")
            .mono(setup.dockerfile.clone())
            .and(format!(
                " in {folder}, at the newest commit of {}.",
                setup.branch
            ))
    } else {
        Text::new()
            .and("What each service in ")
            .mono(setup.compose_file.clone())
            .and(" says under build.")
    };
    card.with(facts([
        ("From", from),
        (
            "Built by",
            text("The container engine, which is sent the files of the commit."),
        ),
        ("Built on", built_on),
    ]))
    .into()
}

fn placement(app: &App, v: &View) -> Block {
    let rows = app.processes.iter().map(|process| {
        let mut nodes: Vec<&str> = v
            .data
            .cluster
            .of_process(&app.name, &process.name)
            .map(|c| c.node.as_str())
            .collect();
        nodes.sort_unstable();
        let mut counted: Vec<String> = Vec::new();
        for node in nodes.chunk_by(|a, b| a == b) {
            counted.push(if node.len() > 1 {
                format!("{} ({})", node[0], node.len())
            } else {
                node[0].to_owned()
            });
        }
        Row::new(process.name.clone())
            .cell(Text::new().mono(process.name.clone()))
            .cell(process.replicas.to_string())
            .cell(if counted.is_empty() {
                Text::new().muted("nowhere right now")
            } else {
                text(counted.join(", "))
            })
    });
    let mut rules = vec![
        (
            "Rule",
            text(format!(
                "Each replica goes to a {} server that takes new containers and has room for it: {FIRST_CHOICE}.",
                family(app)
            )),
        ),
        (
            "No room",
            text(
                "The deploy fails at \"start the new containers\" and says what each server lacks. What runs is left alone.",
            ),
        ),
    ];
    if let Some(database) = v.data.databases.used_by(&app.name).next() {
        let where_it_is = format!("{} is on {}. {ONLY_BESIDE}", database.name, database.node);
        rules.push(("Database", text(where_it_is)));
    }
    Card::new("Where it runs")
        .with(facts(rules))
        .with(
            Table::new(["Process", "Replicas", "Runs on"])
                .numbers(&[1])
                .rows(rows),
        )
        .into()
}

fn checks(app: &App, v: &View) -> Block {
    let caps = &v.data.capabilities;
    let readiness = if caps.http_probes {
        let path = v.data.config.get(&app.name).health.path;
        format!(
            "HTTP 200–399 at {path}. The lowest exposed TCP port is used, or 8080 if none is declared."
        )
    } else {
        "HTTP checks are inactive. Readiness uses runtime status and uptime.".to_owned()
    };
    let mut rows = vec![
        (
            "Rules",
            Text::new()
                .and("Rules that hold for every app are checked first. ")
                .link("See the rules", Route::Admin(AdminTab::Rules)),
        ),
        ("Readiness", text(readiness)),
        (
            "Proxy",
            text(if caps.proxy {
                "Enabled"
            } else {
                "Disabled. Havn will not serve public requests."
            }),
        ),
    ];
    if caps.server {
        rows.push(("Unavailable", text("Compose files.")));
    }
    Card::new("Deployment checks")
        .action(Button::go(
            "Change checks",
            Route::App(app.name.clone(), AppTab::Runtime),
        ))
        .with(facts(rows))
        .into()
}
