//! What a server is: its hardware, disks, sensors and programs, from what
//! the host and the container engine say.

use havn_types::{ByteSize, Timestamp};
use havn_ui_contract::data::cluster::Node;
use havn_ui_contract::data::nodes::{Detail, Disk, HostProcess, Temperature};
use havn_ui_contract::format;

use super::detail_mut;
use crate::host::{HostReport, HostSurvey};
use crate::world::World;

pub(super) fn nothing_known(node: &Node, now: Timestamp) -> Detail {
    Detail {
        node: node.name.clone(),
        hardware: Vec::new(),
        booted: now,
        cores: Vec::new(),
        temperatures: Vec::new(),
        services: Vec::new(),
        processes: Vec::new(),
        disks: Vec::new(),
        leftovers: Vec::new(),
        volumes: Vec::new(),
        fills_per_day: ByteSize(0),
        updates: None,
        moves: Vec::new(),
        log: Vec::new(),
    }
}

/// Fills the server's details from what the host and the engine said. A
/// silent server keeps what it said last.
pub(super) fn describe(world: &mut World, node: &Node, report: &HostReport) {
    if !node.state.is_reporting() {
        return;
    }
    let engine = world.nodes.about(&node.name).host.as_ref();
    let engine = engine.map(|engine| format!("{} {}", engine.engine, engine.engine_version));
    let Some(detail) = detail_mut(world, &node.name) else {
        return;
    };
    if let Some(load) = &report.load {
        detail.cores.clone_from(&load.cores);
    }
    let Some(host) = &report.survey else {
        return;
    };
    detail.hardware = hardware(node, host, engine);
    if let Some(booted) = host.booted {
        detail.booted = booted;
    }
    detail.temperatures = host
        .sensors
        .iter()
        .map(|sensor| Temperature {
            sensor: sensor.label.clone(),
            celsius: sensor.celsius,
            limit: sensor.critical,
        })
        .collect();
    detail.processes = host
        .processes
        .iter()
        .map(|process| HostProcess {
            pid: process.pid,
            name: process.name.clone(),
            user: process.user.clone(),
            what: process.command.clone(),
            cpu: process.cpu,
            memory: process.memory,
            since: process.since,
        })
        .collect();
    detail.disks = host
        .disks
        .iter()
        .enumerate()
        .map(|(index, disk)| Disk {
            mount: disk.mount.clone(),
            what: if Some(index) == host.main_disk {
                format!("{}; images, containers and volumes", disk.what)
            } else {
                disk.what.clone()
            },
            size: disk.size,
            used: disk.used,
        })
        .collect();
}

fn hardware(node: &Node, host: &HostSurvey, engine: Option<String>) -> Vec<(String, String)> {
    let mut lines = Vec::new();
    if let Some(processor) = &host.processor {
        lines.push(("Processor".to_owned(), processor.clone()));
    }
    lines.push((
        "Memory".to_owned(),
        format!("{} for containers", format::bytes(node.memory)),
    ));
    lines.push((
        "System".to_owned(),
        if host.windows {
            format!("{}, build {}", host.system, host.kernel)
        } else {
            format!("{}, kernel {}", host.system, host.kernel)
        },
    ));
    if let Some(engine) = engine {
        lines.push(("Container engine".to_owned(), engine));
    }
    lines.push(("Havn agent".to_owned(), node.agent_version.clone()));
    lines.push((
        "System services".to_owned(),
        "Not read: this version of Havn does not look at the operating system's services."
            .to_owned(),
    ));
    lines.push((
        "Updates".to_owned(),
        "Not read: this version of Havn does not check for operating-system updates.".to_owned(),
    ));
    if host.sensors.is_empty() {
        lines.push((
            "Temperatures".to_owned(),
            "No sensor here states its limit, so none is shown.".to_owned(),
        ));
    }
    lines
}
