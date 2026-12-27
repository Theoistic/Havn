//! Managed databases: creating them, the things that take a while
//! (a new password, an upgrade, a restore, a backup), and the console.
//!
//! A database does one thing at a time. Each such operation is a list of
//! steps that take a few seconds each; what a step changes happens when it
//! ends, so a failure leaves everything as it was before that step.

mod backups;
mod console;
mod seed;
mod steps;

use std::collections::BTreeMap;
use std::time::Duration;

use havn_types::{ByteSize, Timestamp};
use havn_ui_core::clock::Clock;
use havn_ui_core::data::apps::Restart;
use havn_ui_core::data::databases::{
    Answer, Cmd, Database, KEPT_AFTER_DELETE_DAYS, Operation, QueryResult, REVEAL_SECS, Work,
    missing, new_database,
};
use havn_ui_core::data::target::{self, Login};
use havn_ui_core::data::{Outcome, Receipt, Refusal};
use havn_ui_core::format;

use crate::World;
use crate::system::sign_in;

pub(crate) use backups::show_target;
pub(crate) use seed::last_nights;
pub use seed::seed;
pub(crate) use steps::end_lost;

/// Seconds each step of an operation takes.
pub const STEP_SECS: i64 = 3;
/// What a database takes on disk with nothing in it.
const EMPTY: ByteSize = ByteSize::mib(40);

/// What the simulation keeps to itself about databases.
#[derive(Clone, Debug, Default)]
pub(crate) struct Keep {
    /// The number the last backup got.
    last_backup: u32,
    /// The last night whose backups ran, as a day number.
    last_backup_night: i64,
    /// The next restore breaks off half way.
    fail_next_restore: bool,
    /// The next backup asked for fails.
    fail_next_backup: bool,
    /// The new version of the next upgrade does not answer.
    fail_next_upgrade: bool,
    /// The volume of each database that got new files with an upgrade.
    volumes: BTreeMap<String, String>,
    /// How many times each database's password was changed.
    password_changes: BTreeMap<String, u32>,
    /// Until when the password of a database is shown.
    shown_until: BTreeMap<String, Timestamp>,
    /// Nothing can be copied to the backup target.
    target_down: bool,
    /// The backup target takes files and does not let Havn delete any.
    keeps_all: bool,
    /// When the step a database is at began.
    step_started: BTreeMap<String, Timestamp>,
}

impl Keep {
    pub(crate) fn target_is_down(&self) -> bool {
        self.target_down
    }
}

pub(crate) fn password(name: &str, changes: u32) -> String {
    const LETTERS: &[u8] = b"abcdefghjkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    (0..24u64)
        .map(|index| {
            let pick = World::noise(name, u64::from(changes) * 100 + index) * LETTERS.len() as f64;
            LETTERS[(pick as usize).min(LETTERS.len() - 1)] as char
        })
        .collect()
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
        world.databases.step_started.insert(name.to_owned(), now);
    }
}

/// Restarts the containers of `app`, one at a time.
pub(crate) fn restart(world: &mut World, app: &str) -> Restart {
    crate::config::take_from_databases(world, app);
    let ids: Vec<String> = world
        .data
        .cluster
        .of_app(app)
        .map(|container| container.id.clone())
        .collect();
    if ids.is_empty() {
        return Restart::NotRunning;
    }
    world.restarts.extend(ids);
    Restart::Started
}

/// The apps linked to database `name` that still exist.
fn linked(world: &World, name: &str) -> Vec<String> {
    find(world, name).map_or_else(
        |_| Vec::new(),
        |database| world.data.still_there(&database.apps),
    )
}

// ---- commands ----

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
        Cmd::RevealPassword { name } => reveal(world, name),
        Cmd::RotatePassword { name } => {
            let database = find(world, &name)?;
            database.idle()?;
            database.reachable(&world.data)?;
            begin(world, &name, Work::Rotating);
            Ok(Receipt::silent())
        }
        Cmd::Precheck { name, to } => {
            let database = find(world, &name)?;
            database.may_check_upgrade(&world.data)?;
            let check = database.check_upgrade(&world.data, &to);
            let clear = check.problems.is_empty();
            find_mut(world, &name)?.precheck = (!clear).then_some(check);
            if clear {
                begin(world, &name, Work::CheckingUpgrade { to });
            }
            Ok(Receipt::silent())
        }
        Cmd::Upgrade { name, to } => {
            let work = find(world, &name)?.may_upgrade(&world.data, &to)?;
            begin(world, &name, work);
            Ok(Receipt::silent())
        }
        Cmd::Restore {
            name,
            to,
            backup,
            over_live,
        } => restore(world, &name, backup, to, over_live),
        Cmd::PointApp { app, database } => point(world, &app, &database),
        Cmd::Backup { name } => {
            find(world, &name)?.may_back_up(&world.data)?;
            begin(world, &name, Work::BackingUp);
            Ok(Receipt::silent())
        }
        Cmd::Download { name, backup } => download(world, &name, backup),
        Cmd::TestRestore { name } => {
            find(world, &name)?.may_test_restore(&world.data)?;
            begin(world, &name, Work::TestingRestore);
            Ok(Receipt::silent())
        }
        Cmd::Query { name, sql, write } => query(world, &name, sql, write),
        Cmd::Link { name, app } => link(world, &name, &app),
        Cmd::Unlink { name, app } => unlink(world, &name, &app),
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
        Cmd::SetTarget { url, login } => set_target(world, url.trim(), login),
        Cmd::DropTarget => drop_target(world),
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
    add(world, database);
    let link = (!link.is_empty()).then_some(link);
    begin(world, &name, Work::Creating { link, backup });
    Ok(Receipt::note(format!(
        "Creating {name} on {node}. It takes about a quarter of a minute, and longer if {node} has to download {} first.",
        kind.label()
    )))
}

fn add(world: &mut World, database: Database) {
    world.data.databases.list.push(Database {
        used: EMPTY,
        ..database
    });
}

fn reveal(world: &mut World, name: String) -> Outcome {
    let until = world.now().plus(Duration::from_secs(REVEAL_SECS));
    find(world, &name)?.may_show_password()?;
    let changes = world.databases.password_changes.get(&name);
    let shown = password(&name, changes.copied().unwrap_or(0));
    find_mut(world, &name)?.password = Some(shown);
    world.databases.shown_until.insert(name, until);
    Ok(Receipt::silent())
}

fn download(world: &World, name: &str, backup: u32) -> Outcome {
    find(world, name)?.may_download(backup)?;
    Ok(Receipt::note(format!(
        "A download link for backup {backup} of {name} was made. It works for 10 minutes, and its use is logged."
    )))
}

fn set_target(world: &mut World, url: &str, login: Option<Login>) -> Outcome {
    let (address, login) = target::check(target::parse_elsewhere(url), login)?;
    let account = login.map(|login| sign_in(&address, &login));
    let before = world.data.databases.site();
    let set = world.data.copy_backups_to(url, account);
    if world.data.databases.site() != before {
        leave_target(world);
    }
    Ok(set)
}

fn drop_target(world: &mut World) -> Outcome {
    let stopped = world.data.databases.stop_copying()?;
    backups::show_target(world);
    leave_target(world);
    Ok(stopped)
}

/// What is only at the target of until now is lost to Havn.
fn leave_target(world: &mut World) {
    world.data.storage.forget_copies();
    world.data.volumes.leave_target();
}

fn query(world: &mut World, name: &str, sql: String, write: bool) -> Outcome {
    let database = find(world, name)?;
    let answer = match database.reachable(&world.data) {
        Err(refusal) => Answer::Error(refusal.message),
        Ok(()) => console::answer(database, &sql, write),
    };
    let result = QueryResult {
        at: world.now(),
        by: world.actor.name.clone(),
        millis: 2 + (World::noise(&sql, 7) * 40.0) as u32,
        sql,
        answer,
    };
    find_mut(world, name)?.console = Some(result);
    Ok(Receipt::silent())
}

fn link(world: &mut World, name: &str, app: &str) -> Outcome {
    world.app(app)?;
    find(world, name)?.may_link(&world.data, app)?;
    find_mut(world, name)?.apps.push(app.to_owned());
    let restart = restart(world, app).says("with it");
    Ok(Receipt::note(format!(
        "{app} got the address of {name} and {restart}"
    )))
}

fn unlink(world: &mut World, name: &str, app: &str) -> Outcome {
    let database = find_mut(world, name)?;
    database.may_unlink(app)?;
    database.apps.retain(|linked| linked != app);
    let restart = restart(world, app).says("without it");
    Ok(Receipt::note(format!(
        "{app} no longer has the address of {name} and {restart}"
    )))
}

/// Makes `app` use `name` in place of the database that gives it the same
/// variable now.
fn point(world: &mut World, app: &str, name: &str) -> Outcome {
    world.app(app)?;
    let target = find(world, name)?;
    target.may_point(&world.data, app)?;
    let variable = target.kind.variable();
    for other in &mut world.data.databases.list {
        if other.kind.variable() == variable {
            other.apps.retain(|linked| linked != app);
        }
    }
    find_mut(world, name)?.apps.push(app.to_owned());
    let restart = restart(world, app).says("with the new address");
    Ok(Receipt::note(format!(
        "{app} now uses {name} and {restart}"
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
    begin(world, name, Work::Resizing { from, to: memory });
    Ok(Receipt::note(format!(
        "{name} is restarting with {} of memory. It does not answer for some seconds.",
        format::bytes(memory)
    )))
}

fn delete(world: &mut World, name: &str, apps_may_break: bool) -> Outcome {
    let database = find(world, name)?;
    database.may_delete(&world.data, apps_may_break)?;
    let kept = database.kept(world.now());
    let linked = linked(world, name);
    let databases = &mut world.data.databases;
    databases.list.retain(|database| database.name != name);
    let note = match &kept {
        Some(kept) => format!(
            "Deleted {name}. Its {} backups are kept for {KEPT_AFTER_DELETE_DAYS} days.",
            kept.backups
        ),
        None => format!("Deleted {name}. It had no backups, so nothing of it is left."),
    };
    databases.kept.extend(kept);
    for app in &linked {
        restart(world, app);
    }
    Ok(Receipt::note(note))
}

fn restore(
    world: &mut World,
    name: &str,
    chosen: Option<u32>,
    to: Timestamp,
    over_live: bool,
) -> Outcome {
    let database = find(world, name)?;
    database.free_to_restore(&world.data, over_live)?;
    let base = database.may_restore(chosen, to, world.now(), Clock::default())?;
    let to = if chosen.is_some() { base.at } else { to };
    if over_live {
        database.may_restore_over(&world.data)?;
        let paused = Vec::new();
        begin(world, name, Work::RestoringOver { to, paused });
        return Ok(Receipt::silent());
    }

    let home = database.node.clone();
    let made = database.copy(&world.data, base, to)?;
    let (copy, node) = (made.name.clone(), made.node.clone());
    add(world, made);
    let from = name.to_owned();
    begin(world, &copy, Work::RestoringFrom { from, to });
    Ok(Receipt::note(if node == home {
        format!("Restoring into {copy}, beside {name}. {name} itself is not touched.")
    } else {
        format!(
            "{home} cannot take the copy, so {copy} is being made on {node}. {name} itself is not touched."
        )
    }))
}

// ---- time passing ----

pub fn tick(world: &mut World) {
    let now = world.now();
    backups::show_target(world);

    backups::nightly_if_due(world);
    backups::copy(world);

    // Links to apps that are gone are dropped: there is nothing to restart.
    let apps: Vec<String> = world.data.apps.iter().map(|app| app.name.clone()).collect();
    for database in &mut world.data.databases.list {
        database.apps.retain(|app| apps.contains(app));
        let shown_until = world.databases.shown_until.get(&database.name);
        if shown_until.is_some_and(|until| *until <= now) {
            database.password = None;
        }
        if database
            .old_password_until
            .is_some_and(|until| until <= now)
        {
            database.old_password_until = None;
        }
    }
    let (list, keep) = (&world.data.databases, &mut world.databases);
    keep.password_changes
        .retain(|name, _| list.get(name).is_some());
    keep.volumes.retain(|name, _| list.get(name).is_some());
    keep.shown_until
        .retain(|name, until| *until > now && list.get(name).is_some());
    keep.step_started.retain(|name, _| {
        list.get(name)
            .is_some_and(|database| database.operation.is_some())
    });

    steps::advance(world);
}

/// Things this area can make go wrong on request: a label for the demo
/// panel and what it does to the world.
pub fn scenarios() -> crate::Switches {
    vec![
        ("The next database restore breaks off half way", |world| {
            world.databases.fail_next_restore = true;
        }),
        ("The next database backup fails", |world| {
            world.databases.fail_next_backup = true;
        }),
        ("The next database upgrade breaks off", |world| {
            world.databases.fail_next_upgrade = true;
        }),
        ("It is 03:10: the nightly backups run", backups::nightly),
        ("The backup target stops answering", |world| {
            world.databases.target_down = true;
        }),
        ("The backup target answers again", |world| {
            world.databases.target_down = false;
        }),
        ("The backup target lets Havn delete nothing", |world| {
            world.databases.keeps_all = true;
        }),
        ("The backup target lets Havn delete again", |world| {
            world.databases.keeps_all = false;
        }),
        ("The disk of pg-booking is nearly full", |world| {
            if let Ok(database) = find_mut(world, "pg-booking") {
                database.used = ByteSize(database.disk.bytes() / 100 * 97);
            }
        }),
    ]
}
