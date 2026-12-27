use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{StreamExt, stream};
use havn_runtime_api::{ContainerRuntime, ListFilter, RuntimeError, StatsStream};
use havn_types::ContainerId;
use tokio_util::sync::CancellationToken;

use crate::{RateTracker, Sample};

/// How long to wait before reconnecting after the engine failed.
const RETRY_DELAY: Duration = Duration::from_secs(2);

pub type SinkError = Box<dyn std::error::Error + Send + Sync>;

/// Where an agent sends its samples.
#[async_trait]
pub trait MetricsSink: Send + Sync {
    async fn push(&self, sample: Sample) -> Result<(), SinkError>;
}

/// Samples the running containers of a node that match a filter, and feeds
/// a [`MetricsSink`].
pub struct Sampler {
    runtime: Arc<dyn ContainerRuntime>,
    filter: ListFilter,
    sink: Arc<dyn MetricsSink>,
}

enum Next {
    /// The set of running containers changed; subscribe again.
    Resubscribe,
    Stop,
}

impl Sampler {
    pub fn new(
        runtime: Arc<dyn ContainerRuntime>,
        filter: ListFilter,
        sink: Arc<dyn MetricsSink>,
    ) -> Self {
        Self {
            runtime,
            filter,
            sink,
        }
    }

    /// Runs until `shutdown` is cancelled. Engine failures are logged and
    /// retried: an agent outlives restarts of its engine.
    pub async fn run(self, shutdown: CancellationToken) {
        let mut rates = RateTracker::default();
        loop {
            match self.sample_until_change(&mut rates, &shutdown).await {
                Ok(Next::Resubscribe) => {}
                Ok(Next::Stop) => return,
                Err(error) => {
                    tracing::warn!(%error, "sampling interrupted; retrying");
                    tokio::select! {
                        () = shutdown.cancelled() => return,
                        () = tokio::time::sleep(RETRY_DELAY) => {}
                    }
                }
            }
        }
    }

    async fn sample_until_change(
        &self,
        rates: &mut RateTracker,
        shutdown: &CancellationToken,
    ) -> Result<Next, RuntimeError> {
        // Subscribe to events before listing, so a container that starts
        // in between is noticed.
        let mut events = self.runtime.events().await?;
        let running: Vec<ContainerId> = self
            .runtime
            .list(&self.filter)
            .await?
            .into_iter()
            .map(|container| container.id)
            .collect();
        rates.retain(&running);

        let mut stats: StatsStream = if running.is_empty() {
            stream::pending().boxed()
        } else {
            match self.runtime.stats(&running).await {
                Ok(stats) => stats,
                // A container went away between `list` and `stats`.
                Err(RuntimeError::NotFound { .. }) => return Ok(Next::Resubscribe),
                Err(error) => return Err(error),
            }
        };

        loop {
            tokio::select! {
                () = shutdown.cancelled() => return Ok(Next::Stop),
                event = events.next() => match event {
                    Some(Ok(event)) if event.kind.changes_running_set() => {
                        return Ok(Next::Resubscribe);
                    }
                    Some(Ok(_)) => {}
                    Some(Err(error)) => return Err(error),
                    None => {
                        return Err(RuntimeError::Unavailable(
                            "the event stream ended".to_owned(),
                        ));
                    }
                },
                sample = stats.next() => match sample {
                    Some(Ok(sample)) => self.forward(rates.observe(sample)).await,
                    Some(Err(error)) => return Err(error),
                    None => return Ok(Next::Resubscribe),
                },
            }
        }
    }

    /// A sink failure loses this sample but must not stop the sampling.
    async fn forward(&self, sample: Sample) {
        if let Err(error) = self.sink.push(sample).await {
            tracing::warn!(%error, "could not deliver metrics");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Mutex;

    use havn_runtime_api::{ContainerSpec, ImageRef};
    use havn_runtime_mock::{MockConfig, MockRuntime};

    use super::*;

    const LABEL: &str = "sampled";

    async fn start(runtime: &MockRuntime, name: &str, label: &str) -> ContainerId {
        let image = ImageRef::parse("registry.example/app:1").unwrap();
        runtime.pull(&image, None).await.unwrap();
        let mut spec = ContainerSpec::new(name, image);
        spec.labels.insert(label.to_owned(), String::new());
        let id = runtime.create(&spec).await.unwrap();
        runtime.start(&id).await.unwrap();
        id
    }

    /// The containers whose cores in use have been told.
    #[derive(Default)]
    struct Measured(Mutex<BTreeSet<ContainerId>>);

    impl Measured {
        fn has(&self, id: &ContainerId) -> bool {
            self.0.lock().unwrap().contains(id)
        }
    }

    #[async_trait]
    impl MetricsSink for Measured {
        async fn push(&self, sample: Sample) -> Result<(), SinkError> {
            if sample.cores.is_some() {
                self.0.lock().unwrap().insert(sample.container);
            }
            Ok(())
        }
    }

    async fn eventually(what: &str, check: impl Fn() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !check() {
            assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn samples_the_containers_it_is_told_to_and_picks_up_new_ones() {
        let runtime = MockRuntime::new(MockConfig {
            stats_interval: Duration::from_millis(5),
        });
        let measured = Arc::new(Measured::default());
        let shutdown = CancellationToken::new();

        let other = start(&runtime, "other", "someone.else").await;
        let first = start(&runtime, "first", LABEL).await;
        let sampler = Sampler::new(
            Arc::new(runtime.clone()),
            ListFilter {
                has_label: Some(LABEL.to_owned()),
                ..ListFilter::default()
            },
            measured.clone(),
        );
        let task = tokio::spawn(sampler.run(shutdown.clone()));

        eventually("samples for the first container", || measured.has(&first)).await;

        // Started after the sampler subscribed.
        let second = start(&runtime, "second", LABEL).await;
        eventually("samples for the second container", || measured.has(&second)).await;
        assert!(!measured.has(&other));

        shutdown.cancel();
        task.await.unwrap();
    }
}
