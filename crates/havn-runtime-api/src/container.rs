use std::collections::BTreeMap;

use havn_types::{ContainerId, ContainerState, HealthState};

use crate::{ImageRef, Resources};

/// What an engine reports about one container.
#[derive(Clone, Debug, PartialEq)]
pub struct ContainerInfo {
    pub id: ContainerId,
    pub name: String,
    pub image: ImageRef,
    pub state: ContainerState,
    pub endpoint: Option<std::net::SocketAddr>,
    pub health: HealthState,
    pub labels: BTreeMap<String, String>,
    pub resources: Resources,
    /// Set once the container has exited.
    pub exit_code: Option<i64>,
}

/// Selects containers in [`crate::ContainerRuntime::list`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListFilter {
    /// A container matches when it carries every one of these labels.
    pub labels: BTreeMap<String, String>,
    /// Require this key, regardless of its value.
    pub has_label: Option<String>,
    /// Include containers that are not running.
    pub include_stopped: bool,
}

impl ListFilter {
    pub fn matches(&self, info: &ContainerInfo) -> bool {
        (self.include_stopped || info.state.is_running())
            && self
                .has_label
                .as_ref()
                .is_none_or(|key| info.labels.contains_key(key))
            && self
                .labels
                .iter()
                .all(|(key, value)| info.labels.get(key) == Some(value))
    }
}
