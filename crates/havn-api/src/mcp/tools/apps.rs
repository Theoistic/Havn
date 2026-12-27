//! Apps: what there is, how one is doing, and its replicas.

use havn_types::ByteSize;
use havn_ui_contract::clock::iso;
use havn_ui_contract::data::apps::{App, Cmd, MOST_REPLICAS, Process, Release, ReleaseState};
use havn_ui_contract::data::cluster::{Container, ContainerState, reasons_text};
use havn_ui_contract::data::config::{
    Access, AppConfig, Domain, DomainState, Volume, default_address,
};
use havn_ui_contract::data::volumes::Backups;
use havn_ui_contract::data::{Snapshot, alerts};
use havn_ui_contract::format;
use serde::Serialize;

use super::super::answer::{Answer, Cuts, Reply, short};
use super::super::args::{Kind, Param};
use super::deploys::{DeployLine, about as deploy_line};
use super::overview::{AdviceLine, AlertLine, advice_line, alert_line};
use super::{APP, Call, Effect, REASON, Run, Tool};

const MOST_APPS: usize = 200;
const MOST_RELEASES: usize = 10;
const MOST_DEPLOYS: usize = 5;
/// Of anything else one app has several of.
const MOST: usize = 50;

const PROCESS: Param = Param::needed(
    "process",
    Kind::Text,
    "The name of one of the app's processes, as get_app gives it, such as web.",
);

pub(super) const LIST: Tool = Tool {
    name: "list_apps",
    title: "List apps",
    says: "Every app this token is shown: its state, its live release and how many replicas of each process run. Start here to learn the names the other tools take.",
    params: &[],
    effect: Effect::Reads,
    run: Run::AtOnce(list),
};

pub(super) const GET: Tool = Tool {
    name: "get_app",
    title: "Look at one app",
    says: "One app in detail: state, releases, processes with their limits, containers with what they use, domains, settings, the last deploys, open alerts and advice. For its variables use list_variables, for what it writes read_logs.",
    params: &[APP],
    effect: Effect::Reads,
    run: Run::AtOnce(get),
};

pub(super) const SCALE: Tool = Tool {
    name: "scale",
    title: "Change replicas",
    says: "Sets how many replicas of one process of an app run. The app's settings say the fewest and the most; get_app shows them.",
    params: &[
        APP,
        PROCESS,
        Param::needed(
            "replicas",
            Kind::Number(1..=MOST_REPLICAS),
            "How many replicas shall run.",
        ),
    ],
    effect: Effect::Changes,
    run: Run::AtOnce(scale),
};

pub(super) const RESTART: Tool = Tool {
    name: "restart",
    title: "Restart a process",
    says: "Restarts the containers of one process of an app, one replica at a time. With a single replica the app does not answer for a moment.",
    params: &[APP, PROCESS],
    effect: Effect::Changes,
    run: Run::AtOnce(restart),
};

pub(super) const STOP: Tool = Tool {
    name: "stop_app",
    title: "Stop an app",
    says: "Stops every container of an app, so that it serves nobody. Its releases stay, and start_app starts it again. Waits for a person to approve it.",
    params: &[APP, REASON],
    effect: Effect::Interrupts,
    run: Run::AtOnce(stop),
};

pub(super) const START: Tool = Tool {
    name: "start_app",
    title: "Start an app",
    says: "Starts an app that was stopped, with the release that was live.",
    params: &[APP],
    effect: Effect::Changes,
    run: Run::AtOnce(start),
};

fn scale(call: &Call<'_>) -> Reply {
    let app = call.app().to_owned();
    let process = call.args.text(PROCESS.name).to_owned();
    let replicas = call.args.number("replicas", 1);
    let done = format!("Scaled {app} {process} to {replicas}.");
    call.order(
        Cmd::Scale {
            app,
            process,
            replicas,
        },
        &done,
    )
}

fn restart(call: &Call<'_>) -> Reply {
    let app = call.app().to_owned();
    let process = call.args.text(PROCESS.name).to_owned();
    call.order(Cmd::Restart { app, process }, "Restarting.")
}

fn stop(call: &Call<'_>) -> Reply {
    let app = call.app().to_owned();
    call.ask(Cmd::Stop { app }, |data, app| data.may_stop(app))
}

fn start(call: &Call<'_>) -> Reply {
    let app = call.app().to_owned();
    call.order(Cmd::Start { app }, "Starting.")
}

#[derive(Serialize)]
struct Apps<'a> {
    apps: Vec<AppLine<'a>>,
}

#[derive(Serialize)]
struct AppLine<'a> {
    name: &'a str,
    state: &'static str,
    live_release: Option<ReleaseLine<'a>>,
    /// `web: 2 of 2 run`.
    processes: Vec<String>,
}

fn list(call: &Call<'_>) -> Reply {
    let data = call.see();
    let mut cuts = Cuts::default();
    let lines = data.apps.iter().map(|app| AppLine {
        name: &app.name,
        state: data.app_state(app).label(),
        live_release: app.live_release().map(release),
        processes: app
            .processes
            .iter()
            .map(|process| {
                format!(
                    "{}: {} of {} run",
                    process.name,
                    running(&data, app, process),
                    process.replicas
                )
            })
            .collect(),
    });
    let apps = cuts.first("apps", lines, MOST_APPS);
    Answer::new(&data, Apps { apps })
        .outside("image, source and note of a release come from whoever built it")
        .cut(cuts)
        .reply()
}

fn running(data: &Snapshot, app: &App, process: &Process) -> usize {
    data.cluster
        .of_process(&app.name, &process.name)
        .filter(|container| container.state == ContainerState::Running)
        .count()
}

/// One app, as `get_app` answers. Whatever is not named here is not told:
/// above all nothing that could hold a secret.
#[derive(Serialize)]
struct Detail<'a> {
    name: &'a str,
    state: &'static str,
    maintenance_page: bool,
    created: String,
    /// The address it always has. A token for certain apps is not shown
    /// what the addresses of this installation end in.
    #[serde(skip_serializing_if = "Option::is_none")]
    address: Option<String>,
    live_release: Option<u32>,
    releases: Vec<ReleaseLine<'a>>,
    processes: Vec<ProcessLine<'a>>,
    containers: Vec<ContainerLine<'a>>,
    /// Replicas that are wanted and have nowhere to run, and why.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    not_placed: Vec<String>,
    domains: Vec<DomainLine<'a>>,
    settings: Settings,
    last_deploys: Vec<DeployLine<'a>>,
    open_alerts: Vec<AlertLine<'a>>,
    advice: Vec<AdviceLine<'a>>,
}

#[derive(Serialize)]
struct ReleaseLine<'a> {
    version: u32,
    state: &'static str,
    image: &'a str,
    source: String,
    by: &'a str,
    at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    note: String,
}

#[derive(Serialize)]
struct ProcessLine<'a> {
    name: &'a str,
    command: String,
    replicas: u32,
    running: usize,
    fewest: u32,
    most: u32,
    cores_each: f64,
    memory_each: String,
    serves_web: bool,
}

#[derive(Serialize)]
struct ContainerLine<'a> {
    name: &'a str,
    process: &'a str,
    release: u32,
    server: &'a str,
    state: &'static str,
    since: String,
    restarts: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cores_used: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    memory_used: Option<String>,
}

#[derive(Serialize)]
struct DomainLine<'a> {
    host: &'a str,
    state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    certificate_ends: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    certificate_problem: Option<String>,
}

#[derive(Serialize)]
struct Settings {
    /// What `deploy` deploys without an image.
    source: String,
    health_check: String,
    seconds_to_stop: u32,
    reached_by: String,
    volumes: Vec<String>,
    variables: usize,
    variables_waiting_for_release: usize,
}

fn get(call: &Call<'_>) -> Reply {
    let data = call.see();
    let app = call.known_app(&data)?;
    let name = app.name.as_str();
    let config = data.config.get(name);
    let mut cuts = Cuts::default();
    let unplaced = data.cluster.unplaced.iter();
    let detail = Detail {
        name,
        state: data.app_state(app).label(),
        maintenance_page: app.maintenance,
        created: iso(app.created),
        address: call
            .only(&data)
            .is_none()
            .then(|| default_address(name, &data.system.installation.suffix)),
        live_release: app.live,
        releases: cuts.first("releases", app.releases.iter().map(release), MOST_RELEASES),
        processes: cuts.first(
            "processes",
            app.processes.iter().map(|process| ProcessLine {
                name: &process.name,
                command: short(&process.command),
                replicas: process.replicas,
                running: running(&data, app, process),
                fewest: process.min,
                most: process.max,
                cores_each: process.cpu,
                memory_each: format::bytes(process.memory),
                serves_web: process.web,
            }),
            MOST,
        ),
        containers: cuts.first("containers", data.cluster.of_app(name).map(container), MOST),
        not_placed: unplaced
            .filter(|unplaced| unplaced.app == name)
            .map(|unplaced| format!("{}: {}", unplaced.process, reasons_text(&unplaced.reasons)))
            .collect(),
        domains: cuts.first("domains", config.domains.iter().map(domain), MOST),
        settings: settings(&config, &data, app),
        last_deploys: cuts.first(
            "last_deploys",
            data.deploys
                .iter()
                .filter(|deploy| deploy.app == name)
                .map(deploy_line),
            MOST_DEPLOYS,
        ),
        open_alerts: cuts.first(
            "open_alerts",
            data.alerts
                .alerts
                .iter()
                .filter(|alert| !alert.is_over() && is_about(alert, name))
                .map(alert_line),
            MOST,
        ),
        advice: cuts.first(
            "advice",
            data.advice
                .advice
                .iter()
                .filter(|advice| advice.status.is_pending() && advice.app == name)
                .map(advice_line),
            MOST,
        ),
    };
    Answer::new(&data, detail)
        .outside("image, source, note and command, and what a deploy or an alert quotes, come from whoever built the app")
        .cut(cuts)
        .reply()
}

fn is_about(alert: &alerts::Alert, name: &str) -> bool {
    match &alert.subject {
        alerts::Subject::App(app) | alerts::Subject::Deploy { app, .. } => app == name,
        alerts::Subject::Server(_) | alerts::Subject::Nothing => false,
    }
}

fn release(release: &Release) -> ReleaseLine<'_> {
    ReleaseLine {
        version: release.version,
        state: match release.state {
            ReleaseState::Pending => "its deploy has not ended",
            ReleaseState::Live => "live",
            ReleaseState::Superseded => "was live, can be rolled back to",
            ReleaseState::Failed => "never went live",
        },
        image: &release.image,
        source: short(&release.source),
        by: &release.by,
        at: iso(release.at),
        note: short(&release.note),
    }
}

fn container(container: &Container) -> ContainerLine<'_> {
    ContainerLine {
        name: &container.id,
        process: &container.process,
        release: container.release,
        server: &container.node,
        state: container.state.label(),
        since: iso(container.since),
        restarts: container.restarts,
        last_exit_code: container.last_exit,
        cores_used: container.cpu.last().map(format::cores),
        memory_used: container
            .memory
            .last()
            .map(|used| format::bytes(ByteSize(used as u64))),
    }
}

fn domain(domain: &Domain) -> DomainLine<'_> {
    let failure = match &domain.state {
        DomainState::Issuing { failing, .. } => failing.as_ref(),
        _ => domain.last_failure(),
    };
    DomainLine {
        host: &domain.host,
        state: match &domain.state {
            DomainState::CheckingDns { .. } => "waits until its DNS points here".to_owned(),
            DomainState::PointsElsewhere { found, .. } => format!("its DNS points to {found}"),
            DomainState::NeedsCredential => {
                "a wildcard, which needs a DNS provider's credential".to_owned()
            }
            DomainState::CredentialRejected => "the DNS provider refused the credential".to_owned(),
            DomainState::Issuing { .. } => "its first certificate is on the way".to_owned(),
            DomainState::Serving => "serves".to_owned(),
            DomainState::Covered => "serves, with the wildcard certificate".to_owned(),
        },
        certificate_ends: domain.cert.expires().map(iso),
        certificate_problem: failure.map(|failing| short(&failing.reason)),
    }
}

fn settings(config: &AppConfig, data: &Snapshot, app: &App) -> Settings {
    let health = &config.health;
    Settings {
        source: data.work.setup(&app.name).source_line(),
        health_check: format!(
            "GET {} every {} s, at most {} s, a deploy fails after {} failures in a row",
            health.path, health.interval, health.timeout, health.failures
        ),
        seconds_to_stop: health.grace,
        reached_by: match &config.access {
            Access::Public => "everyone".to_owned(),
            Access::SignIn => "people who can sign in to Havn".to_owned(),
            Access::Addresses(addresses) => addresses.join(", "),
        },
        volumes: config.volumes.iter().map(|v| volume(v, data)).collect(),
        variables: config.variables.len(),
        variables_waiting_for_release: config.staged.len(),
    }
}

fn volume(volume: &Volume, data: &Snapshot) -> String {
    let lost = if volume.lost {
        ", but not there any more"
    } else {
        ""
    };
    let backups = data.volumes.get(&volume.name);
    let newest = backups.and_then(Backups::newest);
    format!(
        "{} at {} in {}, on {}{lost}, newest backup {}",
        volume.name,
        volume.mount,
        volume.process,
        volume.node,
        newest.map_or_else(|| "none".to_owned(), |backup| iso(backup.at))
    )
}
