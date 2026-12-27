use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;

use crate::{ContainerRuntime, Result, RuntimeError};

/// How to reach an engine. Each backend documents what it reads from here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RuntimeConfig {
    /// A socket path, named pipe or URL. `None` means the backend's default.
    pub endpoint: Option<String>,
}

/// Creates runtimes of one kind. Each backend crate exports one factory.
#[async_trait]
pub trait RuntimeFactory: Send + Sync {
    /// The name operators use to select this backend, such as `docker`.
    fn name(&self) -> &'static str;
    async fn connect(&self, config: &RuntimeConfig) -> Result<Arc<dyn ContainerRuntime>>;
}

/// The backends compiled into this binary.
///
/// The binary's start-up code fills the registry; everything after that
/// selects a runtime by name. Adding an engine is one `register` call there.
#[derive(Default)]
pub struct RuntimeRegistry {
    factories: BTreeMap<&'static str, Arc<dyn RuntimeFactory>>,
}

impl RuntimeRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, factory: impl RuntimeFactory + 'static) {
        self.factories.insert(factory.name(), Arc::new(factory));
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.factories.keys().copied().collect()
    }

    pub async fn connect(
        &self,
        name: &str,
        config: &RuntimeConfig,
    ) -> Result<Arc<dyn ContainerRuntime>> {
        let factory = self
            .factories
            .get(name)
            .ok_or_else(|| RuntimeError::not_found("runtime", name))?;
        factory.connect(config).await
    }
}
