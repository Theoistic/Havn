//! What an app's containers wrote.

use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_contract::clock::iso;
use havn_ui_contract::data::work::{self, Before, Cmd, LogFilter, LogLine, LogRange};
use serde::Serialize;

use super::super::answer::{Answer, Cuts, Reply, short};
use super::super::args::{Kind, Param};
use super::{APP, Call, Effect, Run, Tool};

/// How far back a search goes, by the word an agent uses.
const RANGES: [(&str, LogRange); 5] = [
    ("newest", LogRange::Live),
    ("hour", LogRange::Hour),
    ("day", LogRange::Day),
    ("week", LogRange::Week),
    ("fortnight", LogRange::Fortnight),
];
const WORDS: [&str; 5] = [
    RANGES[0].0,
    RANGES[1].0,
    RANGES[2].0,
    RANGES[3].0,
    RANGES[4].0,
];

/// As many lines as Havn hands over for one search.
const MOST: u32 = work::Older::MOST as u32;
const USUAL: u32 = 50;

pub(super) const READ: Tool = Tool {
    name: "read_logs",
    title: "Read an app's log",
    says: "The newest log lines of an app, oldest first, from all of its containers. With search only the lines that hold that text. With range it looks through everything written in the last hour, day, week or 14 days (fortnight) instead of only the newest lines Havn has at hand. \"searched\" says how far back it looked. When there are lines before those in the answer, \"older\" is the place to go on from.",
    params: &[
        APP,
        Param::optional(
            "search",
            Kind::Text,
            "Text a line or its container's name has to hold. Upper and lower case are the same.",
        ),
        Param::optional(
            "range",
            Kind::OneOf(&WORDS),
            "How far back to look. newest is the usual.",
        ),
        Param::optional(
            "limit",
            Kind::Number(1..=MOST),
            "The most lines to answer with. 50 is the usual.",
        ),
        Param::optional(
            "before",
            Kind::Text,
            "What an earlier answer gave as older: answers with the lines before that one's, from the same range. Give the same search too.",
        ),
    ],
    effect: Effect::Reads,
    run: Run::Waits(|call| Box::pin(read(call))),
};

#[derive(Serialize)]
struct Lines<'a> {
    app: &'a str,
    /// What was looked through. An empty answer says nothing about the rest.
    searched: String,
    /// Each with its time and its container in front.
    lines: Vec<String>,
    /// The place before them, when a range has more ([`place`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    older: Option<String>,
}

async fn read(call: &Call<'_>) -> Reply {
    let (range, before) = match call.args.text("before") {
        "" => (named(call.args.text("range")), None),
        text => {
            let (range, before) = place(text)
                .ok_or("before is what an earlier answer of read_logs gave as older.")?;
            (Some(range), Some(before))
        }
    };
    let range = range.unwrap_or(LogRange::Live);
    let filter = LogFilter {
        search: call.args.text("search").to_owned(),
        ..LogFilter::default()
    };
    let most = call.args.number("limit", USUAL);

    // The newest lines are there already, and wait for no other question.
    let _turn = if range == LogRange::Live {
        None
    } else {
        let turn = call.turn().await?;
        call.send(Cmd::LoadLogs {
            app: call.app().to_owned(),
            range,
            search: filter.search.clone(),
            before,
        })?;
        Some(turn)
    };
    let data = call.see();
    let app = call.known_app(&data)?.name.as_str();
    let found = if range == LogRange::Live {
        at_hand(&data.work, app, &filter)
    } else {
        older(&data.work, app, range, &filter)?
    };

    let mut cuts = Cuts::default();
    let before = found.earlier + found.lines.len() as u64;
    let newest = found.lines.into_iter().map(line);
    let lines = Cuts::default().last("lines", newest, most as usize);
    cuts.note("lines", lines.len() as u64, found.all);
    // Those that did not fit into this answer are the last of the next one.
    let before = before - lines.len() as u64;
    let older = found
        .as_of
        .filter(|_| before > 0)
        .map(|as_of| place_of(range, as_of, before, found.all));
    let body = Lines {
        app,
        searched: found.searched,
        lines,
        older,
    };
    Answer::new(&data, body)
        .outside("lines were written by the app, which repeats what its visitors send")
        .cut(cuts)
        .reply()
}

/// The range an agent calls `word`.
fn named(word: &str) -> Option<LogRange> {
    let mut known = RANGES.into_iter();
    known
        .find(|(known, _)| *known == word)
        .map(|(_, range)| range)
}

/// A place in the lines of a range, as text for an agent to hand back:
/// `hour-1797695880000-180-300`.
fn place_of(range: LogRange, as_of: Timestamp, lines: u64, total: u64) -> String {
    let mut known = RANGES.into_iter();
    let word = known
        .find(|(_, known)| *known == range)
        .map_or("", |(word, _)| word);
    format!("{word}-{}-{lines}-{total}", as_of.as_millis())
}

/// Reads what [`place_of`] wrote.
fn place(text: &str) -> Option<(LogRange, Before)> {
    let mut parts = text.split('-');
    let range = named(parts.next()?).filter(|range| *range != LogRange::Live)?;
    let before = Before {
        as_of: Timestamp::from_millis(parts.next()?.parse().ok()?),
        lines: parts.next()?.parse().ok()?,
        total: parts.next()?.parse().ok()?,
    };
    Some((range, before))
}

/// Lines that match, oldest first.
struct Found<'a> {
    lines: Vec<&'a LogLine>,
    /// How many of a range there are before them, and as of when.
    earlier: u64,
    as_of: Option<Timestamp>,
    /// How many match in all.
    all: u64,
    searched: String,
}

/// Those of the newest lines of `app`, which are few when it writes much.
fn at_hand<'a>(work: &'a work::Data, app: &str, filter: &LogFilter) -> Found<'a> {
    let mut lines: Vec<&LogLine> = work.logs.iter().filter(|line| line.app == app).collect();
    let searched = match lines.first() {
        None => "the newest lines Havn has at hand, and there are none; range looks further back"
            .to_owned(),
        Some(oldest) => format!(
            "only the {} newest lines Havn has at hand, back to {}; range looks further back",
            lines.len(),
            iso(oldest.at)
        ),
    };
    lines.retain(|line| filter.passes(line));
    Found {
        all: lines.len() as u64,
        lines,
        earlier: 0,
        as_of: None,
        searched,
    }
}

/// Those the search over `range` found, that was just made.
fn older<'a>(
    work: &'a work::Data,
    app: &str,
    range: LogRange,
    filter: &LogFilter,
) -> Result<Found<'a>, String> {
    // Somebody else with the same token may have searched meanwhile.
    let older = work
        .older
        .as_ref()
        .filter(|older| older.app == app && older.range == range && older.search == filter.search)
        .ok_or("Another search with this token took this one's place. Ask again.")?;
    let from = older.as_of.minus(Duration::from_secs(range.seconds()));
    let mut searched = range.words().to_owned();
    if older.kept_from > from {
        searched.push_str(&format!(
            ", but only back to {}: what was written before that is gone",
            iso(older.kept_from)
        ));
    }
    Ok(Found {
        lines: older.lines.iter().collect(),
        earlier: older.earlier,
        as_of: Some(older.as_of),
        all: older.total,
        searched,
    })
}

/// `2026-12-19T15:58:12Z shop-web-r3-0 GET / 200`.
fn line(line: &LogLine) -> String {
    let what = match &line.event {
        // Not output: something that happened to the container then.
        Some(event) => format!("[{event}] "),
        None => String::new(),
    };
    format!(
        "{} {} {what}{}",
        iso(line.at),
        line.container,
        short(&line.text)
    )
}
