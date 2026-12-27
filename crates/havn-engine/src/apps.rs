//! Apps: creating, scaling, restarting, stopping, and the reconciler that
//! keeps the containers in step with what is wanted.
//!
//! Ported from `ui/demo/src/apps.rs`; the refusals are the simulation's.
//! What differs: containers really start and stop (through ops), a crashed
//! container is started again after a pause, and maintenance mode is shown
//! by the reverse proxy, so it is refused while the proxy is off.

use havn_ui_contract::data::apps::{App, Cmd, Process};
use havn_ui_contract::data::cluster::{ContainerState, Unplaced, reasons_text};
use havn_ui_contract::data::deploys::{DeployState, Setup, Source};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};
use havn_ui_contract::format;

use crate::world::{Place, World};
use crate::{config, deploys};

/// Seconds a crashed container waits before it is started again.
pub const RESTART_PAUSE_SECS: i64 = 5;

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    match command {
        Cmd::Create { name } => create(world, name),
        Cmd::Install(install) => crate::market::install(world, &install),
        Cmd::Scale {
            app,
            process,
            replicas,
        } => scale(world, &app, &process, replicas),
        Cmd::Restart { app, process } => restart(world, &app, &process),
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
                "Stopping {app}. Its releases are kept."
            )))
        }
        Cmd::Start { app } => {
            world.data.may_start(world.app(&app)?)?;
            world.app_mut(&app)?.stopped = false;
            Ok(Receipt::note(format!("Starting {app}.")))
        }
        Cmd::Maintenance { app, on } => {
            world.app(&app)?;
            if !world.setting.proxy {
                return Err(Refusal::new(
                    Why::Refused,
                    "Maintenance pages are shown by the reverse proxy, which is off on this server (havn server --proxy turns it on). Nothing was changed.",
                ));
            }
            world.app_mut(&app)?.maintenance = on;
            Ok(Receipt::note(if on {
                format!("{app} shows its maintenance page. Its containers keep running.")
            } else {
                format!("{app} serves its visitors again.")
            }))
        }
        Cmd::Delete { app } => {
            world.app(&app)?;
            world.data.may_delete(&app)?;
            crate::builds::forget(world, &app)?;
            // At once: an app made anew under this name starts with nothing
            // of this one.
            world.stop_containers(&app, |_| true);
            world.data.apps.retain(|a| a.name != app);
            deploys::forget(world, &app);
            config::forget_deleted_apps(world);
            world
                .data
                .work
                .deploy_setups
                .retain(|setup| setup.app != app);
            Ok(Receipt::note(format!("Deleted {app}.")))
        }
    }
}

fn create(world: &mut World, name: String) -> Outcome {
    world.data.check_new_app(&name)?;
    // What was pushed to an earlier app of this name is not this one's.
    crate::builds::forget(world, &name)?;
    let now = world.now();
    // An app runs only on servers of its own kind, which is the kind of
    // the server Havn runs on.
    let windows = world
        .data
        .cluster
        .nodes
        .first()
        .is_some_and(|node| node.os.is_windows());
    let mut app = App {
        name: name.clone(),
        created: now,
        processes: Vec::new(),
        releases: Vec::new(),
        live: None,
        stopped: false,
        maintenance: false,
        preview_of: None,
        windows,
    };
    app.ensure_web();
    world.data.apps.push(app);
    // A new app waits for a push, where one can be taken and built. Every
    // server can deploy an image. No server is listed until the engine of
    // Havn's own has answered: most can build, so that is taken for granted.
    let nodes = &world.data.cluster.nodes;
    let can_build = nodes.is_empty() || nodes.iter().any(|node| node.builds);
    let address = world.data.capabilities.push_address(&name);
    let address = address.filter(|_| can_build);
    let mut setup = Setup::new(name.clone());
    if address.is_none() {
        setup.source = Source::Image;
    }
    let setups = &mut world.data.work.deploy_setups;
    setups.retain(|setup| setup.app != name);
    setups.push(setup);
    if address.is_some() {
        crate::builds::nothing_pushed(world, &name);
    }
    Ok(Receipt::note(match address {
        Some(address) => {
            format!(
                "Created {name}. It runs once you push its code to {address}, or deploy an image."
            )
        }
        None => format!("Created {name}. It runs once you deploy an image to it."),
    }))
}

fn restart(world: &mut World, app: &str, process: &str) -> Outcome {
    let ids = world.data.to_restart(world.app(app)?, process)?;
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
    if !world.seen.any() {
        // Nothing is known about what runs, so nothing is decided.
        return;
    }
    restart_next(world);
    reconcile(world);
}

/// A rolling restart takes the next replica of a process once the last is
/// back. One that serves nothing now has nobody to wait for.
fn restart_next(world: &mut World) {
    let data = &world.data;
    world.restarts.retain(|id| {
        data.container(id)
            .is_some_and(|target| target.state != ContainerState::Stopping)
    });
    let next = world.restarts.iter().position(|id| {
        data.container(id).is_some_and(|target| {
            // One on a silent server restarts once it is back.
            world.answers(&target.node)
                && !world.busy.contains_key(&Place::of(target))
                && (target.state != ContainerState::Running
                    || !data
                        .cluster
                        .of_process(&target.app, &target.process)
                        .any(|c| c.state == ContainerState::Starting))
        })
    });
    if let Some(next) = next {
        let id = world.restarts.remove(next);
        world.restart_container(&id);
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
        // What serves meanwhile is still started again when it crashes.
        let deploying = world
            .data
            .active_deploy(&app.name)
            .is_some_and(|deploy| deploy.state != DeployState::Queued);
        let Some(live) = app.live else { continue };
        if !deploying {
            world.stop_containers(&app.name, |c| {
                app.stopped || c.release != live || app.process(&c.process).is_none()
            });
        }
        if app.stopped {
            continue;
        }
        let Some(image) = app.release(live).map(|release| release.image.clone()) else {
            continue;
        };
        if !deploying && !deploys::is_locked(world, &app.name) {
            for process in &app.processes {
                settle(world, app, process, live, &image);
            }
        }
        start_crashed(world, &app.name, live, &image);
    }
}

/// Brings the number of `process`'s containers to what is wanted.
fn settle(world: &mut World, app: &App, process: &Process, live: u32, image: &str) {
    // Containers that exited still count: they are started again, rather
    // than replaced by new ones. One that leaves its server does not: its
    // replacement counts for it.
    let mut have: Vec<(String, ContainerState)> = world
        .data
        .cluster
        .of_process(&app.name, &process.name)
        .filter(|c| c.release == live && c.state != ContainerState::Stopping)
        .filter(|c| !world.data.nodes.is_moving(&c.id))
        .map(|c| (c.id.clone(), c.state))
        .collect();

    while (have.len() as u32) < process.replicas {
        match world.data.place(app, process) {
            Ok(node) => {
                let id = world.start_container(&app.name, process, live, image, &node);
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
        // Let go of one that is not serving, if there is one.
        let pick = have
            .iter()
            .rposition(|(_, state)| *state != ContainerState::Running)
            .unwrap_or(have.len() - 1);
        let (id, _) = have.remove(pick);
        world.stop_container(&id);
    }
}

/// A crashed container of the live release is started again after a pause,
/// and counted.
fn start_crashed(world: &mut World, app: &str, live: u32, image: &str) {
    let now = world.now();
    let mut crashed = Vec::new();
    for container in &mut world.data.cluster.containers {
        if container.app == app
            && container.release == live
            && container.state == ContainerState::Exited
            && !world.busy.contains_key(&Place::of(container))
            && (now.as_millis() - container.since.as_millis()) / 1_000 >= RESTART_PAUSE_SECS
        {
            container.state = ContainerState::Starting;
            container.since = now;
            container.restarts += 1;
            container.restarted = Some(now);
            crashed.push(container.id.clone());
        }
    }
    for id in crashed {
        world.run(&id, image);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use havn_types::ByteSize;
    use havn_ui_contract::data::apps::{Release, ReleaseState};

    use super::*;
    use crate::cluster::world_on;
    use crate::ops::Op;

    fn create(world: &mut World, name: &str) {
        let name = name.to_owned();
        exec(world, Cmd::Create { name }).unwrap();
    }

    /// Adds an app whose `web` runs `replicas` containers, all in `state`.
    fn running(world: &mut World, name: &str, replicas: u32, state: ContainerState) {
        create(world, name);
        let process = Process {
            name: "web".to_owned(),
            command: String::new(),
            replicas,
            min: 1,
            max: 4,
            cpu: 0.5,
            memory: ByteSize::mib(256),
            web: true,
        };
        for _ in 0..replicas {
            let id = world.start_container(name, &process, 1, "shop:1", "local");
            came_back(world, &id, state);
        }
        let now = world.now();
        let app = world.app_mut(name).unwrap();
        app.live = Some(1);
        app.processes = vec![process];
        app.releases.push(Release {
            version: 1,
            image: "shop:1".to_owned(),
            source: "image".to_owned(),
            by: "admin".to_owned(),
            at: now,
            note: String::new(),
            state: ReleaseState::Live,
            scan: None,
            image_removed: false,
        });
    }

    /// What was asked of the runtime for `id` is done, and it is `state`.
    fn came_back(world: &mut World, id: &str, state: ContainerState) {
        world.busy.remove(&Place::new("local", id));
        world.container_mut(id).unwrap().state = state;
    }

    fn restarted(world: &mut World) -> Vec<String> {
        restart_next(world);
        world
            .take_ops()
            .into_iter()
            .filter_map(|order| match order.op {
                Op::Restart { spec, .. } => Some(spec.container),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn an_app_that_is_not_ready_restarts_and_holds_up_no_other() {
        let mut world = world_on("linux");
        running(&mut world, "slow", 2, ContainerState::Starting);
        running(&mut world, "shop", 2, ContainerState::Running);
        world.take_ops();
        // Pressed twice, each replica still restarts once.
        for app in ["slow", "slow", "shop", "shop"] {
            let (app, process) = (app.to_owned(), "web".to_owned());
            exec(&mut world, Cmd::Restart { app, process }).unwrap();
        }
        assert_eq!(restarted(&mut world), ["slow-web-r1-0"]);
        assert_eq!(restarted(&mut world), ["slow-web-r1-1"]);
        assert_eq!(restarted(&mut world), ["shop-web-r1-0"]);
        assert!(restarted(&mut world).is_empty(), "one at a time");
        came_back(&mut world, "shop-web-r1-0", ContainerState::Running);
        assert_eq!(restarted(&mut world), ["shop-web-r1-1"]);
        assert!(world.restarts.is_empty(), "{:?}", world.restarts);
    }

    #[test]
    fn a_new_app_is_of_the_kind_the_server_runs() {
        for (os, windows) in [("windows", true), ("linux", false)] {
            let mut world = world_on(os);
            create(&mut world, "shop");
            assert_eq!(world.app("shop").unwrap().windows, windows, "{os}");
        }
    }
}
