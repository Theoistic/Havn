//! Load figures over hours and weeks, per process: what the advisor judges
//! by and what analytics draws.
//!
//! The snapshot holds each container's last minute only. Here every second
//! of figures the agent sends is folded into one entry per process and
//! minute (each replica's mean and peak), kept for as long as the longest
//! CPU window of the advisor, and minutes into one entry per hour, kept
//! for the memory window and the weekly load pattern. A minute in which
//! nothing was measured is simply not there: a hole stays a hole, it is
//! never filled in.
//!
//! On disk this is one file beside the state, [`FILE`], written when the
//! containers' figures are ([`crate::container_history`]): it is many times
//! as large as the rest of the state, which is saved every few seconds.
//! Losing it costs the advisor and the load pattern what they knew, and
//! nothing else.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::time::Duration;

use havn_advisor::{CpuWindow, MemoryWindow, Thresholds};
use havn_types::{ByteSize, Timestamp};
use havn_ui_contract::data::cluster::ContainerState;
use serde::{Deserialize, Serialize};

use crate::container_history::{FLUSH_EVERY_MS, read, writing};
use crate::engine::Usage;
use crate::observe::Observation;
use crate::store::replace_file;
use crate::world::World;

/// The file in the data directory these figures are kept in.
pub const FILE: &str = "process-history.json";

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;
/// Hours are kept this long: the advisor's memory window is 30 days, and
/// the weekly load pattern looks back four weeks.
const HOURS_KEPT: usize = 31 * 24;

/// One replica's figures over one minute.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReplicaMinute {
    pub container: String,
    /// Mean and peak cores in use.
    pub cpu_mean: f32,
    pub cpu_peak: f32,
    /// Peak bytes of memory in use.
    pub memory_peak: f32,
}

/// One process over one minute.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Minute {
    /// The start of the minute.
    pub at: Timestamp,
    /// The limits of its replicas then.
    pub cpu_limit: f32,
    pub memory_limit: f32,
    pub replicas: Vec<ReplicaMinute>,
}

impl Minute {
    /// Mean CPU across the replicas, as a share of the limit.
    pub fn cpu_share(&self) -> f64 {
        if self.replicas.is_empty() {
            return 0.0;
        }
        let mean = self
            .replicas
            .iter()
            .map(|r| f64::from(r.cpu_mean))
            .sum::<f64>()
            / self.replicas.len() as f64;
        mean / f64::from(self.cpu_limit).max(0.001)
    }

    /// Peak memory of any replica, as a share of the limit.
    pub fn memory_share(&self) -> f64 {
        let peak = self
            .replicas
            .iter()
            .map(|r| f64::from(r.memory_peak))
            .fold(0.0, f64::max);
        peak / f64::from(self.memory_limit).max(1.0)
    }
}

/// One process over one hour.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hour {
    pub at: Timestamp,
    /// Minutes of the hour that have figures.
    pub minutes: u32,
    /// Cores in use by all its replicas together, on average.
    pub cores: f32,
    pub memory_peak: f32,
    /// The 99th percentile of the replicas' peaks per minute.
    pub memory_p99: f32,
}

/// The figures of one process.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Track {
    pub app: String,
    pub process: String,
    /// Oldest first.
    pub minutes: VecDeque<Minute>,
    /// Oldest first.
    pub hours: VecDeque<Hour>,
    /// The minute being filled, per replica: the sum and count of cores,
    /// the peak cores and the peak memory.
    open: Option<OpenMinute>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct OpenMinute {
    at: i64,
    cpu_limit: f32,
    memory_limit: f32,
    replicas: BTreeMap<String, (f64, u32, f64, f64)>,
}

impl Track {
    /// Minutes that ended after `from`: those a window from then on
    /// reaches into.
    pub fn minutes_since(&self, from: Timestamp) -> impl Iterator<Item = &Minute> {
        self.minutes
            .iter()
            .filter(move |minute| minute.at.plus(Duration::from_secs(60)) > from)
    }

    /// The last `count` minutes of figures, oldest first.
    pub fn last_minutes(&self, count: usize) -> impl Iterator<Item = &Minute> {
        self.minutes
            .iter()
            .skip(self.minutes.len().saturating_sub(count))
    }

    /// CPU over the last `window`: how much of it has figures, and each
    /// running replica's p95. `None` without a single figure.
    pub fn cpu_window(
        &self,
        now: Timestamp,
        window: Duration,
        running: &[&str],
    ) -> Option<CpuWindow> {
        let minutes: Vec<&Minute> = self.minutes_since(now.minus(window)).collect();
        if minutes.is_empty() {
            return None;
        }
        let p95 = running
            .iter()
            .filter_map(|container| {
                let values: Vec<f64> = minutes
                    .iter()
                    .flat_map(|minute| &minute.replicas)
                    .filter(|replica| replica.container == *container)
                    .map(|replica| f64::from(replica.cpu_mean))
                    .collect();
                percentile(values, 0.95)
            })
            .collect();
        Some(CpuWindow {
            history: covered(minutes.len()),
            p95_cores_per_replica: p95,
        })
    }

    /// Memory over the last `window`, from the hours and the minutes of
    /// the hour not yet folded. `None` without a single figure.
    pub fn memory_window(&self, now: Timestamp, window: Duration) -> Option<MemoryWindow> {
        let from = now.minus(window);
        let hours: Vec<&Hour> = self
            .hours
            .iter()
            .filter(|hour| hour.at.plus(Duration::from_secs(3_600)) > from)
            .collect();
        let folded_until = hours
            .last()
            .map_or(from, |hour| hour.at.plus(Duration::from_secs(3_600)));
        let minutes: Vec<&Minute> = self.minutes_since(folded_until.max(from)).collect();
        let minute_peaks: Vec<f64> = minutes
            .iter()
            .flat_map(|minute| &minute.replicas)
            .map(|replica| f64::from(replica.memory_peak))
            .collect();
        let peak = hours
            .iter()
            .map(|hour| f64::from(hour.memory_peak))
            .chain(minute_peaks.iter().copied())
            .fold(None, |most: Option<f64>, value| {
                Some(most.map_or(value, |most| most.max(value)))
            })?;
        // The p99 of the whole window is at most the highest hourly p99.
        let p99 = hours
            .iter()
            .map(|hour| f64::from(hour.memory_p99))
            .chain(percentile(minute_peaks, 0.99))
            .fold(0.0, f64::max);
        let count: u32 = hours.iter().map(|hour| hour.minutes).sum::<u32>() + minutes.len() as u32;
        Some(MemoryWindow {
            history: covered(count as usize),
            peak: ByteSize(peak as u64),
            p99: ByteSize(p99 as u64),
        })
    }

    fn close(&mut self, keep_minutes: usize) {
        let Some(open) = self.open.take() else {
            return;
        };
        let minute = Minute {
            at: Timestamp::from_millis(open.at * MINUTE_MS),
            cpu_limit: open.cpu_limit,
            memory_limit: open.memory_limit,
            replicas: open
                .replicas
                .into_iter()
                .map(|(container, (sum, count, peak, memory))| ReplicaMinute {
                    container,
                    cpu_mean: (sum / f64::from(count.max(1))) as f32,
                    cpu_peak: peak as f32,
                    memory_peak: memory as f32,
                })
                .collect(),
        };
        // A new hour begins: fold the one that ended.
        if self
            .minutes
            .back()
            .is_some_and(|last| hour_of(last.at) != hour_of(minute.at))
        {
            self.fold_hour();
        }
        self.minutes.push_back(minute);
        while self.minutes.len() > keep_minutes {
            self.minutes.pop_front();
        }
    }

    /// Folds the minutes of the latest hour into one entry.
    fn fold_hour(&mut self) {
        let Some(last) = self.minutes.back() else {
            return;
        };
        let hour = hour_of(last.at);
        if self
            .hours
            .back()
            .is_some_and(|known| known.at.as_millis() / HOUR_MS == hour)
        {
            return;
        }
        let minutes: Vec<&Minute> = self
            .minutes
            .iter()
            .filter(|minute| hour_of(minute.at) == hour)
            .collect();
        let peaks: Vec<f64> = minutes
            .iter()
            .flat_map(|minute| &minute.replicas)
            .map(|replica| f64::from(replica.memory_peak))
            .collect();
        let cores = minutes
            .iter()
            .map(|minute| {
                minute
                    .replicas
                    .iter()
                    .map(|r| f64::from(r.cpu_mean))
                    .sum::<f64>()
            })
            .sum::<f64>()
            / minutes.len().max(1) as f64;
        self.hours.push_back(Hour {
            at: Timestamp::from_millis(hour * HOUR_MS),
            minutes: minutes.len() as u32,
            cores: cores as f32,
            memory_peak: peaks.iter().copied().fold(0.0, f64::max) as f32,
            memory_p99: percentile(peaks, 0.99).unwrap_or(0.0) as f32,
        });
        while self.hours.len() > HOURS_KEPT {
            self.hours.pop_front();
        }
    }
}

/// Every process's figures, in memory and in a file.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProcessHistory {
    tracks: Vec<Track>,
    #[serde(skip)]
    file: Option<PathBuf>,
    /// Whether anything is not written yet.
    #[serde(skip)]
    dirty: bool,
    #[serde(skip)]
    flushed_at: i64,
}

/// The figures as they are to be written to `file`, taken out of a
/// [`ProcessHistory`] so that a slow disk holds up nobody else who needs it.
#[derive(Clone, Debug, PartialEq)]
pub struct Flush {
    file: PathBuf,
    tracks: Vec<Track>,
}

impl Flush {
    /// Writes the file. Returns whether that went well; if not,
    /// [`ProcessHistory::write_again`] is told.
    pub fn perform(self) -> bool {
        let _turn = writing();
        let history = ProcessHistory {
            tracks: self.tracks,
            ..ProcessHistory::default()
        };
        let written = serde_json::to_vec(&history)
            .map_err(std::io::Error::from)
            .and_then(|bytes| replace_file(&self.file, &bytes, false));
        if let Err(error) = &written {
            tracing::error!(%error, file = %self.file.display(), "cannot write the figures of processes");
        }
        written.is_ok()
    }
}

impl ProcessHistory {
    /// The figures kept in `file`; `None` keeps them in memory only. A file
    /// that is missing or cannot be read is said in the log, and the
    /// figures start anew: better than refusing to start.
    ///
    /// `taken_over` is what the state file of an earlier Havn held. That one
    /// wrote it last, so it goes before the file. It is written at once: the
    /// next save of the state no longer holds it.
    pub fn open(file: Option<PathBuf>, taken_over: Self) -> Self {
        let mut history = Self { file, ..taken_over };
        if !history.tracks.is_empty() {
            history.dirty = true;
            let written = history.take_flush().is_none_or(Flush::perform);
            history.dirty = !written;
            return history;
        }
        let Some(file) = &history.file else {
            return history;
        };
        if !file.exists() {
            tracing::info!(file = %file.display(), "no figures of processes are kept yet; they start now");
            return history;
        }
        match read::<Self>(file) {
            Ok(kept) => history.tracks = kept.tracks,
            Err(error) => {
                tracing::warn!(%error, file = %file.display(), "the figures of processes cannot be read and start anew");
            }
        }
        history
    }

    /// The server's clock was ahead: figures from a time that is still to
    /// come would stand among those of that time, and keep the minute that
    /// is being filled open until then.
    pub fn clock_set_back(&mut self, now: Timestamp) {
        for track in &mut self.tracks {
            track.minutes.retain(|minute| minute.at <= now);
            track.hours.retain(|hour| hour.at <= now);
            let started = |open: &OpenMinute| open.at * MINUTE_MS <= now.as_millis();
            track.open = track.open.take().filter(started);
        }
        self.flushed_at = 0;
    }

    /// Hands out the figures to write, if any are new and a minute has
    /// passed since the last time.
    pub fn flush_if_due(&mut self, now: Timestamp) -> Option<Flush> {
        if now.as_millis() - self.flushed_at < FLUSH_EVERY_MS {
            return None;
        }
        self.flushed_at = now.as_millis();
        self.take_flush()
    }

    /// Hands out the figures to write, if any are new, whenever the last
    /// time was.
    pub fn take_flush(&mut self) -> Option<Flush> {
        let dirty = std::mem::take(&mut self.dirty);
        let file = self.file.clone()?;
        dirty.then(|| Flush {
            file,
            tracks: self.tracks.clone(),
        })
    }

    /// The figures could not be written: they come with the next flush.
    pub fn write_again(&mut self) {
        self.dirty = true;
    }

    pub fn track(&self, app: &str, process: &str) -> Option<&Track> {
        self.tracks
            .iter()
            .find(|track| track.app == app && track.process == process)
    }

    pub fn tracks(&self) -> impl Iterator<Item = &Track> {
        self.tracks.iter()
    }

    fn track_mut(&mut self, app: &str, process: &str) -> &mut Track {
        let index = match self
            .tracks
            .iter()
            .position(|track| track.app == app && track.process == process)
        {
            Some(index) => index,
            None => {
                self.tracks.push(Track {
                    app: app.to_owned(),
                    process: process.to_owned(),
                    ..Track::default()
                });
                self.tracks.len() - 1
            }
        };
        &mut self.tracks[index]
    }
}

/// How many minutes of figures are kept: the advisor's longest CPU window,
/// and an hour more.
pub fn minutes_kept(thresholds: &Thresholds) -> usize {
    let window = thresholds.scale_out_window.max(thresholds.scale_in_window);
    (window.as_secs() / 60) as usize + 60
}

/// Folds this second's figures in. `gap` says that nothing was read just
/// before: what was being collected then belongs to a minute long gone.
pub fn record(world: &mut World, observation: &Observation, gap: bool) {
    let now = world.now();
    let minute = now.as_millis().div_euclid(MINUTE_MS);
    let keep_minutes = minutes_kept(&world.setting.insight.thresholds);

    // Minutes that are over, and processes that are gone.
    let apps = &world.data.apps;
    let history = &mut world.insight.history;
    let before = history.tracks.len();
    history.tracks.retain(|track| {
        apps.iter()
            .any(|app| app.name == track.app && app.process(&track.process).is_some())
    });
    history.dirty |= history.tracks.len() != before;
    for track in &mut history.tracks {
        if gap || track.open.as_ref().is_some_and(|open| open.at < minute) {
            track.close(keep_minutes);
            history.dirty = true;
        }
    }

    for container in &world.data.cluster.containers {
        if container.state != ContainerState::Running {
            continue;
        }
        let seen = world.seen.of(container);
        let usage = seen.and_then(|seen| observation.usage_of(container, seen));
        let Some(Usage { cores, memory }) = usage else {
            continue;
        };
        if cores.is_none() && memory.is_none() {
            continue;
        }
        let history = &mut world.insight.history;
        history.dirty = true;
        let track = history.track_mut(&container.app, &container.process);
        let open = track.open.get_or_insert_with(|| OpenMinute {
            at: minute,
            ..OpenMinute::default()
        });
        open.cpu_limit = container.cpu_limit as f32;
        open.memory_limit = container.memory_limit.bytes() as f32;
        let entry = open
            .replicas
            .entry(container.id.clone())
            .or_insert((0.0, 0, 0.0, 0.0));
        if let Some(cores) = cores {
            entry.0 += cores;
            entry.1 += 1;
            entry.2 = entry.2.max(cores);
        }
        if let Some(memory) = memory {
            entry.3 = entry.3.max(memory);
        }
    }
}

fn hour_of(at: Timestamp) -> i64 {
    at.as_millis().div_euclid(HOUR_MS)
}

/// How long `minutes` minutes of figures cover.
fn covered(minutes: usize) -> Duration {
    Duration::from_secs(minutes as u64 * 60)
}

/// The `share` percentile of `values` (nearest rank), or `None` if empty.
fn percentile(mut values: Vec<f64>, share: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let rank = ((share * values.len() as f64).ceil() as usize).clamp(1, values.len());
    Some(values[rank - 1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_by_nearest_rank() {
        assert_eq!(percentile(Vec::new(), 0.95), None);
        assert_eq!(percentile(vec![3.0], 0.95), Some(3.0));
        let values: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(percentile(values.clone(), 0.95), Some(95.0));
        assert_eq!(percentile(values, 0.99), Some(99.0));
    }

    #[test]
    fn an_hour_is_folded_when_the_next_begins() {
        let mut track = Track::default();
        for minute in 0..61 {
            track.open = Some(OpenMinute {
                at: minute,
                cpu_limit: 1.0,
                memory_limit: 100.0,
                replicas: BTreeMap::from([(
                    "c".to_owned(),
                    (0.5, 1, 0.5, f64::from(minute as i32)),
                )]),
            });
            track.close(1_000);
        }
        assert_eq!(track.hours.len(), 1);
        assert_eq!(track.hours[0].minutes, 60);
        assert_eq!(track.hours[0].memory_peak, 59.0);
        assert!((track.hours[0].cores - 0.5).abs() < 1e-6);
    }

    #[test]
    fn figures_are_written_once_a_minute_when_new_and_again_after_a_failure() {
        let dir = std::env::temp_dir().join(format!("havn-processes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(FILE);
        let at = |secs: i64| Timestamp::from_millis(1_797_681_600_000 + secs * 1_000);

        let mut history = ProcessHistory::open(Some(file.clone()), ProcessHistory::default());
        assert_eq!(history.flush_if_due(at(0)), None, "nothing is new");
        history.track_mut("shop", "web");
        history.dirty = true;
        assert_eq!(history.flush_if_due(at(59)), None, "not due");

        // Something in the way of the file makes the write fail.
        std::fs::create_dir_all(file.join("in-the-way")).unwrap();
        assert!(!history.flush_if_due(at(60)).unwrap().perform());
        history.write_again();
        std::fs::remove_dir_all(&file).unwrap();
        assert!(history.take_flush().unwrap().perform());
        assert_eq!(history.take_flush(), None, "nothing is new");

        let again = ProcessHistory::open(Some(file), ProcessHistory::default());
        assert!(again.track("shop", "web").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn figures_taken_over_are_written_at_once_and_go_before_the_file() {
        let dir = std::env::temp_dir().join(format!("havn-taken-over-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(FILE);
        for app in ["older", "newer"] {
            let mut taken_over = ProcessHistory::default();
            taken_over.track_mut(app, "web");
            ProcessHistory::open(Some(file.clone()), taken_over);
            let kept = ProcessHistory::open(Some(file.clone()), ProcessHistory::default());
            assert!(kept.track(app, "web").is_some());
            assert_eq!(kept.tracks.len(), 1);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
