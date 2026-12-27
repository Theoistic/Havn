//! One server: what it is, what runs on it, and what can be done to it.
//!
//! The same page serves a Linux server, a Windows one, and a server in any
//! state. What differs comes from the data: a Windows server has no
//! temperature sensors to show, a silent one has only its last figures.

use havn_types::{ByteSize, Timestamp};

use crate::data::cluster::{Container, ContainerState, Node, NodeState};
use crate::data::deploys::DeployState;
use crate::data::nodes::{Cmd, Detail, Junk, Leftover, Move, ServiceState};
use crate::data::system::{AgentAge, MIXED, agent_age};
use crate::data::{Command, Outcome};
use crate::kit::{
    Bars, Block, Button, Card, Chip, Choice, Dialog, Empty, Field, FieldKind, Meter, Notice, Page,
    Row, Switch, Table, Text, Tile, Tone, facts, text,
};
use crate::route::{AdminTab, Route};
use crate::screens::runtime::still_there;
use crate::ui::{Cx, View};
use crate::{Pressure, clock, format};

/// The order of the list of what runs on the server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Cpu,
    Memory,
    Name,
}

/// Which programs the list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    All,
    Containers,
    /// Programs of the server itself.
    Host,
}

/// A question that is open about a server. Shared with the list of
/// servers under Admin, which asks two of them.
#[derive(Clone, Debug, PartialEq)]
pub enum Asking {
    Reboot {
        empty_first: bool,
    },
    Empty,
    Remove,
    /// Start elsewhere what a silent server ran.
    GiveUp,
    CleanUp(Junk),
    DeleteVolume(String),
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub sort: Sort,
    pub kind: Kind,
    pub filter: String,
    /// The server the question is about, and the question.
    pub asking: Option<(String, Asking)>,
    /// What is typed to confirm deleting a volume.
    pub typed: String,
    /// The server this page asked to remove. Once it is, or is on its way, the
    /// page goes to the list, which goes on showing it until it has left.
    pub removing: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Sort(Sort),
    Kind(Kind),
    Filter(String),
    /// The server and the question. Boxed, as is the other large message,
    /// so that no message is bigger than a few words: see [`Msg::ask`].
    Ask(Box<(String, Asking)>),
    EmptyFirst(bool),
    Typed(String),
    Yes,
    No,
    Close {
        node: String,
    },
    Open {
        node: String,
    },
    /// The server and the service.
    StartService(Box<(String, String)>),
}

impl Msg {
    pub fn ask(node: impl Into<String>, what: Asking) -> Self {
        Msg::Ask(Box::new((node.into(), what)))
    }
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::Sort(sort) => state.sort = sort,
        Msg::Kind(kind) => state.kind = kind,
        Msg::Filter(filter) => state.filter = filter,
        Msg::Ask(asked) => {
            state.asking = Some(*asked);
            state.typed.clear();
        }
        Msg::EmptyFirst(on) => {
            if let Some((_, Asking::Reboot { empty_first })) = &mut state.asking {
                *empty_first = on;
            }
        }
        Msg::Typed(typed) => state.typed = typed,
        Msg::No => {
            state.asking = None;
            state.typed.clear();
        }
        Msg::Yes => {
            let Some((node, what)) = state.asking.take() else {
                return;
            };
            match what {
                Asking::Reboot { empty_first } => cx.send(Cmd::Reboot { node, empty_first }),
                Asking::Empty => cx.send(Cmd::Empty { node }),
                Asking::Remove => {
                    state.removing = Some(node.clone());
                    cx.send(Cmd::Remove { node });
                }
                Asking::GiveUp => cx.send(Cmd::GiveUpOn { node }),
                Asking::CleanUp(kind) => cx.send(Cmd::CleanUp { node, kind }),
                Asking::DeleteVolume(volume) => {
                    if state.typed.trim() == volume {
                        cx.send(Cmd::DeleteVolume { node, volume });
                    } else {
                        // Not confirmed: the question stays open.
                        state.asking = Some((node, Asking::DeleteVolume(volume)));
                        return;
                    }
                }
            }
            state.typed.clear();
        }
        Msg::Close { node } => cx.send(Cmd::Close { node }),
        Msg::Open { node } => cx.send(Cmd::Open { node }),
        Msg::StartService(which) => {
            let (node, service) = *which;
            cx.send(Cmd::StartService { node, service });
        }
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, cx: &mut Cx) {
    if let Command::Nodes(Cmd::Remove { node }) = command
        && state.removing.as_deref() == Some(node.as_str())
    {
        state.removing = None;
        if outcome.is_ok() {
            cx.go(Route::Admin(AdminTab::Nodes));
        }
    }
}

// ---- pieces the list of servers shares ----

pub fn state_chip(state: NodeState) -> Chip {
    match state {
        NodeState::Ready => Chip::new(Tone::Good, "Ready"),
        NodeState::Cordoned => Chip::new(Tone::Info, "Takes nothing new"),
        NodeState::Draining => Chip::new(Tone::Info, "Being emptied"),
        NodeState::Rebooting { .. } => Chip::new(Tone::Warn, "Rebooting"),
        NodeState::NotReporting { .. } => Chip::new(Tone::Warn, "Not reporting"),
    }
}

/// The version of Havn itself, which every agent should match.
pub fn wanted_agent<'a>(v: &View<'a>) -> Option<&'a str> {
    v.data
        .cluster
        .nodes
        .iter()
        .find(|node| node.control_plane)
        .map(|node| node.agent_version.as_str())
}

/// A few names, then how many more.
fn listed(mut names: Vec<String>) -> String {
    const MOST: usize = 6;
    let more = names.len().saturating_sub(MOST);
    names.truncate(MOST);
    match (names.is_empty(), more) {
        (true, _) => "nothing".to_owned(),
        (false, 0) => names.join(", "),
        (false, more) => format!("{} and {more} more", names.join(", ")),
    }
}

/// What would move where, and what cannot, as two facts.
fn moves_facts(moves: &[Move], goes: &str, stays: &str, stays_means: &str) -> Vec<(String, Text)> {
    let going: Vec<String> = moves
        .iter()
        .filter_map(|m| m.to.as_ref().map(|to| format!("{} to {to}", m.container)))
        .collect();
    let staying: Vec<&Move> = moves.iter().filter(|m| m.to.is_none()).collect();
    let mut out = vec![(
        goes.to_owned(),
        if going.is_empty() {
            Text::new().muted("Nothing: no container here has another server to go to.")
        } else {
            text(format!("{}: {}.", going.len(), listed(going)))
        },
    )];
    if !staying.is_empty() {
        let reasons = listed(
            staying
                .iter()
                .map(|m| format!("{} ({})", m.container, m.why_not))
                .collect(),
        );
        out.push((
            stays.to_owned(),
            Text::new()
                .toned(Tone::Warn, format!("{}: ", staying.len()))
                .and(format!("{reasons}. {stays_means}")),
        ));
    }
    out
}

/// What starting its containers elsewhere cannot do while a server is silent.
fn images_there(node: &Node) -> (String, Text) {
    (
        "Images Havn built".to_owned(),
        text(format!(
            "One that only {} has cannot be fetched from it now. Its app starts elsewhere once it is deployed again, which builds it anew.",
            node.name
        )),
    )
}

/// What of `node` is not moved: its databases, and the volumes of apps.
fn staying(node: &Node, v: &View) -> Option<Text> {
    let stays = v.data.stays_on(&node.name);
    (!stays.is_empty()).then(|| text(format!("{}.", crate::format::capitalised(&listed(stays)))))
}

pub fn empty_dialog(node: &Node, yes: Button, cancel: Button, v: &View) -> Dialog {
    let detail = v.data.nodes.detail(&node.name);
    let moves = detail.map_or(&[][..], |detail| detail.moves.as_slice());
    let mut lines = moves_facts(moves, "Moves", "Cannot move", "They keep running here.");
    if let Some(stays) = staying(node, v) {
        lines.push((
            "Stays as it is".to_owned(),
            stays.and(" Havn does not move databases and volumes."),
        ));
    }
    lines.push((
        "How".to_owned(),
        text("A few at a time. The replacement of each starts on another server first, and the container stops once that has stayed up, so apps go on answering. For some seconds both run, those of background processes too."),
    ));
    lines.push((
        "Afterwards".to_owned(),
        text("The server takes nothing new until you place containers here again."),
    ));
    Dialog {
        title: format!("Move containers off {}?", node.name),
        body: vec![facts(lines)],
        confirm: yes,
        cancel,
    }
}

pub fn remove_dialog(node: &Node, yes: Button, cancel: Button, v: &View) -> Dialog {
    let detail = v.data.nodes.detail(&node.name);
    let moves = detail.map_or(&[][..], |detail| detail.moves.as_slice());
    let mut lines = moves_facts(
        moves,
        "Started elsewhere",
        "Fits nowhere else",
        "These stop, and start again only when a server has room.",
    );
    if let Some(stays) = staying(node, v) {
        lines.push((
            "No longer reachable".to_owned(),
            stays.and(" The data stays on the disks of this server, but Havn can no longer use it or back it up, and databases stop. Back them up first."),
        ));
    }
    if node.state.is_reporting() {
        lines.push((
            "How".to_owned(),
            text("As when moving containers away: a few at a time, each replacement first. The server leaves once that is done and nothing under way needs it, such as a deploy whose image it built. Until then, placing containers here again calls it off."),
        ));
        lines.push((
            "Images Havn built".to_owned(),
            text(format!("One that only {} has is gone with it. An app that is stopped, or that fits nowhere else, then starts again only once it is deployed again, which builds it anew, and no app can be rolled back to a release with such an image.", node.name)),
        ));
    }
    if !node.state.is_reporting() {
        lines.push(images_there(node));
        lines.push((
            "Because it is silent".to_owned(),
            Text::new().toned(Tone::Warn, "Havn cannot tell it to stop. ").and("If the server is still alive, shut it down yourself, or two copies of its containers run."),
        ));
    }
    lines.push((
        "To undo".to_owned(),
        text("Join the server again with a new join token, under the same name. Its databases and volumes are found again if they are still on its disks: Havn looks first, and makes nothing in place of what is not there. Containers are placed anew."),
    ));
    Dialog {
        title: format!("Remove {} from the cluster?", node.name),
        body: vec![facts(lines)],
        confirm: yes,
        cancel,
    }
}

/// Why the server must be left alone for now, when a deploy is starting
/// or stopping containers on it.
pub fn mid_deploy(node: &Node, v: &View) -> Option<String> {
    v.data.cluster.on_node(&node.name).find_map(|container| {
        v.data
            .active_deploy(&container.app)
            .filter(|deploy| deploy.state != DeployState::Queued)
            .map(|_| format!("A deploy of {} is using this server right now. Wait for it, or cancel it first.", container.app))
    })
}

/// Whether the server is taken out as soon as it is empty.
pub fn is_leaving(node: &Node, v: &View) -> bool {
    let emptying = v.data.nodes.emptying(&node.name);
    emptying.is_some_and(|emptying| emptying.then_remove.is_some())
}

/// Why the server cannot be removed, when it cannot.
pub fn cannot_remove(node: &Node, v: &View) -> Option<String> {
    if let Some(deploying) = mid_deploy(node, v) {
        return Some(deploying);
    }
    if node.control_plane {
        Some(format!(
            "{} runs Havn itself. To move Havn, restore a backup of it on another server.",
            node.name
        ))
    } else if v.data.nodes.reboots.contains(&node.name) {
        Some("It is being rebooted. Wait until it is back.".to_owned())
    } else if is_leaving(node, v) && node.state.is_reporting() {
        Some("It is being emptied, and removed after that.".to_owned())
    } else if v.data.went_quiet(node) {
        Some("It stopped reporting a moment ago and may be back at once. It can be removed once it has been silent for a minute.".to_owned())
    } else {
        None
    }
}

/// Why its containers cannot be moved away, when they cannot.
pub fn cannot_empty(node: &Node, v: &View) -> Option<String> {
    if !node.state.is_reporting() {
        Some("It is not reporting, so it cannot be told to let go of anything.".to_owned())
    } else if node.state == NodeState::Draining {
        Some("It is already being emptied.".to_owned())
    } else if v.data.cluster.nodes.len() < 2 {
        Some("There is no other server to move them to.".to_owned())
    } else if v.data.cluster.on_node(&node.name).next().is_none() {
        Some("Nothing runs here.".to_owned())
    } else if v.data.nodes.detail(&node.name).is_some_and(|detail| {
        !detail.moves.is_empty() && detail.moves.iter().all(|m| m.to.is_none())
    }) {
        Some(
            "Nothing that runs here fits on another server, so there is nothing to move."
                .to_owned(),
        )
    } else {
        mid_deploy(node, v)
    }
}

/// The button that closes or opens a server for new containers.
pub fn placing_button(node: &Node, close: Button, open: Button, v: &View) -> Button {
    let sending = v.sending(|command| {
        matches!(command, Command::Nodes(Cmd::Close { node: n } | Cmd::Open { node: n }) if *n == node.name)
    });
    let rebooting = v.data.nodes.reboots.contains(&node.name);
    match node.state {
        NodeState::Cordoned | NodeState::Draining => open.busy_if(sending).unless(
            rebooting,
            "It is being rebooted. It opens again once it is back.",
        ),
        NodeState::Rebooting { .. } => close.unless(
            true,
            "It is rebooting; nothing is placed here until it is back.",
        ),
        _ => close.busy_if(sending).unless(
            !node.state.is_reporting(),
            "It is not reporting; nothing is placed here anyway.",
        ),
    }
}

// ---- the page ----

pub fn view(state: &State, name: &str, v: &View) -> Page {
    let data = v.data;
    let Some(node) = data.node(name) else {
        return super::missing("server", name, ("Servers", Route::Admin(AdminTab::Nodes)));
    };
    let detail = data.nodes.detail(name);
    let containers: Vec<&Container> = data.cluster.on_node(name).collect();
    // What the server last said, and whether that is current.
    let stale = node.state.silent_since();
    let silent = matches!(node.state, NodeState::NotReporting { .. });
    let reboot_under_way = data.nodes.reboots.iter().any(|node| node == name);
    let ask = |what: Asking| Msg::ask(name.to_owned(), what);

    let mut page = Page::new(name)
        .crumb("Fleet", Route::Fleet)
        .status(state_chip(node.state))
        .summary(format!(
            "{}, {} cores, {} of memory.{}",
            match &node.os {
                crate::data::cluster::Os::Linux { distro, .. } => distro.clone(),
                crate::data::cluster::Os::Windows { version, .. } => version.clone(),
            },
            node.cores,
            format::bytes(node.memory),
            if node.control_plane { " Havn itself runs here." } else { "" }
        ))
        .action(
            Button::new("Reboot", ask(Asking::Reboot { empty_first: false }))
                .unless(v.data.capabilities.server, "Use the host console to reboot this server.")
                .unless(silent, "It is not reporting, so it cannot be told to reboot. Use the console of whoever hosts it.")
                .unless(reboot_under_way, "A reboot is already under way.")
                .blocked_by(mid_deploy(node, v)),
        )
        .action(placing_button(
            node,
            Button::send("Stop placing containers here", Msg::Close { node: name.to_owned() }),
            Button::send("Place containers here again", Msg::Open { node: name.to_owned() }),
            v,
        ))
        .action(
            Button::new("Move containers away", ask(Asking::Empty))
                .blocked_by(cannot_empty(node, v))
                .unless(reboot_under_way, "A reboot is under way."),
        );

    for notice in notices(node, detail, &containers, v) {
        page = page.notice(notice);
    }

    let mut wide = Vec::new();
    if silent {
        wide.push(affected(node, &containers, v));
        wide.push(options(node, detail, v));
    }
    if let Some(detail) = detail {
        wide.push(cores(node, detail, &containers, stale, v));
        wide.push(programs(state, node, detail, &containers, stale, v));
    } else {
        wide.push(
            Empty::new(
                "No details yet",
                text("The agent on this server has not sent its hardware, services and programs yet. They appear within a few seconds of it reporting."),
            )
            .into(),
        );
    }

    let mut side = Vec::new();
    if let Some(detail) = detail {
        // This version of the server does not read them, which the hardware
        // card says.
        if !(v.data.capabilities.server && detail.services.is_empty()) {
            side.push(services(node, detail, stale, v));
        }
        side.push(temperatures(node, detail));
        side.push(disks(node, detail, stale, v));
        side.push(hardware(detail, v));
        side.push(history(detail, v));
    }
    side.push(taking_out(node, v));

    page.with(tiles(node, detail, &containers, stale, v))
        .with(Block::Columns { wide, side })
        .dialog(dialog(state, node, detail, &containers, v))
}

/// Memory its containers hold, those of databases among them.
fn held_memory(node: &Node, containers: &[&Container], v: &View) -> f64 {
    containers
        .iter()
        .filter_map(|container| container.memory.last())
        .sum::<f64>()
        + v.data.databases.used_on(&node.name) as f64
}

/// Days until the disk is full at the rate it fills now, if that is soon.
/// Said the way the alert about it says it.
fn days_left(node: &Node, detail: &Detail) -> Option<String> {
    let days = node.days_until_full(detail.fills_per_day)?;
    (days < 60.0).then(|| format!("{:.0}", days.max(1.0)))
}

fn tiles(
    node: &Node,
    detail: Option<&Detail>,
    containers: &[&Container],
    stale: Option<Timestamp>,
    v: &View,
) -> Block {
    let cpu = node.cpu.last().unwrap_or(0.0);
    let memory = held_memory(node, containers, v) + node.host_memory.bytes() as f64;
    let unknown = containers
        .iter()
        .filter(|c| c.state == ContainerState::Unknown)
        .count();
    let tone = |ratio: f64| {
        if stale.is_some() {
            Tone::Quiet
        } else {
            Pressure::of(Some(ratio)).tone()
        }
    };
    let as_of = stale.map(|since| Text::new().muted(format!("as of {}", v.clock().time(since))));
    let with_age = |tile: Tile| match &as_of {
        Some(age) => tile.note(age.clone()),
        None => tile,
    };

    let mut disk = Tile::new(
        "Disk",
        format!(
            "{} of {}",
            format::bytes(node.disk_used),
            format::bytes(node.disk)
        ),
    )
    .tone(tone(
        node.disk_used.bytes() as f64 / node.disk.bytes().max(1) as f64,
    ));
    if let Some(days) = detail.and_then(|detail| days_left(node, detail)) {
        disk = disk.note(Text::new().toned(Tone::Warn, format!("full in about {days} days")));
    }
    let mut running = Tile::new("Containers", containers.len().to_string());
    if unknown > 0 {
        running = running
            .note(Text::new().toned(Tone::Warn, format!("{unknown} unknown")))
            .tone(Tone::Warn);
    }
    let last = match (stale, detail) {
        (Some(since), _) => Tile::new("Last heard from", v.at(since))
            .tone(Tone::Warn)
            .note(Text::new().muted(v.ago(since))),
        (None, Some(detail)) => Tile::new(
            "Running for",
            clock::span(v.now().duration_since(detail.booted).as_secs()),
        ),
        (None, None) => Tile::new("Running for", format::MISSING),
    };
    Block::Tiles(vec![
        with_age(
            Tile::new(
                "CPU",
                format!("{} of {} cores", format::cores(cpu), node.cores),
            )
            .tone(tone(cpu / f64::from(node.cores.max(1)))),
        ),
        with_age(
            Tile::new(
                "Memory",
                format!(
                    "{} of {}",
                    format::bytes(ByteSize(memory as u64)),
                    format::bytes(node.memory)
                ),
            )
            .tone(tone(memory / node.memory.bytes().max(1) as f64)),
        ),
        disk,
        running,
        last,
    ])
}

fn notices(
    node: &Node,
    detail: Option<&Detail>,
    containers: &[&Container],
    v: &View,
) -> Vec<Notice> {
    let name = node.name.as_str();
    let mut out = Vec::new();
    match node.state {
        NodeState::NotReporting { since } => out.push(Notice::new(
            Tone::Warn,
            Text::new()
                .toned(Tone::Warn, format!("{name} has not reported since {} ({}). ", v.at(since), v.ago(since)))
                .and("Whether its containers still run is not known, so they show as unknown. Figures on this page are the last it sent."),
        )),
        NodeState::Rebooting { since } => out.push(Notice::new(
            Tone::Info,
            format!("{name} went down for a reboot at {} and is back within about half a minute. What it ran starts again when it is.", v.clock().time_s(since)),
        )),
        NodeState::Draining => {
            let moves = detail.map_or(&[][..], |detail| detail.moves.as_slice());
            let under_way = v.data.nodes.emptying(name).map_or(0, |e| e.moving.len());
            let left = moves.iter().filter(|m| m.to.is_some()).count() + under_way;
            let stuck = moves.iter().filter(|m| m.to.is_none()).count();
            let leaves = is_leaving(node, v);
            let still = if left == 1 { "container" } else { "containers" };
            let mut words = format!("{name} is being emptied: {left} {still} still to move");
            if stuck > 0 {
                let then = match (leaves, stuck) {
                    (true, 1) => "stops at the end",
                    (true, _) => "stop at the end",
                    (false, 1) => "stays",
                    (false, _) => "stay",
                };
                words.push_str(&format!(", {stuck} that cannot move {then}"));
            }
            words.push('.');
            if leaves {
                words.push_str(" It is removed after that, once nothing under way needs it. Placing containers here again calls that off.");
            }
            out.push(Notice::new(Tone::Info, words));
        }
        NodeState::Cordoned => out.push(Notice::new(
            Tone::Info,
            format!("{name} takes no new containers. What runs here keeps running."),
        )),
        NodeState::Ready => {}
    }
    let behind = |wanted: &&str| agent_age(&node.agent_version, wanted) != AgentAge::Current;
    if let Some(wanted) = wanted_agent(v).filter(behind) {
        let versions = format!("Its agent is {}; Havn is {wanted}. ", node.agent_version);
        let mut words = Text::new().toned(Tone::Warn, versions).and(MIXED);
        // Only the simulation updates the agents of other servers itself.
        let by_hand = v.data.capabilities.server;
        if by_hand {
            words = words
                .and(format!(" To update it, run the installer of {wanted} on {name}, in the folder of the unpacked archive: "))
                .mono("sudo ./install.sh")
                .and(". What runs there goes on meanwhile.");
        }
        let mut notice = Notice::new(Tone::Warn, words);
        if !by_hand {
            notice = notice.action(Button::go("Open updates", Route::Admin(AdminTab::System)));
        }
        out.push(notice);
    }
    let Some(detail) = detail else { return out };
    if let Some(updates) = &detail.updates {
        out.push(Notice::new(
            Tone::Warn,
            Text::new()
                .toned(
                    Tone::Warn,
                    format!("{} Windows updates wait for a reboot. ", updates.waiting),
                )
                .and(format!(
                    "Planned for {}. Rebooting earlier installs them then.",
                    updates.window
                )),
        ));
    }
    if let Some(days) = days_left(node, detail) {
        let images = detail.leftover(Junk::Images).map(Leftover::size);
        let mut words = Text::new()
            .toned(
                Tone::Warn,
                format!("The disk is full in about {days} days. "),
            )
            .and(format!(
                "It fills by {} a day.",
                format::bytes(detail.fills_per_day)
            ));
        if let Some(images) = images.filter(|size| size.bytes() > 0) {
            words = words.and(format!(
                " {} of unused images can be removed under Disks.",
                format::bytes(images)
            ));
        }
        out.push(Notice::new(Tone::Warn, words));
    }
    if let Some(hot) = detail
        .temperatures
        .iter()
        .find(|sensor| sensor.celsius >= sensor.limit - 10.0)
    {
        out.push(Notice::new(
            Tone::Bad,
            Text::new().toned(Tone::Bad, format!("{} is at {:.0} °C. ", hot.sensor, hot.celsius)).and(format!(
                "At {:.0} °C the hardware slows itself down to cool. Check the fans and the room; moving containers away lowers the load.",
                hot.limit
            )),
        ));
    }
    if node.state.is_reporting() {
        out.extend(hogs(node, detail, containers));
    }
    out
}

/// Whatever takes far more than its share, so it is seen without sorting.
fn hogs(node: &Node, detail: &Detail, containers: &[&Container]) -> Vec<Notice> {
    let mut out = Vec::new();
    let threshold = (f64::from(node.cores) * 0.1).max(1.0);
    for process in detail
        .processes
        .iter()
        .filter(|process| process.cpu >= threshold)
    {
        out.push(Notice::new(
            Tone::Warn,
            Text::new()
                .mono(process.name.clone())
                .toned(Tone::Warn, format!(" uses {} of the {} cores. ", format::cores(process.cpu), node.cores))
                .and("It is a program of the server itself, not a container, so Havn did not start it and cannot stop it. It is listed under What runs here with its command line."),
        ));
    }
    let mut pressed: Vec<&&Container> = containers
        .iter()
        .filter(|c| {
            c.state == ContainerState::Running
                && (c.cpu_ratio().unwrap_or(0.0) >= 0.85 || c.memory_ratio().unwrap_or(0.0) >= 0.90)
        })
        .collect();
    pressed.sort_by(|a, b| a.id.cmp(&b.id));
    for container in pressed.into_iter().take(3) {
        let (cpu, memory) = (
            container.cpu_ratio().unwrap_or(0.0),
            container.memory_ratio().unwrap_or(0.0),
        );
        let what = if memory >= 0.90 {
            format!(" holds {} of its memory limit", format::percent(memory))
        } else {
            format!(" runs at {} of its CPU limit", format::percent(cpu))
        };
        let restarts = if container.restarts > 0 {
            format!(" It has restarted {} times.", container.restarts)
        } else {
            String::new()
        };
        out.push(
            Notice::new(
                Tone::Warn,
                Text::new()
                    .mono(container.id.clone())
                    .toned(Tone::Warn, format!("{what}."))
                    .and(restarts),
            )
            .action(Button::go(
                "Open the container",
                Route::Container(container.id.clone()),
            )),
        );
    }
    out
}

fn cores(
    node: &Node,
    detail: &Detail,
    containers: &[&Container],
    stale: Option<Timestamp>,
    v: &View,
) -> Block {
    let bars = detail
        .cores
        .iter()
        .enumerate()
        .map(|(index, share)| Meter {
            ratio: *share,
            label: format!("Core {}: {}", index + 1, format::percent(*share)),
            tone: if stale.is_some() {
                Tone::Quiet
            } else {
                Pressure::of(Some(*share)).tone()
            },
        })
        .collect();
    // Memory, split by who holds it.
    let total = node.memory.bytes().max(1) as f64;
    let held = held_memory(node, containers, v);
    let own = node.host_memory.bytes() as f64;
    let free = (total - held - own).max(0.0);
    let size = |bytes: f64| format::bytes(ByteSize(bytes as u64));
    Card::new("Cores and memory")
        .aside(Text::new().muted(format!("{} cores, each from idle to flat out", node.cores)))
        .with(Block::Bars(Bars {
            label: "Use of each core".to_owned(),
            bars,
        }))
        .with(Block::Meter(Meter {
            ratio: (held + own) / total,
            label: format!(
                "Memory: containers hold {}, the server itself and its services {}, {} is free",
                size(held),
                size(own),
                size(free)
            ),
            tone: if stale.is_some() {
                Tone::Quiet
            } else {
                Pressure::of(Some((held + own) / total)).tone()
            },
        }))
        .into()
}

/// One line of the list of what runs here.
struct Program {
    key: String,
    name: Text,
    what: String,
    cpu: f64,
    cpu_cell: crate::kit::Cell,
    memory: f64,
    memory_cell: crate::kit::Cell,
    since: Timestamp,
    sort_name: String,
}

fn programs(
    state: &State,
    node: &Node,
    detail: &Detail,
    containers: &[&Container],
    stale: Option<Timestamp>,
    v: &View,
) -> Block {
    let mut all: Vec<Program> = Vec::new();
    if state.kind != Kind::Containers {
        all.extend(detail.processes.iter().map(|process| {
            Program {
                key: format!("pid-{}", process.pid),
                name: Text::new()
                    .mono(process.name.clone())
                    .muted(format!("  {}", process.user)),
                what: process.what.clone(),
                cpu: process.cpu,
                cpu_cell: text(format!("{} cores", format::cores(process.cpu))).into(),
                memory: process.memory.bytes() as f64,
                memory_cell: text(format::bytes(process.memory)).into(),
                since: process.since,
                sort_name: process.name.to_lowercase(),
            }
        }));
    }
    if state.kind != Kind::Host {
        all.extend(containers.iter().map(|c| {
            let known = c.state != ContainerState::Unknown && stale.is_none();
            let tone = |ratio| {
                if known {
                    Pressure::of(ratio).tone()
                } else {
                    Tone::Quiet
                }
            };
            let (cpu, memory) = (c.cpu.last().unwrap_or(0.0), c.memory.last().unwrap_or(0.0));
            Program {
                key: c.id.clone(),
                name: Text::new().link(c.id.clone(), Route::Container(c.id.clone())),
                what: format!("Container of {}, {}", c.app, c.state.label()),
                cpu,
                cpu_cell: Meter {
                    ratio: c.cpu_ratio().unwrap_or(0.0),
                    label: format!("{} of {}", format::cores(cpu), format::cores(c.cpu_limit)),
                    tone: tone(c.cpu_ratio()),
                }
                .into(),
                memory,
                memory_cell: Meter {
                    ratio: c.memory_ratio().unwrap_or(0.0),
                    label: format!(
                        "{} of {}",
                        format::bytes(ByteSize(memory as u64)),
                        format::bytes(c.memory_limit)
                    ),
                    tone: tone(c.memory_ratio()),
                }
                .into(),
                since: c.started,
                sort_name: c.id.to_lowercase(),
            }
        }));
    }
    let needle = state.filter.trim().to_lowercase();
    all.retain(|program| {
        needle.is_empty()
            || program.sort_name.contains(&needle)
            || program.what.to_lowercase().contains(&needle)
    });
    match state.sort {
        Sort::Cpu => all.sort_by(|a, b| {
            b.cpu
                .total_cmp(&a.cpu)
                .then_with(|| a.sort_name.cmp(&b.sort_name))
        }),
        Sort::Memory => all.sort_by(|a, b| {
            b.memory
                .total_cmp(&a.memory)
                .then_with(|| a.sort_name.cmp(&b.sort_name))
        }),
        Sort::Name => all.sort_by(|a, b| a.sort_name.cmp(&b.sort_name)),
    }
    const SHOWN: usize = 100;
    let total = all.len();
    let rows = all.into_iter().take(SHOWN).map(|program| {
        Row::new(program.key)
            .cell(program.name)
            .cell(Text::new().muted(program.what))
            .cell(program.cpu_cell)
            .cell(program.memory_cell)
            .cell(v.at(program.since))
            .tone(if stale.is_some() {
                Tone::Quiet
            } else {
                Tone::Plain
            })
    });
    let mut table = Table::new(["Program", "What", "CPU", "Memory", "Since"])
        .rows(rows)
        .empty(
            Empty::new(
                "Nothing matches",
                if needle.is_empty() {
                    text("Nothing of this kind runs here.")
                } else {
                    Text::new()
                        .and("Nothing here is called ")
                        .mono(state.filter.trim())
                        .and(".")
                },
            )
            .action(Button::new("Show everything", Msg::Filter(String::new()))),
        );
    if total > SHOWN {
        table = table.foot(Notice::new(
            Tone::Plain,
            format!("Showing the first {SHOWN} of {total} in this order. The filter looks at all of them."),
        ));
    }

    Card::new("What runs here")
        .aside(Text::new().muted(match stale {
            Some(since) => format!("As the server last reported, at {}", v.clock().time(since)),
            None => "Containers and the server's own programs, live".to_owned(),
        }))
        .with(Field::new("Filter", state.filter.clone(), |typed| Msg::Filter(typed).into())
                    .kind(FieldKind::Search)
                    .placeholder("A program, a container or an app"))
        .with(
            Choice::new("Show")
                .option("Everything", state.kind == Kind::All, Msg::Kind(Kind::All))
                .option("Containers", state.kind == Kind::Containers, Msg::Kind(Kind::Containers))
                .option("The server's own", state.kind == Kind::Host, Msg::Kind(Kind::Host)),
        )
        .with(
            Choice::new("Order by")
                .option("CPU", state.sort == Sort::Cpu, Msg::Sort(Sort::Cpu))
                .option("Memory", state.sort == Sort::Memory, Msg::Sort(Sort::Memory))
                .option("Name", state.sort == Sort::Name, Msg::Sort(Sort::Name)),
        )
        .with(table)
        .with(Text::new().muted(format!(
            "The server's own programs are shown to be looked at. Havn starts and stops containers; it does not sign in to {} for you.",
            node.name
        )))
        .into()
}

fn services(node: &Node, detail: &Detail, stale: Option<Timestamp>, v: &View) -> Block {
    let rows = detail.services.iter().map(|service| {
        let (chip, action) = match &service.state {
            ServiceState::Running => (Chip::new(if stale.is_some() { Tone::Quiet } else { Tone::Good }, "running"), Vec::new()),
            ServiceState::Failed(_) => {
                let start = Msg::StartService(Box::new((node.name.clone(), service.name.clone())));
                let sending = v.sending(|command| {
                    matches!(command, Command::Nodes(Cmd::StartService { node: n, service: s }) if *n == node.name && *s == service.name)
                });
                (
                    Chip::new(Tone::Bad, "failed"),
                    vec![Button::send("Start again", start).busy_if(sending).unless(v.data.capabilities.server, "Use the host console to start services.").unless(stale.is_some(), "The server is not reporting, so its services cannot be started from here.")],
                )
            }
        };
        let mut lines = vec![Text::new().mono(service.name.clone()), Text::new().muted(service.what.clone())];
        if let ServiceState::Failed(why) = &service.state {
            lines.push(Text::new().toned(Tone::Bad, format!("Since {}: ", v.at(service.since))).and(why.clone()));
        }
        Row::new(service.name.clone()).cell(crate::kit::Cell::Lines(lines)).cell(chip).cell(action)
    });
    Card::new("System services")
        .aside(Text::new().muted(if node.os.is_windows() {
            "Windows services"
        } else {
            "systemd units"
        }))
        .with(
            Table::new(["Service", "State", ""])
                .rows(rows)
                .empty(Empty::new(
                    "No services reported",
                    text("The agent has not listed any."),
                )),
        )
        .into()
}

fn temperatures(node: &Node, detail: &Detail) -> Block {
    let card = Card::new("Temperatures");
    if detail.temperatures.is_empty() {
        return card
            .with(text(if node.os.is_windows() {
                "Windows does not let the agent read temperature sensors. Use the server's own management board for those."
            } else {
                "This server has no sensors the agent can read."
            }))
            .into();
    }
    card.with_all(detail.temperatures.iter().map(|sensor| {
        let ratio = sensor.celsius / sensor.limit.max(1.0);
        Block::Meter(Meter {
            ratio,
            label: format!(
                "{}: {:.0} °C, limit {:.0} °C",
                sensor.sensor, sensor.celsius, sensor.limit
            ),
            tone: if sensor.celsius >= sensor.limit - 10.0 {
                Tone::Bad
            } else {
                Tone::Plain
            },
        })
    }))
    .into()
}

fn disks(node: &Node, detail: &Detail, stale: Option<Timestamp>, v: &View) -> Block {
    let name = node.name.clone();
    let off = stale.is_some();
    let why_off = "The server is not reporting, so nothing can be removed there now.";
    let mut card = Card::new("Disks").with_all(detail.disks.iter().map(|disk| {
        let ratio = disk.used.bytes() as f64 / disk.size.bytes().max(1) as f64;
        Block::Meter(Meter {
            ratio,
            label: format!(
                "{} ({}): {} of {}",
                disk.mount,
                disk.what,
                format::bytes(disk.used),
                format::bytes(disk.size)
            ),
            tone: if off {
                Tone::Quiet
            } else {
                Pressure::of(Some(ratio)).tone()
            },
        })
    }));

    let leftovers = detail.leftovers.iter().map(|leftover| {
        let size = leftover.size();
        let sending = v.sending(|command| {
            matches!(command, Command::Nodes(Cmd::CleanUp { node: n, kind }) if *n == name && *kind == leftover.kind)
        });
        Row::new(leftover.kind.label())
            .cell(leftover.kind.label())
            .cell(if size.bytes() == 0 { Text::new().muted("none") } else { text(format::bytes(size)) })
            .cell(
                Button::new(
                    "See and remove",
                    Msg::ask(name.clone(), Asking::CleanUp(leftover.kind)),
                )
                .busy_if(sending)
                .unless(size.bytes() == 0, "There is nothing of this kind to remove.")
                .unless(off, why_off),
            )
    });
    card = card
        .with(Text::new().strong("Space that can be given back"))
        .with(
            Text::new()
                .muted(format!("{} ", v.data.nodes.cleaning.says()))
                .link("Change this", Route::Admin(AdminTab::Nodes)),
        )
        .with(
            Table::new(["What", "Size", ""])
                .numbers(&[1])
                .rows(leftovers)
                .empty(Empty::new(
                    "Nothing reported",
                    text("The agent has not listed what could be removed."),
                )),
        );

    let volumes = detail.volumes.iter().map(|volume| {
        Row::new(volume.name.clone())
            .cell(crate::kit::Cell::Lines(vec![
                Text::new().mono(volume.name.clone()),
                Text::new().muted(format!(
                    "{}. Last used {}.",
                    volume.what,
                    v.ago(volume.last_used)
                )),
            ]))
            .cell(
                volume
                    .size
                    .map_or("not measured yet".to_owned(), format::bytes),
            )
            .cell(
                Button::new(
                    "Delete",
                    Msg::ask(name.clone(), Asking::DeleteVolume(volume.name.clone())),
                )
                .danger()
                .unless(off, why_off),
            )
    });
    card = card.with(Text::new().strong("Volumes nothing uses"));
    for gone in &v.data.config.deleted_volumes {
        if let Some(why) = &gone.failed
            && gone.volume.node == name
        {
            let kept = still_there(&gone.volume.name, why);
            card = card.with(Notice::new(
                Tone::Warn,
                format!("Volume of {}: {kept}", gone.app),
            ));
        }
    }
    card.with(
        Table::new(["Volume", "Size", ""]).numbers(&[1]).rows(volumes).empty(Empty::new(
            "None",
            text("Every volume on this server is used by a container or belongs to an app. A volume holds data, so it is never removed by cleaning up, only by name."),
        )),
    )
    .into()
}

fn hardware(detail: &Detail, v: &View) -> Block {
    let mut lines: Vec<(String, Text)> = detail
        .hardware
        .iter()
        .map(|(what, value)| (what.clone(), text(value.clone())))
        .collect();
    lines.push(("Started".to_owned(), text(v.at(detail.booted))));
    Card::new("Hardware and system").with(facts(lines)).into()
}

fn history(detail: &Detail, v: &View) -> Block {
    let rows = detail.log.iter().enumerate().map(|(index, happened)| {
        Row::new(index.to_string())
            .cell(v.at(happened.at))
            .cell(happened.text.clone())
    });
    Card::new("What happened here")
        .with(Table::new(["When", "What"]).rows(rows).empty(Empty::new(
            "Nothing yet",
            text("Reboots, emptying, cleaning up and silences are listed here."),
        )))
        .into()
}

fn taking_out(node: &Node, v: &View) -> Block {
    let refusal = cannot_remove(node, v);
    Card::new("Taking it out")
        .tone(Tone::Bad)
        .with(text("Removing a server takes it out of the cluster for good. What it runs moves to the others first, where there is room."))
        .with(vec![
            Button::new(
                "Remove from the cluster",
                Msg::ask(node.name.clone(), Asking::Remove),
            )
            .danger()
            .blocked_by(refusal),
        ])
        .into()
}

/// For a silent server: which apps it touches, and how badly.
fn affected(node: &Node, containers: &[&Container], v: &View) -> Block {
    let mut apps: Vec<&str> = containers.iter().map(|c| c.app.as_str()).collect();
    apps.sort_unstable();
    apps.dedup();
    let rows = apps.into_iter().map(|app| {
        let here = containers.iter().filter(|c| c.app == app).count();
        let elsewhere = v
            .data
            .cluster
            .of_app(app)
            .filter(|c| c.node != node.name && c.state == ContainerState::Running)
            .count();
        Row::new(app)
            // An app deleted meanwhile has no page to link to.
            .cell(if v.data.app(app).is_some() {
                Text::new().link(app, Route::app(app))
            } else {
                Text::new().mono(app).muted("  deleted")
            })
            .cell(format!("{here} here"))
            .cell(format!("{elsewhere} running elsewhere"))
            .cell(if elsewhere > 0 {
                Chip::new(Tone::Good, "Still answers from other servers")
            } else {
                Chip::new(Tone::Warn, "Unknown: every replica is here")
            })
    });
    Card::new("What this touches")
        .aside(Text::new().muted("An app counts as unknown, not as stopped, until the server reports or a visitor gets an error"))
        .with(Table::new(["App", "Here", "Elsewhere", "So"]).rows(rows).empty(Empty::new(
            "No app is touched",
            text("Nothing ran on this server when it went silent."),
        )))
        .into()
}

/// For a silent server: what can be done, what cannot, and what follows.
fn options(node: &Node, detail: Option<&Detail>, v: &View) -> Block {
    let name = node.name.as_str();
    let moves = detail.map_or(&[][..], |detail| detail.moves.as_slice());
    let movable = moves.iter().filter(|m| m.to.is_some()).count();
    let sending = v.sending(
        |command| matches!(command, Command::Nodes(Cmd::GiveUpOn { node: n }) if n == name),
    );
    let going_on = v.data.work.going_on(name);
    let mut lines = vec![
        (
            "Wait",
            text(
                "A server that comes back within a few minutes picks up where it was. Nothing is lost by waiting; apps with every replica here stay unknown meanwhile.",
            ),
        ),
        (
            "Start elsewhere",
            text(format!(
                "{movable} of the {} containers it ran fit on other servers and can be started there now.",
                moves.len()
            )),
        ),
    ];
    if going_on > 0 {
        lines.push((
            "Runs and commands",
            text(format!("Under way there: {going_on}. What waits for one goes on waiting. Starting elsewhere ends that: they count as lost, and later ones can start.")),
        ));
    }
    lines.extend([
        ("Remove it", text("If the server is gone for good. It is taken out of the cluster and what it ran is started elsewhere.")),
        (
            "Not from here",
            Text::new().toned(Tone::Warn, "Reboot it. ").and("Its agent does not answer, so Havn cannot reach it. Use the console of whoever hosts it."),
        ),
        (
            "When it reports again",
            text("Everything carries on. What was started elsewhere meanwhile serves here again too, and stops a few at a time once the others are known to work."),
        ),
    ]);
    let nothing = if moves.is_empty() {
        format!("{name} ran nothing.")
    } else {
        format!("Nothing {name} ran fits on another server.")
    };
    Card::new("What you can do")
        .with(facts(lines))
        .with(vec![
            Button::new(
                "Start its containers elsewhere",
                Msg::ask(name.to_owned(), Asking::GiveUp),
            )
            .primary()
            .busy_if(sending)
            .unless(movable == 0 && going_on == 0, nothing),
        ])
        .into()
}

fn dialog(
    state: &State,
    node: &Node,
    detail: Option<&Detail>,
    containers: &[&Container],
    v: &View,
) -> Option<Dialog> {
    let (asked, what) = state.asking.as_ref()?;
    if *asked != node.name {
        return None;
    }
    let name = node.name.as_str();
    let cancel = Button::new("Cancel", Msg::No);
    let moves = detail.map_or(&[][..], |detail| detail.moves.as_slice());
    Some(match what {
        Asking::Reboot { empty_first } => {
            let mut body = Vec::new();
            if node.control_plane {
                body.push(
                    Notice::new(
                        Tone::Warn,
                        Text::new().toned(Tone::Warn, "Havn itself runs here. ").and(
                            "The web UI, the API and the CLI are away for about 20 seconds. Apps on other servers keep running; nothing can be deployed or scaled meanwhile.",
                        ),
                    )
                    .into(),
                );
            }
            body.push(
                Switch {
                    on: *empty_first,
                    button: Button::new(
                        "Move containers away first",
                        Msg::EmptyFirst(!*empty_first),
                    )
                    .unless(
                        v.data.cluster.nodes.len() < 2,
                        "There is no other server to move them to.",
                    )
                    .unless(containers.is_empty(), "Nothing runs here."),
                    note: Some(
                        Text::new().muted(
                            "Takes longer, and keeps apps answering that have room elsewhere.",
                        ),
                    ),
                }
                .into(),
            );
            let mut lines = if *empty_first {
                moves_facts(
                    moves,
                    "Moves first",
                    "Cannot move",
                    "They go down with the server and come back with it.",
                )
            } else {
                // Without moving: which apps stop answering for the while.
                let mut alone: Vec<String> = containers
                    .iter()
                    .filter(|c| {
                        !v.data.cluster.of_app(&c.app).any(|other| {
                            other.node != node.name && other.state == ContainerState::Running
                        })
                    })
                    .map(|c| c.app.clone())
                    .collect();
                alone.sort();
                alone.dedup();
                vec![
                    (
                        "Goes down".to_owned(),
                        text(format!(
                            "The {} containers here. Those with room elsewhere are started there; the rest come back with the server.",
                            containers.len()
                        )),
                    ),
                    (
                        "Does not answer meanwhile".to_owned(),
                        if alone.is_empty() {
                            text("No app: each has a replica on another server.")
                        } else {
                            Text::new()
                                .toned(Tone::Warn, listed(alone))
                                .and(": every replica is here.")
                        },
                    ),
                ]
            };
            lines.push((
                "Away for".to_owned(),
                text("About 20 seconds, once it goes down."),
            ));
            if let Some(updates) = detail.and_then(|detail| detail.updates.as_ref()) {
                lines.push((
                    "Also".to_owned(),
                    text(format!(
                        "The {} waiting Windows updates are installed.",
                        updates.waiting
                    )),
                ));
            }
            body.push(facts(lines));
            Dialog {
                title: format!("Reboot {name}?"),
                body,
                confirm: Button::send(format!("Reboot {name}"), Msg::Yes).danger(),
                cancel,
            }
        }
        Asking::Empty => empty_dialog(
            node,
            Button::send("Move them away", Msg::Yes).danger(),
            cancel,
            v,
        ),
        Asking::Remove => remove_dialog(
            node,
            Button::send(format!("Remove {name}"), Msg::Yes).danger(),
            cancel,
            v,
        ),
        Asking::GiveUp => {
            let mut lines = moves_facts(
                moves,
                "Starts elsewhere",
                "Stays unknown",
                "They fit on no other server.",
            );
            if let Some(stays) = staying(node, v) {
                lines.push((
                    "Not reachable until then".to_owned(),
                    stays.and(" They are on this server only."),
                ));
            }
            let going_on = v.data.work.going_on(name);
            if going_on > 0 {
                let lost = crate::data::nodes::words::lost(going_on);
                lines.push(("Runs and commands".to_owned(), text(lost)));
            }
            lines.push(images_there(node));
            lines.push((
                "If it is still alive".to_owned(),
                text(format!("Two copies of each run until {name} reports again. The copies here then stop, a few at a time, once the others are known to work.")),
            ));
            lines.push((
                "Think first".to_owned(),
                Text::new()
                    .toned(Tone::Warn, "Anything that must run only once, ")
                    .and("such as a job that writes to shared files, should not be started twice."),
            ));
            Dialog {
                title: format!("Start what {name} ran on other servers?"),
                body: vec![facts(lines)],
                confirm: Button::send("Start them elsewhere", Msg::Yes).danger(),
                cancel,
            }
        }
        Asking::CleanUp(kind) => {
            let leftover = detail?
                .leftovers
                .iter()
                .find(|leftover| leftover.kind == *kind)?;
            const SHOWN: usize = 8;
            let rows =
                leftover
                    .items
                    .iter()
                    .take(SHOWN)
                    .enumerate()
                    .map(|(index, (what, size))| {
                        Row::new(index.to_string())
                            .cell(Text::new().mono(what.clone()))
                            .cell(format::bytes(*size))
                    });
            let mut table = Table::new(["Would be removed", "Size"])
                .numbers(&[1])
                .rows(rows)
                .empty(Empty::new(
                    "Nothing left to remove",
                    text("Someone cleaned up meanwhile."),
                ));
            if leftover.items.len() > SHOWN {
                table = table.foot(Notice::new(
                    Tone::Plain,
                    format!("And {} more.", leftover.items.len() - SHOWN),
                ));
            }
            let cost = match kind {
                Junk::Images => {
                    "Rolling back to a release whose image is removed fetches it from the registry again, which takes longer. An image that was built here is in no registry: nobody can roll back to its release any more."
                }
                Junk::BuildCache => "The next few builds take longer.",
                Junk::Stopped => {
                    "Log lines that only these containers still held. Lines Havn already collected are kept."
                }
            };
            let builds = v.data.nodes.cleaning.keep;
            let kept = match kind {
                Junk::Images => {
                    format!(
                        "Everything a running container uses, every volume, and of the images built here the newest {builds} of each app that were live."
                    )
                }
                Junk::BuildCache | Junk::Stopped => {
                    "Everything a running container uses, and every volume.".to_owned()
                }
            };
            Dialog {
                title: format!(
                    "Remove {} of {} from {name}?",
                    format::bytes(leftover.size()),
                    kind.label().to_lowercase()
                ),
                body: vec![
                    table.into(),
                    facts([("Kept", text(kept)), ("The price", text(cost))]),
                ],
                confirm: Button::send("Remove them", Msg::Yes).danger().unless(
                    leftover.items.is_empty(),
                    "There is nothing left to remove.",
                ),
                cancel,
            }
        }
        Asking::DeleteVolume(volume) => {
            let found = detail?
                .volumes
                .iter()
                .find(|candidate| candidate.name == *volume)?;
            let gone = match found.size {
                Some(size) => format!("{} of data", format::bytes(size)),
                None => "Whatever is on it".to_owned(),
            };
            Dialog {
                title: format!("Delete the volume {volume}?"),
                body: vec![
                    facts([
                        (
                            "Gone for good",
                            Text::new().toned(Tone::Bad, gone).and(
                                ". Havn has no copy of a volume unless a backup was set up for it.",
                            ),
                        ),
                        (
                            "What it is",
                            text(format!(
                                "{}. Last used {}.",
                                found.what,
                                v.ago(found.last_used)
                            )),
                        ),
                    ]),
                    Field::new(
                        format!("Type {volume} to confirm"),
                        state.typed.clone(),
                        |typed| Msg::Typed(typed).into(),
                    )
                    .placeholder(volume.clone())
                    .into(),
                ],
                confirm: Button::send("Delete the volume", Msg::Yes).danger().unless(
                    state.typed.trim() != volume.as_str(),
                    "Type the volume's name first.",
                ),
                cancel,
            }
        }
    })
}
