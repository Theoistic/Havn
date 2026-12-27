//! What the simulated servers are made of and run beside their containers.

use std::time::Duration;

use havn_types::{ByteSize, Timestamp};
use havn_ui_core::data::cluster::{Node, Os};
use havn_ui_core::data::nodes::{
    Detail, Disk, Happened, HostProcess, JoinToken, Junk, Leftover, Service, ServiceState,
    Temperature, Updates, Volume,
};
use havn_ui_core::format;

use super::{detail_mut, refresh};
use crate::World;

const GIB: f64 = 1_073_741_824.0;

fn gib(amount: f64) -> ByteSize {
    ByteSize((amount * GIB) as u64)
}

fn days(count: u64) -> u64 {
    count * 86_400
}

pub fn seed(world: &mut World) {
    world.data.nodes.join = Some(new_token(world));
    for node in world.data.cluster.nodes.clone() {
        let detail = detail_for(world, &node);
        world.data.nodes.details.push(detail);
    }
    let now = world.now();
    let yesterday_morning = world.ago(days(1) + 9 * 3_600 + 33 * 60);
    let long_ago = world.ago(days(330));

    if let Some(tor1) = detail_mut(world, "tor-1") {
        tor1.booted = Timestamp::from_millis(now.as_millis() - 9 * 86_400_000);
        tor1.fills_per_day = gib(0.6);
        // A copy job somebody started by hand and forgot.
        tor1.processes.push(HostProcess {
            pid: 48_211,
            name: "rsync".to_owned(),
            user: "root".to_owned(),
            what: "/usr/bin/rsync -a /var/lib/havn/backups/ backup@nas:/srv/havn/".to_owned(),
            cpu: 0.0,
            memory: ByteSize::mib(180),
            since: Timestamp::from_millis(now.as_millis() - (3 * 3_600 + 17 * 60) * 1_000),
        });
        tor1.volumes.push(Volume {
            name: "pg-archive-2023".to_owned(),
            size: Some(ByteSize::gib(48)),
            last_used: long_ago,
            what: "Left behind when the database pg-archive was deleted".to_owned(),
        });
        set_leftovers(tor1, 21.0, 14.0, 0.3);
    }
    if let Some(tor2) = detail_mut(world, "tor-2") {
        tor2.fills_per_day = gib(0.3);
        set_leftovers(tor2, 9.0, 6.0, 0.2);
        if let Some(service) = tor2
            .services
            .iter_mut()
            .find(|service| service.name == "unattended-upgrades")
        {
            service.state = ServiceState::Failed(
                "exited with code 100: could not get the lock /var/lib/dpkg/lock".to_owned(),
            );
            service.since = yesterday_morning;
        }
    }
    if let Some(win1) = detail_mut(world, "win-1") {
        // 94 GiB free at 4.1 GiB a day: full in about 23 days.
        win1.fills_per_day = gib(4.1);
        set_leftovers(win1, 38.0, 0.0, 0.4);
        win1.updates = Some(Updates {
            waiting: 3,
            window: "Saturday 02:00 to 04:00".to_owned(),
        });
        win1.volumes.push(Volume {
            name: "intranet-uploads-old".to_owned(),
            size: Some(gib(6.1)),
            last_used: Timestamp::from_millis(now.as_millis() - 70 * 86_400_000),
            what: "Not mounted by any container since intranet v6".to_owned(),
        });
    }
    world.data.nodes.join = Some(new_token(world));
    refresh(world);
}

fn set_leftovers(detail: &mut Detail, images: f64, cache: f64, stopped: f64) {
    let split = |total: f64, names: &[&str]| -> Vec<(String, ByteSize)> {
        if total <= 0.0 {
            return Vec::new();
        }
        // Uneven on purpose: a few big ones and a tail. The last takes what
        // is left, so the sizes add up to the total exactly.
        let weights: Vec<f64> = (0..names.len())
            .map(|index| 1.0 / (index as f64 + 1.5))
            .collect();
        let sum: f64 = weights.iter().sum();
        let mut left = gib(total).bytes();
        let mut items = Vec::new();
        for (index, (name, weight)) in names.iter().zip(weights).enumerate() {
            let size = if index + 1 == names.len() {
                left
            } else {
                gib(total * weight / sum).bytes().min(left)
            };
            left -= size;
            items.push(((*name).to_owned(), ByteSize(size)));
        }
        items
    };
    let node = detail.node.clone();
    let images_of: &[&str] = if node.starts_with("win") {
        &[
            "intranet:7",
            "intranet:6",
            "intranet:5",
            "intranet:4",
            "mcr.microsoft.com/windows/servercore:ltsc2022 (old digest)",
        ]
    } else {
        &[
            "shop:v26",
            "shop:v25",
            "booking-api:v9",
            "booking-api:v8",
            "reports:v7",
            "docs:v17",
        ]
    };
    detail.leftovers = vec![
        Leftover {
            kind: Junk::Images,
            items: split(images, images_of),
        },
        Leftover {
            kind: Junk::BuildCache,
            items: split(
                cache,
                &[
                    "layers of shop builds",
                    "layers of booking-api builds",
                    "package downloads",
                ],
            ),
        },
        Leftover {
            kind: Junk::Stopped,
            items: split(
                stopped,
                &[
                    "shop-web-r30-1 (exited 2 d ago)",
                    "crm-sync-worker-r6-0 (exited 2 h ago)",
                ],
            ),
        },
    ];
}

/// What a server of this kind looks like when nothing special is known.
pub(super) fn detail_for(world: &World, node: &Node) -> Detail {
    let up_since = world.ago(days(31));
    let service = |name: &str, what: &str| Service {
        name: name.to_owned(),
        what: what.to_owned(),
        state: ServiceState::Running,
        since: up_since,
    };
    let process = |pid: u32, name: &str, user: &str, what: &str, mib: u64| HostProcess {
        pid,
        name: name.to_owned(),
        user: user.to_owned(),
        what: what.to_owned(),
        cpu: 0.0,
        memory: ByteSize::mib(mib),
        since: up_since,
    };
    let hardware = |pairs: &[(&str, String)]| {
        pairs
            .iter()
            .map(|(what, value)| ((*what).to_owned(), value.clone()))
            .collect()
    };
    let system_gib = 60.min(node.disk.bytes() / GIB as u64 / 4);
    let system_used = 21.min(system_gib);

    let mut detail = Detail {
        node: node.name.clone(),
        hardware: Vec::new(),
        booted: up_since,
        cores: vec![0.0; node.cores as usize],
        temperatures: Vec::new(),
        services: Vec::new(),
        processes: Vec::new(),
        disks: Vec::new(),
        leftovers: Vec::new(),
        volumes: Vec::new(),
        fills_per_day: gib(0.2),
        updates: None,
        moves: Vec::new(),
        log: vec![Happened {
            at: up_since,
            text: "Started.".to_owned(),
        }],
    };
    set_leftovers(&mut detail, 4.0, if node.builds { 2.0 } else { 0.0 }, 0.1);

    match &node.os {
        Os::Linux { distro, kernel } => {
            detail.hardware = hardware(&[
                ("Model", "Supermicro SYS-510P-WTR".to_owned()),
                ("Processor", format!("AMD EPYC 7313P, {} cores", node.cores)),
                ("Memory", format!("{}, ECC", format::bytes(node.memory))),
                ("Disks", "2 × NVMe, mirrored".to_owned()),
                ("Network", "2 × 10 GbE, bonded".to_owned()),
                ("System", format!("{distro}, kernel {kernel}")),
                ("Container engine", "Docker Engine 27.3.1".to_owned()),
                ("Havn agent", node.agent_version.clone()),
            ]);
            let sensors = [
                ("Processor", 58.0, 95.0),
                ("Mainboard", 39.0, 80.0),
                ("NVMe 1", 44.0, 70.0),
                ("NVMe 2", 46.0, 70.0),
                ("Air coming in", 23.0, 40.0),
            ];
            detail.temperatures = sensors
                .into_iter()
                .map(|(sensor, celsius, limit)| Temperature {
                    sensor: sensor.to_owned(),
                    celsius: celsius
                        + (World::noise(&node.name, sensor.len() as u64) * 4.0).round(),
                    limit,
                })
                .collect();
            detail.services = vec![
                service("docker", "Runs the containers"),
                service("havn-agent", "Reports to Havn and carries out what it asks"),
                service("chronyd", "Keeps the clock right"),
                service("sshd", "Remote sign-in for people"),
                service("unattended-upgrades", "Installs security updates"),
            ];
            detail.processes = vec![
                process(1_204, "dockerd", "root", "/usr/bin/dockerd -H fd://", 410),
                process(1_188, "containerd", "root", "/usr/bin/containerd", 96),
                process(1_322, "havn-agent", "havn", "/usr/local/bin/havn agent", 64),
                process(
                    402,
                    "systemd-journald",
                    "root",
                    "Collects the system's own log",
                    210,
                ),
            ];
            if node.control_plane {
                detail.services.insert(
                    0,
                    service("havn", "Havn itself: the web UI, the API and the scheduler"),
                );
                detail.processes.push(process(
                    1_301,
                    "havn",
                    "havn",
                    "/usr/local/bin/havn server",
                    1_240,
                ));
                detail.processes.push(process(
                    2_077,
                    "postgres",
                    "postgres",
                    "The managed databases: see Databases",
                    21_800,
                ));
            }
            detail.disks = vec![
                Disk {
                    mount: "/".to_owned(),
                    what: "The system".to_owned(),
                    size: ByteSize::gib(system_gib),
                    used: ByteSize::gib(system_used),
                },
                Disk {
                    mount: "/var/lib/docker".to_owned(),
                    what: "Images, containers and volumes".to_owned(),
                    size: ByteSize(
                        node.disk
                            .bytes()
                            .saturating_sub(ByteSize::gib(system_gib).bytes()),
                    ),
                    used: ByteSize(
                        node.disk_used
                            .bytes()
                            .saturating_sub(ByteSize::gib(system_used).bytes()),
                    ),
                },
            ];
        }
        Os::Windows { version, build } => {
            detail.hardware = hardware(&[
                ("Model", "Dell PowerEdge R450".to_owned()),
                (
                    "Processor",
                    format!("Intel Xeon Silver 4309Y, {} cores", node.cores),
                ),
                ("Memory", format!("{}, ECC", format::bytes(node.memory))),
                ("Disks", "2 × SSD, mirrored".to_owned()),
                ("Network", "2 × 1 GbE".to_owned()),
                ("System", format!("{version}, build {build}")),
                (
                    "Container engine",
                    "Docker Engine 27.3.1, Windows containers".to_owned(),
                ),
                (
                    "Base images",
                    format!(
                        "Must be built for build {}",
                        build.split('.').next().unwrap_or(build)
                    ),
                ),
                ("Havn agent", node.agent_version.clone()),
            ]);
            detail.services = vec![
                service("docker", "Docker Engine: runs the containers"),
                service("HavnAgent", "Reports to Havn and carries out what it asks"),
                service("WinDefend", "Microsoft Defender Antivirus"),
                service("W32Time", "Keeps the clock right"),
                service("wuauserv", "Windows Update"),
                service("TermService", "Remote Desktop for people"),
            ];
            detail.processes = vec![
                process(
                    3_412,
                    "dockerd.exe",
                    "SYSTEM",
                    "C:\\Program Files\\Docker\\dockerd.exe --run-service",
                    380,
                ),
                process(
                    3_660,
                    "HavnAgent.exe",
                    "SYSTEM",
                    "C:\\Program Files\\Havn\\HavnAgent.exe",
                    71,
                ),
                process(
                    2_904,
                    "MsMpEng.exe",
                    "SYSTEM",
                    "Microsoft Defender: scans files as they change",
                    395,
                ),
                process(4, "System", "SYSTEM", "The Windows kernel", 140),
            ];
            detail.disks = vec![Disk {
                mount: "C:".to_owned(),
                what: "The system, images, containers and volumes".to_owned(),
                size: node.disk,
                used: node.disk_used,
            }];
        }
    }
    detail
}

pub(super) fn new_token(world: &World) -> JoinToken {
    let moment = world.now().as_millis() as u64;
    let piece = |salt: &str| format!("{:05x}", (World::noise(salt, moment) * 1_048_575.0) as u64);
    let address = world
        .data
        .cluster
        .nodes
        .iter()
        .find(|node| node.control_plane)
        .map_or("https://havn.example.com".to_owned(), |node| {
            format!("https://{}.example.com", node.name)
        });
    JoinToken {
        token: format!("hvn-join-{}-{}-{}", piece("a"), piece("b"), piece("c")),
        expires: world.now().plus(Duration::from_secs(days(1))),
        address,
    }
}
