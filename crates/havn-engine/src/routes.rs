//! THE PROXY SEAM: the routing table the reverse proxy is given, built
//! from the engine's state.
//!
//! The engine decides and the proxy carries out: [`routing_table`] is the
//! only place that turns apps, domains, deploys and containers into hosts
//! and weighted upstreams. It is a pure function of the world, rebuilt
//! after every command and every tick and published only when it changed
//! (see `Engine::routes`), so scaling, a crash, maintenance or a deleted
//! domain reach the proxy within a second without each area having to
//! remember to tell it. A deploy's traffic step moves `Deploy::traffic`;
//! the table turns that share into weights between the two releases.

use std::collections::BTreeMap;
use std::net::SocketAddr;

use havn_types::HealthState;
use havn_types::routing::{AppRoutes, Redirect, RoutingTable, Upstream};
use havn_ui_contract::data::apps::App;
use havn_ui_contract::data::cluster::{Container, ContainerState};
use havn_ui_contract::data::config::{HAVN, default_address};
use havn_ui_contract::data::deploys::{DeployState, StepKind};

use crate::config::Route;
use crate::world::World;

/// The whole weight a release has when it takes all of an app's requests.
/// Split among its containers, so two releases with different replica
/// counts still share requests in the deploy's proportion.
const FULL_SHARE: u32 = 1_000;

/// What the proxy should do now, by the engine's state.
pub(crate) fn routing_table(world: &World) -> RoutingTable {
    // Which host goes where is the app settings' answer (domains and
    // redirects); the table adds where each app's requests are sent.
    let routes = world.routes();
    let apps = world.data.apps.iter();
    let apps = apps.map(|app| app_routes(world, &routes, app));
    // Havn's own addresses come first: no app's default address, however
    // the app is called, takes them over.
    let own = world.setting.own_addresses.iter();
    let own = own.map(|address| AppRoutes {
        hosts: vec![address.host.clone()],
        only_https: true,
        upstreams: vec![Upstream {
            address: address.upstream,
            weight: FULL_SHARE,
        }],
        ..AppRoutes::new(HAVN)
    });
    RoutingTable {
        apps: own.chain(apps).collect(),
    }
}

fn app_routes(world: &World, routes: &BTreeMap<String, Route>, app: &App) -> AppRoutes {
    let own = default_address(&app.name, &world.data.system.installation.suffix);
    let mine: Vec<(&String, &Route)> = routes
        .iter()
        .filter(|(_, route)| route.app == app.name)
        .collect();
    // Its default address first, then its domains that do not redirect.
    let mut hosts = vec![own.clone()];
    hosts.extend(
        mine.iter()
            .filter(|(_, route)| route.redirect_to.is_none())
            .map(|(host, _)| (*host).clone())
            .filter(|host| *host != own),
    );
    AppRoutes {
        app: app.name.clone(),
        hosts,
        redirects: mine
            .iter()
            .filter_map(|(host, route)| {
                Some(Redirect {
                    from: (*host).clone(),
                    to: route.redirect_to.clone()?,
                })
            })
            .collect(),
        to_https: mine
            .iter()
            .filter(|(_, route)| route.to_https)
            .map(|(host, _)| (*host).clone())
            .collect(),
        only_https: false,
        maintenance: app.maintenance,
        upstreams: upstreams(world, app),
    }
}

/// The containers that may take requests, weighted by their release's
/// share: all of it for the live release, except while a deploy moves the
/// traffic, when the new release has `traffic` percent.
fn upstreams(world: &World, app: &App) -> Vec<Upstream> {
    let switching = world.data.active_deploy(&app.name).filter(|deploy| {
        deploy.state == DeployState::Running
            && deploy
                .current()
                .is_some_and(|step| step.kind == StepKind::SwitchTraffic)
    });
    // (the new release, its percentage) while the traffic step runs.
    let moving = switching.map(|deploy| (deploy.release, u32::from(deploy.traffic)));
    let share = |release: u32| -> u32 {
        let live = app.live == Some(release);
        let percent = match moving {
            Some((new, traffic)) if release == new => traffic,
            Some((_, traffic)) if live => 100 - traffic.min(100),
            None if live => 100,
            _ => 0,
        };
        FULL_SHARE * percent / 100
    };

    let serving: Vec<(&Container, SocketAddr)> = world
        .data
        .cluster
        .of_app(&app.name)
        .filter(|container| takes_requests(world, app, container))
        .filter_map(|container| Some((container, address_of(world, container)?)))
        .collect();
    let mut counts = BTreeMap::new();
    for (container, _) in &serving {
        *counts.entry(container.release).or_insert(0u32) += 1;
    }
    let mut upstreams: Vec<(String, Upstream)> = serving
        .iter()
        .filter_map(|(container, address)| {
            let replicas = counts[&container.release];
            let weight = share(container.release) / replicas.max(1);
            (weight > 0).then(|| {
                (
                    container.id.clone(),
                    Upstream {
                        address: *address,
                        weight,
                    },
                )
            })
        })
        .collect();
    upstreams.sort_by(|a, b| a.0.cmp(&b.0));
    upstreams
        .into_iter()
        .map(|(_, upstream)| upstream)
        .collect()
}

/// A web container that runs and is not failing its health check. One
/// that is stopping is left out, so it drains: the proxy sends it nothing
/// new while its requests under way finish.
///
/// A container engine that is too busy to answer says nothing about what it
/// runs, and that goes on serving: what ran when it last answered keeps its
/// requests while there is a way to it, for as long as its checks pass.
fn takes_requests(world: &World, app: &App, container: &Container) -> bool {
    let seen = world.seen.last_of(container);
    let runs = match container.state {
        ContainerState::Running => true,
        ContainerState::Unknown => seen.is_some_and(|seen| seen.running),
        _ => false,
    };
    let healthy =
        seen.is_none_or(|seen| matches!(seen.health, HealthState::Healthy | HealthState::Unknown));
    app.serves(&container.process) && runs && healthy
}

fn address_of(world: &World, container: &Container) -> Option<SocketAddr> {
    world
        .setting
        .dev_upstream
        .or_else(|| world.seen.last_of(container)?.endpoint)
}

#[cfg(test)]
mod tests {
    use havn_types::{ByteSize, Timestamp};
    use havn_ui_contract::data::apps::Process;
    use havn_ui_contract::data::cluster::History;
    use havn_ui_contract::data::config::{AppConfig, Domain, DomainState};
    use havn_ui_contract::data::deploys::{Deploy, Step, StepProgress};

    use super::*;
    use crate::OwnAddress;

    const UPSTREAM: &str = "127.0.0.1:9000";

    fn world() -> World {
        let mut world = World::new(Timestamp::from_millis(0));
        world.setting.dev_upstream = UPSTREAM.parse().ok();
        world
    }

    fn add_app(world: &mut World, name: &str, live: Option<u32>) {
        world.data.apps.push(App {
            name: name.to_owned(),
            created: world.now(),
            processes: vec![process("web", true), process("worker", false)],
            releases: Vec::new(),
            live,
            stopped: false,
            maintenance: false,
            preview_of: None,
            windows: false,
        });
    }

    fn process(name: &str, web: bool) -> Process {
        Process {
            name: name.to_owned(),
            command: String::new(),
            replicas: 1,
            min: 1,
            max: 4,
            cpu: 0.5,
            memory: ByteSize::mib(256),
            web,
        }
    }

    fn add_container(
        world: &mut World,
        app: &str,
        process: &str,
        release: u32,
        state: ContainerState,
    ) {
        let index = world.data.cluster.containers.len();
        world.data.cluster.containers.push(Container {
            id: format!("{app}-{process}-r{release}-{index}"),
            app: app.to_owned(),
            process: process.to_owned(),
            command: String::new(),
            release,
            node: "local".to_owned(),
            state,
            since: world.now(),
            volumes: Vec::new(),
            started: world.now(),
            restarts: 0,
            restarted: None,
            last_exit: None,
            cpu: History::default(),
            cpu_limit: 0.5,
            memory: History::default(),
            memory_limit: ByteSize::mib(256),
        });
    }

    fn switching(world: &mut World, app: &str, release: u32, from: u32, traffic: u8) {
        let steps = StepKind::ALL
            .into_iter()
            .map(|kind| Step {
                kind,
                progress: match kind {
                    StepKind::SwitchTraffic => StepProgress::Running,
                    StepKind::StopOld => StepProgress::Waiting,
                    _ => StepProgress::Done,
                },
                started: None,
                ended: None,
                detail: String::new(),
            })
            .collect();
        world.data.deploys.push(Deploy {
            id: 1,
            app: app.to_owned(),
            release,
            from: Some(from),
            source: "image shop:2".to_owned(),
            by: "admin".to_owned(),
            started: world.now(),
            ended: None,
            state: DeployState::Running,
            steps,
            log: Vec::new(),
            traffic,
            changes: Vec::new(),
            release_command: String::new(),
        });
    }

    fn weights(table: &RoutingTable, app: &str) -> Vec<u32> {
        table
            .apps
            .iter()
            .find(|routes| routes.app == app)
            .map(|routes| routes.upstreams.iter().map(|u| u.weight).collect())
            .unwrap_or_default()
    }

    #[test]
    fn every_app_has_its_default_address_and_domains() {
        let mut world = world();
        add_app(&mut world, "shop", Some(1));
        let mut config = AppConfig::new("shop");
        config.domains.push(Domain::new(
            "shop.example.com",
            world.now(),
            DomainState::Serving,
        ));
        world.data.config.apps.push(config);
        let table = routing_table(&world);
        assert_eq!(
            table.apps[0].hosts,
            [
                default_address("shop", &world.data.system.installation.suffix),
                "shop.example.com".to_owned()
            ]
        );
        assert_eq!(
            table.apps[0].to_https,
            ["shop.example.com"],
            "a domain asks for https; the default address does not"
        );
    }

    #[test]
    fn only_running_web_containers_of_the_live_release_take_requests() {
        let mut world = world();
        add_app(&mut world, "shop", Some(1));
        add_container(&mut world, "shop", "web", 1, ContainerState::Running);
        add_container(&mut world, "shop", "web", 1, ContainerState::Running);
        add_container(&mut world, "shop", "web", 1, ContainerState::Stopping);
        add_container(&mut world, "shop", "web", 1, ContainerState::Starting);
        add_container(&mut world, "shop", "worker", 1, ContainerState::Running);
        // A new release still being checked gets nothing yet.
        add_container(&mut world, "shop", "web", 2, ContainerState::Running);
        assert_eq!(weights(&routing_table(&world), "shop"), [500, 500]);
    }

    #[test]
    fn the_traffic_step_shares_requests_between_the_releases() {
        let mut world = world();
        add_app(&mut world, "shop", Some(1));
        add_container(&mut world, "shop", "web", 1, ContainerState::Running);
        add_container(&mut world, "shop", "web", 1, ContainerState::Running);
        add_container(&mut world, "shop", "web", 2, ContainerState::Running);
        switching(&mut world, "shop", 2, 1, 40);
        // Old: 60 % over two containers; new: 40 % on one.
        assert_eq!(weights(&routing_table(&world), "shop"), [300, 300, 400]);
        world.data.deploys[0].traffic = 100;
        assert_eq!(weights(&routing_table(&world), "shop"), [1_000]);
    }

    #[test]
    fn maintenance_is_passed_on_and_a_stopped_app_has_nothing_to_route_to() {
        let mut world = world();
        add_app(&mut world, "shop", Some(1));
        world.data.apps[0].maintenance = true;
        add_app(&mut world, "idle", None);
        let table = routing_table(&world);
        assert!(table.apps[0].maintenance);
        assert!(table.apps[1].upstreams.is_empty());
    }

    #[test]
    fn havn_serves_its_own_address_before_the_apps_and_never_over_plain_http() {
        let mut world = world();
        add_app(&mut world, "shop", Some(1));
        world.setting.own_addresses = vec![OwnAddress {
            host: "havn.example.com".to_owned(),
            upstream: "127.0.0.1:7080".parse().expect("an address"),
        }];
        let table = routing_table(&world);
        let own = &table.apps[0];
        assert_eq!(own.hosts, ["havn.example.com"]);
        assert!(own.only_https, "a session never travels in clear");
        assert_eq!(own.upstreams[0].address.port(), 7080);
        assert_eq!(table.apps[1].app, "shop");
        assert!(!table.apps[1].only_https);
    }

    #[test]
    fn without_an_address_nothing_is_routed() {
        let mut world = world();
        world.setting.dev_upstream = None;
        add_app(&mut world, "shop", Some(1));
        add_container(&mut world, "shop", "web", 1, ContainerState::Running);
        assert!(routing_table(&world).apps[0].upstreams.is_empty());
    }
}
