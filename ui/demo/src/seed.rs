//! The starting state of the simulated cluster: servers, apps, releases,
//! containers, and the deploys and audit entries of the hours before.

use havn_types::{ByteSize, Timestamp};
use havn_ui_core::clock::{self, Clock, Zone};
use havn_ui_core::data::apps::{App, Process, Release, ReleaseState};
use havn_ui_core::data::audit::{self, Via};
use havn_ui_core::data::cluster::{ContainerState, History, Node, NodeState, Os};
use havn_ui_core::data::deploys::scan::{Found, Scan};
use havn_ui_core::data::deploys::{Deploy, DeployState, LogEntry, Step, StepKind, StepProgress};
use havn_ui_core::data::session::Session;

use crate::World;
use crate::deploys::scan;

/// Saturday 19 December 2026, 15:58 in the Faroes (which is UTC in winter).
pub fn start() -> Timestamp {
    clock::utc(2026, 12, 19, 15, 58, 0)
}

pub fn session() -> Session {
    Session {
        name: "Tóra S.".to_owned(),
        initials: "TS".to_owned(),
        clock: Clock {
            zone: Zone::Faroe,
            twelve_hour: false,
        },
        joining: None,
    }
}

fn linux(name: &str, control_plane: bool, agent: &str, host_gib: u64, disk_used_gib: u64) -> Node {
    Node {
        name: name.to_owned(),
        os: Os::Linux {
            distro: "Debian 12".to_owned(),
            kernel: "6.1.0-28".to_owned(),
        },
        control_plane,
        agent_version: agent.to_owned(),
        state: NodeState::Ready,
        cores: 16,
        memory: ByteSize::gib(64),
        disk: ByteSize::gib(500),
        disk_used: ByteSize::gib(disk_used_gib),
        cpu: History::default(),
        host_memory: ByteSize::gib(host_gib),
        labels: vec!["region=tórshavn".to_owned()],
        builds: true,
    }
}

fn process(
    name: &str,
    command: &str,
    replicas: u32,
    cpu: f64,
    memory: ByteSize,
    web: bool,
) -> Process {
    Process {
        name: name.to_owned(),
        command: command.to_owned(),
        replicas,
        min: 1,
        max: 6,
        cpu,
        memory,
        web,
    }
}

/// The scan of `image` when it was deployed, at `at`.
fn scanned(image: &str, at: Timestamp) -> Option<Scan> {
    Some(Scan {
        image: image.to_owned(),
        at,
        result: Ok(Found::of(scan::usual())),
    })
}

/// Releases `first..=live`, newest first, with the newest live.
fn releases(world: &World, app: &str, live: u32, newest: (&str, &str, &str, u64)) -> Vec<Release> {
    let (note, source, by, seconds_ago) = newest;
    let image = |version: u32| format!("registry.havn.internal/{app}:v{version}");
    let mut list = vec![Release {
        version: live,
        image: image(live),
        source: source.to_owned(),
        by: by.to_owned(),
        at: world.ago(seconds_ago),
        note: note.to_owned(),
        state: ReleaseState::Live,
        scan: scanned(&image(live), world.ago(seconds_ago)),
        image_removed: false,
    }];
    let earlier = [
        "Dependency updates",
        "Fix a slow query",
        "Copy changes",
        "New health endpoint",
    ];
    for (index, version) in (1..live).rev().take(7).enumerate() {
        let days = (index as u64 + 1) * 3;
        let at = world.ago(seconds_ago + days * 86_400);
        list.push(Release {
            version,
            image: image(version),
            source: format!(
                "git {:07x}",
                (World::noise(app, u64::from(version)) * 268_435_455.0) as u32
            ),
            by: ["Marin J.", "Jógvan H.", "Anna P."][index % 3].to_owned(),
            at,
            note: earlier[index % earlier.len()].to_owned(),
            state: ReleaseState::Superseded,
            scan: scanned(&image(version), at),
            image_removed: false,
        });
    }
    list
}

struct Seeded<'a> {
    name: &'a str,
    live: u32,
    newest: (&'a str, &'a str, &'a str, u64),
    processes: Vec<Process>,
    /// The server each replica runs on, per process, in order.
    on: Vec<&'a str>,
    windows: bool,
}

fn add(world: &mut World, seeded: Seeded) {
    let app = App {
        name: seeded.name.to_owned(),
        created: world.ago(200 * 86_400),
        releases: releases(world, seeded.name, seeded.live, seeded.newest),
        processes: seeded.processes.clone(),
        live: Some(seeded.live),
        stopped: false,
        maintenance: false,
        preview_of: None,
        windows: seeded.windows,
    };
    world.data.apps.push(app);
    let mut nodes = seeded.on.iter().cycle();
    for process in &seeded.processes {
        for _ in 0..process.replicas {
            let node = nodes.next().copied().unwrap_or("tor-1");
            let id = world.start_container(seeded.name, process, seeded.live, node);
            let started = world.ago(seeded.newest.3);
            if let Some(container) = world
                .data
                .cluster
                .containers
                .iter_mut()
                .find(|c| c.id == id)
            {
                container.state = ContainerState::Running;
                container.started = started;
                container.since = started;
            }
        }
    }
}

fn finished(
    id: u32,
    app: &str,
    release: u32,
    source: &str,
    by: &str,
    started: Timestamp,
    failed: Option<(StepKind, &str)>,
) -> Deploy {
    let mut steps = Vec::new();
    let mut reached_failure = false;
    for kind in StepKind::ALL {
        let progress = match failed {
            _ if reached_failure => StepProgress::Skipped,
            Some((at, _)) if at == kind => {
                reached_failure = true;
                StepProgress::Failed
            }
            _ => StepProgress::Done,
        };
        steps.push(Step {
            kind,
            progress,
            started: Some(started),
            ended: Some(started),
            detail: match (progress, failed) {
                (StepProgress::Failed, Some((_, reason))) => reason.to_owned(),
                (StepProgress::Skipped, _) => "Not reached".to_owned(),
                _ => "Done".to_owned(),
            },
        });
    }
    Deploy {
        id,
        app: app.to_owned(),
        release,
        from: release.checked_sub(1),
        source: source.to_owned(),
        by: by.to_owned(),
        started,
        ended: Some(started.plus(std::time::Duration::from_secs(48))),
        state: match failed {
            Some((_, reason)) => DeployState::Failed {
                reason: reason.to_owned(),
            },
            None => DeployState::Succeeded,
        },
        steps,
        log: vec![LogEntry {
            at: started,
            step: failed.map_or(StepKind::StopOld, |(kind, _)| kind),
            text: failed.map_or("Release is live.".to_owned(), |(_, reason)| {
                reason.to_owned()
            }),
            is_error: failed.is_some(),
        }],
        traffic: if failed.is_some() { 0 } else { 100 },
        changes: vec!["Code: 3 commits".to_owned()],
        release_command: String::new(),
    }
}

pub fn base(world: &mut World) {
    world.data.cluster.name = "torshavn-prod".to_owned();
    world.data.cluster.nodes = vec![
        // tor-1 also carries Havn and the databases, so little of it is free.
        linux("tor-1", true, "0.9.2", 28, 262),
        linux("tor-2", false, "0.9.1", 8, 148),
        Node {
            name: "win-1".to_owned(),
            os: Os::Windows {
                version: "Windows Server 2022".to_owned(),
                build: "20348.2966".to_owned(),
            },
            control_plane: false,
            agent_version: "0.9.2".to_owned(),
            state: NodeState::Ready,
            cores: 8,
            memory: ByteSize::gib(32),
            disk: ByteSize::gib(256),
            disk_used: ByteSize::gib(162),
            cpu: History::default(),
            host_memory: ByteSize::gib(6),
            labels: vec!["os=windows".to_owned()],
            builds: false,
        },
    ];

    let mib = ByteSize::mib;
    add(
        world,
        Seeded {
            name: "booking-api",
            live: 14,
            // 14:02:53, the deploy the container charts mark.
            newest: (
                "Add the waitlist endpoint",
                "git 4f2c1a9",
                "Marin J.",
                6_907,
            ),
            processes: vec![
                process("web", "bin/server", 2, 0.5, mib(512), true),
                process("worker", "bin/worker", 1, 0.5, mib(256), false),
            ],
            on: vec!["tor-1", "tor-2", "tor-1"],
            windows: false,
        },
    );
    add(
        world,
        Seeded {
            name: "shop",
            live: 31,
            newest: ("Christmas banner", "git 9be0d42", "Marin J.", 26 * 3_600),
            processes: vec![process("web", "npm start", 3, 1.0, mib(768), true)],
            on: vec!["tor-1", "tor-2", "tor-2"],
            windows: false,
        },
    );
    add(
        world,
        Seeded {
            name: "reports",
            live: 12,
            newest: (
                "Year-end report templates",
                "git 71aa0c3",
                "Anna P.",
                3 * 86_400,
            ),
            // Needs a lot of memory: a second replica fits nowhere.
            processes: vec![process(
                "web",
                "python -m reports",
                1,
                2.0,
                ByteSize::gib(28),
                true,
            )],
            on: vec!["tor-2"],
            windows: false,
        },
    );
    add(
        world,
        Seeded {
            name: "intranet",
            live: 8,
            newest: (
                "Canteen menu page",
                "image intranet:8",
                "Jógvan H.",
                9 * 86_400,
            ),
            processes: vec![process("web", "w3wp.exe", 1, 1.0, ByteSize::gib(2), true)],
            on: vec!["win-1"],
            windows: true,
        },
    );
    add(
        world,
        Seeded {
            name: "crm-sync",
            live: 5,
            newest: (
                "Sync invoices nightly",
                "git c03f8e1",
                "Anna P.",
                12 * 86_400,
            ),
            processes: vec![process("worker", "bin/sync", 1, 0.25, mib(256), false)],
            on: vec!["tor-2"],
            windows: false,
        },
    );
    add(
        world,
        Seeded {
            name: "docs",
            live: 22,
            newest: (
                "Document the backup restore",
                "git 0d1e7ab",
                "Jógvan H.",
                2 * 86_400,
            ),
            processes: vec![process("web", "caddy run", 1, 0.25, mib(128), true)],
            on: vec!["tor-1"],
            windows: false,
        },
    );
    add(
        world,
        Seeded {
            name: "partner-portal",
            live: 1,
            // Nine minutes old: the advisor is still watching it.
            newest: ("First release", "git 2a6b9d0", "Marin J.", 9 * 60),
            processes: vec![process("web", "bin/server", 1, 0.5, mib(512), true)],
            on: vec!["tor-1"],
            windows: false,
        },
    );
    add(
        world,
        Seeded {
            name: "shop-pr-212",
            live: 1,
            newest: (
                "Preview of pull request 212",
                "git 55c1e09",
                "Marin J.",
                5 * 3_600,
            ),
            processes: vec![process("web", "npm start", 1, 0.5, mib(512), true)],
            on: vec!["tor-2"],
            windows: false,
        },
    );
    if let Ok(preview) = world.app_mut("shop-pr-212") {
        preview.preview_of = Some("shop".to_owned());
    }

    // An app someone stopped, and one that was created and never deployed.
    add(
        world,
        Seeded {
            name: "legacy-export",
            live: 3,
            newest: ("Last export format", "git 8f00b21", "Anna P.", 40 * 86_400),
            processes: vec![process("web", "bin/export", 1, 0.25, mib(256), true)],
            on: vec!["tor-1"],
            windows: false,
        },
    );
    if let Ok(stopped) = world.app_mut("legacy-export") {
        stopped.stopped = true;
    }
    world
        .data
        .cluster
        .containers
        .retain(|container| container.app != "legacy-export");
    let created = world.ago(2 * 86_400);
    let mut fresh = App {
        name: "status-page".to_owned(),
        created,
        processes: Vec::new(),
        releases: Vec::new(),
        live: None,
        stopped: false,
        maintenance: false,
        preview_of: None,
        windows: false,
    };
    fresh.ensure_web();
    world.data.apps.push(fresh);

    // The worker of booking-api keeps running out of memory.
    world
        .flaky
        .push(("booking-api".to_owned(), "worker".to_owned()));
    if let Some(worker) = world
        .data
        .cluster
        .containers
        .iter_mut()
        .find(|c| c.app == "booking-api" && c.process == "worker")
    {
        worker.restarts = 3;
        worker.last_exit = Some(137);
    }

    // What happened earlier today.
    let failure = "worker did not stay up: exited with code 1 three times in 30 s";
    world.data.deploys = vec![
        finished(
            41,
            "booking-api",
            14,
            "git main 4f2c1a9",
            "Marin J.",
            world.ago(6_955),
            None,
        ),
        finished(
            40,
            "crm-sync",
            6,
            "git main e41b7c2",
            "Anna P.",
            world.ago(2 * 3_600),
            Some((StepKind::HealthCheck, failure)),
        ),
        finished(
            39,
            "partner-portal",
            1,
            "git main 2a6b9d0",
            "Marin J.",
            world.ago(9 * 60 + 50),
            None,
        ),
        finished(
            38,
            "shop",
            31,
            "git main 9be0d42",
            "Marin J.",
            world.ago(26 * 3_600 + 50),
            None,
        ),
    ];
    let scanned_at = world.ago(2 * 3_600);
    if let Ok(crm) = world.app_mut("crm-sync") {
        let at = crm.created;
        let image = "registry.havn.internal/crm-sync:v6";
        crm.releases.insert(
            0,
            Release {
                version: 6,
                image: image.to_owned(),
                source: "git e41b7c2".to_owned(),
                by: "Anna P.".to_owned(),
                at,
                note: "Retry failed invoices".to_owned(),
                state: ReleaseState::Failed,
                scan: scanned(image, scanned_at),
                image_removed: false,
            },
        );
    }
    if let Some(release) = world
        .data
        .apps
        .iter_mut()
        .find(|a| a.name == "crm-sync")
        .and_then(|a| a.releases.first_mut())
    {
        release.at = start().minus(std::time::Duration::from_secs(2 * 3_600));
    }

    for (seconds_ago, who, via, action, target, result) in [
        (
            6_907,
            "Marin J.",
            Via::GitPush,
            "deploy",
            "booking-api, git main 4f2c1a9",
            audit::Result::Succeeded,
        ),
        (
            2 * 3_600,
            "Anna P.",
            Via::GitPush,
            "deploy",
            "crm-sync, git main e41b7c2",
            audit::Result::Failed(failure.to_owned()),
        ),
        (
            3 * 3_600,
            "ops-agent",
            Via::Agent,
            "delete_app",
            "legacy-export",
            audit::Result::Waiting,
        ),
        (
            5 * 3_600,
            "Jógvan H.",
            Via::Cli,
            "scale_process",
            "shop / web to 3",
            audit::Result::Succeeded,
        ),
        (
            26 * 3_600,
            "Marin J.",
            Via::GitPush,
            "deploy",
            "shop, git main 9be0d42",
            audit::Result::Succeeded,
        ),
    ]
    .into_iter()
    .rev()
    {
        let at = world.ago(seconds_ago);
        world.audit_as(who, via, action, target, result, "");
        if let Some(entry) = world.data.audit.first_mut() {
            entry.at = at;
        }
    }
}

pub fn first_run(world: &mut World) {
    world.data.cluster.name = "havn".to_owned();
    world.data.cluster.nodes = vec![linux("tor-1", true, "0.9.2", 2, 9)];
}
