//! What is done off the tick for the backups of volumes: files copied out of
//! a volume and onto one, and backups read through or deleted.
//!
//! Each job can be done again from its beginning, whatever became of it the
//! first time: a restart of Havn asks for it again.

use std::io::ErrorKind;
use std::path::PathBuf;

use havn_runtime_api::{
    ContainerRuntime, ContainerSpec, ImageRef, ListFilter, Mount, MountSource, RegistryAuth,
    RuntimeError,
};
use havn_types::ContainerId;

use super::archive;
use crate::carry::Errand;
use crate::engine::Engine;
use crate::ops;
use crate::remote::Passing;

/// The label of the containers volumes are copied through, with the name of
/// the volume in the engine.
pub(crate) const COPY_LABEL: &str = "havn.copies-volume";
/// The same on those among them that a volume is filled through. While there
/// is one, the volume does not count as whole.
const FILL_LABEL: &str = "havn.fills-volume";
/// Where such a container has the volume. No image has it, so nothing of an
/// image is taken for what is on the volume.
const AT: &str = "/havn-volume";

/// A container to copy a volume through. It is made for that, never started,
/// and removed right after, so it can be made of any image: the engine reads
/// and writes the files itself.
#[derive(Clone, Debug)]
pub(crate) struct Helper {
    /// The name of the volume in the engine.
    pub volume: String,
    /// The app whose image that is, and the release.
    pub app: String,
    pub release: u32,
    pub image: ImageRef,
    pub auth: Option<RegistryAuth>,
}

#[derive(Clone, Debug)]
pub(crate) enum Job {
    /// Copies all that is on the volume into `file`, by way of `data_dir`.
    /// One that the engine does not have is an empty one, unless it
    /// `must_be_there`.
    Take {
        helper: Helper,
        file: PathBuf,
        data_dir: PathBuf,
        must_be_there: bool,
    },
    /// Reads the backup in `file` through.
    Check { file: PathBuf },
    /// Has the volume hold what is in the backup `file` and nothing else.
    Put { helper: Helper, file: PathBuf },
    /// Nothing: that it goes out means that the state is on disk.
    WriteDown,
}

impl Job {
    /// Whether it goes out only once a state that knows of it is on disk,
    /// however long that takes.
    pub(super) fn once_saved(&self) -> bool {
        matches!(self, Self::Put { .. } | Self::WriteDown)
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Chore {
    /// For the operation of `volume`, which is on `server`.
    Step {
        volume: String,
        server: String,
        job: Box<Job>,
    },
    Drop(Vec<PathBuf>),
}

#[derive(Clone, Debug)]
pub(crate) enum Done {
    /// How large the backup is, if one was taken.
    Step(String, Result<Option<u64>, Failure>),
    Dropped,
}

#[derive(Clone, Debug)]
pub(crate) struct Failure {
    /// In words that follow a colon.
    pub why: String,
    /// The engine did not answer. It may later.
    pub again: bool,
    /// What was on the volume before may be there no more.
    pub touched: bool,
}

impl Failure {
    fn new(why: String) -> Self {
        Self {
            why,
            again: false,
            touched: false,
        }
    }

    fn after_touching(self) -> Self {
        Self {
            touched: true,
            ..self
        }
    }
}

impl From<RuntimeError> for Failure {
    fn from(error: RuntimeError) -> Self {
        ops::Failed::Runtime(error).into()
    }
}

impl From<ops::Failed> for Failure {
    fn from(failed: ops::Failed) -> Self {
        Self {
            again: matches!(failed, ops::Failed::Runtime(RuntimeError::Unavailable(_))),
            ..Self::new(failed.words())
        }
    }
}

impl From<String> for Failure {
    fn from(why: String) -> Self {
        Self::new(why)
    }
}

impl Chore {
    pub(super) fn drop(files: Vec<PathBuf>) -> Self {
        Self::Drop(files)
    }

    pub(crate) async fn perform(self, engine: Engine) -> Done {
        match self {
            Chore::Step {
                volume,
                server,
                job,
            } => {
                let came = job.perform(&engine, &server).await;
                if let Err(Failure { why, .. }) = &came {
                    tracing::warn!(volume, %why, "a step of a volume's backup or restore failed");
                }
                Done::Step(volume, came)
            }
            Chore::Drop(files) => {
                for file in files {
                    match tokio::fs::remove_file(&file).await {
                        Err(error) if error.kind() != ErrorKind::NotFound => {
                            tracing::warn!(file = %file.display(), %error, "could not delete a backup of a volume");
                        }
                        _ => {}
                    }
                }
                Done::Dropped
            }
        }
    }
}

impl Job {
    /// Carries it out for a volume on `server`.
    async fn perform(self, engine: &Engine, server: &str) -> Result<Option<u64>, Failure> {
        let runtime = || {
            let runtime = engine.inner.servers.runtime(server);
            runtime.map_err(|why| Failure::from(RuntimeError::Unavailable(why)))
        };
        let errand = |helper: &Helper, runtime| Errand {
            engine,
            server,
            runtime,
            app: helper.app.clone(),
            release: helper.release,
        };
        match self {
            Job::Take {
                helper,
                file,
                data_dir,
                must_be_there,
            } => {
                let runtime = runtime()?;
                if must_be_there {
                    helper.is_there(&*runtime).await?;
                }
                let errand = errand(&helper, &*runtime);
                helper.take(&errand, file, data_dir).await.map(Some)
            }
            Job::Check { file } => {
                archive::check(&file).await?;
                Ok(None)
            }
            Job::Put { helper, file } => {
                let runtime = runtime()?;
                let errand = errand(&helper, &*runtime);
                helper.put(&errand, file).await.map(|()| None)
            }
            Job::WriteDown => Ok(None),
        }
    }
}

impl Helper {
    /// The container without the volume.
    fn bare(&self) -> ContainerSpec {
        let name = format!("havn-copy-{}", self.volume);
        let mut spec = ContainerSpec::new(name, self.image.clone());
        spec.labels
            .insert(COPY_LABEL.to_owned(), self.volume.clone());
        // An engine makes no container without a command, and an image need
        // not have one.
        spec.command = Some(vec!["true".to_owned()]);
        spec
    }

    fn mounting(&self, read_only: bool) -> ContainerSpec {
        let mut spec = self.bare();
        if !read_only {
            spec.labels
                .insert(FILL_LABEL.to_owned(), self.volume.clone());
        }
        spec.mounts.push(Mount {
            source: MountSource::Volume(self.volume.clone()),
            target: AT.to_owned(),
            read_only,
        });
        spec
    }

    async fn make(
        &self,
        errand: &Errand<'_>,
        spec: &ContainerSpec,
    ) -> Result<ContainerId, ops::Failed> {
        ops::create(errand.runtime, spec, self.auth.as_ref(), errand).await
    }

    /// An engine makes a volume that it does not have when a container
    /// mounts it: a copy of that would pass for a backup of what was on it.
    async fn is_there(&self, runtime: &dyn ContainerRuntime) -> Result<(), Failure> {
        match runtime.volume_labels(&self.volume).await {
            Ok(_) => Ok(()),
            Err(RuntimeError::NotFound { .. }) => Err(Failure::new(format!(
                "the container engine has no volume {} any more, so what was on it is only in its earlier backups. Restore one of them over it",
                self.volume
            ))),
            Err(error) => Err(error.into()),
        }
    }

    async fn take(
        &self,
        errand: &Errand<'_>,
        file: PathBuf,
        data_dir: PathBuf,
    ) -> Result<u64, Failure> {
        let runtime = errand.runtime;
        clear(runtime, &self.volume).await?;
        let container = self.make(errand, &self.mounting(true)).await?;
        let taken = async {
            let passing = Passing::new(&data_dir, &self.volume)?;
            let partial = passing.file("tar.gz");
            let tar = runtime.copy_out(&container, AT).await?;
            let size = archive::write(tar, partial.clone()).await?;
            let cannot =
                |error: std::io::Error| format!("cannot write {}: {error}", file.display());
            if let Some(folder) = file.parent() {
                tokio::fs::create_dir_all(folder).await.map_err(cannot)?;
            }
            tokio::fs::rename(&partial, &file).await.map_err(cannot)?;
            Ok(size)
        }
        .await;
        // One that stays is cleared away before the next copy of the volume,
        // and before it is deleted.
        if let Err(error) = remove(runtime, &container).await {
            tracing::warn!(%container, %error, "could not remove the container a volume was copied through");
        }
        taken
    }

    async fn put(&self, errand: &Errand<'_>, file: PathBuf) -> Result<(), Failure> {
        let runtime = errand.runtime;
        clear(runtime, &self.volume).await?;
        // Whatever is wrong with the image shows now, before anything is
        // lost. Not with the volume: an engine makes one that is not there,
        // and an empty one would pass for whole.
        let container = self.make(errand, &self.bare()).await?;
        remove(runtime, &container).await?;
        // A volume that is made anew holds nothing that is not in the backup.
        match runtime.remove_volume(&self.volume).await {
            Ok(()) | Err(RuntimeError::NotFound { .. }) => {}
            Err(RuntimeError::Conflict(_)) => {
                return Err(Failure::new("another container has it open".to_owned()));
            }
            Err(error) => return Err(Failure::from(error).after_touching()),
        }
        let filled = self.fill(errand, file).await;
        if filled.is_err() {
            // A part of the files must not pass for all of them. If this fails
            // too, the container it was filled through is still there.
            let _ = clear(runtime, &self.volume).await;
        }
        filled.map_err(Failure::after_touching)
    }

    /// Makes the volume, and puts what is in `file` on it. It is whole once
    /// the container it was filled through is gone.
    async fn fill(&self, errand: &Errand<'_>, file: PathBuf) -> Result<(), Failure> {
        let runtime = errand.runtime;
        let container = self.make(errand, &self.mounting(false)).await?;
        // Names in the tar begin with the folder it was read at, so that the
        // owner and the mode of the volume itself are put back too.
        let (tar, reading) = archive::unpacked(file);
        let put = runtime.copy_in(&container, "/", tar).await;
        if let Some(why) = reading.failure().await {
            return Err(Failure::new(why));
        }
        put?;
        Ok(remove(runtime, &container).await?)
    }
}

/// The containers on which `label` names the volume.
fn labelled(label: &str, volume: &str) -> ListFilter {
    ListFilter {
        labels: [(label.to_owned(), volume.to_owned())].into(),
        include_stopped: true,
        ..ListFilter::default()
    }
}

/// Whether the volume is whole: the connection may have broken while it was
/// filled from a backup.
pub(crate) async fn is_filled(
    runtime: &dyn ContainerRuntime,
    volume: &str,
) -> Result<bool, RuntimeError> {
    let fill = runtime.list(&labelled(FILL_LABEL, volume)).await?;
    Ok(fill.is_empty())
}

/// Removes what an earlier job left of itself, also a volume that it did not
/// fill to the end: nothing else is to have the volume open.
pub(crate) async fn clear(
    runtime: &dyn ContainerRuntime,
    volume: &str,
) -> Result<(), RuntimeError> {
    for left in runtime.list(&labelled(COPY_LABEL, volume)).await? {
        remove(runtime, &left.id).await?;
        if left.labels.contains_key(FILL_LABEL) {
            gone(runtime.remove_volume(volume).await)?;
        }
    }
    Ok(())
}

async fn remove(
    runtime: &dyn ContainerRuntime,
    container: &ContainerId,
) -> Result<(), RuntimeError> {
    gone(runtime.remove(container, true).await)
}

/// What is not there any more need not be removed.
fn gone(removed: Result<(), RuntimeError>) -> Result<(), RuntimeError> {
    match removed {
        Err(RuntimeError::NotFound { .. }) => Ok(()),
        removed => removed,
    }
}
