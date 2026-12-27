//! The cluster as its servers report it: each server, and the state of each
//! container Havn made there.
//!
//! There is the server Havn runs on, the control plane, and those that
//! joined. A server's cores and memory are what its runtime says (that is what
//! containers can use, which on Docker Desktop is its virtual machine, not
//! the whole computer); its operating system and disk are what the host
//! itself says. A server a person closed takes nothing new, also after a
//! silence. Of one that says nothing nothing is known: its containers are
//! shown as unknown, never as down.
//!
//! This module only mirrors: it says what each container is doing. What to
//! do about it (start another, restart a crashed one, fail a deploy) is
//! decided by `apps` and `deploys`, which run after it in the same tick.
//! The one thing it does itself is ask again when what is seen and what is
//! wanted disagree and nothing is under way: a container that should run
//! and is not there (after a restart of Havn, say) is run again, and one
//! that should be gone and is still there is removed again.

use havn_runtime_api::RuntimeInfo;
use havn_types::{ByteSize, HealthState};
use havn_ui_contract::data::cluster::{ContainerState, History, Node, NodeState, Os};

use crate::host::HostSurvey;
use crate::nodes;
#[cfg(test)]
use crate::observe::{Listed, Reading};
use crate::observe::{Listing, Observation, Seen};
use crate::world::{Place, World, bring_back};

pub fn tick(world: &mut World, observation: &Observation) {
    for (server, reading) in &observation.servers {
        match &reading.listing {
            Listing::Said(listed) => world.seen.take_in(server, listed.containers.clone()),
            Listing::Mute(listed) => world.seen.mute(server, listed.containers.clone()),
            Listing::Silent(_) => world.seen.forget(server),
            Listing::Awaited => {}
        }
        world.nodes.take_in(server, reading);
        pass_over_background_checks(world, server);
    }
    list_servers(world);
    for (server, reading) in &observation.servers {
        match &reading.listing {
            Listing::Said(_) => mirror(world, server),
            Listing::Mute(_) | Listing::Silent(_) => lose_sight(world, server),
            Listing::Awaited => {}
        }
    }
}

/// What is on a server nobody knows is on the one Havn runs on: it is from
/// before that one was renamed, or was brought back on another computer. What
/// stayed on a server that was taken out is on no other.
pub(crate) fn take_over_unknown(world: &mut World) {
    let own = &world.setting.node;
    let (joined, removed) = (&world.servers.joined, &world.servers.removed);
    let is_unknown =
        |name: &str| name != own && !joined.contains_key(name) && !removed.contains(name);
    let containers = world.data.cluster.containers.iter_mut();
    let databases = world.data.databases.list.iter_mut();
    let volumes = world.data.config.volumes_mut();
    let held = world.data.volumes.list.iter_mut();
    let onces = world.work.onces.iter_mut();
    let nodes = containers
        .map(|container| &mut container.node)
        .chain(databases.map(|database| &mut database.node))
        .chain(volumes.map(|volume| &mut volume.node))
        .chain(held.map(|held| &mut held.volume.node))
        .chain(onces.map(|once| &mut once.node))
        .chain(world.builds.servers_mut());
    for node in nodes.filter(|node| is_unknown(node)) {
        node.clone_from(own);
    }
    let closed = std::mem::take(&mut world.servers.closed).into_iter();
    world.servers.closed = closed
        .map(|name| if is_unknown(&name) { own.clone() } else { name })
        .collect();
    let cursors = std::mem::take(&mut world.work.cursors);
    for (server, read) in cursors {
        let server = if is_unknown(&server) {
            own.clone()
        } else {
            server
        };
        world.work.cursors.entry(server).or_default().extend(read);
    }
}

/// Lists the control plane, once its runtime has described it, and every
/// server that joined, as they are now.
pub(crate) fn list_servers(world: &mut World) {
    let own = world.setting.node.clone();
    let joined = &world.servers.joined;
    let listed = &mut world.data.cluster.nodes;
    listed.retain(|node| node.name == own || joined.contains_key(&node.name));
    let missing: Vec<Node> = joined
        .iter()
        .filter(|(name, _)| !listed.iter().any(|node| node.name == **name))
        .map(|(name, server)| Node {
            os: server.os(),
            state: NodeState::NotReporting { since: server.at },
            ..unknown(name)
        })
        .collect();
    let own_is_there = listed.iter().any(|node| node.name == own);
    if !own_is_there && world.nodes.about(&own).host.is_some() {
        listed.insert(0, unknown(&own));
    }
    listed.extend(missing);
    for node in listed.iter_mut() {
        let about = world.nodes.about(&node.name);
        node.control_plane = node.name == own;
        node.builds = about.caps.build;
        node.agent_version = match joined.get(&node.name) {
            Some(server) => server.version.clone(),
            None => env!("CARGO_PKG_VERSION").to_owned(),
        };
        if let Some(host) = &about.host {
            node.os = os(host, about.survey.as_ref());
            node.cores = host.cpus;
            node.memory = host.memory;
        }
        if let Some(disk) = about.survey.as_ref().and_then(HostSurvey::main_disk) {
            node.disk = disk.size;
            node.disk_used = disk.used;
        }
        if world.seen.answers(&node.name) {
            node.state = if world.data.nodes.emptying(&node.name).is_some() {
                NodeState::Draining
            } else if world.servers.closed.contains(&node.name) {
                NodeState::Cordoned
            } else {
                NodeState::Ready
            };
        }
    }
    let agents = joined.iter();
    let refused = agents.filter(|(_, server)| nodes::is_too_old(&server.version));
    world.data.system.refused_agents = refused.map(|(name, _)| name.clone()).collect();
}

/// A server of which nothing is known but its name.
fn unknown(name: &str) -> Node {
    Node {
        name: name.to_owned(),
        os: Os::Linux {
            distro: "Linux".to_owned(),
            kernel: String::new(),
        },
        control_plane: false,
        agent_version: String::new(),
        state: NodeState::Ready,
        cores: 0,
        memory: ByteSize(0),
        disk: ByteSize(0),
        disk_used: ByteSize(0),
        cpu: History::default(),
        host_memory: ByteSize(0),
        labels: Vec::new(),
        builds: false,
    }
}

/// `server` does not answer: nothing is known about what runs there.
fn lose_sight(world: &mut World, server: &str) {
    let now = world.now();
    let cluster = &mut world.data.cluster;
    for node in cluster.nodes.iter_mut().filter(|node| node.name == server) {
        if node.state.is_reporting() {
            node.state = NodeState::NotReporting { since: now };
        }
    }
    for container in cluster.containers.iter_mut().filter(|c| c.node == server) {
        if container.state != ContainerState::Stopping {
            container.state = ContainerState::Unknown;
        }
    }
}

/// The health check in an image asks its web server. A background process
/// that runs from the same image has none to ask, so its check says nothing
/// of it: it is up when it stays up.
fn pass_over_background_checks(world: &mut World, server: &str) {
    let data = &world.data;
    for (id, seen) in world.seen.on_mut(server).into_iter().flatten() {
        let container = data.container(id);
        let app = container.and_then(|container| data.app(&container.app));
        if let (Some(app), Some(container)) = (app, container)
            && !app.serves(&container.process)
        {
            seen.health = HealthState::Unknown;
        }
    }
}

/// The server's clock was ahead: no container and no server is as it is
/// since a time that is still to come.
pub fn clock_set_back(world: &mut World) {
    let now = world.now();
    let cluster = &mut world.data.cluster;
    let containers = cluster.containers.iter_mut().map(|c| &mut c.since);
    let nodes = cluster.nodes.iter_mut().filter_map(|n| match &mut n.state {
        NodeState::NotReporting { since } => Some(since),
        _ => None,
    });
    bring_back(containers.chain(nodes), now);
    world.nodes.history.clock_set_back();
}

/// The server's operating system. Its family is the containers' (Docker
/// Desktop runs Linux containers on Windows), which is what Havn places
/// by; its name is the host's, once the host has said.
fn os(engine: &RuntimeInfo, host: Option<&HostSurvey>) -> Os {
    let windows = engine.os.eq_ignore_ascii_case("windows");
    let (name, kernel) = match host {
        Some(host) if host.windows == windows => (host.system.clone(), host.kernel.clone()),
        Some(host) => (
            format!(
                "{} containers on {}",
                if windows { "Windows" } else { "Linux" },
                host.system
            ),
            host.kernel.clone(),
        ),
        None => (
            format!("{} {}", engine.engine, engine.engine_version),
            engine.arch.clone(),
        ),
    };
    if windows {
        Os::Windows {
            version: name,
            build: kernel,
        }
    } else {
        Os::Linux {
            distro: name,
            kernel,
        }
    }
}

/// Brings the state of each container on `server` in line with what its
/// runtime said.
fn mirror(world: &mut World, server: &str) {
    let now = world.now();
    nodes::take_back(world, server);
    let mut run_again = Vec::new();
    let mut remove_again = Vec::new();
    let mut gone = Vec::new();
    let containers = world.data.cluster.containers.iter_mut();
    for container in containers.filter(|container| container.node == server) {
        if world.busy.contains_key(&Place::of(container)) {
            continue;
        }
        let seen = world.seen.of(container);
        if let Some(seen) = seen {
            container.volumes.clone_from(&seen.volumes);
        }
        // Made and never started, as a restart of Havn or a lost connection
        // leaves it: as good as not there, unless it is to go.
        let is_going = container.state == ContainerState::Stopping;
        match (
            container.state,
            seen.filter(|seen| is_going || !seen.created),
        ) {
            (ContainerState::Stopping, None) => gone.push(container.id.clone()),
            (ContainerState::Stopping, Some(_)) => remove_again.push(container.id.clone()),
            (ContainerState::Exited, None) => {}
            // Not there although wanted: run it (again).
            (_, None) => {
                if container.state != ContainerState::Starting {
                    container.state = ContainerState::Starting;
                    container.since = now;
                }
                run_again.push((
                    container.id.clone(),
                    container.app.clone(),
                    container.release,
                ));
            }
            (state, Some(seen)) if seen.running => {
                let was_up = matches!(state, ContainerState::Running | ContainerState::Unknown);
                if was_up && !healthy_enough(seen) {
                    container.state = ContainerState::Starting;
                    container.since = now;
                } else if state != ContainerState::Running && healthy_enough(seen) {
                    container.state = ContainerState::Running;
                    container.since = now;
                }
            }
            (ContainerState::Exited, Some(_)) => {}
            (_, Some(seen)) => {
                container.state = ContainerState::Exited;
                container.since = now;
                container.last_exit = seen.exit_code.and_then(|code| i32::try_from(code).ok());
            }
        }
    }
    world
        .data
        .cluster
        .containers
        .retain(|container| !gone.contains(&container.id));
    for id in &gone {
        world.failures.remove(&Place::new(server, id));
    }
    for (id, app, release) in run_again {
        // The image is the release's.
        if let Some(image) = world.image_of(&app, release) {
            world.run(&id, &image);
        }
    }

    // Havn's containers that nothing wants any more: left over from a deleted
    // app, or from a state file older than the runtime's. One that belongs to
    // another server is not: the two share a container engine, as when the
    // computer Havn runs on joined it as well.
    let unwanted = |id: &String| world.data.container(id).is_none() && !world.is_busy(server, id);
    let there = world.seen.on(server).into_iter().flatten();
    let ours = there.filter(|(_, seen)| seen.ours).map(|(id, _)| id);
    remove_again.extend(ours.filter(|id| unwanted(id)).cloned());
    for id in remove_again {
        world.remove(server, &id);
    }
}

/// A world whose one server runs containers of `os`, for unit tests.
#[cfg(test)]
pub(crate) fn world_on(os: &str) -> World {
    let mut world = World::new(havn_types::Timestamp::from_millis(0));
    world.setting.node = "local".to_owned();
    let host = RuntimeInfo {
        engine: "test".to_owned(),
        engine_version: "1".to_owned(),
        os: os.to_owned(),
        arch: "x86_64".to_owned(),
        cpus: 8,
        memory: ByteSize::gib(16),
    };
    let said = Reading {
        host: Some(host),
        listing: Listing::Said(Listed::default()),
        ..Reading::default()
    };
    tick(&mut world, &observed("local", said));
    world
}

/// A tick in which `server` alone said something, for unit tests.
#[cfg(test)]
pub(crate) fn observed(server: &str, reading: Reading) -> Observation {
    Observation {
        servers: [(server.to_owned(), reading)].into(),
        ..Observation::default()
    }
}

/// A world in which a container of an app was just started, and its id, for
/// unit tests.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) fn started() -> (World, String) {
    use havn_ui_contract::data::apps;

    let mut world = world_on("linux");
    let name = "shop".to_owned();
    crate::apps::exec(&mut world, apps::Cmd::Create { name }).unwrap();
    let shop = world.app_mut("shop").unwrap();
    shop.releases.push(apps::Release {
        version: 1,
        image: "shop:1".to_owned(),
        source: String::new(),
        by: String::new(),
        at: havn_types::Timestamp::default(),
        note: String::new(),
        state: apps::ReleaseState::Live,
        scan: None,
        image_removed: false,
    });
    let web = shop.processes[0].clone();
    let id = world.start_container("shop", &web, 1, "shop:1", "local");
    (world, id)
}

/// Whether a running container counts as up. One without a health check
/// is up when it runs; one with a check waits for it to pass.
fn healthy_enough(seen: &Seen) -> bool {
    matches!(seen.health, HealthState::Unknown | HealthState::Healthy)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeMap;

    use havn_types::ContainerId;
    use havn_ui_contract::data::{apps, config};

    use super::*;
    use crate::ops::{Finished, Op};

    #[test]
    fn the_health_check_of_an_image_counts_for_the_process_that_serves() {
        let mut world = world_on("linux");
        let shop = || "shop".to_owned();
        crate::apps::exec(&mut world, apps::Cmd::Create { name: shop() }).unwrap();
        let worker = config::Cmd::AddProcess {
            app: shop(),
            process: "worker".to_owned(),
            command: "bin/worker".to_owned(),
        };
        crate::config::exec(&mut world, worker).unwrap();
        let mut containers = BTreeMap::new();
        for process in world.app("shop").unwrap().processes.clone() {
            let id = world.start_container("shop", &process, 1, "shop:1", "local");
            let seen = Seen {
                runtime_id: ContainerId::new(&id),
                running: true,
                created: false,
                endpoint: None,
                health: HealthState::Unhealthy,
                unfit: None,
                exit_code: None,
                volumes: Vec::new(),
                ours: true,
            };
            containers.insert(id, seen);
        }
        world.busy.clear();
        let listed = Listed {
            containers,
            ..Listed::default()
        };
        let said = Reading {
            listing: Listing::Said(listed),
            ..Reading::default()
        };
        tick(&mut world, &observed("local", said));
        let state = |id: &str| world.data.container(id).unwrap().state;
        assert_eq!(state("shop-web-r1-0"), ContainerState::Starting);
        assert_eq!(state("shop-worker-r1-0"), ContainerState::Running);
    }

    /// An op that is cut off because its server went away says nothing about
    /// the container, unlike one that fails while the server is there.
    #[test]
    fn what_fails_as_its_server_goes_away_is_not_held_against_a_container() {
        let failed = |id: &str| Finished {
            container: id.to_owned(),
            failure: Some("the connection was reset".to_owned()),
            service: None,
        };
        for (listing, is_blamed) in [
            (Listing::Silent("it is gone".to_owned()), false),
            (Listing::Mute(Listed::default()), false),
            (Listing::Said(Listed::default()), true),
        ] {
            let (mut world, id) = started();
            let said = Reading {
                finished: vec![failed(&id)],
                listing,
                ..Reading::default()
            };
            world.tick(observed("local", said));
            let failure = world.failures.contains_key(&Place::new("local", &id));
            assert_eq!(failure, is_blamed);
            assert!(world.busy.is_empty(), "it can be run again");
        }
    }

    /// The server was away for so short a time that it answers already.
    #[test]
    fn what_a_lost_connection_cut_off_is_asked_for_again_if_it_is_still_wanted() {
        let (mut world, id) = started();
        let asked = |world: &mut World| -> Vec<Op> {
            let orders = world.take_ops().into_iter();
            orders.map(|order| order.op).collect()
        };
        let run = asked(&mut world);
        assert!(matches!(&run[..], [Op::Run(_)]), "{run:?}");
        let cut_off = || Reading {
            cut_off: vec![id.clone()],
            listing: Listing::Said(Listed::default()),
            ..Reading::default()
        };
        world.tick(observed("local", cut_off()));
        assert_eq!(asked(&mut world), run);
        let state = |world: &World| world.data.container(&id).map(|c| c.state);
        assert_eq!(state(&world), Some(ContainerState::Starting));
        assert!(world.failures.is_empty());

        world.data.cluster.containers.clear();
        world.tick(observed("local", cut_off()));
        assert_eq!(asked(&mut world), [], "nobody wants it any more");
    }

    #[test]
    fn a_container_that_was_made_and_never_started_is_started() {
        let (mut world, id) = started();
        world.take_ops();
        world.busy.clear();
        let made = Seen {
            runtime_id: ContainerId::new(&id),
            running: false,
            created: true,
            endpoint: None,
            health: HealthState::Unknown,
            unfit: None,
            exit_code: None,
            volumes: Vec::new(),
            ours: true,
        };
        let listed = Listed {
            containers: BTreeMap::from([(id.clone(), made)]),
            ..Listed::default()
        };
        let said = Reading {
            listing: Listing::Said(listed),
            ..Reading::default()
        };
        tick(&mut world, &observed("local", said));
        let state = world.data.container(&id).unwrap().state;
        assert_eq!(state, ContainerState::Starting);
        assert_eq!(world.take_ops().len(), 1);
    }
}
