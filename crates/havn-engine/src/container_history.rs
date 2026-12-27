//! Each container's figures over thirteen months, kept on disk in tiers of
//! falling resolution: the answer to "how did this container do last week".
//!
//! There is one tier per stretch the UI asks for (1 h, 24 h, 7 d, 30 d,
//! 13 months). A tier's buckets are as wide as one point of an answer for
//! its stretch (a minute for the hour, 24 minutes for the day, and so on),
//! and it keeps as many as the stretch holds. Every sample goes into the
//! current bucket of every tier, so no tier is rolled up from another and
//! nothing is lost between them.
//!
//! On disk this is one small JSON file per container in `<data>/metrics`,
//! written at most once a minute and when Havn stops. It is the simple
//! stand-in for the planned columnar store, with the same answers: a
//! restart loses at most the last minute, and a moment nobody measured
//! stays empty rather than being filled in.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use havn_types::Timestamp;
use havn_ui_contract::data::nodes::Range;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

const TIERS: usize = Range::ALL.len();
/// How often figures are written to disk while Havn runs.
pub(crate) const FLUSH_EVERY_MS: i64 = 60_000;

/// Width of one bucket of `tier`, in milliseconds.
fn width(tier: usize) -> i64 {
    Range::ALL[tier].seconds() as i64 * 1_000 / Range::POINTS as i64
}

/// How far back `tier` reaches, in milliseconds.
fn reach(tier: usize) -> i64 {
    Range::ALL[tier].seconds() as i64 * 1_000
}

/// A running mean.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Sum {
    total: f64,
    count: u32,
}

impl Sum {
    fn add(&mut self, value: f64) {
        self.total += value;
        self.count += 1;
    }

    fn mean(self) -> Option<f64> {
        (self.count > 0).then(|| self.total / f64::from(self.count))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct Bucket {
    /// Milliseconds since the epoch, a multiple of the tier's width.
    start: i64,
    cpu: Sum,
    memory: Sum,
}

/// Everything kept of one container.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Kept {
    container: String,
    /// The first sample still kept, in milliseconds.
    since: Option<i64>,
    tiers: [VecDeque<Bucket>; TIERS],
}

impl Kept {
    fn record(&mut self, at: i64, cpu: Option<f64>, memory: Option<f64>) {
        let kept_from = at - Range::KEPT_SECS as i64 * 1_000;
        self.since = Some(self.since.map_or(at, |since| since.max(kept_from).min(at)));
        for (tier, buckets) in self.tiers.iter_mut().enumerate() {
            let width = width(tier);
            let start = at - at.rem_euclid(width);
            let bucket = match buckets.iter().rposition(|bucket| bucket.start <= start) {
                Some(index) if buckets[index].start == start => &mut buckets[index],
                // A clock that went back lands before the newest bucket.
                found => {
                    let index = found.map_or(0, |index| index + 1);
                    buckets.insert(
                        index,
                        Bucket {
                            start,
                            cpu: Sum::default(),
                            memory: Sum::default(),
                        },
                    );
                    &mut buckets[index]
                }
            };
            if let Some(cpu) = cpu {
                bucket.cpu.add(cpu);
            }
            if let Some(memory) = memory {
                bucket.memory.add(memory);
            }
            // One bucket more than the reach, so the oldest point of an
            // answer is still whole.
            let oldest = at - reach(tier) - width;
            while buckets.front().is_some_and(|bucket| bucket.start < oldest) {
                buckets.pop_front();
            }
        }
    }
}

/// The figures for one stretch, a point per sixtieth of it.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    /// Cores; `None` where nothing was measured.
    pub cpu: Vec<Option<f64>>,
    /// Bytes; `None` where nothing was measured.
    pub memory: Vec<Option<f64>>,
    /// The widest bucket a point with figures was drawn from, in
    /// milliseconds. Wider than a point means older figures are coarser.
    pub coarsest: i64,
    /// The oldest moment anything is kept of this container.
    pub first: Option<Timestamp>,
}

/// The figures of every container, in memory and in `dir`.
#[derive(Debug, Default)]
pub struct ContainerHistory {
    dir: Option<PathBuf>,
    kept: BTreeMap<String, Kept>,
    /// Containers with figures not written yet.
    dirty: BTreeSet<String>,
    /// Forgotten containers whose file is still there.
    gone: BTreeSet<String>,
    flushed_at: i64,
}

/// What is to be written to `dir` and removed from it, taken out of a
/// [`ContainerHistory`] so that a slow disk holds up nobody else who needs
/// the history.
#[derive(Clone, Debug, PartialEq)]
pub struct Flush {
    dir: PathBuf,
    changed: Vec<Kept>,
    gone: BTreeSet<String>,
}

impl Flush {
    /// Writes and removes the files. Returns the containers whose figures
    /// could not be written, for [`ContainerHistory::write_again`].
    pub fn perform(self) -> Vec<String> {
        let _turn = writing();
        // Removed first: a new container may have a gone one's name.
        for container in &self.gone {
            let path = self.dir.join(file_name(container));
            if let Err(error) = fs::remove_file(&path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(%error, file = %path.display(), "cannot remove old figures");
            }
        }
        let mut failed = Vec::new();
        for kept in self.changed {
            if let Err(error) = write(&self.dir, &kept) {
                tracing::error!(%error, container = %kept.container, "cannot write container figures");
                failed.push(kept.container);
            }
        }
        failed
    }
}

impl ContainerHistory {
    /// Reads what is kept in `dir`; `None` keeps figures in memory only.
    /// A file that cannot be read is skipped and said in the log: losing
    /// one container's past is better than refusing to start.
    pub fn open(dir: Option<PathBuf>) -> Self {
        let mut history = Self {
            dir,
            ..Self::default()
        };
        let Some(dir) = &history.dir else {
            return history;
        };
        if let Err(error) = fs::create_dir_all(dir) {
            tracing::error!(%error, dir = %dir.display(), "cannot keep container figures");
            return history;
        }
        let entries = fs::read_dir(dir).into_iter().flatten().flatten();
        for path in entries.map(|entry| entry.path()) {
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            match read::<Kept>(&path) {
                Ok(kept) => {
                    history.kept.insert(kept.container.clone(), kept);
                }
                Err(error) => {
                    tracing::warn!(%error, file = %path.display(), "skipped unreadable figures");
                }
            }
        }
        history
    }

    pub fn record(
        &mut self,
        container: &str,
        at: Timestamp,
        cpu: Option<f64>,
        memory: Option<f64>,
    ) {
        if cpu.is_none() && memory.is_none() {
            return;
        }
        let kept = self
            .kept
            .entry(container.to_owned())
            .or_insert_with(|| Kept {
                container: container.to_owned(),
                ..Kept::default()
            });
        kept.record(at.as_millis(), cpu, memory);
        self.dirty.insert(container.to_owned());
    }

    /// Forgets every container `wanted` says no to, on disk with the next
    /// flush. A container's figures go with it: a new container under the
    /// same name starts with none.
    pub fn retain(&mut self, wanted: impl Fn(&str) -> bool) {
        let gone: Vec<String> = self
            .kept
            .keys()
            .filter(|container| !wanted(container))
            .cloned()
            .collect();
        for container in gone {
            self.kept.remove(&container);
            self.dirty.remove(&container);
            self.gone.insert(container);
        }
    }

    /// The figures of `container` for `range` ending at `end`, as seen at
    /// `now`.
    pub fn query(&self, container: &str, range: Range, end: Timestamp, now: Timestamp) -> Answer {
        let points = Range::POINTS as i64;
        let step = range.seconds() as i64 * 1_000 / points;
        let first = end.as_millis() - range.seconds() as i64 * 1_000;
        let kept = self.kept.get(container);
        let mut answer = Answer {
            cpu: Vec::with_capacity(Range::POINTS),
            memory: Vec::with_capacity(Range::POINTS),
            coarsest: 0,
            first: kept.and_then(|kept| kept.since).map(Timestamp::from_millis),
        };
        for index in 0..points {
            let (from, to) = (first + index * step, first + (index + 1) * step);
            let (cpu, memory, width) = match kept {
                Some(kept) => point(kept, from, to, now.as_millis()),
                None => (None, None, 0),
            };
            if cpu.is_some() || memory.is_some() {
                answer.coarsest = answer.coarsest.max(width);
            }
            answer.cpu.push(cpu);
            answer.memory.push(memory);
        }
        answer
    }

    /// The server's clock was ahead: what changed is handed out again now.
    pub fn clock_set_back(&mut self) {
        self.flushed_at = 0;
    }

    /// Hands out what changed, if a minute has passed since the last time.
    pub fn flush_if_due(&mut self, now: Timestamp) -> Option<Flush> {
        if now.as_millis() - self.flushed_at < FLUSH_EVERY_MS {
            return None;
        }
        self.flushed_at = now.as_millis();
        self.take_flush()
    }

    /// Puts containers whose figures could not be written back in line for
    /// the next flush.
    pub fn write_again(&mut self, containers: Vec<String>) {
        self.dirty.extend(containers);
    }

    /// Hands out what changed, whenever the last time was.
    pub fn take_flush(&mut self) -> Option<Flush> {
        let dirty = std::mem::take(&mut self.dirty);
        let gone = std::mem::take(&mut self.gone);
        let dir = self.dir.clone()?;
        let changed: Vec<Kept> = dirty
            .iter()
            .filter_map(|container| self.kept.get(container).cloned())
            .collect();
        (!changed.is_empty() || !gone.is_empty()).then_some(Flush { dir, changed, gone })
    }
}

/// One point: the mean over `[from, to)` from the finest tier that still
/// reaches back to `from`, weighted by how much of each bucket falls in.
fn point(kept: &Kept, from: i64, to: i64, now: i64) -> (Option<f64>, Option<f64>, i64) {
    let tier = (0..TIERS)
        .find(|tier| from >= now - reach(*tier))
        .unwrap_or(TIERS - 1);
    let width = width(tier);
    let (mut cpu, mut memory) = ((0.0, 0.0), (0.0, 0.0));
    for bucket in &kept.tiers[tier] {
        let overlap = (to.min(bucket.start + width) - from.max(bucket.start)) as f64;
        if overlap <= 0.0 {
            continue;
        }
        if let Some(mean) = bucket.cpu.mean() {
            cpu.0 += mean * overlap;
            cpu.1 += overlap;
        }
        if let Some(mean) = bucket.memory.mean() {
            memory.0 += mean * overlap;
            memory.1 += overlap;
        }
    }
    let mean = |(total, weight): (f64, f64)| (weight > 0.0).then_some(total / weight);
    (mean(cpu), mean(memory), width)
}

/// A file name for a container id: ids are made of names Havn checked, but
/// nothing outside the directory is ever touched, whatever they hold.
fn file_name(container: &str) -> String {
    let safe: String = container
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{safe}.json")
}

/// Waits for the turn to write figures. One flush at a time: the one on the
/// way out can meet an earlier one that is still being written to the same
/// files.
pub(crate) fn writing() -> MutexGuard<'static, ()> {
    static WRITING: Mutex<()> = Mutex::new(());
    WRITING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads what a file of figures holds, or says why it cannot.
pub(crate) fn read<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

fn write(dir: &Path, kept: &Kept) -> Result<(), String> {
    let bytes = serde_json::to_vec(kept).map_err(|error| error.to_string())?;
    let path = dir.join(file_name(&kept.container));
    let partial = path.with_extension("json.partial");
    fs::write(&partial, bytes).map_err(|error| error.to_string())?;
    // Replaces the old file in one step, also on Windows.
    fs::rename(&partial, &path).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: i64 = 60_000;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    /// A Saturday afternoon, on a minute.
    const NOON: i64 = 1_797_681_600_000;

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_millis(millis)
    }

    /// One sample a minute from `from` to `to`, cpu `cores`.
    fn steady(history: &mut ContainerHistory, from: i64, to: i64, cores: f64) {
        let mut moment = from;
        while moment < to {
            history.record("web", at(moment), Some(cores), Some(1_000.0));
            moment += MINUTE;
        }
    }

    #[test]
    fn the_last_hour_has_a_point_a_minute_and_gaps_where_nothing_ran() {
        let mut history = ContainerHistory::default();
        steady(&mut history, NOON - HOUR, NOON - 30 * MINUTE, 0.5);
        steady(&mut history, NOON - 20 * MINUTE, NOON, 1.5);
        let answer = history.query("web", Range::Hour, at(NOON), at(NOON));
        assert_eq!(answer.cpu.len(), Range::POINTS);
        assert_eq!(answer.cpu[0], Some(0.5));
        assert_eq!(answer.cpu[35], None, "nothing was measured then");
        assert_eq!(answer.cpu[59], Some(1.5));
        assert_eq!(answer.coarsest, MINUTE);
        assert_eq!(answer.first, Some(at(NOON - HOUR)));
    }

    #[test]
    fn a_day_is_averaged_into_wider_points() {
        let mut history = ContainerHistory::default();
        steady(&mut history, NOON - DAY, NOON, 1.0);
        let answer = history.query("web", Range::Day, at(NOON), at(NOON));
        assert!(
            answer.cpu.iter().all(|point| *point == Some(1.0)),
            "{:?}",
            answer.cpu
        );
        assert_eq!(answer.coarsest, 24 * MINUTE);
    }

    #[test]
    fn an_hour_long_ago_is_drawn_from_a_coarser_tier() {
        let mut history = ContainerHistory::default();
        steady(&mut history, NOON - 3 * DAY, NOON, 2.0);
        let end = at(NOON - 2 * DAY);
        let answer = history.query("web", Range::Hour, end, at(NOON));
        assert!(answer.cpu.iter().all(|point| *point == Some(2.0)));
        assert_eq!(
            answer.coarsest,
            width(2),
            "the week's tier reaches back two days"
        );
    }

    #[test]
    fn what_is_older_than_a_tier_reaches_is_dropped_from_it() {
        let mut history = ContainerHistory::default();
        steady(&mut history, NOON - 3 * HOUR, NOON, 1.0);
        let kept = &history.kept["web"];
        let oldest = kept.tiers[0].front().unwrap().start;
        assert!(
            oldest >= NOON - HOUR - 2 * MINUTE,
            "{}",
            (NOON - oldest) / MINUTE
        );
        assert_eq!(kept.since, Some(NOON - 3 * HOUR));
        assert_eq!(kept.tiers[4].len(), 1);
    }

    #[test]
    fn figures_survive_a_restart_and_go_with_their_container() {
        let dir = std::env::temp_dir().join(format!("havn-history-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut history = ContainerHistory::open(Some(dir.clone()));
        steady(&mut history, NOON - 10 * MINUTE, NOON, 0.25);
        history.take_flush().unwrap().perform();

        let mut again = ContainerHistory::open(Some(dir.clone()));
        let answer = again.query("web", Range::Hour, at(NOON), at(NOON));
        assert_eq!(answer.cpu[59], Some(0.25));

        again.retain(|_| false);
        again.take_flush().unwrap().perform();
        assert!(ContainerHistory::open(Some(dir.clone())).kept.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_due_flush_touches_no_file_until_it_is_performed_and_a_failed_one_comes_again() {
        let dir = std::env::temp_dir().join(format!("havn-history-due-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut history = ContainerHistory::open(Some(dir.clone()));
        steady(&mut history, NOON - 10 * MINUTE, NOON, 0.25);
        let flush = history.flush_if_due(at(NOON)).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);

        // Something in the way of the file makes the write fail.
        let file = dir.join("web.json");
        fs::create_dir_all(file.join("in-the-way")).unwrap();
        let failed = flush.perform();
        assert_eq!(failed, ["web"]);
        history.write_again(failed);
        fs::remove_dir_all(&file).unwrap();

        assert!(history.flush_if_due(at(NOON + 1_000)).is_none(), "not due");
        let flush = history.flush_if_due(at(NOON + MINUTE)).unwrap();
        assert!(flush.perform().is_empty());
        assert!(
            ContainerHistory::open(Some(dir.clone()))
                .kept
                .contains_key("web")
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
