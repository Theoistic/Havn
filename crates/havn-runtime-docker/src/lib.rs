//! [`ContainerRuntime`] for Docker Engine on Linux and Docker Desktop on
//! Windows, over the engine's Unix socket or named pipe, or over any
//! connection that leads to an engine elsewhere ([`DockerRuntime::over`]).
//!
//! This is the only crate that knows the Docker API. Every bollard type
//! stops here: [`convert`] maps them to and from the types of
//! `havn-runtime-api`, and nothing else in the workspace may depend on
//! bollard (`tools/arch-check` enforces it).
//!
//! Images are built by the engine, from the files it is sent.

mod bounded;
mod building;
mod convert;
mod networks;
mod sizes;
mod socket;
mod taking_in;
mod transport;

use std::collections::{BTreeMap, HashMap};
use std::error::Error as _;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bollard::Docker;
use bollard::container::LogOutput;
use bollard::errors::Error as DockerError;
use bollard::exec::{CreateExecOptions, ResizeExecOptions, StartExecOptions, StartExecResults};
use bollard::query_parameters::{
    BuildImageOptionsBuilder, BuilderVersion, CreateContainerOptionsBuilder,
    CreateImageOptionsBuilder, DownloadFromContainerOptionsBuilder, EventsOptionsBuilder,
    ExportImageOptions, ImportImageOptions, InspectContainerOptions, InspectImageOptions,
    ListContainersOptionsBuilder, ListImagesOptions, ListVolumesOptions, LogsOptionsBuilder,
    PruneBuildOptions, RemoveContainerOptionsBuilder, RemoveImageOptionsBuilder,
    RemoveVolumeOptions, StartContainerOptions, StatsOptionsBuilder, StopContainerOptionsBuilder,
    UploadToContainerOptionsBuilder,
};
use futures_util::stream::BoxStream;
use futures_util::{Stream, StreamExt, TryStreamExt, stream};
use havn_runtime_api::{
    ArchiveStream, BuildContext, BuildEvent, BuildStream, ContainerInfo, ContainerRuntime,
    ContainerSpec, DiskUsage, EventStream, ExecEvent, ExecInput, ExecSession, ExecSpec, ImageRef,
    ListFilter, LogOpts, LogStream, RegistryAuth, Result, RuntimeCaps, RuntimeConfig, RuntimeError,
    RuntimeFactory, RuntimeInfo, StatsStream, TtySize,
};
use havn_types::{ByteSize, ContainerId, ImageId};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

use crate::bounded::Items;
use crate::networks::Networks;
use crate::sizes::Sizes;
pub use crate::socket::EngineSocket;

/// The name that selects this backend in a [`havn_runtime_api::RuntimeRegistry`].
pub const RUNTIME_NAME: &str = "docker";

pub struct DockerRuntime {
    docker: Docker,
    networks: Networks,
    caps: RuntimeCaps,
    builder: BuilderVersion,
    /// Whether the engine can limit how much swap a container uses.
    limits_swap: bool,
    sizes: Sizes,
}

impl DockerRuntime {
    /// Connects and checks that the engine answers.
    ///
    /// Without an endpoint this follows the Docker CLI: `DOCKER_HOST`, then
    /// the current context, then the platform default (the Unix socket on
    /// Linux, the `docker_engine` named pipe on Windows).
    pub async fn connect(config: &RuntimeConfig) -> Result<Self> {
        let socket = Arc::new(EngineSocket::find(config)?);
        Self::over(move || {
            let socket = socket.clone();
            async move { socket.connect().await }
        })
        .await
    }

    /// The engine at the other end of the connections `dial` makes, one for
    /// each request; checks that it answers. [`EngineSocket`] is what an
    /// engine's own machine puts at their other end.
    ///
    /// `dial` may lead to a new connection each time: what runs over one
    /// that is lost fails with `Unavailable`, and the next call dials again.
    /// So does an answer that is longer than any engine gives, or that does
    /// not come to an end.
    pub async fn over<D, F, S>(dial: D) -> Result<Self>
    where
        D: Fn() -> F + Send + Sync + 'static,
        F: Future<Output = io::Result<S>> + Send + 'static,
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let docker = transport::client(dial).map_err(unavailable)?;
        // An engine of another age than this client is spoken to in the
        // newest version both know.
        let docker = docker.negotiate_version().await.map_err(unavailable)?;
        let info = docker.info().await.map_err(unavailable)?;
        Ok(Self {
            caps: convert::caps(&info),
            builder: building::builder(&info),
            limits_swap: info.swap_limit == Some(true),
            networks: Networks::new(docker.clone()),
            sizes: Sizes::default(),
            docker,
        })
    }

    /// Fails with `NotFound` unless the container exists. Streams connect
    /// lazily, so without this an unknown id would only fail on first read.
    async fn ensure_exists(&self, id: &ContainerId) -> Result<()> {
        self.inspect(id).await.map(drop)
    }
}

/// How long to wait for the answer to a stop. The engine answers once the
/// container has ended, which may take the whole `grace`, so a long one
/// needs more than the `usual` timeout.
fn stop_timeout(usual: Duration, grace: Duration) -> Duration {
    usual.max(grace + Duration::from_secs(30))
}

/// How long to wait for the answer to what is about a whole repository or
/// image. The engine gives it once it has all the files, which takes a while
/// when they are large.
const SOURCE_TIMEOUT: Duration = Duration::from_secs(1800);
/// How long to wait until the engine has taken in what goes onto a volume,
/// which can be a whole disk.
const COPY_TIMEOUT: Duration = Duration::from_secs(12 * 3_600);

/// What went wrong in a build, without the client's own wording around it.
fn build_error(error: DockerError) -> RuntimeError {
    let lost = is_connection_lost(&error);
    let why = match error {
        DockerError::DockerStreamError { error } => error,
        other => other.to_string(),
    };
    if lost {
        RuntimeError::Unavailable(why)
    } else {
        RuntimeError::engine(why)
    }
}

fn unavailable(error: DockerError) -> RuntimeError {
    // The HTTP client says what it was doing, and leaves why it failed to
    // the source.
    RuntimeError::Unavailable(match error.source() {
        Some(why) => format!("{error}: {why}"),
        None => error.to_string(),
    })
}

/// Whether the engine could not be reached, or was lost before it had
/// answered in full.
fn is_connection_lost(error: &DockerError) -> bool {
    matches!(
        error,
        DockerError::RequestTimeoutError
            | DockerError::IOError { .. }
            | DockerError::HyperLegacyError { .. }
            | DockerError::HyperResponseError { .. }
            | DockerError::SocketNotFoundError(_)
    )
}

/// Translates an engine error. `kind` and `id` name what the call was about.
fn translate(kind: &'static str, id: &str) -> impl FnOnce(DockerError) -> RuntimeError {
    let id = id.to_owned();
    move |error| match error {
        DockerError::DockerResponseServerError {
            status_code: 404, ..
        } => RuntimeError::not_found(kind, id),
        DockerError::DockerResponseServerError {
            status_code: 409,
            message,
        } => RuntimeError::Conflict(message),
        DockerError::DockerResponseServerError {
            status_code: 400,
            message,
        } => RuntimeError::InvalidSpec(message),
        error if is_connection_lost(&error) => unavailable(error),
        other => RuntimeError::engine(other),
    }
}

/// For calls that are not about one container or image.
fn engine_error(error: DockerError) -> RuntimeError {
    translate("resource", "")(error)
}

#[async_trait]
impl ContainerRuntime for DockerRuntime {
    fn caps(&self) -> RuntimeCaps {
        self.caps
    }

    async fn info(&self) -> Result<RuntimeInfo> {
        let info = self.docker.info().await.map_err(engine_error)?;
        Ok(convert::runtime_info(&info))
    }

    async fn resolve(&self, image: &ImageRef, auth: Option<&RegistryAuth>) -> Result<ImageRef> {
        if image.as_str().contains('@') {
            return Ok(image.clone());
        }
        self.pull(image, auth).await?;
        let inspected = self
            .docker
            .inspect_image(&convert::pull_reference(image), None::<InspectImageOptions>)
            .await
            .map_err(engine_error)?;
        let name = image.as_str();
        let repo = match name.rsplit_once(':') {
            Some((repo, tag)) if !tag.contains('/') => repo,
            _ => name,
        };
        let canonical = |repo: &str| -> String {
            let repo = repo.strip_prefix("docker.io/").unwrap_or(repo);
            if repo.contains('/') {
                repo.to_owned()
            } else {
                format!("library/{repo}")
            }
        };
        let digest = inspected
            .repo_digests
            .unwrap_or_default()
            .into_iter()
            .filter_map(|s| {
                s.split_once('@')
                    .filter(|(r, _)| canonical(r) == canonical(repo))
                    .map(|(_, digest)| digest.to_owned())
            })
            .next()
            .ok_or_else(|| {
                RuntimeError::engine(
                    "Docker did not return a repository digest for the pulled image",
                )
            })?;
        ImageRef::parse(&format!("{repo}@{digest}"))
    }

    async fn pull(&self, image: &ImageRef, auth: Option<&RegistryAuth>) -> Result<ImageId> {
        let reference = convert::pull_reference(image);
        let options = CreateImageOptionsBuilder::new()
            .from_image(&reference)
            .build();
        let credentials = auth.map(convert::credentials);

        let (docker, items) = Items::of(&self.docker);
        let mut progress = docker.create_image(Some(options), None, credentials);
        while let Some(step) = progress
            .try_next()
            .await
            .map_err(translate("image", &reference))?
        {
            items.taken();
            // A failed pull can arrive as a progress message, not as an error.
            if let Some(message) = step.error_detail.and_then(|detail| detail.message) {
                return Err(RuntimeError::engine(message));
            }
        }

        let inspected = self
            .docker
            .inspect_image(&reference, None::<InspectImageOptions>)
            .await
            .map_err(translate("image", &reference))?;
        Ok(ImageId::new(inspected.id.unwrap_or(reference)))
    }

    async fn build(&self, context: BuildContext) -> Result<BuildStream> {
        let mut options = BuildImageOptionsBuilder::new()
            .dockerfile(&context.dockerfile)
            .t(context.tag.as_str())
            .version(self.builder)
            .rm(true)
            .forcerm(true);
        if self.builder == BuilderVersion::BuilderBuildKit {
            // BuildKit asks whoever builds how to sign in to a registry, also
            // to one that lets everybody in. Before Docker 29 it gives up on
            // an image it has to fetch when there is nobody to ask.
            options = options.session(&uuid::Uuid::new_v4().to_string());
        }
        let options = options.build();
        let files = bollard::body_try_stream(context.files.map_ok(Into::into));
        // The engine's stream borrows the client, so a task of its own
        // reads it and passes each event on. Dropping the returned stream
        // ends the task, also during a step that prints nothing, which
        // closes the request and stops the build.
        let docker = self.docker.clone().with_timeout(SOURCE_TIMEOUT);
        let (building, items) = Items::of(&docker);
        let (events, received) = tokio::sync::mpsc::channel(64);
        tokio::spawn(async move {
            let mut said = building::Output::default();
            let mut output = building.build_image(options, None, Some(files));
            loop {
                let step = tokio::select! {
                    () = events.closed() => return,
                    step = output.next() => step,
                };
                let Some(step) = step else { break };
                items.taken();
                let lines = match step {
                    Ok(info) => said.lines(&info),
                    Err(error) => {
                        let _ = events.send(Err(build_error(error))).await;
                        return;
                    }
                };
                for line in lines {
                    if events.send(Ok(BuildEvent::Log(line))).await.is_err() {
                        return;
                    }
                }
            }
            let tag = context.tag.as_str();
            let built = docker
                .inspect_image(tag, None::<InspectImageOptions>)
                .await
                .map(|image| {
                    BuildEvent::Built(ImageId::new(image.id.unwrap_or_else(|| tag.to_owned())))
                })
                .map_err(build_error);
            let _ = events.send(built).await;
        });
        Ok(received_stream(received))
    }

    async fn export_image(&self, image: &ImageRef) -> Result<ArchiveStream> {
        let name = image.as_str().to_owned();
        self.docker
            .inspect_image(&name, None::<InspectImageOptions>)
            .await
            .map_err(translate("image", &name))?;
        // An engine can write the whole image to its disk before it answers.
        let docker = self.docker.clone().with_timeout(SOURCE_TIMEOUT);
        // A task of its own, as for a build.
        let (docker, items) = Items::of(&docker);
        let (pieces, received) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move {
            let tar = docker.export_image(&name, None::<ExportImageOptions>);
            pass_on(tar, &items, &pieces).await;
        });
        Ok(received_stream(received))
    }

    async fn import_image(
        &self,
        image: &ImageRef,
        known: &[ImageId],
        archive: ArchiveStream,
    ) -> Result<Vec<ImageId>> {
        let (archive, verdict) = taking_in::checked(archive, image, known);
        // It answers once it has taken everything in.
        let docker = self.docker.clone().with_timeout(SOURCE_TIMEOUT);
        let (docker, items) = Items::of(&docker);
        let tar = archive.map_ok(Into::into);
        let mut progress = docker.import_image_stream(ImportImageOptions::default(), tar, None);
        let taken = loop {
            match progress.try_next().await {
                Ok(Some(_)) => items.taken(),
                Ok(None) => break Ok(()),
                Err(error) => break Err(engine_error(error)),
            }
        };
        match verdict.given() {
            // The engine only knows that the archive broke off.
            Some(Err(why)) => Err(RuntimeError::engine(format!(
                "the archive is refused: {why}"
            ))),
            Some(Ok(ids)) => taken.map(|()| ids),
            None => {
                taken?;
                Err(RuntimeError::engine("the engine did not read the archive"))
            }
        }
    }

    async fn copy_out(&self, id: &ContainerId, path: &str) -> Result<ArchiveStream> {
        self.ensure_exists(id).await?;
        let options = DownloadFromContainerOptionsBuilder::new()
            .path(path)
            .build();
        let id = id.clone();
        let (docker, items) = Items::of(&self.docker);
        let (pieces, received) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move {
            let tar = docker.download_from_container(id.as_str(), Some(options));
            pass_on(tar, &items, &pieces).await;
        });
        Ok(received_stream(received))
    }

    async fn copy_in(&self, id: &ContainerId, path: &str, tar: ArchiveStream) -> Result<()> {
        // Owners are those in the tar as long as Docker is not told
        // `copyUIDGID`, which gives everything to the container's user.
        let options = UploadToContainerOptionsBuilder::new().path(path).build();
        // It answers once it has taken everything in.
        let docker = self.docker.clone().with_timeout(COPY_TIMEOUT);
        let docker = docker.with_request_modifier(bounded::last);
        let tar = bollard::body_try_stream(tar.map_ok(Into::into));
        docker
            .upload_to_container(id.as_str(), Some(options), tar)
            .await
            .map_err(translate("container", id.as_str()))
    }

    async fn create(&self, spec: &ContainerSpec) -> Result<ContainerId> {
        let mut spec = spec.clone();
        if spec.web {
            let image = self
                .docker
                .inspect_image(spec.image.as_str(), None::<InspectImageOptions>)
                .await
                .map_err(translate("image", spec.image.as_str()))?;
            let mut ports: Vec<u16> = image
                .config
                .and_then(|config| config.exposed_ports)
                .unwrap_or_default()
                .iter()
                .filter_map(|key| key.strip_suffix("/tcp")?.parse().ok())
                .collect();
            ports.sort_unstable();
            let port = ports.first().copied().unwrap_or(8080);
            spec.env.insert("PORT".into(), port.to_string());
            spec.ports.push(havn_runtime_api::PortBinding {
                container_port: port,
                host_port: Some(0),
                protocol: Default::default(),
            });
        }
        let options = CreateContainerOptionsBuilder::new()
            .name(&spec.name)
            .build();
        let _settled = self.networks.ensure(spec.networks.keys()).await?;
        let created = self
            .docker
            .create_container(Some(options), convert::create_body(&spec, self.limits_swap))
            .await
            // On create, "not found" is about the image.
            .map_err(translate("image", spec.image.as_str()))?;
        Ok(ContainerId::new(created.id))
    }

    async fn start(&self, id: &ContainerId) -> Result<()> {
        self.docker
            .start_container(id.as_str(), None::<StartContainerOptions>)
            .await
            .map(drop)
            .map_err(translate("container", id.as_str()))
    }

    async fn stop(&self, id: &ContainerId, grace: Duration) -> Result<()> {
        let seconds = i32::try_from(grace.as_secs()).unwrap_or(i32::MAX);
        let options = StopContainerOptionsBuilder::new().t(seconds).build();
        self.docker
            .clone()
            .with_timeout(stop_timeout(self.docker.timeout(), grace))
            .stop_container(id.as_str(), Some(options))
            .await
            .map(drop)
            .map_err(translate("container", id.as_str()))
    }

    async fn remove(&self, id: &ContainerId, force: bool) -> Result<()> {
        let networks = self.networks.of(id.as_str()).await;
        // With the volumes that the image declares and nobody named: the next
        // container gets new ones, so nothing would ever use these again.
        let options = RemoveContainerOptionsBuilder::new()
            .force(force)
            .v(true)
            .build();
        self.docker
            .remove_container(id.as_str(), Some(options))
            .await
            .map_err(translate("container", id.as_str()))?;
        self.networks.release(networks).await;
        Ok(())
    }

    async fn inspect(&self, id: &ContainerId) -> Result<ContainerInfo> {
        let inspected = self
            .docker
            .inspect_container(id.as_str(), None::<InspectContainerOptions>)
            .await
            .map_err(translate("container", id.as_str()))?;
        convert::container_info(inspected)
    }

    async fn list(&self, filter: &ListFilter) -> Result<Vec<ContainerInfo>> {
        let labels: Vec<String> = filter
            .labels
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .chain(filter.has_label.iter().cloned())
            .collect();
        let options = ListContainersOptionsBuilder::new()
            .all(filter.include_stopped)
            .filters(&HashMap::from([("label", labels)]))
            .build();
        let summaries = self
            .docker
            .list_containers(Some(options))
            .await
            .map_err(engine_error)?;

        // The list lacks exit codes and limits, so each container is
        // inspected. One that vanished in between is left out.
        let mut containers = Vec::with_capacity(summaries.len());
        let ids = summaries.into_iter().filter_map(|summary| summary.id);
        let mut inspections = stream::iter(ids)
            .map(|id| async move { self.inspect(&ContainerId::new(id)).await })
            .buffered(8);
        while let Some(result) = inspections.next().await {
            match result {
                Ok(info) => containers.push(info),
                Err(RuntimeError::NotFound { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(containers)
    }

    async fn stats(&self, ids: &[ContainerId]) -> Result<StatsStream> {
        let mut streams = Vec::with_capacity(ids.len());
        for id in ids {
            self.ensure_exists(id).await?;
            let options = StatsOptionsBuilder::new().stream(true).build();
            let id = id.clone();
            let (docker, items) = Items::of(&self.docker);
            let samples = docker
                .stats(id.as_str(), Some(options))
                .filter_map(move |response| {
                    items.taken();
                    let sample = match response {
                        // A stopped container reports empty stats; skip those.
                        Ok(stats) => convert::stats_sample(&id, &stats).map(Ok),
                        // The stream of a removed container just ends.
                        Err(DockerError::DockerResponseServerError {
                            status_code: 404, ..
                        }) => None,
                        Err(error) => Some(Err(translate("container", id.as_str())(error))),
                    };
                    async move { sample }
                });
            streams.push(samples.boxed());
        }
        Ok(stream::select_all(streams).boxed())
    }

    async fn events(&self) -> Result<EventStream> {
        // The engine only delivers events from the moment it has processed
        // the request, which can be after this method returns. Asking for
        // everything since "now" on the engine's own clock closes that gap.
        let info = self.docker.info().await.map_err(engine_error)?;
        let mut options =
            EventsOptionsBuilder::new().filters(&HashMap::from([("type", vec!["container"])]));
        if let Some(since) = convert::event_cursor(info.system_time.as_deref()) {
            options = options.since(&since);
        }

        let (docker, items) = Items::of(&self.docker);
        let events = docker
            .events(Some(options.build()))
            .filter_map(move |message| {
                items.taken();
                let event = match message {
                    Ok(message) => convert::event(message).map(Ok),
                    Err(error) => Some(Err(engine_error(error))),
                };
                async move { event }
            });
        Ok(events.boxed())
    }

    async fn logs(&self, id: &ContainerId, opts: LogOpts) -> Result<LogStream> {
        self.ensure_exists(id).await?;

        let tail = opts
            .tail
            .map_or_else(|| "all".to_owned(), |lines| lines.to_string());
        let mut options = LogsOptionsBuilder::new()
            .follow(opts.follow)
            .stdout(true)
            .stderr(true)
            .tail(&tail);
        if let Some(since) = opts.since {
            let seconds = i32::try_from(since.as_millis() / 1000).unwrap_or(i32::MAX);
            options = options.since(seconds);
        }

        let id = id.clone();
        let (docker, items) = Items::of(&self.docker);
        let lines = docker
            .logs(id.as_str(), Some(options.build()))
            .filter_map(move |output| {
                items.taken();
                let line = match output {
                    Ok(output) => convert::log_line(output).map(Ok),
                    Err(error) => Some(Err(translate("container", id.as_str())(error))),
                };
                async move { line }
            });
        Ok(lines.boxed())
    }

    async fn exec(&self, id: &ContainerId, command: ExecSpec) -> Result<ExecSession> {
        let tty = command.tty.is_some();
        let options = CreateExecOptions {
            cmd: Some(command.command),
            env: Some(
                command
                    .env
                    .iter()
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect(),
            ),
            working_dir: command.working_dir,
            attach_stdin: Some(true),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            tty: Some(tty),
            ..CreateExecOptions::default()
        };
        let exec = self
            .docker
            .create_exec(id.as_str(), options)
            .await
            .map_err(translate("container", id.as_str()))?
            .id;
        let started = StartExecOptions {
            detach: false,
            tty,
            output_capacity: None,
        };
        let (docker, items) = Items::of(&self.docker);
        let StartExecResults::Attached { output, input } = docker
            .start_exec(&exec, Some(started))
            .await
            .map_err(translate("exec", &exec))?
        else {
            return Err(RuntimeError::engine(
                "the engine detached a command it was asked to attach to",
            ));
        };
        let mut input = DockerExecInput {
            docker: self.docker.clone(),
            exec: exec.clone(),
            writer: input,
        };
        if let Some(size) = command.tty {
            input.resize(size).await?;
        }
        let output = output
            .filter_map(move |chunk| {
                items.taken();
                let event = match chunk {
                    Ok(LogOutput::StdOut { message } | LogOutput::Console { message }) => {
                        Some(Ok(ExecEvent::Stdout(message.to_vec())))
                    }
                    Ok(LogOutput::StdErr { message }) => {
                        Some(Ok(ExecEvent::Stderr(message.to_vec())))
                    }
                    Ok(LogOutput::StdIn { .. }) => None,
                    Err(error) => Some(Err(engine_error(error))),
                };
                async move { event }
            })
            // When the output ends the command has ended; its exit code is
            // asked for then.
            .chain(stream::once(exit_code(self.docker.clone(), exec)));
        Ok(ExecSession {
            output: output.boxed(),
            input: Box::new(input),
        })
    }

    async fn disk_usage(&self) -> Result<DiskUsage> {
        let options = ListContainersOptionsBuilder::new()
            .all(true)
            .size(true)
            .build();
        let containers = self
            .docker
            .list_containers(Some(options))
            .await
            .map_err(engine_error)?;
        let used = convert::used_images(&containers);
        let mounted = convert::mounted_volumes(&containers);
        let images = self
            .docker
            .list_images(Some(ListImagesOptions::default()))
            .await
            .map_err(engine_error)?;
        let volumes = self
            .docker
            .list_volumes(None::<ListVolumesOptions>)
            .await
            .map_err(engine_error)?
            .volumes
            .unwrap_or_default();
        let sizes = self.sizes.known(&self.docker);
        Ok(DiskUsage {
            images: images
                .into_iter()
                .map(|image| convert::image_usage(image, &used))
                .collect(),
            containers: containers
                .into_iter()
                .filter_map(convert::container_usage)
                .collect(),
            volumes: volumes
                .into_iter()
                .map(|volume| convert::volume_usage(volume, &mounted, &sizes.volumes))
                .collect(),
            build_cache: sizes.build_cache,
        })
    }

    async fn remove_image(&self, id: &ImageId) -> Result<()> {
        let remove = |reference: String| async move {
            let options = RemoveImageOptionsBuilder::new().force(false).build();
            self.docker
                .remove_image(&reference, Some(options), None)
                .await
                .map(drop)
                .map_err(translate("image", &reference))
        };
        match remove(id.as_str().to_owned()).await {
            // An image with several names is only removed by id when
            // forced, which could also untag one a container uses. Each
            // name is removed instead; the last one takes the image along,
            // unless a container uses it.
            Err(RuntimeError::Conflict(message)) if message.contains("multiple repositories") => {
                let inspected = self
                    .docker
                    .inspect_image(id.as_str(), None::<InspectImageOptions>)
                    .await
                    .map_err(translate("image", id.as_str()))?;
                for tag in inspected.repo_tags.into_iter().flatten() {
                    remove(tag).await?;
                }
                Ok(())
            }
            other => other,
        }
    }

    async fn volume_labels(&self, name: &str) -> Result<BTreeMap<String, String>> {
        let volume = self
            .docker
            .inspect_volume(name)
            .await
            .map_err(translate("volume", name))?;
        Ok(volume.labels.into_iter().collect())
    }

    async fn remove_volume(&self, name: &str) -> Result<()> {
        self.docker
            .remove_volume(name, None::<RemoveVolumeOptions>)
            .await
            .map_err(translate("volume", name))?;
        self.sizes.without_volume(name);
        Ok(())
    }

    async fn prune_build_cache(&self) -> Result<ByteSize> {
        let pruned = self
            .docker
            .prune_build(None::<PruneBuildOptions>)
            .await
            .map_err(engine_error)?;
        self.sizes.without_build_cache();
        Ok(ByteSize(
            pruned
                .space_reclaimed
                .and_then(|bytes| u64::try_from(bytes).ok())
                .unwrap_or(0),
        ))
    }
}

/// Sends what comes of `tar` on, for as long as somebody takes it.
async fn pass_on(
    tar: impl Stream<Item = std::result::Result<impl Into<Vec<u8>>, DockerError>>,
    items: &Items,
    pieces: &tokio::sync::mpsc::Sender<io::Result<Vec<u8>>>,
) {
    let mut tar = std::pin::pin!(tar);
    loop {
        let piece = tokio::select! {
            piece = tar.next() => piece,
            // Also when Docker has said nothing for long.
            () = pieces.closed() => return,
        };
        let Some(piece) = piece else { return };
        items.taken();
        let piece = piece.map(Into::into).map_err(io::Error::other);
        if pieces.send(piece).await.is_err() {
            return;
        }
    }
}

/// What a task sends. Dropping the stream tells the task to end.
fn received_stream<T: Send + 'static>(
    from: tokio::sync::mpsc::Receiver<T>,
) -> BoxStream<'static, T> {
    let next = |mut from: tokio::sync::mpsc::Receiver<T>| async move {
        from.recv().await.map(|item| (item, from))
    };
    stream::unfold(from, next).boxed()
}

/// The exit code of a command whose output has ended.
async fn exit_code(docker: Docker, exec: String) -> Result<ExecEvent> {
    let inspected = docker
        .inspect_exec(&exec)
        .await
        .map_err(translate("exec", &exec))?;
    let code = inspected
        .exit_code
        .ok_or_else(|| RuntimeError::engine("the engine did not say how the command ended"))?;
    Ok(ExecEvent::Exited { code })
}

struct DockerExecInput {
    docker: Docker,
    exec: String,
    writer: Pin<Box<dyn AsyncWrite + Send>>,
}

#[async_trait]
impl ExecInput for DockerExecInput {
    async fn write(&mut self, data: &[u8]) -> Result<()> {
        self.writer
            .write_all(data)
            .await
            .map_err(|error| RuntimeError::Unavailable(error.to_string()))
    }

    async fn resize(&mut self, size: TtySize) -> Result<()> {
        let options = ResizeExecOptions {
            height: size.rows,
            width: size.cols,
        };
        self.docker
            .resize_exec(&self.exec, options)
            .await
            .map_err(translate("exec", &self.exec))
    }
}

/// Registers the Docker runtime under [`RUNTIME_NAME`].
#[derive(Clone, Copy, Debug, Default)]
pub struct DockerFactory;

#[async_trait]
impl RuntimeFactory for DockerFactory {
    fn name(&self) -> &'static str {
        RUNTIME_NAME
    }

    async fn connect(&self, config: &RuntimeConfig) -> Result<Arc<dyn ContainerRuntime>> {
        Ok(Arc::new(DockerRuntime::connect(config).await?))
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncReadExt as _;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;
    use tokio::time::timeout;

    use super::*;

    #[tokio::test]
    async fn a_copy_that_nobody_takes_ends_also_when_docker_says_nothing() {
        let (pieces, from) = mpsc::channel(1);
        drop(from);
        let silent = stream::pending::<std::result::Result<Vec<u8>, DockerError>>();
        let items = Items::default();
        let passed = pass_on(silent, &items, &pieces);
        timeout(Duration::from_secs(5), passed).await.unwrap();
    }

    /// An engine that knows only its version, and whose builds print and ask nothing.
    /// It tells `build` the request for one, then each piece of its body as it
    /// comes, and nothing once the request is closed.
    async fn silent_engine(listener: TcpListener, build: mpsc::UnboundedSender<String>) {
        while let Ok((mut stream, _)) = listener.accept().await {
            let build = build.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                    if stream.read_buf(&mut request).await.unwrap_or(0) == 0 {
                        return;
                    }
                }
                let text = String::from_utf8_lossy(&request);
                if text.contains("pgrade: h2c") {
                    let answer =
                        "HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: h2c\r\n\r\n";
                    let _ = stream.write_all(answer.as_bytes()).await;
                    while stream.read_buf(&mut request).await.unwrap_or(0) > 0 {}
                    return;
                }
                if !text.contains("/build?") {
                    let answer = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 21\r\nConnection: close\r\n\r\n{\"ApiVersion\":\"1.44\"}";
                    let _ = stream.write_all(answer.as_bytes()).await;
                    return;
                }
                let answer = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n";
                let _ = stream.write_all(answer.as_bytes()).await;
                loop {
                    let _ = build.send(String::from_utf8_lossy(&request).into_owned());
                    request.clear();
                    if stream.read_buf(&mut request).await.unwrap_or(0) == 0 {
                        let _ = build.send(String::new());
                        return;
                    }
                }
            });
        }
    }

    /// A runtime on a [`silent_engine`], and what that engine hears.
    async fn silent() -> (DockerRuntime, mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free port");
        let address = listener.local_addr().expect("its address");
        let (build, heard) = mpsc::unbounded_channel();
        tokio::spawn(silent_engine(listener, build));
        let runtime = DockerRuntime::connect(&RuntimeConfig {
            endpoint: Some(format!("tcp://{address}")),
        })
        .await
        .expect("the engine answers");
        (runtime, heard)
    }

    fn build_of(files: ArchiveStream) -> BuildContext {
        BuildContext {
            files,
            dockerfile: "Dockerfile".to_owned(),
            tag: ImageRef::parse("registry.havn.internal/shop:abc").expect("a valid name"),
        }
    }

    #[tokio::test]
    async fn a_build_nobody_waits_for_is_stopped_while_it_prints_nothing() {
        let (runtime, mut heard) = silent().await;
        let output = runtime.build(build_of(stream::pending().boxed())).await;
        let request = heard.recv().await.expect("a request");
        assert!(request.contains("version=2"), "{request}");
        // Or Docker throws files away that it did not have at once.
        assert!(request.contains("connection: close"), "{request}");
        drop(output.expect("the build starts"));
        let closed = async { while heard.recv().await.is_some_and(|piece| !piece.is_empty()) {} };
        timeout(Duration::from_secs(5), closed)
            .await
            .expect("the request is closed");
    }

    #[tokio::test]
    async fn an_archive_goes_to_the_engine_piece_by_piece() {
        let (runtime, mut heard) = silent().await;
        let (pieces, archive) = mpsc::channel(1);
        let archive = stream::unfold(archive, |mut archive| async move {
            archive.recv().await.map(|piece| (Ok(piece), archive))
        });
        let output = runtime.build(build_of(archive.boxed()));
        let _output = output.await.expect("the build starts");
        heard.recv().await.expect("a request");
        for piece in ["first piece", "last piece"] {
            pieces.send(piece.into()).await.expect("it is taken");
            // It is there while the rest is still being made.
            let arrives =
                async { while !heard.recv().await.expect("it is open").contains(piece) {} };
            timeout(Duration::from_secs(5), arrives)
                .await
                .expect("the piece arrives");
        }
    }

    #[test]
    fn a_stop_is_waited_for_longer_than_its_grace() {
        let usual = Duration::from_secs(120);
        assert_eq!(stop_timeout(usual, Duration::from_secs(10)), usual);
        assert_eq!(
            stop_timeout(usual, Duration::from_secs(600)),
            Duration::from_secs(630)
        );
    }
}
