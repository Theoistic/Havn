//! Managed databases and object storage against the real engine on the
//! mock runtime: what a person does on the Databases and Storage pages, and
//! what that does to containers, volumes, files and commands.
//!
//! The mock runs no PostgreSQL. A responder stands in for its client
//! programs (`pg_isready`, `psql`, `pg_dump`, `pg_restore`, `du`): it
//! answers as they do, writes the dump file a real `pg_dump` would write
//! through the mounted backup directory, and records every command, so the
//! tests can say what Havn asked the database to do. MySQL's dumps and loads
//! are played the same way; to the programs of the other kinds it says that
//! all went well. Redis's snapshots are played too. What a database holds is
//! on its volume, so a server on another one does not have it.

#![allow(clippy::unwrap_used)]

#[path = "data/market.rs"]
mod market;
mod support;
#[path = "data/upgrades.rs"]
mod upgrades;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use havn_engine::{Actor, Contents, ObjectStore, Objects};
use havn_types::storage::Access;
use havn_types::{ByteSize, ContainerId};

use havn_runtime_api::{ContainerInfo, ContainerRuntime, ContainerSpec, ListFilter, MountSource};
use havn_runtime_mock::{ExecCall, ExecReply, MockRuntime};
use havn_ui_contract::clock::{TzName, Zone};
use havn_ui_contract::data::cluster::ContainerState;
use havn_ui_contract::data::databases::{
    Answer, Backup, BackupKind, BackupState, CELL_LIMIT, Cmd, Database, Kind, ROW_LIMIT,
};
use havn_ui_contract::data::deploys::DeployState;
use havn_ui_contract::data::system::{self, Rule, When};
use havn_ui_contract::data::target::Login;
use havn_ui_contract::data::{Command, Outcome, Why, apps, deploys, storage};
use havn_ui_core::Route;
use havn_ui_core::route::AppTab;
use havn_ui_demo::Harness;
use support::objects::FakeStore;
use support::{Sim, admin, fresh_dir};

const V1: &str = "ghcr.io/acme/shop:1.0";

// ---- a stand-in for PostgreSQL's programs ----

/// One command run in a container.
struct Call {
    container: String,
    /// The runtime's id of that container: another one once it is made again.
    id: ContainerId,
    command: Vec<String>,
    env: Vec<(String, String)>,
}

#[derive(Default)]
struct Postgres {
    /// Every command run, in order.
    calls: Vec<Call>,
    /// What each database holds, by its volume's name: the text its next
    /// dump writes, and the last dump loaded into it.
    holds: BTreeMap<String, String>,
    /// What a restore into PostgreSQL keeps of what was there: the name it
    /// goes by, and what it holds.
    kept: BTreeMap<String, (String, String)>,
    /// `pg_restore` does its work, but its answer never arrives.
    answer_lost: bool,
    /// `pg_restore` fails, as on a dump that does not fit. MySQL breaks off
    /// half way, and takes the dump after that one.
    restore_fails: bool,
    /// The server does not start with less memory than this.
    needs: ByteSize,
    /// MySQL does not take the old password away.
    keeps_old: bool,
    /// Servers of this version never answer.
    mute: Option<&'static str>,
    /// The extensions of PostgreSQL that are installed besides pg_trgm.
    installed: Vec<&'static str>,
    /// Those in another database inside: the name, a tab, and that database.
    installed_within: Vec<&'static str>,
    /// The settings that a new PostgreSQL does not take from an old one.
    refused: Vec<&'static str>,
    /// `pg_dump` fails.
    dump_fails: bool,
    /// Two indexes cannot be built again.
    refit_fails: bool,
    /// The version whose way of sorting text the indexes on a volume are
    /// built for, once one has seen to them.
    built_for: BTreeMap<String, String>,
    /// Asked how much it holds, it says something that is no number.
    vague: bool,
}

/// Every script that has to do with a PostgreSQL database beside another one,
/// and how the one ends that deletes them.
const BESIDE: &str = "change_names()";
const SETTLES: &str = "gone_old true";
/// A load that MySQL's client reads from its input.
const MYSQL_LOADS: &str = "| mysql -uroot";

fn ok(stdout: &str) -> ExecReply {
    ExecReply {
        code: 0,
        stdout: stdout.as_bytes().to_vec(),
        stderr: Vec::new(),
    }
}

fn error(stderr: &str) -> ExecReply {
    ExecReply {
        code: 1,
        stdout: Vec::new(),
        stderr: stderr.as_bytes().to_vec(),
    }
}

/// The host directory mounted at `/havn-backups` in the container.
fn backups_on_host(call: &ExecCall) -> Option<PathBuf> {
    call.mounts.iter().find_map(|mount| match &mount.source {
        MountSource::HostPath(path) if mount.target == "/havn-backups" => Some(PathBuf::from(path)),
        _ => None,
    })
}

/// The volume the data is on.
fn volume_of(call: &ExecCall) -> String {
    let volume = call.mounts.iter().find_map(|mount| match &mount.source {
        MountSource::Volume(volume) => Some(volume.clone()),
        MountSource::HostPath(_) => None,
    });
    volume.unwrap()
}

/// What a person asks in the console: the number of rows is asked after it.
fn asked_of(command: &[String]) -> &str {
    &command[command.len() - 3]
}

/// What a database holds before anything else is loaded into it.
const SHOP: &str = "PGDMP a dump of the shop";
/// What MySQL holds after a load that broke off.
const HALF: &str = "half of a dump";

fn respond(postgres: &mut Postgres, call: &ExecCall) -> ExecReply {
    let command = &call.spec.command;
    let name = &call.container.name;
    let volume = volume_of(call);
    let held = postgres.holds.get(&volume).map_or(SHOP, String::as_str);
    // Another number for whatever is held.
    let count = if postgres.vague {
        "a few\n".to_owned()
    } else {
        format!("{}\n", held.len())
    };
    let image = call.container.image.as_str();
    let version = image.rsplit(':').next().unwrap();
    let asks_whether_ready = ["pg_isready", "mysqladmin"].contains(&command[0].as_str())
        || command
            .last()
            .is_some_and(|last| last.ends_with("redis-cli ping"));
    if asks_whether_ready && postgres.mute == Some(version) {
        return error("no response\n");
    }
    let in_backups = |file: &str| {
        let file = file.strip_prefix("/havn-backups/").unwrap();
        backups_on_host(call).unwrap().join(file)
    };
    postgres.calls.push(Call {
        container: name.clone(),
        id: call.container.id.clone(),
        command: command.clone(),
        env: call
            .spec
            .env
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect(),
    });
    let sql = command.last().map(String::as_str).unwrap_or_default();
    match command[0].as_str() {
        "pg_isready" if call.container.resources.memory < Some(postgres.needs) => ExecReply {
            code: 2,
            ..ExecReply::default()
        },
        "mysql" if postgres.keeps_old && sql.contains("DISCARD OLD PASSWORD") => {
            error("ERROR 2002 (HY000): Can't connect to local MySQL server\n")
        }
        "pg_dump" if postgres.dump_fails => error("pg_dump: error: out of memory\n"),
        "pg_dump" | "mysqldump" => {
            let mut parts = command.iter().filter_map(|part| part.split_once("file="));
            let (_, file) = parts.next().unwrap();
            std::fs::write(in_backups(file), held).unwrap();
            ok("")
        }
        // What is handed over is more than one file.
        "sh" if command[2].contains("--rdb") => {
            for file in &command[4..] {
                std::fs::write(in_backups(file), held).unwrap();
            }
            ok("")
        }
        "bash" if command[4].contains("pg_dumpall") => {
            for file in &command[7..] {
                std::fs::write(in_backups(file), held).unwrap();
            }
            ok("")
        }
        "bash" if command[4].contains(MYSQL_LOADS) && postgres.restore_fails => {
            postgres.restore_fails = false;
            postgres.holds.insert(volume, HALF.to_owned());
            error("ERROR 1062 (23000) at line 40: Duplicate entry '1' for key 'orders.PRIMARY'\n")
        }
        "sh" if command[2].contains("redis-check-rdb") && postgres.restore_fails => {
            postgres.restore_fails = false;
            error("the snapshot is damaged or incomplete\n")
        }
        "bash" if command[4].contains("vacuumdb") && postgres.restore_fails => {
            postgres.restore_fails = false;
            postgres.holds.insert(volume, HALF.to_owned());
            error("NOTICE:  a notice\nERROR:  type \"mood\" does not exist\n")
        }
        "sh" if sql.contains("$2 - $4") => ok(&count),
        "sh" if sql.contains("INFO keyspace") => ok("3\n"),
        "bash" if command[4].contains("reindex index") => {
            postgres.built_for.insert(volume, version.to_owned());
            ok(if postgres.refit_fails {
                "db_shop: could not create unique index \"names\"\nmaps: canceling statement\n"
            } else {
                ""
            })
        }
        "bash" if command[4].contains("vacuumdb") => {
            let dump = std::fs::read_to_string(in_backups(sql)).unwrap();
            postgres.holds.insert(volume.clone(), dump);
            postgres.built_for.insert(volume, version.to_owned());
            ok(&postgres.refused.join("\n"))
        }
        "bash" if command[4].contains(BESIDE) && command[4].ends_with(SETTLES) => {
            postgres.kept.remove(&volume);
            ok("")
        }
        "bash" if command[4].contains(BESIDE) => {
            let old = &command[7];
            if postgres
                .kept
                .get(&volume)
                .is_some_and(|(name, _)| name == old)
            {
                let (_, held) = postgres.kept.remove(&volume).unwrap();
                postgres.holds.insert(volume.clone(), held);
            }
            if !command[4].contains("pg_restore") {
                return ok("");
            }
            if postgres.restore_fails {
                return error(
                    "pg_restore: error: could not execute query: ERROR:  relation \"orders\" already exists\n",
                );
            }
            let dump = std::fs::read_to_string(in_backups(sql)).unwrap();
            let held = postgres.holds.insert(volume.clone(), dump);
            if old != "havn-old" {
                let held = held.unwrap_or_else(|| SHOP.to_owned());
                postgres.kept.insert(volume, (old.clone(), held));
            }
            if postgres.answer_lost {
                return error("the connection was lost\n");
            }
            ok("")
        }
        "bash" | "sh" if sql.starts_with("/havn-backups/") => {
            let dump = std::fs::read_to_string(in_backups(sql));
            postgres.holds.insert(volume, dump.unwrap());
            ok("")
        }
        "du" => ok("40960\t/var/lib/postgresql/data\n"),
        "bash" if command[4].contains("pg_extension") => {
            let own = postgres.installed.iter();
            let own = own.map(|named| format!("{}\tdb_shop\n", named.split(' ').next().unwrap()));
            let within = postgres.installed_within.iter();
            let lines = own.chain(within.map(|line| format!("{line}\n")));
            ok(&format!("pg_trgm\tdb_shop\n{}", lines.collect::<String>()))
        }
        "psql" if sql.contains("pg_extension") => {
            let more = postgres.installed.iter().map(|name| format!("{name}\n"));
            ok(&format!("pg_trgm 1.6\n{}", more.collect::<String>()))
        }
        "psql" if sql.contains("pg_available_extensions") => ok("pg_trgm\npgcrypto\n"),
        "psql" if sql.contains("pg_class") => ok(&count),
        "mysql" if sql.contains("information_schema.tables") => ok(&count),
        "psql" if sql.contains("information_schema.tables") => ok("3\n"),
        "psql" if command.iter().any(|part| part == "--csv") => {
            let reading = call
                .spec
                .env
                .get("PGOPTIONS")
                .is_some_and(|options| options.contains("default_transaction_read_only=on"));
            let lower = asked_of(command).to_lowercase();
            if lower.starts_with("select * from orders") {
                let mut csv = "id,total\n".to_owned();
                for row in 1..=150 {
                    csv.push_str(&format!("{row},{row}.50\n"));
                }
                ok(&format!("{csv}150\n"))
            } else if lower.starts_with("select letter") {
                ok(&format!("letter\n{}\n1\n", "é".repeat(CELL_LIMIT + 50)))
            } else if lower.contains("delete from") && reading {
                error("ERROR:  cannot execute DELETE in a read-only transaction\n")
            } else if lower.starts_with("delete") {
                ok("150\n")
            } else if lower.contains("nope") {
                error("ERROR:  relation \"nope\" does not exist\nLINE 1: select * from nope\n")
            } else {
                ok("?column?\n1\n1\n")
            }
        }
        _ => ok(""),
    }
}

/// A fresh installation whose runtime answers as PostgreSQL would.
fn installation(test: &str) -> (Harness<Sim>, Arc<Mutex<Postgres>>) {
    let sim = Sim::start(&fresh_dir(test));
    let postgres = Arc::new(Mutex::new(Postgres::default()));
    let shared = Arc::clone(&postgres);
    sim.mock
        .respond_to_exec(move |call| respond(&mut shared.lock().unwrap(), call));
    (sim.harness(Route::Databases), postgres)
}

fn deploy_shop(h: &mut Harness<Sim>) {
    h.open(Route::Apps)
        .press("New app")
        .type_into("Name", "shop")
        .press("Create app")
        .wait(1);
    h.open(Route::App("shop".into(), AppTab::Deploy))
        .press("Change")
        .type_into("Image", V1)
        .press("Save")
        .wait(1)
        .press("Deploy now")
        .wait(10);
    assert_eq!(h.world.data().app("shop").unwrap().live, Some(1));
}

fn create(h: &mut Harness<Sim>, name: &str, link: &str) {
    h.open(Route::DatabaseNew(None)).type_into("Name", name);
    if !link.is_empty() {
        h.type_into("Link to an app", link);
    }
    h.press("Create database").wait(1);
}

fn db(h: &Harness<Sim>, name: &str) -> Database {
    h.world.data().databases.get(name).cloned().unwrap()
}

fn run(h: &Harness<Sim>, command: Cmd) -> Outcome {
    h.world
        .engine
        .execute(&admin(), Command::Databases(command))
}

/// Asks for a database without going through the form.
fn ask_for(h: &Harness<Sim>, name: &str, kind: Kind, memory_mib: u64) -> Outcome {
    run(
        h,
        Cmd::Create {
            name: name.into(),
            kind,
            version: kind.versions()[0].into(),
            node: "local".into(),
            memory_mib,
            disk_gib: 5,
            nightly: false,
            link: String::new(),
        },
    )
}

fn sound(h: &Harness<Sim>) {
    let problems = h.problems();
    assert!(problems.is_empty(), "{problems:?}");
}

/// The runtime's containers, running or not.
fn containers(mock: &MockRuntime) -> Vec<ContainerInfo> {
    let tokio = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    tokio
        .block_on(mock.list(&ListFilter {
            include_stopped: true,
            ..ListFilter::default()
        }))
        .unwrap()
}

fn named(mock: &MockRuntime, name: &str) -> Option<ContainerInfo> {
    containers(mock).into_iter().find(|info| info.name == name)
}

fn spec(h: &Harness<Sim>, container: &str) -> Option<ContainerSpec> {
    let found = named(&h.world.mock, container)?;
    h.world.mock.spec(&found.id).ok()
}

/// Where the data of `container` is: the volume, and where it is mounted.
fn data_of(h: &Harness<Sim>, container: &str) -> (String, String) {
    let mounts = spec(h, container).unwrap().mounts;
    let mut volumes = mounts.into_iter().filter_map(|mount| match mount.source {
        MountSource::Volume(volume) => Some((volume, mount.target)),
        MountSource::HostPath(_) => None,
    });
    volumes.next().unwrap()
}

/// The commands run in `container`, each as one line.
fn commands_in(postgres: &Arc<Mutex<Postgres>>, container: &str) -> Vec<String> {
    postgres
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|call| call.container == container)
        .map(|call| call.command.join(" "))
        .collect()
}

/// A database called `name`, made and ready, with its first backup.
fn ready(test: &str, name: &str) -> (Harness<Sim>, Arc<Mutex<Postgres>>) {
    let (mut h, postgres) = installation(test);
    create(&mut h, name, "");
    h.wait(6);
    assert!(db(&h, name).operation.is_none(), "{}", h.text());
    (h, postgres)
}

// ---- making one ----

#[test]
fn creating_a_database_runs_it_with_a_volume_backs_it_up_and_links_the_app() {
    let (mut h, postgres) = installation("db-create");
    deploy_shop(&mut h);
    create(&mut h, "pg-billing", "shop");
    assert_eq!(h.ui.route, Route::Database("pg-billing".into()));
    assert!(h.sees("pg-billing is being created"), "{}", h.text());
    assert!(h.sees("pg-billing.db.havn.internal"));
    sound(&h);

    h.wait(8);
    assert!(
        h.sees("pg-billing is ready, and shop is restarting with its address."),
        "{}",
        h.text()
    );
    let made = db(&h, "pg-billing");
    assert_eq!(made.user, "billing");
    assert_eq!(made.apps, vec!["shop".to_owned()]);
    assert!(made.operation.is_none());

    // A real container, with its data on a volume of its own.
    let container = named(&h.world.mock, "havn-db-pg-billing").unwrap();
    assert_eq!(container.image.as_str(), "postgres:18.7");
    assert!(container.state.is_running());
    assert_eq!(
        container.resources.memory,
        Some(havn_types::ByteSize::mib(1024))
    );
    let (volume, _) = data_of(&h, "havn-db-pg-billing");
    assert!(volume.starts_with("havn-db-pg-billing_18.7_"), "{volume}");
    // It was asked whether it answers, then whether its user can sign in.
    let asked = commands_in(&postgres, "havn-db-pg-billing");
    assert!(
        asked[0].starts_with("pg_isready -q -h 127.0.0.1 -U billing"),
        "{asked:?}"
    );
    assert!(asked.iter().any(|line| line.ends_with("-c select 1")));

    // The first backup is a real file in the data directory.
    let backup = &made.backups[0];
    assert_eq!(
        (backup.kind, &backup.state),
        (BackupKind::Manual, &BackupState::Done)
    );
    let file = h
        .world
        .dir
        .join("backups/pg-billing")
        .join(format!("{}.dump", backup.id));
    assert_eq!(backup.size.bytes(), std::fs::metadata(&file).unwrap().len());

    // The app gets the address as a managed secret, through a deploy of
    // the same image that says why.
    let config = h.world.data().config.of("shop").cloned().unwrap();
    let variable = config.variable("DATABASE_URL").unwrap();
    assert!(variable.secret && variable.value.is_empty());
    assert!(variable.managed.as_deref().unwrap().contains("pg-billing"));
    let release = h.world.data().app("shop").unwrap().releases[0].clone();
    assert_eq!(release.image, V1);
    assert_eq!(release.note, "Linked to the database pg-billing");
    h.wait(10);
    assert_eq!(h.world.data().app("shop").unwrap().live, Some(2));

    // What it measures is what the database says, not made up.
    h.wait(60);
    let measured = db(&h, "pg-billing");
    assert_eq!(measured.used, havn_types::ByteSize(40960 * 1024));
    assert_eq!(measured.extensions, vec!["pg_trgm 1.6".to_owned()]);
    sound(&h);
}

#[test]
fn a_name_that_is_taken_or_a_version_not_offered_is_refused() {
    let (h, _) = ready("db-refusals", "pg-shop");
    let refusal = run(
        &h,
        Cmd::Create {
            name: "pg-shop".into(),
            kind: Kind::Postgres,
            version: "17.12".into(),
            node: "local".into(),
            memory_mib: 1024,
            disk_gib: 20,
            nightly: true,
            link: String::new(),
        },
    )
    .unwrap_err();
    assert_eq!(refusal.why, Why::Conflict);
    let refusal = run(
        &h,
        Cmd::Create {
            name: "pg-other".into(),
            kind: Kind::Postgres,
            version: "9.6".into(),
            node: "local".into(),
            memory_mib: 1024,
            disk_gib: 20,
            nightly: true,
            link: String::new(),
        },
    )
    .unwrap_err();
    assert_eq!(refusal.message, "Havn does not offer PostgreSQL 9.6.");
}

#[test]
fn memory_promised_to_a_database_is_not_given_away_again() {
    // The mock's server has 16 GiB.
    let (mut h, _) = installation("db-promised");
    ask_for(&h, "pg-big", Kind::Postgres, 12 * 1024).unwrap();
    // The server is measured on every tick, and knows of no promise.
    h.wait(5);
    let refusal = ask_for(&h, "pg-more", Kind::Postgres, 6 * 1024).unwrap_err();
    assert_eq!(refusal.why, Why::NoRoom, "{}", refusal.message);
    ask_for(&h, "pg-small", Kind::Postgres, 3 * 1024).unwrap();

    // Nor to an app: beside them there is room for two replicas of 512 MiB.
    deploy_shop(&mut h);
    let scale = apps::Cmd::Scale {
        app: "shop".into(),
        process: "web".into(),
        replicas: 3,
    };
    h.world
        .engine
        .execute(&admin(), Command::Apps(scale))
        .unwrap();
    h.wait(10);
    let data = h.world.data();
    let replicas = &data.cluster.containers;
    assert!(
        replicas
            .iter()
            .all(|replica| replica.memory_limit == ByteSize::mib(512)),
        "{replicas:?}"
    );
    assert_eq!(replicas.len(), 2, "{replicas:?}");
}

// ---- the password ----

#[test]
fn a_shown_password_is_the_one_the_container_was_made_with_and_hides_itself() {
    let (mut h, postgres) = ready("db-reveal", "pg-shop");
    h.open(Route::Database("pg-shop".into()))
        .press("Show the password")
        .wait(1);
    let password = db(&h, "pg-shop").password.unwrap();
    assert_eq!(password.len(), 32);
    assert!(h.sees(&password), "{}", h.text());
    assert_eq!(h.world.data().audit[0].action, "reveal_database_password");

    // Nowhere in the state file in the clear.
    let state = std::fs::read_to_string(h.world.dir.join("state.json")).unwrap();
    assert!(!state.contains(&password));

    h.wait(31);
    assert!(db(&h, "pg-shop").password.is_none());
    assert!(!h.sees(&password));
    drop(postgres);
}

#[test]
fn changing_the_password_sets_it_in_the_database_and_says_the_old_one_stopped() {
    let (mut h, postgres) = ready("db-rotate", "pg-shop");
    run(
        &h,
        Cmd::RevealPassword {
            name: "pg-shop".into(),
        },
    )
    .unwrap();
    let before = db(&h, "pg-shop").password.unwrap();
    h.open(Route::Database("pg-shop".into()))
        .press("Change the password");
    assert!(
        h.sees("Stops working at once: PostgreSQL keeps one password per user."),
        "{}",
        h.text()
    );
    h.press_in_dialog("Change the password").wait(4);
    let after = db(&h, "pg-shop");
    assert_eq!(
        after.old_password_until, None,
        "PostgreSQL keeps one password per user"
    );
    assert!(
        h.sees("The password was changed. The old one stopped working at once: PostgreSQL keeps one password per user."),
        "{}",
        h.text()
    );
    run(
        &h,
        Cmd::RevealPassword {
            name: "pg-shop".into(),
        },
    )
    .unwrap();
    let new = db(&h, "pg-shop").password.unwrap();
    assert_ne!(new, before);
    let altered = commands_in(&postgres, "havn-db-pg-shop")
        .into_iter()
        .find(|line| line.contains("ALTER ROLE"))
        .unwrap();
    assert!(altered.ends_with(&format!("ALTER ROLE \"shop\" PASSWORD '{new}'")));
    sound(&h);
}

#[test]
fn an_old_password_works_until_the_database_says_it_is_gone() {
    let (mut h, mysql) = installation("db-old-password");
    ask_for(&h, "mysql-crm", Kind::MySql, 1024).unwrap();
    h.wait(6);
    run(
        &h,
        Cmd::RotatePassword {
            name: "mysql-crm".into(),
        },
    )
    .unwrap();
    h.wait(6);
    assert!(db(&h, "mysql-crm").old_password_until.is_some());

    let tries = || {
        commands_in(&mysql, "havn-db-mysql-crm")
            .into_iter()
            .filter(|line| line.contains("DISCARD OLD PASSWORD"))
            .count()
    };
    mysql.lock().unwrap().keeps_old = true;
    h.wait(10 * 60);
    assert_eq!(tries(), 1, "asked once the ten minutes were up");
    assert!(
        db(&h, "mysql-crm").old_password_until.is_some(),
        "it still opens the database, and the page says so"
    );
    h.wait(60);
    assert_eq!(tries(), 2, "and again a minute later");

    mysql.lock().unwrap().keeps_old = false;
    h.wait(65);
    assert_eq!(tries(), 3);
    assert_eq!(db(&h, "mysql-crm").old_password_until, None);
    h.wait(120);
    assert_eq!(tries(), 3, "gone is gone");
}

// ---- restarting the linked apps ----

fn deploy_of_shop(image: &str) -> Command {
    Command::Deploys(deploys::Cmd::Start {
        app: "shop".into(),
        source: format!("image {image}"),
        anyway: false,
    })
}

fn link(h: &Harness<Sim>) -> String {
    let (name, app) = ("pg-shop".into(), "shop".into());
    run(h, Cmd::Link { name, app }).unwrap().note.unwrap()
}

/// What the environment of container `id` gives as its database.
fn address_in(h: &Harness<Sim>, id: &str) -> Option<String> {
    let found = h.world.mock.labelled("havn.container", id);
    let mut spec = h.world.mock.spec(&found[0]).unwrap();
    spec.env.remove("DATABASE_URL")
}

#[test]
fn a_freeze_and_a_second_admin_do_not_hold_up_a_new_address_or_password() {
    let (mut h, _) = ready("db-restart-frozen", "pg-shop");
    deploy_shop(&mut h);
    for command in [
        system::Cmd::SetRule {
            rule: Rule::SecondAdmin,
            on: true,
        },
        // Covers the Saturday afternoon the tests start on.
        system::Cmd::SaveFreeze {
            id: None,
            name: "Weekend".into(),
            when: When::Weekly {
                from_day: 4,
                from_hour: 16,
                to_day: 0,
                to_hour: 7,
            },
        },
    ] {
        h.world
            .engine
            .execute(&admin(), Command::System(command))
            .unwrap();
    }
    let frozen = h.world.engine.execute(&admin(), deploy_of_shop(V1));
    assert!(
        frozen
            .unwrap_err()
            .message
            .starts_with("Deploys are frozen")
    );

    assert_eq!(
        link(&h),
        "shop got the address of pg-shop and is restarting with it."
    );
    h.wait(12);
    assert_eq!(h.world.data().app("shop").unwrap().live, Some(2));
    let before = address_in(&h, "shop-web-r2-0").unwrap();

    let name = "pg-shop".into();
    run(&h, Cmd::RotatePassword { name }).unwrap();
    h.wait(20);
    let finished = db(&h, "pg-shop").finished.unwrap().text;
    assert!(
        finished.starts_with("The password was changed and shop restarted with it."),
        "{finished}"
    );
    assert_eq!(h.world.data().app("shop").unwrap().live, Some(3));
    assert_ne!(address_in(&h, "shop-web-r3-0").unwrap(), before);
}

#[test]
fn a_restart_asked_for_during_a_deploy_runs_what_that_deploy_made_live() {
    const V2: &str = "ghcr.io/acme/shop:2.0";
    let (mut h, _) = ready("db-restart-queued", "pg-shop");
    deploy_shop(&mut h);
    let engine = &h.world.engine;
    engine.execute(&admin(), deploy_of_shop(V2)).unwrap();
    assert_eq!(
        link(&h),
        "shop got the address of pg-shop and restarts with it once the deploy under way has ended."
    );
    h.wait(30);
    let shop = h.world.data().app("shop").cloned().unwrap();
    let live = shop.live_release().unwrap();
    assert_eq!(
        (live.version, live.image.as_str(), live.note.as_str()),
        (3, V2, "Linked to the database pg-shop")
    );
    assert!(address_in(&h, "shop-web-r3-0").is_some());
}

#[test]
fn an_app_that_is_not_restarted_is_said_to_be() {
    let (mut h, _) = ready("db-restart-refused", "pg-shop");
    deploy_shop(&mut h);
    let listed_only = Command::System(system::Cmd::SetRule {
        rule: Rule::AllowedRegistries,
        on: true,
    });
    h.world.engine.execute(&admin(), listed_only).unwrap();
    let refused = "could not be restarted with it: ghcr.io/acme/shop:1.0 is not from a registry";
    let note = link(&h);
    assert!(note.contains(refused), "{note}");
    let name = || "pg-shop".to_owned();
    run(&h, Cmd::RotatePassword { name: name() }).unwrap();
    h.wait(10);
    let finished = db(&h, "pg-shop").finished.unwrap().text;
    assert!(
        finished.starts_with(&format!("The password was changed. shop {refused}")),
        "{finished}"
    );

    // A restart that begins, and breaks off.
    let any = Command::System(system::Cmd::SetRule {
        rule: Rule::AllowedRegistries,
        on: false,
    });
    h.world.engine.execute(&admin(), any).unwrap();
    run(&h, Cmd::RotatePassword { name: name() }).unwrap();
    let made = (0..20).any(|_| {
        h.wait(1);
        !h.world
            .mock
            .labelled("havn.container", "shop-web-r2-0")
            .is_empty()
    });
    assert!(made, "{}", h.text());
    h.world.crash("shop-web-r2-0", 1);
    h.wait(10);
    let finished = db(&h, "pg-shop").finished.unwrap();
    assert!(
        !finished.ok
            && finished
                .text
                .starts_with("The password was changed. shop was not restarted with it: ")
            && finished.text.contains(
                " It has the old password until it is deployed again, or stopped and started."
            ),
        "{}",
        finished.text
    );
    let without = |h: &Harness<Sim>| {
        let mut alerts = h.world.data().alerts.alerts.into_iter();
        alerts.any(|alert| alert.title == "shop: the deploy of v2 failed" && !alert.is_over())
    };
    h.wait(5);
    assert!(without(&h), "which stays until it has the password");
    h.world
        .engine
        .execute(&admin(), deploy_of_shop(V1))
        .unwrap();
    h.wait(20);
    assert!(!without(&h));

    let app = || "shop".to_owned();
    let stop = Command::Apps(apps::Cmd::Stop { app: app() });
    h.world.engine.execute(&admin(), stop).unwrap();
    let unlinked = run(
        &h,
        Cmd::Unlink {
            name: name(),
            app: app(),
        },
    )
    .unwrap();
    assert_eq!(
        unlinked.note.as_deref(),
        Some("shop no longer has the address of pg-shop and starts without it when it next runs.")
    );
}

// ---- backups ----

#[test]
fn a_backup_by_hand_is_a_dump_in_the_data_directory_and_can_be_downloaded() {
    let (mut h, postgres) = ready("db-backup", "pg-shop");
    h.open(Route::Database("pg-shop".into()))
        .press("Back up now")
        .wait(3);
    let newest = db(&h, "pg-shop").backups[0].clone();
    assert_eq!(
        (newest.kind, newest.state.clone()),
        (BackupKind::Manual, BackupState::Done)
    );
    assert!(newest.size.bytes() > 0);
    assert!(
        h.sees(&format!("Backup {} is done.", newest.id)),
        "{}",
        h.text()
    );
    let dumped = commands_in(&postgres, "havn-db-pg-shop")
        .into_iter()
        .filter(|line| line.starts_with("pg_dump"))
        .count();
    assert_eq!(dumped, 2, "the first backup and this one");

    h.press_in(&newest.id.to_string(), "Download").wait(1);
    let made = format!(
        "A download link for backup {} of pg-shop was made.",
        newest.id
    );
    assert!(h.sees(&made), "{}", h.text());
    let download = || Cmd::Download {
        name: "pg-shop".into(),
        backup: newest.id,
    };
    let file = run(&h, download()).unwrap().file.unwrap();
    assert_eq!(file.name, format!("pg-shop-{}.dump", newest.id));
    assert!(h.world.fetch(&Actor::havn(), &file).is_none());
    let Contents::File(path) = h.world.fetch(&admin(), &file).unwrap().contents else {
        panic!("a dump is sent from the disk")
    };
    assert_eq!(std::fs::read(&path).unwrap(), b"PGDMP a dump of the shop");
    assert!(h.world.fetch(&admin(), &file).is_none(), "it works once");
    assert_eq!(h.world.data().audit[0].action, "download_backup");

    std::fs::remove_file(path).unwrap();
    let refusal = run(&h, download()).unwrap_err();
    assert_eq!(
        refusal.message,
        format!(
            "There is nothing to download of backup {}: its file is not on this server any more, and there is no copy at the backup target.",
            newest.id
        )
    );

    let refusal = run(
        &h,
        Cmd::SetTarget {
            url: "s3://backups/databases".into(),
            login: Some(Login {
                user: "havn".into(),
                secret: "not a real one".into(),
                ..Login::default()
            }),
        },
    )
    .unwrap_err();
    assert!(
        refusal
            .message
            .contains("without a way to reach storage on other servers")
    );
    sound(&h);
}

#[test]
fn the_nightly_backups_run_at_ten_past_three() {
    let (mut h, _) = ready("db-nightly", "pg-shop");
    run(
        &h,
        Cmd::Create {
            name: "pg-quiet".into(),
            kind: Kind::Postgres,
            version: "16.16".into(),
            node: "local".into(),
            memory_mib: 512,
            disk_gib: 5,
            nightly: false,
            link: String::new(),
        },
    )
    .unwrap();
    // From 15:58 to 03:11 the next night.
    h.wait(11 * 3_600 + 13 * 60);
    let shop = db(&h, "pg-shop");
    assert_eq!(shop.backups.len(), 2, "{:?}", shop.backups);
    assert_eq!(
        (shop.backups[0].kind, shop.backups[0].state.clone()),
        (BackupKind::Nightly, BackupState::Done)
    );
    assert!(db(&h, "pg-quiet").backups.is_empty(), "it asked for none");
    // It is Sunday night: the newest finished backup is tested as well.
    let test = shop.restore_test.unwrap();
    assert!(test.ok, "{}", test.note);
    assert_eq!(test.backup, shop.backups[1].id);
}

/// Lets time go by until the last second before the backups of Monday,
/// a night without restore tests. That of Sunday was taken late by then.
fn before_the_night(h: &mut Harness<Sim>) {
    let now = h.world.data().now.as_millis().unsigned_abs() / 1_000;
    let (day, due) = (86_400, 3 * 3_600 + 10 * 60);
    h.world.jump(2 * day - now % day + due - 5);
    h.wait(4);
    assert_eq!(nightly_backups(h), [BackupState::Done]);
}

fn nightly_backups(h: &Harness<Sim>) -> Vec<BackupState> {
    let backups = db(h, "pg-shop").backups.into_iter();
    backups
        .filter(|backup| backup.kind == BackupKind::Nightly)
        .map(|backup| backup.state)
        .collect()
}

fn give(memory_mib: u64, disk_gib: u64) -> Cmd {
    Cmd::Resize {
        name: "pg-shop".into(),
        memory_mib,
        disk_gib,
    }
}

#[test]
fn a_backup_being_taken_is_not_ended_by_a_new_memory_limit_or_a_restore() {
    let (mut h, _) = ready("db-nightly-resize", "pg-shop");
    before_the_night(&mut h);
    h.wait(1);
    assert_eq!(nightly_backups(&h)[0], BackupState::Running);
    let restore = Cmd::Restore {
        name: "pg-shop".into(),
        to: db(&h, "pg-shop").backups[1].at,
        backup: None,
        over_live: true,
    };
    for command in [give(2048, 20), restore] {
        let refusal = run(&h, command).unwrap_err();
        assert_eq!(refusal.why, Why::Conflict);
        assert_eq!(
            refusal.message,
            "pg-shop is being backed up. Wait for that to finish."
        );
    }
    // The disk alone needs no new container.
    run(&h, give(1024, 30)).unwrap();
    h.wait(1);
    assert_eq!(nightly_backups(&h)[0], BackupState::Done);
}

#[test]
fn a_nightly_backup_due_during_a_restart_with_new_memory_is_taken_after_it() {
    let (mut h, _) = ready("db-resize-nightly", "pg-shop");
    before_the_night(&mut h);
    run(&h, give(2048, 20)).unwrap();
    h.wait(1);
    assert!(db(&h, "pg-shop").operation.is_some());
    assert_eq!(nightly_backups(&h).len(), 1);
    h.wait(8);
    assert!(db(&h, "pg-shop").finished.unwrap().ok);
    assert_eq!(nightly_backups(&h), [BackupState::Done, BackupState::Done]);
}

#[test]
fn a_clock_that_was_ahead_does_not_keep_the_nightly_backups_off() {
    let (mut h, _) = ready("db-clock-ahead", "pg-shop");
    before_the_night(&mut h);
    h.wait(3);
    let taken = nightly_backups(&h).len();
    // A minute back, the time of the backups comes a second time.
    h.world.set_back(60);
    h.wait(120);
    assert_eq!(nightly_backups(&h).len(), taken);

    // By a clock that is a day ahead, tomorrow's are taken now.
    h.world.jump(86_400);
    h.wait(3);
    assert_eq!(nightly_backups(&h).len(), taken + 1);
    h.world.set_back(86_400);
    h.wait(3);
    assert_eq!(nightly_backups(&h).len(), taken + 2, "at once");
    h.wait(60);
    assert_eq!(nightly_backups(&h).len(), taken + 2, "and once");
    h.world.jump(86_400);
    h.wait(3);
    assert_eq!(nightly_backups(&h).len(), taken + 3, "then every night");
}

#[test]
fn a_backup_from_a_clock_that_was_ahead_can_be_restored_once_it_is_set_right() {
    let (mut h, _) = ready("db-backup-ahead", "pg-shop");
    let month = 30 * 86_400;
    h.world.jump(month);
    for _ in 0..2 {
        let name = "pg-shop".into();
        run(&h, Cmd::Backup { name }).unwrap();
        h.wait(4);
    }
    h.world.set_back(month as i64);
    h.wait(4);
    let now = h.world.data().now;
    let backups = db(&h, "pg-shop").backups;
    assert!(backups.iter().all(|backup| backup.at <= now));
    let mut own = backups.iter().filter(|b| b.kind == BackupKind::Manual);
    let (newest, before) = (own.next().unwrap().at, own.next().unwrap().at);
    assert_eq!(newest.duration_since(before).as_secs(), 60, "told apart");
    let restore = Cmd::Restore {
        name: "pg-shop".into(),
        to: before,
        backup: None,
        over_live: true,
    };
    run(&h, restore).unwrap();
    h.wait(20);
    assert!(db(&h, "pg-shop").finished.unwrap().ok);
}

#[test]
fn a_new_database_is_not_linked_to_an_app_that_got_another_one_meanwhile() {
    let (mut h, _) = installation("db-linked-meanwhile");
    deploy_shop(&mut h);
    create(&mut h, "pg-first", "");
    h.wait(8);
    create(&mut h, "pg-second", "shop");
    assert!(db(&h, "pg-second").operation.is_some());
    let (name, app) = ("pg-first".into(), "shop".into());
    run(&h, Cmd::Link { name, app }).unwrap();
    h.wait(8);
    assert_eq!(db(&h, "pg-first").apps, ["shop"]);
    assert!(db(&h, "pg-second").apps.is_empty());
    assert_eq!(
        db(&h, "pg-second").finished.unwrap().text,
        "pg-second is ready, but not linked. shop already gets its DATABASE_URL from pg-first. Unlink pg-first first."
    );
}

#[test]
fn databases_brought_back_on_a_server_with_another_name_are_on_it() {
    let (h, _) = ready("db-other-name", "pg-shop");
    h.world.engine.save().unwrap();
    let world = h.world.restart_with(|world| {
        world["data"]["databases"]["list"][0]["node"] = "the-lost-one".into();
    });
    let mut h = world.harness(Route::Databases);
    h.wait(3);
    assert_eq!(db(&h, "pg-shop").node, "local");
    let name = "pg-shop".into();
    run(&h, Cmd::Backup { name }).unwrap();
}

#[test]
fn the_night_that_summer_time_ends_has_its_backups_once() {
    let zone = Zone::Named(TzName::find("Europe/Helsinki").unwrap());
    let sim = Sim::start_with(&fresh_dir("db-summer-time"), |config| {
        config.installation.zone = zone;
    });
    sim.mock
        .respond_to_exec(|call| respond(&mut Postgres::default(), call));
    let mut h = sim.harness(Route::Databases);
    create(&mut h, "pg-shop", "");
    // To 31 October 2027, 00:05 UTC. At 01:00 UTC, 04:00 becomes 03:00.
    h.world.jump(27_245_220 - 60);
    h.wait(60);
    let before = nightly_backups(&h).len();
    for _ in 0..4 * 60 {
        h.world.jump(60);
    }
    assert_eq!(nightly_backups(&h).len(), before + 1);
}

#[test]
fn old_backups_go_at_night_and_the_newest_finished_one_stays() {
    let (mut h, _) = ready("db-old-backups", "pg-shop");
    run(
        &h,
        Cmd::SetNightly {
            name: "pg-shop".into(),
            on: false,
        },
    )
    .unwrap();
    run(
        &h,
        Cmd::Backup {
            name: "pg-shop".into(),
        },
    )
    .unwrap();
    h.wait(4);
    let before = db(&h, "pg-shop").backups;
    assert_eq!(before.len(), 2);

    // Over a month nobody made another, with nightly backups off.
    h.world.jump(35 * 86_400);
    h.wait(2);
    let left = db(&h, "pg-shop").backups;
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0].id, before[0].id);
    let file = |id: u32| {
        h.world
            .dir
            .join("backups/pg-shop")
            .join(format!("{id}.dump"))
    };
    assert!(file(before[0].id).exists());
    assert!(!file(before[1].id).exists());
}

#[test]
fn backups_go_on_from_the_last_id_in_a_state_of_an_earlier_havn() {
    let (mut h, _) = ready("db-old-ids", "pg-shop");
    let back_up = |h: &mut Harness<Sim>| {
        let name = "pg-shop".into();
        run(h, Cmd::Backup { name }).unwrap();
        h.wait(4);
    };
    back_up(&mut h);
    let before = db(&h, "pg-shop").backups;
    assert_eq!(before.len(), 2);
    let dir = h.world.dir.join("backups/pg-shop");
    let file = |id: u32| dir.join(format!("{id}.dump"));
    for backup in &before {
        std::fs::write(file(backup.id), format!("dump {}", backup.id)).unwrap();
    }

    // The counters were in the snapshot. Last night's backups were missed.
    let Harness { world, .. } = h;
    let world = world.restart_with(|world| {
        let keep = world["databases"].as_object_mut().unwrap();
        let last = keep.remove("last_backup").unwrap();
        let night = keep.remove("last_backup_night").unwrap();
        assert_eq!(last, before[0].id);
        let old = &mut world["data"]["databases"];
        old["next_backup"] = last;
        old["last_backup_night"] = (night.as_i64().unwrap() - 1).into();
    });
    let mut h = world.harness(Route::Databases);
    h.wait(4);
    back_up(&mut h);

    let after = db(&h, "pg-shop").backups;
    let last = before[0].id;
    let ids: Vec<u32> = after.iter().map(|backup| backup.id).collect();
    assert_eq!(ids, [last + 2, last + 1, last, before[1].id]);
    assert_eq!(after[1].kind, BackupKind::Nightly, "the night's, made late");
    for backup in &after[..2] {
        assert_eq!(backup.state, BackupState::Done);
        assert!(file(backup.id).exists());
    }
    for backup in &before {
        assert_eq!(
            std::fs::read_to_string(file(backup.id)).unwrap(),
            format!("dump {}", backup.id),
            "no dump is written over"
        );
    }
}

// ---- restores ----

#[test]
fn of_two_backups_of_one_minute_the_chosen_one_is_restored() {
    let (mut h, postgres) = ready("db-restore-chosen", "pg-shop");
    let minute = |backup: &Backup| backup.at.as_millis().div_euclid(60_000);
    let older = loop {
        let name = "pg-shop".into();
        run(&h, Cmd::Backup { name }).unwrap();
        h.wait(4);
        let backups = db(&h, "pg-shop").backups;
        if minute(&backups[0]) == minute(&backups[1]) {
            break backups[1].clone();
        }
    };
    for (over_live, container) in [
        (true, "havn-db-pg-shop"),
        (false, "havn-db-pg-shop-restored"),
    ] {
        let restore = Cmd::Restore {
            name: "pg-shop".into(),
            to: older.at,
            backup: Some(older.id),
            over_live,
        };
        run(&h, restore).unwrap();
        h.wait(15);
        let loaded = commands_in(&postgres, container);
        let loaded: Vec<&String> = loaded
            .iter()
            .filter(|line| line.contains("pg_restore"))
            .collect();
        let file = format!("/havn-backups/{}.dump", older.id);
        assert_eq!(loaded.len(), 1, "{loaded:?}");
        assert!(loaded[0].ends_with(&file), "{loaded:?}");
    }
    let unknown = Cmd::Restore {
        name: "pg-shop".into(),
        to: older.at,
        backup: Some(999),
        over_live: true,
    };
    assert_eq!(run(&h, unknown).unwrap_err().why, Why::Missing);
}

#[test]
fn a_restore_makes_a_copy_from_the_backup_and_nothing_uses_it_until_asked() {
    let (mut h, postgres) = ready("db-restore-copy", "pg-shop");
    let backup = db(&h, "pg-shop").backups[0].clone();
    h.wait(60);

    // A moment between backups cannot be had: there is no change log.
    let refusal = run(
        &h,
        Cmd::Restore {
            name: "pg-shop".into(),
            to: backup.at.plus(std::time::Duration::from_secs(30 * 60)),
            backup: None,
            over_live: false,
        },
    );
    assert!(refusal.is_err(), "it is in the future anyway");
    h.wait(3_600);
    let refusal = run(
        &h,
        Cmd::Restore {
            name: "pg-shop".into(),
            to: backup.at.plus(std::time::Duration::from_secs(30 * 60)),
            backup: None,
            over_live: false,
        },
    )
    .unwrap_err();
    assert_eq!(refusal.why, Why::Refused);
    assert!(
        refusal
            .message
            .contains(&format!("The nearest before is backup {}", backup.id)),
        "{}",
        refusal.message
    );

    let note = run(
        &h,
        Cmd::Restore {
            name: "pg-shop".into(),
            to: backup.at,
            backup: None,
            over_live: false,
        },
    )
    .unwrap();
    assert_eq!(
        note.note.as_deref(),
        Some("Restoring into pg-shop-restored, beside pg-shop. pg-shop itself is not touched.")
    );
    h.wait(8);
    let copy = db(&h, "pg-shop-restored");
    assert!(copy.operation.is_none(), "{:?}", copy.finished);
    assert!(copy.apps.is_empty());
    assert_eq!(copy.restored_from, Some(("pg-shop".to_owned(), backup.at)));
    assert!(copy.finished.unwrap().text.contains("Nothing uses it yet."));
    let restored = commands_in(&postgres, "havn-db-pg-shop-restored");
    assert!(
        restored.iter().any(|line| line.contains("pg_restore")
            && line.ends_with(&format!(
                " shop_restored havn-old /havn-backups/{}.dump",
                backup.id
            ))),
        "{restored:?}"
    );
    assert!(
        commands_in(&postgres, "havn-db-pg-shop")
            .iter()
            .all(|line| !line.contains("pg_restore")),
        "the original is never touched"
    );
    h.open(Route::Database("pg-shop-restored".into()));
    sound(&h);
}

#[test]
fn restoring_over_the_live_data_stops_the_apps_takes_a_safety_backup_and_starts_them_again() {
    let (mut h, postgres) = installation("db-restore-over");
    deploy_shop(&mut h);
    create(&mut h, "pg-shop", "shop");
    h.wait(30);
    let backup = db(&h, "pg-shop").backups[0].clone();
    run(
        &h,
        Cmd::Restore {
            name: "pg-shop".into(),
            to: backup.at,
            backup: None,
            over_live: true,
        },
    )
    .unwrap();
    h.wait(1);
    assert!(
        h.world.data().app("shop").unwrap().stopped,
        "shop is stopped first"
    );
    h.wait(12);
    let after = db(&h, "pg-shop");
    assert!(after.operation.is_none(), "{:?}", after.finished);
    let safety = after
        .backups
        .iter()
        .find(|backup| backup.kind == BackupKind::Safety)
        .unwrap();
    let text = after.finished.unwrap().text;
    assert!(
        text.contains(&format!(
            "What was in it before is in safety backup {}.",
            safety.id
        )),
        "{text}"
    );
    assert!(text.contains("shop was stopped during the restore and started again after."));
    assert!(!h.world.data().app("shop").unwrap().stopped);
    let restored = commands_in(&postgres, "havn-db-pg-shop");
    assert!(restored.iter().any(|line| line.contains("pg_restore")
        && line.contains(&format!(" shop havn-old-{} /havn-backups/", safety.id))));
}

#[test]
fn a_restore_over_the_live_data_that_breaks_off_changes_nothing() {
    let (mut h, postgres) = ready("db-restore-fails", "pg-shop");
    postgres.lock().unwrap().restore_fails = true;
    let backup = db(&h, "pg-shop").backups[0].clone();
    run(
        &h,
        Cmd::Restore {
            name: "pg-shop".into(),
            to: backup.at,
            backup: None,
            over_live: true,
        },
    )
    .unwrap();
    h.wait(12);
    let after = db(&h, "pg-shop");
    let finished = after.finished.unwrap();
    assert!(!finished.ok);
    assert!(
        finished.text.contains("relation \"orders\" already exists"),
        "{}",
        finished.text
    );
    assert!(
        finished
            .text
            .contains("so pg-shop still holds what it held before.")
    );
    // Whatever is left of it is seen to where nothing of it runs any more.
    let calls = &postgres.lock().unwrap().calls;
    let beside = |call: &&Call| call.command.iter().any(|part| part.contains(BESIDE));
    let beside: Vec<&Call> = calls.iter().filter(beside).collect();
    let [broke_off, puts_back] = beside[..] else {
        panic!("{} commands", beside.len());
    };
    assert_eq!(broke_off.command[7], puts_back.command[7]);
    assert_ne!(broke_off.id, puts_back.id, "in a container made anew");
}

#[test]
fn a_restore_whose_answer_is_lost_is_undone_although_it_worked() {
    let (mut h, postgres) = ready("db-restore-unheard", "pg-shop");
    let (volume, _) = data_of(&h, "havn-db-pg-shop");
    let backup = db(&h, "pg-shop").backups[0].clone();
    let restore = Cmd::Restore {
        name: "pg-shop".into(),
        to: backup.at,
        backup: Some(backup.id),
        over_live: true,
    };
    {
        let mut postgres = postgres.lock().unwrap();
        postgres.holds.insert(volume.clone(), "since".to_owned());
        postgres.answer_lost = true;
    }
    run(&h, restore.clone()).unwrap();
    h.wait(12);
    let finished = db(&h, "pg-shop").finished.unwrap();
    assert!(
        finished.text.contains("still holds what it held before"),
        "{}",
        finished.text
    );
    {
        let mut postgres = postgres.lock().unwrap();
        assert_eq!(postgres.holds[&volume], "since");
        postgres.answer_lost = false;
    }
    // One that is heard of keeps nothing once it is over.
    run(&h, restore).unwrap();
    h.wait(12);
    assert!(db(&h, "pg-shop").finished.unwrap().ok);
    let postgres = postgres.lock().unwrap();
    assert_eq!(postgres.holds[&volume], SHOP);
    assert!(postgres.kept.is_empty());
}

/// Restores shop's database over its live data and stops Havn after `second`
/// seconds of that, with the state it has then on disk or, as in a crash,
/// with what it had saved by itself; `phase` shifts the regular saves. However
/// far it had got, the database must hold one of the two in the end, and say
/// which. What is written to it once the restore is over must stay. Returns
/// whether the restore was over before Havn stopped.
fn stopped_while_restoring(kind: Kind, fails: bool, saved: bool, phase: u64, second: u64) -> bool {
    let case = format!("{kind:?}-{fails}-{saved}-{phase}-{second}");
    let (mut h, postgres) = installation(&format!("db-stopped-{case}"));
    deploy_shop(&mut h);
    ask_for(&h, "db-shop", kind, 1024).unwrap();
    h.wait(8);
    let name = || "db-shop".to_owned();
    let (volume, _) = data_of(&h, "havn-db-db-shop");
    let hold = |held: &str| {
        let mut postgres = postgres.lock().unwrap();
        postgres.holds.insert(volume.clone(), held.to_owned());
    };
    let app = "shop".to_owned();
    run(&h, Cmd::Link { name: name(), app }).unwrap();
    hold("before");
    run(&h, Cmd::Backup { name: name() }).unwrap();
    h.wait(20 + phase);
    hold("since");
    postgres.lock().unwrap().restore_fails = fails;
    let backup = db(&h, "db-shop").backups[0].clone();
    let restore = Cmd::Restore {
        name: name(),
        to: backup.at,
        backup: None,
        over_live: true,
    };
    run(&h, restore).unwrap();
    h.wait(second);
    let over = db(&h, "db-shop").operation.is_none();
    if over {
        hold("after");
    }
    if saved {
        h.world.engine.save().unwrap();
    }
    let mut h = h.world.restart(true).harness(Route::Databases);
    h.wait(40);

    let after = db(&h, "db-shop");
    assert!(after.operation.is_none(), "{case}: {:?}", after.operation);
    let finished = after.finished.unwrap();
    let held = |id: u32| {
        let file = h.world.dir.join(format!("backups/db-shop/{id}.dump"));
        std::fs::read_to_string(file).unwrap_or_default()
    };
    assert_eq!(
        held(backup.id),
        "before",
        "{case}: the backup is still there"
    );
    for backup in &after.backups {
        assert_ne!(backup.state, BackupState::Running, "{case}: {}", backup.id);
        assert_eq!(
            !held(backup.id).is_empty(),
            backup.state.is_done(),
            "{case}"
        );
    }
    let postgres = postgres.lock().unwrap();
    let holds = &postgres.holds[&volume];
    let expected = match (over, finished.ok) {
        (true, _) => "after",
        (false, true) => "before",
        (false, false) => "since",
    };
    assert_eq!(holds, expected, "{case}: {}", finished.text);
    assert!(postgres.kept.is_empty(), "{case}: {:?}", postgres.kept);
    if finished.ok {
        let safety = after.backups.iter().find(|backup| {
            let named = format!("safety backup {}.", backup.id);
            finished.text.contains(&named)
        });
        assert_eq!(held(safety.unwrap().id), "since", "{case}");
    }
    // A load that Havn no longer hears of may still run in its container.
    let loads: Vec<&ContainerId> = postgres
        .calls
        .iter()
        .filter(|call| {
            let line = call.command.join(" ");
            line.contains("pg_restore") || line.contains(MYSQL_LOADS)
        })
        .map(|call| &call.id)
        .collect();
    let places: BTreeSet<&ContainerId> = loads.iter().copied().collect();
    assert_eq!(
        loads.len(),
        places.len(),
        "{case}: two loads in one container"
    );
    let data = h.world.data();
    assert!(!data.app("shop").unwrap().stopped, "{case}");
    assert_eq!(data.cluster.of_app("shop").count(), 1, "{case}");
    over
}

/// From `second` of a restore over shop's database on, Havn cannot write down
/// how far it is for `long` seconds, and then starts again with what it had
/// written before. What shop writes once it runs again must stay, or be in a
/// backup. Returns whether the restore was over before that.
fn unwritten_while_restoring(kind: Kind, fails: bool, long: u64, second: u64) -> bool {
    let case = format!("{kind:?}-{fails}-{long}-{second}");
    let (mut h, postgres) = installation(&format!("db-unwritten-{case}"));
    deploy_shop(&mut h);
    ask_for(&h, "db-shop", kind, 1024).unwrap();
    h.wait(8);
    let (volume, _) = data_of(&h, "havn-db-db-shop");
    let hold = |held: &str| {
        let mut postgres = postgres.lock().unwrap();
        postgres.holds.insert(volume.clone(), held.to_owned());
    };
    let (name, app) = (|| "db-shop".to_owned(), "shop".to_owned());
    run(&h, Cmd::Link { name: name(), app }).unwrap();
    hold("before");
    run(&h, Cmd::Backup { name: name() }).unwrap();
    h.wait(20);
    hold("since");
    postgres.lock().unwrap().restore_fails = fails;
    let restore = Cmd::Restore {
        name: name(),
        to: db(&h, "db-shop").backups[0].at,
        backup: None,
        over_live: true,
    };
    run(&h, restore).unwrap();
    h.world.engine.save().unwrap();
    h.wait(second);
    if db(&h, "db-shop").operation.is_none() {
        return true;
    }
    h.world.cannot_save();
    h.wait(long);
    let shown = db(&h, "db-shop");
    let stopped = h.world.data().app("shop").unwrap().stopped;
    // Unless its end was written down before that began to fail.
    let on_record = shown.operation.is_none();
    if let Some(operation) = shown.operation {
        assert!(stopped || long < 90, "{case}");
        let trouble = operation.trouble.unwrap_or_default();
        assert!(
            long < 90 || trouble.contains("could not write down"),
            "{case}: {trouble}"
        );
    } else {
        assert!(!stopped, "{case}");
        hold("after");
    }
    h.world.can_save();
    let mut h = h.world.restart(true).harness(Route::Databases);
    h.wait(40);

    let after = db(&h, "db-shop");
    let finished = after.finished.unwrap();
    assert!(after.operation.is_none(), "{case}: {}", finished.text);
    assert!(!h.world.data().app("shop").unwrap().stopped, "{case}");
    let postgres = postgres.lock().unwrap();
    let expected = match (on_record, finished.ok) {
        (true, _) => "after",
        (false, true) => "before",
        (false, false) => "since",
    };
    let holds = &postgres.holds[&volume];
    assert_eq!(holds, expected, "{case}: {}", finished.text);
    let in_a_backup = after.backups.iter().any(|backup| {
        let file = format!("backups/db-shop/{}.dump", backup.id);
        std::fs::read_to_string(h.world.dir.join(file)).is_ok_and(|held| held == "since")
    });
    assert!(in_a_backup || !finished.ok, "{case}: what it held is gone");
    assert!(postgres.kept.is_empty(), "{case}: {:?}", postgres.kept);
    false
}

#[test]
fn a_restore_goes_no_further_than_what_is_written_down() {
    for kind in [Kind::Postgres, Kind::MySql] {
        for (fails, long) in [(false, 40), (false, 100), (true, 100)] {
            let mut seconds = 0..60;
            assert!(seconds.any(|second| unwritten_while_restoring(kind, fails, long, second)));
        }
    }
}

fn stopped_at_every_second_of_a_restore(kind: Kind) {
    let stops = |fails, saved, phase| {
        let mut seconds = 0..60;
        assert!(seconds.any(|second| stopped_while_restoring(kind, fails, saved, phase, second)));
    };
    for fails in [false, true] {
        stops(fails, true, 0);
        (0..5).for_each(|phase| stops(fails, false, phase));
    }
}

#[test]
fn a_restart_at_any_moment_of_a_restore_over_postgres_loses_nothing() {
    stopped_at_every_second_of_a_restore(Kind::Postgres);
}

#[test]
fn a_restart_at_any_moment_of_a_restore_over_mysql_loses_nothing() {
    stopped_at_every_second_of_a_restore(Kind::MySql);
}

#[test]
fn an_app_waits_for_the_restore_over_the_database_it_uses() {
    let (mut h, _) = installation("db-restore-deploy");
    deploy_shop(&mut h);
    create(&mut h, "pg-shop", "shop");
    h.wait(30);
    let restore = Cmd::Restore {
        name: "pg-shop".into(),
        to: db(&h, "pg-shop").backups[0].at,
        backup: None,
        over_live: true,
    };
    run(&h, restore.clone()).unwrap();
    h.open(Route::app("shop")).wait(2);
    let start = Command::Apps(apps::Cmd::Start { app: "shop".into() });
    let refusal = h.world.engine.execute(&admin(), start).unwrap_err();
    assert_eq!(refusal.why, Why::Conflict);
    assert_eq!(
        refusal.message,
        "shop uses pg-shop, which is being restored over its live data. Wait for that to finish."
    );
    assert!(!h.button("Start the app").unwrap().is_enabled());

    // A deploy, by a person or for a push, is not lost: it waits.
    let v2 = "ghcr.io/acme/shop:2.0";
    h.world
        .engine
        .execute(&admin(), deploy_of_shop(v2))
        .unwrap();
    while db(&h, "pg-shop").operation.is_some() {
        let data = h.world.data();
        assert_eq!(data.deploys[0].state, DeployState::Queued);
        let mut containers = data.cluster.of_app("shop");
        assert!(containers.all(|c| c.state == ContainerState::Stopping));
        h.wait(1);
        if db(&h, "pg-shop").operation.is_some() {
            let waits = "waits its turn: shop uses pg-shop, which is being restored";
            assert!(h.sees(waits), "{}", h.text());
            sound(&h);
        }
    }
    assert!(db(&h, "pg-shop").finished.unwrap().ok);
    // The other way round, a restore waits for a deploy.
    h.wait(1);
    let refusal = run(&h, restore).unwrap_err();
    assert_eq!(
        refusal.message,
        "A deploy of shop is running. Wait for it to finish before restoring over pg-shop."
    );
    h.wait(20);
    let shop = h.world.data().app("shop").cloned().unwrap();
    assert_eq!(shop.live_release().unwrap().image, v2);
    assert!(!shop.stopped);
}

#[test]
fn a_deploy_does_not_start_an_app_on_a_half_restored_database() {
    let (mut h, mysql) = installation("db-half-restored");
    deploy_shop(&mut h);
    ask_for(&h, "db-shop", Kind::MySql, 1024).unwrap();
    h.wait(8);
    let (name, app) = (|| "db-shop".to_owned(), "shop".to_owned());
    run(&h, Cmd::Link { name: name(), app }).unwrap();
    run(&h, Cmd::Backup { name: name() }).unwrap();
    h.wait(20);
    let restore = Cmd::Restore {
        name: name(),
        to: db(&h, "db-shop").backups[0].at,
        backup: None,
        over_live: true,
    };
    run(&h, restore).unwrap();
    h.wait(1);
    let v2 = deploy_of_shop("ghcr.io/acme/shop:2.0");
    h.world.engine.execute(&admin(), v2).unwrap();
    // The restore breaks off, and so does putting back what was there.
    let (volume, _) = data_of(&h, "havn-db-db-shop");
    let fail = |h: &mut Harness<Sim>| {
        mysql.lock().unwrap().restore_fails = true;
        h.wait(1);
        mysql.lock().unwrap().holds.get(&volume).cloned()
    };
    while fail(&mut h).as_deref() != Some(HALF) {}
    // That is the end of it once it is written down.
    h.world.cannot_save();
    (0..90).for_each(|_| drop(fail(&mut h)));
    let trouble = db(&h, "db-shop").operation.unwrap().trouble.unwrap();
    assert!(trouble.contains("could not write down"), "{trouble}");
    h.world.can_save();
    while db(&h, "db-shop").operation.is_some() {
        fail(&mut h);
    }
    let finished = db(&h, "db-shop").finished.unwrap();
    assert!(
        finished.text.contains("Its apps stay stopped"),
        "{}",
        finished.text
    );
    let safety = db(&h, "db-shop").backups[0].clone();
    assert_eq!(safety.kind, BackupKind::Safety);
    h.wait(20);
    let data = h.world.data();
    let DeployState::Failed { reason } = &data.deploys[0].state else {
        panic!("{:?}", data.deploys[0].state);
    };
    assert!(
        reason.contains("db-shop could not be put back as it was"),
        "{reason}"
    );
    assert!(data.app("shop").unwrap().stopped);
    assert_eq!(data.cluster.of_app("shop").count(), 0);
    assert_eq!(mysql.lock().unwrap().holds[&volume], HALF);
    sound(&h);

    // It stays so while no restore works, and starts with the one that does.
    let restore = || Cmd::Restore {
        name: name(),
        to: safety.at,
        backup: Some(safety.id),
        over_live: true,
    };
    mysql.lock().unwrap().restore_fails = true;
    run(&h, restore()).unwrap();
    h.wait(30);
    let finished = db(&h, "db-shop").finished.unwrap();
    assert!(finished.text.contains("was put back"), "{}", finished.text);
    assert!(h.world.data().app("shop").unwrap().stopped);
    let mut h = h.world.restart(true).harness(Route::Databases);
    run(&h, restore()).unwrap();
    h.wait(30);
    let finished = db(&h, "db-shop").finished.unwrap();
    assert!(
        finished
            .text
            .contains("shop was stopped during the restore and started again after."),
        "{}",
        finished.text
    );
    assert_eq!(mysql.lock().unwrap().holds[&volume], SHOP);
    let data = h.world.data();
    assert!(!data.app("shop").unwrap().stopped);
    assert_eq!(data.cluster.of_app("shop").count(), 1);
}

#[test]
fn a_restore_test_restores_into_a_throwaway_copy_and_removes_it() {
    let (mut h, postgres) = ready("db-test-restore", "pg-shop");
    h.open(Route::Database("pg-shop".into()));
    run(
        &h,
        Cmd::TestRestore {
            name: "pg-shop".into(),
        },
    )
    .unwrap();
    h.wait(2);
    assert!(named(&h.world.mock, "havn-db-pg-shop-test").is_some());
    h.wait(6);
    let after = db(&h, "pg-shop");
    let test = after.restore_test.unwrap();
    assert!(test.ok, "{}", test.note);
    assert_eq!(
        test.note,
        "The restored copy answered a query: it holds 3 tables."
    );
    assert_eq!(after.backups[0].tested, Some(true));
    assert!(h.sees("restores cleanly."), "{}", h.text());
    assert!(named(&h.world.mock, "havn-db-pg-shop-test").is_none());
    assert!(
        !h.world
            .mock
            .volumes()
            .contains(&"havn-db-pg-shop-test".to_owned())
    );
    let restored = commands_in(&postgres, "havn-db-pg-shop-test");
    assert!(restored.iter().any(|line| line.contains("pg_restore")));
    sound(&h);
}

#[test]
fn a_backup_that_failed_its_restore_test_is_warned_of_when_it_is_chosen() {
    let (mut h, postgres) = ready("db-test-warns", "pg-shop");
    h.open(Route::Database("pg-shop".into()));
    postgres.lock().unwrap().restore_fails = true;
    let name = || "pg-shop".to_owned();
    run(&h, Cmd::TestRestore { name: name() }).unwrap();
    h.wait(8);
    let backup = db(&h, "pg-shop").backups[0].clone();
    assert_eq!(backup.tested, Some(false));
    let text = h.text();
    let begins = format!("#{} · ", backup.id);
    let choice = text.lines().find(|line| line.trim().starts_with(&begins));
    h.press(choice.unwrap().trim());
    assert!(
        h.sees("Choose another one if you can.") && !h.sees("Pick a moment"),
        "{}",
        h.text()
    );
}

// ---- the console ----

#[test]
fn the_console_runs_in_the_database_reads_by_default_and_shows_a_hundred_rows() {
    let (mut h, postgres) = ready("db-console", "pg-shop");
    h.open(Route::Database("pg-shop".into()))
        .type_into("Query", "select * from orders")
        .press("Run")
        .wait(2);
    let console = db(&h, "pg-shop").console.unwrap();
    match console.answer {
        Answer::Rows {
            columns,
            rows,
            total,
        } => {
            assert_eq!(columns, vec!["id".to_owned(), "total".to_owned()]);
            assert_eq!(rows.len(), ROW_LIMIT);
            assert_eq!(total, 150);
        }
        other => panic!("{other:?}"),
    }
    assert!(h.sees("Showing the first 100 of 150 rows."), "{}", h.text());
    assert_eq!(h.world.data().audit[0].action, "query_database");

    h.type_into("Query", "delete from orders")
        .press("Run")
        .wait(2);
    assert!(
        h.sees("This session only reads. Switch on writing to run DELETE."),
        "{}",
        h.text()
    );
    // One that starts like a statement that reads does reach the database.
    let hidden = "with gone as (delete from orders returning id) select * from gone";
    h.type_into("Query", hidden).press("Run").wait(2);
    assert!(
        h.sees("This session only reads. Switch on writing to run DELETE."),
        "{}",
        h.text()
    );
    let reading = postgres
        .lock()
        .unwrap()
        .calls
        .iter()
        .rev()
        .find(|call| call.command.len() > 3 && asked_of(&call.command) == hidden)
        .map(|call| call.env.clone())
        .unwrap();
    assert!(
        reading
            .iter()
            .any(|(name, value)| name == "PGOPTIONS" && value.contains("read_only=on")),
        "the database itself refuses the write"
    );

    h.type_into("Query", "delete from orders")
        .press("Allow changing data")
        .press_in_dialog("Allow changing data")
        .press("Run")
        .wait(2);
    assert!(h.sees("Done. 150 rows changed."), "{}", h.text());
    assert_eq!(h.world.data().audit[0].action, "query_database_writing");

    h.type_into("Query", "select * from nope")
        .press("Run")
        .wait(2);
    assert!(h.sees("Relation \"nope\" does not exist."), "{}", h.text());
    sound(&h);
}

#[test]
fn a_session_that_reads_is_not_talked_out_of_it() {
    let (mut h, postgres) = ready("db-console-reads", "pg-shop");
    h.open(Route::Database("pg-shop".into()));
    for sql in [
        "set transaction read write; delete from orders",
        "\\! touch /tmp/here",
        "copy orders to program 'touch /tmp/here'",
    ] {
        h.type_into("Query", sql).press("Run").wait(2);
        assert!(
            h.sees("This session only reads") && h.sees("witch on writing to run"),
            "{}",
            h.text()
        );
        assert!(
            !commands_in(&postgres, "havn-db-pg-shop")
                .iter()
                .any(|line| line.contains(sql)),
            "{sql} was not even sent"
        );
    }
    // The one at the end is not a second statement.
    h.type_into("Query", "select 1;").press("Run").wait(2);
    assert!(matches!(
        db(&h, "pg-shop").console.unwrap().answer,
        Answer::Rows { .. }
    ));
}

#[test]
fn an_answer_is_kept_for_the_one_who_asked_and_not_on_disk() {
    let (mut h, _) = ready("db-console-private", "pg-shop");
    h.open(Route::Database("pg-shop".into()))
        .type_into("Query", "select letter from mail")
        .press("Run")
        .wait(2);
    let Answer::Rows { rows, .. } = db(&h, "pg-shop").console.unwrap().answer else {
        panic!("{}", h.text());
    };
    // A value as long as a book is cut, and says so.
    let cell = &rows[0][0];
    assert!(cell.starts_with(&"é".repeat(CELL_LIMIT)));
    assert!(
        cell.ends_with("… (cut: 2000 of 2050 characters)"),
        "{cell:?}"
    );

    let console = |data: havn_ui_contract::data::Snapshot| {
        data.databases.get("pg-shop").unwrap().console.clone()
    };
    let someone = Actor {
        name: "someone else".to_owned(),
        ..admin()
    };
    assert_eq!(console(h.world.engine.view(&someone).1), None);
    assert_eq!(console(h.world.engine.snapshot().1), None);
    h.world.engine.save().unwrap();
    let state = std::fs::read_to_string(h.world.dir.join("state.json")).unwrap();
    assert!(!state.contains("ééé"));
}

/// The database redis-cache, made and ready, with its first backup.
fn redis(test: &str) -> (Harness<Sim>, Arc<Mutex<Postgres>>) {
    let (mut h, played) = installation(test);
    h.open(Route::DatabaseNew(None))
        .type_into("Kind", "redis")
        .type_into("Name", "redis-cache")
        .press("Create database")
        .wait(8);
    (h, played)
}

#[test]
fn redis_has_no_console_and_is_backed_up_as_the_others_are() {
    let (mut h, played) = redis("db-redis");
    let made = db(&h, "redis-cache");
    assert_eq!(made.finished.unwrap().text, "redis-cache is ready.");
    assert_eq!(made.backups[0].state, BackupState::Done);
    assert!(h.sees("Redis is not a SQL database"), "{}", h.text());
    sound(&h);

    h.press("Test a restore now").wait(12);
    let test = db(&h, "redis-cache").restore_test.unwrap();
    assert_eq!(
        (test.ok, test.note.as_str()),
        (true, "The restored copy answered a query: it holds 3 keys.")
    );
    // The snapshot was left for a container that was made again after it.
    let calls = &played.lock().unwrap().calls;
    let of_test = calls
        .iter()
        .filter(|call| call.container == "havn-db-redis-cache-test");
    let (ids, left): (Vec<_>, Vec<_>) = of_test
        .map(|call| (&call.id, call.command.join(" ").contains("restore.part")))
        .unzip();
    let left = left.iter().position(|left| *left).unwrap();
    assert_ne!(ids[left], *ids.last().unwrap());
}

#[test]
fn redis_is_restored_over_the_live_data_by_a_start_with_the_snapshot() {
    let (mut h, played) = redis("db-redis-over");
    let to = db(&h, "redis-cache").backups[0].at;
    let restore = |over_live| Cmd::Restore {
        name: "redis-cache".into(),
        to,
        backup: None,
        over_live,
    };
    let live = "havn-db-redis-cache";
    let held = |h: &Harness<Sim>, container: &str| {
        let (volume, _) = data_of(h, container);
        played.lock().unwrap().holds.get(&volume).cloned()
    };
    let (volume, _) = data_of(&h, live);
    let newer = "newer keys".to_owned();
    played.lock().unwrap().holds.insert(volume, newer);
    run(&h, restore(true)).unwrap();
    h.wait(20);
    let after = db(&h, "redis-cache");
    let ended = after.finished.unwrap();
    assert!(ended.ok, "{}", ended.text);
    assert_eq!(held(&h, live).as_deref(), Some(SHOP));
    let safety = &after.backups[0];
    assert_eq!(safety.kind, BackupKind::Safety);
    let file = format!("backups/redis-cache/{}.dump", safety.id);
    let file = std::fs::read_to_string(h.world.dir.join(file)).unwrap();
    assert_eq!(file, "newer keys");
    let id = |h: &Harness<Sim>| named(&h.world.mock, live).unwrap().id;
    let calls = |played: &Arc<Mutex<Postgres>>| {
        let played = played.lock().unwrap();
        let last = played.calls.iter().rev();
        let left = |call: &&Call| call.command.join(" ").contains("restore.part");
        last.clone().find(left).map(|call| call.id.clone())
    };
    assert_ne!(calls(&played), Some(id(&h)), "started again with it");

    // A damaged snapshot changes nothing: the safety backup goes back in.
    played.lock().unwrap().restore_fails = true;
    run(&h, restore(true)).unwrap();
    h.wait(30);
    let ended = db(&h, "redis-cache").finished.unwrap();
    assert!(
        !ended.ok && ended.text.contains("the snapshot is damaged or incomplete"),
        "{}",
        ended.text
    );
    assert!(
        ended.text.contains("was put back from the safety backup"),
        "{}",
        ended.text
    );

    // Beside it, into a copy.
    run(&h, restore(false)).unwrap();
    h.wait(15);
    let list = h.world.data().databases.list;
    let copy = list.iter().find(|made| made.name != "redis-cache").unwrap();
    assert!(copy.finished.as_ref().unwrap().ok, "{:?}", copy.finished);
    let copy = held(&h, &format!("havn-db-{}", copy.name));
    assert_eq!(copy.as_deref(), Some(SHOP));
}

// ---- links, limits, deleting ----

#[test]
fn unlinking_takes_the_address_away_and_deleting_a_linked_database_needs_saying_so() {
    let (mut h, _) = installation("db-unlink-delete");
    deploy_shop(&mut h);
    create(&mut h, "pg-shop", "shop");
    h.wait(20);
    let refusal = run(
        &h,
        Cmd::Delete {
            name: "pg-shop".into(),
            apps_may_break: false,
        },
    )
    .unwrap_err();
    assert_eq!(
        refusal.message,
        "pg-shop is still linked to shop. Unlink first, or confirm that they may break."
    );

    run(
        &h,
        Cmd::Unlink {
            name: "pg-shop".into(),
            app: "shop".into(),
        },
    )
    .unwrap();
    let config = h.world.data().config.of("shop").cloned().unwrap();
    assert!(config.variable("DATABASE_URL").is_none());
    h.wait(12);

    h.open(Route::Database("pg-shop".into()))
        .press("Delete this database");
    assert!(
        h.sees("Havn cannot bring the database back from them by itself.")
            || h.sees("Nothing: it has no finished backup."),
        "{}",
        h.text()
    );
    h.type_into("Type pg-shop to confirm", "pg-shop")
        .press("Delete database")
        .wait(2);
    assert!(h.world.data().databases.get("pg-shop").is_none());
    assert!(h.sees("Deleted, backups still kept"), "{}", h.text());
    assert!(named(&h.world.mock, "havn-db-pg-shop").is_none());
    let mut volumes = h.world.mock.volumes().into_iter();
    assert!(!volumes.any(|volume| volume.starts_with("havn-db-pg-shop")));
    assert!(
        h.world.dir.join("backups/pg-shop").exists(),
        "its backups are kept for 30 days"
    );
    sound(&h);
}

#[test]
fn limits_cannot_go_below_what_is_used() {
    let (mut h, _) = ready("db-limits", "pg-shop");
    h.wait(60);
    assert_eq!(
        run(
            &h,
            Cmd::Resize {
                name: "pg-shop".into(),
                memory_mib: 1024,
                disk_gib: 30,
            },
        )
        .unwrap()
        .note
        .as_deref(),
        Some("pg-shop may now grow to 30 GiB.")
    );
    let refusal = run(
        &h,
        Cmd::Resize {
            name: "pg-shop".into(),
            memory_mib: 100,
            disk_gib: 30,
        },
    )
    .unwrap_err();
    assert_eq!(refusal.why, Why::Invalid);
}

/// The memory the container of `pg-shop` has.
fn memory(h: &Harness<Sim>) -> Option<ByteSize> {
    named(&h.world.mock, "havn-db-pg-shop")
        .unwrap()
        .resources
        .memory
}

#[test]
fn a_new_memory_limit_makes_the_container_again() {
    let (mut h, _) = ready("db-memory", "pg-shop");
    let before = named(&h.world.mock, "havn-db-pg-shop").unwrap().id;
    let data = data_of(&h, "havn-db-pg-shop");
    h.open(Route::Database("pg-shop".into()))
        .press("Change limits")
        .type_into("Memory, in MiB", "2048");
    assert!(
        h.sees("New memory restarts the database: it does not answer for some seconds"),
        "{}",
        h.text()
    );
    h.press("Save limits").wait(1);
    assert!(
        h.sees("pg-shop is being restarted with 2 GiB of memory"),
        "{}",
        h.text()
    );
    h.wait(4);
    assert!(
        h.sees("pg-shop was restarted and has 2 GiB of memory now."),
        "{}",
        h.text()
    );
    assert_eq!(db(&h, "pg-shop").memory, ByteSize::gib(2));
    assert_eq!(memory(&h), Some(ByteSize::gib(2)));
    assert_ne!(named(&h.world.mock, "havn-db-pg-shop").unwrap().id, before);
    assert_eq!(data_of(&h, "havn-db-pg-shop"), data, "its data stayed");
    sound(&h);
}

#[test]
fn a_memory_limit_the_database_does_not_start_with_is_taken_back() {
    let (mut h, postgres) = ready("db-memory-low", "pg-shop");
    postgres.lock().unwrap().needs = ByteSize::mib(512);
    let resize = Cmd::Resize {
        name: "pg-shop".into(),
        memory_mib: 256,
        disk_gib: 20,
    };
    run(&h, resize.clone()).unwrap();
    h.wait(310);
    let after = db(&h, "pg-shop");
    let finished = after.finished.unwrap();
    assert!(!finished.ok);
    assert!(
        finished.text.starts_with(
            "pg-shop did not run with 256 MiB of memory: it did not answer within 5 minutes"
        ),
        "{}",
        finished.text
    );
    assert!(
        finished
            .text
            .ends_with("It was put back and runs with 1 GiB again."),
        "{}",
        finished.text
    );
    assert_eq!(after.memory, ByteSize::gib(1));
    assert_eq!(memory(&h), Some(ByteSize::gib(1)));

    // When even the old limit does not help, that is said too.
    postgres.lock().unwrap().needs = ByteSize::gib(4);
    run(&h, resize).unwrap();
    h.wait(620);
    let after = db(&h, "pg-shop");
    assert!(after.operation.is_none());
    let text = after.finished.unwrap().text;
    assert!(text.contains("Going back to 1 GiB failed too"), "{text}");
    assert_eq!(memory(&h), Some(ByteSize::gib(1)));
}

// ---- a restart of Havn ----

#[test]
fn a_restart_keeps_the_database_and_its_password_and_makes_its_container_again() {
    let (h, _) = ready("db-restart", "pg-shop");
    run(
        &h,
        Cmd::RevealPassword {
            name: "pg-shop".into(),
        },
    )
    .unwrap();
    let password = db(&h, "pg-shop").password.unwrap();
    let sim = h.world.restart(false);
    let mut h = sim.harness(Route::Database("pg-shop".into()));
    h.wait(12);
    assert!(
        named(&h.world.mock, "havn-db-pg-shop").is_some(),
        "the fresh runtime got its container back"
    );
    run(
        &h,
        Cmd::RevealPassword {
            name: "pg-shop".into(),
        },
    )
    .unwrap();
    assert_eq!(db(&h, "pg-shop").password.unwrap(), password);
}

#[test]
fn a_backup_cut_off_by_a_restart_is_said_to_have_failed() {
    let (mut h, _) = ready("db-cut-off", "pg-shop");
    run(
        &h,
        Cmd::Backup {
            name: "pg-shop".into(),
        },
    )
    .unwrap();
    // The dump is asked for and written down, and Havn stops before it
    // hears the answer.
    h.wait(1);
    h.world.engine.save().unwrap();
    let sim = h.world.restart(true);
    let mut h = sim.harness(Route::Database("pg-shop".into()));
    h.wait(1);
    let after = db(&h, "pg-shop");
    assert!(after.operation.is_none());
    assert_eq!(
        after.backups[0].state,
        BackupState::Failed("Havn restarted while it was being taken".to_owned())
    );
    assert!(
        after
            .finished
            .unwrap()
            .text
            .contains("Havn restarted during this step")
    );
}

// ---- object storage ----

/// Removes a test's folder when the test ends.
struct Gone(PathBuf);

impl Drop for Gone {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An installation with object storage on, and the store it was given.
/// Bind the folder guard first, so it is dropped last.
fn storage_on(test: &str) -> (Gone, Harness<Sim>, Arc<FakeStore>) {
    let shelf = FakeStore::new(test);
    let store: Arc<dyn ObjectStore> = shelf.clone();
    let dir = fresh_dir(test);
    let sim = Sim::start_with(&dir, |config| {
        config.objects = Some(Objects {
            store,
            endpoint: "http://localhost:7090".to_owned(),
        });
    });
    (Gone(dir), sim.harness(Route::Storage), shelf)
}

fn bucket(h: &Harness<Sim>, name: &str) -> storage::Bucket {
    h.world.data().storage.bucket(name).cloned().unwrap()
}

fn why_off(h: &Harness<Sim>, label: &str) -> String {
    let button = h
        .button(label)
        .unwrap_or_else(|| panic!("no button {label}: {}", h.text()));
    assert!(!button.is_enabled(), "{label} can be pressed");
    format!("{:?}", button.ready)
}

#[test]
fn a_bucket_and_its_key_reach_the_store_and_the_secret_is_kept_sealed() {
    let (_gone, mut h, shelf) = storage_on("storage-bucket");
    assert!(h.sees("http://localhost:7090"), "how to connect is shown");
    h.type_into("Name", "uploads")
        .press("Create bucket")
        .wait(1);
    assert!(h.sees("Created the bucket uploads."), "{}", h.text());
    assert!(shelf.usage().contains_key("uploads"));
    assert_eq!(shelf.granted().buckets.len(), 1);

    h.type_into("What it is for", "billing uploads")
        .type_into("Opens", "uploads")
        .type_into("It may", "read")
        .press("Create key")
        .wait(1);
    let key = h.world.data().storage.keys[0].clone();
    assert!(key.read_only);
    let granted = shelf.granted();
    let rule = granted.key(&key.id).expect("the store knows the key");
    assert_eq!(rule.bucket.as_deref(), Some("uploads"));
    assert!(rule.read_only);
    let secret = rule.secret.clone();
    assert_eq!(secret.len(), 40);
    assert!(
        h.sees(&secret),
        "the secret is shown to the one who made it"
    );
    assert!(h.sees("Shown this once"));
    sound(&h);

    // Never in clear on disk: not in the state, not in the audit log.
    h.wait(5);
    for file in ["state.json", "audit.jsonl"] {
        let text = std::fs::read_to_string(h.world.dir.join(file)).unwrap();
        assert!(!text.contains(&secret), "{file} holds the secret");
    }
    h.press("I have copied it").wait(1);
    assert!(!h.sees(&secret));

    // What the store counted is what the page shows.
    for key in ["a", "b", "c"] {
        shelf.write("uploads", key, "text", h.world.data().now);
    }
    shelf.used.lock().unwrap().insert(key.id.clone());
    h.wait(1);
    let uploads = bucket(&h, "uploads");
    assert_eq!((uploads.objects, uploads.size), (3, ByteSize(12)));
    assert!(h.world.data().storage.keys[0].last_used.is_some());

    // A new key for Havn locks the secret again; the store's is the same.
    h.world
        .engine
        .execute(
            &admin(),
            Command::System(havn_ui_contract::data::system::Cmd::ChangeKey),
        )
        .unwrap();
    let sim = h.world.restart(true);
    let mut h = sim.harness(Route::Storage);
    h.wait(1);
    assert_eq!(
        shelf.granted().key(&key.id).unwrap().secret,
        secret,
        "it opens after a restart"
    );

    // Emptying wants the name; deleting wants it empty and takes its keys.
    h.press_in("uploads", "Manage");
    assert!(why_off(&h, "Delete the bucket").contains("It still holds 3 objects."));
    h.press("Empty it")
        .type_into("Type uploads to confirm", "uploads")
        .press("Empty the bucket")
        .wait(1);
    assert_eq!(bucket(&h, "uploads").objects, 0);
    h.press("Delete the bucket")
        .press_in_dialog("Delete the bucket")
        .wait(1);
    assert!(h.world.data().storage.buckets.is_empty());
    assert!(h.world.data().storage.keys.is_empty());
    assert_eq!(shelf.granted(), Access::default());
    sound(&h);
}

#[test]
fn a_linked_app_gets_its_own_key_and_variables_and_loses_them_when_unlinked() {
    let (_gone, mut h, shelf) = storage_on("storage-link");
    deploy_shop(&mut h);
    h.open(Route::Storage)
        .type_into("Name", "media")
        .press("Create bucket")
        .wait(1)
        .press_in("media", "Manage")
        .type_into("Link an app", "shop");
    // The address here is localhost, which a container cannot reach: said
    // before and after.
    assert!(h.sees(storage::UNREACHABLE_FROM_APPS), "{}", h.text());
    h.press("Link").wait(1);
    let note = format!(
        "shop got a key to media and is restarting with it. {}",
        storage::UNREACHABLE_FROM_APPS
    );
    assert!(h.sees(&note), "{}", h.text());
    let key = h.world.data().storage.keys[0].clone();
    assert_eq!(key.app.as_deref(), Some("shop"));
    let secret = shelf.granted().key(&key.id).unwrap().secret.clone();

    // A release that says why, and the variables on the app's settings.
    let shop = h.world.data().app("shop").cloned().unwrap();
    assert_eq!(shop.releases[0].note, "Linked to the bucket media");
    let config = h.world.data().config.of("shop").cloned().unwrap();
    assert_eq!(config.variable("S3_BUCKET").unwrap().value, "media");
    let shown = config.variable("S3_SECRET_ACCESS_KEY").unwrap();
    assert!(shown.secret && shown.value.is_empty());
    h.wait(10);

    // What a container of the app is given.
    let env = env_of_a_command(&mut h);
    assert_eq!(
        env.get("S3_ENDPOINT").map(String::as_str),
        Some("http://localhost:7090")
    );
    assert_eq!(env.get("S3_ACCESS_KEY_ID"), Some(&key.id));
    assert_eq!(env.get("AWS_SECRET_ACCESS_KEY"), Some(&secret));
    assert_eq!(env.get("AWS_REGION").map(String::as_str), Some("us-east-1"));
    let line = format!("{} and {secret}", key.id);
    let shown = printed_by_the_command(&mut h, &line);
    assert!(
        shown.contains(&format!("{} and [hidden]", key.id)),
        "{shown:?}"
    );

    // The link's key goes with the link, not on its own.
    let refusal = h
        .world
        .engine
        .execute(
            &admin(),
            Command::Storage(storage::Cmd::RevokeKey { id: key.id.clone() }),
        )
        .unwrap_err();
    assert!(
        refusal
            .message
            .contains("Unlink shop from the bucket instead."),
        "{}",
        refusal.message
    );
    assert!(why_off(&h, "Delete the bucket").contains("shop uses it."));

    h.press_in("shop", "Unlink")
        .press_in_dialog("Unlink")
        .wait(1);
    assert!(h.world.data().storage.keys.is_empty());
    assert!(
        shelf.granted().keys.is_empty(),
        "the store refuses the key at once"
    );
    assert!(
        h.world
            .data()
            .config
            .of("shop")
            .unwrap()
            .variable("S3_BUCKET")
            .is_none()
    );
    sound(&h);
}

/// The environment a one-off command of shop is given, which is what its
/// containers get.
fn env_of_a_command(h: &mut Harness<Sim>) -> std::collections::HashMap<String, String> {
    h.world
        .engine
        .execute(
            &admin(),
            Command::Work(havn_ui_contract::data::work::Cmd::RunCommand {
                app: "shop".into(),
                command: "env".into(),
            }),
        )
        .unwrap();
    h.wait(1);
    let once = h
        .world
        .mock
        .labelled("havn.once", "shop-command-1")
        .into_iter()
        .next()
        .expect("the command's container");
    h.world.mock.spec(&once).unwrap().env.into_iter().collect()
}

/// What the page shows when that command of shop prints `line`.
fn printed_by_the_command(h: &mut Harness<Sim>, line: &str) -> Vec<String> {
    let once = h.world.mock.labelled("havn.once", "shop-command-1");
    let stdout = havn_runtime_api::LogSource::Stdout;
    h.world.mock.write_log(&once[0], stdout, line).unwrap();
    h.wait(1);
    let output = h.world.data().work.commands[0].output.clone();
    output.into_iter().map(|line| line.text).collect()
}

// ---- what one person sees, and what one-off containers get ----

#[test]
fn a_shown_password_is_shown_only_to_the_one_who_asked() {
    let (h, postgres) = ready("db-reveal-one", "pg-shop");
    run(
        &h,
        Cmd::RevealPassword {
            name: "pg-shop".into(),
        },
    )
    .unwrap();
    assert!(db(&h, "pg-shop").password.is_some(), "the one who asked");
    let someone_else = havn_engine::Actor {
        name: "Tóra S.".to_owned(),
        ..admin()
    };
    let (_, theirs) = h.world.engine.view(&someone_else);
    assert!(theirs.databases.get("pg-shop").unwrap().password.is_none());
    let (_, shared) = h.world.engine.snapshot();
    assert!(shared.databases.get("pg-shop").unwrap().password.is_none());
    drop(postgres);
}

#[test]
fn a_one_off_command_of_a_linked_app_gets_the_database_address() {
    let (mut h, postgres) = installation("db-once-env");
    deploy_shop(&mut h);
    create(&mut h, "pg-billing", "shop");
    h.wait(20);
    let env = env_of_a_command(&mut h);
    let url = env.get("DATABASE_URL").expect("the database's address");
    assert!(url.starts_with("postgres://billing:"), "{url}");
    assert!(
        url.contains("@pg-billing.db.havn.internal:5432/billing"),
        "{url}"
    );
    assert_eq!(env.get("HAVN_APP").map(String::as_str), Some("shop"));

    // Which it can print, and the page does not show.
    let password = url.split([':', '@']).nth(2).unwrap();
    let line = format!("DATABASE_URL={url}, so the password is {password}");
    let shown = printed_by_the_command(&mut h, &line);
    let hidden = "DATABASE_URL=[hidden], so the password is [hidden]".to_owned();
    assert!(shown.contains(&hidden), "{shown:?}");
    drop(postgres);
}

#[test]
fn a_key_change_locks_the_passwords_again_and_they_still_open() {
    let (h, postgres) = ready("db-key-change", "pg-shop");
    let reveal = || {
        run(
            &h,
            Cmd::RevealPassword {
                name: "pg-shop".into(),
            },
        )
        .unwrap();
        db(&h, "pg-shop").password.unwrap()
    };
    let before = reveal();
    h.world
        .engine
        .execute(
            &admin(),
            Command::System(havn_ui_contract::data::system::Cmd::ChangeKey),
        )
        .unwrap();
    assert_eq!(reveal(), before, "the same password, under the new key");
    drop(postgres);
}

#[test]
fn restore_picker_submits_the_exact_backup_including_seconds() {
    let (mut h, _) = ready("backup-picker", "pg-shop");
    let backup = db(&h, "pg-shop").backups[0].clone();
    assert_ne!(backup.at.as_millis() % 60_000, 0);
    h.open(Route::Database("pg-shop".into()));
    assert!(!h.sees("5 minutes ago"));
    let label = h
        .text()
        .lines()
        .find(|line| line.starts_with(&format!("#{} ·", backup.id)))
        .unwrap()
        .to_owned();
    h.press(&label).press("Restore as a copy").wait(1);
    assert!(h.sent().contains(&Command::Databases(Cmd::Restore {
        name: "pg-shop".into(),
        to: backup.at,
        backup: Some(backup.id),
        over_live: false
    })));
}
