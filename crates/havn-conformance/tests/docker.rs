//! The same suite against a real Docker engine.
//!
//! Ignored by default because it needs a running engine and pulls an image:
//!
//! ```text
//! cargo test -p havn-conformance --test docker -- --ignored
//! ```

#![allow(clippy::unwrap_used)] // test code; clippy only exempts `#[test]` functions

use std::io;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use havn_conformance::{Fixture, run_runtime_suite};
use havn_link::{Io, Link, Targets, serve};
use havn_runtime_api::{ImageRef, RuntimeConfig};
use havn_runtime_docker::{DockerRuntime, EngineSocket};

fn fixture(prefix: &str) -> Fixture {
    Fixture {
        image: ImageRef::parse("busybox:1.36").unwrap(),
        command: Some(vec!["sleep".to_owned(), "3600".to_owned()]),
        prefix: prefix.to_owned(),
        timeout: Duration::from_secs(30),
    }
}

/// The engine of this machine, as an agent on another server leads to it.
struct ThisMachine(EngineSocket);

#[async_trait]
impl Targets for ThisMachine {
    async fn engine(&self) -> io::Result<Box<dyn Io>> {
        Ok(Box::new(self.0.connect().await?))
    }

    async fn host(&self) -> io::Result<Vec<u8>> {
        Ok(Vec::new())
    }
}

async fn docker() -> Arc<DockerRuntime> {
    let runtime = DockerRuntime::connect(&RuntimeConfig::default())
        .await
        .expect("a Docker engine is running");
    Arc::new(runtime)
}

#[tokio::test]
#[ignore = "needs a running Docker engine"]
async fn docker_runtime_conforms() {
    run_runtime_suite(docker().await, &fixture("havn-conf-rt")).await;
}

/// The engine of another server is the same backend over a link. Here both
/// ends of the link are in this process, and the engine is the local one.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a running Docker engine"]
async fn docker_runtime_conforms_over_a_link() {
    let engine = EngineSocket::find(&RuntimeConfig::default()).expect("Docker says where it is");
    let (havn, agent) = tokio::io::duplex(64 * 1024);
    tokio::spawn(serve(agent, Arc::new(ThisMachine(engine))));
    let link = Link::new(havn);
    let runtime = DockerRuntime::over({
        let link = link.clone();
        move || {
            let link = link.clone();
            async move { link.engine().await }
        }
    })
    .await
    .expect("a Docker engine is running");
    run_runtime_suite(Arc::new(runtime), &fixture("havn-conf-link")).await;
}
