//! What the seeded installation starts out with: a little log history, how
//! each app is deployed, its jobs and what they did earlier.

use std::time::Duration;

use havn_ui_core::clock::Zone;
use havn_ui_core::data::deploys::{Setup, Source};
use havn_ui_core::data::work::{Job, JobSpec, OneOff, OutputLine, Overlap, Run, RunState, Trigger};

use super::{EPOCH, Fate, logs, next_id};
use crate::World;

struct Seeded<'a> {
    app: &'a str,
    name: &'a str,
    command: &'a str,
    cron: &'a str,
    overlap: Overlap,
    timeout_minutes: u32,
    retries: u32,
    catch_up: bool,
    by: &'a str,
}

pub fn seed(world: &mut World) {
    let now = world.now();

    // A little history, so the log page has something on it at once.
    for back in (1..=24_u64).rev() {
        logs::write_all(world, EPOCH - back, now.minus(Duration::from_secs(back)));
    }

    let setup = |app: &str, source: Source, edit: fn(&mut Setup)| {
        let mut setup = Setup::new(app);
        setup.source = source;
        edit(&mut setup);
        setup
    };
    world.data.work.deploy_setups = vec![
        setup("shop", Source::Repository, |s| {
            s.repository = "https://github.com/acme/shop".to_owned()
        }),
        setup("docs", Source::Repository, |s| {
            s.repository = "https://github.com/acme/docs".to_owned();
            s.on_push = false;
        }),
        setup("intranet", Source::Image, |s| {
            s.image = "ghcr.io/acme/intranet:8".to_owned()
        }),
        setup("legacy-export", Source::Image, |s| {
            s.image = "ghcr.io/acme/legacy-export:latest".to_owned()
        }),
        setup("crm-sync", Source::Compose, |s| {
            s.compose_file = "deploy/compose.yaml".to_owned()
        }),
    ];

    for seeded in [
        Seeded {
            app: "booking-api",
            name: "send-reminders",
            command: "bin/rake reminders:send",
            cron: "*/15 * * * *",
            overlap: Overlap::Skip,
            timeout_minutes: 10,
            retries: 1,
            catch_up: false,
            by: "Marin J.",
        },
        Seeded {
            app: "booking-api",
            name: "nightly-export",
            command: "bin/export --yesterday",
            cron: "0 3 * * *",
            overlap: Overlap::Skip,
            timeout_minutes: 30,
            retries: 1,
            catch_up: true,
            by: "Marin J.",
        },
        // Takes seven minutes and is due every five: it overlaps itself.
        Seeded {
            app: "shop",
            name: "rebuild-search",
            command: "bin/reindex",
            cron: "*/5 * * * *",
            overlap: Overlap::Skip,
            timeout_minutes: 15,
            retries: 0,
            catch_up: false,
            by: "Marin J.",
        },
        Seeded {
            app: "reports",
            name: "month-end",
            command: "python -m reports.close",
            cron: "0 6 1 * *",
            overlap: Overlap::Wait,
            timeout_minutes: 120,
            retries: 0,
            catch_up: true,
            by: "Anna P.",
        },
        Seeded {
            app: "intranet",
            name: "sync-directory",
            command: "sync.exe --all",
            cron: "0 * * * *",
            overlap: Overlap::Skip,
            timeout_minutes: 20,
            retries: 2,
            catch_up: true,
            by: "Jógvan H.",
        },
        Seeded {
            app: "crm-sync",
            name: "sync-invoices",
            command: "bin/sync --invoices",
            cron: "30 2 * * *",
            overlap: Overlap::Wait,
            timeout_minutes: 60,
            retries: 3,
            catch_up: true,
            by: "Anna P.",
        },
        Seeded {
            app: "legacy-export",
            name: "weekly-dump",
            command: "bin/dump",
            cron: "0 4 * * 0",
            overlap: Overlap::Skip,
            timeout_minutes: 60,
            retries: 0,
            catch_up: false,
            by: "Anna P.",
        },
    ] {
        let mut job = Job {
            app: seeded.app.to_owned(),
            spec: JobSpec {
                name: seeded.name.to_owned(),
                command: seeded.command.to_owned(),
                cron: seeded.cron.to_owned(),
                zone: Zone::Faroe,
                overlap: seeded.overlap,
                timeout_minutes: seeded.timeout_minutes,
                retries: seeded.retries,
                alert: true,
                catch_up: seeded.catch_up,
            },
            paused: seeded.name == "month-end",
            by: seeded.by.to_owned(),
            changed: world.ago(20 * 86_400),
            first_run: 1,
            next: None,
            served: None,
            owed: false,
            waiting: false,
        };
        job.schedule_next(now);
        world.data.work.jobs.push(job);
    }

    // What the jobs did earlier.
    let mut past = |app: &str,
                    job: &str,
                    command: &str,
                    ago: u64,
                    took: u64,
                    state: RunState,
                    attempt: u32,
                    node: &str| {
        let id = next_id(world);
        let started = world.ago(ago);
        let going = state.is_running();
        if going {
            let fate = Fate {
                takes_secs: took as i64,
                ends_with: 0,
            };
            world.work.fates.insert(id, fate);
        }
        world.data.work.runs.push(Run {
            id,
            app: app.to_owned(),
            job: job.to_owned(),
            command: command.to_owned(),
            trigger: if attempt > 1 {
                Trigger::Retry
            } else {
                Trigger::Schedule
            },
            by: String::new(),
            started,
            ended: (!going).then(|| started.plus(Duration::from_secs(took))),
            state,
            attempt,
            node: node.to_owned(),
            times: 1,
        });
    };
    // 15:55, still going at 15:58: it will be skipped when 16:00 comes.
    past(
        "shop",
        "rebuild-search",
        "bin/reindex",
        180,
        420,
        RunState::Running,
        1,
        "tor-2",
    );
    past(
        "shop",
        "rebuild-search",
        "bin/reindex",
        780,
        418,
        RunState::Succeeded,
        1,
        "tor-1",
    );
    past(
        "booking-api",
        "send-reminders",
        "bin/rake reminders:send",
        780,
        38,
        RunState::Succeeded,
        1,
        "tor-1",
    );
    past(
        "booking-api",
        "send-reminders",
        "bin/rake reminders:send",
        1_680,
        41,
        RunState::Succeeded,
        1,
        "tor-2",
    );
    // Last night at 03:00: failed, tried again, failed for good.
    past(
        "booking-api",
        "nightly-export",
        "bin/export --yesterday",
        46_668,
        12,
        RunState::Failed { exit: 1 },
        2,
        "tor-1",
    );
    past(
        "booking-api",
        "nightly-export",
        "bin/export --yesterday",
        46_680,
        12,
        RunState::Failed { exit: 1 },
        1,
        "tor-1",
    );
    past(
        "intranet",
        "sync-directory",
        "sync.exe --all",
        3_480,
        95,
        RunState::Succeeded,
        1,
        "win-1",
    );
    past(
        "crm-sync",
        "sync-invoices",
        "bin/sync --invoices",
        48_480,
        610,
        RunState::Succeeded,
        1,
        "tor-2",
    );

    world
        .data
        .work
        .runs
        .sort_by_key(|run| std::cmp::Reverse(run.started.as_millis()));

    let id = next_id(world);
    let said = |ago: u64, text: &str| OutputLine {
        at: world.ago(ago),
        text: text.to_owned(),
        is_error: false,
    };
    let status = OneOff {
        id,
        app: "booking-api".to_owned(),
        command: "bin/rails db:migrate:status".to_owned(),
        by: "Marin J.".to_owned(),
        by_token: false,
        release: 14,
        node: "tor-1".to_owned(),
        started: world.ago(6_780),
        ended: Some(world.ago(6_775)),
        state: RunState::Succeeded,
        output: vec![
            said(6_780, "Started a fresh container of v14 on tor-1."),
            said(6_779, "$ bin/rails db:migrate:status"),
            said(6_776, "   up     20261203101500  Add availability index"),
            said(6_776, "   up     20261219135900  Add waitlist"),
            said(6_775, "Done."),
        ],
        dropped: 0,
        withheld: false,
    };
    world.data.work.commands.push(status);
}
