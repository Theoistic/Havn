//! The servers of the cluster: adding, emptying and removing them.

use crate::clock;
use crate::data::cluster::{Node, Os};
use crate::data::nodes::{Cmd, JoinToken, words};
use crate::data::system::{AgentAge, MIXED, agent_age};
use crate::data::{Command, Outcome};
use crate::kit::{
    Block, Button, Card, Choice, Dialog, Empty, Notice, Page, Row, Table, Text, Tone, facts, text,
};
use crate::route::{AdminTab, Route};
use crate::ui::{Cx, View};

use super::cleaning;
use super::node::{self, Asking};

/// Which operating system the join command is shown for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JoinFor {
    #[default]
    Linux,
    Windows,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    /// The server the question is about, and the question: emptying or
    /// removing. The other questions are asked on the server's own page.
    pub asking: Option<(String, Asking)>,
    pub join_for: JoinFor,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    /// The server and the question.
    Ask(Box<(String, Asking)>),
    Yes,
    No,
    Close {
        node: String,
    },
    Open {
        node: String,
    },
    JoinFor(JoinFor),
    NewToken,
}

impl Msg {
    pub fn ask(node: impl Into<String>, what: Asking) -> Self {
        Msg::Ask(Box::new((node.into(), what)))
    }
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::Ask(asked) => state.asking = Some(*asked),
        Msg::No => state.asking = None,
        Msg::Yes => match state.asking.take() {
            Some((node, Asking::Empty)) => cx.send(Cmd::Empty { node }),
            Some((node, Asking::Remove)) => cx.send(Cmd::Remove { node }),
            // Nothing else is asked from this page.
            Some(_) | None => {}
        },
        Msg::Close { node } => cx.send(Cmd::Close { node }),
        Msg::Open { node } => cx.send(Cmd::Open { node }),
        Msg::JoinFor(system) => state.join_for = system,
        Msg::NewToken => cx.send(Cmd::NewJoinToken),
    }
}

pub fn done(_state: &mut State, _command: &Command, _outcome: &Outcome, _cx: &mut Cx) {}

pub fn view(state: &State, cleaning: &cleaning::State, v: &View) -> Page {
    let cluster = &v.data.cluster;
    let silent = cluster
        .nodes
        .iter()
        .filter(|node| !node.state.is_reporting())
        .count();
    let mut page = super::admin_page(AdminTab::Nodes).summary(format!(
        "{} in {}{}.",
        match cluster.nodes.len() {
            1 => "1 server".to_owned(),
            count => format!("{count} servers"),
        },
        cluster.name,
        if silent > 0 {
            format!(", {silent} not reporting")
        } else {
            String::new()
        }
    ));
    if cluster.nodes.len() == 1 {
        page = page.notice(Notice::new(
            Tone::Info,
            "There is one server. Everything runs on it, Havn included, so there is nowhere to move anything while it is rebooted. A second server changes that.",
        ));
    }

    let rows = cluster.nodes.iter().map(|node| row(node, v));
    page.with(
        Card::new("All servers").with(
            Table::new(["Server", "System", "Agent", "State", "Labels", "Containers", ""])
                .numbers(&[5])
                .rows(rows)
                .empty(Empty::new("No servers", text("A cluster has at least the server Havn runs on. If this list is empty, Havn has not heard from its own agent yet."))),
        ),
    )
    .with(cleaning::card(cleaning, v))
    .with(add_a_server(state, v))
    .dialog(dialog(state, v))
}

fn row(node: &Node, v: &View) -> Row {
    let name = node.name.clone();
    let wanted = node::wanted_agent(v);
    let agent = match wanted {
        Some(wanted) if agent_age(&node.agent_version, wanted) != AgentAge::Current => Text::new()
            .toned(Tone::Warn, node.agent_version.clone())
            .muted(format!("  behind {wanted}")),
        _ => text(node.agent_version.clone()),
    };
    let system = match &node.os {
        Os::Linux { distro, .. } => distro.clone(),
        Os::Windows { version, .. } => version.clone(),
    };
    let ask = |what: Asking| Msg::ask(name.clone(), what);
    let cannot_empty = node::cannot_empty(node, v);
    let cannot_remove = node::cannot_remove(node, v);
    let chip = node::state_chip(node.state);
    let state = match node.state.silent_since() {
        Some(since) => crate::kit::Cell::Lines(vec![
            Text::new().toned(Tone::Warn, chip.label),
            Text::new().muted(format!("since {}", v.at(since))),
        ]),
        None if node::is_leaving(node, v) => crate::kit::Cell::Lines(vec![
            Text::new().toned(chip.tone, chip.label),
            Text::new().muted("removed after that"),
        ]),
        None => chip.into(),
    };

    Row::new(name.clone())
        .cell(
            Text::new()
                .link(name.clone(), Route::Node(name.clone()))
                .muted(if node.control_plane {
                    "  runs Havn"
                } else {
                    ""
                }),
        )
        .cell(system)
        .cell(agent)
        .cell(state)
        .cell(if node.labels.is_empty() {
            Text::new().muted("none")
        } else {
            Text::new().mono(node.labels.join(", "))
        })
        .cell(v.data.cluster.on_node(&name).count().to_string())
        .cell(vec![
            node::placing_button(
                node,
                Button::send("Stop placing", Msg::Close { node: name.clone() }),
                Button::send("Place again", Msg::Open { node: name.clone() }),
                v,
            ),
            Button::new("Move containers away", ask(Asking::Empty)).blocked_by(cannot_empty),
            Button::new("Remove", ask(Asking::Remove))
                .danger()
                .blocked_by(cannot_remove),
        ])
        .tone(if node.state.is_reporting() {
            Tone::Plain
        } else {
            Tone::Quiet
        })
}

fn dialog(state: &State, v: &View) -> Option<Dialog> {
    let (name, what) = state.asking.as_ref()?;
    // The server may have been removed by someone else meanwhile.
    let node = v.data.node(name)?;
    let cancel = Button::new("Cancel", Msg::No);
    match what {
        Asking::Empty => Some(node::empty_dialog(
            node,
            Button::send("Move them away", Msg::Yes).danger(),
            cancel,
            v,
        )),
        Asking::Remove => Some(node::remove_dialog(
            node,
            Button::send(format!("Remove {name}"), Msg::Yes).danger(),
            cancel,
            v,
        )),
        _ => None,
    }
}

fn join_command(join: &JoinToken, system: JoinFor) -> String {
    let handed = join.handed();
    match system {
        JoinFor::Linux => words::join_linux(&handed),
        JoinFor::Windows => words::join_windows(&handed),
    }
}

/// The system of Havn's own server, if the new one has another: a server
/// makes every app for its own.
fn other_kind(new: JoinFor, v: &View) -> Option<&'static str> {
    let mut nodes = v.data.cluster.nodes.iter();
    let own = nodes.find(|node| node.control_plane)?;
    let is_windows = own.os.is_windows();
    let differs = is_windows != (new == JoinFor::Windows);
    (v.data.capabilities.server && differs).then(|| own.os.family())
}

fn add_a_server(state: &State, v: &View) -> Block {
    let sending = v.sending(|command| matches!(command, Command::Nodes(Cmd::NewJoinToken)));
    let new_token = |label: &str| Button::send(label, Msg::NewToken).busy_if(sending);
    let mut card = Card::new("Add a server")
        .aside(
            Text::new()
                .muted("Run one command on the new server; it shows up here within a few seconds"),
        )
        .with(
            Choice::new("The new server runs")
                .option(
                    "Linux",
                    state.join_for == JoinFor::Linux,
                    Msg::JoinFor(JoinFor::Linux),
                )
                .option(
                    "Windows",
                    state.join_for == JoinFor::Windows,
                    Msg::JoinFor(JoinFor::Windows),
                ),
        );

    if let Some(own) = other_kind(state.join_for, v) {
        card = card.with(Notice::new(
            Tone::Warn,
            format!("No app would run on it: the apps of this Havn are for {own}, the system of the server it runs on."),
        ));
    }
    match &v.data.nodes.join {
        None => {
            card = card
                .with(text(
                    "The new server shows Havn a join token. One lets one server in, once, within a day.",
                ))
                .with(vec![new_token("Make a join token").primary()]);
        }
        Some(join) if join.expires <= v.now() => {
            card = card.with(
                Notice::new(
                    Tone::Warn,
                    Text::new()
                        .toned(Tone::Warn, format!("The join token expired {}. ", v.ago(join.expires)))
                        .and("A server that runs the old command now is turned away. Make a new token to add one."),
                )
                .action(new_token("Make a new token")),
            );
        }
        Some(join) if !join.is_reachable() => {
            card = card.with(Notice::new(
                Tone::Warn,
                Text::new()
                    .toned(
                        Tone::Warn,
                        format!("No other server can join yet: Havn is reached at {}. ", join.address),
                    )
                    .and("Everything a server runs passes over that connection, so it has to be https. Set ")
                    .mono("public_url")
                    .and(" in Havn's settings to its https address, restart Havn and make a new token."),
            ));
        }
        Some(join) => {
            let left = clock::span(join.expires.duration_since(v.now()).as_secs());
            card = card
                .with(Text::new().and(match state.join_for {
                    JoinFor::Linux => "On the new server, in the folder of the unpacked Havn archive, as a user who may use sudo:",
                    JoinFor::Windows => "On the new server, in PowerShell run as administrator, in the folder of the unpacked Havn archive:",
                }))
                .with(Block::Code(join_command(join, state.join_for)))
                .with(facts([
                    (
                        "The token",
                        Text::new().and(format!("Lets one server in, once. Works for {left} more, until {}. ", v.at(join.expires))).toned(Tone::Warn, "Anyone who has it can add a server, ").and("so treat it like a password."),
                    ),
                    ("A new token", text("Makes the one above stop working at once. Servers that already joined are not affected.")),
                ]))
                .with(vec![new_token("Make a new token")]);
        }
    }

    let version = node::wanted_agent(v).map_or(String::new(), |version| format!(" {version}"));
    card.with(facts([
        (
            "It needs",
            match state.join_for {
                JoinFor::Linux => text(format!("Havn{version}, unpacked from the same archive as here, Docker Engine 24 or newer, 2 GiB of free memory, a clock that is in sync, and a way out to Havn on port 443. Nothing has to be able to reach in.")),
                JoinFor::Windows => text(format!("Havn{version} for Windows, Windows Server 2022 with the Containers feature and Docker Engine, a clock that is in sync, and a way out to Havn on port 443.")),
            },
        ),
        (
            "It gets",
            match state.join_for {
                JoinFor::Linux => text("The Havn agent, as the service havn-agent. It takes containers as soon as it reports, and can build images."),
                JoinFor::Windows => Text::new().and("The Havn agent, which runs as long as its window is open: there is no service for it yet. ").toned(Tone::Warn, "It runs Windows containers only and cannot build images: ").and("apps for it are deployed from an image built elsewhere. Nobody has tried a Windows server yet."),
            },
        ),
        ("To update its agent", text("Run the installer of the new version there again. Its containers go on meanwhile.")),
        ("To take one out", text("Remove it, with the button in the list above. Its containers move to the others first.")),
    ]))
    .with(Text::new().muted(format!("A server whose agent is an older version than Havn is flagged in the list above. {MIXED}")))
    .into()
}
