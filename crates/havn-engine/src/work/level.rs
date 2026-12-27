//! How serious a line is, and which lines belong to the one before.
//!
//! The contract leaves open how a level is read from a line. The rule here:
//!
//! - a JSON line is what its `level`, `severity` or `lvl` field says, as a
//!   word or as the number Pino and Bunyan write, and information without
//!   one;
//! - otherwise the first few words that are not numbers or times are
//!   looked at, so `2026-12-19 15:58:00 ERROR …`, `[WARN] …`,
//!   `level=error …` and `FATAL: …` read as they should;
//! - Python tracebacks and Rust panics are errors;
//! - anything else is information, whether it went to stdout or stderr:
//!   many programs write all their logs to stderr.
//!
//! A stack trace stays one entry: a line that starts with white space, or
//! with `Caused by:`, belongs to the line before it. So does the line that
//! ends a Python traceback and names the exception, and the traceback of an
//! exception that was raised because of that one.

use havn_ui_contract::data::work::Level;
use serde_json::Value;

/// Words at the start of a line that are looked at for a level.
const WORDS_LOOKED_AT: usize = 3;
/// The most lines one entry gathers; a longer trace starts a new entry.
pub const MOST_LINES_IN_ONE: usize = 200;
/// How Python begins a traceback, and that of a group of exceptions, whose
/// other lines are all indented.
const TRACEBACK: &str = "Traceback (most recent call last):";
const GROUP_TRACEBACK: &str = "  + Exception Group Traceback (most recent call last):";
/// What Python writes, with a blank line before and after, between the
/// traceback of an exception and that of the one it led to.
const LED_TO_ANOTHER: [&str; 2] = [
    "During handling of the above exception, another exception occurred:",
    "The above exception was the direct cause of the following exception:",
];

pub fn level(text: &str) -> Level {
    if let Some(level) = json_level(text) {
        return level;
    }
    if begins_traceback(text) || text.contains("panicked at") {
        return Level::Error;
    }
    let words = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty() && !word.contains(|c: char| c.is_ascii_digit()))
        .take(WORDS_LOOKED_AT);
    for word in words {
        if let Some(level) = named(word) {
            return level;
        }
    }
    Level::Info
}

/// The level a word names, if it names one.
fn named(word: &str) -> Option<Level> {
    const ERRORS: [&str; 9] = [
        "error", "err", "fatal", "panic", "critical", "crit", "emerg", "alert", "severe",
    ];
    const WARNINGS: [&str; 2] = ["warn", "warning"];
    let word = word.to_ascii_lowercase();
    if ERRORS.contains(&word.as_str()) {
        Some(Level::Error)
    } else if WARNINGS.contains(&word.as_str()) {
        Some(Level::Warn)
    } else {
        None
    }
}

/// The level of a JSON log line: its level field, or information when it
/// has none. Only lines that look like objects are parsed.
fn json_level(text: &str) -> Option<Level> {
    let trimmed = text.trim();
    if !(trimmed.starts_with('{') && trimmed.ends_with('}')) {
        return None;
    }
    let object: serde_json::Map<String, Value> = serde_json::from_str(trimmed).ok()?;
    let mut fields = ["level", "severity", "lvl"].iter();
    let level = fields.find_map(|key| match object.get(*key)? {
        Value::String(word) => Some(named(word).unwrap_or(Level::Info)),
        Value::Number(number) => Some(numbered(number.as_u64()?)),
        _ => None,
    });
    Some(level.unwrap_or(Level::Info))
}

/// The level a number stands for: 40 is a warning, 50 an error and 60 fatal.
fn numbered(number: u64) -> Level {
    match number {
        50..=60 => Level::Error,
        40..50 => Level::Warn,
        _ => Level::Info,
    }
}

/// What a container wrote last, as far as the lines after it go.
#[derive(Clone, Debug)]
pub struct Entry {
    /// That of its most serious line.
    pub level: Level,
    /// In a Python traceback, the last line that is not indented.
    traceback: Option<String>,
}

impl Entry {
    /// An entry that begins with the line `text`.
    pub fn new(text: &str) -> Self {
        Self {
            level: level(text),
            traceback: begins_traceback(text).then(|| text.to_owned()),
        }
    }

    /// Whether the line `text`, which was written next, belongs to it.
    pub fn continues_with(&self, text: &str) -> bool {
        (is_indented(text) && !begins_traceback(text))
            || text.starts_with("Caused by:")
            || self.continues_traceback(text)
    }

    /// The lines of a Python traceback that are not indented: the exception
    /// itself, and then what leads to the next traceback of a chain. Anything
    /// else is the program's next line.
    fn continues_traceback(&self, text: &str) -> bool {
        match self.traceback.as_deref() {
            None => false,
            Some(TRACEBACK) => names_exception(text),
            Some(line) if LED_TO_ANOTHER.contains(&line) => {
                text.is_empty() || begins_traceback(text)
            }
            Some(_) => text.is_empty() || LED_TO_ANOTHER.contains(&text),
        }
    }

    /// Adds the line `text`, which continues it.
    pub fn add(&mut self, text: &str) {
        self.level = worse(self.level, level(text));
        if let Some(last) = &mut self.traceback
            && (begins_traceback(text) || !(text.is_empty() || is_indented(text)))
        {
            text.clone_into(last);
        }
    }
}

fn is_indented(line: &str) -> bool {
    line.starts_with([' ', '\t'])
}

fn begins_traceback(line: &str) -> bool {
    line.starts_with(TRACEBACK) || line.starts_with(GROUP_TRACEBACK)
}

/// Whether a line is `ValueError: bad price` or `json.JSONDecodeError`: it
/// begins with the name of a class.
fn names_exception(text: &str) -> bool {
    let name = text.split(':').next().unwrap_or_default();
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || ['_', '.', '<', '>'].contains(&c))
}

/// The more serious of two levels.
fn worse(a: Level, b: Level) -> Level {
    let rank = |level| match level {
        Level::Info => 0,
        Level::Warn => 1,
        Level::Error => 2,
    };
    if rank(b) > rank(a) { b } else { a }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_level_is_read_from_the_start_of_the_line() {
        assert_eq!(level("2026-12-19 15:58:00,123 ERROR db gone"), Level::Error);
        assert_eq!(level("[2026-12-19T15:58:00Z] WARN slow"), Level::Warn);
        assert_eq!(level("level=error msg=\"boom\""), Level::Error);
        assert_eq!(
            level("W1219 15:58:00 cache cold"),
            Level::Info,
            "glog's W1219 holds digits"
        );
        assert_eq!(level("FATAL: could not bind"), Level::Error);
        assert_eq!(level("GET /api/errors 200 4ms"), Level::Info);
        assert_eq!(
            level("Processed 3 jobs, no error at all"),
            Level::Info,
            "only the first words count"
        );
        assert_eq!(
            level("thread 'main' panicked at src/main.rs:3:5"),
            Level::Error
        );
        assert_eq!(level("Traceback (most recent call last):"), Level::Error);
    }

    #[test]
    fn json_lines_say_their_own_level() {
        assert_eq!(level(r#"{"level":"warn","msg":"slow"}"#), Level::Warn);
        assert_eq!(level(r#"{"severity":"ERROR","msg":"x"}"#), Level::Error);
        assert_eq!(level(r#"{"level":"debug","msg":"x"}"#), Level::Info);
        assert_eq!(level(r#"{"msg":"error everywhere"}"#), Level::Info);
    }

    #[test]
    fn json_lines_may_give_their_level_as_a_number() {
        for (number, says) in [
            (20, Level::Info),
            (30, Level::Info),
            (40, Level::Warn),
            (50, Level::Error),
            (60, Level::Error),
        ] {
            let line = format!(r#"{{"level":{number},"time":1797695880000,"msg":"x"}}"#);
            assert_eq!(level(&line), says, "{line}");
        }
    }

    #[test]
    fn indented_lines_continue_the_entry_before() {
        let entry = Entry::new("Unhandled error: connection reset by peer");
        assert!(entry.continues_with("    at Pool.acquire (pool.js:118)"));
        assert!(entry.continues_with("\tat java.lang.Thread.run"));
        assert!(entry.continues_with("Caused by: java.io.IOException"));
        assert!(!entry.continues_with("GET / 200"));
        assert!(!entry.continues_with(""));
        assert!(!entry.continues_with("ValueError: bad price"));
    }

    /// The entries that lines written one after the other become.
    fn entries(lines: &str) -> Vec<String> {
        let mut entries: Vec<(Entry, String)> = Vec::new();
        for line in lines.split('\n') {
            match entries.last_mut() {
                Some((entry, text)) if entry.continues_with(line) => {
                    entry.add(line);
                    text.push('\n');
                    text.push_str(line);
                }
                _ => entries.push((Entry::new(line), line.to_owned())),
            }
        }
        entries.into_iter().map(|(_, text)| text).collect()
    }

    #[test]
    fn a_python_traceback_ends_with_its_exception() {
        let traceback = "Traceback (most recent call last):\n  File \"shop.py\", line 4, in <module>\n    price(\"x\")\n    ^^^^^^^^^^\nValueError: bad price";
        // Nothing the program writes next belongs to it.
        for next in [
            "Processed order 4",
            "ValueError: said once more",
            "INFO:root:on",
        ] {
            assert_eq!(entries(&format!("{traceback}\n{next}")), [traceback, next]);
        }
        // A line of another thread between the two is not the exception.
        let (stack, _) = traceback.rsplit_once('\n').unwrap();
        for between in ["GET / 200 3ms", "12:30:01 ready", "{\"level\":30}"] {
            assert_eq!(entries(&format!("{stack}\n{between}")), [stack, between]);
        }

        for sentence in LED_TO_ANOTHER {
            let chain = format!(
                "{traceback}\n\n{sentence}\n\n{TRACEBACK}\n  File \"shop.py\", line 6, in <module>\nshop.errors.OrderFailed"
            );
            assert_eq!(
                entries(&format!("{chain}\nProcessed order 4")),
                [chain.as_str(), "Processed order 4"]
            );
        }
    }

    #[test]
    fn a_python_traceback_of_a_group_is_an_entry_of_its_own() {
        let group = format!(
            "{GROUP_TRACEBACK}\n  |   File \"shop.py\", line 4, in <module>\n  | ExceptionGroup: orders (2 sub-exceptions)\n  +-+---------------- 1 ----------------\n    | ValueError: bad price\n    +------------------------------------"
        );
        assert_eq!(level(&group), Level::Error);
        let written = format!("GET / 200\n{group}\nProcessed order 4");
        assert_eq!(
            entries(&written),
            ["GET / 200", &group, "Processed order 4"]
        );
        // In a chain, before a traceback and behind it.
        let one = format!("{TRACEBACK}\n  File \"shop.py\", line 6, in <module>\nKeyError: 'x'");
        let led = LED_TO_ANOTHER[1];
        for chain in [
            format!("{group}\n\n{led}\n\n{one}"),
            format!("{one}\n\n{led}\n\n{group}\n\n{led}\n\n{one}"),
        ] {
            assert_eq!(entries(&format!("{chain}\n{one}")), [chain.as_str(), &one]);
        }
    }
}
