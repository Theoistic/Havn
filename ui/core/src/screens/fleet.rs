//! The fleet: every server and every container, the most pressed first.

use havn_types::ByteSize;

use crate::data::cluster::{Container, ContainerState, Node};
use crate::data::system::CopyState;
use crate::data::{Command, Outcome};
use crate::kit::{
    Block, Button, Card, Chip, Choice, Empty, Field, FieldKind, Meter, Notice, Page, Row, Spark,
    Step, StepState, Table, Text, Tile, Tone, facts, mono, text,
};
use crate::route::{AdminTab, AttentionTab, Route};
use crate::ui::{Cx, View};
use crate::{Pressure, format};

use super::system::held_back;

/// Which containers the table shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    #[default]
    All,
    /// Close to a limit, restarting, or not known.
    Trouble,
}

#[derive(Clone, Debug)]
pub struct State {
    pub filter: String,
    pub scope: Scope,
    /// How many rows are shown; long lists come in pieces.
    pub shown: usize,
}

impl Default for State {
    fn default() -> Self {
        Self {
            filter: String::new(),
            scope: Scope::All,
            shown: PAGE,
        }
    }
}

/// Rows per piece of a long list.
pub const PAGE: usize = 200;

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Filter(String),
    Scope(Scope),
    ShowMore,
    ClearFilter,
}

pub fn update(state: &mut State, msg: Msg, _cx: &mut Cx) {
    match msg {
        Msg::Filter(filter) => {
            state.filter = filter;
            state.shown = PAGE;
        }
        Msg::Scope(scope) => {
            state.scope = scope;
            state.shown = PAGE;
        }
        Msg::ShowMore => state.shown += PAGE,
        Msg::ClearFilter => {
            state.filter.clear();
            state.scope = Scope::All;
            state.shown = PAGE;
        }
    }
}

pub fn done(_state: &mut State, _command: &Command, _outcome: &Outcome, _cx: &mut Cx) {}

pub fn view(state: &State, v: &View) -> Page {
    let mut page = overview(state, v);
    // It matters more than anything else on the page.
    page.notices.splice(0..0, held_back(v));
    page
}

fn overview(state: &State, v: &View) -> Page {
    let data = v.data;
    if data.apps.is_empty() && data.cluster.containers.is_empty() {
        return first_run(v);
    }
    let cluster = &data.cluster;
    let reporting = cluster
        .nodes
        .iter()
        .filter(|node| node.state.is_reporting())
        .count();
    let running = cluster
        .containers
        .iter()
        .filter(|c| c.state == ContainerState::Running)
        .count();
    let unknown = cluster
        .containers
        .iter()
        .filter(|c| c.state == ContainerState::Unknown)
        .count();
    let cores: u32 = cluster.nodes.iter().map(|node| node.cores).sum();
    let cores_used: f64 = cluster
        .nodes
        .iter()
        .filter_map(|node| node.cpu.last())
        .sum();
    let alerts = data.alerts.open_count();

    let mut tiles = vec![
        Tile::new(
            "Servers reporting",
            format!("{reporting} of {}", cluster.nodes.len()),
        )
        .tone(if reporting == cluster.nodes.len() {
            Tone::Plain
        } else {
            Tone::Warn
        })
        .to(Route::Admin(AdminTab::Nodes)),
        Tile::new(
            "Containers running",
            format!("{running} of {}", cluster.containers.len()),
        ),
        Tile::new(
            "CPU cores in use",
            format!("{} of {cores}", format::cores(cores_used)),
        ),
        Tile::new("Open alerts", alerts.to_string())
            .tone(if alerts > 0 { Tone::Bad } else { Tone::Plain })
            .to(Route::Attention(AttentionTab::Now)),
    ];
    if unknown > 0 {
        tiles[1] = tiles[1]
            .clone()
            .note(Text::new().toned(Tone::Warn, format!("{unknown} more unknown")));
    }

    let mut page = Page::new("Fleet")
        .summary(format!(
            "Server health and container usage in {}.",
            cluster.name,
        ))
        .with(Block::Tiles(tiles));

    for unplaced in &cluster.unplaced {
        page = page.notice(
            Notice::new(
                Tone::Bad,
                Text::new()
                    .toned(
                        Tone::Bad,
                        format!(
                            "{} / {} has a replica with nowhere to run. ",
                            unplaced.app, unplaced.process
                        ),
                    )
                    .and("Nothing that runs is touched; it starts as soon as a server has room."),
            )
            .action(Button::go(
                format!("Open {}", unplaced.app),
                Route::app(&unplaced.app),
            )),
        );
    }

    page.with(Block::Grid(
        cluster
            .nodes
            .iter()
            .map(|node| node_card(node, v))
            .collect(),
    ))
    .with(containers(state, v))
}

fn first_run(v: &View) -> Page {
    let server = v.data.cluster.nodes.iter().find(|node| node.control_plane);
    let (server_title, server_state) = match server {
        Some(node) if node.state.is_reporting() => {
            (format!("{} is connected", node.name), StepState::Done)
        }
        Some(node) => (format!("{} is not reporting", node.name), StepState::Failed),
        None => (
            "Waiting for the first server".to_owned(),
            StepState::Waiting,
        ),
    };
    let (key_title, key_detail, key_state) = match v.data.system.key.copy_state(v.now()) {
        CopyState::Missing => (
            "Store a copy of the encryption key somewhere else",
            "You’ll need it to recover backups and secrets if you lose this server.",
            StepState::Now,
        ),
        CopyState::AskAgain(_) => (
            "Check your encryption key backup",
            "It’s been over a year since someone confirmed the copy. Check that you can still access it.",
            StepState::Now,
        ),
        CopyState::Confirmed(_) => (
            "Encryption key backup confirmed",
            "Keep the copy somewhere safe, separate from this server.",
            StepState::Done,
        ),
    };
    let backed_up = key_state == StepState::Done;
    let apps = Button::go("Go to apps", Route::Apps);
    let actions = if backed_up {
        vec![apps.primary()]
    } else {
        vec![
            Button::go("Review key backup", Route::Admin(AdminTab::System)).primary(),
            apps,
        ]
    };
    Page::new("Welcome to Havn")
        .summary(format!(
            "Set up {} for your first deployment.",
            v.data.cluster.name
        ))
        .with(Block::Columns {
            wide: vec![
                Card::new("Get started")
                    .with(vec![
                        Step {
                            title: server_title,
                            state: server_state,
                            detail: Some(text(
                                "Havn can run apps on the same server as the control plane.",
                            )),
                            time: None,
                        },
                        Step {
                            title: key_title.to_owned(),
                            state: key_state,
                            detail: Some(text(key_detail)),
                            time: None,
                        },
                        Step {
                            title: "Create your first app".to_owned(),
                            state: if backed_up {
                                StepState::Now
                            } else {
                                StepState::Waiting
                            },
                            detail: Some(text(
                                "Choose New app, give it a name, then deploy a container image.",
                            )),
                            time: None,
                        },
                    ])
                    .with(actions)
                    .into(),
            ],
            side: vec![
                Card::new("More setup options")
                    .with(facts([
                        (
                            "Infrastructure",
                            Text::new().link("Manage servers", Route::Admin(AdminTab::Nodes)),
                        ),
                        (
                            "Storage",
                            Text::new().link("Create a database", Route::DatabaseNew(None)),
                        ),
                        (
                            "Team",
                            Text::new().link("Invite a person", Route::Admin(AdminTab::People)),
                        ),
                    ]))
                    .into(),
            ],
        })
}

fn node_card(node: &Node, v: &View) -> Block {
    let chip = super::node::state_chip(node.state);
    let stale = node.state.silent_since();
    let containers: Vec<&Container> = v.data.cluster.on_node(&node.name).collect();
    let cpu = node.cpu.last().unwrap_or(0.0);
    let memory: f64 = containers
        .iter()
        .filter_map(|c| c.memory.last())
        .sum::<f64>()
        + v.data.databases.used_on(&node.name) as f64
        + node.host_memory.bytes() as f64;
    let bar = |ratio: f64, label: String| Meter {
        ratio,
        label,
        // Figures from a silent server are the last it sent: shown, greyed.
        tone: if stale.is_some() {
            Tone::Quiet
        } else {
            Pressure::of(Some(ratio)).tone()
        },
    };

    let mut card = Card::new(node.name.clone())
        .aside(
            Text::new()
                .toned(chip.tone, chip.label.clone())
                .muted(format!(
                    "  {}{}",
                    node.os.family(),
                    if node.control_plane {
                        " · Control plane"
                    } else {
                        ""
                    }
                )),
        )
        .action(Button::go("Open", Route::Node(node.name.clone())).quiet());
    if let Some(since) = stale {
        card = card.with(Notice::new(
            Tone::Warn,
            format!(
                "Last heard from at {}. The figures below are from then.",
                v.clock().time(since)
            ),
        ));
    }
    card.with(Block::Meter(bar(
        cpu / f64::from(node.cores.max(1)),
        format!("CPU: {} of {} cores", format::cores(cpu), node.cores),
    )))
    .with(Block::Meter(bar(
        memory / node.memory.bytes().max(1) as f64,
        format!(
            "Memory: {} of {}",
            format::bytes(ByteSize(memory as u64)),
            format::bytes(node.memory)
        ),
    )))
    .with(Block::Meter(bar(
        node.disk_used.bytes() as f64 / node.disk.bytes().max(1) as f64,
        format!(
            "Disk: {} of {}",
            format::bytes(node.disk_used),
            format::bytes(node.disk)
        ),
    )))
    .with(text(match containers.len() {
        1 => "1 container".to_owned(),
        n => format!("{n} containers"),
    }))
    .into()
}

/// How urgently a container wants attention. Higher sorts first.
fn urgency(container: &Container) -> (u8, u64) {
    let pressure = Pressure::of(container.cpu_ratio()).max(Pressure::of(container.memory_ratio()));
    let state = match container.state {
        ContainerState::Unknown => 3,
        ContainerState::Starting | ContainerState::Stopping | ContainerState::Exited => 2,
        ContainerState::Running => 0,
    };
    let rank = state
        .max(pressure as u8)
        .max(if container.restarts > 0 { 2 } else { 0 });
    let ratio = container
        .cpu_ratio()
        .unwrap_or(0.0)
        .max(container.memory_ratio().unwrap_or(0.0));
    (rank, (ratio * 1_000.0) as u64)
}

fn in_trouble(container: &Container) -> bool {
    urgency(container).0 >= 2
}

fn containers(state: &State, v: &View) -> Block {
    let needle = state.filter.trim().to_lowercase();
    let mut matching: Vec<&Container> = v
        .data
        .cluster
        .containers
        .iter()
        .filter(|c| state.scope == Scope::All || in_trouble(c))
        .filter(|c| {
            needle.is_empty()
                || [&c.id, &c.app, &c.node, &c.process]
                    .iter()
                    .any(|field| field.to_lowercase().contains(&needle))
        })
        .collect();
    matching.sort_by(|a, b| urgency(b).cmp(&urgency(a)).then_with(|| a.id.cmp(&b.id)));
    let total = matching.len();

    let rows = matching
        .into_iter()
        .take(state.shown)
        .map(|c| container_row(c, v));
    let mut table = Table::new([
        "Container",
        "App",
        "Server",
        "State",
        "CPU",
        "Memory",
        "Last minute",
        "Restarts",
    ])
    .numbers(&[7])
    .rows(rows)
    .empty(
        Empty::new(
            "No container matches",
            if needle.is_empty() {
                text("Nothing is in trouble right now.")
            } else {
                Text::new()
                    .and("Nothing is called ")
                    .mono(state.filter.trim())
                    .and(". The filter looks at container, app, process and server names.")
            },
        )
        .action(Button::new("Show everything", Msg::ClearFilter)),
    );
    if total > state.shown {
        table = table.foot(
            Notice::new(
                Tone::Plain,
                format!("Showing {} of {total}, the ones under most pressure first. The filter searches all of them.", state.shown),
            )
            .action(Button::new(format!("Show {PAGE} more"), Msg::ShowMore)),
        );
    }

    Card::new("Containers")
        .aside(Text::new().muted("Restarts, unknown states and high usage appear first."))
        .with(
            Field::new("Filter", state.filter.clone(), |typed| {
                Msg::Filter(typed).into()
            })
            .kind(FieldKind::Search)
            .placeholder("Container, app, process or server"),
        )
        .with(
            Choice::new("Show")
                .option("All", state.scope == Scope::All, Msg::Scope(Scope::All))
                .option(
                    "In trouble",
                    state.scope == Scope::Trouble,
                    Msg::Scope(Scope::Trouble),
                ),
        )
        .with(table)
        .into()
}

fn container_row(c: &Container, v: &View) -> Row {
    let known = c.state != ContainerState::Unknown;
    let state = match c.state {
        ContainerState::Running => Chip::new(Tone::Good, "running"),
        ContainerState::Unknown => Chip::new(Tone::Warn, "unknown"),
        other => Chip::new(Tone::Info, other.label()),
    };
    let meter = |ratio: Option<f64>, label: String| Meter {
        ratio: ratio.unwrap_or(0.0),
        label,
        tone: if known {
            Pressure::of(ratio).tone()
        } else {
            Tone::Quiet
        },
    };
    let cpu = c.cpu.last().unwrap_or(0.0);
    let memory = c.memory.last().unwrap_or(0.0);
    let restarts = match (c.restarts, c.last_exit) {
        (0, _) => text("0"),
        (n, Some(code)) => Text::new()
            .toned(Tone::Warn, n.to_string())
            .muted(format!(" exit {code}")),
        (n, None) => Text::new().toned(Tone::Warn, n.to_string()),
    };

    Row::new(c.id.clone())
        .cell(Text::new().link(c.id.clone(), Route::Container(c.id.clone())))
        .cell(match v.data.app(&c.app) {
            Some(_) => Text::new().link(c.app.clone(), Route::app(&c.app)),
            // The app was deleted; its containers take a moment to stop.
            None => Text::new().and(c.app.clone()).muted(" (deleted)"),
        })
        .cell(Text::new().link(c.node.clone(), Route::Node(c.node.clone())))
        .cell(state)
        .cell(meter(
            c.cpu_ratio(),
            format!("{} of {}", format::cores(cpu), format::cores(c.cpu_limit)),
        ))
        .cell(meter(
            c.memory_ratio(),
            format!(
                "{} of {}",
                format::bytes(ByteSize(memory as u64)),
                format::bytes(c.memory_limit)
            ),
        ))
        .cell(Spark {
            values: c.cpu.values(),
            ceiling: Some(c.cpu_limit),
            tone: if known {
                Pressure::of(c.cpu_ratio()).tone()
            } else {
                Tone::Quiet
            },
        })
        .cell(restarts)
        .tone(if known { Tone::Plain } else { Tone::Quiet })
        .detail(if known {
            Vec::new()
        } else {
            vec![mono(format!("Last figures from {}", v.clock().time(c.since))).into()]
        })
}
