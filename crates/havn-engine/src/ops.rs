//! What the engine asks of the runtime, and how it is carried out.
//!
//! Every op is safe to repeat: running a container that runs does nothing,
//! removing one that is gone does nothing. That is what lets the tick ask
//! again whenever what it sees does not match what it wants, without
//! keeping track of what it asked before a restart.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use havn_runtime_api::{
    ContainerInfo, ContainerRuntime, ContainerSpec, ImageRef, ListFilter, Mount, MountSource,
    RegistryAuth, Resources, RuntimeError, labels,
};
use havn_types::{ByteSize, ContainerId, ContainerState, MilliCpu};

use crate::builds;
use crate::config::volumes::{self, Volumes};
use crate::observe::{CONTAINER_LABEL, ONCE_LABEL, VOLUMES_LABEL, runtime_name, volumes_label};
use crate::services::{self, Failure, Report, ServiceOp};

/// What a container should be made to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// Make sure it runs: create it if it is missing (pulling its image if
    /// the engine does not have it), start it if it stopped.
    Run(RunSpec),
    /// Stop it, giving it `grace` to finish its requests, and remove it.
    Remove { container: String, grace: Duration },
    /// Stop it, giving it `grace`, and make sure it runs again.
    Restart { spec: RunSpec, grace: Duration },
    /// Make sure a one-off container for a job run or a command exists and
    /// was started. One that has run is never started again.
    RunOnce(OnceSpec),
    /// Stop a one-off container, giving it `grace`, and remove it.
    RemoveOnce { key: String, grace: Duration },
    /// Something a managed service asks of its own container.
    Service(ServiceOp),
}

impl Op {
    /// The container it is about, by its id in the snapshot or, for a
    /// one-off container, its key.
    pub fn container(&self) -> &str {
        match self {
            Op::Run(spec) | Op::Restart { spec, .. } => &spec.container,
            Op::RunOnce(spec) => &spec.key,
            Op::Remove { container, .. } => container,
            Op::RemoveOnce { key, .. } => key,
            Op::Service(op) => &op.key,
        }
    }
}

impl Op {
    /// The app and the release whose image it runs. An op that runs none has
    /// no app.
    pub(crate) fn release(&self) -> (String, u32) {
        match self {
            Op::Run(spec) | Op::Restart { spec, .. } => (spec.app.clone(), spec.release),
            Op::RunOnce(spec) => (spec.app.clone(), spec.release),
            Op::Remove { .. } | Op::RemoveOnce { .. } | Op::Service(_) => (String::new(), 0),
        }
    }

    /// Whether it is the request with `ticket` for a service.
    pub(crate) fn is_request(&self, ticket: u64) -> bool {
        matches!(self, Op::Service(service) if service.ticket == ticket)
    }
}

/// An op, and the server whose runtime is to carry it out.
#[derive(Clone, Debug, PartialEq)]
pub struct Order {
    pub server: String,
    pub op: Op,
}

/// Everything needed to create a one-off container.
#[derive(Clone, Debug, PartialEq)]
pub struct OnceSpec {
    /// What ties the container to its record.
    pub key: String,
    pub app: String,
    pub release: u32,
    pub image: String,
    /// Whether it is a Windows container.
    pub windows: bool,
    /// What it runs, as a person wrote it.
    pub command: String,
    /// Cores it may use.
    pub cpu: f64,
    pub memory: ByteSize,
    pub networks: BTreeMap<String, Option<String>>,
    /// The app's environment, as its processes get it.
    pub env: Env,
    /// The account to pull the image with, from the registry it comes from.
    pub auth: Option<RegistryAuth>,
}

/// Everything needed to create a container.
#[derive(Clone, Debug, PartialEq)]
pub struct RunSpec {
    pub web: bool,
    /// Whether it is a Windows container.
    pub windows: bool,
    /// What it runs, as a person wrote it. Empty for the image's own
    /// command.
    pub command: String,
    pub container: String,
    pub app: String,
    pub process: String,
    pub release: u32,
    pub image: String,
    /// Cores it may use.
    pub cpu: f64,
    pub memory: ByteSize,
    pub networks: BTreeMap<String, Option<String>>,
    pub volumes: Volumes,
    pub env: Env,
    /// The account to pull the image with, from the registry it comes from.
    pub auth: Option<RegistryAuth>,
}

/// The environment a container is given. Holds secrets in clear, so it
/// never prints its values.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Env(pub BTreeMap<String, String>);

impl fmt::Debug for Env {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

/// How an op ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finished {
    pub container: String,
    /// Why it did not work, in words for a person.
    pub failure: Option<String>,
    /// For a service op: how it ended, for the area that asked.
    pub service: Option<Report>,
}

impl Finished {
    /// `op` was not carried out, for `why`.
    pub(crate) fn not_done(op: &Op, why: String) -> Self {
        let container = op.container().to_owned();
        match op {
            Op::Service(op) => Self {
                container,
                failure: None,
                service: Some(Report {
                    ticket: op.ticket,
                    outcome: Err(Failure::Broke(why)),
                }),
            },
            _ => Self {
                container,
                failure: Some(why),
                service: None,
            },
        }
    }
}

/// Brings an image that Havn built, and that no registry has, to the server an
/// op is for.
#[async_trait]
pub(crate) trait Carrier: Sync {
    /// The reason it could not be brought says what to do.
    async fn bring(&self, image: &ImageRef) -> Result<(), String>;
}

/// Why an op did not work.
#[derive(Debug)]
pub(crate) enum Failed {
    Runtime(RuntimeError),
    NotCarried(String),
}

impl From<RuntimeError> for Failed {
    fn from(error: RuntimeError) -> Self {
        Self::Runtime(error)
    }
}

impl Failed {
    pub(crate) fn words(&self) -> String {
        match self {
            Self::Runtime(error) => words(error),
            Self::NotCarried(why) => why.clone(),
        }
    }
}

/// Carries out `op` on `runtime`. A stopping container gets the grace its
/// op asks for, but never more than `longest`. `wanted` says whether the
/// one-off container with a key is still to run: it may have been called off
/// while its image was pulled.
pub(crate) async fn perform(
    runtime: &dyn ContainerRuntime,
    op: Op,
    longest: Duration,
    wanted: &(dyn Fn(&str) -> bool + Sync),
    carrier: &dyn Carrier,
) -> Finished {
    let container = op.container().to_owned();
    let result = match op {
        Op::Service(op) => {
            return Finished {
                container,
                failure: None,
                service: Some(services::perform(runtime, op, longest).await),
            };
        }
        Op::Run(spec) => run(runtime, &spec, carrier).await,
        Op::Remove { container, grace } => {
            remove(runtime, CONTAINER_LABEL, &container, grace.min(longest)).await
        }
        Op::Restart { spec, grace } => restart(runtime, &spec, grace.min(longest), carrier).await,
        Op::RunOnce(spec) => run_once(runtime, &spec, wanted, carrier).await,
        Op::RemoveOnce { key, grace } => {
            remove(runtime, ONCE_LABEL, &key, grace.min(longest)).await
        }
    };
    Finished {
        container,
        failure: result.err().map(|failed| failed.words()),
        service: None,
    }
}

/// The runtime's container whose `label` is `value`, if there is one.
async fn find(
    runtime: &dyn ContainerRuntime,
    label: &str,
    value: &str,
) -> Result<Option<ContainerInfo>, RuntimeError> {
    let filter = ListFilter {
        has_label: None,
        labels: BTreeMap::from([(label.to_owned(), value.to_owned())]),
        include_stopped: true,
    };
    Ok(runtime.list(&filter).await?.into_iter().next())
}

/// Creates `container`. If the engine does not have its image, that is pulled
/// first (with `auth`), or brought by `carrier` if Havn built it.
pub(crate) async fn create(
    runtime: &dyn ContainerRuntime,
    container: &ContainerSpec,
    auth: Option<&RegistryAuth>,
    carrier: &dyn Carrier,
) -> Result<ContainerId, Failed> {
    match runtime.create(container).await {
        Err(RuntimeError::NotFound { kind: "image", .. }) => {
            let image = &container.image;
            if builds::is_built(image.as_str()) {
                carrier.bring(image).await.map_err(Failed::NotCarried)?;
            } else {
                runtime.pull(image, auth).await?;
            }
            Ok(runtime.create(container).await?)
        }
        other => Ok(other?),
    }
}

/// Makes `container` run `command` in the shell of its system, whatever the
/// image would start: an entrypoint of the image that got the command as its
/// arguments would run something else.
fn run_in_shell(container: &mut ContainerSpec, windows: bool, command: String) {
    let shell: &[&str] = if windows {
        &["cmd", "/S", "/C"]
    } else {
        &["/bin/sh", "-c"]
    };
    container.entrypoint = Some(shell.iter().map(|part| (*part).to_owned()).collect());
    container.command = Some(vec![command]);
}

async fn run(
    runtime: &dyn ContainerRuntime,
    spec: &RunSpec,
    carrier: &dyn Carrier,
) -> Result<(), Failed> {
    let there = find(runtime, CONTAINER_LABEL, &spec.container).await?;
    let id = match there {
        Some(info) if info.state.is_running() => return Ok(()),
        Some(info) if volumes_label(&info) == volumes::label(&spec.volumes) => info.id,
        // What a container mounts cannot be changed, so it is made anew.
        Some(info) => {
            runtime.remove(&info.id, false).await?;
            create(runtime, &described(spec)?, spec.auth.as_ref(), carrier).await?
        }
        None => create(runtime, &described(spec)?, spec.auth.as_ref(), carrier).await?,
    };
    Ok(runtime.start(&id).await?)
}

/// The container `spec` asks for, as the runtime is told.
fn described(spec: &RunSpec) -> Result<ContainerSpec, RuntimeError> {
    let image = ImageRef::parse(&spec.image)?;
    let mut container = ContainerSpec::new(runtime_name(&spec.container), image);
    container.web = spec.web;
    if !spec.command.is_empty() {
        run_in_shell(&mut container, spec.windows, spec.command.clone());
    }
    container.networks = spec.networks.clone();
    let mounts = spec.volumes.iter().map(|(name, mount)| Mount {
        source: MountSource::Volume(volumes::runtime_name(name)),
        target: mount.clone(),
        read_only: false,
    });
    container.mounts = mounts.collect();
    container.env = spec.env.0.clone();
    container.labels = BTreeMap::from([
        (CONTAINER_LABEL.to_owned(), spec.container.clone()),
        (labels::APP.to_owned(), spec.app.clone()),
        (labels::PROCESS.to_owned(), spec.process.clone()),
        (labels::RELEASE.to_owned(), spec.release.to_string()),
    ]);
    if !spec.volumes.is_empty() {
        let label = volumes::label(&spec.volumes);
        container.labels.insert(VOLUMES_LABEL.to_owned(), label);
    }
    container.resources = resources(spec.cpu, spec.memory);
    Ok(container)
}

fn resources(cpu: f64, memory: ByteSize) -> Resources {
    Resources {
        memory: Some(memory),
        cpu: Some(MilliCpu((cpu * 1_000.0).round() as u32)),
        pids: None,
    }
}

async fn run_once(
    runtime: &dyn ContainerRuntime,
    spec: &OnceSpec,
    wanted: &(dyn Fn(&str) -> bool + Sync),
    carrier: &dyn Carrier,
) -> Result<(), Failed> {
    let id = match find(runtime, ONCE_LABEL, &spec.key).await? {
        // Created and never started: the start was cut off.
        Some(info) if info.state == ContainerState::Created => info.id,
        // It runs, or it has run: either way it is not run again.
        Some(_) => return Ok(()),
        None => {
            let image = ImageRef::parse(&spec.image)?;
            let mut container = ContainerSpec::new(runtime_name(&spec.key), image);
            run_in_shell(&mut container, spec.windows, spec.command.clone());
            container.networks = spec.networks.clone();
            container.env = spec.env.0.clone();
            container.labels = BTreeMap::from([
                (ONCE_LABEL.to_owned(), spec.key.clone()),
                (labels::APP.to_owned(), spec.app.clone()),
                (labels::RELEASE.to_owned(), spec.release.to_string()),
            ]);
            container.resources = resources(spec.cpu, spec.memory);
            create(runtime, &container, spec.auth.as_ref(), carrier).await?
        }
    };
    // One that was called off meanwhile is removed by the next tick.
    if wanted(&spec.key) {
        runtime.start(&id).await?;
    }
    Ok(())
}

/// Stops and removes the container whose `label` is `value`, if it is there.
async fn remove(
    runtime: &dyn ContainerRuntime,
    label: &str,
    value: &str,
    grace: Duration,
) -> Result<(), Failed> {
    let Some(info) = find(runtime, label, value).await? else {
        return Ok(());
    };
    match runtime.stop(&info.id, grace).await {
        Ok(()) | Err(RuntimeError::NotFound { .. }) => {}
        Err(error) => return Err(error.into()),
    }
    match runtime.remove(&info.id, true).await {
        Ok(()) | Err(RuntimeError::NotFound { .. }) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

async fn restart(
    runtime: &dyn ContainerRuntime,
    spec: &RunSpec,
    grace: Duration,
    carrier: &dyn Carrier,
) -> Result<(), Failed> {
    if let Some(info) = find(runtime, CONTAINER_LABEL, &spec.container).await? {
        runtime.stop(&info.id, grace).await?;
    }
    run(runtime, spec, carrier).await
}

/// A runtime error as a person reads it.
pub(crate) fn words(error: &RuntimeError) -> String {
    match error {
        RuntimeError::NotFound { kind: "image", id } => {
            format!("the image {id} could not be found")
        }
        RuntimeError::Unavailable(_) => "the container engine did not answer".to_owned(),
        other => other.to_string(),
    }
}
