use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use havn_types::{ByteSize, ContainerId, ImageId};

use crate::{
    ArchiveStream, BuildContext, BuildStream, ContainerInfo, ContainerSpec, DiskUsage, EventStream,
    ExecSession, ExecSpec, ImageRef, ListFilter, LogOpts, LogStream, RegistryAuth, Result,
    StatsStream,
};

/// Drives the containers of one host.
///
/// Contract, checked by `havn-conformance`:
/// - an unknown id yields [`crate::RuntimeError::NotFound`];
/// - `start` on a running container and `stop` on a stopped one succeed;
/// - an operation whose flag in [`RuntimeCaps`] is off yields
///   [`crate::RuntimeError::Unsupported`].
#[async_trait]
pub trait ContainerRuntime: Send + Sync {
    /// What this runtime can do. Cheap, and constant for the runtime's lifetime.
    fn caps(&self) -> RuntimeCaps;

    /// Describes the engine and the host it runs on.
    async fn info(&self) -> Result<RuntimeInfo>;

    /// Resolve a fresh release to an immutable image when the runtime supports it.
    async fn resolve(&self, image: &ImageRef, _auth: Option<&RegistryAuth>) -> Result<ImageRef> {
        Ok(image.clone())
    }

    async fn pull(&self, image: &ImageRef, auth: Option<&RegistryAuth>) -> Result<ImageId>;
    /// Builds an image from a Git repository, streaming the build's output
    /// and ending with [`crate::BuildEvent::Built`]. A failed build ends the
    /// stream with an error. Nothing it says holds the context's token.
    async fn build(&self, context: BuildContext) -> Result<BuildStream>;

    /// Creates a container without starting it. The image must be present.
    async fn create(&self, spec: &ContainerSpec) -> Result<ContainerId>;
    async fn start(&self, id: &ContainerId) -> Result<()>;
    /// Asks the container to stop, and kills it after `grace`.
    async fn stop(&self, id: &ContainerId, grace: Duration) -> Result<()>;
    /// Removes a container. A running container needs `force`.
    async fn remove(&self, id: &ContainerId, force: bool) -> Result<()>;

    async fn inspect(&self, id: &ContainerId) -> Result<ContainerInfo>;
    async fn list(&self, filter: &ListFilter) -> Result<Vec<ContainerInfo>>;

    /// Streams samples for the given containers until the stream is dropped.
    /// A container that stops simply produces no more samples.
    async fn stats(&self, ids: &[ContainerId]) -> Result<StatsStream>;
    /// Streams container events from now on.
    async fn events(&self) -> Result<EventStream>;
    async fn logs(&self, id: &ContainerId, opts: LogOpts) -> Result<LogStream>;
    async fn exec(&self, id: &ContainerId, command: ExecSpec) -> Result<ExecSession>;

    /// What the engine keeps on disk, and what uses each part of it. Sizes
    /// that take the engine long to find out are those of a while ago.
    async fn disk_usage(&self) -> Result<DiskUsage>;
    /// Removes an image no container uses. One that a container uses is a
    /// [`crate::RuntimeError::Conflict`]; nothing is ever forced.
    async fn remove_image(&self, id: &ImageId) -> Result<()>;
    /// An image with all its layers as a tar, to look into it or to take it
    /// into another engine with [`ContainerRuntime::import_image`].
    async fn export_image(&self, image: &ImageRef) -> Result<ArchiveStream>;
    /// Takes in the exported `image`, and nothing else: an archive that holds
    /// another one, or this one under another name, is an error, and so is one
    /// that was cut off. It has to be one of the images `known`, each by the
    /// id some engine has for it. Engines can have different ids for one
    /// image: the answer is all those the archive proves to be this one's.
    async fn import_image(
        &self,
        image: &ImageRef,
        known: &[ImageId],
        archive: ArchiveStream,
    ) -> Result<Vec<ImageId>>;
    /// The file or folder `path` in a container, with all that is in it, as a
    /// tar: owners, modes, times and links are in it, and names begin with
    /// the last part of `path`. The container need not run, nor ever have.
    /// A path that is not there is an error, at the latest in the stream. An
    /// engine may end the tar early and say nothing when a file changes
    /// while it is read: whoever keeps the tar looks for its end.
    async fn copy_out(&self, id: &ContainerId, path: &str) -> Result<ArchiveStream>;
    /// Unpacks a tar into the folder `path` of a container that need not
    /// run: all of it with the owners and modes the tar gives. What is there
    /// stays, but for files of the same name. An error can leave part of it.
    async fn copy_in(&self, id: &ContainerId, path: &str, tar: ArchiveStream) -> Result<()>;
    /// The labels of a volume. One is made with the container that first
    /// mounts it, and gets that one's [`crate::labels::INSTALLATION`].
    async fn volume_labels(&self, name: &str) -> Result<BTreeMap<String, String>>;
    /// Removes a volume no container mounts, and the data in it. One that a
    /// container mounts is a [`crate::RuntimeError::Conflict`].
    async fn remove_volume(&self, name: &str) -> Result<()>;
    /// Empties the build cache. Returns the space given back.
    async fn prune_build_cache(&self) -> Result<ByteSize>;
}

/// What a runtime can do. The UI and the scheduler read these flags; they
/// never ask which engine is behind them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RuntimeCaps {
    pub web_endpoints: bool,
    pub build: bool,
    pub exec: bool,
    pub pods: bool,
    pub rootless: bool,
    pub gpu: bool,
    pub checkpoint: bool,
}

impl RuntimeCaps {
    /// The enabled capabilities by name, for display and for the API.
    pub fn names(self) -> Vec<&'static str> {
        [
            (self.build, "build"),
            (self.exec, "exec"),
            (self.pods, "pods"),
            (self.rootless, "rootless"),
            (self.gpu, "gpu"),
            (self.checkpoint, "checkpoint"),
        ]
        .into_iter()
        .filter_map(|(enabled, name)| enabled.then_some(name))
        .collect()
    }
}

/// The engine behind a runtime and the host it runs on. For display only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeInfo {
    pub engine: String,
    pub engine_version: String,
    /// The operating system containers run as (`linux`, `windows`), which
    /// is not always the host's: Docker Desktop runs Linux containers on
    /// Windows and macOS.
    pub os: String,
    pub arch: String,
    pub cpus: u32,
    pub memory: ByteSize,
}
