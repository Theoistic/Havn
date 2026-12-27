//! The marketplace: what can be installed, and installing one of it.

use crate::data::apps::Cmd;
use crate::data::cluster::Node;
use crate::data::config::{default_address, gets_https};
use crate::data::market::{Category, Gives, Install, Item, Recipe, find, item};
use crate::data::{Command, Outcome, Why};
use crate::format;
use crate::kit::{
    Block, Button, Card, Empty, Field, FieldKind, Form, Notice, Page, Tab, Text, Tone, facts, text,
};
use crate::route::{AppTab, Route};
use crate::ui::{Cx, View};

#[derive(Clone, Debug, Default)]
pub struct State {
    pub search: String,
    pub draft: Draft,
}

/// What was filled in on the page of one entry.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    /// `None` until something is typed: the entry's own name is offered.
    pub name: Option<String>,
    /// Empty until a server is picked: the first with room is offered.
    pub node: String,
    /// What the server said was wrong with the name.
    pub refused_name: Option<String>,
    /// What the server said was wrong with anything else.
    pub refused: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Search(String),
    Name(String),
    Node(String),
    /// Install this entry.
    Install(String),
}

impl Draft {
    fn name(&self, item: &Item) -> String {
        self.name.clone().unwrap_or_else(|| item.id.to_owned())
    }
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    let draft = &mut state.draft;
    match msg {
        Msg::Search(typed) => state.search = typed,
        Msg::Name(typed) => {
            draft.name = Some(typed.trim().to_lowercase());
            draft.refused_name = None;
        }
        Msg::Node(node) => {
            draft.node = node;
            draft.refused = None;
        }
        Msg::Install(id) => {
            let Some(item) = item(&id) else {
                return;
            };
            let install = Install {
                item: id,
                name: draft.name(item),
                node: draft.node.clone(),
            };
            match cx.data.plan_install(&install) {
                Ok(_) => cx.send(Cmd::Install(install)),
                // What is wrong with the name is said beside it already.
                Err(refusal) if matches!(refusal.why, Why::Invalid | Why::Conflict) => {}
                Err(refusal) => draft.refused = Some(refusal.message),
            }
        }
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, cx: &mut Cx) {
    let Command::Apps(Cmd::Install(install)) = command else {
        return;
    };
    match outcome {
        Ok(_) => cx.go(Route::app(&install.name)),
        // Somebody took the name between typing and sending.
        Err(refusal) if refusal.why == Why::Conflict => {
            state.draft.refused_name = Some(refusal.message.clone());
        }
        Err(refusal) => state.draft.refused = Some(refusal.message.clone()),
    }
}

// ---- all there is ----

pub fn view(state: &State, category: Option<Category>, v: &View) -> Page {
    let tab = |label: &str, to: Option<Category>| Tab {
        label: label.to_owned(),
        to: Route::Market(to),
        on: to == category,
    };
    let categories = Category::ALL.map(|one| tab(one.label(), Some(one)));
    let found: Vec<Block> = find(category, &state.search)
        .map(|item| entry(item, v))
        .collect();
    let page = Page::new("Marketplace")
        .crumb("Apps", Route::Apps)
        .summary("Programs that many people run, ready to install with their database, their disk and their passwords.")
        .tabs(std::iter::once(tab("All", None)).chain(categories).collect())
        .with(Block::Field(
            Field::new("Search", state.search.clone(), |typed| {
                Msg::Search(typed).into()
            })
            .kind(FieldKind::Search)
            .placeholder("What are you looking for?"),
        ));
    if found.is_empty() {
        return page.with(Empty::new(
            "Nothing here has to do with that",
            text("Any other image runs too: make an app of your own under Apps, New app, and deploy the image to it."),
        ));
    }
    page.with(Block::Grid(found))
}

fn entry(item: &Item, v: &View) -> Block {
    let (aside, button) = match item.gives {
        Gives::App(recipe) => (
            recipe.version(),
            Button::go("Install", Route::MarketItem(item.id.to_owned())),
        ),
        Gives::Database(kind) => (
            kind.versions()[0],
            Button::go("New database", Route::DatabaseNew(Some(kind))),
        ),
        Gives::Bucket => ("", Button::go("New bucket", Route::Storage)),
    };
    let mut card = Card::new(item.name);
    if !aside.is_empty() {
        card = card.aside(Text::new().muted(aside));
    }
    card = card.with(text(item.says));
    let installed = installed_as(item, v);
    if !installed.is_empty() {
        card = card.with(Text::new().muted("Installed as ").and_all(installed));
    }
    card.with(Block::Buttons(vec![button])).into()
}

/// The apps that were installed from `item`, each a link to its page.
fn installed_as(item: &Item, v: &View) -> Text {
    let configs = v.data.config.apps.iter();
    let apps: Vec<String> = configs
        .filter(|config| config.market.as_deref() == Some(item.id))
        .map(|config| config.app.clone())
        .collect();
    if apps.is_empty() {
        return Text::new();
    }
    super::app_links(&apps, "", v)
}

// ---- one entry ----

pub fn one(state: &State, id: &str, v: &View) -> Page {
    let list = ("Marketplace", Route::Market(None));
    let Some(item) = item(id) else {
        return super::missing("entry", id, list);
    };
    let page = Page::new(item.name)
        .crumb("Apps", Route::Apps)
        .crumb(list.0, list.1)
        .summary(item.says);
    let recipe = match item.gives {
        Gives::App(recipe) => recipe,
        Gives::Database(kind) => {
            let to = Route::DatabaseNew(Some(kind));
            return page.with(
                Empty::new(
                    "Havn looks after this itself",
                    "It makes the database, backs it up and gives apps its address.",
                )
                .action(Button::go("New database", to).primary()),
            );
        }
        Gives::Bucket => {
            return page.with(
                Empty::new(
                    "This is part of Havn",
                    "Make a bucket, and link it to an app or make a key to it.",
                )
                .action(Button::go("Object storage", Route::Storage).primary()),
            );
        }
    };
    page.with(Block::Columns {
        wide: vec![form(&state.draft, item, &recipe, v), then(&recipe)],
        side: vec![gets(&state.draft, item, &recipe, v)],
    })
}

fn form(draft: &Draft, item: &Item, recipe: &Recipe, v: &View) -> Block {
    let name = draft.name(item);
    let problem = draft
        .refused_name
        .clone()
        .or_else(|| v.data.market_name_problem(&name, recipe));
    let mut fields = vec![
        Field::new("Name", name.clone(), |typed| Msg::Name(typed).into())
            .help("What the app is called here. It becomes part of its address and cannot be changed later.")
            .error(problem),
    ];
    fields.extend(server(draft, recipe, v));
    let installing = v.sending(|command| matches!(command, Command::Apps(Cmd::Install(_))));
    let mut card = Card::new("Install").with(Form {
        fields,
        submit: Button::send(
            format!("Install {}", item.name),
            Msg::Install(item.id.to_owned()),
        )
        .primary()
        .busy_if(installing),
        cancel: Some(Button::go("Cancel", Route::Market(None)).quiet()),
        note: Some(text(
            "It becomes an app like your own: its variables, limits, domains and volumes can be changed afterwards.",
        )),
    });
    if let Some(refused) = &draft.refused {
        card = card.with(Notice::new(Tone::Bad, refused.clone()));
    }
    let place = &v.data.system.installation;
    if recipe.https_only && !gets_https(place, v.data.capabilities.proxy) {
        card = card.with(Notice::new(
            Tone::Warn,
            format!(
                "{} works only at an address that begins with https, and the default address of an app does not on this server. Give the app a domain of its own after installing.",
                item.name
            ),
        ));
    }
    card.into()
}

/// The server to put it on, where there is a choice, or where the only one
/// cannot take it.
fn server(draft: &Draft, recipe: &Recipe, v: &View) -> Option<Field> {
    let nodes = &v.data.cluster.nodes;
    let picked = nodes.iter().find(|node| node.name == draft.node);
    let picked = picked
        .or_else(|| v.data.host_for(recipe))
        .or(nodes.first())?;
    let problem = v.data.cannot_host(picked, recipe);
    if nodes.len() == 1 && problem.is_none() {
        return None;
    }
    let label = |node: &Node| match v.data.cannot_host(node, recipe) {
        None => node.name.clone(),
        Some(why) => format!("{}: cannot take it, {why}", node.name),
    };
    Some(
        Field::new("Server", picked.name.clone(), |typed| {
            Msg::Node(typed).into()
        })
        .select(nodes.iter().map(|node| (node.name.clone(), label(node))))
        .help("Its data is on this server's disk and stays there.")
        .error(problem.map(|why| format!("{} {why}.", picked.name))),
    )
}

fn gets(draft: &Draft, item: &Item, recipe: &Recipe, v: &View) -> Block {
    let suffix = &v.data.system.installation.suffix;
    let address = default_address(&draft.name(item), suffix);
    let mut lines = vec![
        ("Address", Text::new().mono(address)),
        ("Image", Text::new().mono(recipe.image)),
    ];
    if let Some(kind) = recipe.database {
        lines.push(("Database", text(format!("{}, of its own", kind.label()))));
    }
    if !recipe.volumes.is_empty() {
        let paths: Vec<&str> = recipe.volumes.iter().map(|mount| mount.path).collect();
        lines.push(("Volumes", Text::new().mono(paths.join(", "))));
    }
    lines.push((
        "Memory",
        text(format!("{} at most", format::bytes(recipe.memory()))),
    ));
    lines.push((
        "Disk",
        text(format!(
            "{} free to begin with",
            format::bytes(recipe.disk())
        )),
    ));
    if recipe.alone {
        lines.push((
            "Deploys",
            text(
                "Each one stops the running copy before it starts the new one. Two copies cannot have its files open.",
            ),
        ));
    }
    let mut line = format!("havn market:install {}", item.id);
    if draft.name(item) != item.id {
        line = format!("{line} {}", draft.name(item));
    }
    lines.push(("Command line", Text::new().mono(line)));
    Card::new("What it gets").with(facts(lines)).into()
}

fn then(recipe: &Recipe) -> Block {
    Card::new("Once it runs").with_all(to_know(recipe)).into()
}

fn to_know(recipe: &Recipe) -> Vec<Block> {
    let first = Block::Para(text(recipe.first));
    let manual = Text::new().mono(recipe.manual);
    vec![first, facts([("Its manual", manual)])]
}

// ---- on the page of an app that was installed ----

/// What a person has to know of an app that came from the marketplace.
pub fn about(app: &str, v: &View) -> Option<Block> {
    let (item, recipe) = v.data.config.of(app)?.installed_from()?;
    Some(
        Card::new(format!("{}, from the marketplace", item.name))
            .with_all(to_know(&recipe))
            .with(Block::Buttons(vec![Button::go(
                "Its variables",
                Route::App(app.to_owned(), AppTab::Variables),
            )]))
            .into(),
    )
}
