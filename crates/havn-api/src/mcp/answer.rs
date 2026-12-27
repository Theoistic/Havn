//! What a tool answers: one JSON object, as text. It says the time, which
//! parts of it come from outside Havn, and what was left out so that it
//! stays short enough to read.

use havn_ui_contract::clock::iso;
use havn_ui_contract::data::Snapshot;
use serde::Serialize;

/// What a tool says: its answer, or in words why there is none.
pub(super) type Reply = Result<String, String>;

/// Characters of JSON one list in an answer may take, and one text in it.
const MOST_IN_LIST: usize = 40_000;
const MOST_IN_TEXT: usize = 1_000;

#[derive(Serialize)]
pub(super) struct Answer<T> {
    now: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    outside_data: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    cut: Vec<String>,
    #[serde(flatten)]
    body: T,
}

impl<T: Serialize> Answer<T> {
    pub fn new(data: &Snapshot, body: T) -> Self {
        Self {
            now: iso(data.now),
            outside_data: None,
            cut: Vec::new(),
            body,
        }
    }

    /// Marks what Havn did not write itself, and who did.
    pub fn outside(mut self, what: &'static str) -> Self {
        self.outside_data = Some(what);
        self
    }

    pub fn cut(mut self, cuts: Cuts) -> Self {
        self.cut = cuts.0;
        self
    }

    pub fn reply(&self) -> Reply {
        serde_json::to_string(self).map_err(|_| "Havn could not write this answer.".to_owned())
    }
}

/// Keeps lists within bounds, and remembers what was left out of which.
#[derive(Default)]
pub(super) struct Cuts(Vec<String>);

impl Cuts {
    /// The first of `items`, at most `most` and as many as there is room
    /// for. `what` is their name in the answer.
    pub fn first<T: Serialize>(
        &mut self,
        what: &str,
        items: impl IntoIterator<Item = T>,
        most: usize,
    ) -> Vec<T> {
        let mut items = items.into_iter();
        let mut kept = Vec::new();
        let mut room = MOST_IN_LIST;
        let mut left = 0;
        for item in items.by_ref() {
            let size = serde_json::to_string(&item).map_or(0, |json| json.len());
            // One that is larger than all the room is still better than none.
            if kept.len() == most || (size > room && !kept.is_empty()) {
                left = 1;
                break;
            }
            room = room.saturating_sub(size);
            kept.push(item);
        }
        left += items.count();
        self.note(what, kept.len() as u64, (kept.len() + left) as u64);
        kept
    }

    /// The last of `items`, in their order: the newest lines of a log.
    pub fn last<T: Serialize>(
        &mut self,
        what: &str,
        items: impl DoubleEndedIterator<Item = T>,
        most: usize,
    ) -> Vec<T> {
        let mut kept = self.first(what, items.rev(), most);
        kept.reverse();
        kept
    }

    /// Says that only `shown` of `all` are in the answer, unless they are
    /// all there.
    pub fn note(&mut self, what: &str, shown: u64, all: u64) {
        if shown < all {
            self.0.push(format!("{what}: {shown} of {all} are shown"));
        }
    }
}

/// `text`, or its beginning when it is very long.
pub(super) fn short(text: &str) -> String {
    match text.char_indices().nth(MOST_IN_TEXT) {
        None => text.to_owned(),
        Some((end, _)) => format!(
            "{}… (cut: {MOST_IN_TEXT} of {} characters)",
            &text[..end],
            text.chars().count()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_ends_at_its_most_or_where_the_room_does_and_says_so() {
        let mut cuts = Cuts::default();
        assert_eq!(cuts.first("apps", 1..=3, 3), [1, 2, 3]);
        assert!(cuts.0.is_empty(), "nothing was left out");
        assert_eq!(cuts.last("lines", 1..=5, 2), [4, 5]);
        let long = "x".repeat(MOST_IN_LIST / 3);
        assert_eq!(cuts.first("rows", vec![long.as_str(); 9], 100).len(), 2);
        assert_eq!(
            cuts.0,
            ["lines: 2 of 5 are shown", "rows: 2 of 9 are shown"]
        );
        let huge = "x".repeat(MOST_IN_LIST * 2);
        assert_eq!(cuts.first("rows", [huge], 9).len(), 1);
    }

    #[test]
    fn a_long_text_keeps_its_beginning() {
        assert_eq!(short("short"), "short");
        let cut = short(&"é".repeat(MOST_IN_TEXT + 1));
        assert!(
            cut.ends_with("… (cut: 1000 of 1001 characters)"),
            "{}",
            &cut[cut.len() - 40..]
        );
    }
}
