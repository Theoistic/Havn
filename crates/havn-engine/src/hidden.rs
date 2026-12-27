//! Keeps the values of an app's secrets out of what Havn shows of builds,
//! release commands and one-off commands: the log of a deploy, why it failed,
//! and what a command printed.
//!
//! A value is found as it is written, also inside other text, and a value
//! over several lines line by line. One that was encoded, or cut in two, is
//! not. The app's own logs are not searched: they are as the app wrote them.

use crate::world::World;
use crate::{config, databases, storage};

/// What stands where a value was.
const HIDDEN: &str = "[hidden]";
/// A shorter value is left alone: it is part of too many words.
const SHORTEST: usize = 6;

/// The secrets of one release of an app, gathered once for all the lines that
/// come in together.
#[derive(Default)]
pub(crate) struct Hidden(Vec<String>);

impl Hidden {
    /// What is secret of all that containers of `app` get at `release`, live
    /// now, or in the changes on their way to going live.
    pub fn of(world: &World, app: &str, release: u32) -> Self {
        let mut values = config::secret_values(world, app, release);
        values.extend(databases::secret_values(world, app));
        values.extend(storage::secret_values(world, app));
        Self::new(&values)
    }

    fn new(values: &[String]) -> Self {
        let lines = values.iter().flat_map(|value| value.lines());
        let mut parts: Vec<String> = lines
            .map(str::trim)
            .filter(|part| part.chars().count() >= SHORTEST)
            .map(str::to_owned)
            .collect();
        // The longest first: a password is part of the address it is in.
        parts.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        parts.dedup();
        Self(parts)
    }

    /// `text` without them.
    pub fn out_of(&self, text: &str) -> String {
        self.0.iter().fold(text.to_owned(), |text, value| {
            if text.contains(value) {
                text.replace(value, HIDDEN)
            } else {
                text
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn without(values: &[&str], text: &str) -> String {
        let values: Vec<String> = values.iter().map(|&value| value.to_owned()).collect();
        Hidden::new(&values).out_of(text)
    }

    #[test]
    fn a_value_goes_wherever_it_stands_and_as_a_whole() {
        assert_eq!(
            without(&["sk_live_1"], "STRIPE_KEY=sk_live_1, again: xsk_live_1x"),
            "STRIPE_KEY=[hidden], again: x[hidden]x"
        );
        let address = "postgres://shop:pw123456@db:5432/shop";
        assert_eq!(
            without(&["pw123456", address], &format!("at {address} or pw123456")),
            "at [hidden] or [hidden]"
        );
    }

    #[test]
    fn a_value_over_several_lines_goes_line_by_line() {
        let key = "-----BEGIN KEY-----\r\nMIIEvQ1\r\nab\r\n-----END KEY-----\r\n";
        assert_eq!(without(&[key], "MIIEvQ1"), "[hidden]");
        assert_eq!(without(&[key], "-----END KEY-----"), "[hidden]");
        assert_eq!(without(&[key], "ab"), "ab", "too short to look for");
    }

    #[test]
    fn a_short_value_is_left_alone() {
        assert_eq!(without(&["true", "12345", ""], "true 12345"), "true 12345");
        assert_eq!(without(&["123456"], "123456"), "[hidden]");
    }
}
