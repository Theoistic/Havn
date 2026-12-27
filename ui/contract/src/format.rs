//! How numbers and times are written, the same on every screen.

use havn_types::ByteSize;

/// Shown where a value is not known yet.
pub const MISSING: &str = "–";

/// A size in the largest binary unit that keeps it at or above 1.
pub fn bytes(size: ByteSize) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = size.bytes() as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    // Whole numbers below 10 GiB read better without ".0".
    if unit == 0 || value >= 100.0 || value.fract() < 0.05 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// `text` as a sentence: a full stop is added unless it already ends in
/// one, as "deployed by Marin J." does.
pub fn sentence(text: impl Into<String>) -> String {
    let mut text = text.into();
    if !text.trim_end().ends_with(['.', '!', '?']) {
        text.push('.');
    }
    text
}

/// `text` with a capital first letter, to start a sentence with.
pub fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// `text` with a small first letter, to go on with inside a sentence.
pub fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

pub fn cores(cores: f64) -> String {
    format!("{cores:.2}")
}

pub fn percent(ratio: f64) -> String {
    format!("{:.0}%", ratio * 100.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_use_the_largest_fitting_unit() {
        assert_eq!(bytes(ByteSize(900)), "900 B");
        assert_eq!(bytes(ByteSize(1536)), "1.5 KiB");
        assert_eq!(bytes(ByteSize::mib(512)), "512 MiB");
        assert_eq!(bytes(ByteSize::mib(1536)), "1.5 GiB");
        assert_eq!(bytes(ByteSize::gib(16)), "16 GiB");
    }

    #[test]
    fn a_sentence_ends_in_one_full_stop() {
        assert_eq!(sentence("deployed by Marin J."), "deployed by Marin J.");
        assert_eq!(sentence("deployed by Anna"), "deployed by Anna.");
        assert_eq!(sentence("Really?"), "Really?");
    }

    #[test]
    fn only_the_first_letter_changes_case() {
        assert_eq!(capitalised("áður á NODE-1"), "Áður á NODE-1");
        assert_eq!(lower_first("Every Friday"), "every Friday");
        assert_eq!((capitalised(""), lower_first("")), Default::default());
    }

    #[test]
    fn ratios_and_cores() {
        assert_eq!(percent(0.756), "76%");
        assert_eq!(cores(0.4249), "0.42");
    }
}
