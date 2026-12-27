//! The mock runtime must meet the contract. This is the CI guarantee that
//! the suite, and so the engine of Havn, assumes no container engine.

#![allow(clippy::unwrap_used)] // test code; clippy only exempts `#[test]` functions

use std::sync::Arc;
use std::time::Duration;

use havn_conformance::{Fixture, run_runtime_suite};
use havn_runtime_api::ImageRef;
use havn_runtime_mock::{MockConfig, MockRuntime};

fn fixture(prefix: &str) -> Fixture {
    Fixture {
        image: ImageRef::parse("registry.example/conformance:1").unwrap(),
        command: None,
        prefix: prefix.to_owned(),
        timeout: Duration::from_secs(5),
    }
}

fn fast_mock() -> MockRuntime {
    MockRuntime::new(MockConfig {
        stats_interval: Duration::from_millis(5),
    })
}

#[tokio::test]
async fn mock_runtime_conforms() {
    run_runtime_suite(Arc::new(fast_mock()), &fixture("rt")).await;
}
