//! What Havn asks an engine to run.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use havn_types::{ByteSize, MilliCpu};

use crate::{Result, RuntimeError};

/// A reference to an image, such as `ghcr.io/org/app:1.4.2` or `app@sha256:…`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ImageRef(String);

impl ImageRef {
    /// Rejects only what no engine accepts. Each backend validates the rest.
    pub fn parse(reference: &str) -> Result<Self> {
        if reference.is_empty() || reference.contains(char::is_whitespace) {
            return Err(RuntimeError::InvalidSpec(format!(
                "`{reference}` is not an image reference"
            )));
        }
        Ok(Self(reference.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ImageRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Credentials for a private registry.
#[derive(Clone, PartialEq, Eq)]
pub struct RegistryAuth {
    pub username: String,
    pub password: String,
}

impl fmt::Debug for RegistryAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistryAuth")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// Everything needed to create one container.
#[derive(Clone, Debug, PartialEq)]
pub struct ContainerSpec {
    /// Unique per host.
    pub name: String,
    pub image: ImageRef,
    /// Takes the place of the image's entrypoint when set. The image's own
    /// command then counts for nothing either.
    pub entrypoint: Option<Vec<String>>,
    /// Overrides the image's command when set. An entrypoint gets it as its
    /// arguments.
    pub command: Option<Vec<String>>,
    pub env: BTreeMap<String, String>,
    pub labels: BTreeMap<String, String>,
    /// Publish the image's HTTP port on an ephemeral loopback port.
    pub web: bool,
    /// Private networks, each with an optional DNS alias.
    pub networks: BTreeMap<String, Option<String>>,
    pub ports: Vec<PortBinding>,
    pub mounts: Vec<Mount>,
    pub resources: Resources,
    pub restart: RestartPolicy,
    pub health_check: Option<HealthCheck>,
}

impl ContainerSpec {
    pub fn new(name: impl Into<String>, image: ImageRef) -> Self {
        Self {
            name: name.into(),
            image,
            entrypoint: None,
            command: None,
            env: BTreeMap::new(),
            labels: BTreeMap::new(),
            web: false,
            networks: BTreeMap::new(),
            ports: Vec::new(),
            mounts: Vec::new(),
            resources: Resources::default(),
            restart: RestartPolicy::default(),
            health_check: None,
        }
    }
}

/// Limits for one container. `None` means the engine's default (usually unlimited).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Resources {
    /// With no swap on top, where the engine can limit that.
    pub memory: Option<ByteSize>,
    pub cpu: Option<MilliCpu>,
    pub pids: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PortBinding {
    pub container_port: u16,
    /// `None` leaves the port reachable only on the container's networks.
    pub host_port: Option<u16>,
    pub protocol: Protocol,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Protocol {
    #[default]
    Tcp,
    Udp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub source: MountSource,
    /// Absolute path inside the container, Unix-style on every host OS.
    pub target: String,
    pub read_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MountSource {
    /// A named volume managed by the engine.
    Volume(String),
    /// A path on the host, in the host's own notation.
    HostPath(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RestartPolicy {
    #[default]
    Never,
    OnFailure {
        max_retries: u32,
    },
    Always,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HealthCheck {
    /// Run inside the container; exit code 0 means healthy.
    pub command: Vec<String>,
    pub interval: Duration,
    pub timeout: Duration,
    pub retries: u32,
}
