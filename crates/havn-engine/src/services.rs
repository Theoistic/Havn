//! What managed databases ask of the runtime, and how it is carried out.
//!
//! Database containers are not app containers: they carry
//! [`SERVICE_LABEL`] rather than the app labels, so the cluster mirror and
//! the reconciler never see them, and the database area watches them
//! itself. Each request carries a ticket; its [`Report`] comes back with
//! the same ticket on a later tick, through [`crate::ops::Finished`].
//!
//! Like every op, each action is safe to repeat: making sure a container
//! runs, removing one that is gone, discarding a file that is not there.

mod carry;

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use havn_runtime_api::{
    ContainerInfo, ContainerRuntime, ContainerSpec, ExecEvent, ExecSession, ExecSpec, ImageRef,
    ListFilter, Result as RuntimeResult, RuntimeError,
};
use havn_types::ContainerId;

pub(crate) use carry::sweep;

/// The label that ties a runtime container to a managed service.
pub const SERVICE_LABEL: &str = "havn.service";

/// The label that says what such a container runs and where its data is. One
/// without it was made by a Havn that never changed either.
pub(crate) const PLACE_LABEL: &str = "havn.place";

/// The most of a command's output that is kept. A query that prints more
/// is answered with an error rather than a part of its rows.
pub const OUTPUT_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Clone, PartialEq)]
pub struct ServiceOp {
    /// The service container it is about: `db:pg-shop`.
    pub key: String,
    pub ticket: u64,
    /// What its [`PLACE_LABEL`] may say. One that says anything else is not
    /// touched. Empty: anything.
    pub places: Vec<String>,
    pub action: Action,
}

#[derive(Clone, PartialEq)]
pub enum Action {
    /// Make sure the container runs: create it from `spec` if it is
    /// missing, start it if it stopped. With `replace`, a container that
    /// is there is removed first, so a changed spec takes effect; its
    /// volumes stay. So is one whose place is not the one in `spec`. `dirs`
    /// are made on the host first, for bind mounts.
    Ensure {
        spec: Box<ContainerSpec>,
        replace: bool,
        dirs: Vec<PathBuf>,
    },
    /// Run a command in it, which may be about `files`. After `limit` Havn
    /// stops waiting for it.
    Exec {
        command: Vec<String>,
        env: BTreeMap<String, String>,
        files: Vec<File>,
        limit: Duration,
    },
    /// Remove the container, and `volume` with everything on it.
    Destroy { volume: Option<String> },
    /// Remove `volume` with everything on it. No container is touched.
    DestroyVolume { volume: String },
    /// Copy a file on the host, making the directory it goes to.
    Copy { from: PathBuf, to: PathBuf },
    /// Delete a file or a directory on the host, with what was fetched of a
    /// file that never became whole.
    Discard { path: PathBuf },
    /// Nothing: that it goes out means that the state is on disk.
    WriteDown,
}

/// A file on the server Havn runs on that a command in a container reads or
/// makes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub path: PathBuf,
    /// The command makes it: its size is reported, and its absence is a
    /// failure.
    pub made: bool,
    /// Where it is in the container, if that is on another server. No folder
    /// of this one is mounted there, so Havn carries the file there or back.
    pub carried: Option<String>,
}

/// Container specs and commands carry passwords in their environment, so
/// only the names of those variables are printed.
impl fmt::Debug for ServiceOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let action = match &self.action {
            Action::Ensure { spec, replace, .. } => {
                format!("Ensure {} (replace: {replace})", spec.image)
            }
            Action::Exec { command, env, .. } => format!(
                "Exec {:?} with {:?}",
                command.first(),
                env.keys().collect::<Vec<_>>()
            ),
            Action::Destroy { volume } => format!("Destroy (volume {volume:?})"),
            Action::DestroyVolume { volume } => format!("Destroy the volume {volume}"),
            Action::Copy { from, to } => format!("Copy {} to {}", from.display(), to.display()),
            Action::Discard { path } => format!("Discard {}", path.display()),
            Action::WriteDown => "WriteDown".to_owned(),
        };
        f.debug_struct("ServiceOp")
            .field("key", &self.key)
            .field("ticket", &self.ticket)
            .field("action", &action)
            .finish()
    }
}

/// How a service op ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub ticket: u64,
    pub outcome: Result<Done, Failure>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Done {
    /// The runtime container a command ran in.
    pub container: Option<ContainerId>,
    pub code: i64,
    pub stdout: String,
    pub stderr: String,
    /// More was printed than [`OUTPUT_LIMIT`].
    pub truncated: bool,
    /// The size of the files the command produced.
    pub bytes: Option<u64>,
    pub millis: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The container is not there, or does not run.
    Missing,
    /// It is there, but its [`PLACE_LABEL`] says this, which is not where it
    /// may be. Nothing was done to it.
    Elsewhere(String),
    /// Anything else, in words for a person.
    Broke(String),
}

impl Failure {
    pub fn words(&self) -> String {
        match self {
            Failure::Missing => "its container is not running".to_owned(),
            Failure::Elsewhere(place) => format!("its container runs {place}"),
            Failure::Broke(why) => why.clone(),
        }
    }
}

/// Carries out `op` on `runtime`.
pub async fn perform(runtime: &dyn ContainerRuntime, op: ServiceOp, grace: Duration) -> Report {
    let outcome = match op.action {
        Action::Ensure {
            spec,
            replace,
            dirs,
        } => {
            let found = find_at(runtime, &op.key, &op.places).await;
            match found {
                Ok(found) => ensure(runtime, found, &spec, replace, &dirs, grace).await,
                Err(failure) => Err(failure),
            }
        }
        Action::Exec {
            command,
            env,
            files,
            limit,
        } => {
            let done = async {
                let found = find_at(runtime, &op.key, &op.places).await?;
                exec(runtime, found, command, env, &files, limit).await
            };
            tokio::time::timeout(limit, done)
                .await
                .unwrap_or_else(|_| Err(Failure::Broke(overdue(limit))))
        }
        Action::Destroy { volume } => destroy(runtime, &op.key, volume.as_deref(), grace).await,
        Action::DestroyVolume { volume } => destroy_volume(runtime, &volume).await,
        Action::WriteDown => Ok(Done::default()),
        Action::Copy { from, to } => {
            on_disk(move || {
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::copy(&from, &to).map(drop)
            })
            .await
        }
        Action::Discard { path } => {
            on_disk(move || {
                let gone = if path.is_dir() {
                    std::fs::remove_dir_all(&path)
                } else {
                    let _ = std::fs::remove_file(carry::part_of(&path));
                    std::fs::remove_file(&path)
                };
                match gone {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    other => other,
                }
            })
            .await
        }
    };
    Report {
        ticket: op.ticket,
        outcome,
    }
}

/// The runtime's container for service `key`, if there is one.
async fn find(
    runtime: &dyn ContainerRuntime,
    key: &str,
) -> Result<Option<ContainerInfo>, RuntimeError> {
    let filter = ListFilter {
        has_label: None,
        labels: BTreeMap::from([(SERVICE_LABEL.to_owned(), key.to_owned())]),
        include_stopped: true,
    };
    Ok(runtime.list(&filter).await?.into_iter().next())
}

/// The same, if it is at one of `places`.
async fn find_at(
    runtime: &dyn ContainerRuntime,
    key: &str,
    places: &[String],
) -> Result<Option<ContainerInfo>, Failure> {
    let found = find(runtime, key).await.map_err(|error| broke(&error))?;
    let place = found.as_ref().and_then(|info| info.labels.get(PLACE_LABEL));
    match place {
        Some(place) if !places.is_empty() && !places.contains(place) => {
            Err(Failure::Elsewhere(place.clone()))
        }
        _ => Ok(found),
    }
}

fn broke(error: &RuntimeError) -> Failure {
    Failure::Broke(match error {
        RuntimeError::NotFound { kind: "image", id } => {
            format!("the image {id} could not be found")
        }
        RuntimeError::Unavailable(_) => "the container engine did not answer".to_owned(),
        other => other.to_string(),
    })
}

async fn ensure(
    runtime: &dyn ContainerRuntime,
    found: Option<ContainerInfo>,
    spec: &ContainerSpec,
    replace: bool,
    dirs: &[PathBuf],
    grace: Duration,
) -> Result<Done, Failure> {
    for dir in dirs {
        std::fs::create_dir_all(dir).map_err(|error| {
            Failure::Broke(format!("{} could not be made: {error}", dir.display()))
        })?;
    }
    let moved = |info: &ContainerInfo| {
        let place = info.labels.get(PLACE_LABEL);
        place.is_some() && place != spec.labels.get(PLACE_LABEL)
    };
    match found {
        Some(info) if replace || moved(&info) => {
            remove(runtime, &info, grace).await?;
        }
        Some(info) if info.state.is_running() => return Ok(Done::default()),
        Some(info) => {
            runtime
                .start(&info.id)
                .await
                .map_err(|error| broke(&error))?;
            return Ok(Done::default());
        }
        None => {}
    }
    let id = match runtime.create(spec).await {
        // The engine does not have the image yet.
        Err(RuntimeError::NotFound { kind: "image", .. }) => {
            let image = ImageRef::parse(spec.image.as_str()).map_err(|error| broke(&error))?;
            runtime
                .pull(&image, None)
                .await
                .map_err(|error| broke(&error))?;
            runtime.create(spec).await
        }
        other => other,
    }
    .map_err(|error| broke(&error))?;
    runtime.start(&id).await.map_err(|error| broke(&error))?;
    Ok(Done::default())
}

/// Only the waiting ends: a runtime cannot stop a command it started in a
/// container.
fn overdue(limit: Duration) -> String {
    let (count, unit) = match limit.as_secs() {
        secs if secs >= 7_200 => (secs / 3_600, "hours"),
        secs if secs >= 120 => (secs / 60, "minutes"),
        secs => (secs, "seconds"),
    };
    format!("it did not finish within {count} {unit}, and may still be running in the container")
}

async fn exec(
    runtime: &dyn ContainerRuntime,
    found: Option<ContainerInfo>,
    command: Vec<String>,
    env: BTreeMap<String, String>,
    files: &[File],
    limit: Duration,
) -> Result<Done, Failure> {
    let info = match found {
        Some(info) if info.state.is_running() => info,
        _ => return Err(Failure::Missing),
    };
    let done = exec_with(runtime, &info.id, command, env, files, limit).await;
    for there in files.iter().filter_map(|file| file.carried.as_deref()) {
        carry::remove(runtime, &info.id, there).await;
    }
    done
}

/// Runs a command in the container `id` with its `files` in place, and has
/// those that it made on this server afterwards.
async fn exec_with(
    runtime: &dyn ContainerRuntime,
    id: &ContainerId,
    command: Vec<String>,
    env: BTreeMap<String, String>,
    files: &[File],
    limit: Duration,
) -> Result<Done, Failure> {
    for file in files {
        match &file.carried {
            Some(there) if file.made => carry::make_folder(runtime, id, there, limit).await?,
            Some(there) => carry::put(runtime, id, &file.path, there).await?,
            None => {}
        }
    }
    let mut done = run(runtime, id, command, env).await?;
    if done.code != 0 {
        return Ok(done);
    }
    for file in files.iter().filter(|file| file.made) {
        if let Some(there) = &file.carried {
            carry::fetch(runtime, id, there, &file.path).await?;
        }
        let size = std::fs::metadata(&file.path).map_err(|_| {
            Failure::Broke(format!(
                "it said it was done, but wrote no {}",
                file.path.display()
            ))
        })?;
        done.bytes = Some(done.bytes.unwrap_or_default() + size.len());
    }
    Ok(done)
}

/// Begins a command in the container `id`.
async fn begin(
    runtime: &dyn ContainerRuntime,
    id: &ContainerId,
    command: Vec<String>,
    env: BTreeMap<String, String>,
) -> Result<ExecSession, Failure> {
    let spec = ExecSpec {
        command,
        env,
        working_dir: None,
        tty: None,
    };
    runtime.exec(id, spec).await.map_err(|error| match error {
        RuntimeError::NotFound {
            kind: "container", ..
        }
        | RuntimeError::Conflict(_) => Failure::Missing,
        error => broke(&error),
    })
}

async fn run(
    runtime: &dyn ContainerRuntime,
    id: &ContainerId,
    command: Vec<String>,
    env: BTreeMap<String, String>,
) -> Result<Done, Failure> {
    let began = Instant::now();
    let session = begin(runtime, id, command, env).await?;
    // Nothing is sent to the command: it reads no input.
    drop(session.input);
    let done = finish(session.output).await?;
    Ok(Done {
        container: Some(id.clone()),
        millis: u32::try_from(began.elapsed().as_millis()).unwrap_or(u32::MAX),
        ..done
    })
}

/// Waits for a command to end.
async fn finish(mut output: BoxStream<'static, RuntimeResult<ExecEvent>>) -> Result<Done, Failure> {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut done = Done::default();
    let mut code = None;
    while let Some(event) = output.next().await {
        match event.map_err(|error| broke(&error))? {
            ExecEvent::Stdout(bytes) => keep(&mut stdout, &bytes, &mut done.truncated),
            ExecEvent::Stderr(bytes) => keep(&mut stderr, &bytes, &mut done.truncated),
            ExecEvent::Exited { code: exit } => code = Some(exit),
        }
    }
    done.code = code.ok_or_else(|| Failure::Broke(NO_EXIT_CODE.to_owned()))?;
    done.stdout = String::from_utf8_lossy(&stdout).into_owned();
    done.stderr = String::from_utf8_lossy(&stderr).into_owned();
    Ok(done)
}

const NO_EXIT_CODE: &str = "the command ended without an exit code";

fn keep(into: &mut Vec<u8>, bytes: &[u8], truncated: &mut bool) {
    let room = OUTPUT_LIMIT.saturating_sub(into.len());
    if bytes.len() > room {
        *truncated = true;
    }
    into.extend_from_slice(&bytes[..bytes.len().min(room)]);
}

async fn remove(
    runtime: &dyn ContainerRuntime,
    info: &ContainerInfo,
    grace: Duration,
) -> Result<(), Failure> {
    match runtime.stop(&info.id, grace).await {
        Ok(()) | Err(RuntimeError::NotFound { .. }) => {}
        Err(error) => return Err(broke(&error)),
    }
    match runtime.remove(&info.id, true).await {
        Ok(()) | Err(RuntimeError::NotFound { .. }) => Ok(()),
        Err(error) => Err(broke(&error)),
    }
}

async fn destroy(
    runtime: &dyn ContainerRuntime,
    key: &str,
    volume: Option<&str>,
    grace: Duration,
) -> Result<Done, Failure> {
    if let Some(info) = find(runtime, key).await.map_err(|error| broke(&error))? {
        remove(runtime, &info, grace).await?;
    }
    match volume {
        Some(volume) => destroy_volume(runtime, volume).await,
        None => Ok(Done::default()),
    }
}

async fn destroy_volume(runtime: &dyn ContainerRuntime, volume: &str) -> Result<Done, Failure> {
    match runtime.remove_volume(volume).await {
        // Gone already: what was asked for is done.
        Ok(()) | Err(RuntimeError::NotFound { .. }) => Ok(Done::default()),
        Err(error) => Err(broke(&error)),
    }
}

/// Runs a file operation off the async workers: a copy can take minutes.
async fn on_disk(
    work: impl FnOnce() -> std::io::Result<()> + Send + 'static,
) -> Result<Done, Failure> {
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(())) => Ok(Done::default()),
        Ok(Err(error)) => Err(Failure::Broke(error.to_string())),
        Err(error) => Err(Failure::Broke(error.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use havn_runtime_mock::MockRuntime;

    #[tokio::test]
    async fn a_command_that_never_ends_is_given_up_after_its_limit() {
        let runtime = MockRuntime::default();
        let ask = async |ticket, action| {
            let op = ServiceOp {
                key: "db:pg-shop".to_owned(),
                ticket,
                places: Vec::new(),
                action,
            };
            perform(&runtime, op, Duration::ZERO).await
        };
        let image = ImageRef::parse("postgres:17.2").unwrap();
        let mut spec = ContainerSpec::new("havn-db-pg-shop", image);
        spec.labels
            .insert(SERVICE_LABEL.to_owned(), "db:pg-shop".to_owned());
        let made = Action::Ensure {
            spec: Box::new(spec),
            replace: false,
            dirs: Vec::new(),
        };
        assert_eq!(ask(1, made).await.outcome, Ok(Done::default()));

        runtime.hang_exec("pg_dump");
        let dump = Action::Exec {
            command: vec!["pg_dump".to_owned()],
            env: BTreeMap::new(),
            files: Vec::new(),
            limit: Duration::from_millis(20),
        };
        let report = ask(2, dump).await;
        assert_eq!(report.ticket, 2);
        let Err(Failure::Broke(why)) = report.outcome else {
            panic!("{:?}", report.outcome);
        };
        assert!(why.starts_with("it did not finish within"), "{why}");
    }

    #[test]
    fn a_limit_is_said_in_the_unit_that_suits_it() {
        for (secs, words) in [
            (90, "within 90 seconds,"),
            (300, "within 5 minutes,"),
            (43_200, "within 12 hours,"),
        ] {
            let said = overdue(Duration::from_secs(secs));
            assert!(said.contains(words), "{said}");
        }
    }
}
