//! Where log lines are kept: on disk beside the state file, one file of
//! JSON lines per app and day, so the past can be searched and a line
//! outlives the container that wrote it.
//!
//! ```text
//! havn-data/logs/<app>.<created>/<yyyy-mm-dd>.jsonl
//! ```
//!
//! An app's lines are filed under its name and the moment it was created,
//! so an app deleted and made again under the same name does not inherit
//! the old one's lines. Whole days go once they are older than the logs
//! are kept, and the oldest days go first when the store grows past
//! [`MOST_BYTES`]; the store then says from when it still holds lines.
//!
//! Without a data directory the same is kept in memory, with a smaller
//! limit.
//!
//! The store is written under the engine's lock, a tick's worth of lines at
//! a time. A search reads the days it covers line by line, which takes
//! long enough that everything else must not wait for it: under the lock it
//! is only told where they are ([`LogStore::pages`]). That is plenty for one
//! server; an index is for when it is not.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use havn_types::Timestamp;
use havn_ui_contract::clock::{Clock, Zone, utc};
use havn_ui_contract::data::work::LogLine;

/// The most the store may take on disk.
pub const MOST_BYTES: u64 = 2 << 30;
/// The most it may take in memory, counted roughly.
const MOST_BYTES_IN_MEMORY: u64 = 64 << 20;
const DAY_MS: i64 = 86_400_000;
const DIR: &str = "logs";
const EXTENSION: &str = "jsonl";

/// Where one app's lines are filed: its name and when it was created.
pub fn shelf_of(app: &str, created: Timestamp) -> String {
    format!("{app}.{}", created.as_millis())
}

/// One day of one app's lines.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Day {
    /// Days since 1970-01-01, UTC.
    number: i64,
    shelf: String,
}

#[derive(Clone, Debug, Default)]
pub struct LogStore {
    place: Place,
}

#[derive(Clone, Debug)]
enum Place {
    Memory(BTreeMap<Day, Vec<LogLine>>),
    Disk(PathBuf),
}

impl Default for Place {
    fn default() -> Self {
        Self::Memory(BTreeMap::new())
    }
}

/// Where the lines a search covers are, to be read without the engine's
/// lock. A store in memory hands over a copy.
#[derive(Clone, Debug)]
pub enum Pages {
    Memory(Vec<LogLine>),
    Disk(Vec<PathBuf>),
}

/// What a search found.
#[derive(Debug, Default)]
pub struct Found {
    /// The newest matching lines it was to go by, oldest first.
    pub lines: Vec<LogLine>,
    /// How many matching lines are older than those.
    pub earlier: u64,
    /// How many lines match in all.
    pub total: u64,
}

impl LogStore {
    /// Keeps lines under `dir`, which holds the state file.
    pub fn open(dir: &Path) -> io::Result<Self> {
        let dir = dir.join(DIR);
        fs::create_dir_all(&dir)?;
        Ok(Self {
            place: Place::Disk(dir),
        })
    }

    /// Adds `lines`, all of the app filed under `shelf`.
    pub fn append(&mut self, shelf: &str, lines: &[LogLine]) -> io::Result<()> {
        let mut by_day: BTreeMap<i64, Vec<&LogLine>> = BTreeMap::new();
        for line in lines {
            by_day.entry(day_number(line.at)).or_default().push(line);
        }
        for (number, lines) in by_day {
            let day = Day {
                number,
                shelf: shelf.to_owned(),
            };
            match &mut self.place {
                Place::Memory(days) => days
                    .entry(day)
                    .or_default()
                    .extend(lines.into_iter().cloned()),
                Place::Disk(dir) => {
                    let path = file_of(dir, &day);
                    if let Some(parent) = path.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    let mut bytes = Vec::new();
                    for line in lines {
                        serde_json::to_writer(&mut bytes, line)?;
                        bytes.push(b'\n');
                    }
                    OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)?
                        .write_all(&bytes)?;
                }
            }
        }
        Ok(())
    }

    /// The days of the app filed under `shelf` that the time from `from` to
    /// `to` touches, oldest first.
    pub fn pages(&self, shelf: &str, (from, to): (Timestamp, Timestamp)) -> Pages {
        let days = (day_number(from)..=day_number(to)).map(|number| Day {
            number,
            shelf: shelf.to_owned(),
        });
        match &self.place {
            Place::Memory(held) => Pages::Memory(
                days.filter_map(|day| held.get(&day))
                    .flatten()
                    .cloned()
                    .collect(),
            ),
            Place::Disk(dir) => Pages::Disk(days.map(|day| file_of(dir, &day)).collect()),
        }
    }

    /// Lets go of the lines of apps not in `shelves`, of days before
    /// `keep_from`, and of the oldest days while the store is too big.
    /// Returns the end of the newest day let go for room, if any was.
    pub fn sweep(
        &mut self,
        shelves: &BTreeSet<String>,
        keep_from: Timestamp,
    ) -> io::Result<Option<Timestamp>> {
        let first_day = day_number(keep_from);
        let mut days = self.days()?;
        for (day, _) in &days {
            if !shelves.contains(&day.shelf) || day.number < first_day {
                self.forget(day)?;
            }
        }
        days.retain(|(day, _)| shelves.contains(&day.shelf) && day.number >= first_day);

        let most = match self.place {
            Place::Memory(_) => MOST_BYTES_IN_MEMORY,
            Place::Disk(_) => MOST_BYTES,
        };
        let mut size: u64 = days.iter().map(|(_, bytes)| bytes).sum();
        let mut trimmed = None;
        // Oldest first, across apps.
        days.sort_by_key(|(day, _)| day.number);
        for (day, bytes) in days {
            if size <= most {
                break;
            }
            self.forget(&day)?;
            size -= bytes;
            trimmed = Some(Timestamp::from_millis((day.number + 1) * DAY_MS));
        }
        if let Place::Disk(dir) = &self.place {
            remove_empty_shelves(dir)?;
        }
        Ok(trimmed)
    }

    /// Every day held, with its size in bytes.
    fn days(&self) -> io::Result<Vec<(Day, u64)>> {
        match &self.place {
            Place::Memory(days) => Ok(days
                .iter()
                .map(|(day, lines)| {
                    let bytes = lines.iter().map(|line| line.text.len() as u64 + 96).sum();
                    (day.clone(), bytes)
                })
                .collect()),
            Place::Disk(dir) => {
                let mut days = Vec::new();
                for shelf in fs::read_dir(dir)? {
                    let shelf = shelf?;
                    if !shelf.file_type()?.is_dir() {
                        continue;
                    }
                    let name = shelf.file_name().to_string_lossy().into_owned();
                    for file in fs::read_dir(shelf.path())? {
                        let file = file?;
                        let Some(number) = number_of(&file.path()) else {
                            continue;
                        };
                        let day = Day {
                            number,
                            shelf: name.clone(),
                        };
                        days.push((day, file.metadata()?.len()));
                    }
                }
                Ok(days)
            }
        }
    }

    fn forget(&mut self, day: &Day) -> io::Result<()> {
        match &mut self.place {
            Place::Memory(days) => {
                days.remove(day);
                Ok(())
            }
            Place::Disk(dir) => match fs::remove_file(file_of(dir, day)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            },
        }
    }
}

impl Pages {
    /// The lines written from `from` to `to` that pass `matches`: the
    /// newest `most` of the first `before` of them, and how many there are.
    pub fn search(
        &self,
        span: (Timestamp, Timestamp),
        matches: impl Fn(&LogLine) -> bool,
        before: u64,
        most: usize,
    ) -> io::Result<Found> {
        let mut newest = VecDeque::with_capacity(most + 1);
        let (mut earlier, mut total) = (0, 0);
        self.read(span, |line| {
            if !matches(&line) {
                return;
            }
            total += 1;
            if total > before {
                return;
            }
            newest.push_back(line);
            if newest.len() > most {
                newest.pop_front();
                earlier += 1;
            }
        })?;
        Ok(Found {
            lines: newest.into(),
            earlier,
            total,
        })
    }

    /// Hands every line written from `from` to `to` to `take`, oldest first.
    pub fn read(
        &self,
        (from, to): (Timestamp, Timestamp),
        mut take: impl FnMut(LogLine),
    ) -> io::Result<()> {
        let mut take = |line: LogLine| {
            if from <= line.at && line.at <= to {
                take(line);
            }
        };
        match self {
            Self::Memory(lines) => lines.iter().cloned().for_each(take),
            Self::Disk(files) => {
                for path in files {
                    let file = match File::open(path) {
                        Ok(file) => file,
                        // Nothing was written that day, or it was let go
                        // since the search was asked for.
                        Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                        Err(error) => return Err(error),
                    };
                    for text in BufReader::new(file).split(b'\n') {
                        // A line cut short, by a crash or because it is
                        // being written right now, is passed over.
                        if let Ok(line) = serde_json::from_slice::<LogLine>(&text?) {
                            take(line);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

fn day_number(at: Timestamp) -> i64 {
    at.as_millis().div_euclid(DAY_MS)
}

fn utc_clock() -> Clock {
    Clock {
        zone: Zone::Utc,
        twelve_hour: false,
    }
}

fn file_of(dir: &Path, day: &Day) -> PathBuf {
    let civil = utc_clock().civil(Timestamp::from_millis(day.number * DAY_MS));
    dir.join(&day.shelf).join(format!(
        "{:04}-{:02}-{:02}.{EXTENSION}",
        civil.year, civil.month, civil.day
    ))
}

/// The day a file of the store holds, read from its name.
fn number_of(path: &Path) -> Option<i64> {
    if path.extension()? != EXTENSION {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    let mut parts = stem.splitn(3, '-');
    let year = parts.next()?.parse().ok()?;
    let month = parts.next()?.parse().ok()?;
    let day = parts.next()?.parse().ok()?;
    Some(day_number(utc(year, month, day, 0, 0, 0)))
}

fn remove_empty_shelves(dir: &Path) -> io::Result<()> {
    for shelf in fs::read_dir(dir)? {
        let path = shelf?.path();
        if path.is_dir() && fs::read_dir(&path)?.next().is_none() {
            fs::remove_dir(&path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use havn_ui_contract::data::work::Level;

    use super::*;

    fn line(at: Timestamp, text: &str) -> LogLine {
        LogLine {
            at,
            app: "shop".to_owned(),
            process: "web".to_owned(),
            container: "shop-web-r1-0".to_owned(),
            level: Level::Info,
            text: text.to_owned(),
            event: None,
        }
    }

    fn dir(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("havn-logstore-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn both(test: &str) -> Vec<LogStore> {
        vec![LogStore::default(), LogStore::open(&dir(test)).unwrap()]
    }

    #[test]
    fn lines_are_found_again_by_time_and_by_what_they_say() {
        let day = utc(2026, 12, 19, 0, 0, 0).as_millis();
        for mut store in both("found") {
            let lines: Vec<LogLine> = (0..300)
                .map(|n| {
                    line(
                        Timestamp::from_millis(day + n * 600_000),
                        &format!("line {n}"),
                    )
                })
                .collect();
            store.append("shop.1", &lines).unwrap();
            let all = (
                Timestamp::from_millis(day),
                Timestamp::from_millis(day + 300 * 600_000),
            );
            let found = store
                .pages("shop.1", all)
                .search(all, |_| true, u64::MAX, 120)
                .unwrap();
            assert_eq!((found.total, found.earlier), (300, 180), "{store:?}");
            assert_eq!(found.lines.len(), 120);
            assert_eq!(
                found.lines.last().unwrap().text,
                "line 299",
                "the newest, oldest first"
            );
            // And the lines before those, to the oldest.
            for (before, first, count) in [(180, 60, 120), (60, 0, 60)] {
                let found = store
                    .pages("shop.1", all)
                    .search(all, |_| true, before, 120)
                    .unwrap();
                assert_eq!((found.total, found.earlier), (300, first));
                assert_eq!(found.lines.len(), count);
                assert_eq!(found.lines[0].text, format!("line {first}"));
            }
            let found = store
                .pages("shop.1", all)
                .search(all, |l| l.text.ends_with('7'), u64::MAX, 120)
                .unwrap();
            assert_eq!(found.total, 30);
            let found = store
                .pages("other.1", all)
                .search(all, |_| true, u64::MAX, 120)
                .unwrap();
            assert_eq!(found.total, 0, "another app's shelf is another shelf");
        }
    }

    #[test]
    fn a_line_still_being_written_is_passed_over() {
        let at = utc(2026, 12, 1, 12, 0, 0);
        let mut store = LogStore::open(&dir("half")).unwrap();
        store.append("shop.1", &[line(at, "whole")]).unwrap();
        let pages = store.pages("shop.1", (at, at));
        let Pages::Disk(files) = &pages else {
            panic!("{pages:?}")
        };
        // Cut off in the middle of a letter.
        OpenOptions::new()
            .append(true)
            .open(&files[0])
            .unwrap()
            .write_all(b"{\"text\":\"\xc3")
            .unwrap();
        let found = pages.search((at, at), |_| true, u64::MAX, 120).unwrap();
        assert_eq!(found.total, 1);
    }

    #[test]
    fn old_days_and_deleted_apps_are_let_go() {
        let day = utc(2026, 12, 1, 12, 0, 0);
        for mut store in both("sweep") {
            for n in 0..20 {
                let at = Timestamp::from_millis(day.as_millis() + n * DAY_MS);
                store.append("shop.1", &[line(at, "a")]).unwrap();
                store.append("gone.1", &[line(at, "b")]).unwrap();
            }
            let shelves = BTreeSet::from(["shop.1".to_owned()]);
            let keep_from = Timestamp::from_millis(day.as_millis() + 6 * DAY_MS);
            let trimmed = store.sweep(&shelves, keep_from).unwrap();
            assert_eq!(trimmed, None, "nothing went for room");
            let days = store.days().unwrap();
            assert_eq!(days.len(), 14, "{days:?}");
            assert!(days.iter().all(|(day, _)| day.shelf == "shop.1"));
        }
    }
}
