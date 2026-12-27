//! What mock containers write.
//!
//! A one-off container (labelled [`havn_runtime_api::labels::ONCE`]: a
//! one-off command or a job run) plays its command by a few rules a person can use to try
//! things out, as the UI's simulation does:
//!
//! - `echo TEXT` writes TEXT; `echo TEXT >&2` writes it to stderr;
//! - `sleep N` keeps the container running for N seconds of real time;
//! - `exit N` ends it with code N, `false` with 1, `true` does nothing;
//! - anything else is not run, says so in one line, and counts as done.
//!
//! Steps are separated by `&&` or `;`. When the steps run out the container
//! exits with 0.
//!
//! Any other container is a service, whatever its command. It writes
//! nothing unless chatter is on ([`crate::MockRuntime::set_chatter`]), and
//! then a made-up but plausible line now and then, so `havn server
//! --runtime mock` has logs to show. Tests leave chatter off and write the
//! lines they need with [`crate::MockRuntime::write_log`].

use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime};

use havn_runtime_api::{LogLine, LogSource};
use havn_types::Timestamp;

use crate::synthetic::stable_hash;

/// Lines a container keeps. Older ones are dropped, as a log driver with a
/// size limit would.
const LINES_KEPT: usize = 10_000;
/// After a long quiet spell a chatty container does not write everything
/// it would have written meanwhile: at most this many lines at once.
const MOST_CHATTER_AT_ONCE: u32 = 5;

/// Everything one container has written, and what it still has to do.
pub(crate) struct Output {
    lines: VecDeque<LogLine>,
    /// Lines dropped from the front so far, so positions stay absolute.
    dropped: usize,
    script: Option<Script>,
    /// When the last chatter line was due, and how many were written.
    chatter_at: Instant,
    chattered: u64,
}

/// Where a reader of the log is: a line's absolute position.
pub(crate) type Cursor = usize;

impl Output {
    /// The output of a container whose command is `command`, if it was
    /// given one.
    pub(crate) fn new(command: Option<&[String]>, now: Instant) -> Self {
        Self {
            lines: VecDeque::new(),
            dropped: 0,
            script: command.map(Script::read),
            chatter_at: now,
            chattered: 0,
        }
    }

    pub(crate) fn write(&mut self, source: LogSource, line: impl Into<String>) {
        self.lines.push_back(LogLine {
            at: Some(Timestamp::from_system_time(SystemTime::now())),
            source,
            line: line.into(),
        });
        if self.lines.len() > LINES_KEPT {
            self.lines.pop_front();
            self.dropped += 1;
        }
    }

    /// The position after the last line.
    pub(crate) fn end(&self) -> Cursor {
        self.dropped + self.lines.len()
    }

    /// Where a reader asking for at most `tail` of the newest lines, written
    /// at or after `since`, starts.
    pub(crate) fn start(&self, tail: Option<u32>, since: Option<Timestamp>) -> Cursor {
        let mut at = self.dropped;
        if let Some(since) = since {
            at += self
                .lines
                .iter()
                .take_while(|line| line.at.is_some_and(|written| written < since))
                .count();
        }
        if let Some(tail) = tail {
            let tail = usize::try_from(tail).unwrap_or(usize::MAX);
            at = at.max(self.end().saturating_sub(tail));
        }
        at
    }

    /// The line at `cursor`, or the first one still kept after it. Returns
    /// the line and the cursor after it.
    pub(crate) fn line(&self, cursor: Cursor) -> Option<(LogLine, Cursor)> {
        let cursor = cursor.max(self.dropped);
        let line = self.lines.get(cursor - self.dropped)?.clone();
        Some((line, cursor + 1))
    }

    /// Plays the command on as far as it goes at `now`. Returns the exit
    /// code once it has ended.
    pub(crate) fn play(&mut self, now: Instant) -> Option<i64> {
        let script = self.script.as_mut()?;
        let mut said = Vec::new();
        let ended = script.play(now, &mut said);
        for (source, line) in said {
            self.write(source, line);
        }
        ended
    }

    /// Writes the chatter lines due by `now`, for a service `name` that runs.
    pub(crate) fn chatter(&mut self, name: &str, every: Duration, now: Instant) {
        if self.script.is_some() || every.is_zero() {
            return;
        }
        let mut written = 0;
        while self.chatter_at + every <= now {
            self.chatter_at += every;
            if written == MOST_CHATTER_AT_ONCE {
                // Too far behind: skip to now rather than write a flood.
                self.chatter_at = now;
                break;
            }
            self.chattered += 1;
            let (source, line) = chatter_line(name, self.chattered);
            self.write(source, line);
            written += 1;
        }
    }

    /// Called when the container starts, so time spent stopped writes no
    /// chatter.
    pub(crate) fn resume(&mut self, now: Instant) {
        self.chatter_at = now;
    }
}

/// A command, as the steps the mock plays.
struct Script {
    steps: VecDeque<Step>,
    /// When the step being slept through ends.
    awake_at: Option<Instant>,
}

#[derive(Debug, PartialEq)]
enum Step {
    Say(LogSource, String),
    Sleep(Duration),
    Exit(i64),
    /// Not run: only said to be.
    Other(String),
}

impl Script {
    /// Reads `["/bin/sh", "-c", "…"]`, `["cmd", "/S", "/C", "…"]` or any
    /// other command line.
    fn read(command: &[String]) -> Self {
        let line = match command {
            [shell, flag, script] if flag == "-c" && shell.ends_with("sh") => script.clone(),
            [shell, .., script] if shell.eq_ignore_ascii_case("cmd") => script.clone(),
            other => other.join(" "),
        };
        let steps = line
            .split("&&")
            .flat_map(|part| part.split(';'))
            .map(str::trim)
            .filter(|step| !step.is_empty())
            .filter_map(step)
            .collect();
        Self {
            steps,
            awake_at: None,
        }
    }

    fn play(&mut self, now: Instant, said: &mut Vec<(LogSource, String)>) -> Option<i64> {
        while let Some(step) = self.steps.front() {
            match step {
                Step::Sleep(duration) => {
                    let awake_at = *self.awake_at.get_or_insert(now + *duration);
                    if now < awake_at {
                        return None;
                    }
                    self.awake_at = None;
                }
                Step::Say(source, text) => said.push((*source, text.clone())),
                Step::Other(text) => said.push((
                    LogSource::Stdout,
                    format!("mock: \"{text}\" is not run for real; it counts as done"),
                )),
                Step::Exit(code) => {
                    let code = *code;
                    self.steps.clear();
                    return Some(code);
                }
            }
            self.steps.pop_front();
        }
        Some(0)
    }
}

/// One step of a command line, or `None` for one that does nothing.
fn step(text: &str) -> Option<Step> {
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let rest = rest.trim();
    Some(match word {
        "true" => return None,
        "false" => Step::Exit(1),
        "exit" => Step::Exit(rest.parse().unwrap_or(0)),
        "sleep" => match rest.parse::<f64>() {
            Ok(seconds) if seconds.is_finite() && seconds >= 0.0 => {
                Step::Sleep(Duration::from_secs_f64(seconds.min(1e9)))
            }
            _ => Step::Other(text.to_owned()),
        },
        "echo" => {
            let (rest, source) = match rest
                .strip_suffix("1>&2")
                .or_else(|| rest.strip_suffix(">&2"))
            {
                Some(rest) => (rest.trim(), LogSource::Stderr),
                None => (rest, LogSource::Stdout),
            };
            Step::Say(source, unquote(rest).to_owned())
        }
        _ => Step::Other(text.to_owned()),
    })
}

fn unquote(text: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = text
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
        {
            return inner;
        }
    }
    text
}

/// The `seq`th made-up line of the service `name`: mostly requests, now and
/// then a slow one or an error, the same every time for the same name.
fn chatter_line(name: &str, seq: u64) -> (LogSource, String) {
    let roll = stable_hash(format!("{name}/{seq}").as_bytes());
    let pick = roll % 100;
    let millis = 3 + (roll >> 8) % 90;
    let path = [
        "/",
        "/api/items",
        "/api/items/42",
        "/healthz",
        "/assets/app.css",
    ][((roll >> 16) % 5) as usize];
    match pick {
        0..=69 => (LogSource::Stdout, format!("GET {path} 200 {millis}ms")),
        70..=84 => (
            LogSource::Stdout,
            format!("POST /api/items 201 {}ms", millis + 20),
        ),
        85..=94 => (
            LogSource::Stderr,
            format!("WARN GET {path} 200 {}ms slow request", 1_000 + millis * 10),
        ),
        _ => (
            LogSource::Stderr,
            "ERROR POST /api/items 500 the database did not answer\n    at Pool.acquire (pool.js:118)\n    at handler (routes/items.js:17)"
                .to_owned(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Vec<String> {
        vec!["/bin/sh".to_owned(), "-c".to_owned(), script.to_owned()]
    }

    fn texts(output: &Output) -> Vec<String> {
        output.lines.iter().map(|line| line.line.clone()).collect()
    }

    #[test]
    fn a_command_says_what_it_echoes_and_ends_with_its_code() {
        let now = Instant::now();
        let mut output = Output::new(Some(&sh("echo 'hello there' && exit 3")), now);
        assert_eq!(output.play(now), Some(3));
        assert_eq!(texts(&output), vec!["hello there"]);
    }

    #[test]
    fn a_sleep_keeps_it_running_until_its_time() {
        let now = Instant::now();
        let mut output = Output::new(Some(&sh("echo a; sleep 10; echo b >&2")), now);
        assert_eq!(output.play(now), None);
        assert_eq!(output.play(now + Duration::from_secs(9)), None);
        assert_eq!(output.play(now + Duration::from_secs(10)), Some(0));
        assert_eq!(texts(&output), vec!["a", "b"]);
        assert_eq!(output.lines[1].source, LogSource::Stderr);
    }

    #[test]
    fn what_cannot_be_run_says_so_and_counts_as_done() {
        let now = Instant::now();
        let mut output = Output::new(Some(&sh("bin/rake stats")), now);
        assert_eq!(output.play(now), Some(0));
        assert!(texts(&output)[0].contains("bin/rake stats"));
        assert_eq!(
            Output::new(Some(&sh("false")), now).play(now),
            Some(1),
            "false fails"
        );
    }

    #[test]
    fn positions_stay_absolute_when_old_lines_are_dropped() {
        let now = Instant::now();
        let mut output = Output::new(None, now);
        for index in 0..LINES_KEPT + 5 {
            output.write(LogSource::Stdout, index.to_string());
        }
        assert_eq!(output.end(), LINES_KEPT + 5);
        let (first, next) = output.line(0).unwrap();
        assert_eq!((first.line.as_str(), next), ("5", 6));
        assert_eq!(output.start(Some(2), None), LINES_KEPT + 3);
    }

    #[test]
    fn chatter_is_written_only_when_due_and_never_as_a_flood() {
        let now = Instant::now();
        let mut output = Output::new(None, now);
        output.chatter(
            "shop-web",
            Duration::from_secs(2),
            now + Duration::from_secs(1),
        );
        assert_eq!(output.end(), 0);
        output.chatter(
            "shop-web",
            Duration::from_secs(2),
            now + Duration::from_secs(4),
        );
        assert_eq!(output.end(), 2);
        output.chatter(
            "shop-web",
            Duration::from_secs(2),
            now + Duration::from_secs(400),
        );
        assert_eq!(output.end(), 2 + MOST_CHATTER_AT_ONCE as usize);
    }
}
