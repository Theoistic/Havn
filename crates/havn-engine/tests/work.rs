//! Logs, scheduled jobs and one-off commands against the real engine on
//! the mock runtime: the flows of `ui/demo/tests/work.rs` that the engine
//! makes real, down to the containers the runtime runs and the lines they
//! write.
//!
//! The mock plays a one-off container's command by simple rules (`echo`
//! writes, `sleep N` takes N seconds of real time, `exit N` and `false`
//! fail), so a test that needs a run to go on uses a sleep far longer than
//! the test, and ends it by stopping it or letting Havn time it out.

#![allow(clippy::unwrap_used)]

mod support;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use havn_engine::{Actor, Clock, Config, Contents, Engine, Settle};
use havn_runtime_api::{ContainerRuntime, ListFilter, LogSource};
use havn_runtime_mock::MockRuntime;
use havn_types::{ContainerId, Timestamp};
use havn_ui_contract::clock::Zone;
use havn_ui_contract::data::deploys::{Setup, Source};
use havn_ui_contract::data::work::{
    Cmd, JobSpec, Level, LogFilter, LogRange, Overlap, RunState, Trigger,
};
use havn_ui_contract::data::{Command, Outcome, Snapshot, Why, apps, deploys, nodes};
use havn_ui_core::Route;
use havn_ui_core::kit::Block;
use havn_ui_core::route::AppTab;
use havn_ui_demo::Harness;
use support::{Sim, admin, fresh_dir};

const V1: &str = "ghcr.io/acme/shop:1.0";
const V2: &str = "ghcr.io/acme/shop:2.0";

// ---- helpers ----

fn logs_of(app: &str) -> Route {
    Route::App(app.into(), AppTab::Logs)
}

fn jobs_of(app: &str) -> Route {
    Route::App(app.into(), AppTab::Jobs)
}

fn create(h: &mut Harness<Sim>, name: &str) {
    h.open(Route::Apps)
        .press("New app")
        .type_into("Name", name)
        .press("Create app")
        .wait(1);
}

fn deploy(h: &mut Harness<Sim>, app: &str, image: &str) {
    h.open(Route::App(app.into(), AppTab::Deploy))
        .press("Change")
        .type_into("Image", image)
        .press("Save")
        .wait(1)
        .press("Deploy now")
        .wait(1);
}

/// An app called shop with v1 live, its one container running.
fn shop_live(test: &str) -> Harness<Sim> {
    let mut h = Sim::start(&fresh_dir(test)).harness(Route::Apps);
    create(&mut h, "shop");
    deploy(&mut h, "shop", V1);
    h.wait(10);
    assert_eq!(data(&h).app("shop").and_then(|app| app.live), Some(1));
    h
}

fn data(h: &Harness<Sim>) -> Snapshot {
    h.world.data()
}

fn send(h: &Harness<Sim>, command: Cmd) -> Outcome {
    h.world.engine.execute(&admin(), Command::Work(command))
}

/// The runtime's container carrying `label` = `value`.
fn runtime_id(h: &Harness<Sim>, label: &str, value: &str) -> ContainerId {
    let found = h.world.mock.labelled(label, value);
    assert_eq!(found.len(), 1, "{label}={value}: {found:?}");
    found[0].clone()
}

/// Has container `id` of the snapshot write `text`.
fn write(h: &Harness<Sim>, id: &str, source: LogSource, text: &str) {
    let runtime = runtime_id(h, "havn.container", id);
    h.world.mock.write_log(&runtime, source, text).unwrap();
}

/// The texts of shop's lines at hand.
fn at_hand(h: &Harness<Sim>) -> Vec<String> {
    data(h)
        .work
        .logs
        .iter()
        .filter(|line| line.app == "shop")
        .map(|line| line.text.clone())
        .collect()
}

/// One-off containers the runtime still has.
fn one_off_containers(h: &Harness<Sim>) -> usize {
    let tokio = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    tokio
        .block_on(h.world.mock.list(&ListFilter {
            include_stopped: true,
            ..ListFilter::default()
        }))
        .unwrap()
        .iter()
        .filter(|info| info.labels.contains_key("havn.once"))
        .count()
}

fn spec(name: &str, command: &str, cron: &str) -> JobSpec {
    JobSpec {
        name: name.to_owned(),
        command: command.to_owned(),
        cron: cron.to_owned(),
        zone: Zone::Utc,
        overlap: Overlap::Skip,
        timeout_minutes: 10,
        retries: 0,
        alert: false,
        catch_up: false,
    }
}

fn save(h: &Harness<Sim>, spec: JobSpec) -> Outcome {
    send(
        h,
        Cmd::SaveJob {
            app: "shop".into(),
            original: None,
            spec,
        },
    )
}

/// The runs of shop's job `job`, newest first: (state, attempt, trigger).
fn runs(h: &Harness<Sim>, job: &str) -> Vec<(RunState, u32, Trigger)> {
    data(h)
        .work
        .runs_of("shop", job)
        .map(|run| (run.state.clone(), run.attempt, run.trigger))
        .collect()
}

/// The log lines on screen: `(source, text)`.
fn shown(h: &Harness<Sim>) -> Vec<(String, String)> {
    fn collect(blocks: &[Block], into: &mut Vec<(String, String)>) {
        for block in blocks {
            match block {
                Block::Card(card) => collect(&card.body, into),
                Block::Columns { wide, side } => {
                    collect(wide, into);
                    collect(side, into);
                }
                Block::Log(lines) => into.extend(
                    lines
                        .iter()
                        .map(|line| (line.source.clone(), line.text.clone())),
                ),
                _ => {}
            }
        }
    }
    let mut found = Vec::new();
    collect(&h.frame().page.body, &mut found);
    found
}

fn problems(h: &Harness<Sim>) -> String {
    h.problems()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

// ---- logs ----

#[test]
fn what_a_container_writes_arrives_with_a_level_and_its_source() {
    let mut h = shop_live("logs-arrive");
    h.open(logs_of("shop"));
    assert!(h.sees("No lines yet"), "{}", h.text());
    write(&h, "shop-web-r1-0", LogSource::Stdout, "GET / 200 3ms");
    write(&h, "shop-web-r1-0", LogSource::Stderr, "WARN slow request");
    write(
        &h,
        "shop-web-r1-0",
        LogSource::Stderr,
        "2026-12-19 15:58:01 ERROR the database did not answer",
    );
    h.wait(1);
    let lines = data(&h).work.logs;
    let levels: Vec<Level> = lines.iter().map(|line| line.level).collect();
    assert_eq!(levels, vec![Level::Info, Level::Warn, Level::Error]);
    assert!(lines.iter().all(|line| line.process == "web"));
    assert_eq!(
        shown(&h)[0],
        ("web-r1-0".to_owned(), "GET / 200 3ms".to_owned())
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn a_stack_trace_stays_one_entry() {
    let mut h = shop_live("logs-trace");
    for text in [
        "Unhandled error: connection reset by peer",
        "    at Pool.acquire (pool.js:118)",
        "    at handler (routes/bookings.js:17)",
        "GET / 200 3ms",
    ] {
        write(&h, "shop-web-r1-0", LogSource::Stderr, text);
    }
    h.wait(1);
    assert_eq!(
        at_hand(&h),
        vec![
            "Unhandled error: connection reset by peer\n    at Pool.acquire (pool.js:118)\n    at handler (routes/bookings.js:17)",
            "GET / 200 3ms",
        ]
    );
}

#[test]
fn a_restart_leaves_a_line_that_says_why() {
    let mut h = shop_live("logs-restart");
    h.world.crash("shop-web-r1-0", 137);
    h.wait(15);
    let shown = data(&h).work.logs;
    let restart = shown
        .iter()
        .find(|line| line.event.as_deref() == Some("restarted"))
        .unwrap_or_else(|| panic!("{shown:?}"));
    assert_eq!(
        restart.text,
        "restarted: it was killed for running out of memory (exit 137)"
    );
    assert_eq!(restart.level, Level::Error);
    assert_eq!(shown.iter().filter(|line| line.event.is_some()).count(), 1);
}

#[test]
fn lines_of_containers_that_are_gone_stay_and_are_marked() {
    let mut h = shop_live("logs-gone");
    write(&h, "shop-web-r1-0", LogSource::Stdout, "written by v1");
    h.wait(1);
    deploy(&mut h, "shop", V2);
    h.wait(15);
    assert!(data(&h).container("shop-web-r1-0").is_none(), "v1 is gone");
    write(&h, "shop-web-r2-0", LogSource::Stdout, "written by v2");
    h.wait(1);
    h.open(logs_of("shop"));
    assert_eq!(
        shown(&h),
        vec![
            ("web-r1-0 (gone)".to_owned(), "written by v1".to_owned()),
            ("web-r2-0".to_owned(), "written by v2".to_owned()),
        ]
    );

    // Further back, from the store.
    h.press("Last hour").wait(1);
    let older = data(&h).work.older.unwrap();
    assert_eq!(older.total, 2, "{older:?}");
    assert_eq!(older.lines[0].text, "written by v1");
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn the_rest_of_a_stack_trace_that_comes_later_is_as_serious() {
    let mut h = shop_live("logs-trace");
    let mut say = |text| {
        write(&h, "shop-web-r1-0", LogSource::Stderr, text);
        h.wait(1);
    };
    say("Traceback (most recent call last):");
    say("  File \"shop.py\", line 4, in <module>");
    say("ValueError: bad price");
    say("Processed order 4");
    let levels = |h: &Harness<Sim>| -> Vec<Level> {
        data(h).work.logs.iter().map(|line| line.level).collect()
    };
    let (error, info) = (Level::Error, Level::Info);
    assert_eq!(levels(&h), [error, error, error, info]);

    // The same goes for one that is too long for a single entry:
    // 200 lines fit in one.
    for n in 0..=200 {
        let text = match n {
            0 => "ERROR request failed".to_owned(),
            n => format!("\tat Shop.pay(Shop.java:{n})"),
        };
        write(&h, "shop-web-r1-0", LogSource::Stderr, &text);
    }
    h.wait(1);
    assert_eq!(levels(&h), [error, error, error, info, error, error]);
}

#[test]
fn what_a_program_says_when_it_starts_again_is_not_part_of_what_ended_it() {
    let mut h = shop_live("logs-banner");
    let says = |h: &Harness<Sim>, text: &str| {
        write(h, "shop-web-r1-0", LogSource::Stderr, text);
    };
    for asked_for in [false, true] {
        says(&h, "Error: no port");
        says(&h, "    at listen (net.js:4)");
        h.wait(1);
        if asked_for {
            let (app, process) = ("shop".to_owned(), "web".to_owned());
            let restart = apps::Cmd::Restart { app, process };
            h.world.engine.execute(&admin(), restart.into()).unwrap();
        } else {
            h.world.crash("shop-web-r1-0", 1);
        }
        h.wait(15);
        says(&h, "   Next.js 14.2.3");
        h.wait(1);
        let logs = data(&h).work.logs;
        let last = logs.last().unwrap();
        assert_eq!(
            (last.text.as_str(), last.level),
            ("   Next.js 14.2.3", Level::Info),
            "asked for: {asked_for}"
        );
    }
}

#[test]
fn a_longer_range_is_searched_and_says_how_much_there_is() {
    let mut h = shop_live("logs-older");
    for n in 0..150 {
        let text = if n % 10 == 0 {
            format!("ERROR job {n} failed")
        } else {
            format!("job {n} done")
        };
        write(&h, "shop-web-r1-0", LogSource::Stdout, &text);
    }
    h.wait(1);
    assert_eq!(
        at_hand(&h).len(),
        120,
        "at most 120 lines of an app are at hand"
    );

    h.open(logs_of("shop")).press("Last hour").wait(1);
    let older = data(&h).work.older.unwrap();
    assert_eq!((older.total, older.lines.len()), (150, 120));
    assert_eq!(older.lines.last().unwrap().text, "job 149 done");
    assert!(
        h.sees("the server holds 150 lines from the last hour. These are 31 to 150"),
        "{}",
        h.text()
    );

    // From there to the oldest and back, whatever is written meanwhile.
    write(&h, "shop-web-r1-0", LogSource::Stdout, "written since");
    h.wait(1).press("Older lines").wait(1);
    let older = data(&h).work.older.unwrap();
    assert_eq!((older.total, older.lines.len()), (150, 30));
    assert_eq!(older.lines[0].text, "ERROR job 0 failed");
    assert_eq!(older.lines[29].text, "job 29 done");
    assert!(h.button("Older lines").is_none(), "{}", h.text());
    h.press("Newer lines").wait(1);
    let older = data(&h).work.older.unwrap();
    assert_eq!((older.earlier, older.lines.len()), (30, 120));
    assert!(h.button("Newer lines").is_none(), "{}", h.text());

    // A file has them all, not only those on the page.
    h.press("Download all lines from the last hour").wait(1);
    assert!(h.sees("is ready: 150 lines."), "{}", h.text());

    h.type_into("Search", "FAILED")
        .press("Search the whole range")
        .wait(1);
    let older = data(&h).work.older.unwrap();
    assert_eq!((older.search.as_str(), older.total), ("FAILED", 15));
    assert!(older.lines.iter().all(|line| line.level == Level::Error));
    h.press("Download every match from the last hour").wait(1);
    assert!(h.sees("is ready: 15 lines."), "{}", h.text());
}

#[test]
fn older_lines_are_shown_only_to_whoever_asked_for_them() {
    let mut h = shop_live("logs-older-mine");
    write(&h, "shop-web-r1-0", LogSource::Stdout, "GET / 200 3ms");
    h.wait(1);
    let marin = Actor {
        name: "Marin J.".into(),
        ..admin()
    };
    let search = |actor: &Actor, search: &str| {
        let command = Cmd::LoadLogs {
            app: "shop".into(),
            range: LogRange::Hour,
            search: search.into(),
            before: None,
        };
        h.world.engine.execute(actor, Command::Work(command))
    };
    let state = || std::fs::read_to_string(h.world.dir.join("state.json")).unwrap();
    let saved = state();

    search(&admin(), "GET").unwrap();
    assert!(h.world.engine.view(&marin).1.work.older.is_none());
    search(&marin, "POST").unwrap();
    let hers = data(&h).work.older.unwrap();
    assert_eq!((hers.search.as_str(), hers.total), ("GET", 1));
    let his = h.world.engine.view(&marin).1.work.older.unwrap();
    assert_eq!((his.search.as_str(), his.total), ("POST", 0));
    assert_eq!(state(), saved, "looking something up saves nothing");
}

/// On a server the search moves off the thread that carries requests, which
/// only a runtime with several threads can do.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn older_lines_are_found_on_a_running_server_too() {
    let mut config = Config::new("local");
    config.settle = Settle::Background;
    config.data_dir = Some(fresh_dir("logs-background"));
    let clock = Arc::new(MovableClock(AtomicI64::new(1_797_695_880_000)));
    let engine = Engine::start(Arc::new(MockRuntime::default()), clock, config)
        .await
        .unwrap();
    let older = tokio::spawn(async move {
        let name = "shop".to_owned();
        engine
            .execute(&admin(), Command::Apps(apps::Cmd::Create { name }))
            .unwrap();
        let command = Cmd::LoadLogs {
            app: "shop".into(),
            range: LogRange::Hour,
            search: String::new(),
            before: None,
        };
        engine.execute(&admin(), Command::Work(command)).unwrap();
        engine.view(&admin()).1.work.older
    });
    assert_eq!(older.await.unwrap().unwrap().total, 0);
}

#[test]
fn lines_are_kept_across_a_restart_of_havn_and_never_twice() {
    let mut h = shop_live("logs-restart-havn");
    write(&h, "shop-web-r1-0", LogSource::Stdout, "before the restart");
    h.wait(1);
    let Harness { world, .. } = h;

    // The runtime kept its containers and their logs, as Docker does: the
    // log is read again from its start, and what was taken in is known.
    let mut h = world.restart(true).harness(logs_of("shop"));
    h.wait(2);
    assert_eq!(at_hand(&h), vec!["before the restart"]);
    send(
        &h,
        Cmd::LoadLogs {
            app: "shop".into(),
            range: LogRange::Hour,
            search: String::new(),
            before: None,
        },
    )
    .unwrap();
    assert_eq!(
        data(&h).work.older.unwrap().total,
        1,
        "the store has it once"
    );

    // A runtime that starts empty, as the mock does: the new containers'
    // lines are new, though the runtime may give them the old ids.
    let Harness { world, .. } = h;
    let mut h = world.restart(false).harness(logs_of("shop"));
    h.wait(5);
    write(&h, "shop-web-r1-0", LogSource::Stdout, "after the restart");
    h.wait(1);
    assert_eq!(at_hand(&h), vec!["before the restart", "after the restart"]);
}

/// The text of the file `command` makes, and the file's name.
fn file_of(h: &Harness<Sim>, command: Cmd) -> (String, String) {
    let file = send(h, command).unwrap().file.expect("a file");
    let offer = h.world.fetch(&admin(), &file).expect("it waits");
    assert_eq!(offer.name, file.name);
    let Contents::Text(text) = offer.contents else {
        panic!("{:?}", offer.contents)
    };
    (file.name, text)
}

#[test]
fn a_download_holds_the_lines_on_the_page() {
    let mut h = shop_live("logs-download");
    let export = |lines, range| Cmd::ExportLogs {
        app: "shop".into(),
        lines,
        range,
        filter: LogFilter::default(),
        until: None,
    };
    for range in [LogRange::Live, LogRange::Hour] {
        let none = send(&h, export(None, range)).unwrap_err();
        assert_eq!(none.message, "There are no lines to download.");
    }

    for text in ["GET /basket", "ERROR no card"] {
        write(&h, "shop-web-r1-0", LogSource::Stdout, text);
        h.wait(1);
    }
    h.open(logs_of("shop")).press("Follow new lines");
    write(
        &h,
        "shop-web-r1-0",
        LogSource::Stdout,
        "ERROR written later",
    );
    h.wait(1).press("Errors").press("Download these 1 lines");
    let Some(Command::Work(asked)) = h.sent().pop() else {
        panic!("nothing was asked for")
    };
    h.wait(1);
    assert!(h.sees("shop-19-dec.log is ready: 1 lines."), "{}", h.text());
    let (name, text) = file_of(&h, asked);
    assert_eq!(name, "shop-19-dec.log");
    assert!(text.starts_with("2026-12-19T15:58:"), "{text}");
    assert!(text.ends_with("Z shop-web-r1-0 ERROR no card\n"), "{text}");
    assert_eq!(text.lines().count(), 1);

    // A longer range is read from the disk.
    let (_, text) = file_of(&h, export(Some(2), LogRange::Hour));
    let texts: Vec<&str> = text
        .lines()
        .map(|line| line.splitn(3, ' ').nth(2).unwrap())
        .collect();
    assert_eq!(texts, ["ERROR no card", "ERROR written later"]);
    assert!(
        data(&h).audit.iter().all(|e| e.action != "export_logs"),
        "looking at lines is not on record, and neither is this"
    );
}

#[test]
fn what_belongs_to_a_deleted_app_goes_with_it() {
    let mut h = shop_live("deleted");
    write(&h, "shop-web-r1-0", LogSource::Stdout, "a line");
    save(&h, spec("tidy", "sleep 100000", "* * * * *")).unwrap();
    send(
        &h,
        Cmd::RunCommand {
            app: "shop".into(),
            command: "sleep 100000".into(),
        },
    )
    .unwrap();
    h.wait(65);
    assert_eq!(one_off_containers(&h), 2, "a run and a command");
    let shelves = h.world.dir.join("logs");
    assert_eq!(std::fs::read_dir(&shelves).unwrap().count(), 1);

    h.world
        .engine
        .execute(
            &admin(),
            Command::Apps(apps::Cmd::Delete { app: "shop".into() }),
        )
        .unwrap();
    h.wait(3);
    let work = data(&h).work;
    assert!(work.logs.is_empty() && work.jobs.is_empty() && work.runs.is_empty());
    assert!(work.commands.is_empty() && work.deploy_setups.is_empty());
    assert_eq!(
        one_off_containers(&h),
        0,
        "its one-off containers are stopped"
    );
    assert_eq!(
        std::fs::read_dir(&shelves).unwrap().count(),
        0,
        "its lines are gone from the disk"
    );
}

// ---- jobs ----

#[test]
fn a_job_is_checked_as_the_form_checks_it() {
    let h = shop_live("job-checks");
    let refused = |spec: JobSpec| save(&h, spec).unwrap_err();
    let bad = refused(spec("tidy", "bin/tidy", "0 0 3 * * *"));
    assert_eq!(bad.why, Why::Invalid);
    assert!(bad.message.starts_with("Six parts would mean seconds"));
    assert!(
        refused(spec("Tidy Up", "bin/tidy", "@daily"))
            .message
            .contains("lower-case")
    );
    assert!(
        refused(spec("tidy", "bin/tidy", "@reboot"))
            .message
            .contains("fresh container")
    );

    save(&h, spec("tidy", "bin/tidy", "@daily")).unwrap();
    let taken = refused(spec("tidy", "bin/other", "@hourly"));
    assert_eq!(
        (taken.why, taken.message.as_str()),
        (Why::Conflict, "shop already has a job called tidy.")
    );
    for n in 1..20 {
        save(&h, spec(&format!("job-{n}"), "true", "@daily")).unwrap();
    }
    let many = refused(spec("one-more", "true", "@daily"));
    assert_eq!(
        many.message,
        "An app may have 20 jobs, and shop has that many."
    );

    let gone = send(
        &h,
        Cmd::SaveJob {
            app: "shop".into(),
            original: Some("deleted-meanwhile".into()),
            spec: spec("deleted-meanwhile", "true", "@daily"),
        },
    )
    .unwrap_err();
    assert_eq!(gone.why, Why::Missing);

    let browser = JobSpec {
        name: "in-my-zone".into(),
        zone: Zone::Browser(120),
        ..spec("x", "true", "0 3 * * *")
    };
    send(
        &h,
        Cmd::DeleteJob {
            app: "shop".into(),
            job: "job-1".into(),
        },
    )
    .unwrap();
    let note = save(&h, browser).unwrap().note.unwrap();
    assert!(note.contains("does not follow daylight saving"), "{note}");
}

#[test]
fn a_run_of_a_job_is_not_gone_while_it_goes_on() {
    let mut h = shop_live("job-lines");
    save(&h, spec("tidy", "sleep 100", "@daily")).unwrap();
    let (app, job) = ("shop".into(), "tidy".into());
    send(&h, Cmd::RunJob { app, job }).unwrap();
    h.wait(3);
    let run = data(&h).work.runs[0].clone();
    assert!(run.state.is_running(), "{run:?}");
    let runtime = runtime_id(&h, "havn.once", &run.container());
    let write = |text| h.world.mock.write_log(&runtime, LogSource::Stdout, text);
    write("tidying").unwrap();
    h.wait(1).open(logs_of("shop"));
    let source = format!("tidy-run-{}", run.id);
    assert_eq!(shown(&h), [(source.clone(), "tidying".to_owned())]);

    send(&h, Cmd::StopRun { id: run.id }).unwrap();
    h.wait(15);
    assert_eq!(shown(&h)[0].0, format!("{source} (gone)"));
}

#[test]
fn a_job_runs_on_schedule_in_a_fresh_container_of_the_live_release() {
    let mut h = shop_live("job-runs");
    h.open(jobs_of("shop"))
        .press("New job")
        .type_into("Name", "greet")
        .type_into("Command", "echo hello from the job")
        .type_into("Schedule", "* * * * *")
        .type_into("Time zone", "utc")
        .press("Create job")
        .wait(1);
    let job = data(&h).work.job("shop", "greet").cloned().unwrap();
    assert_eq!(
        job.next.map(Timestamp::as_millis),
        Some(1_797_695_940_000),
        "15:59"
    );
    assert!(runs(&h, "greet").is_empty(), "not before its time");

    h.wait(62);
    assert_eq!(
        runs(&h, "greet"),
        vec![(RunState::Succeeded, 1, Trigger::Schedule)]
    );
    let run = data(&h).work.runs[0].clone();
    assert_eq!(
        (run.node.as_str(), run.command.as_str()),
        ("local", "echo hello from the job")
    );
    let output: Vec<_> = data(&h)
        .work
        .logs
        .into_iter()
        .filter(|line| line.process == "greet")
        .collect();
    assert_eq!(output.len(), 1, "{output:?}");
    assert_eq!(output[0].text, "hello from the job");
    assert_eq!(
        one_off_containers(&h),
        0,
        "its container is gone once it ended"
    );
    assert!(h.sees("succeeded"), "{}", h.text());
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn jobs_fail_are_tried_again_and_time_out() {
    let mut h = shop_live("job-fails");
    let broken = JobSpec {
        retries: 1,
        ..spec("broken", "echo trying && exit 3", "* * * * *")
    };
    let endless = JobSpec {
        timeout_minutes: 1,
        ..spec("endless", "sleep 100000", "*/5 * * * *")
    };
    save(&h, broken).unwrap();
    save(&h, endless).unwrap();
    h.wait(65);
    assert_eq!(
        runs(&h, "broken"),
        vec![
            (RunState::Failed { exit: 3 }, 2, Trigger::Retry),
            (RunState::Failed { exit: 3 }, 1, Trigger::Schedule),
        ],
        "tried once more, and no more than that"
    );
    // Due at 16:00, stopped by Havn a minute later.
    h.wait(60);
    assert_eq!(
        runs(&h, "endless").first().map(|run| run.0.clone()),
        Some(RunState::Running)
    );
    h.wait(65);
    assert_eq!(
        runs(&h, "endless").first().map(|run| run.0.clone()),
        Some(RunState::TimedOut)
    );
    h.open(jobs_of("shop"));
    assert!(
        h.sees("timed out") && h.sees("failed, exit 3"),
        "{}",
        h.text()
    );
}

#[test]
fn a_job_due_while_its_last_run_is_going_is_skipped_or_waits() {
    let mut h = shop_live("job-overlap");
    save(&h, spec("slow", "sleep 100000", "* * * * *")).unwrap();
    let waits = JobSpec {
        overlap: Overlap::Wait,
        ..spec("patient", "sleep 100000", "* * * * *")
    };
    save(&h, waits).unwrap();
    h.wait(125);
    let slow = runs(&h, "slow");
    assert_eq!(
        slow[0].0,
        RunState::Skipped {
            why: "the run before was still going".into()
        }
    );
    assert_eq!(slow[1].0, RunState::Running);
    let refused = send(
        &h,
        Cmd::RunJob {
            app: "shop".into(),
            job: "slow".into(),
        },
    )
    .unwrap_err();
    assert_eq!(refused.why, Why::Conflict);
    assert!(
        refused
            .message
            .starts_with("slow is still running, since 15:59"),
        "{}",
        refused.message
    );

    assert!(data(&h).work.job("shop", "patient").unwrap().waiting);
    let going = data(&h).work.runs_of("shop", "patient").next().unwrap().id;
    send(&h, Cmd::StopRun { id: going }).unwrap();
    h.wait(1);
    let patient = runs(&h, "patient");
    assert_eq!(
        patient[0].0,
        RunState::Running,
        "the one waiting started: {patient:?}"
    );
    assert_eq!(patient[1].0, RunState::Stopped { by: "admin".into() });
}

/// How the runs of `job` that did run were started, the newest first.
fn started(h: &Harness<Sim>, job: &str) -> Vec<Trigger> {
    let runs = runs(h, job).into_iter();
    runs.filter(|run| run.0 == RunState::Succeeded)
        .map(|run| run.2)
        .collect()
}

#[test]
fn a_clock_that_was_far_ahead_holds_up_no_job_and_leaves_no_run_out() {
    const DAY: u64 = 86_400;
    let mut h = shop_live("job-clock-ahead");
    save(&h, spec("daily", "true", "30 16 * * *")).unwrap();
    h.world.jump(30 * DAY);
    let failing = JobSpec {
        retries: 1,
        alert: true,
        ..spec("failing", "exit 3", "* * * * *")
    };
    save(&h, failing).unwrap();
    h.wait(40 * 60);
    assert_eq!(started(&h, "daily"), [Trigger::Schedule], "by that clock");

    h.world.set_back(30 * DAY as i64);
    let ahead = runs(&h, "failing").len();
    h.wait(62);
    let since: Vec<Trigger> = runs(&h, "failing").iter().map(|run| run.2).collect();
    assert_eq!(
        since[..since.len() - ahead],
        [Trigger::Retry, Trigger::Schedule],
        "within the minute, and it is tried again"
    );
    let alert = &data(&h).alerts.alerts[0];
    assert_eq!(alert.key, "job-failed:shop/failing");
    assert!(alert.since <= data(&h).now);

    // What ran by the wrong clock counts for no day.
    for days in 2..=3 {
        let due = data(&h).work.job("shop", "daily").unwrap().next.unwrap();
        h.world.jump(due.duration_since(data(&h).now).as_secs() - 1);
        h.wait(3);
        assert_eq!(started(&h, "daily").len(), days);
    }
}

#[test]
fn a_state_of_an_earlier_havn_that_noted_times_to_come_holds_up_no_job() {
    let h = shop_live("job-state-ahead");
    save(&h, spec("tick", "true", "* * * * *")).unwrap();
    h.world.engine.save().unwrap();
    let world = h.world.restart_with(|world| {
        world.as_object_mut().unwrap().remove("ticked");
        let next = &mut world["data"]["work"]["jobs"][0]["next"];
        *next = (next.as_i64().unwrap() + 30 * 86_400_000).into();
    });
    let mut h = world.harness(jobs_of("shop"));
    h.wait(62);
    assert_eq!(started(&h, "tick"), [Trigger::Schedule]);
}

#[test]
fn a_time_that_comes_twice_because_the_clock_is_set_back_has_one_run() {
    let mut h = shop_live("job-clock-back");
    for (name, cron) in [("hourly", "0 * * * *"), ("often", "*/5 * * * *")] {
        save(&h, spec(name, "true", cron)).unwrap();
    }
    while started(&h, "hourly").is_empty() {
        h.wait(1);
    }
    h.world.set_back(3);
    h.wait(60);
    assert_eq!(started(&h, "hourly").len(), 1, "16:00 comes twice");

    // Set back by more, only the time that was served last is left out.
    let before = started(&h, "often").len();
    h.world.set_back(20 * 60);
    h.wait(30 * 60);
    assert_eq!(started(&h, "often").len(), before + 5, "15:45 to 16:10");
    assert_eq!(started(&h, "hourly").len(), 1);

    // Havn starts with the clock an hour ahead, and it is then set right.
    for (name, catch_up) in [("catches-up", true), ("lets-go", false)] {
        let job = JobSpec {
            catch_up,
            ..spec(name, "true", "30 16 * * *")
        };
        save(&h, job).unwrap();
    }
    h.world.jump(3_600);
    h.world.set_back(3_600);
    h.wait(30 * 60);
    assert_eq!(started(&h, "catches-up"), [Trigger::CatchUp], "today's");
    assert_eq!(started(&h, "lets-go"), [Trigger::Schedule]);
}

#[test]
fn a_run_that_waits_raises_the_alert_when_the_retry_before_it_cannot_start() {
    let mut h = shop_live("job-waits-behind-retry");
    let job = JobSpec {
        overlap: Overlap::Wait,
        timeout_minutes: 5,
        retries: 1,
        alert: true,
        catch_up: true,
        ..spec("export", "sleep 100000", "*/2 * * * *")
    };
    save(&h, job).unwrap();
    h.wait(4 * 60);
    assert!(data(&h).work.job("shop", "export").unwrap().waiting);
    let node = "local".to_owned();
    let close = Command::Nodes(nodes::Cmd::Close { node });
    h.world.engine.execute(&admin(), close).unwrap();
    // The run is stopped once it has taken five minutes.
    h.wait(3 * 60);
    let last = runs(&h, "export")[0].0.clone();
    assert!(matches!(last, RunState::Missed { .. }), "{last:?}");
    assert!(!data(&h).work.job("shop", "export").unwrap().waiting);
    let alert = &data(&h).alerts.alerts[0];
    assert_eq!(alert.key, "job-failed:shop/export");
}

#[test]
fn a_missed_run_that_waits_to_be_made_up_for_raises_no_alert() {
    let mut h = shop_live("job-missed-waits");
    let job = JobSpec {
        overlap: Overlap::Wait,
        timeout_minutes: 60,
        alert: true,
        catch_up: true,
        ..spec("export", "sleep 100000", "*/10 * * * *")
    };
    save(&h, job).unwrap();
    h.wait(130);
    let first = data(&h).work.runs[0].id;
    // Havn was not running when the next one was due; the run lived on.
    h.world.jump(12 * 60);
    let missed = &data(&h).work;
    assert!(matches!(missed.runs[0].state, RunState::Missed { .. }));
    assert!(missed.job("shop", "export").unwrap().waiting);
    assert!(data(&h).alerts.alerts.is_empty());

    send(&h, Cmd::StopRun { id: first }).unwrap();
    h.wait(2);
    assert_eq!(
        runs(&h, "export")[0],
        (RunState::Running, 1, Trigger::CatchUp)
    );
    assert!(data(&h).alerts.alerts.is_empty(), "it is made up for now");
}

#[test]
fn a_stopped_app_or_one_with_nothing_deployed_runs_nothing_and_says_so() {
    let mut h = Sim::start(&fresh_dir("job-not-deployed")).harness(Route::Apps);
    create(&mut h, "shop");
    save(&h, spec("ping", "true", "* * * * *")).unwrap();
    let refused = send(
        &h,
        Cmd::RunJob {
            app: "shop".into(),
            job: "ping".into(),
        },
    )
    .unwrap_err();
    assert_eq!(
        refused.message,
        "shop has nothing deployed, so there is no release to run it in."
    );
    h.wait(70);
    assert_eq!(
        runs(&h, "ping")[0].0,
        RunState::Skipped {
            why: "nothing is deployed yet".into()
        }
    );

    deploy(&mut h, "shop", V1);
    h.wait(10);
    h.world
        .engine
        .execute(
            &admin(),
            Command::Apps(apps::Cmd::Stop { app: "shop".into() }),
        )
        .unwrap();
    h.wait(120);
    let skipped = data(&h)
        .work
        .runs_of("shop", "ping")
        .next()
        .unwrap()
        .clone();
    assert_eq!(
        skipped.state,
        RunState::Skipped {
            why: "the app is stopped".into()
        }
    );
    assert!(
        skipped.times >= 2,
        "the same thing again is one entry that counts"
    );
    assert_eq!(one_off_containers(&h), 0);
}

#[test]
fn a_paused_job_does_not_run_and_resuming_does_not_make_up_for_it() {
    let mut h = shop_live("job-paused");
    save(&h, spec("tick", "true", "* * * * *")).unwrap();
    let paused = send(
        &h,
        Cmd::PauseJob {
            app: "shop".into(),
            job: "tick".into(),
            paused: true,
        },
    )
    .unwrap();
    assert_eq!(
        paused.note.as_deref(),
        Some("Paused tick. A run that is going now is not stopped.")
    );
    assert_eq!(data(&h).work.job("shop", "tick").unwrap().next, None);
    h.wait(180);
    assert!(runs(&h, "tick").is_empty());
    send(
        &h,
        Cmd::PauseJob {
            app: "shop".into(),
            job: "tick".into(),
            paused: false,
        },
    )
    .unwrap();
    h.wait(2);
    assert!(runs(&h, "tick").is_empty(), "nothing is made up");
    h.wait(60);
    assert_eq!(runs(&h, "tick").len(), 1);
}

#[test]
fn a_run_by_hand_says_who_and_a_deleted_job_keeps_its_runs() {
    let mut h = shop_live("job-by-hand");
    save(&h, spec("report", "echo done", "@daily")).unwrap();
    let started = send(
        &h,
        Cmd::RunJob {
            app: "shop".into(),
            job: "report".into(),
        },
    )
    .unwrap();
    assert_eq!(started.note.as_deref(), Some("Started report."));
    h.wait(2);
    let run = data(&h).work.runs[0].clone();
    assert_eq!(
        (run.trigger, run.by.as_str(), run.state),
        (Trigger::Manual, "admin", RunState::Succeeded)
    );
    send(
        &h,
        Cmd::DeleteJob {
            app: "shop".into(),
            job: "report".into(),
        },
    )
    .unwrap();
    assert_eq!(data(&h).work.runs_of("shop", "report").count(), 1);
    let gone = send(
        &h,
        Cmd::DeleteJob {
            app: "shop".into(),
            job: "report".into(),
        },
    )
    .unwrap_err();
    assert_eq!(
        gone.message,
        "shop has no job called report. It may already be deleted."
    );
}

#[test]
fn a_run_cut_off_by_a_restart_of_havn_says_so_and_one_that_survived_carries_on() {
    let mut h = shop_live("job-restart");
    save(&h, spec("long", "sleep 100000", "* * * * *")).unwrap();
    h.wait(62);
    assert_eq!(runs(&h, "long")[0].0, RunState::Running);

    // The runtime kept the container: the run goes on.
    let Harness { world, .. } = h;
    let mut h = world.restart(true).harness(jobs_of("shop"));
    h.wait(2);
    assert_eq!(runs(&h, "long")[0].0, RunState::Running);

    // The runtime lost it: the run is over, and says why.
    let Harness { world, .. } = h;
    let mut h = world.restart(false).harness(jobs_of("shop"));
    h.wait(2);
    assert_eq!(
        runs(&h, "long")[0].0,
        RunState::Stopped {
            by: "a restart of Havn".into()
        }
    );
}

// ---- catching up after Havn was not running ----

struct MovableClock(AtomicI64);

impl Clock for MovableClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_millis(self.0.load(Ordering::SeqCst))
    }
}

/// The engine on its own, so the clock can move while it is not running.
struct Bare {
    tokio: tokio::runtime::Runtime,
    clock: Arc<MovableClock>,
    mock: MockRuntime,
    engine: Engine,
}

impl Bare {
    fn start(dir: &Path, clock: Arc<MovableClock>, mock: MockRuntime) -> Self {
        let tokio = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let mut config = Config::new("local");
        config.data_dir = Some(dir.to_owned());
        config.stop_grace = Duration::ZERO;
        config.settle = Settle::Inline;
        let runtime: Arc<dyn ContainerRuntime> = Arc::new(mock.clone());
        let engine = tokio
            .block_on(Engine::start(runtime, clock.clone(), config))
            .unwrap();
        Self {
            tokio,
            clock,
            mock,
            engine,
        }
    }

    fn wait(&self, seconds: u64) {
        for _ in 0..seconds {
            self.clock.0.fetch_add(1_000, Ordering::SeqCst);
            self.tokio.block_on(self.engine.tick());
        }
    }

    fn send(&self, command: Command) -> Outcome {
        self.engine.execute(&admin(), command)
    }
}

#[test]
fn a_job_due_while_havn_was_not_running_is_missed_and_caught_up_once() {
    let dir = fresh_dir("job-downtime");
    let clock = Arc::new(MovableClock(AtomicI64::new(1_797_695_880_000)));
    let bare = Bare::start(&dir, clock.clone(), MockRuntime::default());
    bare.send(Command::Apps(apps::Cmd::Create {
        name: "shop".into(),
    }))
    .unwrap();
    let mut setup = Setup::new("shop");
    setup.source = Source::Image;
    setup.image = V1.into();
    bare.send(Command::Deploys(deploys::Cmd::Configure { setup }))
        .unwrap();
    bare.send(Command::Deploys(deploys::Cmd::Start {
        app: "shop".into(),
        source: format!("image {V1}"),
        anyway: false,
    }))
    .unwrap();
    bare.wait(10);
    for (name, catch_up) in [("catches-up", true), ("lets-go", false)] {
        bare.send(Command::Work(Cmd::SaveJob {
            app: "shop".into(),
            original: None,
            spec: JobSpec {
                catch_up,
                ..spec(name, "true", "*/10 * * * *")
            },
        }))
        .unwrap();
    }
    let mock = bare.mock.clone();
    drop(bare);

    // Havn is not running from 15:58 to 16:35: due at 16:00, 16:10, 16:20, 16:30.
    clock.0.fetch_add(37 * 60_000, Ordering::SeqCst);
    let bare = Bare::start(&dir, clock, mock);
    bare.wait(3);
    let data = bare.engine.snapshot().1;
    for name in ["catches-up", "lets-go"] {
        let missed = data
            .work
            .runs_of("shop", name)
            .find(|run| matches!(run.state, RunState::Missed { .. }))
            .unwrap_or_else(|| panic!("{name}: {:?}", data.work.runs));
        assert_eq!(missed.times, 4, "{name}");
        assert_eq!(
            missed.state,
            RunState::Missed {
                why: "Havn was not running when it was due".into()
            }
        );
    }
    let caught_up: Vec<_> = data
        .work
        .runs
        .iter()
        .filter(|run| run.trigger == Trigger::CatchUp)
        .map(|run| run.job.as_str())
        .collect();
    assert_eq!(
        caught_up,
        vec!["catches-up"],
        "made up for once, and only by the one that does"
    );
    let next = data.work.job("shop", "lets-go").unwrap().next.unwrap();
    assert_eq!(
        next.as_millis(),
        1_797_698_400_000,
        "16:40, as if nothing had happened"
    );
}

// ---- one-off commands ----

fn run_command(h: &mut Harness<Sim>, command: &str) {
    h.open(jobs_of("shop"))
        .type_into("Command", command)
        .press("Run")
        .wait(1);
}

fn output(h: &Harness<Sim>) -> Vec<String> {
    data(h).work.commands[0]
        .output
        .iter()
        .map(|line| line.text.clone())
        .collect()
}

#[test]
fn a_command_runs_once_and_prints_as_it_goes() {
    let mut h = shop_live("command-runs");
    run_command(&mut h, "echo one && echo two >&2");
    h.wait(2);
    assert_eq!(
        output(&h),
        vec![
            "Started a fresh container of v1 on local.",
            "$ echo one && echo two >&2",
            "one",
            "two",
            "Done.",
        ]
    );
    let command = data(&h).work.commands[0].clone();
    assert_eq!(command.state, RunState::Succeeded);
    assert!(command.output[3].is_error, "what went to stderr is marked");
    assert_eq!(one_off_containers(&h), 0);
    assert!(
        data(&h).work.logs.iter().all(|line| line.text != "one"),
        "a command's output is not kept with the logs"
    );
    let entry = &data(&h).audit[0];
    assert_eq!(
        (entry.action.as_str(), entry.who.as_str()),
        ("run_command", "admin")
    );
    assert!(problems(&h).is_empty(), "{}", problems(&h));
}

#[test]
fn ids_go_on_from_the_next_one_in_a_state_of_an_earlier_havn() {
    let mut h = shop_live("command-old-ids");
    run_command(&mut h, "echo one");
    h.wait(2);
    let before = data(&h).work.commands[0].id;

    // The counter was in the snapshot, and said which id came next.
    let Harness { world, .. } = h;
    let world = world.restart_with(|world| {
        let last = world["work"].as_object_mut().unwrap().remove("last_id");
        assert_eq!(last, Some(before.into()));
        world["data"]["work"]["next_id"] = (before + 1).into();
    });
    let mut h = world.harness(jobs_of("shop"));
    run_command(&mut h, "echo two");
    h.wait(2);
    assert_eq!(data(&h).work.commands[0].id, before + 1);
    assert!(output(&h).contains(&"two".to_owned()), "{:?}", output(&h));
}

#[test]
fn only_the_end_of_a_long_output_is_kept_and_the_page_says_so() {
    let mut h = shop_live("command-long");
    run_command(&mut h, "sleep 100000");
    let id = data(&h).work.commands[0].id;
    let runtime = runtime_id(&h, "havn.once", &format!("shop-command-{id}"));
    let print = |h: &Harness<Sim>, text: &str| {
        h.world
            .mock
            .write_log(&runtime, LogSource::Stdout, text)
            .unwrap();
    };
    for n in 0..2_500 {
        print(&h, &format!("row {n}"));
    }
    h.wait(4);
    let command = data(&h).work.commands[0].clone();
    assert_eq!(command.output.len(), 2_000);
    assert_eq!(command.output[1_999].text, "row 2499");
    // The two lines it began with went too.
    assert_eq!(command.dropped, 502);
    assert!(
        h.sees("Only the end of a long output is kept. Lines left out before this: 502."),
        "{}",
        h.text()
    );

    // Few lines, but very long ones.
    for _ in 0..4 {
        print(&h, &"x".repeat(100 << 10));
    }
    h.wait(1);
    let command = data(&h).work.commands[0].clone();
    assert_eq!((command.output.len(), command.dropped), (2, 2_504));
}

#[test]
fn a_command_that_fails_says_how_and_one_that_hangs_can_be_stopped() {
    let mut h = shop_live("command-fails");
    run_command(&mut h, "bin/check && exit 2");
    h.wait(2);
    assert_eq!(
        data(&h).work.commands[0].state,
        RunState::Failed { exit: 2 }
    );
    assert!(h.sees("The command exited with code 2."), "{}", h.text());

    run_command(&mut h, "sleep 900");
    h.wait(25);
    assert!(
        output(&h).contains(&"still running, 20 s in".to_owned()),
        "{:?}",
        output(&h)
    );
    assert_eq!(one_off_containers(&h), 1);
    let id = data(&h).work.commands[0].id;
    let stopped = send(&h, Cmd::StopCommand { id }).unwrap();
    assert_eq!(
        stopped.note.as_deref(),
        Some("Stopped. Whatever it had changed stays changed.")
    );
    h.wait(1);
    assert_eq!(
        data(&h).work.commands[0].state,
        RunState::Stopped { by: "admin".into() }
    );
    assert_eq!(one_off_containers(&h), 0, "its container is gone");
    let again = send(&h, Cmd::StopCommand { id }).unwrap_err();
    assert_eq!(again.message, "That command had already ended.");
}

#[test]
fn only_so_many_commands_run_at_once_and_one_left_running_is_stopped_after_an_hour() {
    let mut h = shop_live("command-limit");
    for _ in 0..3 {
        send(
            &h,
            Cmd::RunCommand {
                app: "shop".into(),
                command: "sleep 100000".into(),
            },
        )
        .unwrap();
    }
    let refused = send(
        &h,
        Cmd::RunCommand {
            app: "shop".into(),
            command: "true".into(),
        },
    )
    .unwrap_err();
    assert_eq!(
        refused.message,
        "3 commands are already running for shop, which is the most at once. Stop one or wait."
    );
    h.wait(3_601);
    let commands = data(&h).work.commands;
    assert!(
        commands
            .iter()
            .all(|command| command.state == RunState::TimedOut)
    );
    assert!(
        output(&h).contains(
            &"Stopped by Havn: a one-off command may run for an hour at most.".to_owned()
        )
    );
    assert_eq!(one_off_containers(&h), 0);
}

#[test]
fn a_command_needs_something_deployed_and_something_to_run() {
    let mut h = Sim::start(&fresh_dir("command-refused")).harness(Route::Apps);
    create(&mut h, "shop");
    let run = |command: &str| {
        send(
            &h,
            Cmd::RunCommand {
                app: "shop".into(),
                command: command.into(),
            },
        )
        .unwrap_err()
        .message
    };
    assert_eq!(run("   "), "Say what to run.");
    assert_eq!(
        run(&"x".repeat(501)),
        "That is too long for a command: 500 characters at most. Put it in a script."
    );
    // Characters are counted, not the bytes they take.
    for command in ["true".to_owned(), "ø".repeat(500)] {
        assert_eq!(
            run(&command),
            "shop has nothing deployed, so there is no release to run it in."
        );
    }
}

// ---- deploy set-up ----

#[test]
fn every_source_is_kept_and_a_compose_file_is_not_deployed() {
    let h = shop_live("setup");
    let mut setup = Setup::new("shop");
    setup.source = Source::Compose;
    setup.branch = "release candidate".into();
    let bad = h
        .world
        .engine
        .execute(
            &admin(),
            Command::Deploys(deploys::Cmd::Configure {
                setup: setup.clone(),
            }),
        )
        .unwrap_err();
    assert_eq!(bad.why, Why::Invalid);
    assert!(
        bad.message
            .starts_with("That is not a branch name Git accepts")
    );

    setup.branch = "main".into();
    let saved = h
        .world
        .engine
        .execute(
            &admin(),
            Command::Deploys(deploys::Cmd::Configure { setup }),
        )
        .unwrap();
    assert_eq!(
        saved.note.as_deref(),
        Some("Saved. It applies from the next deploy.")
    );
    assert_eq!(data(&h).work.setup("shop").source, Source::Compose);

    let refused = h
        .world
        .engine
        .execute(
            &admin(),
            Command::Deploys(deploys::Cmd::Start {
                app: "shop".into(),
                source: "compose.yaml".into(),
                anyway: false,
            }),
        )
        .unwrap_err();
    assert_eq!(
        (refused.why, refused.message.as_str()),
        (
            Why::Refused,
            "Havn cannot build from a compose file yet. Push the code, or deploy from a Git repository or an image built elsewhere."
        )
    );
    assert_eq!(
        data(&h).app("shop").unwrap().live,
        Some(1),
        "nothing changed"
    );
}

#[test]
fn the_log_and_job_pages_read_honestly() {
    let mut h = shop_live("pages");
    write(&h, "shop-web-r1-0", LogSource::Stdout, "GET / 200 3ms");
    save(&h, spec("tidy", "echo tidy", "* * * * *")).unwrap();
    run_command(&mut h, "echo hi");
    h.wait(62);
    for route in [logs_of("shop"), jobs_of("shop")] {
        h.open(route.clone());
        assert!(!h.frame().page.missing, "{}", route.path());
        assert!(
            problems(&h).is_empty(),
            "{}: {}",
            route.path(),
            problems(&h)
        );
    }
}
