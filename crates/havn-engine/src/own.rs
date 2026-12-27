//! What this installation of Havn made, apart from what others did.
//!
//! Several can share one container engine: a second one, started to try
//! something, or one whose containers were left behind. Each has an id, kept
//! with its state and put on all it makes. What has another's id is not there
//! for this one: it is not listed, so nothing takes it for a leftover, and
//! its volumes are neither mounted nor removed.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use havn_runtime_api::{
    ArchiveStream, BuildContext, BuildStream, ContainerInfo, ContainerRuntime, ContainerSpec,
    DiskUsage, EventStream, ExecSession, ExecSpec, ImageRef, ListFilter, LogOpts, LogStream,
    MountSource, RegistryAuth, Result, RuntimeCaps, RuntimeError, RuntimeInfo, StatsStream, labels,
};
use havn_types::{ByteSize, ContainerId, ContainerState, ImageId};
use tokio::time::{Instant, sleep};

/// How long a name can be taken by a container the engine does not list yet:
/// it is still making it, and copies what the image has into its volumes.
const STILL_MADE: Duration = Duration::from_secs(60);
const LOOK_AGAIN: Duration = Duration::from_millis(500);

/// A runtime as the installation with this id uses it.
pub struct Own {
    pub runtime: Arc<dyn ContainerRuntime>,
    pub installation: String,
}

impl Own {
    /// What an earlier Havn made has no id. It is treated as this one's
    /// where the state knows it.
    fn is_anothers(&self, labels: &BTreeMap<String, String>) -> bool {
        labels
            .get(labels::INSTALLATION)
            .is_some_and(|id| *id != self.installation)
    }

    async fn is_anothers_volume(&self, name: &str) -> Result<bool> {
        match self.runtime.volume_labels(name).await {
            Ok(labels) => Ok(self.is_anothers(&labels)),
            Err(RuntimeError::NotFound { .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn is_mine(&self, labels: &BTreeMap<String, String>) -> bool {
        labels.get(labels::INSTALLATION) == Some(&self.installation)
    }

    async fn holder_of(&self, name: &str) -> Result<Option<ContainerInfo>> {
        let every = ListFilter {
            include_stopped: true,
            ..ListFilter::default()
        };
        let mut there = self.runtime.list(&every).await?.into_iter();
        Ok(there.find(|container| container.name == name))
    }
}

fn is_reached_by_name(spec: &ContainerSpec) -> bool {
    spec.networks.values().any(Option::is_some)
}

/// Why the volume or container `name` is not used. `remove`: the command that
/// a person removes it with.
fn belongs_to_another(what: &str, name: &str, remove: &str) -> RuntimeError {
    RuntimeError::Conflict(format!(
        "the {what} {name} belongs to another installation of Havn on this server, or to one that was here before. If nobody needs what is in it, remove it ({remove} {name}); otherwise choose another name"
    ))
}

#[async_trait]
impl ContainerRuntime for Own {
    async fn create(&self, spec: &ContainerSpec) -> Result<ContainerId> {
        for mount in &spec.mounts {
            if let MountSource::Volume(name) = &mount.source
                && self.is_anothers_volume(name).await?
            {
                return Err(belongs_to_another("volume", name, "docker volume rm"));
            }
        }
        let mut spec = spec.clone();
        spec.labels
            .insert(labels::INSTALLATION.to_owned(), self.installation.clone());
        let began = Instant::now();
        loop {
            let taken = match self.runtime.create(&spec).await {
                Err(taken @ RuntimeError::Conflict(_)) => taken,
                created => return created,
            };
            match self.holder_of(&spec.name).await? {
                // Both would answer to one name on one network, and an app
                // could get the database of the other installation.
                Some(holder) if self.is_anothers(&holder.labels) && is_reached_by_name(&spec) => {
                    let name = &spec.name;
                    return Err(belongs_to_another("container", name, "docker rm -f"));
                }
                // Names are for people to read: Havn goes by the labels. So
                // an app may be called the same in both.
                Some(holder)
                    if self.is_anothers(&holder.labels)
                        && !spec.name.ends_with(&self.installation) =>
                {
                    spec.name = format!("{}-{}", spec.name, self.installation);
                }
                // Asked for before a restart, and there only now. It never
                // ran, so nothing is lost by making it as it has to be now.
                Some(holder)
                    if self.is_mine(&holder.labels) && holder.state == ContainerState::Created =>
                {
                    self.runtime.remove(&holder.id, true).await?;
                }
                None if began.elapsed() < STILL_MADE => sleep(LOOK_AGAIN).await,
                _ => return Err(taken),
            }
        }
    }

    async fn list(&self, filter: &ListFilter) -> Result<Vec<ContainerInfo>> {
        let mut listed = self.runtime.list(filter).await?;
        listed.retain(|container| !self.is_anothers(&container.labels));
        Ok(listed)
    }

    async fn disk_usage(&self) -> Result<DiskUsage> {
        let mut usage = self.runtime.disk_usage().await?;
        (usage.containers).retain(|container| !self.is_anothers(&container.labels));
        (usage.volumes).retain(|volume| !self.is_anothers(&volume.labels));
        Ok(usage)
    }

    async fn volume_labels(&self, name: &str) -> Result<BTreeMap<String, String>> {
        let labels = self.runtime.volume_labels(name).await?;
        if self.is_anothers(&labels) {
            return Err(RuntimeError::not_found("volume", name));
        }
        Ok(labels)
    }

    async fn remove_volume(&self, name: &str) -> Result<()> {
        if self.is_anothers_volume(name).await? {
            return Err(RuntimeError::not_found("volume", name));
        }
        self.runtime.remove_volume(name).await
    }

    // What follows names one thing that this installation has found itself,
    // or is about the engine as a whole.

    fn caps(&self) -> RuntimeCaps {
        self.runtime.caps()
    }

    async fn info(&self) -> Result<RuntimeInfo> {
        self.runtime.info().await
    }

    async fn resolve(&self, image: &ImageRef, auth: Option<&RegistryAuth>) -> Result<ImageRef> {
        self.runtime.resolve(image, auth).await
    }

    async fn pull(&self, image: &ImageRef, auth: Option<&RegistryAuth>) -> Result<ImageId> {
        self.runtime.pull(image, auth).await
    }

    async fn build(&self, context: BuildContext) -> Result<BuildStream> {
        self.runtime.build(context).await
    }

    async fn start(&self, id: &ContainerId) -> Result<()> {
        self.runtime.start(id).await
    }

    async fn stop(&self, id: &ContainerId, grace: Duration) -> Result<()> {
        self.runtime.stop(id, grace).await
    }

    async fn remove(&self, id: &ContainerId, force: bool) -> Result<()> {
        self.runtime.remove(id, force).await
    }

    async fn inspect(&self, id: &ContainerId) -> Result<ContainerInfo> {
        self.runtime.inspect(id).await
    }

    async fn stats(&self, ids: &[ContainerId]) -> Result<StatsStream> {
        self.runtime.stats(ids).await
    }

    async fn events(&self) -> Result<EventStream> {
        self.runtime.events().await
    }

    async fn logs(&self, id: &ContainerId, opts: LogOpts) -> Result<LogStream> {
        self.runtime.logs(id, opts).await
    }

    async fn exec(&self, id: &ContainerId, command: ExecSpec) -> Result<ExecSession> {
        self.runtime.exec(id, command).await
    }

    async fn remove_image(&self, id: &ImageId) -> Result<()> {
        self.runtime.remove_image(id).await
    }

    async fn export_image(&self, image: &ImageRef) -> Result<ArchiveStream> {
        self.runtime.export_image(image).await
    }

    async fn import_image(
        &self,
        image: &ImageRef,
        known: &[ImageId],
        archive: ArchiveStream,
    ) -> Result<Vec<ImageId>> {
        self.runtime.import_image(image, known, archive).await
    }

    async fn copy_out(&self, id: &ContainerId, path: &str) -> Result<ArchiveStream> {
        self.runtime.copy_out(id, path).await
    }

    async fn copy_in(&self, id: &ContainerId, path: &str, tar: ArchiveStream) -> Result<()> {
        self.runtime.copy_in(id, path, tar).await
    }

    async fn prune_build_cache(&self) -> Result<ByteSize> {
        self.runtime.prune_build_cache().await
    }
}

#[cfg(test)]
mod tests {
    use havn_runtime_mock::MockRuntime;

    use super::*;

    const NAME: &str = "havn-db-shop";

    fn spec() -> ContainerSpec {
        ContainerSpec::new(NAME, ImageRef::parse("redis:8.12.2").unwrap())
    }

    async fn own() -> (Arc<MockRuntime>, Own) {
        let runtime = Arc::new(MockRuntime::default());
        runtime.pull(&spec().image, None).await.unwrap();
        let own = Own {
            runtime: runtime.clone(),
            installation: "one".to_owned(),
        };
        (runtime, own)
    }

    #[tokio::test]
    async fn one_asked_for_before_a_restart_is_made_again() {
        let (runtime, own) = own().await;
        let late = own.create(&spec()).await.unwrap();
        let made = own.create(&spec()).await.unwrap();
        assert_ne!(late, made);
        assert!(runtime.inspect(&late).await.is_err());
        assert_eq!(runtime.inspect(&made).await.unwrap().name, NAME);
    }

    #[tokio::test]
    async fn one_that_ran_or_is_not_havns_keeps_its_name() {
        let (runtime, own) = own().await;
        let ran = own.create(&spec()).await.unwrap();
        runtime.start(&ran).await.unwrap();
        let refused = own.create(&spec()).await;
        assert!(matches!(refused, Err(RuntimeError::Conflict(_))));
        runtime.remove(&ran, true).await.unwrap();

        let somebodys = runtime.create(&spec()).await.unwrap();
        let refused = own.create(&spec()).await;
        assert!(matches!(refused, Err(RuntimeError::Conflict(_))));
        assert!(runtime.inspect(&somebodys).await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn a_name_still_being_taken_is_waited_for() {
        let (runtime, own) = own().await;
        runtime.reserve_name(NAME, true);
        let refused = own.create(&spec()).await;
        assert!(matches!(refused, Err(RuntimeError::Conflict(_))));

        let freed = async {
            sleep(Duration::from_secs(5)).await;
            runtime.reserve_name(NAME, false);
        };
        let spec = spec();
        let (made, ()) = tokio::join!(own.create(&spec), freed);
        assert!(made.is_ok());
    }
}
