//! The screens. One module each, all of the same shape:
//!
//! ```ignore
//! pub struct State { … }   // what the screen remembers: a filter, an open form
//! pub enum Msg { … }       // what a person can do on it
//! pub fn view(state: &State, …, v: &View) -> Page
//! pub fn update(state: &mut State, msg: Msg, cx: &mut Cx)
//! pub fn done(state: &mut State, command: &Command, outcome: &Outcome, cx: &mut Cx)
//! ```
//!
//! `view` only reads; `update` changes the screen's own state and sends
//! commands; `done` hears the answer to every command (most screens ignore
//! most of them). State is thrown away when the person goes elsewhere, so
//! keep nothing in it that must outlive the page.

use crate::data::apps::command_text;
use crate::data::{Command, Outcome};
use crate::kit::{Button, Empty, Page, Tab, Text, text};
use crate::route::{AdminTab, AppTab, Route};
use crate::ui::{Cx, View};

// Written out, not made by the macro below: rustfmt finds files only through
// plain `mod` lines.
pub mod account;
pub mod advisor;
pub mod alerts;
pub mod analytics;
pub mod app;
pub mod apps;
pub mod attention;
pub mod audit;
pub mod channels;
pub mod cleaning;
pub mod container;
pub mod databases;
pub mod deploy_access;
pub mod deploy_config;
pub mod deploy_run;
pub mod domains;
pub mod fleet;
pub mod jobs;
pub mod logs;
pub mod market;
pub mod node;
pub mod nodes;
pub mod people;
pub mod release_command;
pub mod rules;
pub mod runtime;
pub mod sessions;
pub mod sign_in;
pub mod stop_first;
pub mod storage;
pub mod system;
pub mod target;
pub mod tokens;
pub mod variables;
pub mod volumes;

macro_rules! screens {
    ($($module:ident => $variant:ident),* $(,)?) => {
        /// What each screen remembers between two renders.
        #[derive(Clone, Debug, Default)]
        pub struct Screens {
            $(pub $module: $module::State,)*
        }

        /// Something a person did on a screen.
        #[derive(Clone, Debug, PartialEq)]
        pub enum Msg {
            $($variant($module::Msg),)*
        }

        $(impl From<$module::Msg> for crate::action::Action {
            fn from(msg: $module::Msg) -> Self {
                crate::action::Action::Screen(Msg::$variant(msg))
            }
        })*

        impl Screens {
            pub fn update(&mut self, msg: Msg, cx: &mut Cx) {
                match msg {
                    $(Msg::$variant(msg) => $module::update(&mut self.$module, msg, cx),)*
                }
            }

            /// Every screen hears every answer and picks out its own.
            pub fn done(&mut self, command: &Command, outcome: &Outcome, cx: &mut Cx) {
                $($module::done(&mut self.$module, command, outcome, cx);)*
            }
        }
    };
}

screens! {
    fleet => Fleet,
    node => Node,
    apps => Apps,
    market => Market,
    app => App,
    logs => Logs,
    jobs => Jobs,
    variables => Variables,
    domains => Domains,
    runtime => Runtime,
    deploy_config => DeployConfig,
    deploy_access => DeployAccess,
    release_command => ReleaseCommand,
    stop_first => StopFirst,
    deploy_run => DeployRun,
    container => Container,
    advisor => Advisor,
    alerts => Alerts,
    channels => Channels,
    analytics => Analytics,
    databases => Databases,
    storage => Storage,
    volumes => Volumes,
    people => People,
    tokens => Tokens,
    sessions => Sessions,
    audit => Audit,
    nodes => Nodes,
    cleaning => Cleaning,
    rules => Rules,
    system => System,
    account => Account,
    sign_in => SignIn,
}

impl Screens {
    /// The screens as somebody who comes to `route` finds them.
    pub fn at(route: &Route) -> Self {
        let mut screens = Self::default();
        if let Route::DatabaseNew(Some(kind)) = route {
            screens.databases.draft = databases::Draft::of(*kind);
        }
        screens
    }

    /// The page at `route`.
    pub fn view(&self, route: &Route, v: &View) -> Page {
        let mut page = match route {
            Route::Fleet => fleet::view(&self.fleet, v),
            Route::Node(name) => node::view(&self.node, name, v),
            Route::Apps => apps::view(&self.apps, v),
            Route::App(app, tab) => match tab {
                AppTab::Overview => app::view(&self.app, app, v),
                AppTab::Logs => logs::view(&self.logs, app, v),
                AppTab::Jobs => jobs::view(&self.jobs, app, v),
                AppTab::Variables => variables::view(&self.variables, app, v),
                AppTab::Domains => domains::view(&self.domains, app, v),
                AppTab::Runtime => runtime::view(&self.runtime, app, v),
                AppTab::Deploy => deploy_config::view(
                    &self.deploy_config,
                    &self.deploy_access,
                    &self.release_command,
                    app,
                    v,
                ),
            },
            Route::Deploy(app, id) => deploy_run::view(&self.deploy_run, app, *id, v),
            Route::Container(id) => container::view(&self.container, id, v),
            Route::Attention(tab) => {
                attention::view(*tab, &self.alerts, &self.channels, &self.advisor, v)
            }
            Route::Databases => databases::view(&self.databases, v),
            Route::Market(category) => market::view(&self.market, *category, v),
            Route::MarketItem(id) => market::one(&self.market, id, v),
            Route::DatabaseNew(_) => databases::new(&self.databases, v),
            Route::Database(name) => databases::detail(&self.databases, name, v),
            Route::Storage => storage::view(&self.storage, v),
            Route::Volume(name) => volumes::view(&self.volumes, name, v),
            Route::Analytics => analytics::view(&self.analytics, v),
            Route::Admin(tab) => match tab {
                AdminTab::People => people::view(&self.people, v),
                AdminTab::Tokens => tokens::view(&self.tokens, v),
                AdminTab::Sessions => sessions::view(&self.sessions, v),
                AdminTab::Audit => audit::view(&self.audit, v),
                AdminTab::Nodes => nodes::view(&self.nodes, &self.cleaning, v),
                AdminTab::Rules => rules::view(&self.rules, v),
                AdminTab::System => system::view(&self.system, &self.domains, v),
            },
            Route::Account => account::view(&self.account, v),
            Route::SignIn => sign_in::view(&self.sign_in, v),
            Route::NotFound(path) => not_found(path),
        };
        use crate::kit::{Notice, Tone};
        if v.data.capabilities.save_failed {
            page = page.notice(Notice::new(
                Tone::Bad,
                match v.data.capabilities.last_saved {
                    Some(at) => format!("Changes are unsaved. Last successful save at {}. Check the disk before restarting Havn.", v.at(at)),
                    None => "Changes are unsaved. Check the server log and disk before restarting Havn.".to_owned(),
                },
            ));
        }
        if v.data.capabilities.audit_pending {
            page = page.notice(Notice::new(
                Tone::Warn,
                "Audit entries are waiting for disk access. Havn will retry automatically.",
            ));
        }
        page
    }
}

// ---- pieces several screens share ----

/// How a command a person types is run, for the help under its field: that
/// of a process, a job, a release command or a one-off command.
pub const IN_A_SHELL: &str = "Runs in the shell of the image, with the app's variables, in place of the image's entrypoint. If the command needs what the entrypoint does, call it: /entrypoint.sh bin/worker. Pages and logs show the command, so a password belongs under Variables.";

/// What a process runs, in a table.
pub fn command(command: &str) -> Text {
    let said = command_text(command);
    if command.is_empty() {
        Text::new().muted(said)
    } else {
        Text::new().mono(said)
    }
}

/// A whole number typed into a field, if it is one and in `range`.
pub fn number(
    typed: &str,
    range: &std::ops::RangeInclusive<u64>,
    unit: &str,
) -> Result<u64, String> {
    match typed.trim().parse::<u64>() {
        Ok(value) if range.contains(&value) => Ok(value),
        _ => Err(format!(
            "A whole number of {unit}, from {} to {}.",
            range.start(),
            range.end()
        )),
    }
}

/// The page for an address that names nothing.
pub fn not_found(path: &str) -> Page {
    Page::new("Nothing here")
        .with(
            Empty::new(
                "This address does not lead anywhere",
                Text::new()
                    .mono(path)
                    .and(" is not a page of Havn. The link may be old, or mistyped."),
            )
            .action(Button::go("Go to the fleet", Route::Fleet)),
        )
        .missing()
}

/// The page for something that was asked for by name and is not there:
/// deleted meanwhile, renamed, or never existed.
pub fn missing(kind: &str, name: &str, list: (&str, Route)) -> Page {
    let (list_label, list_route) = list;
    Page::new(format!("No {kind} called {name}"))
        .crumb(list_label, list_route.clone())
        .with(
            Empty::new(
                format!("There is no {kind} called {name}"),
                text("It may have been deleted or renamed since this link was made."),
            )
            .action(Button::go(
                format!("See all {}", list_label.to_lowercase()),
                list_route,
            )),
        )
        .missing()
}

/// Those of `apps` that still exist, each a link to its page; `none` when
/// there is not one.
pub fn app_links(apps: &[String], none: &str, v: &View) -> Text {
    let mut line = Text::new();
    for (index, app) in v.data.still_there(apps).into_iter().enumerate() {
        if index > 0 {
            line = line.and(", ");
        }
        let page = Route::app(&app);
        line = line.link(app, page);
    }
    if line.is_empty() {
        return Text::new().muted(none);
    }
    line
}

/// The frame every page of one app shares: the way back, the title, the tabs.
pub fn app_page(app: &str, tab: AppTab) -> Page {
    let title = match tab {
        AppTab::Overview => app.to_owned(),
        other => format!("{app}: {}", other.label().to_lowercase()),
    };
    let mut page = Page::new(title).crumb("Apps", Route::Apps);
    if tab != AppTab::Overview {
        page = page.crumb(app, Route::app(app));
    }
    page.tabs(
        AppTab::ALL
            .into_iter()
            .map(|entry| Tab {
                label: entry.label().to_owned(),
                to: Route::App(app.to_owned(), entry),
                on: entry == tab,
            })
            .collect(),
    )
}

/// The frame every admin page shares.
pub fn admin_page(tab: AdminTab) -> Page {
    Page::new(tab.label()).tabs(
        AdminTab::ALL
            .into_iter()
            .map(|entry| Tab {
                label: entry.label().to_owned(),
                to: Route::Admin(entry),
                on: entry == tab,
            })
            .collect(),
    )
}

/// The freeze window that applies now, with the moment deploys are allowed
/// again.
pub fn freeze(v: &View) -> Option<(String, String)> {
    let system = &v.data.system;
    let freeze = system.frozen(v.now())?;
    let until = system.frozen_until(v.now()).map_or_else(
        || "further notice".to_owned(),
        |until| v.clock().stamp(until),
    );
    Some((freeze.name.clone(), until))
}
