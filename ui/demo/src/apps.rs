//! Apps: creating, scaling, restarting, stopping, and the reconciler that
//! keeps the containers in step with what is wanted.

use havn_ui_core::data::apps::{App, Cmd, Process};
use havn_ui_core::data::cluster::{ContainerState, Unplaced, reasons_text};
use havn_ui_core::data::deploys::DeployState;
use havn_ui_core::data::{Outcome, Receipt, Refusal, Why};
use havn_ui_core::format;

use crate::{START_SECS, STOP_SECS, World, config, deploys, market};

/// Seconds a container with a memory leak lives before it is killed.
pub const FLAKY_LIFE_SECS: i64 = 40;

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    match command {
        Cmd::Create { name } => {
            world.data.check_new_app(&name)?;
            let now = world.now();
            let mut app = App {
                name: name.clone(),
                created: now,
                processes: Vec::new(),
                releases: Vec::new(),
                live: None,
                stopped: false,
                maintenance: false,
                preview_of: None,
                windows: false,
            };
            app.ensure_web();
            world.data.apps.push(app);
            deploys::pushed(world, &name, None);
            let address = world.data.capabilities.push_address(&name);
            Ok(Receipt::note(format!(
                "Created {name}. It runs once you push its code to {}, or deploy an image.",
                address.unwrap_or_default()
            )))
        }
        Cmd::Install(install) => market::install(world, &install),
        Cmd::Scale {
            app,
            process,
            replicas,
        } => scale(world, &app, &process, replicas),
        Cmd::Restart { app, process } => {
            let ids = world.data.to_restart(world.app(&app)?, &process)?;
            let count = ids.len();
            for id in ids {
                if !world.restarts.contains(&id) {
                    world.restarts.push(id);
                }
            }
            Ok(Receipt::note(if count > 1 {
                format!("Restarting {process}: {count} replicas, one at a time.")
            } else {
                format!("Restarting {process}.")
            }))
        }
        Cmd::Rollback { app, to } => {
            world.app(&app)?.check_rollback(to)?;
            let id = deploys::start(world, &app, format!("rollback to v{to}"), Some(to))?;
            let note = world.data.known_deploy(id)?.rolling_back(to);
            Ok(Receipt::deploy(note, id))
        }
        Cmd::Stop { app } => {
            world.data.may_stop(world.app(&app)?)?;
            world.app_mut(&app)?.stopped = true;
            Ok(Receipt::note(format!(
                "Stopping {app}. Its releases, variables and domains are kept."
            )))
        }
        Cmd::Start { app } => {
            world.data.may_start(world.app(&app)?)?;
            world.app_mut(&app)?.stopped = false;
            Ok(Receipt::note(format!("Starting {app}.")))
        }
        Cmd::Maintenance { app, on } => {
            world.app_mut(&app)?.maintenance = on;
            Ok(Receipt::silent())
        }
        Cmd::Delete { app } => {
            world.app(&app)?;
            world.data.may_delete(&app)?;
            world.data.apps.retain(|a| a.name != app);
            world.data.deploys.retain(|deploy| deploy.app != app);
            world.flaky.retain(|(a, _)| *a != app);
            config::forget_deleted_apps(world);
            // Its containers are stopped by the reconciler, which finds
            // them without an app.
            Ok(Receipt::note(format!("Deleted {app}.")))
        }
    }
}

fn scale(world: &mut World, app: &str, process: &str, replicas: u32) -> Outcome {
    if world.data.active_deploy(app).is_some() {
        return Err(Refusal::new(
            Why::Conflict,
            format!("A deploy of {app} is running. Change replicas once it is done."),
        ));
    }
    let found = world.app(app)?;
    let current = found.check_scale(process, replicas)?;
    if replicas > current.replicas
        && let Err(reasons) = world.data.place(found, current)
    {
        return Err(Refusal::new(
            Why::NoRoom,
            format!(
                "No server has room for another {process} of {app} ({} each): {}. Nothing that runs was touched.",
                format::bytes(current.memory),
                reasons_text(&reasons)
            ),
        ));
    }
    if let Some(process) = world
        .app_mut(app)?
        .processes
        .iter_mut()
        .find(|p| p.name == process)
    {
        process.replicas = replicas;
    }
    Ok(Receipt::silent())
}

pub fn tick(world: &mut World) {
    let now = world.now();

    // Containers finish starting and finish stopping.
    let cluster = &mut world.data.cluster;
    for container in &mut cluster.containers {
        if container.state == ContainerState::Starting
            && (now.as_millis() - container.since.as_millis()) / 1_000 >= START_SECS
        {
            container.state = ContainerState::Running;
            container.since = now;
        }
    }
    cluster.containers.retain(|c| {
        !(c.state == ContainerState::Stopping
            && (now.as_millis() - c.since.as_millis()) / 1_000 >= STOP_SECS)
    });

    restart_next(world);

    // A leaking container is killed when it reaches its limit.
    let flaky = world.flaky.clone();
    for container in &mut world.data.cluster.containers {
        let leaks = flaky
            .iter()
            .any(|(app, process)| *app == container.app && *process == container.process);
        if leaks
            && container.state == ContainerState::Running
            && (now.as_millis() - container.since.as_millis()) / 1_000 >= FLAKY_LIFE_SECS
        {
            container.state = ContainerState::Starting;
            container.since = now;
            container.restarts += 1;
            container.restarted = Some(now);
            container.last_exit = Some(137);
        }
    }

    reconcile(world);
}

/// A rolling restart takes the next replica once the last is back.
fn restart_next(world: &mut World) {
    let now = world.now();
    let data = &mut *world.data;
    // One that is on its way out has nothing left to restart.
    world.restarts.retain(|id| {
        data.container(id)
            .is_some_and(|c| c.state != ContainerState::Stopping)
    });
    let Some(next) = world.restarts.first().and_then(|id| data.container(id)) else {
        return;
    };
    let busy = data
        .cluster
        .of_process(&next.app, &next.process)
        .any(|c| c.state == ContainerState::Starting);
    if busy {
        return;
    }
    let next = world.restarts.remove(0);
    let mut containers = data.cluster.containers.iter_mut();
    if let Some(container) = containers.find(|c| c.id == next) {
        container.volumes = data.config.volume_names(&container.app, &container.process);
        container.state = ContainerState::Starting;
        container.since = now;
    }
}

/// Starts what is wanted and missing, stops what is running and unwanted.
fn reconcile(world: &mut World) {
    world.data.cluster.unplaced.clear();

    // Containers whose app is gone.
    let orphans: Vec<String> = world
        .data
        .cluster
        .containers
        .iter()
        .filter(|c| world.data.app(&c.app).is_none())
        .map(|c| c.id.clone())
        .collect();
    for id in orphans {
        world.stop_container(&id);
    }

    let apps: Vec<App> = world.data.apps.clone();
    for app in &apps {
        // While a deploy runs, the deploy decides what starts and stops.
        if world
            .data
            .active_deploy(&app.name)
            .is_some_and(|deploy| deploy.state != DeployState::Queued)
        {
            continue;
        }
        let Some(live) = app.live else { continue };
        world.stop_containers(&app.name, |c| {
            app.stopped || c.release != live || app.process(&c.process).is_none()
        });
        if app.stopped {
            continue;
        }
        if is_locked(world, &app.name) {
            continue;
        }
        for process in &app.processes {
            settle(world, app, process, live);
        }
    }
}

/// Whether nothing of `app` may start yet: it locks its files
/// (`AppConfig::stop_first`), and containers that stop still have them.
pub(crate) fn is_locked(world: &World, app: &str) -> bool {
    let mut containers = world.data.cluster.of_app(app);
    world.data.config.stops_first(app)
        && containers.any(|container| container.state == ContainerState::Stopping)
}

fn settle(world: &mut World, app: &App, process: &Process, live: u32) {
    let mut have: Vec<(String, ContainerState)> = world
        .data
        .cluster
        .of_process(&app.name, &process.name)
        .filter(|c| c.release == live && c.state.is_wanted())
        // The replacement of one that leaves its server counts for it.
        .filter(|c| !world.data.nodes.is_moving(&c.id))
        .map(|c| (c.id.clone(), c.state))
        .collect();

    while (have.len() as u32) < process.replicas {
        match world.data.place(app, process) {
            Ok(node) => {
                let id = world.start_container(&app.name, process, live, &node);
                have.push((id, ContainerState::Starting));
            }
            Err(reasons) => {
                world.data.cluster.unplaced.push(Unplaced {
                    app: app.name.clone(),
                    process: process.name.clone(),
                    reasons,
                });
                break;
            }
        }
    }
    while (have.len() as u32) > process.replicas {
        // Let go of one that is not serving yet, if there is one.
        let pick = have
            .iter()
            .rposition(|(_, state)| *state == ContainerState::Starting)
            .unwrap_or(have.len() - 1);
        let (id, _) = have.remove(pick);
        world.stop_container(&id);
    }
}
