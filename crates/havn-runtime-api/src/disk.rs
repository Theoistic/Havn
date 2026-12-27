use std::collections::BTreeMap;

use havn_types::{ByteSize, ContainerId, ImageId, Timestamp};

/// What the engine keeps on the host's disk: its images, its containers'
/// own layers, its volumes and its build cache, each with who uses it.
///
/// Callers decide what counts as a leftover; this only reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiskUsage {
    pub images: Vec<ImageUsage>,
    pub containers: Vec<ContainerUsage>,
    pub volumes: Vec<VolumeUsage>,
    /// `None` when the engine keeps no build cache or does not say.
    pub build_cache: Option<ByteSize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageUsage {
    pub id: ImageId,
    /// `repository:tag` names; empty for an image nothing names any more.
    pub tags: Vec<String>,
    /// `repository@digest` names, by which a registry has it. Empty for an
    /// image that was built here.
    pub digests: Vec<String>,
    pub size: ByteSize,
    /// Containers made from it, running or not.
    pub containers: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerUsage {
    pub id: ContainerId,
    pub name: String,
    pub running: bool,
    /// What the container wrote on top of its image.
    pub size: ByteSize,
    pub labels: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeUsage {
    pub name: String,
    /// `None` when the engine does not report it.
    pub size: Option<ByteSize>,
    /// Containers that mount it, running or not.
    pub containers: u32,
    pub created: Option<Timestamp>,
    pub labels: BTreeMap<String, String>,
}
