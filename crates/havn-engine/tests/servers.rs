//! Several servers, each a mock runtime of its own: where containers go, what
//! a server that is silent, hangs or comes back means for them, and who may
//! join. Time is made up and passes as it does in `havn server`: what is asked
//! of a server is done beside the ticks.

#![allow(clippy::unwrap_used)]

mod support;

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use havn_engine::observe::CONTAINER_LABEL;
use havn_engine::{Actor, Admission, Config, Engine, Joining, Through};
use havn_runtime_api::{ContainerRuntime as _, ContainerSpec, ImageRef, LogSource};
use havn_runtime_mock::{ExecReply, MockRuntime};
use havn_ui_contract::clock::Zone;
use havn_ui_contract::data::admin::{self, Scope, TokenKind};
use havn_ui_contract::data::cluster::{ContainerState, NodeState};
use havn_ui_contract::data::databases::{self, Kind};
use havn_ui_contract::data::nodes::Cmd;
use havn_ui_contract::data::work::{self, JobSpec, Overlap, RunState};
use havn_ui_contract::data::{Why, apps, audit, config, deploys};
use havn_ui_core::Route;
use havn_ui_core::route::{AdminTab, AttentionTab};
use havn_ui_demo::{Harness, World};
use tokio::time::Instant;

use support::admin;
use support::servers::{Havn, VERSION, access, joining, there};

const DAY: i64 = 24 * 3_600;
/// No Havn has such a version, and one that cannot be read counts as too old.
const TOO_OLD: &str = "0.0";

#[tokio::test(start_paused = true)]
async fn containers_run_on_the_server_they_were_placed_on() {
    let havn = Havn::start("servers-placed").await;
    let (fra, _) = havn.join("fra-2").await;
    havn.shop(4).await;

    let (here, away) = (havn.containers("local"), havn.containers("fra-2"));
    assert_eq!((here.len(), away.len()), (2, 2), "spread over the servers");
    assert_eq!(there(&havn.own, &here).len(), here.len());
    assert_eq!(there(&fra, &away).len(), away.len());
    assert!(there(&havn.own, &away).is_empty(), "none is on both");
    assert!(there(&fra, &here).is_empty());
    assert_eq!(havn.states("fra-2"), [ContainerState::Running]);

    // A closed server gets nothing new, and what runs there goes on.
    havn.run(Cmd::Close {
        node: "fra-2".into(),
    });
    havn.scale(6).await;
    assert_eq!(havn.containers("fra-2").len(), away.len());
    assert_eq!(havn.containers("local").len(), 6 - away.len());

    havn.run(apps::Cmd::Delete { app: "shop".into() });
    havn.pass(5).await;
    assert!(there(&fra, &away).is_empty(), "it is removed there too");
    assert!(there(&havn.own, &here).is_empty());
}

#[tokio::test(start_paused = true)]
async fn visitors_reach_a_container_over_the_way_to_its_server() {
    let havn = Havn::start("servers-way").await;
    havn.shop(1).await;
    let (fra, number) = havn.join("fra-2").await;
    havn.run(Cmd::Close {
        node: "local".into(),
    });
    havn.scale(2).await;
    for (mock, server, port) in [(&havn.own, "local", 40_000), (&fra, "fra-2", 50_000)] {
        let ids = there(mock, &havn.containers(server));
        assert_eq!(ids.len(), 1, "{server}");
        let endpoint = SocketAddr::from(([127, 0, 0, 1], port));
        mock.publish(ids.values().next().unwrap(), endpoint)
            .unwrap();
    }
    havn.pass(2).await;
    let ports = |havn: &Havn| -> BTreeSet<u16> {
        let upstreams = havn.upstreams();
        upstreams.iter().map(SocketAddr::port).collect()
    };
    let both = BTreeSet::from([40_000, 50_001]);
    assert_eq!(ports(&havn), both);

    // Container engines that hang say nothing about what they run, and that
    // goes on.
    for mock in [&havn.own, &fra] {
        mock.hang(true);
    }
    havn.pass(30).await;
    for server in ["local", "fra-2"] {
        assert!(!havn.is_reporting(server));
        assert_eq!(havn.states(server), [ContainerState::Unknown]);
    }
    assert_eq!(ports(&havn), both, "visitors notice nothing");

    havn.disconnect("fra-2", number, "its agent closed the connection");
    havn.pass(1).await;
    let here = BTreeSet::from([40_000]);
    assert_eq!(ports(&havn), here, "nobody is sent there");
    havn.connect("fra-2", &fra);
    havn.pass(12).await;
    assert_eq!(ports(&havn), both, "the way is back, if not the engine");
}

#[tokio::test(start_paused = true)]
async fn there_is_a_way_only_to_what_havn_runs_for_visitors() {
    let havn = Havn::start("servers-ways").await;
    let peer = havn.admit("fra-2");
    let fra = MockRuntime::default();
    let (access, way) = access(&fra);
    havn.engine.server_connected(&peer, access).unwrap();
    havn.pass(2).await;
    havn.run(Cmd::Close {
        node: "local".into(),
    });
    havn.run(apps::Cmd::Create {
        name: "shop".into(),
    });
    havn.run(config::Cmd::AddProcess {
        app: "shop".into(),
        process: "worker".into(),
        command: "bin/worker".into(),
    });
    havn.deploy("ghcr.io/acme/shop:1.0");
    havn.pass(10).await;
    // Something with a name that Havn could have given.
    let image = ImageRef::parse("ghcr.io/acme/other:1").unwrap();
    fra.pull(&image, None).await.unwrap();
    let mut stray = ContainerSpec::new("havn-stray", image);
    for (key, value) in [(CONTAINER_LABEL, "stray-web-r1-0"), ("havn.app", "stray")] {
        stray.labels.insert(key.to_owned(), value.to_owned());
    }
    let stray = fra.create(&stray).await.unwrap();
    fra.start(&stray).await.unwrap();

    let mut port = 50_000;
    let mut web = Vec::new();
    for container in havn.containers("fra-2") {
        let ids = there(&fra, std::slice::from_ref(&container));
        let id = ids.values().next().unwrap();
        fra.publish(id, SocketAddr::from(([127, 0, 0, 1], port)))
            .unwrap();
        if container.process == "web" {
            web.push(port);
        }
        port += 10;
    }
    assert!(port > 50_010 && !web.is_empty());
    fra.publish(&stray, SocketAddr::from(([127, 0, 0, 1], port)))
        .unwrap();
    havn.pass(3).await;
    let asked: Vec<u16> = way.asked.lock().unwrap().iter().copied().collect();
    assert_eq!(asked, web);
}

#[tokio::test(start_paused = true)]
async fn a_start_that_a_lost_connection_cut_off_is_no_failure() {
    let havn = Havn::start("servers-cut-off").await;
    let (fra, _) = havn.join("fra-2").await;
    havn.run(Cmd::Close {
        node: "local".into(),
    });
    havn.shop(1).await;
    havn.run(config::Cmd::SetReleaseCommand {
        app: "shop".into(),
        command: "bin/migrate".into(),
    });
    havn.deploy("ghcr.io/acme/shop:2.0");
    // For a while nothing gets through, and each time the agent is back
    // before Havn looks again.
    for _ in 0..20 {
        havn.pass(1).await;
        fra.go_silent(true);
        tokio::time::sleep(Duration::from_millis(100)).await;
        fra.go_silent(false);
        havn.connect("fra-2", &fra);
    }
    let live = |havn: &Havn| havn.data().app("shop").unwrap().live;
    assert_eq!(live(&havn), Some(1), "{:#?}", havn.deploy_log());
    havn.pass(60).await;
    assert_eq!(live(&havn), Some(2), "{:#?}", havn.deploy_log());
}

#[tokio::test(start_paused = true)]
async fn logs_that_do_not_open_say_nothing_about_their_server() {
    let havn = Havn::start("servers-sealed-logs").await;
    let (fra, _) = havn.join("fra-2").await;
    havn.run(Cmd::Close {
        node: "local".into(),
    });
    let apps = ["a", "b", "c", "d"].map(str::to_owned);
    for app in apps.clone() {
        havn.run(apps::Cmd::Create { name: app.clone() });
        havn.run(deploys::Cmd::Start {
            app,
            source: "image ghcr.io/acme/shop:1.0".into(),
            anyway: false,
        });
    }
    havn.pass(10).await;
    for app in apps {
        havn.run(apps::Cmd::Scale {
            app,
            process: "web".into(),
            replicas: 5,
        });
    }
    havn.pass(5).await;
    let ids = there(&fra, &havn.containers("fra-2"));
    assert_eq!(ids.len(), 20);
    let free = ids.keys().next_back().unwrap();
    for (container, id) in &ids {
        fra.seal_log(id, container != free);
        fra.write_log(id, LogSource::Stdout, &format!("from {container}"))
            .unwrap();
    }

    // The connection is new, so every log is opened again.
    havn.connect("fra-2", &fra);
    let said = |havn: &Havn, container: &str| {
        let line = format!("from {container}");
        havn.data().work.logs.iter().any(|log| log.text == line)
    };
    let mut spent = Duration::ZERO;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        havn.clock.advance(1);
        let began = Instant::now();
        havn.engine.tick().await;
        spent += began.elapsed();
        assert_eq!(havn.state("fra-2"), NodeState::Ready);
    }
    assert!(said(&havn, free), "those before it had their turn");
    assert!(spent <= Duration::from_secs(10), "{spent:?} of a minute");
    for (container, id) in &ids {
        assert_eq!(said(&havn, container), container == free);
        fra.seal_log(id, false);
    }
    havn.pass(30).await;
    assert!(ids.keys().all(|container| said(&havn, container)));
}

#[tokio::test(start_paused = true)]
async fn a_server_that_goes_silent_and_comes_back_has_kept_its_containers() {
    let havn = Havn::start("servers-silent").await;
    let (fra, number) = havn.join("fra-2").await;
    havn.shop(4).await;
    let before = havn.containers("fra-2");
    let ran = there(&fra, &before);

    havn.disconnect("fra-2", number, "nothing was heard from it for 20 seconds");
    havn.pass(1).await;
    assert!(!havn.is_reporting("fra-2"));
    assert_eq!(havn.states("fra-2"), [ContainerState::Unknown]);
    assert_eq!(havn.states("local"), [ContainerState::Running]);
    let log = havn.data().nodes.detail("fra-2").unwrap().log.clone();
    assert_eq!(
        log[0].text,
        "Stopped reporting: nothing was heard from it for 20 seconds."
    );
    havn.pass(120).await;
    havn.scale(6).await;
    assert_eq!(
        havn.containers("fra-2").len(),
        before.len(),
        "it gets nothing new, and none of its containers is given up"
    );

    havn.connect("fra-2", &fra);
    havn.pass(2).await;
    assert_eq!(havn.state("fra-2"), NodeState::Ready);
    assert_eq!(havn.states("fra-2"), [ContainerState::Running]);
    assert_eq!(there(&fra, &before), ran, "none was started again");

    // The connection before that one ends late: it changes nothing.
    havn.disconnect("fra-2", number, "too late");
    havn.pass(2).await;
    assert_eq!(havn.state("fra-2"), NodeState::Ready);
}

#[tokio::test(start_paused = true)]
async fn what_was_asked_for_while_a_server_was_away_is_done_when_it_is_back() {
    let havn = Havn::start("servers-asked").await;
    let (fra, number) = havn.join("fra-2").await;
    havn.shop(4).await;
    let before = havn.containers("fra-2");
    havn.disconnect("fra-2", number, "gone");
    havn.pass(1).await;
    havn.run(apps::Cmd::Delete { app: "shop".into() });
    havn.pass(20).await;
    assert_eq!(there(&fra, &before).len(), before.len());

    havn.connect("fra-2", &fra);
    havn.pass(5).await;
    assert!(there(&fra, &before).is_empty(), "it is cleared up");
    assert!(havn.containers("fra-2").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_server_that_never_answers_holds_up_no_other() {
    let havn = Havn::start("servers-hangs").await;
    let (fra, _) = havn.join("fra-2").await;
    havn.shop(4).await;
    fra.hang(true);

    let mut longest = Duration::ZERO;
    let mut spent = Duration::ZERO;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        havn.clock.advance(1);
        let began = Instant::now();
        havn.engine.tick().await;
        longest = longest.max(began.elapsed());
        spent += began.elapsed();
    }
    assert!(longest <= Duration::from_millis(600), "{longest:?}");
    assert!(spent <= Duration::from_secs(5), "{spent:?} of a minute");
    assert!(!havn.is_reporting("fra-2"));
    assert_eq!(havn.states("fra-2"), [ContainerState::Unknown]);

    // The others go on: a new release goes to them alone.
    let here = havn.containers("local").len();
    havn.scale(6).await;
    assert_eq!(havn.containers("local").len(), here + 2);
    assert_eq!(havn.states("local"), [ContainerState::Running]);

    fra.hang(false);
    havn.pass(12).await;
    assert_eq!(havn.state("fra-2"), NodeState::Ready);
    assert_eq!(havn.states("fra-2"), [ContainerState::Running]);
}

#[tokio::test(start_paused = true)]
async fn a_restart_of_havn_while_a_server_is_away_forgets_nothing() {
    let havn = Havn::start("servers-restart").await;
    let (fra, number) = havn.join("fra-2").await;
    havn.shop(4).await;
    let before = havn.containers("fra-2");
    let ran = there(&fra, &before);
    havn.disconnect("fra-2", number, "gone");
    havn.pass(2).await;

    let havn = havn.restart().await;
    havn.pass(30).await;
    assert!(!havn.is_reporting("fra-2"));
    assert_eq!(havn.states("fra-2"), [ContainerState::Unknown]);
    assert_eq!(havn.containers("fra-2").len(), before.len());
    assert_eq!(havn.states("local"), [ContainerState::Running]);

    havn.connect("fra-2", &fra);
    havn.pass(2).await;
    assert_eq!(havn.states("fra-2"), [ContainerState::Running]);
    assert_eq!(there(&fra, &before), ran, "none was started again");
}

#[tokio::test(start_paused = true)]
async fn a_renamed_control_plane_keeps_its_containers_and_the_other_servers_theirs() {
    let havn = Havn::start("servers-renamed").await;
    let (fra, _) = havn.join("fra-2").await;
    havn.shop(4).await;
    let (here, away) = (havn.containers("local"), havn.containers("fra-2"));
    let ran = there(&havn.own, &here);

    let havn = havn.restart_as("ams-1").await;
    havn.connect("fra-2", &fra);
    havn.pass(5).await;
    assert_eq!(havn.containers("ams-1").len(), here.len());
    assert_eq!(havn.containers("fra-2").len(), away.len());
    assert_eq!(there(&havn.own, &here), ran, "none was started again");
    assert!(havn.data().node("local").is_none());
}

#[tokio::test(start_paused = true)]
async fn a_control_plane_is_not_called_as_a_server_that_joined() {
    let havn = Havn::start("servers-same-name").await;
    havn.join("fra-2").await;
    havn.engine.save().unwrap();
    let mut config = Config::new("fra-2");
    config.data_dir = Some(havn.dir.clone());
    let started = Engine::start(Arc::new(havn.own.clone()), havn.clock.clone(), config).await;
    let error = started.err().unwrap().to_string();
    assert!(error.contains("fra-2"), "{error}");
}

#[tokio::test(start_paused = true)]
async fn one_computer_that_is_two_servers_keeps_every_container() {
    let havn = Havn::start("servers-twice").await;
    havn.admit("again");
    havn.connect("again", &havn.own);
    havn.pass(2).await;
    havn.shop(4).await;
    let all = havn.data().cluster.containers;
    let ran = there(&havn.own, &all);
    assert_eq!(ran.len(), 4);
    havn.pass(60).await;
    assert_eq!(there(&havn.own, &all), ran, "neither clears up the other's");
}

/// What a job printed is in the app's logs once, though both servers have its
/// container and its log.
#[tokio::test(start_paused = true)]
async fn one_computer_that_is_two_servers_says_what_a_job_printed_once() {
    let havn = Havn::start("servers-twice-job").await;
    havn.admit("again");
    havn.connect("again", &havn.own);
    havn.pass(2).await;
    havn.shop(1).await;
    let spec = JobSpec {
        name: "export".into(),
        command: "echo exported all".into(),
        cron: "0 0 1 1 *".into(),
        zone: Zone::Utc,
        overlap: Overlap::Skip,
        timeout_minutes: 10,
        retries: 0,
        alert: false,
        catch_up: false,
    };
    havn.run(work::Cmd::SaveJob {
        app: "shop".into(),
        original: None,
        spec,
    });
    havn.run(work::Cmd::RunJob {
        app: "shop".into(),
        job: "export".into(),
    });
    havn.pass(20).await;
    let data = havn.data();
    assert_eq!(data.work.runs[0].state, RunState::Succeeded);
    let lines = data.work.logs.iter();
    let said = lines.filter(|line| line.text == "exported all").count();
    assert_eq!(said, 1);
}

#[tokio::test(start_paused = true)]
async fn a_database_on_another_server_is_backed_up_here_and_restored_from_here() {
    const ROWS: &[u8] = b"PGDMP and the rows";
    let havn = Havn::start("servers-database").await;
    let (fra, _) = havn.join("fra-2").await;
    let ran: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    fra.respond_to_exec({
        let ran = ran.clone();
        move |call| {
            let command = &call.spec.command;
            ran.lock().unwrap().push(command.clone());
            let is_measured = command.iter().any(|word| word.starts_with("wc -c"));
            ExecReply {
                stdout: match command[0].as_str() {
                    "cat" => ROWS.to_vec(),
                    _ if is_measured => format!("{}\n", ROWS.len()).into_bytes(),
                    _ => Vec::new(),
                },
                ..ExecReply::default()
            }
        }
    });
    havn.run(databases::Cmd::Create {
        name: "shop-db".into(),
        kind: Kind::Postgres,
        version: Kind::Postgres.versions()[0].to_owned(),
        node: "fra-2".into(),
        memory_mib: 512,
        disk_gib: 5,
        nightly: false,
        link: String::new(),
    });
    havn.pass(30).await;
    havn.run(databases::Cmd::Backup {
        name: "shop-db".into(),
    });
    havn.pass(30).await;
    let data = havn.data();
    let database = data.databases.get("shop-db").unwrap();
    assert_eq!(database.backups.len(), 1, "{:?}", database.operation);
    let backup = &database.backups[0];
    let folder = havn.dir.join("backups");
    let kept = files_in(&folder);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(std::fs::read(&kept[0]).unwrap(), ROWS);

    // What a stop of Havn left half fetched goes when it starts again.
    std::fs::write(kept[0].with_extension("part"), b"PGD").unwrap();
    let at = backup.at;
    let havn = havn.restart().await;
    havn.connect("fra-2", &fra);
    havn.pass(3).await;
    assert_eq!(files_in(&folder), kept);

    havn.run(databases::Cmd::Restore {
        name: "shop-db".into(),
        to: at,
        backup: None,
        over_live: true,
    });
    havn.pass(60).await;
    let typed = fra.typed();
    assert!(typed.values().any(|given| given == ROWS), "{typed:?}");
    let ran = ran.lock().unwrap();
    let leaves = ran.iter().filter(|command| command[0] == "rm").count();
    assert!(leaves >= 2, "no copy stays in the container: {ran:?}");
    assert!(
        havn.own
            .labelled(havn_engine::SERVICE_LABEL, "shop-db")
            .is_empty()
    );
}

fn files_in(folder: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(files_in(&path));
        } else {
            files.push(path);
        }
    }
    files
}

#[tokio::test(start_paused = true)]
async fn a_join_token_lets_one_server_in_once_within_a_day() {
    let havn = Havn::start("servers-token").await;
    let refused = |token: &str, name: &str| {
        let refusal = havn.engine.join(joining(token, name), "192.0.2.7");
        let refusal = refusal.unwrap_err();
        assert_eq!(refusal.why, Why::Refused, "{}", refusal.message);
        refusal.message
    };
    let handed = havn.run(Cmd::NewJoinToken).unwrap();
    let token = havn.data().nodes.join.unwrap().token;
    assert_eq!(handed, format!("http://localhost:7080 {token}"));
    assert!(refused("guessed", "fra-2").contains("does not work"));

    let credential = havn.engine.join(joining(&token, "fra-2"), "192.0.2.7");
    let credential = credential.unwrap();
    assert!(
        havn.data().nodes.join.is_none(),
        "nobody is shown a used one"
    );
    assert!(refused(&token, "fra-3").contains("used already"));

    // A newer one takes the place of one that was not used.
    let older = havn.token();
    let newer = havn.token();
    assert!(refused(&older, "fra-3").contains("newer one"));
    havn.clock.advance(DAY + 1);
    assert!(refused(&newer, "fra-3").contains("expired"));

    let written = havn.on_disk();
    for secret in [&token, &older, &newer, &credential] {
        assert!(!written.contains(secret.as_str()));
    }
    let audit = havn.data().audit;
    let joined = audit.iter().find(|entry| {
        entry.action == "join_server"
            && entry.result == havn_ui_contract::data::audit::Result::Succeeded
    });
    let joined = joined.unwrap();
    assert_eq!(
        (joined.target.as_str(), joined.address.as_str()),
        ("fra-2", "192.0.2.7")
    );
}

#[tokio::test(start_paused = true)]
async fn a_token_outlives_a_restart_and_is_shown_to_people_alone() {
    let havn = Havn::start("servers-token-restart").await;
    let token = havn.token();
    let ci = Actor {
        name: "ci".to_owned(),
        through: Through::Token,
        ..admin()
    };
    havn.run(admin::Cmd::CreateToken {
        name: "ci".into(),
        kind: TokenKind::Ci,
        scope: Scope::Full,
        days: None,
    });
    assert!(havn.engine.view(&ci).1.nodes.join.is_none());
    let asked = havn.engine.admit(&ci, &Cmd::NewJoinToken.into());
    assert!(matches!(asked, Admission::Deny(_)), "{asked:?}");

    let havn = havn.restart().await;
    assert!(havn.data().nodes.join.is_none(), "it is not kept in clear");
    havn.engine.join(joining(&token, "fra-2"), "").unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_server_needs_a_name_of_its_own_and_a_version_that_fits() {
    let havn = Havn::start("servers-names").await;
    havn.join("fra-2").await;
    let token = havn.token();
    let refused = |joining: Joining| havn.engine.join(joining, "").unwrap_err();
    for taken in ["fra-2", "FRA-2", "local"] {
        let refusal = refused(joining(&token, taken));
        assert_eq!(refusal.why, Why::Conflict, "{}", refusal.message);
        assert!(refusal.message.contains("--name"), "{}", refusal.message);
    }
    for bad in ["", "fra 3", "../fra", "-fra", &"f".repeat(64)] {
        assert_eq!(refused(joining(&token, bad)).why, Why::Invalid, "{bad}");
    }
    let old = Joining {
        version: TOO_OLD.to_owned(),
        ..joining(&token, "fra-3")
    };
    let refusal = refused(old);
    assert!(
        refusal.message.contains("too far apart"),
        "{}",
        refusal.message
    );
    havn.engine
        .join(joining(&token, "fra-3"), "")
        .expect("none of that used the token up");
}

#[tokio::test(start_paused = true)]
async fn an_agent_is_known_by_its_credential_while_its_server_is_one_of_havns() {
    let havn = Havn::start("servers-credential").await;
    let credential = havn
        .engine
        .join(joining(&havn.token(), "fra-2"), "")
        .unwrap();
    havn.pass(1).await;
    assert!(!havn.is_reporting("fra-2"), "it has yet to connect");
    assert!(havn.engine.recognise("guessed", VERSION).is_none());
    assert!(havn.engine.recognise("", VERSION).is_none());

    let havn = havn.restart().await;
    let known = havn.engine.recognise(&credential, VERSION);
    let peer = known.unwrap().unwrap();
    assert_eq!(peer.name(), "fra-2");

    // Too old: not heard until it is updated, and the page says so.
    let too_old = havn.engine.recognise(&credential, TOO_OLD);
    let refusal = too_old.unwrap().unwrap_err();
    assert!(refusal.message.contains("installer"), "{}", refusal.message);
    havn.pass(2).await;
    let data = havn.data();
    assert_eq!(data.node("fra-2").unwrap().agent_version, TOO_OLD);
    assert_eq!(data.system.refused_agents, ["fra-2"]);
    let log = &data.nodes.detail("fra-2").unwrap().log;
    assert!(log[0].text.contains("too far apart"), "{log:?}");
    let page = |route: Route| Harness::over(World::first_run(), havn.data(), route).text();
    let system = page(Route::Admin(AdminTab::System));
    for words in [
        "too old: Havn refuses what it reports",
        "Those of the other servers are not: run the installer",
        "The other servers connect to the new one by themselves",
    ] {
        assert!(system.contains(words), "{words}: {system}");
    }
    let server = page(Route::Node("fra-2".to_owned()));
    assert!(server.contains("sudo ./install.sh"), "{server}");
    assert!(!server.contains("Open updates"), "{server}");
    let rules = page(Route::Attention(AttentionTab::Settings));
    assert!(rules.contains("Agent behind"), "{rules}");

    // Both are alerts, until it is updated and heard from.
    let alert = |title: &str| {
        let alerts = havn.data().alerts.alerts;
        let alert = alerts.into_iter().find(|alert| alert.title == title);
        alert.unwrap_or_else(|| panic!("no alert: {title}"))
    };
    let (silent, behind) = ("fra-2 is not reporting", "fra-2: its agent is behind");
    havn.pass(60).await;
    assert!(!alert(silent).is_over() && !alert(behind).is_over());
    let updated = havn.engine.recognise(&credential, VERSION);
    assert!(updated.unwrap().is_ok());

    // Removed: its credential opens nothing, and its link is let go.
    let (access, way) = access(&MockRuntime::default());
    havn.engine.server_connected(&peer, access.clone()).unwrap();
    havn.pass(2).await;
    assert!(alert(silent).is_over() && alert(behind).is_over());
    havn.run(Cmd::Remove {
        node: "fra-2".into(),
    });
    assert!(havn.data().node("fra-2").is_none(), "it ran nothing");
    assert!(havn.engine.recognise(&credential, VERSION).is_none());
    havn.pass(1).await;
    assert!(way.is_closed.swap(false, Ordering::SeqCst), "it is let go");
    assert!(havn.engine.server_connected(&peer, access).is_none());
    assert!(way.is_closed.load(Ordering::SeqCst), "too late");
    let havn = havn.restart().await;
    assert!(havn.engine.recognise(&credential, VERSION).is_none());
}

#[tokio::test(start_paused = true)]
async fn a_join_that_cannot_be_saved_leaves_everything_as_it_was() {
    let havn = Havn::start("servers-unsaved").await;
    havn.join("fra-2").await;
    havn.shop(1).await;
    havn.database("pg-shop", "fra-2").await;
    havn.run(Cmd::Remove {
        node: "fra-2".into(),
    });
    havn.pass(60).await;
    assert!(havn.data().node("fra-2").is_none());

    let token = havn.token();
    // The state cannot be written while a folder is in its place.
    let state = havn.dir.join("state.json");
    let aside = havn.dir.join("aside.json");
    std::fs::rename(&state, &aside).unwrap();
    std::fs::create_dir_all(state.join("in the way")).unwrap();
    let join = || havn.engine.join(joining(&token, "fra-2"), "192.0.2.7");
    let refused = join().unwrap_err();
    assert_eq!(refused.why, Why::Failed, "{}", refused.message);
    let data = havn.data();
    assert!(data.node("fra-2").is_none());
    assert_eq!(data.nodes.join.unwrap().token, token, "it still works");
    let newest = data.audit.first().unwrap();
    assert_eq!(newest.action, "join_server");
    assert!(
        matches!(newest.result, audit::Result::Failed(_)),
        "{newest:?}"
    );
    std::fs::remove_dir_all(&state).unwrap();
    std::fs::rename(&aside, &state).unwrap();

    // What stayed on the removed server is not taken for this one's.
    let havn = havn.restart().await;
    havn.pass(5).await;
    let node = |havn: &Havn| havn.data().databases.get("pg-shop").unwrap().node.clone();
    assert_eq!(node(&havn), "fra-2");
    havn.engine.join(joining(&token, "fra-2"), "").unwrap();
    let audit = havn.data().audit;
    assert_eq!(audit[0].result, audit::Result::Succeeded);
}

/// Another computer, or the same one with a new disk: its engine would make
/// each volume it is asked to mount, empty.
#[tokio::test(start_paused = true)]
async fn an_empty_server_does_not_pass_for_the_one_whose_name_it_takes() {
    let havn = Havn::start("servers-empty-again").await;
    let (fra, _) = havn.join("fra-2").await;
    havn.shop(1).await;
    havn.database("pg-shop", "fra-2").await;
    havn.run(Cmd::Close {
        node: "local".into(),
    });
    havn.run(apps::Cmd::Create {
        name: "notes".into(),
    });
    havn.run(deploys::Cmd::Start {
        app: "notes".into(),
        source: "image ghcr.io/acme/notes:1.0".into(),
        anyway: false,
    });
    havn.pass(20).await;
    havn.run(config::Cmd::AddVolume {
        app: "notes".into(),
        process: "web".into(),
        mount: "/data".into(),
        size_gib: 1,
    });
    havn.run(apps::Cmd::Restart {
        app: "notes".into(),
        process: "web".into(),
    });
    havn.pass(30).await;
    let volume = havn.data().config.of("notes").unwrap().volumes[0].clone();
    assert_eq!(volume.node, "fra-2");
    assert_eq!(volumes(&fra).await.len(), 2);
    havn.run(databases::Cmd::Backup {
        name: "pg-shop".into(),
    });
    havn.pass(20).await;
    let database = |havn: &Havn| havn.data().databases.get("pg-shop").unwrap().clone();
    assert!(database(&havn).newest_backup().is_some());
    havn.run(Cmd::Remove {
        node: "fra-2".into(),
    });
    havn.pass(90).await;
    assert!(havn.data().node("fra-2").is_none());

    // Havn may be restarted before it has looked.
    let empty = MockRuntime::default();
    havn.admit("fra-2");
    let havn = havn.restart().await;
    havn.connect("fra-2", &empty);
    havn.pass(30).await;
    assert!(volumes(&empty).await.is_empty(), "nothing is made there");
    assert!(database(&havn).lost);
    let refused = havn.try_run(databases::Cmd::Backup {
        name: "pg-shop".into(),
    });
    let why = refused.unwrap_err().message;
    assert!(why.contains("has none of the data of pg-shop"), "{why}");
    let of_notes = |havn: &Havn| {
        let there = havn.containers("fra-2").into_iter();
        there.filter(|container| container.app == "notes").count()
    };
    assert_eq!(of_notes(&havn), 0);
    let missing = format!(
        "Not on its disks: the database pg-shop, the volume {} of notes. Nothing was made in place of that.",
        volume.name
    );
    let log = havn.log("fra-2");
    assert_eq!(log[..3], ["Reported again.", missing.as_str(), "Joined."]);

    // The newest backup, as a copy; and the app without its volume.
    let at = database(&havn).newest_backup().unwrap().at;
    havn.run(databases::Cmd::Restore {
        name: "pg-shop".into(),
        to: at,
        backup: None,
        over_live: false,
    });
    havn.run(databases::Cmd::Delete {
        name: "pg-shop".into(),
        apps_may_break: true,
    });
    havn.run(config::Cmd::RemoveVolume {
        app: "notes".into(),
        name: volume.name.clone(),
    });
    havn.pass(60).await;
    let copy = havn
        .data()
        .databases
        .get("pg-shop-restored")
        .unwrap()
        .clone();
    assert_eq!(copy.operation, None, "{:?}", copy.finished);
    assert!(copy.finished.unwrap().ok);
    assert_eq!(of_notes(&havn), 1);
    assert!(havn.data().config.deleted_volumes.is_empty());

    // The one that has it all is known by that.
    havn.run(Cmd::Remove {
        node: "fra-2".into(),
    });
    havn.pass(90).await;
    havn.admit("fra-2");
    havn.connect("fra-2", &empty);
    havn.pass(30).await;
    let there = havn
        .data()
        .databases
        .get("pg-shop-restored")
        .unwrap()
        .clone();
    assert!(!there.lost);
    let line = "Found on its disks: the database pg-shop-restored.";
    assert!(havn.log("fra-2").iter().any(|said| said == line));
}

async fn volumes(mock: &MockRuntime) -> Vec<String> {
    let usage = mock.disk_usage().await.unwrap();
    usage
        .volumes
        .into_iter()
        .map(|volume| volume.name)
        .collect()
}
