//! The private networks containers share. One is made when the first
//! container needs it and removed with the last: Docker has room for about
//! thirty, and refuses to make another once they are used up.

use std::collections::HashMap;

use bollard::Docker;
use bollard::models::NetworkCreateRequest;
use bollard::query_parameters::{
    InspectContainerOptions, InspectNetworkOptions, ListContainersOptionsBuilder,
};
use havn_runtime_api::Result;
use tokio::sync::{Mutex, MutexGuard};

use crate::engine_error;

/// Marks the networks made here: no other is ever removed.
const LABEL: &str = "havn.network";

pub(crate) struct Networks {
    docker: Docker,
    /// Held from finding a network there until the container that needs it
    /// is made, so that none is removed in between.
    changing: Mutex<()>,
}

/// Networks stay as they are for as long as this is held.
pub(crate) type Settled<'a> = MutexGuard<'a, ()>;

impl Networks {
    pub fn new(docker: Docker) -> Self {
        Self {
            docker,
            changing: Mutex::default(),
        }
    }

    /// Makes those of `names` that are not there. They stay until what is
    /// returned is dropped, or for as long as a container has them.
    pub async fn ensure(&self, names: impl Iterator<Item = &String>) -> Result<Settled<'_>> {
        let settled = self.changing.lock().await;
        for name in names {
            if self.exists(name).await {
                continue;
            }
            let request = NetworkCreateRequest {
                name: name.clone(),
                labels: Some(HashMap::from([(LABEL.to_owned(), String::new())])),
                ..Default::default()
            };
            if let Err(error) = self.docker.create_network(request).await
                && !self.exists(name).await
            {
                return Err(engine_error(error));
            }
        }
        Ok(settled)
    }

    async fn exists(&self, name: &str) -> bool {
        let found = self
            .docker
            .inspect_network(name, None::<InspectNetworkOptions>);
        found.await.is_ok()
    }

    /// The networks the container `id` is on.
    pub async fn of(&self, id: &str) -> Vec<String> {
        self.docker
            .inspect_container(id, None::<InspectContainerOptions>)
            .await
            .ok()
            .and_then(|container| container.network_settings?.networks)
            .map(|networks| networks.into_keys().collect())
            .unwrap_or_default()
    }

    /// Removes those of `names` that were made here and that no container
    /// has any more, stopped ones included. What cannot be removed stays
    /// for the next time.
    pub async fn release(&self, names: Vec<String>) {
        for name in names {
            let _settled = self.changing.lock().await;
            if let Err(error) = self.remove_unused(&name).await {
                tracing::debug!(network = %name, %error, "an unused network stays");
            }
        }
    }

    async fn remove_unused(&self, name: &str) -> std::result::Result<(), bollard::errors::Error> {
        let network = self
            .docker
            .inspect_network(name, None::<InspectNetworkOptions>)
            .await?;
        let ours = network
            .labels
            .is_some_and(|labels| labels.contains_key(LABEL));
        let on_it = ListContainersOptionsBuilder::new()
            .all(true)
            .filters(&HashMap::from([("network", vec![name])]))
            .build();
        if ours && self.docker.list_containers(Some(on_it)).await?.is_empty() {
            self.docker.remove_network(name).await?;
        }
        Ok(())
    }
}
