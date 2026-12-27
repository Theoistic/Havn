//! Sparkline geometry. The rendering layer puts the result into an SVG
//! `<path d="…">`; no JavaScript chart library is involved.

use std::fmt::Write;

/// SVG path data for `values` drawn left to right in a `width` × `height`
/// box, with zero at the bottom.
///
/// The top of the box is the largest value, or `ceiling` if that is higher
/// (pass a limit to show how close the line gets to it). Returns `None`
/// for fewer than two values, since one point makes no line.
pub fn path(values: &[f64], width: f64, height: f64, ceiling: Option<f64>) -> Option<String> {
    if values.len() < 2 {
        return None;
    }
    let peak = values.iter().copied().fold(0.0, f64::max);
    let top = ceiling.map_or(peak, |c| c.max(peak));
    // A flat line at zero still needs a scale.
    let top = if top > 0.0 { top } else { 1.0 };
    let step = width / (values.len() - 1) as f64;

    let mut d = String::with_capacity(values.len() * 12);
    for (index, value) in values.iter().enumerate() {
        let x = index as f64 * step;
        let y = height - (value.max(0.0) / top) * height;
        let command = if index == 0 { 'M' } else { 'L' };
        // Writing to a String cannot fail.
        let _ = write!(d, "{command}{x:.1} {y:.1}");
    }
    Some(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_the_box_with_zero_at_the_bottom() {
        let d = path(&[0.0, 5.0, 10.0], 100.0, 20.0, None).unwrap();
        assert_eq!(d, "M0.0 20.0L50.0 10.0L100.0 0.0");
    }

    #[test]
    fn a_ceiling_leaves_headroom_above_the_line() {
        let d = path(&[0.5, 0.5], 10.0, 20.0, Some(1.0)).unwrap();
        assert_eq!(d, "M0.0 10.0L10.0 10.0");
    }

    #[test]
    fn needs_two_points_and_survives_all_zeroes() {
        assert_eq!(path(&[1.0], 10.0, 10.0, None), None);
        assert_eq!(
            path(&[0.0, 0.0], 10.0, 10.0, None).unwrap(),
            "M0.0 10.0L10.0 10.0"
        );
    }
}
