//! Every place in the UI, and its address.
//!
//! A route is plain data. The rendering crate keeps the browser's address
//! bar in step with it through [`Route::path`] and [`Route::parse`]; no
//! router library is involved, so nothing here belongs to a UI framework.

use crate::data::databases::Kind;
use crate::data::market::Category;

/// The pages of one app.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AppTab {
    Overview,
    Logs,
    Jobs,
    Variables,
    Domains,
    Runtime,
    Deploy,
}

impl AppTab {
    pub const ALL: [AppTab; 7] = [
        Self::Overview,
        Self::Logs,
        Self::Jobs,
        Self::Variables,
        Self::Domains,
        Self::Runtime,
        Self::Deploy,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Logs => "Logs",
            Self::Jobs => "Jobs",
            Self::Variables => "Variables",
            Self::Domains => "Domains",
            Self::Runtime => "Scaling and health",
            Self::Deploy => "Deploy",
        }
    }

    const fn slug(self) -> &'static str {
        match self {
            Self::Overview => "",
            Self::Logs => "logs",
            Self::Jobs => "jobs",
            Self::Variables => "variables",
            Self::Domains => "domains",
            Self::Runtime => "runtime",
            Self::Deploy => "deploy",
        }
    }
}

/// The pages under Admin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AdminTab {
    People,
    Tokens,
    Sessions,
    Audit,
    Nodes,
    Rules,
    System,
}

impl AdminTab {
    pub const ALL: [AdminTab; 7] = [
        Self::People,
        Self::Tokens,
        Self::Sessions,
        Self::Audit,
        Self::Nodes,
        Self::Rules,
        Self::System,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::People => "People",
            Self::Tokens => "Tokens",
            Self::Sessions => "Sessions",
            Self::Audit => "Audit log",
            Self::Nodes => "Servers",
            Self::Rules => "Rules",
            Self::System => "Havn itself",
        }
    }

    const fn slug(self) -> &'static str {
        match self {
            Self::People => "people",
            Self::Tokens => "tokens",
            Self::Sessions => "sessions",
            Self::Audit => "audit",
            Self::Nodes => "nodes",
            Self::Rules => "rules",
            Self::System => "system",
        }
    }
}

/// The views of the one place for alerts and advice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AttentionTab {
    /// What needs a person now: open alerts, then open advice.
    Now,
    /// Alerts someone acknowledged, and alerts whose cause went away.
    Alerts,
    /// What became of earlier advice.
    Advice,
    /// What raises an alert and where alerts go.
    Settings,
}

impl AttentionTab {
    pub const ALL: [AttentionTab; 4] = [Self::Now, Self::Alerts, Self::Advice, Self::Settings];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Now => "Now",
            Self::Alerts => "Earlier alerts",
            Self::Advice => "Past advice",
            Self::Settings => "Alert settings",
        }
    }

    const fn slug(self) -> &'static str {
        match self {
            Self::Now => "",
            Self::Alerts => "alerts",
            Self::Advice => "advice",
            Self::Settings => "settings",
        }
    }
}

/// The entries of the main menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    Fleet,
    Apps,
    Attention,
    Databases,
    Analytics,
    Admin,
}

impl Section {
    pub const ALL: [Section; 6] = [
        Self::Fleet,
        Self::Apps,
        Self::Attention,
        Self::Databases,
        Self::Analytics,
        Self::Admin,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Fleet => "Fleet",
            Self::Apps => "Apps",
            Self::Attention => "Attention",
            Self::Databases => "Databases",
            Self::Analytics => "Analytics",
            Self::Admin => "Admin",
        }
    }

    pub fn home(self) -> Route {
        match self {
            Self::Fleet => Route::Fleet,
            Self::Apps => Route::Apps,
            Self::Attention => Route::Attention(AttentionTab::Now),
            Self::Databases => Route::Databases,
            Self::Analytics => Route::Analytics,
            Self::Admin => Route::Admin(AdminTab::People),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Route {
    Fleet,
    /// One server, by name.
    Node(String),
    Apps,
    App(String, AppTab),
    /// One deploy of an app, by its number.
    Deploy(String, u32),
    /// One container, by id.
    Container(String),
    /// Alerts and the advisor's suggestions, in one place.
    Attention(AttentionTab),
    /// What can be installed, all of it or one kind of thing.
    Market(Option<Category>),
    /// One entry of the marketplace, by its id.
    MarketItem(String),
    Databases,
    /// The form for a new database, of this kind if one was picked.
    DatabaseNew(Option<Kind>),
    Database(String),
    Storage,
    /// The backups of one volume of an app, by the volume's name.
    Volume(String),
    Analytics,
    Admin(AdminTab),
    Account,
    SignIn,
    /// An address that names nothing; keeps what was asked for.
    NotFound(String),
}

impl Route {
    pub fn app(name: impl Into<String>) -> Self {
        Route::App(name.into(), AppTab::Overview)
    }

    /// The address shown in the browser. Names are percent-encoded.
    pub fn path(&self) -> String {
        match self {
            Route::Fleet => "/".to_owned(),
            Route::Node(name) => format!("/nodes/{}", encode(name)),
            Route::Apps => "/apps".to_owned(),
            Route::App(app, AppTab::Overview) => format!("/apps/{}", encode(app)),
            Route::App(app, tab) => format!("/apps/{}/{}", encode(app), tab.slug()),
            Route::Deploy(app, id) => format!("/apps/{}/deploys/{id}", encode(app)),
            Route::Container(id) => format!("/containers/{}", encode(id)),
            Route::Attention(AttentionTab::Now) => "/attention".to_owned(),
            Route::Attention(tab) => format!("/attention/{}", tab.slug()),
            Route::Databases => "/databases".to_owned(),
            Route::Market(None) => "/marketplace".to_owned(),
            Route::Market(Some(category)) => format!("/marketplace/{}", category.slug()),
            Route::MarketItem(id) => format!("/marketplace/{}", encode(id)),
            Route::DatabaseNew(None) => "/databases/new".to_owned(),
            Route::DatabaseNew(Some(kind)) => format!("/databases/new/{}", kind.slug()),
            Route::Database(name) => format!("/databases/{}", encode(name)),
            Route::Storage => "/storage".to_owned(),
            Route::Volume(name) => format!("/volumes/{}", encode(name)),
            Route::Analytics => "/analytics".to_owned(),
            Route::Admin(tab) => format!("/admin/{}", tab.slug()),
            Route::Account => "/account".to_owned(),
            Route::SignIn => "/sign-in".to_owned(),
            Route::NotFound(path) => path.clone(),
        }
    }

    /// The route an address names. Anything unknown is [`Route::NotFound`],
    /// so a mistyped or outdated link lands on a page that says so.
    pub fn parse(path: &str) -> Self {
        let clean = path.split(['?', '#']).next().unwrap_or_default();
        let parts: Vec<String> = clean
            .split('/')
            .filter(|part| !part.is_empty())
            .map(decode)
            .collect();
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        let app_tab = |slug: &str| {
            AppTab::ALL
                .into_iter()
                .find(|tab| tab.slug() == slug && !slug.is_empty())
        };

        match parts.as_slice() {
            [] => Route::Fleet,
            ["nodes", name] => Route::Node((*name).to_owned()),
            ["apps"] => Route::Apps,
            ["apps", app] => Route::app(*app),
            ["apps", app, "deploys", id] => match id.parse() {
                Ok(id) => Route::Deploy((*app).to_owned(), id),
                Err(_) => Route::NotFound(path.to_owned()),
            },
            ["apps", app, tab] => match app_tab(tab) {
                Some(tab) => Route::App((*app).to_owned(), tab),
                None => Route::NotFound(path.to_owned()),
            },
            ["containers", id] => Route::Container((*id).to_owned()),
            ["attention"] => Route::Attention(AttentionTab::Now),
            ["attention", tab] => match AttentionTab::ALL
                .into_iter()
                .find(|t| t.slug() == *tab && !tab.is_empty())
            {
                Some(tab) => Route::Attention(tab),
                None => Route::NotFound(path.to_owned()),
            },
            ["databases"] => Route::Databases,
            ["marketplace"] => Route::Market(None),
            // No entry is called what a category is.
            ["marketplace", name] => match Category::from_slug(name) {
                Some(category) => Route::Market(Some(category)),
                None => Route::MarketItem((*name).to_owned()),
            },
            ["databases", "new"] => Route::DatabaseNew(None),
            ["databases", "new", kind] => match Kind::from_slug(kind) {
                Some(kind) => Route::DatabaseNew(Some(kind)),
                None => Route::NotFound(path.to_owned()),
            },
            ["databases", name] => Route::Database((*name).to_owned()),
            ["storage"] => Route::Storage,
            ["volumes", name] => Route::Volume((*name).to_owned()),
            ["analytics"] => Route::Analytics,
            ["admin"] => Route::Admin(AdminTab::People),
            ["admin", tab] => match AdminTab::ALL.into_iter().find(|t| t.slug() == *tab) {
                Some(tab) => Route::Admin(tab),
                None => Route::NotFound(path.to_owned()),
            },
            ["account"] => Route::Account,
            ["sign-in"] => Route::SignIn,
            _ => Route::NotFound(path.to_owned()),
        }
    }

    /// The menu entry that is lit while this route is open.
    pub fn section(&self) -> Option<Section> {
        match self {
            Route::Fleet | Route::Node(_) | Route::Container(_) => Some(Section::Fleet),
            Route::Apps
            | Route::App(..)
            | Route::Deploy(..)
            | Route::Market(_)
            | Route::MarketItem(_) => Some(Section::Apps),
            Route::Attention(_) => Some(Section::Attention),
            Route::Databases
            | Route::DatabaseNew(_)
            | Route::Database(_)
            | Route::Storage
            | Route::Volume(_) => Some(Section::Databases),
            Route::Analytics => Some(Section::Analytics),
            Route::Admin(_) => Some(Section::Admin),
            Route::Account | Route::SignIn | Route::NotFound(_) => None,
        }
    }
}

/// Percent-encodes everything but letters, digits and `-._~`.
fn encode(part: &str) -> String {
    let mut out = String::with_capacity(part.len());
    for byte in part.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn decode(part: &str) -> String {
    let bytes = part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = (bytes[index] == b'%')
            .then(|| part.get(index + 1..index + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                index += 3;
            }
            None => {
                out.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::market;

    fn samples() -> Vec<Route> {
        let mut routes = vec![
            Route::Fleet,
            Route::Node("tor-1".into()),
            Route::Apps,
            Route::Deploy("booking-api".into(), 41),
            Route::Container("booking-api-web-r14-0".into()),
            Route::Databases,
            Route::Market(None),
            Route::DatabaseNew(None),
            Route::Database("pg-shop".into()),
            Route::Storage,
            Route::Volume("shop-data-1a2b3c4d".into()),
            Route::Analytics,
            Route::Account,
            Route::SignIn,
        ];
        routes.extend(Category::ALL.map(|category| Route::Market(Some(category))));
        routes.extend(market::ITEMS.map(|item| Route::MarketItem(item.id.into())));
        routes.extend(Kind::ALL.map(|kind| Route::DatabaseNew(Some(kind))));
        routes.extend(AppTab::ALL.map(|tab| Route::App("booking-api".into(), tab)));
        routes.extend(AdminTab::ALL.map(Route::Admin));
        routes.extend(AttentionTab::ALL.map(Route::Attention));
        routes
    }

    #[test]
    fn a_message_about_an_alert_links_to_the_pages_there_are() {
        use crate::data::alerts::{EARLIER_PAGE, PAGE};
        assert_eq!(Route::parse(PAGE), Route::Attention(AttentionTab::Now));
        assert_eq!(
            Route::parse(EARLIER_PAGE),
            Route::Attention(AttentionTab::Alerts)
        );
    }

    #[test]
    fn every_route_survives_its_own_address() {
        for route in samples() {
            assert_eq!(Route::parse(&route.path()), route, "{}", route.path());
        }
    }

    #[test]
    fn odd_names_are_encoded_and_come_back() {
        let route = Route::Node("a b/ø?#%".into());
        assert_eq!(route.path(), "/nodes/a%20b%2F%C3%B8%3F%23%25");
        assert_eq!(Route::parse(&route.path()), route);
    }

    #[test]
    fn unknown_addresses_say_so_and_keep_what_was_asked() {
        assert_eq!(Route::parse("/nope"), Route::NotFound("/nope".into()));
        assert_eq!(
            Route::parse("/apps/x/bogus"),
            Route::NotFound("/apps/x/bogus".into())
        );
        assert_eq!(
            Route::parse("/apps/x/deploys/abc"),
            Route::NotFound("/apps/x/deploys/abc".into())
        );
        assert_eq!(
            Route::parse("/admin/unknown"),
            Route::NotFound("/admin/unknown".into())
        );
    }

    #[test]
    fn queries_trailing_slashes_and_bad_escapes_are_tolerated() {
        assert_eq!(Route::parse("/apps/?q=1"), Route::Apps);
        assert_eq!(Route::parse("/apps/shop/#top"), Route::app("shop"));
        assert_eq!(Route::parse("/nodes/100%"), Route::Node("100%".into()));
        assert_eq!(Route::parse(""), Route::Fleet);
    }

    #[test]
    fn a_database_called_new_cannot_shadow_the_form() {
        // The name `new` is reserved; the databases screen refuses it.
        assert_eq!(Route::parse("/databases/new"), Route::DatabaseNew(None));
    }
}
