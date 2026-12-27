//! Background HTTP probes. A slow app never holds up reconciliation.
use crate::{config, observe::Listed, world::World};
use havn_types::{ContainerId, HealthState};
use havn_ui_contract::data::config::Health;
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    time::{Duration, Instant},
};
use tokio::sync::oneshot::{self, error::TryRecvError};

#[derive(Default)]
pub(crate) struct Checks {
    entries: BTreeMap<String, Check>,
}

struct Check {
    id: ContainerId,
    endpoint: SocketAddr,
    settings: Health,
    next: Instant,
    /// The status that was answered, if there was an answer.
    pending: Option<oneshot::Receiver<Option<u16>>>,
    failures: u32,
    /// Why it did not pass the last time.
    unfit: Option<String>,
    ready: bool,
}

/// Why a GET of `path` that was answered with `status` does not pass, if it
/// does not.
fn unfit(path: &str, status: Option<u16>) -> Option<String> {
    match status {
        Some(200..=399) => None,
        Some(status) => Some(format!("GET {path} was answered with {status}")),
        None => Some(format!(
            "GET {path} got no answer on the lowest port its image exposes, or on 8080 if it exposes none"
        )),
    }
}

impl Checks {
    pub fn refresh(
        &mut self,
        world: &World,
        listed: &mut Listed,
        probe: &std::sync::Arc<dyn crate::probe::WebProbe>,
    ) {
        self.entries
            .retain(|key, _| listed.containers.get(key).is_some_and(|s| s.running));
        for (key, seen) in &mut listed.containers {
            let Some(container) = world.data.container(key) else {
                continue;
            };
            let Some(process) = world
                .data
                .app(&container.app)
                .and_then(|a| a.process(&container.process))
            else {
                continue;
            };
            if !process.web || !seen.running || world.setting.dev_upstream.is_some() {
                continue;
            }
            let Some(endpoint) = seen.endpoint else {
                if world.data.capabilities.http_probes {
                    seen.health = HealthState::Starting;
                }
                continue;
            };
            let settings = config::health(world, &container.app);
            let now = Instant::now();
            // One that passes keeps the check it started with; one that does
            // not takes new settings, so a corrected path gets it out.
            if self.entries.get(key).is_some_and(|old| {
                old.id != seen.runtime_id
                    || old.endpoint != endpoint
                    || (old.settings != settings && !old.ready)
            }) {
                self.entries.remove(key);
            }
            let check = self.entries.entry(key.clone()).or_insert_with(|| Check {
                id: seen.runtime_id.clone(),
                endpoint,
                settings,
                next: now,
                pending: None,
                failures: 0,
                unfit: None,
                ready: false,
            });
            if let Some(rx) = &mut check.pending {
                let answer = match rx.try_recv() {
                    Ok(status) => Some(status),
                    Err(TryRecvError::Closed) => Some(None),
                    Err(TryRecvError::Empty) => None,
                };
                if let Some(status) = answer {
                    check.pending = None;
                    check.unfit = unfit(&check.settings.path, status);
                    check.ready = check.unfit.is_none();
                    check.failures = if check.ready {
                        0
                    } else {
                        check.failures.saturating_add(1)
                    };
                }
            }
            if check.pending.is_none() && now >= check.next {
                let probe = probe.clone();
                let path = check.settings.path.clone();
                let timeout = Duration::from_secs(check.settings.timeout.into());
                let (tx, rx) = oneshot::channel();
                check.pending = Some(rx);
                check.next = now + Duration::from_secs(check.settings.interval.into());
                tokio::spawn(async move {
                    let _ = tx.send(probe.status(endpoint, &path, timeout).await);
                });
            }
            if check.failures >= check.settings.failures {
                seen.health = HealthState::Unhealthy;
                seen.unfit.clone_from(&check.unfit);
            } else if !check.ready && seen.health != HealthState::Unhealthy {
                seen.health = HealthState::Starting;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::Arc;

    use async_trait::async_trait;
    use havn_types::{ByteSize, Timestamp};
    use havn_ui_contract::data::apps::{App, Process};
    use havn_ui_contract::data::cluster::ContainerState;
    use havn_ui_contract::data::config::Cmd;

    use super::*;
    use crate::observe::{Listed, Listing, Reading, Seen};
    use crate::probe::WebProbe;
    use crate::{cluster, routes};

    /// Passes a check of this path and no other.
    #[derive(Debug)]
    struct PassesAt(&'static str);

    #[async_trait]
    impl WebProbe for PassesAt {
        async fn status(&self, _: SocketAddr, path: &str, _: Duration) -> Option<u16> {
            Some(if path == self.0 { 200 } else { 404 })
        }
    }

    /// An app with one web replica.
    struct Shop {
        world: World,
        replica: String,
        checks: Checks,
        probe: Arc<dyn WebProbe>,
        /// What the server says of what runs there.
        listing: fn(Listed) -> Listing,
    }

    impl Shop {
        fn new(probe: PassesAt) -> Self {
            let mut world = World::new(Timestamp::from_millis(0));
            let web = Process {
                name: "web".to_owned(),
                command: String::new(),
                replicas: 1,
                min: 1,
                max: 1,
                cpu: 0.5,
                memory: ByteSize::mib(256),
                web: true,
            };
            world.data.apps.push(App {
                name: "shop".to_owned(),
                created: world.now(),
                processes: vec![web.clone()],
                releases: Vec::new(),
                live: Some(1),
                stopped: false,
                maintenance: false,
                preview_of: None,
                windows: false,
            });
            let replica = world.start_container("shop", &web, 1, "shop:1", "local");
            world.busy.clear();
            Self {
                world,
                replica,
                checks: Checks::default(),
                probe: Arc::new(probe),
                listing: Listing::Said,
            }
        }

        fn set_health(&mut self, health: Health) {
            let app = "shop".to_owned();
            config::exec(&mut self.world, Cmd::SetHealth { app, health }).expect("saved");
        }

        /// One look at the replica, as a tick does it, and whether the
        /// proxy sends it requests after. A check asked for by one look is
        /// answered for the next.
        async fn takes_requests(&mut self) -> bool {
            let mut listed = Listed::default();
            let seen = Seen {
                runtime_id: ContainerId::new("c1"),
                running: true,
                created: false,
                endpoint: Some(SocketAddr::from(([127, 0, 0, 1], 9_000))),
                health: HealthState::Unknown,
                unfit: None,
                exit_code: None,
                volumes: Vec::new(),
                ours: true,
            };
            listed.containers.insert(self.replica.clone(), seen);
            self.checks.refresh(&self.world, &mut listed, &self.probe);
            tokio::task::yield_now().await;
            let said = Reading {
                listing: (self.listing)(listed),
                ..Reading::default()
            };
            cluster::tick(&mut self.world, &cluster::observed("local", said));
            let table = routes::routing_table(&self.world);
            !table.apps[0].upstreams.is_empty()
        }
    }

    #[tokio::test]
    async fn a_replica_that_passes_keeps_its_check_when_the_settings_change() {
        let mut shop = Shop::new(PassesAt("/"));
        assert!(!shop.takes_requests().await, "not checked yet");
        assert!(shop.takes_requests().await);
        for (path, grace) in [("/", 60), ("/moved", 60)] {
            shop.set_health(Health {
                path: path.to_owned(),
                grace,
                ..Health::default()
            });
            assert!(shop.takes_requests().await, "{path}, {grace} s");
            assert!(shop.takes_requests().await, "{path}, {grace} s");
        }
    }

    #[tokio::test]
    async fn the_checks_decide_while_the_container_engine_does_not_answer() {
        let mut shop = Shop::new(PassesAt("/"));
        shop.takes_requests().await;
        assert!(shop.takes_requests().await);
        shop.listing = Listing::Mute;
        assert!(shop.takes_requests().await, "it serves as before");
        let state = shop.world.data.container(&shop.replica).unwrap().state;
        assert_eq!(state, ContainerState::Unknown, "but nothing says so");

        shop.probe = Arc::new(PassesAt("/elsewhere"));
        for check in shop.checks.entries.values_mut() {
            check.next = Instant::now();
        }
        shop.takes_requests().await;
        assert!(!shop.takes_requests().await, "it does not pass any more");
    }

    #[tokio::test]
    async fn a_replica_that_does_not_pass_is_checked_by_corrected_settings() {
        let mut shop = Shop::new(PassesAt("/up"));
        shop.takes_requests().await;
        assert!(!shop.takes_requests().await);
        shop.set_health(Health {
            path: "/up".to_owned(),
            ..Health::default()
        });
        shop.takes_requests().await;
        assert!(shop.takes_requests().await);
    }

    #[test]
    fn what_is_wrong_with_an_answer_is_said() {
        assert_eq!(unfit("/", Some(302)), None);
        let not_found = unfit("/up", Some(404)).unwrap();
        assert_eq!(not_found, "GET /up was answered with 404");
        let silent = unfit("/", None).unwrap();
        assert!(silent.starts_with("GET / got no answer on"), "{silent}");
    }
}
