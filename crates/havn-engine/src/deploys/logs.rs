//! The log of a deploy, and how much of it is kept.
//!
//! It is part of the state that every page is sent and that is written to
//! disk, and a build or a release command can write any amount.

use havn_ui_contract::data::deploys::{LogEntry, StepKind};

use crate::hidden::Hidden;
use crate::world::World;

/// The most one log holds: the first lines, which say what is being
/// deployed, and the newest, which say how it went. A line between them says
/// how many were left out.
const LINES: usize = 2_000;
const BYTES: usize = 256 << 10;
/// How much of that the first lines take.
const FIRST_LINES: usize = 300;
const FIRST_BYTES: usize = 64 << 10;
/// A line longer than this is cut.
const LINE_BYTES: usize = 4 << 10;
/// How the line where some were left out ends, after their number.
const LEFT_OUT: &str = " lines were left out here.";
/// How many ended deploys of one app keep their log.
const KEPT: usize = 20;

/// Adds one line to the log of deploy `id`.
pub(crate) fn log(world: &mut World, id: u32, step: StepKind, text: &str, is_error: bool) {
    let line = LogEntry {
        at: world.now(),
        step,
        text: text.to_owned(),
        is_error,
    };
    write(world, id, vec![line]);
}

/// Adds `lines` to the log of deploy `id`, without the values of the app's
/// secrets.
pub(crate) fn write(world: &mut World, id: u32, mut lines: Vec<LogEntry>) {
    let hidden = hidden(world, id);
    if let Some(deploy) = world.deploy_mut(id) {
        for line in &mut lines {
            line.text = hidden.out_of(&line.text);
            shorten(&mut line.text);
        }
        deploy.log.append(&mut lines);
        cap(&mut deploy.log);
    }
}

/// What is not to be read in the log of deploy `id`, nor in why it failed.
pub(super) fn hidden(world: &World, id: u32) -> Hidden {
    world.deploy(id).map_or_else(Hidden::default, |deploy| {
        Hidden::of(world, &deploy.app, deploy.release)
    })
}

fn shorten(line: &mut String) {
    let all = line.len();
    if all <= LINE_BYTES {
        return;
    }
    let mut cut = LINE_BYTES;
    while !line.is_char_boundary(cut) {
        cut -= 1;
    }
    line.truncate(cut);
    line.push_str(&format!(" (cut here, {} bytes more)", all - cut));
}

fn bytes(lines: &[LogEntry]) -> usize {
    lines.iter().map(|line| line.text.len()).sum()
}

/// Keeps `log` within [`LINES`] and [`BYTES`]. The line that says how many
/// are missing stands right after the first ones, and carries the count from
/// one call to the next.
fn cap(log: &mut Vec<LogEntry>) {
    if log.len() <= LINES && bytes(log) <= BYTES {
        return;
    }
    let mut starts = log.iter().take(FIRST_LINES + 1);
    let gap = starts.position(|line| missing(line).is_some());
    let first = gap.unwrap_or_else(|| {
        let mut taken = 0;
        let fits = log.iter().take(FIRST_LINES).take_while(|line| {
            taken += line.text.len();
            taken <= FIRST_BYTES
        });
        fits.count()
    });
    let mut newest = log.split_off(first);
    // The first time, the line it takes the place of is left out as well.
    let mut mark = newest.remove(0);
    let before = missing(&mark).unwrap_or(1);
    let mut room = BYTES.saturating_sub(bytes(log));
    let fits = newest.iter().rev().take(LINES - first - 1);
    let fits = fits.take_while(|line| {
        let fits = line.text.len() <= room;
        room = room.saturating_sub(line.text.len());
        fits
    });
    let gone = newest.len() - fits.count();
    mark.text = format!("{}{LEFT_OUT}", before + gone);
    mark.is_error = false;
    log.push(mark);
    log.extend(newest.drain(gone..));
}

/// How many lines were left out where `line` stands, if it is the one that
/// says so.
fn missing(line: &LogEntry) -> Option<usize> {
    line.text.strip_suffix(LEFT_OUT)?.parse().ok()
}

/// Lets go of the logs of `app`'s ended deploys, but for the newest
/// [`KEPT`], and of what scans found in their images. The deploys themselves
/// stay: they are small, and the history links to them.
pub(super) fn drop_old_logs(world: &mut World, app: &str) {
    let ended = world
        .data
        .deploys
        .iter_mut()
        .filter(|deploy| deploy.app == app && !deploy.state.is_active());
    let mut old = Vec::new();
    for deploy in ended.skip(KEPT) {
        old.push(deploy.release);
        if deploy.log.len() > 1 {
            deploy.log.truncate(1);
            deploy.log[0].text = format!(
                "This log is no longer kept. Havn keeps the logs of each app's newest {KEPT} deploys."
            );
            deploy.log[0].is_error = false;
        }
    }
    crate::scan::drop_findings(world, app, &old);
}

#[cfg(test)]
mod tests {
    use havn_types::Timestamp;

    use super::*;

    fn line(number: i64, text: String) -> LogEntry {
        LogEntry {
            at: Timestamp::from_millis(number),
            step: StepKind::Build,
            text,
            is_error: false,
        }
    }

    #[test]
    fn a_long_log_keeps_its_first_and_its_newest_lines() {
        let mut log = Vec::new();
        for number in 1..=5_000 {
            log.push(line(number, format!("line {number}")));
            cap(&mut log);
        }
        assert_eq!(log.len(), LINES);
        assert_eq!(log[FIRST_LINES - 1].text, "line 300");
        // 300 first lines, this one, and the newest 1,699 of 5,000.
        assert_eq!(log[FIRST_LINES].text, "3001 lines were left out here.");
        assert_eq!(log[FIRST_LINES + 1].text, "line 3302");
        assert_eq!(log[LINES - 1].text, "line 5000");
    }

    #[test]
    fn a_log_of_long_lines_is_kept_within_its_bytes() {
        let long = |number: i64| format!("{number} {}", "x".repeat(LINE_BYTES - 10));
        let mut log = Vec::new();
        for batch in 0..100 {
            log.extend((1..=50).map(|index| line(0, long(batch * 50 + index))));
            cap(&mut log);
        }
        let mark = log.iter().position(|line| missing(line).is_some());
        assert_eq!(mark, Some(FIRST_BYTES / LINE_BYTES));
        let mark = &log[FIRST_BYTES / LINE_BYTES];
        assert_eq!(missing(mark), Some(5_000 + 1 - log.len()));
        assert!(bytes(&log) <= BYTES + mark.text.len(), "{}", bytes(&log));
        assert_eq!(log[0].text, long(1));
        assert_eq!(log.last().map(|line| &line.text), Some(&long(5_000)));
    }

    #[test]
    fn a_line_without_end_is_cut_between_letters() {
        let mut text = "\u{f8}".repeat(LINE_BYTES);
        text.insert(0, 'a');
        shorten(&mut text);
        let (kept, says) = text.split_at(LINE_BYTES - 1);
        assert!(kept.ends_with('\u{f8}'));
        assert_eq!(says, " (cut here, 4098 bytes more)");
    }
}
