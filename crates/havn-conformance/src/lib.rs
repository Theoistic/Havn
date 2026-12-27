//! The contract every backend must meet, as executable checks.
//!
//! A runtime backend is done when [`run_runtime_suite`] passes against it.
//! The suite only uses `havn-runtime-api`, so it says nothing about any
//! engine.
//!
//! `tests/mock.rs` runs it in every `cargo test`. `tests/docker.rs` runs the
//! same checks against a local Docker engine and is ignored by default.
//!
//! The suite panics with a message that names the failed expectation.

mod runtime;

use std::future::Future;
use std::time::Duration;

use havn_runtime_api::{ArchiveStream, BuildContext, ContainerSpec, ImageRef};

pub use runtime::run_runtime_suite;

/// Marks everything the suite creates, so leftovers of a failed run can be found.
const SUITE_LABEL: &str = "havn.conformance";

/// What the suite needs from the environment it runs in.
#[derive(Clone, Debug)]
pub struct Fixture {
    /// An image whose container keeps running until it is stopped.
    pub image: ImageRef,
    /// The command that keeps the container alive, if the image's own does not.
    pub command: Option<Vec<String>>,
    /// Prefix for every name the suite creates. Use a different one per run
    /// that shares an engine.
    pub prefix: String,
    /// How long to wait for an event, a sample or a state change.
    pub timeout: Duration,
}

impl Fixture {
    fn container(&self, name: &str) -> ContainerSpec {
        let mut spec = ContainerSpec::new(format!("{}-{name}", self.prefix), self.image.clone());
        spec.command = self.command.clone();
        spec.labels
            .insert(SUITE_LABEL.to_owned(), self.prefix.clone());
        spec
    }

    /// A build from `files`, whose image is named after what is checked.
    fn build(&self, name: &str, files: ArchiveStream) -> BuildContext {
        let tag = format!("havn-conformance/{}:{name}", self.prefix);
        BuildContext {
            files,
            dockerfile: "Dockerfile".to_owned(),
            tag: ImageRef::parse(&tag).expect("the prefix can be part of an image's name"),
        }
    }

    async fn within<T>(&self, what: &str, future: impl Future<Output = T>) -> T {
        match tokio::time::timeout(self.timeout, future).await {
            Ok(value) => value,
            Err(_) => panic!("timed out after {:?} waiting for {what}", self.timeout),
        }
    }
}
