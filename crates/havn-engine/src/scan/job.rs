//! The engine work of a scan, off the tick: the scanner's container, the
//! image on its way into it, and what it answers.
//!
//! The container only waits, and ends by itself should Havn never come back.
//! Two commands run in it. The first takes the image in from its input and
//! never ends: an engine has no way to say that an input is over. So the
//! second is told how large the image is, waits until all of it is there, and
//! scans it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use havn_runtime_api::{
    ArchiveStream, ContainerRuntime, ContainerSpec, ExecEvent, ExecInput, ExecSession, ExecSpec,
    ImageRef, ListFilter, Mount, MountSource, RegistryAuth, Resources, RuntimeError,
};
use havn_types::{ByteSize, ContainerId, MilliCpu};
use havn_ui_contract::data::deploys::scan::{BEGINS, Found};

use super::{LONGEST_SECS, trivy};
use crate::builds::is_built;
use crate::ops::words;
use crate::said;

/// The volume with the scanner's list of known holes, which it fetches again
/// only when that is old.
pub const VOLUME: &str = "havn-scanner";
/// Where the scanner finds that volume.
const CACHE: &str = "/cache";
/// Where it finds the image.
const ARCHIVE: &str = "/tmp/image.tar";
/// The container of a scan, by the deploy it is for.
const LABEL: &str = "havn.scan";

/// What the scanner may use, so that the apps beside it keep theirs.
const LIMITS: Resources = Resources {
    memory: Some(ByteSize::gib(2)),
    cpu: Some(MilliCpu(1_000)),
    pids: Some(256),
};
/// The most of its report that is read, and of what it writes beside it.
const REPORT_BYTES: usize = 64 << 20;
const TROUBLE_BYTES: usize = 64 << 10;
/// How long its container lives at most: a little longer than a scan may.
const LIVES_SECS: i64 = LONGEST_SECS + 300;
/// The exit code of a program that was killed.
const KILLED: i64 = 137;
/// Said before what can take minutes and prints nothing itself.
const PULLS: &str = "Pulling the image.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Job {
    /// Scans the image of a deploy.
    Scan(Box<Order>),
    /// Removes the containers of earlier scans on `server`.
    Clear { server: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Order {
    pub deploy: u32,
    /// Where it is scanned.
    pub server: String,
    /// The image as the release names it.
    pub image: String,
    /// The ids engines have for it, if Havn built it.
    pub built: Vec<String>,
    /// The account to pull it with.
    pub auth: Option<RegistryAuth>,
    /// Exactly these images were scanned a short while ago.
    pub known: BTreeSet<String>,
    /// This installation of Havn.
    pub installation: String,
}

/// What a job learnt, for the next tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum News {
    /// For the deploy's log.
    Line { deploy: u32, text: String },
    /// The image of the deploy is exactly this one, whatever its tag points
    /// at later.
    Pinned { deploy: u32, image: String },
    /// The image could not be pulled, for `reason`.
    NotPulled { deploy: u32, reason: String },
    /// Exactly this image was scanned a short while ago.
    Known { deploy: u32, exact: String },
    /// What was found, or why there was no scan. `exact` is the image, empty
    /// when the engine does not tell one from another of the same name.
    Scanned {
        deploy: u32,
        exact: String,
        found: Result<Found, String>,
    },
    /// The containers of earlier scans on `server` are gone, unless something
    /// failed.
    Cleared {
        server: String,
        failure: Option<String>,
    },
}

impl Job {
    /// The deploy whose image it scans, if it does.
    pub(crate) fn deploy(&self) -> Option<u32> {
        match self {
            Job::Scan(order) => Some(order.deploy),
            Job::Clear { .. } => None,
        }
    }

    /// Carries the job out, telling each piece of news as it comes. `servers`
    /// gives the runtime of a server, or says why there is none.
    pub async fn perform(
        self,
        servers: impl Fn(&str) -> Result<Arc<dyn ContainerRuntime>, String>,
        tell: impl Fn(News),
    ) {
        let news = match self {
            Job::Scan(order) => match servers(&order.server) {
                Ok(runtime) => order.carry_out(&*runtime, &tell).await,
                Err(why) => News::Scanned {
                    deploy: order.deploy,
                    exact: String::new(),
                    found: Err(said(&why)),
                },
            },
            Job::Clear { server } => {
                let cleared = match servers(&server) {
                    Ok(runtime) => clear(&*runtime).await.map_err(|error| words(&error)),
                    Err(why) => Err(why),
                };
                let failure = cleared.err();
                News::Cleared { server, failure }
            }
        };
        tell(news);
    }
}

impl Order {
    async fn carry_out(self, runtime: &dyn ContainerRuntime, tell: &impl Fn(News)) -> News {
        let deploy = self.deploy;
        let line = |text: &str| {
            tell(News::Line {
                deploy,
                text: text.to_owned(),
            });
        };
        let (image, exact) = match self.exactly(runtime, &line).await {
            Ok(which) => which,
            Err(error) => return self.not_pulled(&error),
        };
        if image.as_str() != self.image {
            tell(News::Pinned {
                deploy,
                image: image.to_string(),
            });
        }
        if self.known.contains(&exact) {
            return News::Known { deploy, exact };
        }
        let mut archive = runtime.export_image(&image).await;
        // One that is named by its digest was not pulled to find that out.
        if let Err(RuntimeError::NotFound { .. }) = archive
            && !is_built(&self.image)
        {
            line(PULLS);
            if let Err(error) = runtime.pull(&image, self.auth.as_ref()).await {
                return self.not_pulled(&error);
            }
            archive = runtime.export_image(&image).await;
        }
        let found = match archive {
            Ok(archive) => {
                line(BEGINS);
                self.scan(runtime, archive, &line).await
            }
            Err(error) => Err(words(&error)),
        };
        News::Scanned {
            deploy,
            exact,
            found: found.map_err(|why| said(&why)),
        }
    }

    fn not_pulled(&self, error: &RuntimeError) -> News {
        let why = words(error);
        News::NotPulled {
            deploy: self.deploy,
            reason: said(&format!(
                "The image {} could not be pulled: {why}",
                self.image
            )),
        }
    }

    /// The image to scan and to run, which stays the same one, and what tells
    /// it from any other.
    async fn exactly(
        &self,
        runtime: &dyn ContainerRuntime,
        line: &impl Fn(&str),
    ) -> Result<(ImageRef, String), RuntimeError> {
        let named = ImageRef::parse(&self.image)?;
        if is_built(&self.image) {
            let mut ids = self.built.iter();
            let scanned = ids.find(|id| self.known.contains(*id));
            let exact = scanned.or(self.built.first()).cloned();
            return Ok((named, exact.unwrap_or_default()));
        }
        if !self.image.contains('@') {
            line(PULLS);
        }
        let pinned = runtime.resolve(&named, self.auth.as_ref()).await?;
        let digest = pinned.as_str().split_once('@').map(|(_, digest)| digest);
        let digest = digest.unwrap_or_default().to_owned();
        Ok((pinned, digest))
    }

    /// What the scanner finds in the image `archive`.
    async fn scan(
        &self,
        runtime: &dyn ContainerRuntime,
        archive: ArchiveStream,
        line: &impl Fn(&str),
    ) -> Result<Found, String> {
        let container = self.container(runtime, line).await;
        let container = container
            .map_err(|error| format!("the scanner could not be started: {}", words(&error)))?;
        // Held until the scan is over: letting go of it ends the command.
        let copying = runtime.exec(&container, take_in()).await;
        let mut copying = copying.map_err(|error| words(&error))?;
        let size = tokio::select! {
            sent = send(archive, &mut *copying.input) => sent?,
            why = broken_off(&mut copying.output) => return Err(why),
        };
        let scan = runtime.exec(&container, scan_once_there(size)).await;
        let scan = scan.map_err(|error| words(&error))?;
        let report = tokio::select! {
            report = answer(scan) => report?,
            why = broken_off(&mut copying.output) => return Err(why),
        };
        trivy::found(&report)
    }

    /// The scanner's container, started.
    async fn container(
        &self,
        runtime: &dyn ContainerRuntime,
        line: &impl Fn(&str),
    ) -> Result<ContainerId, RuntimeError> {
        let image = ImageRef::parse(trivy::IMAGE)?;
        let mut spec = ContainerSpec::new(format!("havn-scan-{}", self.deploy), image.clone());
        spec.entrypoint = Some(vec!["/bin/sh".to_owned(), "-c".to_owned()]);
        spec.command = Some(vec![format!("sleep {LIVES_SECS}")]);
        spec.labels = BTreeMap::from([(LABEL.to_owned(), self.deploy.to_string())]);
        spec.resources = LIMITS;
        let created = match self.create(runtime, &mut spec).await {
            Err(RuntimeError::NotFound { kind: "image", .. }) => {
                line("Fetching the scanner, which this server does not have yet.");
                runtime.pull(&image, None).await?;
                self.create(runtime, &mut spec).await
            }
            other => other,
        };
        let container = created?;
        runtime.start(&container).await?;
        Ok(container)
    }

    /// Creates the container of `spec` with the scanner's volume, or with one
    /// of this installation's own when another Havn on this engine has that.
    async fn create(
        &self,
        runtime: &dyn ContainerRuntime,
        spec: &mut ContainerSpec,
    ) -> Result<ContainerId, RuntimeError> {
        let mount = |volume: String| {
            vec![Mount {
                source: MountSource::Volume(volume),
                target: CACHE.to_owned(),
                read_only: false,
            }]
        };
        spec.mounts = mount(VOLUME.to_owned());
        match runtime.create(spec).await {
            Err(RuntimeError::Conflict(_)) => {
                spec.mounts = mount(format!("{VOLUME}-{}", self.installation));
                runtime.create(spec).await
            }
            other => other,
        }
    }
}

/// Puts its input into the file [`ARCHIVE`].
fn take_in() -> ExecSpec {
    let command = format!("cat > {ARCHIVE}");
    ExecSpec {
        command: ["/bin/sh", "-c", &command].map(str::to_owned).to_vec(),
        ..ExecSpec::default()
    }
}

/// Scans the file [`ARCHIVE`] once all `size` bytes of it are there.
fn scan_once_there(size: u64) -> ExecSpec {
    let script =
        format!("until [ \"$(stat -c %s {ARCHIVE})\" -ge {size} ]; do sleep 1; done; exec \"$@\"");
    let mut command = ["/bin/sh", "-c", &script, "sh"].map(str::to_owned).to_vec();
    command.extend(trivy::command(ARCHIVE, CACHE, LONGEST_SECS / 60));
    let env = trivy::ENV.map(|(name, value)| (name.to_owned(), value.to_owned()));
    ExecSpec {
        command,
        env: BTreeMap::from(env),
        ..ExecSpec::default()
    }
}

/// Sends `archive` to `input`, and says how many bytes that were.
async fn send(mut archive: ArchiveStream, input: &mut dyn ExecInput) -> Result<u64, String> {
    let mut sent = 0;
    while let Some(piece) = archive.next().await {
        let piece = piece.map_err(|error| format!("the image could not be read: {error}"))?;
        input
            .write(&piece)
            .await
            .map_err(|error| format!("the scanner takes nothing in: {}", words(&error)))?;
        sent += piece.len() as u64;
    }
    Ok(sent)
}

/// Completes when the command that takes the image in ends, which it only
/// does when something is wrong, and says what.
async fn broken_off(output: &mut BoxStream<'static, Result<ExecEvent, RuntimeError>>) -> String {
    let mut trouble = Vec::new();
    while let Some(Ok(event)) = output.next().await {
        match event {
            ExecEvent::Stdout(_) => {}
            ExecEvent::Stderr(bytes) => keep_end(&mut trouble, &bytes),
            ExecEvent::Exited { .. } => break,
        }
    }
    let why = trivy::failure(&String::from_utf8_lossy(&trouble));
    let why = why.unwrap_or_else(|| "the connection to it broke".to_owned());
    format!("the image could not be handed to the scanner: {why}")
}

/// The report that `scan` prints, or why there is none.
async fn answer(mut scan: ExecSession) -> Result<Vec<u8>, String> {
    let (mut report, mut trouble) = (Vec::new(), Vec::new());
    while let Some(event) = scan.output.next().await {
        match event.map_err(|error| words(&error))? {
            ExecEvent::Stdout(bytes) => {
                if report.len() + bytes.len() > REPORT_BYTES {
                    return Err("the scanner's report is longer than Havn reads".to_owned());
                }
                report.extend(bytes);
            }
            ExecEvent::Stderr(bytes) => keep_end(&mut trouble, &bytes),
            ExecEvent::Exited { code: 0 } => return Ok(report),
            ExecEvent::Exited { code: KILLED } => {
                return Err(
                    "the scanner was killed, as when it needs more than the 2 GiB of memory it gets"
                        .to_owned(),
                );
            }
            ExecEvent::Exited { code } => {
                let why = trivy::failure(&String::from_utf8_lossy(&trouble));
                return Err(why.unwrap_or_else(|| format!("the scanner exited with {code}")));
            }
        }
    }
    Err("the container engine did not say how the scan ended".to_owned())
}

/// Adds `bytes` to `kept`, of which only the end counts: what a program says
/// last is why it failed.
fn keep_end(kept: &mut Vec<u8>, bytes: &[u8]) {
    kept.extend_from_slice(bytes);
    let over = kept.len().saturating_sub(TROUBLE_BYTES);
    kept.drain(..over);
}

/// Removes every container a scan was given, whatever it is doing.
async fn clear(runtime: &dyn ContainerRuntime) -> Result<(), RuntimeError> {
    let filter = ListFilter {
        has_label: Some(LABEL.to_owned()),
        include_stopped: true,
        ..ListFilter::default()
    };
    for container in runtime.list(&filter).await? {
        match runtime.remove(&container.id, true).await {
            Ok(()) | Err(RuntimeError::NotFound { .. }) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn events(
        events: Vec<Result<ExecEvent, RuntimeError>>,
    ) -> BoxStream<'static, Result<ExecEvent, RuntimeError>> {
        futures_util::stream::iter(events).boxed()
    }

    #[tokio::test]
    async fn an_image_that_does_not_fit_in_the_container_says_so() {
        let full = b"cat: write error: No space left on device\n".to_vec();
        let ended = vec![
            Ok(ExecEvent::Stderr(full)),
            Ok(ExecEvent::Exited { code: 1 }),
        ];
        assert_eq!(
            broken_off(&mut events(ended)).await,
            "the image could not be handed to the scanner: cat: write error: No space left on device"
        );
        let broke = vec![Err(RuntimeError::Unavailable("reset".to_owned()))];
        assert_eq!(
            broken_off(&mut events(broke)).await,
            "the image could not be handed to the scanner: the connection to it broke"
        );
    }

    #[test]
    fn only_the_end_of_what_a_program_writes_is_kept() {
        let mut kept = vec![b'a'; TROUBLE_BYTES];
        keep_end(&mut kept, b"why");
        assert_eq!(kept.len(), TROUBLE_BYTES);
        assert!(kept.ends_with(b"why"));
    }
}
