//! Chart geometry: where a value goes in the drawing. Plain numbers in,
//! plain numbers and SVG path data out, so it is tested without drawing.

use std::fmt::Write;

/// The drawing's own units. The SVG is stretched to its box, so only the
/// proportions matter.
pub const WIDTH: f64 = 600.0;
pub const HEIGHT: f64 = 140.0;

/// The value at the top of the chart: a round number at or above every
/// value and the limit, so the line never touches the edge by accident.
pub fn top(values: impl IntoIterator<Item = f64>, limit: Option<f64>) -> f64 {
    let highest = values
        .into_iter()
        .chain(limit)
        .filter(|value| value.is_finite())
        .fold(0.0, f64::max);
    // A chart of zeroes, or of nothing, still needs a scale.
    if highest <= 0.0 {
        1.0
    } else {
        round_up(highest)
    }
}

/// The next of 1, 2, 2.5, 5 or 10 times a power of ten at or above `value`.
fn round_up(value: f64) -> f64 {
    let power = 10f64.powf(value.log10().floor());
    let leading = value / power;
    let step = [1.0, 2.0, 2.5, 5.0, 10.0]
        .into_iter()
        .find(|step| leading <= step + 1e-9)
        .unwrap_or(10.0);
    step * power
}

/// How far across point `index` of `count` is.
pub fn x(index: usize, count: usize) -> f64 {
    if count < 2 {
        return 0.0;
    }
    WIDTH * index.min(count - 1) as f64 / (count - 1) as f64
}

/// How far down `value` is, with zero at the bottom. Values outside the
/// scale are drawn at its edge.
pub fn y(value: f64, top: f64) -> f64 {
    let share = if top > 0.0 {
        (value / top).clamp(0.0, 1.0)
    } else {
        0.0
    };
    HEIGHT - share * HEIGHT
}

/// One piece of path data for every unbroken run of values. A moment with
/// no data ends the piece, so a gap is never bridged by a line.
pub fn lines(points: &[Option<f64>], top: f64) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut current = String::new();
    for (index, point) in points.iter().enumerate() {
        match point.filter(|value| value.is_finite()) {
            Some(value) => {
                let command = if current.is_empty() { 'M' } else { 'L' };
                // Writing to a String cannot fail.
                let _ = write!(
                    current,
                    "{command}{:.1} {:.1}",
                    x(index, points.len()),
                    y(value, top)
                );
            }
            None => {
                if !current.is_empty() {
                    pieces.push(std::mem::take(&mut current));
                }
            }
        }
    }
    if !current.is_empty() {
        pieces.push(current);
    }
    // A value with a gap on both sides is one point, drawn as a dot: a
    // zero-length line with round ends.
    for piece in &mut pieces {
        if !piece.contains('L') {
            let point = piece.trim_start_matches('M').to_owned();
            let _ = write!(piece, "L{point}");
        }
    }
    pieces
}

/// Where there is no data: `(start, width)` of each stretch, reaching from
/// the last value before it to the first after it.
pub fn gaps(points: &[Option<f64>]) -> Vec<(f64, f64)> {
    let count = points.len();
    let known = |index: usize| points[index].is_some_and(f64::is_finite);
    let mut bands = Vec::new();
    let mut index = 0;
    while index < count {
        if known(index) {
            index += 1;
            continue;
        }
        let first = index;
        while index < count && !known(index) {
            index += 1;
        }
        let from = x(first.saturating_sub(1), count);
        let to = if index >= count {
            WIDTH
        } else {
            x(index, count)
        };
        if to > from {
            bands.push((from, to - from));
        }
    }
    bands
}

/// A value as a short label: `0`, `0.25`, `1.5`, `512`.
pub fn number(value: f64) -> String {
    if !value.is_finite() {
        return "–".to_owned();
    }
    let digits = match value.abs() {
        v if v >= 100.0 => 0,
        v if v >= 10.0 => 1,
        _ => 2,
    };
    let written = format!("{value:.digits$}");
    if written.contains('.') {
        written
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    } else {
        written
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_top_is_a_round_number_above_everything() {
        assert_eq!(top([0.21, 0.34], None), 0.5);
        assert_eq!(top([0.21, 0.34], Some(0.5)), 0.5);
        assert_eq!(top([0.21], Some(0.6)), 1.0);
        assert_eq!(top([180.0, 410.0], Some(512.0)), 1_000.0);
        assert_eq!(top([2.4], None), 2.5);
        assert_eq!(top([100.0], None), 100.0);
    }

    #[test]
    fn nothing_and_nonsense_still_get_a_scale() {
        assert_eq!(top([], None), 1.0);
        assert_eq!(top([0.0, 0.0], None), 1.0);
        assert_eq!(top([f64::NAN, f64::INFINITY, 3.0], None), 5.0);
    }

    #[test]
    fn points_spread_from_edge_to_edge_with_zero_at_the_bottom() {
        assert_eq!(x(0, 3), 0.0);
        assert_eq!(x(1, 3), 300.0);
        assert_eq!(x(2, 3), 600.0);
        assert_eq!(x(0, 1), 0.0);
        assert_eq!(x(9, 3), 600.0, "an index past the end stays inside");
        assert_eq!(y(0.0, 2.0), HEIGHT);
        assert_eq!(y(2.0, 2.0), 0.0);
        assert_eq!(
            y(5.0, 2.0),
            0.0,
            "a value above the scale is drawn at the top"
        );
        assert_eq!(y(-1.0, 2.0), HEIGHT);
    }

    #[test]
    fn a_gap_breaks_the_line_and_is_never_drawn_as_zero() {
        let points = [Some(1.0), Some(2.0), None, None, Some(2.0)];
        let pieces = lines(&points, 2.0);
        assert_eq!(pieces, vec!["M0.0 70.0L150.0 0.0", "M600.0 0.0L600.0 0.0"]);
        assert_eq!(gaps(&points), vec![(150.0, 450.0)]);
    }

    #[test]
    fn gaps_at_the_edges_reach_the_edges() {
        let points = [None, Some(1.0), Some(1.0), None];
        assert_eq!(gaps(&points), vec![(0.0, 200.0), (400.0, 200.0)]);
        assert_eq!(lines(&points, 1.0).len(), 1);
    }

    #[test]
    fn no_values_at_all_draw_no_line_and_one_gap() {
        assert!(lines(&[None, None], 1.0).is_empty());
        assert_eq!(gaps(&[None, None]), vec![(0.0, 600.0)]);
        assert!(lines(&[], 1.0).is_empty());
        assert!(gaps(&[]).is_empty());
    }

    #[test]
    fn a_value_that_is_not_a_number_counts_as_no_data() {
        let points = [Some(1.0), Some(f64::NAN), Some(1.0)];
        assert_eq!(lines(&points, 1.0).len(), 2);
        assert_eq!(gaps(&points), vec![(0.0, 600.0)]);
    }

    #[test]
    fn numbers_are_written_short() {
        assert_eq!(number(0.0), "0");
        assert_eq!(number(0.25), "0.25");
        assert_eq!(number(1.5), "1.5");
        assert_eq!(number(12.34), "12.3");
        assert_eq!(number(512.0), "512");
        assert_eq!(number(1_000.0), "1000");
        assert_eq!(number(f64::NAN), "–");
    }
}
