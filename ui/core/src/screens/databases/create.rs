//! The form for a new database.

use havn_types::ByteSize;

use super::{Msg, State};
use crate::data::cluster::Node;
use crate::data::databases::{
    Cmd, DISK_GIB, KEEP_DAYS, Kind, MEMORY_MIB, name_problem, new_database, node_problem,
};
use crate::data::market::Category;
use crate::data::{Command, Snapshot};
use crate::format;
use crate::kit::{
    Block, Button, Card, Field, FieldKind, Form, Notice, Page, Switch, Text, Tone, facts, text,
};
use crate::route::Route;
use crate::screens::number;
use crate::ui::{Cx, View};

/// The form for a new database.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub kind: Kind,
    pub version: String,
    pub name: String,
    /// MiB, as typed.
    pub memory: String,
    /// GiB, as typed.
    pub disk: String,
    /// Empty until a server is picked: the first that fits is offered.
    pub node: String,
    /// The app to link, or empty for none.
    pub link: String,
    pub nightly: bool,
    /// Create was pressed; from then on what is missing is called out.
    pub tried: bool,
    /// What the server said was wrong with the name.
    pub refused_name: Option<String>,
    /// What the server said was wrong with anything else.
    pub refused: Option<String>,
}

impl Default for Draft {
    fn default() -> Self {
        Self::of(Kind::Postgres)
    }
}

impl Draft {
    /// The form for a database of this `kind`, with nothing filled in yet.
    pub fn of(kind: Kind) -> Self {
        Self {
            kind,
            version: kind.versions()[0].to_owned(),
            name: String::new(),
            memory: "1024".to_owned(),
            disk: "20".to_owned(),
            node: String::new(),
            link: String::new(),
            nightly: true,
            tried: false,
            refused_name: None,
            refused: None,
        }
    }
}

/// The server a new database goes to: the one picked, or else the first
/// that can take it, or else the first there is.
fn effective_node(draft: &Draft, data: &Snapshot) -> String {
    let nodes = &data.cluster.nodes;
    if nodes.iter().any(|node| node.name == draft.node) {
        return draft.node.clone();
    }
    let (memory, disk) = wanted(draft);
    nodes
        .iter()
        .find(|node| node_problem(data, node, memory, disk).is_none())
        .or(nodes.first())
        .map(|node| node.name.clone())
        .unwrap_or_default()
}

/// What the draft asks for, with the least allowed where it cannot be read.
fn wanted(draft: &Draft) -> (ByteSize, ByteSize) {
    let memory = number(&draft.memory, &MEMORY_MIB, "MiB").unwrap_or(*MEMORY_MIB.start());
    let disk = number(&draft.disk, &DISK_GIB, "GiB").unwrap_or(*DISK_GIB.start());
    (ByteSize::mib(memory), ByteSize::gib(disk))
}

/// Create was pressed: the database is asked for if the draft will do.
pub(super) fn send(draft: &mut Draft, cx: &mut Cx) {
    draft.tried = true;
    let (Ok(memory_mib), Ok(disk_gib)) = (
        number(&draft.memory, &MEMORY_MIB, "MiB"),
        number(&draft.disk, &DISK_GIB, "GiB"),
    ) else {
        return;
    };
    let node = effective_node(draft, cx.data);
    let possible = new_database(
        cx.data,
        &draft.name,
        draft.kind,
        &draft.version,
        &node,
        memory_mib,
        disk_gib,
    )
    .is_ok();
    let link_ok = draft.link.is_empty() || cx.data.app(&draft.link).is_some();
    if possible && link_ok {
        cx.send(Cmd::Create {
            name: draft.name.clone(),
            kind: draft.kind,
            version: draft.version.clone(),
            node,
            memory_mib,
            disk_gib,
            nightly: draft.nightly,
            link: draft.link.clone(),
        });
    }
}

pub fn new(state: &State, v: &View) -> Page {
    let draft = &state.draft;
    let sending = v.sending(|command| matches!(command, Command::Databases(Cmd::Create { .. })));
    let mut card = Card::new("What to create").with(Form {
        fields: fields(draft, v),
        submit: Button::send("Create database", Msg::Create)
            .primary()
            .busy_if(sending),
        cancel: Some(Button::go("Cancel", Route::Databases).quiet()),
        note: Some(text(
            "Creating takes about a quarter of a minute, and longer if the server has to download the image first. Nothing else is touched until then.",
        )),
    });
    if let Some(refused) = &draft.refused {
        card = card.with(Notice::new(Tone::Bad, refused.clone()));
    }
    if !draft.link.is_empty() && v.data.app(&draft.link).is_none() {
        card = card.with(Notice::new(
            Tone::Warn,
            format!("{} no longer exists, so it will not be linked.", draft.link),
        ));
    }
    Page::new("New database")
        .crumb("Databases", Route::Databases)
        .summary("Havn starts it, gives the app its address, and backs it up.")
        .action(Button::go(
            "Marketplace",
            Route::Market(Some(Category::Databases)),
        ))
        .with(Block::Columns {
            wide: vec![card.with(nightly(draft, v)).into()],
            side: where_it_can_live(draft, v),
        })
}

fn fields(draft: &Draft, v: &View) -> Vec<Field> {
    // Nothing about the name is called out before the person typed or tried.
    let name_error = if draft.name.is_empty() && !draft.tried {
        None
    } else {
        draft
            .refused_name
            .clone()
            .or_else(|| name_problem(&draft.name, &v.data.databases))
    };
    let mut fields = vec![
        Field::new("Kind", draft.kind.slug(), |typed| Msg::Kind(typed).into())
            .select(Kind::ALL.map(|kind| (kind.slug(), kind.label()))),
        Field::new("Version", draft.version.clone(), |typed| Msg::Version(typed).into())
            .select(draft.kind.versions().iter().map(|version| (*version, *version)))
            .help("The newest is offered first. A database can be upgraded later, never downgraded."),
        Field::new("Name", draft.name.clone(), |typed| Msg::Name(typed).into())
            .placeholder("pg-billing")
            .help("Lower-case letters, digits and dashes, 30 at most. It is part of the address apps connect to and cannot be changed later.")
            .error(name_error),
        Field::new("Memory, in MiB", draft.memory.clone(), |typed| Msg::Memory(typed).into())
            .kind(FieldKind::Number)
            .error(number(&draft.memory, &MEMORY_MIB, "MiB").err()),
        Field::new("Disk, in GiB", draft.disk.clone(), |typed| Msg::Disk(typed).into())
            .kind(FieldKind::Number)
            .help(if v.data.capabilities.server {
                "The size it is warned at; nothing stops it from growing further. It can be raised later, and lowered as far as what is in it."
            } else {
                "The most it may grow to. It can be raised later, and lowered as far as what is in it."
            })
            .error(number(&draft.disk, &DISK_GIB, "GiB").err()),
    ];
    fields.extend(server(draft, v));
    // An app that was deleted while the form was open is no longer offered.
    let link = v.data.app(&draft.link).map(|app| app.name.clone());
    let apps = v.data.apps.iter().map(|app| app.name.clone());
    fields.push(
        Field::new("Link to an app", link.unwrap_or_default(), |typed| {
            Msg::LinkTo(typed).into()
        })
        .select(
            std::iter::once((String::new(), "No app for now".to_owned()))
                .chain(apps.map(|app| (app.clone(), app))),
        )
        .help(format!(
            "The app gets the address as {} and is restarted once the database is ready.",
            draft.kind.variable()
        )),
    );
    fields
}

/// Every server with what keeps it from taking the draft, if anything.
fn servers<'a>(draft: &Draft, v: &View<'a>) -> Vec<(&'a Node, Option<String>)> {
    let (memory, disk) = wanted(draft);
    let data: &'a Snapshot = v.data;
    let nodes = data.cluster.nodes.iter();
    nodes
        .map(|server| (server, node_problem(data, server, memory, disk)))
        .collect()
}

/// The server to put it on. `None` when there is no server at all.
fn server(draft: &Draft, v: &View) -> Option<Field> {
    let picked = effective_node(draft, v.data);
    let servers = servers(draft, v);
    let (_, problem) = servers.iter().find(|(server, _)| server.name == picked)?;
    let error = problem
        .as_ref()
        .map(|problem| format!("{picked} {problem}."));
    let options = servers.iter().map(|(server, problem)| {
        let label = match problem {
            None => server.name.clone(),
            Some(problem) => format!("{}: cannot take it, {problem}", server.name),
        };
        (server.name.clone(), label)
    });
    Some(
        Field::new("Server", picked.clone(), |typed| Msg::Node(typed).into())
            .select(options)
            .help(format!(
                "Its data is on this server's disk and stays there. {}",
                if_the_server_is_lost(&picked, v.data)
            ))
            .error(error),
    )
}

/// What is left of a database on `server` once that is gone. Havn on a
/// server keeps the backups on its own disk; what takes them elsewhere is
/// their own target or the backup of Havn itself.
fn if_the_server_is_lost(server: &str, data: &Snapshot) -> String {
    let mut nodes = data.cluster.nodes.iter();
    let is_havns = nodes.any(|node| node.name == server && node.control_plane);
    if let Some(address) = data.databases.elsewhere() {
        format!(
            "If the server is lost, the database comes back from its backups, which are copied to {address}."
        )
    } else if !is_havns {
        "If the server is lost, the database comes back from its backups, which are on the server Havn runs on.".to_owned()
    } else if data.system.backup.target.is_some() {
        "Its backups are on the server too. Havn's own backup copies them along, so the database comes back from there if the server is lost.".to_owned()
    } else {
        "Its backups are on the server too: if it is lost, so are they, until they are copied elsewhere. Say where to under Databases.".to_owned()
    }
}

/// Whether to back it up every night, where that can be done.
fn nightly(draft: &Draft, v: &View) -> Block {
    Switch {
        on: draft.nightly,
        button: Button::new(
            "Back it up every night at 03:10",
            Msg::Nightly(!draft.nightly),
        ),
        note: Some(match (&v.data.databases.target, draft.nightly) {
            (_, false) => Text::new()
                .toned(Tone::Warn, "Off: ")
                .and("if its server is lost, so is everything in it."),
            (Some(target), true) => Text::new()
                .and("To ")
                .mono(target.clone())
                .and(format!(", kept {KEEP_DAYS} days.")),
            (None, true) => Text::new()
                .toned(Tone::Warn, "No backup target is set up. ")
                .and("It will be created, but not backed up until there is one. ")
                .link("Set one on the databases page", Route::Databases),
        }),
    }
    .into()
}

fn where_it_can_live(draft: &Draft, v: &View) -> Vec<Block> {
    let (memory, disk) = wanted(draft);
    let servers = servers(draft, v);
    let mut side = Vec::new();
    if servers.iter().all(|(_, problem)| problem.is_some()) {
        side.push(
            Notice::new(
                Tone::Bad,
                Text::new()
                    .toned(
                        Tone::Bad,
                        "No server can take a database of this size right now. ",
                    )
                    .and("Ask for less memory or disk, free some, or add a server."),
            )
            .into(),
        );
    }
    let fitting = servers.into_iter().map(|(server, problem)| {
        let verdict = match problem {
            None => Text::new().toned(Tone::Good, "can take it"),
            Some(problem) => Text::new().toned(Tone::Warn, "cannot: ").and(problem),
        };
        (server.name.clone(), verdict)
    });
    side.push(
        Card::new("Where it can live")
            .aside(Text::new().muted(format!(
                "For {} of memory and {} of disk",
                format::bytes(memory),
                format::bytes(disk)
            )))
            .with(facts(fitting))
            .with(text(
                "A database is tied to the server its disk is on. It does not move by itself when that server is busy or away.",
            ))
            .into(),
    );
    side
}
