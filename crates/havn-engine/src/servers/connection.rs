//! One connection to a server, and what is asked over it.
//!
//! What runs there is one question, answered as soon as the container engine
//! has listed it. What the containers write, what the engine is like and how
//! the host is doing are others: a slow answer to one of those says nothing
//! about whether the server is there.

use std::time::Duration;

use havn_runtime_api::RuntimeInfo;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};

use super::{ANSWERS_WITHIN, Access};
use crate::host::HostReport;
use crate::observe::{self, Listed};
use crate::work::{Collector, Heard};

/// How often a runtime describes itself (cores, memory) again.
const DESCRIBE_EVERY: u32 = 60;

pub(super) struct Connection {
    pub number: u64,
    pub access: Access,
    listing: Mutex<Option<Question<Result<Listed, String>>>>,
    description: Mutex<Description>,
    /// The report being made.
    report: Mutex<Option<JoinHandle<HostReport>>>,
    collector: Mutex<Collector>,
}

/// How a runtime describes itself, asked now and then.
#[derive(Default)]
struct Description {
    asked: Option<Question<Option<RuntimeInfo>>>,
    /// Looks until it is asked again.
    due_in: u32,
}

/// A question to a server that it is still answering.
struct Question<T> {
    task: JoinHandle<T>,
    at: Instant,
    /// How many ops had ended before the question.
    ended: usize,
}

impl<T: Send + 'static> Question<T> {
    /// What the server says to `ask`, and how many ops had ended before it
    /// was asked. `None` when it is still answering after `patience`: a later
    /// call takes the answer in.
    async fn put(
        under_way: &mut Option<Self>,
        ended: usize,
        patience: Duration,
        ask: impl Future<Output = T> + Send + 'static,
    ) -> Option<(usize, Result<T, String>)> {
        // Only the tick that asked waits, or a slow server would take a share
        // of every tick.
        let (mut question, patience) = match under_way.take() {
            Some(question) => (question, Duration::ZERO),
            None => {
                let question = Self {
                    task: tokio::spawn(ask),
                    at: Instant::now(),
                    ended,
                };
                (question, patience)
            }
        };
        let answer = match timeout(patience, &mut question.task).await {
            Ok(answer) => answer.map_err(|error| error.to_string()),
            Err(_) if question.at.elapsed() < ANSWERS_WITHIN => {
                *under_way = Some(question);
                return None;
            }
            Err(_) => {
                question.task.abort();
                Err("no answer in time".to_owned())
            }
        };
        Some((question.ended, answer))
    }
}

impl Connection {
    pub fn new(number: u64, access: Access) -> Self {
        Self {
            number,
            access,
            listing: Mutex::default(),
            description: Mutex::default(),
            report: Mutex::default(),
            collector: Mutex::default(),
        }
    }

    /// The containers Havn made there, and how many of `ended` ops had ended
    /// before the runtime was asked for them. `None` while it is answering.
    pub async fn list(
        &self,
        ended: usize,
        patience: Duration,
    ) -> Option<(usize, Result<Listed, String>)> {
        let runtime = self.access.runtime.clone();
        let ask = async move { observe::containers(&*runtime).await };
        let mut under_way = self.listing.lock().await;
        let (ended, said) = Question::put(&mut under_way, ended, patience, ask).await?;
        Some((ended, said.flatten()))
    }

    /// What the engine and what containers can use there is like, when it is
    /// time to ask and it says so within `patience`.
    pub async fn describe(&self, patience: Duration) -> Option<RuntimeInfo> {
        let mut description = self.description.lock().await;
        if description.due_in > 0 {
            description.due_in -= 1;
            return None;
        }
        let runtime = self.access.runtime.clone();
        let ask = async move { runtime.info().await.ok() };
        let (_, said) = Question::put(&mut description.asked, 0, patience, ask).await?;
        let said = said.ok().flatten()?;
        description.due_in = DESCRIBE_EVERY;
        Some(said)
    }

    /// What the operating system says, if it has said it within `patience`.
    pub async fn report(&self, patience: Duration) -> HostReport {
        let mut under_way = self.report.lock().await;
        let earlier = under_way.take_if(|report| report.is_finished());
        let next = under_way.get_or_insert_with(|| {
            let host = self.access.host.clone();
            tokio::spawn(async move { host.report().await })
        });
        if let Some(earlier) = earlier {
            return earlier.await.unwrap_or_default();
        }
        match timeout(patience, next).await {
            Ok(report) => {
                *under_way = None;
                report.unwrap_or_default()
            }
            Err(_) => HostReport::default(),
        }
    }

    /// What the containers in `listed` wrote since the last call.
    pub async fn collect(&self, listed: &Listed, patience: Duration) -> Heard {
        let mut collector = self.collector.lock().await;
        let runtime = &self.access.runtime;
        collector.collect(runtime, listed, patience).await
    }
}
