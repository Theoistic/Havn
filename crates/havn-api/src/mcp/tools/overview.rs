//! What needs a look, and the servers under it all.

use havn_types::ByteSize;
use havn_ui_contract::clock::iso;
use havn_ui_contract::data::Snapshot;
use havn_ui_contract::data::advice::Advice;
use havn_ui_contract::data::alerts::{Alert, Status};
use havn_ui_contract::data::cluster::Os;
use havn_ui_contract::format;
use serde::Serialize;

use super::super::answer::{Answer, Cuts, Reply, short};
use super::{Call, Effect, Run, Tool};

const MOST: usize = 100;
/// As much of a server's history as tells how the last thing asked for went.
const HAPPENED: usize = 5;

pub(super) const PROBLEMS: Tool = Tool {
    name: "list_alerts_and_advice",
    title: "Alerts and advice",
    says: "Everything that needs a look now: the alerts that are open, on apps and servers, and what Havn's advisor suggests, with the figures behind it.",
    params: &[],
    effect: Effect::Reads,
    run: Run::AtOnce(problems),
};

pub(super) const SERVERS: Tool = Tool {
    name: "list_servers",
    title: "List servers",
    says: "Every server with its state, how much of its processor, memory and disk is in use, how many containers run there, and what happened to it last: also what emptying it came to.",
    params: &[],
    effect: Effect::Reads,
    run: Run::AtOnce(servers),
};

#[derive(Serialize)]
struct Problems<'a> {
    open_alerts: Vec<AlertLine<'a>>,
    advice: Vec<AdviceLine<'a>>,
}

#[derive(Serialize)]
pub(super) struct AlertLine<'a> {
    alert: u32,
    level: &'static str,
    title: &'a str,
    text: String,
    since: String,
    /// Who has seen it, if anyone.
    #[serde(skip_serializing_if = "Option::is_none")]
    seen_by: Option<&'a str>,
}

#[derive(Serialize)]
pub(super) struct AdviceLine<'a> {
    advice: u32,
    kind: &'static str,
    about: String,
    title: &'a str,
    why: &'a str,
    figures: Vec<String>,
    urgent: bool,
    given: String,
}

fn problems(call: &Call<'_>) -> Reply {
    let data = call.see();
    call.check_shown(&data, "alerts or advice")?;
    let mut cuts = Cuts::default();
    let alerts = data.alerts.alerts.iter().filter(|alert| !alert.is_over());
    let advice = data.advice.advice.iter();
    let body = Problems {
        open_alerts: cuts.first("open_alerts", alerts.map(alert_line), MOST),
        advice: cuts.first(
            "advice",
            advice
                .filter(|advice| advice.status.is_pending())
                .map(advice_line),
            MOST,
        ),
    };
    Answer::new(&data, body)
        .outside("an alert can quote what an app or a build wrote")
        .cut(cuts)
        .reply()
}

pub(super) fn alert_line(alert: &Alert) -> AlertLine<'_> {
    AlertLine {
        alert: alert.id,
        level: alert.level.label(),
        title: &alert.title,
        text: short(&alert.text),
        since: iso(alert.since),
        seen_by: match &alert.status {
            Status::Acknowledged { by, .. } => Some(by),
            Status::Open | Status::Resolved { .. } => None,
        },
    }
}

pub(super) fn advice_line(advice: &Advice) -> AdviceLine<'_> {
    AdviceLine {
        advice: advice.id,
        kind: advice.kind.label(),
        about: advice.subject(),
        title: &advice.title,
        why: &advice.why,
        figures: advice
            .evidence
            .iter()
            .map(|(name, value)| format!("{name}: {value}"))
            .collect(),
        urgent: advice.urgent,
        given: iso(advice.raised),
    }
}

#[derive(Serialize)]
struct Servers<'a> {
    servers: Vec<ServerLine<'a>>,
}

#[derive(Serialize)]
struct ServerLine<'a> {
    name: &'a str,
    runs: String,
    state: String,
    cores: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    cores_used: Option<String>,
    memory: String,
    /// Not promised to a container or a database.
    memory_free: String,
    /// Left out while Havn has not read it.
    #[serde(skip_serializing_if = "Option::is_none")]
    disk: Option<String>,
    containers: usize,
    /// Databases and volumes there, which are not moved to another server.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    stays: Vec<String>,
    /// What happened to it, newest first.
    history: Vec<String>,
}

fn servers(call: &Call<'_>) -> Reply {
    let data = call.see();
    call.check_shown(&data, "servers")?;
    let mut cuts = Cuts::default();
    let lines = data.cluster.nodes.iter().map(|node| ServerLine {
        name: &node.name,
        runs: match &node.os {
            Os::Linux { distro, .. } => distro.clone(),
            Os::Windows { version, .. } => version.clone(),
        },
        state: node.state.describe(),
        cores: node.cores,
        cores_used: node.cpu.last().map(format::cores),
        memory: format::bytes(node.memory),
        memory_free: format::bytes(ByteSize(data.cluster.free_memory(node, &data.databases))),
        disk: (node.disk.bytes() > 0).then(|| {
            let (used, size) = (format::bytes(node.disk_used), format::bytes(node.disk));
            format!("{used} of {size} used")
        }),
        containers: data.cluster.on_node(&node.name).count(),
        stays: data.stays_on(&node.name),
        history: history(&data, &node.name),
    });
    let body = Servers {
        servers: cuts.first("servers", lines, MOST),
    };
    Answer::new(&data, body).cut(cuts).reply()
}

fn history(data: &Snapshot, server: &str) -> Vec<String> {
    let log = data.nodes.detail(server).map(|detail| &detail.log);
    let newest = log.into_iter().flatten().take(HAPPENED);
    newest
        .map(|happened| format!("{} {}", iso(happened.at), short(&happened.text)))
        .collect()
}
