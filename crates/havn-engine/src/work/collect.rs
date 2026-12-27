//! Reading what containers write, from the runtime's log stream.
//!
//! The [`Collector`] follows the log of every container Havn made (each
//! container of a process, and each one-off container) and hands what was
//! written since the last tick to the next one as [`Heard`].
//!
//! It keeps one open stream per runtime container and reads, once a tick,
//! what is ready on it without waiting for more. Reading this way needs no
//! task per container, and with the mock runtime a tick reads exactly what
//! was written before it, so tests run the same every time.
//!
//! Opening a stream asks something of the runtime, and one that takes long
//! holds up neither the others nor the tick: a few are opened at a time,
//! beside the ticks, and each is given up after a while and tried again.
//!
//! A stream is opened from the first line the runtime holds, and each line
//! goes out with its position in the container's log. Whoever takes the
//! lines in remembers how far it got, so lines read again (after Havn
//! restarts, or when a stopped container runs again and its stream is
//! opened anew) are recognised and left out. The collector itself keeps
//! nothing on disk.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use futures_util::FutureExt as _;
use futures_util::future::join_all;
use havn_runtime_api::{ContainerRuntime, LogOpts, LogSource, LogStream, RuntimeError};
use havn_types::ContainerId;
use tokio::sync::Semaphore;
use tokio::time::timeout;
use tokio_util::task::AbortOnDropHandle;

use crate::observe::{Listed, Seen};

/// The most lines taken from one container in one tick. The rest wait on
/// the stream for the next tick, so one container cannot hold up the rest.
const MOST_A_TICK: usize = 1_000;
/// How many logs of a server are opened at a time.
const OPENED_AT_ONCE: usize = 8;
/// How long opening one may take.
const OPENS_WITHIN: Duration = Duration::from_secs(10);

/// What the containers wrote since the last tick.
#[derive(Clone, Debug, Default)]
pub struct Heard {
    /// In the order they were read, per container.
    pub lines: Vec<HeardLine>,
    /// Containers, by their id in the snapshot or their key, whose log has
    /// been read to its end and which do not run: nothing more will come
    /// from them unless they start again.
    pub complete: BTreeSet<String>,
}

/// One line a container wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeardLine {
    /// The container's id in the snapshot, or a one-off container's key.
    pub container: String,
    /// The runtime's id for it: a container made anew has a new one, and
    /// its log starts again from the first line.
    pub runtime_id: ContainerId,
    /// Its position in the container's log, counting from 0.
    pub position: u64,
    pub source: LogSource,
    pub text: String,
}

/// Follows the logs of Havn's containers on one server.
pub struct Collector {
    follows: BTreeMap<ContainerId, Follow>,
    /// Those that wait to be opened get their turn in the order they came.
    turns: Arc<Semaphore>,
}

impl Default for Collector {
    fn default() -> Self {
        Self {
            follows: BTreeMap::new(),
            turns: Arc::new(Semaphore::new(OPENED_AT_ONCE)),
        }
    }
}

struct Follow {
    log: Log,
    /// Lines read from the stream so far: the position of the next one.
    read: u64,
}

enum Log {
    Opening(AbortOnDropHandle<Option<LogStream>>),
    Open(LogStream),
    /// Read to its end; it is opened again if the container runs again.
    Ended,
    /// It could not be opened, and is tried again.
    Shut,
}

impl Collector {
    /// Reads what every container in `listed` wrote since the last call. The
    /// logs that are not open yet are waited for as long as `patience`; what
    /// is in one that takes longer comes with a later call.
    pub async fn collect(
        &mut self,
        runtime: &Arc<dyn ContainerRuntime>,
        listed: &Listed,
        patience: Duration,
    ) -> Heard {
        let all: Vec<(&String, &Seen)> = listed.containers.iter().chain(&listed.onces).collect();
        // Containers the runtime no longer has are let go.
        let present: BTreeSet<&ContainerId> =
            all.iter().map(|(_, seen)| &seen.runtime_id).collect();
        self.follows.retain(|id, _| present.contains(id));

        let mut begun = BTreeSet::new();
        for (_, seen) in &all {
            let id = &seen.runtime_id;
            let is_open = self.follows.get(id).is_some_and(|follow| match follow.log {
                Log::Opening(_) | Log::Open(_) => true,
                Log::Ended => !seen.running,
                Log::Shut => false,
            });
            if !is_open {
                let log = Log::Opening(self.open(runtime, id));
                self.follows.insert(id.clone(), Follow { log, read: 0 });
                begun.insert(id);
            }
        }
        // Only for those that begin now, or one that never opens would take a
        // share of every tick.
        let follows = self.follows.iter_mut();
        let begun = follows.filter(|(id, _)| begun.contains(id));
        let _ = timeout(patience, join_all(begun.map(|(_, follow)| follow.opened()))).await;

        let mut heard = Heard::default();
        for (key, seen) in all {
            let id = &seen.runtime_id;
            let Some(follow) = self.follows.get_mut(id) else {
                continue;
            };
            // One that was begun by an earlier call may be open by now.
            follow.opened().now_or_never();
            let finished = follow.take_ready(key, id, &mut heard.lines);
            if finished && !seen.running {
                heard.complete.insert(key.clone());
            }
        }
        heard
    }

    /// Opens the log of `id` when its turn has come.
    fn open(
        &self,
        runtime: &Arc<dyn ContainerRuntime>,
        id: &ContainerId,
    ) -> AbortOnDropHandle<Option<LogStream>> {
        let (turns, runtime, id) = (Arc::clone(&self.turns), Arc::clone(runtime), id.clone());
        AbortOnDropHandle::new(tokio::spawn(async move {
            let _turn = turns.acquire().await.ok()?;
            let opened = timeout(OPENS_WITHIN, open(&*runtime, &id)).await;
            opened.unwrap_or_else(|_| {
                tracing::warn!(container = %id, "a container's log did not open in time");
                None
            })
        }))
    }
}

impl Follow {
    /// Waits until the log is open, or could not be opened.
    async fn opened(&mut self) {
        if let Log::Opening(opening) = &mut self.log {
            let stream = opening.await.ok().flatten();
            self.log = stream.map_or(Log::Shut, Log::Open);
        }
    }

    /// Takes the lines that are ready, without waiting for more. Returns
    /// whether the stream has ended.
    fn take_ready(&mut self, key: &str, id: &ContainerId, into: &mut Vec<HeardLine>) -> bool {
        let stream = match &mut self.log {
            Log::Open(stream) => stream,
            Log::Ended => return true,
            Log::Opening(_) | Log::Shut => return false,
        };
        // Nothing is woken by this context: the next tick looks again.
        let mut context = Context::from_waker(Waker::noop());
        for _ in 0..MOST_A_TICK {
            match stream.as_mut().poll_next(&mut context) {
                Poll::Ready(Some(Ok(line))) => {
                    into.push(HeardLine {
                        container: key.to_owned(),
                        runtime_id: id.clone(),
                        position: self.read,
                        source: line.source,
                        text: line.line,
                    });
                    self.read += 1;
                }
                Poll::Ready(Some(Err(error))) => {
                    tracing::warn!(container = %key, %error, "a container's log could not be read");
                    self.log = Log::Ended;
                    return true;
                }
                Poll::Ready(None) => {
                    self.log = Log::Ended;
                    return true;
                }
                Poll::Pending => return false,
            }
        }
        false
    }
}

/// Opens the log of `id` from its first line, following it.
async fn open(runtime: &dyn ContainerRuntime, id: &ContainerId) -> Option<LogStream> {
    let options = LogOpts {
        follow: true,
        tail: None,
        since: None,
    };
    match runtime.logs(id, options).await {
        Ok(stream) => Some(stream),
        // Gone between the listing and now: nothing to read.
        Err(RuntimeError::NotFound { .. }) => None,
        Err(error) => {
            tracing::warn!(container = %id, %error, "a container's log could not be opened");
            None
        }
    }
}
