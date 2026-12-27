//! What the containers of a server use, measured from here and handed to the
//! engine, which keeps the last minute of each.

use std::sync::Arc;

use async_trait::async_trait;
use havn_agent::{MetricsSink, Sample, Sampler, SinkError};
use havn_engine::observe::CONTAINER_LABEL;
use havn_engine::{Engine, SERVICE_LABEL, Usage};
use havn_runtime_api::{ContainerRuntime, ListFilter};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Measures the containers of `server` until `shutdown`. Only those of apps
/// and of databases have figures; what else runs there is not measured.
pub fn measure(
    engine: &Engine,
    server: &str,
    runtime: &Arc<dyn ContainerRuntime>,
    shutdown: &CancellationToken,
) -> [JoinHandle<()>; 2] {
    [CONTAINER_LABEL, SERVICE_LABEL].map(|label| {
        let measured = ListFilter {
            has_label: Some(label.to_owned()),
            ..ListFilter::default()
        };
        let sink = Arc::new(EngineSink {
            engine: engine.clone(),
            server: server.to_owned(),
        });
        let sampler = Sampler::new(Arc::clone(runtime), measured, sink);
        tokio::spawn(sampler.run(shutdown.clone()))
    })
}

struct EngineSink {
    engine: Engine,
    server: String,
}

#[async_trait]
impl MetricsSink for EngineSink {
    async fn push(&self, sample: Sample) -> Result<(), SinkError> {
        let usage = Usage {
            cores: sample.cores,
            memory: Some(sample.memory.bytes() as f64),
        };
        self.engine
            .record_usage(&self.server, sample.container, usage);
        Ok(())
    }
}
