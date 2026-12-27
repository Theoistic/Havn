//! The marketplace: images that many people run, each with what it takes to
//! run it here.
//!
//! An entry is a recipe. Installing one makes an ordinary app of it, with
//! its volumes, its variables and a database of its own where it needs one,
//! and deploys it: nothing about such an app is special afterwards, and
//! everything can be changed as in any other. What the marketplace has of
//! databases and buckets leads to those Havn looks after itself.
//!
//! The images carry an exact version, which was tried with exactly this
//! recipe. A new version of Havn brings newer ones for new installations;
//! what is installed stays as it is until a person deploys something else.

use havn_types::ByteSize;
use serde::{Deserialize, Serialize};

use super::apps::{WEB, name_problem};
use super::cluster::Node;
use super::config::{AppConfig, Change, FromDatabase, Health};
use super::databases::{self, Kind, Part};
use super::deploys::{Setup, Source};
use super::{Refusal, Snapshot, Why};

mod items;

pub use items::ITEMS;

/// What an entry is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    Websites,
    Files,
    Databases,
    Analytics,
    Tools,
}

impl Category {
    pub const ALL: [Category; 5] = [
        Self::Websites,
        Self::Files,
        Self::Databases,
        Self::Analytics,
        Self::Tools,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Websites => "Websites and content",
            Self::Files => "Files and storage",
            Self::Databases => "Databases and search",
            Self::Analytics => "Monitoring and analytics",
            Self::Tools => "Tools",
        }
    }

    /// The name in addresses and commands. No entry is called the same.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Websites => "websites",
            Self::Files => "files",
            Self::Databases => "databases",
            Self::Analytics => "analytics",
            Self::Tools => "tools",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|one| one.slug() == slug)
    }
}

/// One entry.
#[derive(Clone, Copy, Debug)]
pub struct Item {
    /// The name in addresses and commands, and what an app of it is called
    /// unless a person says otherwise.
    pub id: &'static str,
    pub name: &'static str,
    pub category: Category,
    /// What it does, in a sentence.
    pub says: &'static str,
    pub gives: Gives,
}

/// What a person gets from an entry.
#[derive(Clone, Copy, Debug)]
pub enum Gives {
    /// An app.
    App(Recipe),
    /// A database that Havn looks after.
    Database(Kind),
    /// A bucket of Havn's own object storage.
    Bucket,
}

/// How an image is run as an app.
#[derive(Clone, Copy, Debug)]
pub struct Recipe {
    pub image: &'static str,
    pub cpu_millis: u32,
    pub memory_mib: u64,
    /// The path that answers once it works.
    pub health: &'static str,
    pub volumes: &'static [Mount],
    /// The kind of database it gets one of its own of.
    pub database: Option<Kind>,
    pub variables: &'static [(&'static str, Value)],
    /// It works only where its address begins with https.
    pub https_only: bool,
    /// Whether a second copy does not start while the first has the volumes
    /// open, so that each deploy has to stop the old one first.
    pub alone: bool,
    /// What a person does first once it runs.
    pub first: &'static str,
    /// Where its makers explain it.
    pub manual: &'static str,
}

/// A volume that an app of the marketplace gets.
#[derive(Clone, Copy, Debug)]
pub struct Mount {
    pub path: &'static str,
    pub gib: u32,
}

/// What a variable is set to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value {
    Is(&'static str),
    /// Letters and digits nobody has seen, kept as a secret.
    Random,
    /// The app's own address, such as `https://blog.apps.example.com`.
    Address,
    /// The name in that address alone.
    Host,
    /// Something of its database.
    Of(Part),
}

/// What a person says to install an entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Install {
    /// The entry, by its [`Item::id`].
    pub item: String,
    /// What the app is to be called.
    pub name: String,
    /// The server its data is on. Empty for the first with room.
    #[serde(default)]
    pub node: String,
}

/// An installation that nothing stands in the way of.
#[derive(Clone, Debug)]
pub struct Plan {
    pub item: &'static Item,
    pub recipe: Recipe,
    pub app: String,
    pub node: String,
    /// The database that is made for it: what it is called, and its kind.
    pub database: Option<(String, Kind)>,
}

impl Plan {
    /// The changes of variables it takes, when the app is reached at
    /// `address`, with `random` for each secret.
    pub fn variables(&self, address: &str, random: impl Fn() -> String) -> Vec<Change> {
        let variables = self.recipe.variables.iter();
        let set = variables.filter_map(|(name, value)| {
            let (value, secret) = match value {
                Value::Is(value) => ((*value).to_owned(), false),
                Value::Random => (random(), true),
                Value::Address => (address.to_owned(), false),
                Value::Host => (host_in(address).to_owned(), false),
                // Those come with the link to the database.
                Value::Of(_) => return None,
            };
            Some(Change::Set {
                name: (*name).to_owned(),
                value,
                secret,
            })
        });
        set.collect()
    }

    /// What makes its database, and links it once that is up.
    pub fn new_database(&self) -> Option<databases::Cmd> {
        let (name, kind) = self.database.clone()?;
        let (memory_mib, disk_gib) = database_size(kind);
        Some(databases::Cmd::Create {
            name,
            kind,
            version: kind.versions()[0].to_owned(),
            node: self.node.clone(),
            memory_mib,
            disk_gib,
            nightly: true,
            link: self.app.clone(),
        })
    }

    /// What is said once it is under way.
    pub fn began(&self) -> String {
        let Self { item, app, .. } = self;
        match &self.database {
            Some((database, _)) => format!(
                "Installing {} as {app}. It starts as soon as its database {database} is ready.",
                item.name
            ),
            None => format!("Installing {} as {app}.", item.name),
        }
    }
}

/// `blog.example.com` of `https://blog.example.com:8443`.
fn host_in(address: &str) -> &str {
    let host = address
        .split_once("://")
        .map_or(address, |(_, place)| place);
    host.split([':', '/']).next().unwrap_or(host)
}

pub fn item(id: &str) -> Option<&'static Item> {
    ITEMS.iter().find(|item| item.id == id)
}

/// The entries of `category`, or all, that have to do with what is typed.
pub fn find(category: Option<Category>, typed: &str) -> impl Iterator<Item = &'static Item> {
    let words: Vec<String> = typed.split_whitespace().map(str::to_lowercase).collect();
    ITEMS
        .iter()
        .filter(move |item| category.is_none_or(|category| item.category == category))
        .filter(move |item| {
            let about = format!("{} {} {}", item.name, item.says, item.category.label());
            let about = about.to_lowercase();
            words.iter().all(|word| about.contains(word))
        })
}

impl Recipe {
    /// The memory it takes with its database.
    pub fn memory(&self) -> ByteSize {
        let database = self.database.map_or(0, |kind| database_size(kind).0);
        ByteSize::mib(self.memory_mib + database)
    }

    /// The disk that is set aside for it, with its database.
    pub fn disk(&self) -> ByteSize {
        let volumes: u64 = self.volumes.iter().map(|mount| u64::from(mount.gib)).sum();
        let database = self.database.map_or(0, |kind| database_size(kind).1);
        ByteSize::gib(volumes + database)
    }

    /// The version in its image's tag, without what else is in there:
    /// `6.85.1` of `ghost:6.85.1-alpine`.
    pub fn version(&self) -> &'static str {
        let (_, tag) = self.image.rsplit_once(':').unwrap_or_default();
        let (version, _) = tag.split_once('-').unwrap_or((tag, ""));
        version.trim_start_matches('v')
    }
}

/// The memory in MiB and the disk in GiB of a database that is made for an
/// app. Both can be changed later.
const fn database_size(kind: Kind) -> (u64, u64) {
    match kind {
        Kind::Postgres => (512, 5),
        Kind::MySql => (1_024, 5),
        Kind::Redis => (256, 1),
    }
}

/// What the database is called that is made for `app`.
fn database_name(app: &str) -> String {
    format!("{app}-db")
}

impl Snapshot {
    /// What keeps `node` from taking an app of `recipe`, if anything does.
    /// Finishes the sentence "tor-1 …".
    pub fn cannot_host(&self, node: &Node, recipe: &Recipe) -> Option<String> {
        if node.os.is_windows() {
            return Some("runs Windows, and this needs Linux".to_owned());
        }
        databases::no_room(self, node, recipe.memory(), recipe.disk())
    }

    /// The first server that can take an app of `recipe`.
    pub fn host_for(&self, recipe: &Recipe) -> Option<&Node> {
        let mut nodes = self.cluster.nodes.iter();
        nodes.find(|node| self.cannot_host(node, recipe).is_none())
    }

    /// What is wrong with `name` for an app of `recipe`, if anything.
    pub fn market_name_problem(&self, name: &str, recipe: &Recipe) -> Option<String> {
        if let Some(problem) = name_problem(name, &self.apps) {
            return Some(problem);
        }
        recipe.database?;
        let database = database_name(name);
        let problem = databases::name_problem(&database, &self.databases)?;
        Some(format!(
            "Its database would be called {database}. {problem}"
        ))
    }

    /// What installing takes, or why it cannot be done. Asked before
    /// anything is made, so that a refusal leaves nothing behind.
    pub fn plan_install(&self, install: &Install) -> Result<Plan, Refusal> {
        let Some(item) = item(&install.item) else {
            return Refusal::err(
                Why::Missing,
                format!("The marketplace has nothing called {}.", install.item),
            );
        };
        let recipe = match item.gives {
            Gives::App(recipe) => recipe,
            Gives::Database(_) => {
                return Refusal::err(
                    Why::Invalid,
                    format!(
                        "{} is a database that Havn looks after: make one under Databases, New database.",
                        item.name
                    ),
                );
            }
            Gives::Bucket => {
                return Refusal::err(
                    Why::Invalid,
                    "Buckets are made under Databases, Object storage.",
                );
            }
        };
        if let Some(problem) = self.market_name_problem(&install.name, &recipe) {
            let taken = self.app(&install.name).is_some();
            let why = if taken { Why::Conflict } else { Why::Invalid };
            return Refusal::err(why, problem);
        }
        let node = self.pick_host(install, item, &recipe)?;
        let kind = recipe.database;
        Ok(Plan {
            item,
            recipe,
            app: install.name.clone(),
            node: node.name.clone(),
            database: kind.map(|kind| (database_name(&install.name), kind)),
        })
    }

    /// The server that was asked for, if it can take it, or else the first
    /// that can.
    fn pick_host(&self, install: &Install, item: &Item, recipe: &Recipe) -> Result<&Node, Refusal> {
        let unchanged = format!("{} was not installed.", item.name);
        if !install.node.is_empty() {
            let node = self.cluster.known_node(&install.node)?;
            return match self.cannot_host(node, recipe) {
                Some(why) => Refusal::err(Why::NoRoom, format!("{} {why}. {unchanged}", node.name)),
                None => Ok(node),
            };
        }
        self.host_for(recipe).ok_or_else(|| {
            let nodes = self.cluster.nodes.iter();
            let reasons: Vec<String> = nodes
                .filter_map(|node| {
                    Some(format!("{} {}", node.name, self.cannot_host(node, recipe)?))
                })
                .collect();
            Refusal::new(
                Why::NoRoom,
                format!(
                    "No server can take {}: {}. {unchanged}",
                    item.name,
                    reasons.join("; ")
                ),
            )
        })
    }

    /// Gives the new app of `plan` its limits, its health check, its volumes
    /// and its image. It runs none of that before it is deployed.
    pub fn furnish(&mut self, plan: &Plan) -> Result<(), Refusal> {
        let Plan { recipe, app, .. } = plan;
        // Whatever Havn's own server runs.
        self.known_app_mut(app)?.windows = false;
        self.set_limits(app, WEB, 1, 1, recipe.cpu_millis, recipe.memory_mib)?;
        for mount in recipe.volumes {
            let found = self.known_app(app)?;
            let volume = self.new_volume_on(found, WEB, mount.path, mount.gib, &plan.node)?;
            self.config.of_mut(app).volumes.push(volume);
        }
        let config = self.config.of_mut(app);
        config.market = Some(plan.item.id.to_owned());
        config.stop_first = recipe.alone;
        config.health = Health {
            path: recipe.health.to_owned(),
            // Most of them set up their tables when they first start, and
            // answer with an error until that is done.
            failures: 10,
            ..Health::default()
        };
        config.from_database = recipe
            .database
            .into_iter()
            .flat_map(|kind| {
                let variables = recipe.variables.iter();
                variables.filter_map(move |(name, value)| match value {
                    Value::Of(part) => Some(FromDatabase {
                        name: (*name).to_owned(),
                        kind,
                        part: *part,
                    }),
                    _ => None,
                })
            })
            .collect();
        let setups = &mut self.work.deploy_setups;
        setups.retain(|setup| setup.app != *app);
        setups.push(Setup {
            source: Source::Image,
            image: recipe.image.to_owned(),
            ..Setup::new(app.clone())
        });
        Ok(())
    }
}

impl AppConfig {
    /// The entry this app was installed from, if the marketplace still has
    /// it, and its recipe.
    pub fn installed_from(&self) -> Option<(&'static Item, Recipe)> {
        let item = item(self.market.as_ref()?)?;
        match item.gives {
            Gives::App(recipe) => Some((item, recipe)),
            _ => None,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::data::config::{VOLUME_GIB, looks_secret, mount_problem, variable_name_problem};

    fn recipes() -> impl Iterator<Item = (&'static Item, Recipe)> {
        ITEMS.iter().filter_map(|item| match item.gives {
            Gives::App(recipe) => Some((item, recipe)),
            _ => None,
        })
    }

    #[test]
    fn every_entry_has_a_name_of_its_own_that_an_app_can_have() {
        let mut ids: BTreeSet<&str> = Category::ALL.map(Category::slug).into_iter().collect();
        for item in &ITEMS {
            assert!(ids.insert(item.id), "{} is there twice", item.id);
            assert!(havn_types::AppName::parse(item.id).is_ok(), "{}", item.id);
            assert!(item.says.ends_with('.'), "{}: {}", item.id, item.says);
        }
        for category in Category::ALL {
            assert!(find(Some(category), "").next().is_some(), "{category:?}");
            assert_eq!(Category::from_slug(category.slug()), Some(category));
        }
        for kind in Kind::ALL {
            let offered = |item: &Item| matches!(item.gives, Gives::Database(one) if one == kind);
            assert!(ITEMS.iter().any(offered), "{kind:?}");
        }
    }

    #[test]
    fn every_recipe_is_one_havn_takes() {
        for (item, recipe) in recipes() {
            let id = item.id;
            let version = recipe.version();
            assert!(
                version.contains(|c: char| c.is_ascii_digit()) && version.contains('.'),
                "{id}: an exact version, not {version}"
            );
            let health = Health {
                path: recipe.health.to_owned(),
                ..Health::default()
            };
            assert!(health.problems().iter().all(Option::is_none), "{id}");
            assert!(
                recipe.database.is_some() || !recipe.volumes.is_empty(),
                "{id} would forget everything with its container"
            );
            for mount in recipe.volumes {
                assert_eq!(mount_problem(mount.path), None, "{id}");
                assert!(VOLUME_GIB.contains(&mount.gib.into()), "{id}");
            }
            let mut names = BTreeSet::new();
            for (name, value) in recipe.variables {
                assert!(names.insert(name), "{id}: {name} twice");
                assert_eq!(variable_name_problem(name), None, "{id}: {name}");
                if let Value::Of(_) = value {
                    assert!(recipe.database.is_some(), "{id}: {name} of no database");
                }
                if let Value::Is(_) = value {
                    assert!(!looks_secret(name), "{id}: {name} is the same everywhere");
                }
            }
            assert!(recipe.manual.starts_with("https://"), "{id}");
            assert!(recipe.first.ends_with('.'), "{id}");
        }
    }

    #[test]
    fn an_entry_is_found_by_what_it_is_for() {
        let ids = |category, typed: &str| -> Vec<&str> {
            find(category, typed).map(|item| item.id).collect()
        };
        assert_eq!(ids(None, "wordpress"), ["wordpress"]);
        assert!(ids(None, "  Files ").contains(&"nextcloud"));
        assert!(ids(Some(Category::Databases), "").contains(&"postgres"));
        assert!(ids(Some(Category::Databases), "wordpress").is_empty());
    }

    #[test]
    fn the_host_is_the_name_in_the_address() {
        for (address, host) in [
            ("https://blog.example.com", "blog.example.com"),
            ("http://blog.localhost:8080", "blog.localhost"),
        ] {
            assert_eq!(host_in(address), host);
        }
    }
}
