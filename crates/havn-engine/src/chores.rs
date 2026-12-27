//! What the servers area asks of a server's runtime that is not about a
//! container's life: running a command inside one, looking at what the
//! engine keeps on disk, and removing what nothing uses. Also the
//! [`Writing`] of the figures of containers and processes to Havn's own disk,
//! which nobody should wait for.
//!
//! Like [`crate::ops`], a chore is written down during a step and carried
//! out by the engine afterwards; how it ended reaches the next tick as a
//! [`Done`]. Unlike an op it leaves its container alone meanwhile: a
//! command that runs for a while holds up nothing else.

use std::collections::BTreeSet;
use std::time::Duration;

use futures_util::StreamExt;
use havn_runtime_api::{ContainerRuntime, DiskUsage, ExecEvent, ExecSpec, RuntimeError};
use havn_types::{ByteSize, ContainerId, ImageId, Timestamp};
use havn_ui_contract::data::nodes::{Junk, Ran};

use crate::{container_history, process_history};

/// How long a command may run before Havn stops waiting for it.
pub const RUN_FOR_AT_MOST: Duration = Duration::from_secs(30);
/// How long an engine may take to say which volumes it has.
const LOOK_FOR_AT_MOST: Duration = Duration::from_secs(30);
const NO_ANSWER: &str = "the container engine did not answer";
/// How much of what a command prints is kept.
const KEPT_OUTPUT: usize = 64 * 1_024;

#[derive(Clone, Debug, PartialEq)]
pub enum Chore {
    /// Run a command inside a running container.
    Run {
        container: String,
        runtime_id: ContainerId,
        /// What the person typed.
        line: String,
        /// How it is handed to the container: through its shell.
        argv: Vec<String>,
        by: String,
        at: Timestamp,
    },
    /// Read what the engine keeps on disk.
    Survey,
    /// Remove exactly what the person was shown.
    CleanUp {
        kind: Junk,
        targets: Vec<Target>,
        by: Cleaner,
    },
    DeleteVolume {
        name: String,
        size: ByteSize,
        by: String,
    },
    /// See which of the volumes with these names are there and whole.
    LookFor(Vec<String>),
}

/// Who has a server cleaned up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cleaner {
    Person(String),
    /// Havn itself, because the disk was this full.
    Havn {
        percent: u32,
    },
}

/// Figures to be written to Havn's own disk.
#[derive(Clone, Debug, PartialEq)]
pub enum Writing {
    /// Those of containers.
    Figures(container_history::Flush),
    /// Those of processes.
    History(process_history::Flush),
}

/// One leftover to remove.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Image {
        id: ImageId,
        label: String,
        size: ByteSize,
    },
    Container {
        id: ContainerId,
        label: String,
        size: ByteSize,
    },
    BuildCache,
}

impl Target {
    fn size(&self) -> ByteSize {
        match self {
            Target::Image { size, .. } | Target::Container { size, .. } => *size,
            Target::BuildCache => ByteSize(0),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Target::Image { label, .. } | Target::Container { label, .. } => label,
            Target::BuildCache => "the build cache",
        }
    }
}

/// How a chore ended.
#[derive(Clone, Debug)]
pub enum Done {
    Ran(Ran),
    /// What the engine keeps on disk, or why it could not say.
    Surveyed(Result<DiskUsage, String>),
    CleanedUp {
        kind: Junk,
        freed: ByteSize,
        /// What could not be removed, and why.
        kept: Vec<(Target, String)>,
        by: Cleaner,
    },
    VolumeDeleted {
        name: String,
        size: ByteSize,
        by: String,
        failure: Option<String>,
    },
    /// The volumes that are there, or why the engine could not say.
    LookedFor(Result<BTreeSet<String>, String>),
}

/// How a [`Writing`] ended.
#[derive(Clone, Debug)]
pub enum Written {
    Figures {
        /// Containers whose figures could not be written.
        failed: Vec<String>,
    },
    History {
        ok: bool,
    },
}

impl Writing {
    pub async fn perform(self) -> Written {
        match self {
            Self::Figures(flush) => Written::Figures {
                failed: tokio::task::spawn_blocking(move || flush.perform())
                    .await
                    .unwrap_or_default(),
            },
            Self::History(flush) => Written::History {
                ok: tokio::task::spawn_blocking(move || flush.perform())
                    .await
                    .unwrap_or_default(),
            },
        }
    }
}

impl Chore {
    /// It was not carried out: its server cannot be asked, for `why`.
    pub fn not_done(self, why: &str) -> Done {
        match self {
            Self::Run {
                container,
                line,
                by,
                at,
                ..
            } => Done::Ran(Ran {
                container,
                command: line,
                output: not_run(why),
                exit: COULD_NOT_RUN,
                at,
                by,
            }),
            Self::Survey => Done::Surveyed(Err(why.to_owned())),
            Self::CleanUp { kind, targets, by } => {
                let kept = targets.into_iter().map(|target| (target, why.to_owned()));
                Done::CleanedUp {
                    kind,
                    freed: ByteSize(0),
                    kept: kept.collect(),
                    by,
                }
            }
            Self::DeleteVolume { name, size, by } => Done::VolumeDeleted {
                name,
                size,
                by,
                failure: Some(why.to_owned()),
            },
            Self::LookFor(_) => Done::LookedFor(Err(why.to_owned())),
        }
    }
}

pub async fn perform(runtime: &dyn ContainerRuntime, chore: Chore) -> Done {
    match chore {
        Chore::Run {
            container,
            runtime_id,
            line,
            argv,
            by,
            at,
        } => {
            let (output, exit) = run(runtime, &runtime_id, argv).await;
            Done::Ran(Ran {
                container,
                command: line,
                output,
                exit,
                at,
                by,
            })
        }
        Chore::Survey => Done::Surveyed(runtime.disk_usage().await.map_err(|error| words(&error))),
        Chore::CleanUp { kind, targets, by } => {
            let mut freed = 0;
            let mut kept = Vec::new();
            for target in targets {
                let result = match &target {
                    Target::Image { id, .. } => runtime.remove_image(id).await,
                    Target::Container { id, .. } => runtime.remove(id, false).await,
                    Target::BuildCache => match runtime.prune_build_cache().await {
                        Ok(pruned) => {
                            freed += pruned.bytes();
                            Ok(())
                        }
                        Err(error) => Err(error),
                    },
                };
                match result {
                    Ok(()) => freed += target.size().bytes(),
                    // Removed by someone else meanwhile: what was wanted.
                    Err(RuntimeError::NotFound { .. }) => {}
                    Err(RuntimeError::Conflict(_)) => {
                        kept.push((target, "in use again".to_owned()));
                    }
                    Err(error) => kept.push((target, words(&error))),
                }
            }
            Done::CleanedUp {
                kind,
                freed: ByteSize(freed),
                kept,
                by,
            }
        }
        Chore::DeleteVolume { name, size, by } => {
            let cleared = crate::volumes::jobs::clear(runtime, &name).await;
            let removed = match cleared {
                Ok(()) => runtime.remove_volume(&name).await,
                left => left,
            };
            let failure = match removed {
                Ok(()) | Err(RuntimeError::NotFound { .. }) => None,
                Err(RuntimeError::Conflict(_)) => {
                    Some("a container uses it, so it was kept".to_owned())
                }
                Err(error) => Some(words(&error)),
            };
            Done::VolumeDeleted {
                name,
                size,
                by,
                failure,
            }
        }
        Chore::LookFor(names) => {
            let found = tokio::time::timeout(LOOK_FOR_AT_MOST, look_for(runtime, names)).await;
            Done::LookedFor(found.unwrap_or_else(|_| Err(NO_ANSWER.to_owned())))
        }
    }
}

async fn look_for(
    runtime: &dyn ContainerRuntime,
    names: Vec<String>,
) -> Result<BTreeSet<String>, String> {
    let mut there = BTreeSet::new();
    for name in names {
        let is_there = match runtime.volume_labels(&name).await {
            Ok(_) => crate::volumes::jobs::is_filled(runtime, &name).await,
            Err(RuntimeError::NotFound { .. }) => Ok(false),
            Err(error) => Err(error),
        };
        if is_there.map_err(|error| words(&error))? {
            there.insert(name);
        }
    }
    Ok(there)
}

/// The exit code of a command that could not be started.
const COULD_NOT_RUN: i32 = 126;

fn not_run(why: &str) -> String {
    format!("Havn could not run the command: {why}.")
}

/// Runs `argv` in the container and returns what it printed and its exit
/// code, with the conventions of a shell for what did not run:
/// [`COULD_NOT_RUN`], and 124 when Havn stopped waiting.
async fn run(runtime: &dyn ContainerRuntime, id: &ContainerId, argv: Vec<String>) -> (String, i32) {
    let spec = ExecSpec {
        command: argv,
        ..ExecSpec::default()
    };
    let session = match runtime.exec(id, spec).await {
        Ok(session) => session,
        Err(error) => return (not_run(&words(&error)), COULD_NOT_RUN),
    };
    let mut printed = Vec::new();
    let mut output = session.output;
    let collect = async {
        while let Some(event) = output.next().await {
            match event {
                Ok(ExecEvent::Stdout(bytes) | ExecEvent::Stderr(bytes)) => {
                    let room = KEPT_OUTPUT.saturating_sub(printed.len());
                    printed.extend_from_slice(&bytes[..bytes.len().min(room)]);
                }
                Ok(ExecEvent::Exited { code }) => {
                    return Ok(i32::try_from(code).unwrap_or(i32::MAX));
                }
                Err(error) => return Err(words(&error)),
            }
        }
        Err("the command ended without saying how".to_owned())
    };
    let ended = tokio::time::timeout(RUN_FOR_AT_MOST, collect).await;
    let mut text = String::from_utf8_lossy(&printed).trim_end().to_owned();
    let mut add = |line: String| {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&line);
    };
    if printed.len() >= KEPT_OUTPUT {
        add(format!(
            "(Only the first {} KiB are kept.)",
            KEPT_OUTPUT / 1_024
        ));
    }
    match ended {
        Ok(Ok(code)) => (text, code),
        Ok(Err(why)) => {
            add(format!("(Havn lost the command: {why}.)"));
            (text, COULD_NOT_RUN)
        }
        Err(_) => {
            add(format!(
                "(Havn stopped waiting after {} seconds. The command may still be running in the container.)",
                RUN_FOR_AT_MOST.as_secs()
            ));
            (text, 124)
        }
    }
}

/// A runtime error as a person reads it.
fn words(error: &RuntimeError) -> String {
    match error {
        RuntimeError::Unavailable(_) => NO_ANSWER.to_owned(),
        RuntimeError::Unsupported(what) => {
            format!("this container engine cannot {what}")
        }
        other => other.to_string(),
    }
}
