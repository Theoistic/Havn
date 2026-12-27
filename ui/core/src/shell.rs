//! What surrounds every page: the menu, the banners that hold on every
//! screen, search, passing messages, and signing in again.

use crate::action::Action;
use crate::clock;
use crate::data::cluster::NodeState;
use crate::data::market::ITEMS;
use crate::data::{Command, session};
use crate::kit::{
    Button, Dialog, Empty, Field, FieldKind, Frame, MenuItem, Notice, Page, Palette, SearchHit,
    Text, Toast, Tone, text,
};
use crate::route::{AdminTab, AppTab, AttentionTab, Route, Section};
use crate::screens::attention;
use crate::ui::{Cx, Link, Said, Ui, View};

#[derive(Clone, Debug, Default)]
pub struct State {
    /// What is typed into search; `None` while search is closed.
    pub search: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    OpenSearch,
    CloseSearch,
    Search(String),
    /// Take a passing message off the screen.
    Dismiss(u64),
    SignInAgain,
    /// Ask now whether the server is back, without waiting for the retry.
    TryNow,
}

pub fn update(state: &mut State, said: &mut Vec<Said>, msg: Msg, cx: &mut Cx) {
    match msg {
        Msg::OpenSearch => {
            if cx.data.session.signed_in() {
                state.search = Some(String::new());
            }
        }
        Msg::CloseSearch => state.search = None,
        Msg::Search(query) => state.search = Some(query),
        Msg::Dismiss(id) => said.retain(|said| said.id != id),
        Msg::SignInAgain => cx.send(session::Cmd::SignIn),
        Msg::TryNow => cx.send(session::Cmd::Ping),
    }
}

/// Shown over the page when the session ended. The page underneath keeps
/// everything that was typed.
pub fn session_ended() -> Dialog {
    Dialog {
        title: "Your session ended".to_owned(),
        body: vec![
            text("Sign in again to carry on. What you typed on this page is kept, and nothing was sent after the session ended.")
                .into(),
        ],
        confirm: Button::new("Sign in again", Msg::SignInAgain).primary(),
        cancel: Button::go("Go to the sign-in page", Route::SignIn).quiet(),
    }
}

pub fn frame(ui: &Ui, route: &Route, page: Page, view: &View) -> Frame {
    let data = view.data;
    let section = route.section();
    let menu = Section::ALL
        .into_iter()
        .map(|entry| MenuItem {
            label: entry.label().to_owned(),
            to: entry.home(),
            on: section == Some(entry),
            badge: match entry {
                Section::Attention => attention::badge(data),
                _ => None,
            },
        })
        .collect();

    let mut banners = Vec::new();
    if ui.link == Link::Outdated {
        banners.push(Notice::new(
            Tone::Warn,
            Text::new().toned(Tone::Warn, "Havn was updated. ").and(
                "Reload the page. What you see is from before the update, and nothing is sent.",
            ),
        ));
    }
    if let Link::Lost { since } = ui.link {
        let asking =
            view.sending(|command| matches!(command, Command::Session(session::Cmd::Ping)));
        banners.push(
            Notice::new(
                Tone::Warn,
                Text::new()
                    .toned(Tone::Warn, "Connection lost. ")
                    .and(format!(
                        "What you see is from {}. Nothing is sent until the connection is back.",
                        view.clock().time_s(since)
                    )),
            )
            .action(Button::new("Try now", Msg::TryNow).busy_if(asking)),
        );
    }
    for node in &data.cluster.nodes {
        if let NodeState::NotReporting { since } = node.state {
            banners.push(
                Notice::new(
                    Tone::Warn,
                    Text::new()
                        .toned(Tone::Warn, format!("{} has not reported for {}. ", node.name, silence(view, since)))
                        .and("Its containers may still be running; Havn cannot check, so they show as unknown."),
                )
                .action(Button::go(format!("Open {}", node.name), Route::Node(node.name.clone()))),
            );
        }
    }

    Frame {
        chrome: *route != Route::SignIn,
        menu,
        cluster: data.cluster.name.clone(),
        zone: format!("Times in {}", view.clock().zone.label()),
        initials: data.session.initials.clone(),
        search: Button::new("Search or jump to", Msg::OpenSearch),
        account: Route::Account,
        banners,
        page,
        palette: ui.shell.search.as_deref().map(|query| palette(query, view)),
        toasts: ui
            .said
            .iter()
            .map(|said| Toast {
                id: said.id,
                tone: said.tone,
                text: said.text.clone(),
                dismiss: Button::new("Dismiss", Msg::Dismiss(said.id)).quiet(),
            })
            .collect(),
    }
}

fn silence(view: &View, since: havn_types::Timestamp) -> String {
    clock::span(view.now().duration_since(since).as_secs().max(1))
}

/// Everything search can open, before filtering: `(group, label, note, route)`.
fn everything(view: &View) -> Vec<(&'static str, String, String, Route)> {
    let data = view.data;
    let mut items = Vec::new();
    for app in &data.apps {
        let state = data.app_state(app).label().to_lowercase();
        items.push(("Apps", app.name.clone(), state, Route::app(&app.name)));
    }
    for node in &data.cluster.nodes {
        let state = if node.state.is_reporting() {
            node.os.family()
        } else {
            "not reporting"
        };
        items.push((
            "Servers",
            node.name.clone(),
            state.to_owned(),
            Route::Node(node.name.clone()),
        ));
    }
    for container in &data.cluster.containers {
        items.push((
            "Containers",
            container.id.clone(),
            format!("{} on {}", container.state.label(), container.node),
            Route::Container(container.id.clone()),
        ));
    }
    for database in &data.databases.list {
        items.push((
            "Databases",
            database.name.clone(),
            format!("on {}", database.node),
            Route::Database(database.name.clone()),
        ));
    }
    for bucket in &data.storage.buckets {
        items.push((
            "Storage",
            bucket.name.clone(),
            "bucket".to_owned(),
            Route::Storage,
        ));
    }
    for held in &data.volumes.list {
        let name = held.name().to_owned();
        let of = format!("volume of {}", held.app);
        items.push(("Storage", name.clone(), of, Route::Volume(name)));
    }
    for section in Section::ALL {
        items.push((
            "Pages",
            section.label().to_owned(),
            String::new(),
            section.home(),
        ));
    }
    for tab in AdminTab::ALL {
        items.push((
            "Pages",
            format!("Admin: {}", tab.label()),
            String::new(),
            Route::Admin(tab),
        ));
    }
    for (label, route) in [
        ("Earlier alerts", Route::Attention(AttentionTab::Alerts)),
        ("Past advice", Route::Attention(AttentionTab::Advice)),
        ("Alert settings", Route::Attention(AttentionTab::Settings)),
        ("Marketplace", Route::Market(None)),
        ("New database", Route::DatabaseNew(None)),
        ("Object storage", Route::Storage),
        ("Your account", Route::Account),
    ] {
        items.push(("Pages", label.to_owned(), String::new(), route));
    }
    for item in &ITEMS {
        items.push((
            "Marketplace",
            item.name.to_owned(),
            item.category.label().to_owned(),
            Route::MarketItem(item.id.to_owned()),
        ));
    }
    for app in &data.apps {
        for tab in AppTab::ALL.into_iter().skip(1) {
            items.push((
                "App pages",
                format!("{}: {}", app.name, tab.label()),
                String::new(),
                Route::App(app.name.clone(), tab),
            ));
        }
    }
    items
}

fn palette(query: &str, view: &View) -> Palette {
    const MOST: usize = 12;
    let needle = query.trim().to_lowercase();
    let all = everything(view);
    let hits: Vec<SearchHit> = all
        .into_iter()
        // With nothing typed, offer the places people go most.
        .filter(|(group, label, note, _)| {
            if needle.is_empty() {
                matches!(*group, "Apps" | "Servers")
            } else {
                label.to_lowercase().contains(&needle) || note.to_lowercase().contains(&needle)
            }
        })
        .take(MOST)
        .map(|(group, label, note, route)| SearchHit {
            group: group.to_owned(),
            label: Text::new().mono(label.clone()),
            note,
            button: Button::go(label, route),
        })
        .collect();

    let empty = hits.is_empty().then(|| {
        Empty::new(
            format!("Nothing called \"{}\"", query.trim()),
            "Search finds apps, servers, containers, databases, buckets, volumes and pages by name. It does not read log lines: those are searched on an app's Logs page.",
        )
    });

    Palette {
        field: Field::new("Search", query, |typed| Action::Shell(Msg::Search(typed)))
            .kind(FieldKind::Search)
            .placeholder("An app, a server, a container or a page"),
        hits,
        empty,
        close: Button::new("Close", Msg::CloseSearch).quiet(),
    }
}
