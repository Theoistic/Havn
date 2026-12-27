//! Plain-text tables for CLI output.

/// Renders rows under a header, with columns padded to their widest cell.
pub fn render<const N: usize>(header: [&str; N], rows: &[[String; N]]) -> String {
    let mut widths = header.map(str::len);
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }

    let line = |cells: [&str; N]| {
        let padded: Vec<String> = cells
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect();
        padded.join("  ").trim_end().to_owned()
    };

    let mut out = line(header);
    for row in rows {
        out.push('\n');
        out.push_str(&line(row.each_ref().map(String::as_str)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pads_columns_to_the_widest_cell() {
        let rows = [
            ["shop".to_owned(), "1".to_owned()],
            ["booking-api".to_owned(), "12".to_owned()],
        ];
        assert_eq!(
            render(["APP", "REPLICAS"], &rows),
            "APP          REPLICAS\nshop         1\nbooking-api  12"
        );
    }
}
