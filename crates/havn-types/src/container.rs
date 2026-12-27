use serde::{Deserialize, Serialize};

/// Lifecycle state of a container, reduced to what every engine can report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerState {
    Created,
    Running,
    Paused,
    Restarting,
    Exited,
    Dead,
}

impl ContainerState {
    pub const fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }
}

/// Result of a container's health check.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    /// The container has no health check, or it has not reported yet.
    #[default]
    Unknown,
    Starting,
    Healthy,
    Unhealthy,
}
