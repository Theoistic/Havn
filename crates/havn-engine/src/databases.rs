//! Managed databases: PostgreSQL, MySQL and Redis, each a container of its
//! own with its data on a named volume, made, linked, backed up, restored
//! and queried through the runtime.
//!
//! Ported from `ui/demo/src/databases.rs`, whose notes are the
//! specification; what is refused, and in which words, both take from
//! [`havn_ui_contract::data::databases`]. What a kind's container looks like
//! and which commands run in it comes from its plug-in in `havn-services`;
//! this module decides when, and keeps the record. What differs from the
//! simulation, because it is real:
//!
//! - a step of an operation ends when the runtime says so, not after a set
//!   time (`steps`);
//! - backups are logical dumps taken inside the database's container
//!   (`pg_dump`, `mysqldump`) into a directory of each database under
//!   `backups` in the data directory, which is the backup target; with no
//!   data directory there is none. From there they are copied to another
//!   server, if one is set (`copies`).
//! - a restore goes to the moment of a backup and no other: no change log
//!   is kept between backups, so asking for a moment in between is refused
//!   and says which backup is nearest;
//! - an upgrade tries the new version for real before it touches the
//!   database (`upgrades`);
//! - before a restore over the live data the linked apps are stopped, not
//!   put in maintenance (that needs the proxy), and started again after;
//! - PostgreSQL keeps one password per user, so after a change the old one
//!   stops at once; MySQL and Redis keep it for ten minutes, as promised;
//! - a database's disk size is a figure to watch, not a quota: no volume
//!   driver Havn uses can enforce one;
//! - connections from outside Havn are not observed.

mod backups;
mod console;
mod containers;
mod links;
mod passwords;
mod restores;
mod steps;
mod upgrades;

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use havn_services::{ServicePlugin, ServiceRegistry};
use havn_types::{ByteSize, Timestamp};
use havn_ui_contract::data::databases::{
    Cmd, Database, KEPT_AFTER_DELETE_DAYS, Kind, OLD_PASSWORD_SECS, Operation, QueryResult, Work,
    missing, new_database,
};
use havn_ui_contract::data::nodes::words;
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};
use havn_ui_contract::format;
use serde::{Deserialize, Serialize};

use crate::copies;
use crate::observe::Observation;
use crate::world::World;

pub(crate) use backups::{file_on_host, not_ahead, restored};
pub(crate) use containers::{keep, let_go, server_removed};
pub(crate) use links::{env_for, secret_values};
pub(crate) use upgrades::{volume_of, volumes};

/// The server's clock was ahead, `far` or a little, and was set right.
pub fn clock_set_back(world: &mut World, far: bool) {
    let now = world.now();
    let old_ends = now.plus(Duration::from_secs(OLD_PASSWORD_SECS));
    for database in &mut world.data.databases.list {
        if let Some(operation) = &mut database.operation {
            operation.started = operation.started.min(now);
        }
        if let Some(until) = &mut database.old_password_until {
            *until = (*until).min(old_ends);
        }
    }
    for progress in world.databases.progress.values_mut() {
        progress.clock_set_back(now);
    }
    for watch in world.databases.watched.values_mut() {
        watch.clock_set_back();
    }
    upgrades::clock_set_back(world);
    backups::clock_set_back(world, far);
}

/// How long the answer to a query is kept for the one who asked.
const ANSWERS_KEPT: Duration = Duration::from_secs(86_400);

/// What the database area keeps beyond the snapshot.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Keep {
    /// The id the last backup got. Ids are never given twice: the files of
    /// backups are named after them.
    #[serde(default)]
    pub(crate) last_backup: u32,
    /// The last night whose backups ran, as a day number.
    #[serde(default)]
    pub(crate) last_backup_night: i64,
    /// The secrets of each database, sealed, by name.
    secrets: BTreeMap<String, passwords::Secrets>,
    /// How far each operation under way has got, by database.
    progress: BTreeMap<String, steps::Progress>,
    /// The volume of each database, by name. One that an earlier Havn made is
    /// not here before an upgrade gives it new files: see [`volume_of`].
    #[serde(default)]
    volumes: BTreeMap<String, String>,
    /// The files that databases left behind with an upgrade.
    #[serde(default)]
    old_files: Vec<upgrades::OldFiles>,
    /// The apps that a restore stopped, by database, where nothing it holds
    /// could be relied on after. They start with the restore that works.
    #[serde(default)]
    left_stopped: BTreeMap<String, Vec<String>>,
    /// Requests to the runtime not answered yet. Lost with a restart,
    /// which is how a step cut off by one is recognised.
    #[serde(skip)]
    tickets: BTreeMap<u64, containers::Ticket>,
    #[serde(skip)]
    next_ticket: u64,
    /// When each database was last looked at, by name.
    #[serde(skip)]
    watched: BTreeMap<String, containers::Watch>,
    /// Whether this run has looked for work a restart cut off.
    #[serde(skip)]
    awake: bool,
    /// The password each person asked to see, by viewer and database, and
    /// until when. In memory only, and shown to nobody else.
    #[serde(skip)]
    revealed: BTreeMap<String, BTreeMap<String, (String, Timestamp)>>,
    /// The answer to each person's last query, by viewer and database. It
    /// holds rows of the database, so it is in memory only too, and shown
    /// to nobody else.
    #[serde(skip)]
    answers: BTreeMap<String, BTreeMap<String, QueryResult>>,
}

impl Keep {
    /// `viewer` is gone, and with them the passwords and answers they were
    /// shown.
    pub(crate) fn forget_viewer(&mut self, viewer: &str) {
        self.revealed.remove(viewer);
        self.answers.remove(viewer);
    }
}

/// Adds to `view` the passwords and the answers to queries that `viewer`
/// asked for, and nobody else's.
pub(crate) fn view(world: &World, viewer: &str, view: &mut havn_ui_contract::data::Snapshot) {
    let revealed = world.databases.revealed.get(viewer);
    let answers = world.databases.answers.get(viewer);
    for database in &mut view.databases.list {
        if let Some((password, _)) = revealed.and_then(|shown| shown.get(&database.name)) {
            database.password = Some(password.clone());
        }
        database.console = answers
            .and_then(|answers| answers.get(&database.name))
            .cloned();
    }
}

/// The plug-ins compiled into this binary.
static PLUGINS: LazyLock<ServiceRegistry> = LazyLock::new(ServiceRegistry::with_builtin);

/// The plug-in for `kind`. Every kind the UI offers has one, which a test
/// in `havn-services` keeps true.
fn plugin(kind: Kind) -> Arc<dyn ServicePlugin> {
    PLUGINS
        .get(kind.slug())
        .unwrap_or_else(|| Arc::new(havn_services::Postgres))
}

/// Adds a database to the list with fresh secrets. From now on its memory
/// is promised on its server.
fn add(world: &mut World, database: Database) -> Result<(), Refusal> {
    let Some(secrets) = passwords::fresh(world, &database.name) else {
        return Refusal::err(
            Why::Failed,
            "Havn has no key to keep the database's passwords with. Nothing was changed.",
        );
    };
    let volume = upgrades::new_volume(world, &database.name, &database.version);
    let volumes = &mut world.databases.volumes;
    volumes.insert(database.name.clone(), volume);
    world
        .databases
        .secrets
        .insert(database.name.clone(), secrets);
    world.data.databases.list.push(database);
    Ok(())
}

/// Takes a database off the list, with its secrets.
fn take_away(world: &mut World, name: &str) {
    world
        .data
        .databases
        .list
        .retain(|database| database.name != name);
    world.databases.secrets.remove(name);
    world.databases.volumes.remove(name);
    world.databases.left_stopped.remove(name);
    passwords::forget_shown(world, name);
    for answers in world.databases.answers.values_mut() {
        answers.remove(name);
    }
    world.databases.progress.remove(name);
    world.databases.watched.remove(name);
}

fn find<'a>(world: &'a World, name: &str) -> Result<&'a Database, Refusal> {
    world.data.databases.get(name).ok_or_else(|| missing(name))
}

fn find_mut<'a>(world: &'a mut World, name: &str) -> Result<&'a mut Database, Refusal> {
    world
        .data
        .databases
        .list
        .iter_mut()
        .find(|database| database.name == name)
        .ok_or_else(|| missing(name))
}

fn begin(world: &mut World, name: &str, work: Work) {
    let now = world.now();
    if let Ok(database) = find_mut(world, name) {
        database.finished = None;
        database.operation = Some(Operation {
            work,
            started: now,
            step: 0,
            trouble: None,
        });
    }
    world
        .databases
        .progress
        .insert(name.to_owned(), steps::Progress::default());
}

/// The apps linked to database `name` that still exist.
fn linked(world: &World, name: &str) -> Vec<String> {
    find(world, name).map_or_else(
        |_| Vec::new(),
        |database| world.data.still_there(&database.apps),
    )
}

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    match command {
        Cmd::Create {
            name,
            kind,
            version,
            node,
            memory_mib,
            disk_gib,
            nightly,
            link,
        } => {
            let asked = new_database(
                &world.data,
                &name,
                kind,
                &version,
                &node,
                memory_mib,
                disk_gib,
            )?;
            create(world, Database { nightly, ..asked }, link)
        }
        Cmd::RevealPassword { name } => passwords::reveal(world, &name),
        Cmd::RotatePassword { name } => passwords::rotate(world, &name),
        Cmd::Precheck { name, to } => upgrades::check(world, &name, to),
        Cmd::Upgrade { name, to } => upgrades::upgrade(world, &name, &to),
        Cmd::Restore {
            name,
            to,
            backup,
            over_live,
        } => restores::restore(world, &name, backup, to, over_live),
        Cmd::PointApp { app, database } => links::point(world, &app, &database),
        Cmd::Backup { name } => backups::back_up(world, &name),
        Cmd::Download { name, backup } => backups::download(world, &name, backup),
        Cmd::TestRestore { name } => {
            find(world, &name)?.may_test_restore(&world.data)?;
            restores::test_newest(world, &name);
            Ok(Receipt::silent())
        }
        Cmd::Query { name, sql, write } => console::query(world, &name, sql, write),
        Cmd::Link { name, app } => links::link(world, &name, &app),
        Cmd::Unlink { name, app } => links::unlink(world, &name, &app),
        Cmd::Resize {
            name,
            memory_mib,
            disk_gib,
        } => resize(world, &name, memory_mib, disk_gib),
        Cmd::SetNightly { name, on } => {
            find_mut(world, &name)?.nightly = on;
            Ok(Receipt::silent())
        }
        Cmd::Dismiss { name } => {
            find_mut(world, &name)?.finished = None;
            Ok(Receipt::silent())
        }
        Cmd::Delete {
            name,
            apps_may_break,
        } => delete(world, &name, apps_may_break),
        Cmd::SetTarget { url, login } => copies::set_target(world, url.trim(), login),
        Cmd::DropTarget => {
            let stopped = copies::drop_target(world)?;
            backups::show_target(world);
            Ok(stopped)
        }
    }
}

/// Makes `database`, and links the app `link` once it is up, unless empty.
fn create(world: &mut World, database: Database, link: String) -> Outcome {
    if !link.is_empty() {
        world.app(&link)?;
        world.data.can_link(&link, &database)?;
    }
    let (name, node, kind) = (database.name.clone(), database.node.clone(), database.kind);
    let backup = world.data.databases.target.is_some() && database.nightly;
    add(world, database)?;
    let link = (!link.is_empty()).then_some(link);
    begin(world, &name, Work::Creating { link, backup });
    Ok(Receipt::note(format!(
        "Creating {name} on {node}. It takes about a quarter of a minute, and longer if {node} has to download {} first.",
        kind.label()
    )))
}

fn resize(world: &mut World, name: &str, memory_mib: u64, disk_gib: u64) -> Outcome {
    let (memory, disk) = find(world, name)?.may_resize(&world.data, memory_mib, disk_gib)?;
    let database = find_mut(world, name)?;
    let from = std::mem::replace(&mut database.memory, memory);
    database.disk = disk;
    if memory == from {
        return Ok(Receipt::note(format!(
            "{name} may now grow to {}.",
            format::bytes(disk)
        )));
    }
    // A container's memory is set when it is made.
    begin(world, name, Work::Resizing { from, to: memory });
    Ok(Receipt::note(format!(
        "{name} is restarting with {} of memory. It does not answer for some seconds.",
        format::bytes(memory)
    )))
}

fn delete(world: &mut World, name: &str, apps_may_break: bool) -> Outcome {
    let database = find(world, name)?;
    database.may_delete(&world.data, apps_may_break)?;
    let (kept, copied) = (database.kept(world.now()), database.backups.clone());
    let linked = linked(world, name);
    let left_behind = database
        .is_left_behind(&world.data)
        .then(|| format!(" {}", words::data_stays(&database.node)));
    let stays_there = left_behind.is_some();
    steps::abandon(world, name, stays_there);
    if !stays_there {
        containers::destroy(world, name);
    }
    upgrades::forget_old_files(world, name, stays_there);
    take_away(world, name);
    for app in &linked {
        links::relink(world, app, &format!("The database {name} was deleted"));
    }
    let deleted = match kept {
        Some(kept) => {
            let backups = kept.backups;
            let of = copies::dumps::Of::Database(name.to_owned());
            copies::dumps::leave(world, &of, &copied, kept.until);
            world.data.databases.kept.push(kept);
            format!(
                "Deleted {name}. Its {backups} backups are kept for {KEPT_AFTER_DELETE_DAYS} days."
            )
        }
        None => {
            backups::discard_all(world, name);
            match left_behind {
                Some(_) => format!("Deleted {name}. It had no backups."),
                None => format!("Deleted {name}. It had no backups, so nothing of it is left."),
            }
        }
    };
    Ok(Receipt::note(deleted + &left_behind.unwrap_or_default()))
}

/// Ends what was under way on the databases that are lost on `server`.
pub(crate) fn end_lost(world: &mut World, server: &str) {
    for (name, why) in world.data.databases.lost_at_work(server) {
        steps::overtaken(world, &name, why);
    }
}

/// Takes in what the databases' containers hold now, where that was
/// measured.
pub(crate) fn measured(world: &mut World, observation: &Observation) {
    for database in &mut world.data.databases.list {
        let watch = world.databases.watched.get(&database.name);
        let reading = observation.servers.get(&database.node);
        let usage = watch
            .and_then(|watch| watch.container.as_ref())
            .and_then(|container| reading?.usage.get(container));
        if let Some(memory) = usage.and_then(|usage| usage.memory) {
            database.memory_used = ByteSize(memory as u64);
        }
    }
}

/// A moment as the notes write it.
fn stamp(world: &World, at: Timestamp) -> String {
    world.clock().stamp(at)
}

pub fn tick(world: &mut World, observation: &Observation) {
    let now = world.now();
    backups::show_target(world);

    if !world.databases.awake {
        world.databases.awake = true;
        // Answers were kept with the databases once, for everyone to see.
        for database in &mut world.data.databases.list {
            database.console = None;
        }
        steps::wake(world);
    }
    let readings = observation.servers.values();
    for done in readings.flat_map(|reading| &reading.finished) {
        if let Some(report) = &done.service {
            containers::heard(world, report);
        }
    }

    backups::nightly_if_due(world);

    // Links to apps that are gone are dropped: there is nothing to restart.
    let apps: Vec<String> = world.data.apps.iter().map(|app| app.name.clone()).collect();
    for database in &mut world.data.databases.list {
        database.apps.retain(|app| apps.contains(app));
    }
    // A person started it since, or linked it to another database.
    for (name, left) in &mut world.databases.left_stopped {
        let database = world.data.databases.get(name);
        left.retain(|app| {
            world.data.app(app).is_some_and(|app| app.stopped)
                && database.is_some_and(|database| database.is_linked(app))
        });
    }
    for shown in world.databases.revealed.values_mut() {
        shown.retain(|_, (_, until)| *until > now);
    }
    world
        .databases
        .revealed
        .retain(|_, shown| !shown.is_empty());
    for answers in world.databases.answers.values_mut() {
        answers.retain(|_, answer| answer.at > now.minus(ANSWERS_KEPT));
    }
    world
        .databases
        .answers
        .retain(|_, answers| !answers.is_empty());
    passwords::end_old(world);
    upgrades::end_old_files(world);

    let names: Vec<String> = world
        .data
        .databases
        .list
        .iter()
        .map(|database| database.name.clone())
        .collect();
    for name in names {
        let Some(database) = world.data.databases.get(&name) else {
            continue;
        };
        if database.operation.is_some() {
            steps::advance(world, &name);
        } else if !database.lost
            && world.answers(&database.node)
            && !world.databases.is_let_go(&name)
        {
            containers::watch(world, &name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::Action;
    use containers::{Purpose, Target};
    use havn_services::Credentials;
    use havn_types::ByteSize;

    /// Such a request may hold a password, and its answer finds whoever asked
    /// without it.
    #[test]
    fn nothing_is_kept_of_a_request_that_went_out() {
        let mut world = World::new(Timestamp::from_millis(0));
        let volume = "havn-db-shop".to_owned();
        let action = Action::DestroyVolume { volume };
        containers::ask(&mut world, "shop", Target::Own, Purpose::Chore, action);
        assert_eq!(world.take_ops_once_saved().len(), 1);
        assert!(world.busy.is_empty());
    }

    /// The page and the plug-in each say how a database is reached and what
    /// becomes of an old password. A linked app gets what the page shows.
    #[test]
    fn the_contract_and_the_plugins_say_the_same_of_every_kind() {
        let credentials = Credentials {
            user: "shop".to_owned(),
            password: "pw".to_owned(),
            admin_password: String::new(),
        };
        for kind in Kind::ALL {
            let database = Database::new(
                "shop",
                kind,
                kind.versions()[0],
                "local",
                ByteSize::gib(1),
                ByteSize::gib(1),
                Timestamp::from_millis(0),
            );
            let plugin = plugin(kind);
            assert_eq!(
                database.url("pw"),
                plugin.url(&database.host(), kind.port(), &credentials)
            );
            assert_eq!(kind.variable(), plugin.variable(), "{kind:?}");
            assert_eq!(
                kind.keeps_old_password(),
                plugin.keeps_old_password(),
                "{kind:?}"
            );
        }
    }
}
