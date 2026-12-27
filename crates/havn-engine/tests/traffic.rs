//! The routing table the engine hands the reverse proxy, and a deploy's
//! traffic step with and without a proxy.

#![allow(clippy::unwrap_used)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use havn_engine::{Actor, Clock, Config, Engine, Settle};
use havn_proxy::{Proxy, ProxyConfig};
use havn_runtime_api::ContainerRuntime;
use havn_runtime_mock::MockRuntime;
use havn_types::Timestamp;
use havn_types::routing::{Redirect, RoutingTable, TrafficMinute};
use havn_ui_contract::data::config::default_address;
use havn_ui_contract::data::deploys::{Deploy, StepKind, StepProgress};
use havn_ui_contract::data::{Command, apps, config, deploys};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

struct TestClock(AtomicI64);

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_millis(self.0.load(Ordering::SeqCst))
    }
}

struct Installation {
    engine: Engine,
    clock: Arc<TestClock>,
}

impl Installation {
    async fn start(proxy: bool) -> Self {
        let clock = Arc::new(TestClock(AtomicI64::new(1_797_695_880_000)));
        let mut config = Config::new("local");
        config.stop_grace = Duration::ZERO;
        config.settle = Settle::Inline;
        config.proxy = proxy;
        config.dev_upstream = Some(upstream());
        let runtime: Arc<dyn ContainerRuntime> = Arc::new(MockRuntime::default());
        let engine = Engine::start(runtime, clock.clone(), config).await.unwrap();
        Self { engine, clock }
    }

    fn run(&self, command: Command) {
        self.engine.execute(&Actor::havn(), command).unwrap();
    }

    async fn wait(&self, seconds: u32) {
        for _ in 0..seconds {
            self.clock.0.fetch_add(1_000, Ordering::SeqCst);
            self.engine.tick().await;
        }
    }

    fn deploy(&self, image: &str) {
        self.run(Command::Deploys(deploys::Cmd::Start {
            app: "shop".to_owned(),
            source: format!("image {image}"),
            anyway: false,
        }));
    }

    fn newest_deploy(&self) -> Deploy {
        let (_, data) = self.engine.snapshot();
        data.deploys.into_iter().max_by_key(|d| d.id).unwrap()
    }

    fn table(&self) -> RoutingTable {
        self.engine.routes().borrow().clone()
    }

    fn weights(&self) -> Vec<u32> {
        let table = self.table();
        table.apps[0].upstreams.iter().map(|u| u.weight).collect()
    }

    async fn shop_live(proxy: bool) -> Self {
        let installation = Self::start(proxy).await;
        installation.run(Command::Apps(apps::Cmd::Create {
            name: "shop".to_owned(),
        }));
        installation.deploy("ghcr.io/acme/shop:1.0");
        installation.wait(10).await;
        let (_, data) = installation.engine.snapshot();
        assert_eq!(data.app("shop").and_then(|app| app.live), Some(1));
        installation
    }
}

fn upstream() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 9_000))
}

fn traffic_step(deploy: &Deploy) -> (StepProgress, String) {
    let step = deploy
        .steps
        .iter()
        .find(|step| step.kind == StepKind::SwitchTraffic)
        .unwrap();
    (step.progress, step.detail.clone())
}

#[tokio::test]
async fn a_live_app_is_routed_by_its_default_address() {
    let shop = Installation::shop_live(true).await;
    let table = shop.table();
    assert_eq!(table.apps.len(), 1);
    assert_eq!(table.apps[0].hosts, [default_address("shop", "localhost")]);
    assert_eq!(table.apps[0].upstreams.len(), 1);
    assert_eq!(table.apps[0].upstreams[0].address, upstream());
}

#[tokio::test]
async fn domains_redirects_and_maintenance_reach_the_proxy() {
    let shop = Installation::shop_live(true).await;
    for host in ["shop.example.com", "www.shop.example.com"] {
        shop.run(Command::Config(config::Cmd::AddDomain {
            app: "shop".to_owned(),
            host: host.to_owned(),
        }));
    }
    shop.run(Command::Config(config::Cmd::AddRedirect {
        app: "shop".to_owned(),
        from: "www.shop.example.com".to_owned(),
        to: "shop.example.com".to_owned(),
    }));
    shop.run(Command::Apps(apps::Cmd::Maintenance {
        app: "shop".to_owned(),
        on: true,
    }));
    shop.wait(1).await;
    let table = shop.table();
    let routes = &table.apps[0];
    assert_eq!(
        routes.hosts,
        [
            default_address("shop", "localhost"),
            "shop.example.com".to_owned(),
        ],
        "a name that redirects is not one the app answers"
    );
    assert_eq!(
        routes.redirects,
        [Redirect {
            from: "www.shop.example.com".to_owned(),
            to: "shop.example.com".to_owned(),
        }]
    );
    assert!(routes.maintenance);
}

#[tokio::test]
async fn the_proxy_carries_out_the_redirects_it_is_handed() {
    let shop = Installation::shop_live(true).await;
    for host in ["shop.example.com", "www.shop.example.com"] {
        shop.run(Command::Config(config::Cmd::AddDomain {
            app: "shop".to_owned(),
            host: host.to_owned(),
        }));
    }
    shop.run(Command::Config(config::Cmd::AddRedirect {
        app: "shop".to_owned(),
        from: "www.shop.example.com".to_owned(),
        to: "shop.example.com".to_owned(),
    }));
    let proxy = Proxy::new(ProxyConfig::default());
    proxy.set_table(&shop.table());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { proxy.serve_http(listener, std::future::pending()).await });

    let mut visitor = TcpStream::connect(address).await.unwrap();
    visitor
        .write_all(b"GET /cart HTTP/1.1\r\nhost: www.shop.example.com\r\nconnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut answer = String::new();
    visitor.read_to_string(&mut answer).await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 308"), "{answer}");
    assert!(
        answer.contains("location: http://shop.example.com/cart\r\n"),
        "{answer}"
    );
}

#[tokio::test]
async fn maintenance_is_refused_without_a_proxy() {
    let shop = Installation::shop_live(false).await;
    let refusal = shop
        .engine
        .execute(
            &Actor::havn(),
            Command::Apps(apps::Cmd::Maintenance {
                app: "shop".to_owned(),
                on: true,
            }),
        )
        .unwrap_err();
    assert!(refusal.message.contains("proxy"), "{}", refusal.message);
    let (_, data) = shop.engine.snapshot();
    assert!(!data.app("shop").unwrap().maintenance);
}

#[tokio::test]
async fn with_a_proxy_the_traffic_moves_a_step_at_a_time() {
    let shop = Installation::shop_live(true).await;
    shop.deploy("ghcr.io/acme/shop:2.0");
    let mut seen = Vec::new();
    for _ in 0..20 {
        shop.wait(1).await;
        let weights = shop.weights();
        if seen.last() != Some(&weights) {
            seen.push(weights);
        }
    }
    // Old release first, new release second, by container id.
    assert_eq!(
        seen,
        [
            vec![1_000],
            vec![800, 200],
            vec![600, 400],
            vec![400, 600],
            vec![200, 800],
            vec![1_000],
        ]
    );
    let deploy = shop.newest_deploy();
    assert_eq!(traffic_step(&deploy).0, StepProgress::Done);
    assert_eq!(deploy.traffic, 100);
}

#[tokio::test]
async fn without_a_proxy_the_traffic_step_is_skipped_and_says_why() {
    let shop = Installation::shop_live(false).await;
    shop.deploy("ghcr.io/acme/shop:2.0");
    shop.wait(15).await;
    let deploy = shop.newest_deploy();
    assert_eq!(
        traffic_step(&deploy),
        (
            StepProgress::Skipped,
            "No proxy: the new containers are reachable as soon as they are healthy".to_owned()
        )
    );
    let (_, data) = shop.engine.snapshot();
    assert_eq!(data.app("shop").and_then(|app| app.live), Some(2));
    assert!(shop.table().apps.is_empty(), "no table without a proxy");
}

#[tokio::test]
async fn what_the_proxy_measured_becomes_hours_and_a_usual_response_time() {
    let shop = Installation::shop_live(true).await;
    let (_, before) = shop.engine.snapshot();
    assert!(before.analytics.measuring_since.is_none());
    assert!(before.analytics.traffic.is_empty());

    let now = before.now.as_millis();
    let minute = |at: i64, requests: u64, errors: u64, p95: u32| TrafficMinute {
        app: "shop".to_owned(),
        minute: Timestamp::from_millis(at - at.rem_euclid(60_000)),
        requests,
        errors,
        p50_ms: p95 / 2,
        p95_ms: p95,
        p99_ms: p95 * 2,
    };
    // The same minute comes twice, as the proxy hands over its last hour:
    // the newer figures count once.
    shop.engine.record_traffic(vec![minute(now, 10, 0, 80)]);
    shop.engine
        .record_traffic(vec![minute(now, 40, 2, 120), minute(now + 60_000, 0, 0, 0)]);
    let (_, after) = shop.engine.snapshot();
    let analytics = after.analytics;
    assert!(analytics.measuring_since.is_some());
    let hour = analytics
        .traffic
        .iter()
        .find(|hour| hour.app == "shop")
        .unwrap();
    assert_eq!((hour.requests, hour.errors), (40, 2));
    assert_eq!(hour.p95_ms, Some(120));
    assert_eq!(analytics.response_ms, [("shop".to_owned(), 120)]);
}
