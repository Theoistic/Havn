//! The container runtime backends compiled into this binary.
//!
//! On another server only the container engine is there, and its agent hands
//! on what is said to it as it is ([`EngineHere`]). The runtime that speaks
//! to that engine is here, at the other end ([`over`]).

use std::io;
use std::sync::Arc;

use havn_link::Io;
use havn_runtime_api::{ContainerRuntime, Result, RuntimeConfig, RuntimeError, RuntimeRegistry};

/// Adding an engine means adding one line here, behind a Cargo feature.
pub fn registry() -> RuntimeRegistry {
    #[allow(unused_mut)]
    let mut registry = RuntimeRegistry::new();
    #[cfg(feature = "docker")]
    registry.register(havn_runtime_docker::DockerFactory);
    #[cfg(feature = "mock")]
    registry.register(havn_runtime_mock::MockFactory);
    registry
}

/// The runtime called `name` of an engine on another server, to which `dial`
/// makes a new connection each time.
pub async fn over<D, F, S>(name: &str, dial: D) -> Result<Arc<dyn ContainerRuntime>>
where
    D: Fn() -> F + Send + Sync + 'static,
    F: Future<Output = io::Result<S>> + Send + 'static,
    S: Io,
{
    match name {
        #[cfg(feature = "docker")]
        havn_runtime_docker::RUNTIME_NAME => Ok(Arc::new(
            havn_runtime_docker::DockerRuntime::over(dial).await?,
        )),
        // There is no engine at the other end. What it would run is made up
        // here, once the other end has been reached.
        #[cfg(feature = "mock")]
        havn_runtime_mock::RUNTIME_NAME => {
            let reached = dial().await;
            reached.map_err(|error| RuntimeError::Unavailable(error.to_string()))?;
            registry().connect(name, &RuntimeConfig::default()).await
        }
        _ => Err(RuntimeError::not_found("runtime", name)),
    }
}

/// The container engine of the server this runs on, for the Havn it joined.
pub enum EngineHere {
    #[cfg(feature = "docker")]
    Docker(havn_runtime_docker::EngineSocket),
    /// None: see [`over`].
    #[cfg(feature = "mock")]
    Mock,
}

impl EngineHere {
    /// The engine of the runtime called `name`, which need not answer yet.
    pub fn find(name: &str, config: &RuntimeConfig) -> Result<Self> {
        match name {
            #[cfg(feature = "docker")]
            havn_runtime_docker::RUNTIME_NAME => Ok(Self::Docker(
                havn_runtime_docker::EngineSocket::find(config)?,
            )),
            #[cfg(feature = "mock")]
            havn_runtime_mock::RUNTIME_NAME => Ok(Self::Mock),
            _ => Err(RuntimeError::not_found("runtime", name)),
        }
    }

    /// A new connection to its API.
    pub async fn connect(&self) -> io::Result<Box<dyn Io>> {
        match self {
            #[cfg(feature = "docker")]
            Self::Docker(socket) => Ok(Box::new(socket.connect().await?)),
            #[cfg(feature = "mock")]
            Self::Mock => Ok(Box::new(tokio::io::join(
                tokio::io::empty(),
                tokio::io::sink(),
            ))),
        }
    }
}
