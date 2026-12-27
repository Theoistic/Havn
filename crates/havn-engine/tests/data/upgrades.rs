//! Upgrades of databases: on the same files, into new ones, and every way
//! they can go wrong.

use havn_engine::host::{HostDisk, HostLoad, HostSurvey};
use havn_engine::{Host, HostProbe};
use havn_ui_contract::data::databases::{Backup, Finished, Work};

use super::*;

/// The database every test here upgrades, and its container.
const NAME: &str = "db-shop";
const OWN: &str = "havn-db-db-shop";
const NEXT: &str = "havn-db-db-shop_next";
/// The volume of one that an earlier Havn made and never gave new files.
const OLD_VOLUME: &str = "havn-db-db-shop";

/// An upgrade: the kind, the version before, the one after, and whether that
/// takes new files.
type Way = (Kind, &'static str, &'static str, bool);
const SAME_FILES: Way = (Kind::Postgres, "17.2", "17.12", false);
const NEW_FILES: Way = (Kind::Postgres, "17.2", "18.7", true);
const WAYS: [Way; 6] = [
    SAME_FILES,
    NEW_FILES,
    (Kind::MySql, "8.4", "8.4.13", false),
    (Kind::MySql, "8.0", "9.7.4", true),
    (Kind::Redis, "7.4", "7.4.12", false),
    (Kind::Redis, "7.4", "8.12.2", true),
];

/// The database as an earlier Havn made it, on a version that is offered no
/// more. The app shop uses it, and it holds "since".
fn on((kind, from, ..): Way, test: &str) -> (Harness<Sim>, Arc<Mutex<Postgres>>) {
    let (mut h, played) = installation(test);
    deploy_shop(&mut h);
    ask_for(&h, NAME, kind, 1024).unwrap();
    h.wait(6);
    // Its container is made again with that version, on a volume whose name
    // was not written down then.
    let volume = data_of(&h, OWN).0;
    remove(&h, OWN);
    let sim = &h.world;
    sim.drive(sim.mock.remove_volume(&volume)).unwrap();
    let mut h = h
        .world
        .restart_with(|world| {
            world["data"]["databases"]["list"][0]["version"] = from.into();
            world["databases"]["volumes"]
                .as_object_mut()
                .unwrap()
                .clear();
        })
        .harness(Route::Databases);
    h.wait(4);
    let link = Cmd::Link {
        name: NAME.into(),
        app: "shop".into(),
    };
    run(&h, link).unwrap();
    h.wait(20);
    assert_eq!(version(&h, OWN), from);
    hold(&played, OLD_VOLUME, "since");
    (h, played)
}

/// Someone removes `container` by hand.
fn remove(h: &Harness<Sim>, container: &str) {
    let id = named(&h.world.mock, container).unwrap().id;
    let tokio = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    tokio.block_on(h.world.mock.remove(&id, true)).unwrap();
}

/// Keeps the state from being saved, or lets it be again.
fn keep_from_saving(h: &Harness<Sim>, keep: bool) {
    let in_the_way = h.world.dir.join("state.json.partial");
    if keep {
        std::fs::create_dir(in_the_way).unwrap();
    } else {
        std::fs::remove_dir(in_the_way).unwrap();
    }
}

fn hold(played: &Arc<Mutex<Postgres>>, volume: &str, held: &str) {
    let holds = &mut played.lock().unwrap().holds;
    holds.insert(volume.to_owned(), held.to_owned());
}

fn upgrade(h: &Harness<Sim>, to: &str) -> Outcome {
    let (name, to) = (NAME.to_owned(), to.to_owned());
    run(h, Cmd::Upgrade { name, to })
}

fn check(h: &mut Harness<Sim>, to: &str) -> Vec<String> {
    let (name, to) = (NAME.to_owned(), to.to_owned());
    run(h, Cmd::Precheck { name, to }).unwrap();
    until_idle(h, |_| {});
    db(h, NAME).precheck.unwrap().problems
}

/// Lets the database finish what it does, and looks every second.
fn until_idle(h: &mut Harness<Sim>, mut look: impl FnMut(&Harness<Sim>)) {
    for _ in 0..600 {
        if db(h, NAME).operation.is_none() {
            return;
        }
        h.wait(1);
        look(h);
    }
    panic!("it never ends: {:?}", db(h, NAME).operation);
}

/// Waits until its upgrade is at `step`.
fn until_step(h: &mut Harness<Sim>, step: usize) {
    while db(h, NAME).operation.unwrap().step < step {
        h.wait(1);
    }
}

/// The volume that an upgrade to `to` made.
fn new_volume(h: &Harness<Sim>, to: &str) -> String {
    let made = format!("{OLD_VOLUME}_{to}_");
    let mut volumes = h.world.mock.volumes().into_iter();
    volumes.find(|volume| volume.starts_with(&made)).unwrap()
}

/// The version it is being upgraded to.
fn going_to(h: &Harness<Sim>) -> &'static str {
    let database = db(h, NAME);
    let to = database.work().unwrap().new_version();
    WAYS.iter().find(|way| Some(way.2) == to).unwrap().2
}

fn finished(h: &Harness<Sim>) -> Finished {
    db(h, NAME).finished.unwrap()
}

/// The version in the image that `container` runs.
fn version(h: &Harness<Sim>, container: &str) -> String {
    let image = spec(h, container).unwrap().image;
    image.as_str().rsplit(':').next().unwrap().to_owned()
}

/// Whether apps can reach the database by its name.
fn is_reachable(h: &Harness<Sim>) -> bool {
    let networks = spec(h, OWN).unwrap().networks;
    networks.get(OWN) == Some(&Some("db-shop.db.havn.internal".to_owned()))
}

/// Whether the only network of `container` is one that no app is ever on.
fn is_apart(h: &Harness<Sim>, container: &str) -> bool {
    spec(h, container).is_some_and(|spec| spec.networks.into_keys().eq([NEXT.to_owned()]))
}

fn volumes_of_databases(h: &Harness<Sim>) -> Vec<String> {
    let mut volumes = h.world.mock.volumes();
    volumes.retain(|volume| volume.starts_with("havn-db-"));
    volumes
}

fn before_upgrade(h: &Harness<Sim>) -> Backup {
    let backups = db(h, NAME).backups;
    let mut before = backups.into_iter();
    before
        .find(|backup| backup.kind == BackupKind::BeforeUpgrade)
        .unwrap()
}

/// The database runs `version` on `volume`, which holds `held`, its app is
/// back, and nothing is left of what an upgrade needs on its way.
fn stands(h: &Harness<Sim>, played: &Arc<Mutex<Postgres>>, on: (&str, &str, &str), case: &str) {
    let (runs, volume, held) = on;
    assert_eq!(db(h, NAME).version, runs, "{case}");
    assert_eq!(version(h, OWN), runs, "{case}");
    assert_eq!(data_of(h, OWN).0, volume, "{case}");
    assert_eq!(played.lock().unwrap().holds[volume], held, "{case}");
    if let Some(version) = played.lock().unwrap().built_for.get(volume) {
        assert_eq!(version, runs, "{case}");
    }
    assert!(is_reachable(h), "{case}");
    assert!(named(&h.world.mock, NEXT).is_none(), "{case}");
    assert!(
        !h.world.dir.join("backups/db-shop/upgrade").exists(),
        "{case}"
    );
    let data = h.world.data();
    assert!(!data.app("shop").unwrap().stopped, "{case}");
    assert_eq!(data.cluster.of_app("shop").count(), 1, "{case}");
}

// ---- that go well ----

#[test]
fn an_upgrade_leaves_everything_as_it_was_but_the_version() {
    for way in WAYS {
        let (kind, from, to, new_files) = way;
        let case = format!("{kind:?} {from} to {to}");
        let (mut h, played) = on(way, &format!("db-upgrade-{to}"));
        let before = db(&h, NAME);
        assert_eq!(check(&mut h, to), Vec::<String>::new(), "{case}");

        upgrade(&h, to).unwrap();
        let (mut paused, mut cut_off) = (false, false);
        until_idle(&mut h, |h| {
            paused |= h.world.data().app("shop").unwrap().stopped;
            cut_off |= is_apart(h, OWN);
        });
        let ended = finished(&h);
        assert!(ended.ok, "{case}: {}", ended.text);
        // Only where its data is worked through is it kept from the apps.
        let worked_through = new_files || kind == Kind::Postgres;
        let expected = (worked_through, worked_through);
        assert_eq!((paused, cut_off), expected, "{case}");
        h.wait(10);

        let volume = if new_files {
            new_volume(&h, to)
        } else {
            OLD_VOLUME.to_owned()
        };
        stands(&h, &played, (to, &volume, "since"), &case);
        let after = db(&h, NAME);
        assert_eq!(after.url("pw"), before.url("pw"), "{case}");
        assert_eq!(after.apps, before.apps, "{case}");
        let backup = before_upgrade(&h);
        assert_eq!(backup.version.as_deref(), Some(from), "{case}");
        let way_back = format!(
            "restore backup {}, taken just before, into a copy: that runs {from} again",
            backup.id
        );
        assert!(ended.text.contains(&way_back), "{case}: {}", ended.text);
        assert_eq!(ended.text.contains("are kept in the volume"), new_files);
        assert_eq!(
            volumes_of_databases(&h).len(),
            1 + usize::from(new_files),
            "{case}"
        );
        sound(&h);
    }
}

#[test]
fn the_data_of_every_postgres_is_on_the_volume_that_is_mounted() {
    let (mut h, _) = on(NEW_FILES, "db-upgrade-mount");
    let data = |h: &Harness<Sim>| spec(h, OWN).unwrap().env["PGDATA"].clone();
    let old = "/var/lib/postgresql/data".to_owned();
    assert_eq!(data_of(&h, OWN), (OLD_VOLUME.to_owned(), old.clone()));
    assert_eq!(data(&h), old);
    upgrade(&h, "18.7").unwrap();
    until_idle(&mut h, |_| {});
    let place = data_of(&h, OWN);
    assert_eq!(place.0, new_volume(&h, "18.7"));
    assert_eq!(place.1, "/var/lib/postgresql");
    assert_eq!(data(&h), "/var/lib/postgresql/18/docker");
    // Also when its container is made again later, and after a restart.
    let mut h = h.world.restart(true).harness(Route::Databases);
    let resize = Cmd::Resize {
        name: NAME.into(),
        memory_mib: 1024,
        disk_gib: 5,
    };
    run(&h, resize).unwrap();
    until_idle(&mut h, |_| {});
    assert_eq!(data_of(&h, OWN), place);
}

#[test]
fn everything_is_taken_over_by_a_server_nothing_else_can_write_to() {
    let (mut h, played) = on(NEW_FILES, "db-upgrade-over");
    upgrade(&h, "18.7").unwrap();
    until_idle(&mut h, |_| {});
    let loaded = commands_in(&played, NEXT);
    let loaded = loaded.iter().find(|line| line.contains("drop database"));
    let ends =
        "bash db_shop /havn-backups/upgrade/all.partial /havn-backups/upgrade/settings.partial";
    assert!(loaded.unwrap().ends_with(ends));
    // It was written out by a container that no app has ever reached.
    let played = played.lock().unwrap();
    let mut calls = played.calls.iter().filter(|call| call.container == OWN);
    let writes = |call: &&Call| call.command.join(" ").contains("pg_dumpall");
    let by = calls.find(writes).unwrap();
    assert!(by.command.join(" ").ends_with(ends));
    let others = played.calls.iter().filter(|call| call.id == by.id);
    assert!(others.into_iter().all(|call| call.command[0] != "pg_dump"));
}

/// Whether some of `played` built the indexes in `container` again.
fn rebuilt_in(played: &Arc<Mutex<Postgres>>, container: &ContainerId) -> bool {
    let played = played.lock().unwrap();
    let mut calls = played.calls.iter().filter(|call| call.id == *container);
    calls.any(|call| call.command.join(" ").contains("reindex index"))
}

#[test]
fn indexes_are_built_again_before_an_app_can_use_them() {
    let (mut h, played) = on(SAME_FILES, "db-upgrade-indexes");
    let before = db(&h, NAME).check_upgrade(&h.world.data(), "17.12");
    assert!(before.downtime_secs >= 60, "{}", before.downtime());
    upgrade(&h, "17.12").unwrap();
    let mut built = false;
    until_idle(&mut h, |h| {
        let Some(own) = named(&h.world.mock, OWN) else {
            return;
        };
        if rebuilt_in(&played, &own.id) && is_apart(h, OWN) {
            built = true;
            assert_eq!(version(h, OWN), "17.12");
        }
        // Once apps can reach the new version, that is over.
        let new = version(h, OWN) == "17.12" && !is_apart(h, OWN);
        assert!(!new || built);
        let shop = h.world.data();
        assert!(!is_apart(h, OWN) || shop.app("shop").unwrap().stopped);
    });
    assert!(built);
    assert!(finished(&h).ok);
}

#[test]
fn an_index_that_cannot_be_built_again_is_said_with_what_to_do() {
    let (mut h, played) = on(SAME_FILES, "db-upgrade-refit");
    upgrade(&h, "17.12").unwrap();
    played.lock().unwrap().refit_fails = true;
    until_idle(&mut h, |_| {});
    let ended = finished(&h);
    assert!(ended.ok, "{}", ended.text);
    for part in [
        "it may miss rows: db_shop: could not create unique index \"names\"; maps: canceling statement.",
        "docker exec havn-db-db-shop reindexdb -U db_shop -d \"db_shop\"",
        "'alter database \"db_shop\" refresh collation version'. Do the same for maps.",
    ] {
        assert!(ended.text.contains(part), "{}", ended.text);
    }
    h.wait(10);
    stands(&h, &played, ("17.12", OLD_VOLUME, "since"), "refit");
}

#[test]
fn settings_the_new_version_does_not_take_are_named() {
    let (mut h, played) = on(NEW_FILES, "db-upgrade-settings");
    played.lock().unwrap().refused = vec!["old_snapshot_threshold", "db_user_namespace"];
    upgrade(&h, "18.7").unwrap();
    until_idle(&mut h, |_| {});
    let ended = finished(&h);
    assert!(ended.ok, "{}", ended.text);
    let says = "It does not take what was set for old_snapshot_threshold and db_user_namespace, which was left out.";
    assert!(ended.text.contains(says), "{}", ended.text);
    // It was started once more with those it takes, before it took over.
    let played = played.lock().unwrap();
    let calls = played.calls.iter().filter(|call| call.container == NEXT);
    let servers: BTreeSet<&str> = calls.map(|call| call.id.as_str()).collect();
    assert_eq!(servers.len(), 2);
}

#[test]
fn what_was_written_out_goes_before_the_new_version_takes_over() {
    let (mut h, _) = on(NEW_FILES, "db-upgrade-room");
    upgrade(&h, "18.7").unwrap();
    let written = h.world.dir.join("backups/db-shop/upgrade");
    let mut seen = false;
    until_idle(&mut h, |h| {
        let step = db(h, NAME).operation.map(|operation| operation.step);
        seen |= step == Some(4) && written.exists();
        assert!(step != Some(6) || !written.exists());
    });
    assert!(seen);
}

// ---- the look before one ----

#[test]
fn a_look_starts_the_new_version_and_touches_nothing() {
    let (mut h, played) = on(NEW_FILES, "db-check");
    let (name, to) = (NAME.to_owned(), "18.7".to_owned());
    run(&h, Cmd::Precheck { name, to }).unwrap();
    assert_eq!(
        db(&h, NAME).work(),
        Some(&Work::CheckingUpgrade { to: "18.7".into() })
    );
    h.open(Route::Database(NAME.into())).wait(1);
    assert!(
        h.sees("being checked for an upgrade to 18.7"),
        "{}",
        h.text()
    );
    let own = named(&h.world.mock, OWN).unwrap().id;
    let mut tried = false;
    until_idle(&mut h, |h| {
        if named(&h.world.mock, NEXT).is_some() {
            assert_eq!(version(h, NEXT), "18.7");
            tried |= is_apart(h, NEXT);
            // It stays empty, so it gets less than the database has.
            let memory = spec(h, NEXT).unwrap().resources.memory;
            assert_eq!(memory, Some(ByteSize::mib(256)));
        }
    });
    assert!(tried);
    assert_eq!(named(&h.world.mock, OWN).unwrap().id, own);
    let after = db(&h, NAME);
    assert_eq!(after.finished, None);
    assert!(after.precheck.unwrap().problems.is_empty());
    stands(&h, &played, ("17.2", OLD_VOLUME, "since"), "a look");
    assert_eq!(volumes_of_databases(&h), [OLD_VOLUME]);
}

#[test]
fn a_look_says_what_stands_in_the_way() {
    let (mut h, played) = on(NEW_FILES, "db-check-says");
    assert_eq!(
        check(&mut h, "18.0"),
        [
            "18.0 is not a newer version of PostgreSQL that Havn offers. Newer than 17.2 are: 18.7, 17.12."
        ]
    );
    played.lock().unwrap().installed = vec!["timescaledb 2.14", "pgcrypto 1.3"];
    assert_eq!(
        check(&mut h, "18.7"),
        [
            "It cannot be upgraded to PostgreSQL 18.7: the image of PostgreSQL 18.7 does not have timescaledb, which db-shop uses."
        ]
    );
    // Also what another database inside it has: it goes along too.
    played.lock().unwrap().installed.clear();
    played.lock().unwrap().installed_within = vec!["pgcrypto\tmaps", "postgis\tmaps"];
    assert_eq!(
        check(&mut h, "18.7"),
        [
            "It cannot be upgraded to PostgreSQL 18.7: the image of PostgreSQL 18.7 does not have postgis (in its database maps), which db-shop uses."
        ]
    );
    // What the database has is read again each time.
    played.lock().unwrap().installed_within.clear();
    assert!(check(&mut h, "18.7").is_empty());
    played.lock().unwrap().mute = Some("18.7");
    let problems = check(&mut h, "18.7");
    assert!(
        problems[0].contains("it did not answer within 5 minutes"),
        "{problems:?}"
    );
    assert!(check(&mut h, "17.12").is_empty());
    assert_eq!(volumes_of_databases(&h), [OLD_VOLUME]);
    assert!(named(&h.world.mock, NEXT).is_none());
}

// ---- that do not begin ----

#[test]
fn an_upgrade_that_cannot_begin_is_refused() {
    let (h, _) = on(NEW_FILES, "db-upgrade-refused");
    let refusal = upgrade(&h, "16.16").unwrap_err();
    assert_eq!(
        (refusal.why, refusal.message.as_str()),
        (
            Why::Refused,
            "16.16 is not a newer version of PostgreSQL that Havn offers. Newer than 17.2 are: 18.7, 17.12. Nothing was changed."
        )
    );
    h.world
        .engine
        .execute(&admin(), deploy_of_shop(V1))
        .unwrap();
    for to in ["18.7", "17.12"] {
        let refusal = upgrade(&h, to).unwrap_err();
        assert_eq!(
            refusal.message,
            "A deploy of shop is running. Wait for it to finish before upgrading db-shop."
        );
    }
    // Where no app is stopped, a deploy does no harm.
    let mysql = (Kind::MySql, "8.4", "8.4.13", false);
    let (mut h, _) = on(mysql, "db-upgrade-not-refused");
    let engine = &h.world.engine;
    engine.execute(&admin(), deploy_of_shop(V1)).unwrap();
    upgrade(&h, "8.4.13").unwrap();
    until_idle(&mut h, |_| {});
    assert!(finished(&h).ok);
}

/// A server with 100 GiB of disk and 16 GiB of memory, of which so much is
/// taken.
struct Filled {
    disk: ByteSize,
    memory: ByteSize,
}

impl HostProbe for Filled {
    fn load(&self) -> Option<HostLoad> {
        Some(HostLoad {
            cores: vec![0.5; 8],
            memory_total: ByteSize::gib(16),
            memory_used: self.memory,
        })
    }

    fn survey(&self) -> Option<HostSurvey> {
        Some(HostSurvey {
            system: "Debian 13".to_owned(),
            kernel: "6.12".to_owned(),
            windows: false,
            processor: None,
            booted: None,
            disks: vec![HostDisk {
                mount: "/".to_owned(),
                what: "/dev/sda1, ext4".to_owned(),
                size: ByteSize::gib(100),
                used: self.disk,
            }],
            main_disk: Some(0),
            processes: Vec::new(),
            sensors: Vec::new(),
        })
    }
}

#[test]
fn nothing_is_started_on_a_server_without_room_for_it() {
    let (h, _) = on(NEW_FILES, "db-upgrade-no-room");
    let left = |of: ByteSize, free: ByteSize| ByteSize(of.bytes() - free.bytes());
    let (disk, memory) = (ByteSize::gib(100), ByteSize::gib(16));
    // The database holds 40 MiB, and has 1 GiB of memory.
    let filled = Filled {
        disk: left(disk, ByteSize::mib(100)),
        memory: left(memory, ByteSize::gib(2)),
    };
    let world = h.world;
    let world = world.restart_as(true, |config| config.host = Host::new(filled));
    let mut h = world.harness(Route::Databases);
    h.wait(90);
    let problems = check(&mut h, "18.7");
    assert!(
        problems[0].contains("100 MiB of disk free, and this upgrade needs 120 MiB: a backup,"),
        "{problems:?}"
    );
    assert!(
        problems[1].contains("of memory free, and this upgrade needs 1 GiB: 18.7 runs beside"),
        "{problems:?}"
    );
    let refusal = upgrade(&h, "18.7").unwrap_err();
    assert!(refusal.message.contains("of disk free"));
    assert!(named(&h.world.mock, NEXT).is_none());
}

#[test]
fn an_old_password_is_not_cut_short_by_an_upgrade() {
    let way = (Kind::MySql, "8.0", "9.7.4", true);
    let (mut h, _) = on(way, "db-upgrade-password");
    run(&h, Cmd::RotatePassword { name: NAME.into() }).unwrap();
    until_idle(&mut h, |_| {});
    h.wait(20);
    let refusal = upgrade(&h, "9.7.4").unwrap_err();
    assert_eq!(refusal.why, Why::Conflict);
    assert!(
        refusal.message.contains("still works for some minutes"),
        "{}",
        refusal.message
    );
    h.wait(600);
    upgrade(&h, "9.7.4").unwrap();
    until_idle(&mut h, |_| {});
    assert!(finished(&h).ok, "{}", finished(&h).text);
}

#[test]
fn an_app_waits_for_the_upgrade_of_the_database_it_uses() {
    let (mut h, _) = on(NEW_FILES, "db-upgrade-deploy");
    upgrade(&h, "18.7").unwrap();
    let v2 = deploy_of_shop("ghcr.io/acme/shop:2.0");
    h.world.engine.execute(&admin(), v2).unwrap();
    h.open(Route::app("shop")).wait(1);
    let waits = "uses db-shop, which is being upgraded to 18.7";
    assert!(h.sees(waits), "{}", h.text());
    until_idle(&mut h, |h| {
        if db(h, NAME).operation.is_some() {
            assert_eq!(h.world.data().deploys[0].state, DeployState::Queued);
        }
    });
    h.wait(20);
    let shop = h.world.data().app("shop").cloned().unwrap();
    let live = shop.live_release().unwrap();
    assert_eq!(live.image, "ghcr.io/acme/shop:2.0");
}

// ---- that go wrong ----

#[test]
fn an_upgrade_that_goes_wrong_leaves_the_old_version_as_it_was() {
    let missing: Break = |_, played| played.lock().unwrap().installed = vec!["timescaledb 2.14"];
    let mute_later: Break = |h, played| {
        // It answers when it is tried, and no more as the database itself.
        let to = going_to(h);
        for tried in [false, true] {
            while named(&h.world.mock, NEXT).is_some() == tried {
                h.wait(1);
            }
        }
        played.lock().unwrap().mute = Some(to);
    };
    let load: Break = |_, played| played.lock().unwrap().restore_fails = true;
    // Something of what was taken over is not there.
    let less: Break = |h, played| {
        until_step(h, 5);
        hold(played, &new_volume(h, going_to(h)), "sinc");
    };
    let less_in_place: Break = |h, played| {
        until_step(h, 6);
        hold(played, &new_volume(h, going_to(h)), "sinc");
    };
    let vague: Break = |_, played| played.lock().unwrap().vague = true;
    let no_backup: Break = |_, played| played.lock().unwrap().dump_fails = true;
    // The indexes are built again for the new version, and it goes no further.
    let mute_among_the_apps: Break = |h, played| {
        until_step(h, 4);
        assert_eq!(played.lock().unwrap().built_for[OLD_VOLUME], going_to(h));
        played.lock().unwrap().mute = Some(going_to(h));
    };
    let holds_on: Break = |h, _| {
        until_step(h, 1);
        let shop = h.world.mock.labelled("havn.container", "shop-web-r2-0");
        let shop = shop.into_iter().next().unwrap();
        h.world.mock.refuse_removal(&shop, true);
        h.wait(130);
        h.world.mock.refuse_removal(&shop, false);
    };
    let gone: Break = |h, _| {
        until_step(h, 5);
        let next = named(&h.world.mock, NEXT).unwrap().id;
        h.world.mock.crash(&next, 137).unwrap();
    };
    let mysql = (Kind::MySql, "8.0", "9.7.4", true);
    let redis = (Kind::Redis, "7.4", "8.12.2", true);
    for (nth, (way, breaks, why, touched)) in [
        (SAME_FILES, missing, "does not have timescaledb", false),
        (NEW_FILES, missing, "does not have timescaledb", false),
        (
            SAME_FILES,
            mute_later,
            "did not answer within 5 minutes",
            true,
        ),
        (
            NEW_FILES,
            mute_later,
            "did not answer within 5 minutes",
            true,
        ),
        (NEW_FILES, load, "type \"mood\" does not exist", true),
        (mysql, load, "Duplicate entry", true),
        (redis, load, "the snapshot is damaged", true),
        (
            NEW_FILES,
            less,
            "the new version holds 4 tables after it took over 5",
            true,
        ),
        (
            NEW_FILES,
            less_in_place,
            "the new version holds 4 tables after it took over 5",
            true,
        ),
        (
            SAME_FILES,
            mute_among_the_apps,
            "did not answer within 5 minutes",
            true,
        ),
        (
            NEW_FILES,
            no_backup,
            "the backup before it failed: out of memory",
            false,
        ),
        (
            NEW_FILES,
            holds_on,
            "shop did not stop within 2 minutes",
            false,
        ),
        (
            SAME_FILES,
            holds_on,
            "shop did not stop within 2 minutes",
            false,
        ),
        (NEW_FILES, vague, "it did not say how much it holds", true),
        (NEW_FILES, gone, "is not running", true),
    ]
    .into_iter()
    .enumerate()
    {
        let (kind, from, to, _) = way;
        let case = format!("{nth}: {kind:?} {from} to {to}, {why}");
        let (mut h, played) = on(way, &format!("db-upgrade-wrong-{nth}"));
        upgrade(&h, to).unwrap();
        breaks(&mut h, &played);
        until_idle(&mut h, |_| {});
        played.lock().unwrap().mute = None;
        h.wait(20);
        let ended = finished(&h);
        assert!(!ended.ok, "{case}: {}", ended.text);
        assert!(ended.text.contains(why), "{case}: {}", ended.text);
        let begins = if touched {
            format!("The upgrade to {to} broke off: ")
        } else {
            format!("The upgrade to {to} did not begin: ")
        };
        assert!(ended.text.starts_with(&begins), "{case}: {}", ended.text);
        stands(&h, &played, (from, OLD_VOLUME, "since"), &case);
        assert_eq!(volumes_of_databases(&h), [OLD_VOLUME], "{case}");
        // Nothing is in the way of trying again.
        upgrade(&h, to).unwrap();
        played.lock().unwrap().installed.clear();
        played.lock().unwrap().vague = false;
        played.lock().unwrap().dump_fails = false;
        until_idle(&mut h, |_| {});
        assert!(finished(&h).ok, "{case}: {}", finished(&h).text);
        sound(&h);
    }
}

fn trouble(h: &Harness<Sim>) -> Option<String> {
    db(h, NAME).trouble().map(str::to_owned)
}

/// Whether the app runs, or is to.
fn is_paused(h: &Harness<Sim>) -> bool {
    h.world.data().app("shop").unwrap().stopped
}

#[test]
fn an_old_version_that_does_not_start_again_is_said_with_the_way_out() {
    let (mut h, played) = on(SAME_FILES, "db-upgrade-stuck");
    upgrade(&h, "17.12").unwrap();
    until_step(&mut h, 3);
    // Neither of them answers from now on.
    while trouble(&h).is_none() {
        let now = named(&h.world.mock, OWN).map(|own| own.image);
        let old = now.is_some_and(|image| image.as_str().ends_with(":17.2"));
        played.lock().unwrap().mute = Some(if old { "17.2" } else { "17.12" });
        h.wait(1);
    }
    let said = trouble(&h).unwrap();
    let backup = before_upgrade(&h).id;
    for part in [
        "The upgrade to 17.12 broke off: it did not answer within 5 minutes",
        "db-shop could not be started on 17.2 again: it did not answer",
        &format!("restore backup {backup}, taken just before, into a copy"),
    ] {
        assert!(said.contains(part), "{said}");
    }
    h.open(Route::Database(NAME.into())).wait(1);
    assert!(h.sees("could not be started on 17.2 again"), "{}", h.text());
    sound(&h);

    // The way out is open, and nothing else is.
    let restore = |over_live| Cmd::Restore {
        name: NAME.into(),
        to: before_upgrade(&h).at,
        backup: None,
        over_live,
    };
    assert_eq!(run(&h, restore(true)).unwrap_err().why, Why::Conflict);
    run(&h, restore(false)).unwrap();
    // One that only needs more time is not made again each time.
    let slow = named(&h.world.mock, OWN).unwrap().id;
    h.wait(400);
    assert_eq!(named(&h.world.mock, OWN).unwrap().id, slow);
    assert!(is_paused(&h));

    // It is tried until it works, also after a restart of Havn.
    h.world.engine.save().unwrap();
    let mut h = h.world.restart(true).harness(Route::Databases);
    h.wait(5);
    assert!(trouble(&h).is_some());
    played.lock().unwrap().mute = None;
    until_idle(&mut h, |_| {});
    h.wait(20);
    assert!(finished(&h).text.contains("db-shop runs 17.2 again"));
    let backups = db(&h, NAME).backups;
    assert!(backups.iter().all(|backup| backup.version.is_none()));
    assert_eq!(played.lock().unwrap().built_for[OLD_VOLUME], "17.2");
    stands(&h, &played, ("17.2", OLD_VOLUME, "since"), "stuck");
}

#[test]
fn a_new_version_that_cannot_be_removed_gets_no_app_and_goes_in_the_end() {
    // It is the new version's container that the engine does not let go of,
    // or that of the old one, kept apart.
    for (step, stays) in [(6, "18.7"), (3, "17.2")] {
        let case = format!("db-upgrade-stays-{stays}");
        let (mut h, played) = on(NEW_FILES, &case);
        upgrade(&h, "18.7").unwrap();
        until_step(&mut h, step);
        while version(&h, OWN) != stays || (step == 3) != is_apart(&h, OWN) {
            h.wait(1);
        }
        let own = named(&h.world.mock, OWN).unwrap().id;
        h.world.mock.refuse_removal(&own, true);
        played.lock().unwrap().mute = Some("18.7");
        while trouble(&h).is_none() {
            h.wait(1);
        }
        assert!(trouble(&h).unwrap().contains("cannot be removed"), "{case}");
        // What an app wrote to that one would be lost.
        h.wait(120);
        assert!(is_paused(&h), "{case}");
        assert_eq!(h.world.data().cluster.of_app("shop").count(), 0, "{case}");

        h.world.mock.refuse_removal(&own, false);
        played.lock().unwrap().mute = None;
        until_idle(&mut h, |_| {});
        h.wait(20);
        stands(&h, &played, ("17.2", OLD_VOLUME, "since"), &case);
        assert_eq!(volumes_of_databases(&h), [OLD_VOLUME], "{case}");
    }
}

#[test]
fn a_database_that_is_stuck_can_be_deleted_with_all_that_was_made_for_it() {
    let (mut h, played) = on(NEW_FILES, "db-upgrade-stuck-deleted");
    upgrade(&h, "18.7").unwrap();
    until_step(&mut h, 6);
    let old = "17.2";
    played.lock().unwrap().mute = Some("18.7");
    while version(&h, OWN) != old || is_apart(&h, OWN) {
        h.wait(1);
    }
    played.lock().unwrap().mute = Some(old);
    while trouble(&h).is_none() {
        h.wait(1);
    }
    let delete = Cmd::Delete {
        name: NAME.into(),
        apps_may_break: true,
    };
    run(&h, delete).unwrap();
    h.wait(20);
    assert!(volumes_of_databases(&h).is_empty());
    assert!(named(&h.world.mock, OWN).is_none());
    assert!(!is_paused(&h));
}

/// Upgrades while the state cannot be saved from `step` on. The note begins
/// with `says`.
fn unsaved_from(step: usize, says: &str, test: &str) {
    let (mut h, played) = on(NEW_FILES, test);
    upgrade(&h, "18.7").unwrap();
    until_step(&mut h, step);
    keep_from_saving(&h, true);
    let new = (step > 0).then(|| new_volume(&h, "18.7"));
    let mut waited = 0;
    until_idle(&mut h, |_| waited += 1);
    assert!(waited < 120, "{waited} seconds with the apps stopped");
    let ended = finished(&h);
    let why = format!("The upgrade to 18.7 {says}: Havn could not write down how far it is");
    assert!(ended.text.starts_with(&why), "{}", ended.text);
    h.wait(20);
    stands(&h, &played, ("17.2", OLD_VOLUME, "since"), test);
    // The new files stay until it is written down that nobody needs them.
    let volumes = h.world.mock.volumes();
    assert!(new.is_none_or(|new| volumes.contains(&new)));
    keep_from_saving(&h, false);
    h.wait(5);
    assert_eq!(volumes_of_databases(&h), [OLD_VOLUME]);
    upgrade(&h, "18.7").unwrap();
    until_idle(&mut h, |_| {});
    assert!(finished(&h).ok, "{}", finished(&h).text);
}

#[test]
fn an_upgrade_does_not_wait_for_ever_until_it_is_saved() {
    unsaved_from(0, "did not begin", "db-upgrade-unsaved-0");
    unsaved_from(3, "broke off", "db-upgrade-unsaved-3");
    unsaved_from(6, "broke off", "db-upgrade-unsaved-6");
}

/// What Havn has on disk now.
fn on_disk(h: &Harness<Sim>) -> serde_json::Value {
    h.world.engine.save().unwrap();
    let file = std::fs::read(h.world.dir.join("state.json")).unwrap();
    let mut state: serde_json::Value = serde_json::from_slice(&file).unwrap();
    state["world"].take()
}

/// Asks for another memory limit, which makes the container again.
fn resize(h: &mut Harness<Sim>, memory_mib: u64) {
    let resize = Cmd::Resize {
        name: NAME.into(),
        memory_mib,
        disk_gib: 5,
    };
    run(h, resize).unwrap();
    until_idle(h, |_| {});
}

#[test]
fn a_record_from_before_an_upgrade_follows_what_runs() {
    for (nth, way) in [NEW_FILES, SAME_FILES].into_iter().enumerate() {
        let (_, from, to, new_files) = way;
        let (mut h, played) = on(way, &format!("db-upgrade-record-{nth}"));
        let before = on_disk(&h);
        upgrade(&h, to).unwrap();
        until_idle(&mut h, |_| {});
        h.wait(20);
        let volume = data_of(&h, OWN).0;
        hold(&played, &volume, "after");
        let own = named(&h.world.mock, OWN).unwrap().id;

        // Havn's own data is lost, and comes back from before.
        let world = h.world.restart_with(|world| *world = before);
        let mut h = world.harness(Route::Databases);
        h.wait(5);
        assert_eq!(named(&h.world.mock, OWN).unwrap().id, own);
        let said = finished(&h).text;
        let says = format!(
            "db-shop runs PostgreSQL {to}, and what Havn had written down was older: {from}."
        );
        assert!(said.starts_with(&says), "{said}");
        assert_eq!(said.contains("Remove it on the page of"), new_files);
        // Its container is made again where the data is.
        resize(&mut h, 512);
        assert!(finished(&h).ok, "{}", finished(&h).text);
        h.wait(10);
        stands(&h, &played, (to, &volume, "after"), to);
        assert_ne!(named(&h.world.mock, OWN).unwrap().id, own);
        // The files from before are for a person to remove.
        assert!(volumes_of_databases(&h).contains(&OLD_VOLUME.to_owned()));
    }
}

#[test]
fn a_record_from_the_middle_of_an_upgrade_follows_what_runs() {
    for step in 0..=5 {
        let (mut h, played) = on(NEW_FILES, &format!("db-upgrade-middle-{step}"));
        upgrade(&h, "18.7").unwrap();
        until_step(&mut h, step);
        let middle = on_disk(&h);
        until_idle(&mut h, |_| {});
        h.wait(20);
        let volume = data_of(&h, OWN).0;
        hold(&played, &volume, "after");
        let world = h.world.restart_with(|world| *world = middle);
        let mut h = world.harness(Route::Databases);
        until_idle(&mut h, |_| {});
        h.wait(20);
        let case = format!("{step}: {}", finished(&h).text);
        stands(&h, &played, ("18.7", &volume, "after"), &case);
    }
}

#[test]
fn an_upgrade_never_takes_or_removes_a_volume_that_is_there_already() {
    let (mut h, played) = on(NEW_FILES, "db-upgrade-volume");
    let before = on_disk(&h);
    upgrade(&h, "18.7").unwrap();
    until_idle(&mut h, |_| {});
    let live = data_of(&h, OWN).0;
    hold(&played, &live, "after");
    // Nothing that runs says any more where the data is.
    remove(&h, OWN);
    let world = h.world.restart_with(|world| *world = before);
    let mut h = world.harness(Route::Databases);
    h.wait(20);
    upgrade(&h, "18.7").unwrap();
    until_idle(&mut h, |_| {});
    assert!(finished(&h).ok, "{}", finished(&h).text);
    assert_ne!(data_of(&h, OWN).0, live);
    assert!(volumes_of_databases(&h).contains(&live));
    assert_eq!(played.lock().unwrap().holds[&live], "after");
}

#[test]
fn a_container_of_another_kind_is_left_alone() {
    let (h, _) = on(NEW_FILES, "db-upgrade-kind");
    let own = named(&h.world.mock, OWN).unwrap().id;
    let world = h.world.restart_with(|world| {
        world["data"]["databases"]["list"][0]["kind"] = "MySql".into();
    });
    let mut h = world.harness(Route::Databases);
    h.wait(30);
    let said = finished(&h).text;
    assert!(
        said.contains(
            "It runs postgres:17.2 on the volume havn-db-db-shop, and Havn has MySQL 17.2"
        ),
        "{said}"
    );
    assert_eq!(named(&h.world.mock, OWN).unwrap().id, own);
}

#[test]
fn an_app_with_two_databases_waits_for_both_upgrades() {
    for first in ["db-shop", "cache"] {
        let (mut h, _) = installation(&format!("db-upgrade-two-{first}"));
        deploy_shop(&mut h);
        for (name, kind, version) in [
            ("db-shop", Kind::Postgres, "17.12"),
            ("cache", Kind::Redis, "7.4.12"),
        ] {
            let create = Cmd::Create {
                name: name.into(),
                kind,
                version: version.into(),
                node: "local".into(),
                memory_mib: 512,
                disk_gib: 5,
                nightly: false,
                link: String::new(),
            };
            run(&h, create).unwrap();
            h.wait(10);
            let app = "shop".to_owned();
            let name = name.to_owned();
            run(&h, Cmd::Link { name, app }).unwrap();
            h.wait(20);
        }
        let mut both = [("db-shop", "18.7"), ("cache", "8.12.2")];
        both.sort_by_key(|(name, _)| *name != first);
        for (name, to) in both {
            let (name, to) = (name.to_owned(), to.to_owned());
            run(&h, Cmd::Upgrade { name, to }).unwrap();
            h.wait(4);
        }
        let busy = |h: &Harness<Sim>| {
            let list = h.world.data().databases.list;
            list.iter().filter(|one| one.operation.is_some()).count()
        };
        let mut stopped = false;
        while busy(&h) > 0 {
            assert!(!stopped || is_paused(&h), "{first}: {}", busy(&h));
            stopped |= is_paused(&h);
            h.wait(1);
        }
        assert!(stopped);
        h.wait(20);
        assert!(db(&h, "db-shop").finished.unwrap().ok);
        assert!(db(&h, "cache").finished.unwrap().ok);
        assert!(!is_paused(&h));
        assert_eq!(h.world.data().cluster.of_app("shop").count(), 1);
        sound(&h);
    }
}

/// Something that makes the running upgrade go wrong. It waits for the moment
/// to do that.
type Break = fn(&mut Harness<Sim>, &Arc<Mutex<Postgres>>);

/// Upgrades and stops Havn after `second` seconds of that, as
/// `stopped_while_restoring` does; with `breaks`, so long after that has made
/// it go wrong. In the end the database runs one version or the other, says
/// which, and holds everything, also what was written once the upgrade was
/// over. Returns whether it was over before Havn stopped.
fn stopped_while_upgrading(
    way: Way,
    breaks: Option<Break>,
    saved: bool,
    phase: u64,
    second: u64,
) -> bool {
    let (kind, from, to, new_files) = way;
    let nth = u32::from(breaks.is_some());
    let case = format!("{kind:?}-{to}-{nth}-{saved}-{phase}-{second}");
    let (mut h, played) = on(way, &format!("db-upgrade-stopped-{case}"));
    h.wait(phase);
    upgrade(&h, to).unwrap();
    if let Some(breaks) = breaks {
        breaks(&mut h, &played);
    }
    h.wait(second);
    let over = db(&h, NAME).operation.is_none();
    if over {
        hold(&played, &data_of(&h, OWN).0, "after");
        assert_eq!(finished(&h).ok, breaks.is_none(), "{case}");
    }
    if saved {
        h.world.engine.save().unwrap();
    }
    let mut h = h.world.restart(true).harness(Route::Databases);
    until_idle(&mut h, |_| {});
    h.wait(20);

    let ended = finished(&h);
    let held = if over { "after" } else { "since" };
    let expected = if ended.ok {
        let volume = if new_files {
            new_volume(&h, to)
        } else {
            OLD_VOLUME.to_owned()
        };
        (to, volume, held)
    } else {
        assert!(!over || breaks.is_some(), "{case}: {}", ended.text);
        let says = ended.text.contains("nothing was changed") || ended.text.contains("Nothing was");
        assert!(says, "{case}: {}", ended.text);
        (from, OLD_VOLUME.to_owned(), held)
    };
    let (runs, volume, held) = &expected;
    stands(&h, &played, (runs, volume, held), &case);
    let kept = 1 + usize::from(ended.ok && new_files);
    assert_eq!(volumes_of_databases(&h).len(), kept, "{case}");
    for backup in db(&h, NAME).backups {
        assert_ne!(backup.state, BackupState::Running, "{case}: {}", backup.id);
    }
    over
}

fn stopped_at_every_second_of_an_upgrade(way: Way, breaks: Option<Break>, phases: u64) {
    let stops = |saved, phase| {
        let mut seconds = 0..90;
        assert!(seconds.any(|second| stopped_while_upgrading(way, breaks, saved, phase, second)));
    };
    stops(true, 0);
    (0..phases).for_each(|phase| stops(false, phase));
}

#[test]
fn a_restart_at_any_moment_of_an_upgrade_into_new_files_loses_nothing() {
    stopped_at_every_second_of_an_upgrade(NEW_FILES, None, 5);
}

#[test]
fn a_restart_at_any_moment_of_an_upgrade_on_the_same_files_loses_nothing() {
    stopped_at_every_second_of_an_upgrade(SAME_FILES, None, 5);
}

#[test]
fn a_restart_at_any_moment_of_an_upgrade_of_redis_loses_nothing() {
    stopped_at_every_second_of_an_upgrade((Kind::Redis, "7.4", "8.12.2", true), None, 1);
}

#[test]
fn a_restart_at_any_moment_of_the_way_back_loses_nothing() {
    // The load breaks off.
    let in_step_4: Break = |h, played| {
        played.lock().unwrap().restore_fails = true;
        until_step(h, 4);
    };
    // It holds less in the place of the old one.
    let in_step_6: Break = |h, played| {
        until_step(h, 6);
        hold(played, &new_volume(h, going_to(h)), "sinc");
    };
    // It goes away among the apps, once its indexes are built for it.
    let on_the_same_files: Break = |h, played| {
        until_step(h, 4);
        hold(played, OLD_VOLUME, "since");
        played.lock().unwrap().mute = Some(going_to(h));
        h.wait(300);
    };
    stopped_at_every_second_of_an_upgrade(NEW_FILES, Some(in_step_4), 2);
    stopped_at_every_second_of_an_upgrade(NEW_FILES, Some(in_step_6), 2);
    stopped_at_every_second_of_an_upgrade(SAME_FILES, Some(on_the_same_files), 2);
}

#[test]
fn a_restart_during_a_look_only_ends_it_later() {
    for saved in [true, false] {
        for second in 0..8 {
            let case = format!("db-check-stopped-{saved}-{second}");
            let (mut h, played) = on(NEW_FILES, &case);
            let (name, to) = (NAME.to_owned(), "18.7".to_owned());
            run(&h, Cmd::Precheck { name, to }).unwrap();
            h.wait(second);
            if saved {
                h.world.engine.save().unwrap();
            }
            let mut h = h.world.restart(true).harness(Route::Databases);
            until_idle(&mut h, |_| {});
            h.wait(20);
            let found = db(&h, NAME).precheck.unwrap().problems;
            assert!(found.is_empty(), "{case}: {found:?}");
            stands(&h, &played, ("17.2", OLD_VOLUME, "since"), &case);
            assert_eq!(volumes_of_databases(&h), [OLD_VOLUME], "{case}");
        }
    }
}

// ---- after one ----

#[test]
fn going_back_is_a_copy_of_the_backup_on_the_version_it_was_taken_on() {
    let (mut h, played) = on(NEW_FILES, "db-upgrade-back");
    upgrade(&h, "18.7").unwrap();
    until_idle(&mut h, |_| {});
    h.wait(20);
    hold(&played, &new_volume(&h, "18.7"), "after");

    // Its test runs on that version too.
    run(&h, Cmd::TestRestore { name: NAME.into() }).unwrap();
    let mut tested_on = None;
    until_idle(&mut h, |h| {
        if named(&h.world.mock, "havn-db-db-shop-test").is_some() {
            tested_on = Some(version(h, "havn-db-db-shop-test"));
        }
    });
    assert_eq!(tested_on.as_deref(), Some("17.2"));

    let restore = Cmd::Restore {
        name: NAME.into(),
        to: before_upgrade(&h).at,
        backup: None,
        over_live: false,
    };
    run(&h, restore).unwrap();
    h.wait(15);
    let copy = db(&h, "db-shop-restored");
    assert!(copy.finished.unwrap().ok);
    assert_eq!(copy.version, "17.2");
    assert_eq!(version(&h, "havn-db-db-shop-restored"), "17.2");
    let volume = data_of(&h, "havn-db-db-shop-restored").0;
    let held = played.lock().unwrap().holds[&volume].clone();
    assert_eq!(held, "since");
}

#[test]
fn the_old_files_go_after_a_nightly_backup_or_a_week() {
    for nightly in [true, false] {
        let (mut h, _) = on(NEW_FILES, &format!("db-old-files-{nightly}"));
        let name = NAME.to_owned();
        run(&h, Cmd::SetNightly { name, on: nightly }).unwrap();
        upgrade(&h, "18.7").unwrap();
        until_idle(&mut h, |_| {});
        let text = finished(&h).text;
        let until = "until the next nightly backup has worked, or until";
        assert_eq!(text.contains(until), nightly, "{text}");
        assert!(text.contains("are kept in the volume havn-db-db-shop"));
        let is_kept = |h: &Harness<Sim>| volumes_of_databases(h).contains(&OLD_VOLUME.to_owned());

        // They are nobody's to clean up meanwhile.
        h.wait(120);
        let nodes = h.world.data().nodes;
        let unused = nodes.details.iter().flat_map(|node| &node.volumes);
        let unused: Vec<&String> = unused.map(|volume| &volume.name).collect();
        assert!(!unused.iter().any(|name| name.starts_with("havn-db-")));

        // The backup of the night that went by is taken now.
        h.world.jump(86_400);
        h.wait(10);
        assert_eq!(is_kept(&h), !nightly);
        h.world.jump(6 * 86_400);
        h.wait(2);
        assert!(!is_kept(&h));
        // Those it runs on stay.
        assert_eq!(volumes_of_databases(&h), [new_volume(&h, "18.7")]);
    }
}

#[test]
fn a_deleted_database_takes_its_old_files_with_it() {
    let (mut h, _) = on(NEW_FILES, "db-old-files-deleted");
    upgrade(&h, "18.7").unwrap();
    until_idle(&mut h, |_| {});
    assert_eq!(volumes_of_databases(&h).len(), 2);
    let delete = Cmd::Delete {
        name: NAME.into(),
        apps_may_break: true,
    };
    run(&h, delete).unwrap();
    h.wait(3);
    assert!(volumes_of_databases(&h).is_empty());
}
