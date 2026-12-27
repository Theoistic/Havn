//! The audit log on disk: one JSON entry per line in `audit.jsonl`,
//! oldest first, only ever appended to.
//!
//! The state file is replaced whole on every save, which suits state but
//! not a record that only grows and must never be rewritten. So the log
//! lives beside it: an entry is appended once, when it is written, and
//! nothing in Havn opens the file for anything but appending and reading.
//! The world keeps the newest entries in memory for the screens, and
//! older ones are read from here when someone asks for them.
//!
//! Entry ids count from 1 without gaps, so the file's line count is the
//! number of entries, and the id of the next one.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use havn_ui_contract::data::audit::Entry;

use crate::store::StoreError;

const FILE: &str = "audit.jsonl";

#[derive(Debug)]
pub(crate) struct AuditLog {
    path: PathBuf,
}

impl AuditLog {
    /// The log in `dir`, which exists already (the store made it).
    pub fn open(dir: &Path) -> Self {
        Self {
            path: dir.join(FILE),
        }
    }

    fn io(&self) -> impl Fn(io::Error) -> StoreError + '_ {
        |source| StoreError::Io {
            path: self.path.clone(),
            source,
        }
    }

    /// A failed sync can leave complete lines behind. Only append the
    /// missing suffix, and retry the sync even if all lines were present.
    pub fn replay(&self, entries: &[Entry]) -> Result<(), StoreError> {
        let (_, last) = self.newest(0)?;
        let missing = &entries[entries.partition_point(|entry| entry.id <= last)..];
        if missing.is_empty() && !entries.is_empty() {
            return OpenOptions::new()
                .append(true)
                .open(&self.path)
                .and_then(|file| file.sync_data())
                .map_err(self.io());
        }
        self.append(missing)
    }

    /// Appends `entries`, oldest first, and waits until they are on disk.
    pub fn append(&self, entries: &[Entry]) -> Result<(), StoreError> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut lines = Vec::new();
        for entry in entries {
            serde_json::to_writer(&mut lines, entry).map_err(|error| StoreError::Unreadable {
                path: self.path.clone(),
                reason: error.to_string(),
            })?;
            lines.push(b'\n');
        }
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&self.path)
            .map_err(self.io())?;
        // A line a crash cut off is ended first, so it spoils only itself.
        let len = file.metadata().map_err(self.io())?.len();
        if len > 0 {
            let mut last = [0];
            file.seek(SeekFrom::Start(len - 1)).map_err(self.io())?;
            file.read_exact(&mut last).map_err(self.io())?;
            if last[0] != b'\n' {
                lines.insert(0, b'\n');
            }
        }
        file.write_all(&lines).map_err(self.io())?;
        file.sync_data().map_err(self.io())
    }

    /// Keep only the requested window, even when reading years of history.
    fn window(&self, count: usize, before: Option<u64>) -> Result<(Vec<Entry>, u64), StoreError> {
        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
            Err(source) => return Err(self.io()(source)),
        };
        let mut entries = std::collections::VecDeque::new();
        let mut last = 0;
        for line in BufReader::new(file).split(b'\n') {
            let line = line.map_err(self.io())?;
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            match serde_json::from_slice::<Entry>(&line) {
                Ok(entry) => {
                    if before.is_some_and(|id| entry.id >= id) {
                        break;
                    }
                    last = entry.id;
                    if count > 0 {
                        if entries.len() == count {
                            entries.pop_front();
                        }
                        entries.push_back(entry);
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, path = %self.path.display(), "skipped an unreadable audit line");
                }
            }
        }
        Ok((entries.into_iter().rev().collect(), last))
    }

    pub fn newest(&self, count: usize) -> Result<(Vec<Entry>, u64), StoreError> {
        self.window(count, None)
    }

    pub fn before(&self, before: u64, count: usize) -> Result<Vec<Entry>, StoreError> {
        self.window(count, Some(before)).map(|(page, _)| page)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use havn_types::Timestamp;
    use havn_ui_contract::data::audit::{Result, Via};

    use super::*;

    fn entry(id: u64) -> Entry {
        Entry {
            id,
            at: Timestamp::from_millis(i64::try_from(id).unwrap() * 1_000),
            who: "Tóra S.".to_owned(),
            via: Via::WebUi,
            action: "create_app".to_owned(),
            target: format!("app-{id}"),
            result: Result::Succeeded,
            detail: String::new(),
            address: "10.0.0.1".to_owned(),
        }
    }

    #[test]
    fn entries_are_appended_and_read_back_newest_first_in_pages() {
        let dir = std::env::temp_dir().join(format!("havn-audit-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = AuditLog::open(&dir);
        assert_eq!(log.newest(10).unwrap().1, 0, "a fresh log is empty");

        log.append(&(1..=7).map(entry).collect::<Vec<_>>()).unwrap();
        log.append(&[entry(8)]).unwrap();
        // A write cut off half way is skipped, not fatal.
        OpenOptions::new()
            .append(true)
            .open(dir.join(FILE))
            .unwrap()
            .write_all(b"{\"id\":9,\"at")
            .unwrap();
        assert_eq!(log.newest(1).unwrap().1, 8);
        log.append(&[entry(9)]).unwrap();

        let (newest, total) = log.newest(3).unwrap();
        assert_eq!(total, 9);
        assert_eq!(newest.iter().map(|e| e.id).collect::<Vec<_>>(), [9, 8, 7]);
        let older = log.before(6, 3).unwrap();
        assert_eq!(older.iter().map(|e| e.id).collect::<Vec<_>>(), [5, 4, 3]);
        assert_eq!(log.before(2, 50).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
