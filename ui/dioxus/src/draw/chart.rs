//! A line chart: values up the side, times along the bottom, a limit, marks
//! for things that happened, grey bands where there is no data, and a
//! readout of the values under the pointer.
//!
//! Which point the pointer is over is the one piece of state this crate
//! keeps for itself: it is about the drawing, not about the product.

use dioxus::prelude::*;
use havn_ui_core::kit::{Chart, Tone};

use super::{Shared, tone};
use crate::plot;

/// A series' tone on a chart. A plain line is drawn in the accent colour.
const fn line_tone(of: Tone) -> &'static str {
    match of {
        Tone::Plain => "accent",
        other => tone(other),
    }
}

/// How far across, as a share of the width, for things placed with CSS.
fn across(index: usize, count: usize) -> f64 {
    plot::x(index, count) / plot::WIDTH * 100.0
}

#[component]
pub fn ChartView(chart: Shared<Chart>) -> Element {
    let mut pointed = use_signal(|| None::<usize>);
    let chart: &Chart = &chart;

    let count = chart
        .series
        .iter()
        .map(|series| series.points.len())
        .max()
        .unwrap_or(0);
    let values = chart
        .series
        .iter()
        .flat_map(|series| series.points.iter().flatten().copied());
    let top = plot::top(values, chart.limit);
    let has_data = chart.series.iter().any(|series| {
        series
            .points
            .iter()
            .flatten()
            .any(|value| value.is_finite())
    });
    // The chart may have fewer points now than when the pointer came in.
    let at = pointed().filter(|index| *index < count);

    let readout = match at {
        Some(index) => {
            let when = chart.point_times.get(index).cloned().unwrap_or_default();
            let parts: Vec<String> = chart
                .series
                .iter()
                .map(|series| match series.points.get(index).copied().flatten() {
                    Some(value) if value.is_finite() => {
                        format!("{} {} {}", series.label, plot::number(value), chart.unit)
                    }
                    _ => format!("{} no data", series.label),
                })
                .collect();
            if when.is_empty() {
                parts.join(", ")
            } else {
                format!("{when}: {}", parts.join(", "))
            }
        }
        None if has_data => "Point at the chart to read a value.".to_owned(),
        None => "No data for this time.".to_owned(),
    };
    let latest: Vec<String> = chart
        .series
        .iter()
        .filter_map(|series| {
            let last = series
                .points
                .iter()
                .rev()
                .flatten()
                .find(|value| value.is_finite())?;
            Some(format!(
                "{} {} {}",
                series.label,
                plot::number(*last),
                chart.unit
            ))
        })
        .collect();
    let summary = format!(
        "{}. Latest: {}.",
        chart.title,
        if latest.is_empty() {
            "no data".to_owned()
        } else {
            latest.join(", ")
        }
    );

    let (width, height) = (plot::WIDTH, plot::HEIGHT);
    let limit_y = chart.limit.map(|limit| plot::y(limit, top));

    rsx! {
        figure { class: "chart",
            figcaption { class: "chart-head",
                span { class: "chart-title", "{chart.title}" }
                if chart.series.len() > 1 {
                    span { class: "chart-legend",
                        for series in chart.series.iter() {
                            span { class: "chart-key", "data-tone": line_tone(series.tone), "{series.label}" }
                        }
                    }
                }
            }
            div { class: "chart-body",
                div { class: "chart-values", aria_hidden: "true",
                    span { "{plot::number(top)} {chart.unit}" }
                    span { "{plot::number(top / 2.0)}" }
                    span { "0" }
                }
                div { class: "chart-plot", onmouseleave: move |_| pointed.set(None),
                    svg {
                        view_box: "0 0 {width} {height}",
                        preserve_aspect_ratio: "none",
                        role: "img",
                        "aria-label": "{summary}",
                        line {
                            class: "chart-mid",
                            x1: "0",
                            x2: "{width}",
                            y1: "{height / 2.0}",
                            y2: "{height / 2.0}",
                        }
                        for series in chart.series.iter().take(1) {
                            for (from , wide) in plot::gaps(&series.points) {
                                rect {
                                    class: "chart-gap",
                                    x: "{from:.1}",
                                    y: "0",
                                    width: "{wide:.1}",
                                    height: "{height}",
                                }
                            }
                        }
                        if let Some(y) = limit_y {
                            line {
                                class: "chart-limit",
                                x1: "0",
                                x2: "{width}",
                                y1: "{y:.1}",
                                y2: "{y:.1}",
                            }
                        }
                        for mark in chart.marks.iter() {
                            line {
                                class: "chart-mark",
                                "data-tone": tone(mark.tone),
                                x1: "{plot::x(mark.at, count):.1}",
                                x2: "{plot::x(mark.at, count):.1}",
                                y1: "0",
                                y2: "{height}",
                            }
                        }
                        for series in chart.series.iter() {
                            for d in plot::lines(&series.points, top) {
                                path { class: "chart-line", "data-tone": line_tone(series.tone), d }
                            }
                        }
                        if let Some(index) = at {
                            line {
                                class: "chart-pointer",
                                x1: "{plot::x(index, count):.1}",
                                x2: "{plot::x(index, count):.1}",
                                y1: "0",
                                y2: "{height}",
                            }
                        }
                    }
                    if chart.limit.is_some() {
                        span {
                            class: "chart-limit-label",
                            top: "{limit_y.unwrap_or(0.0) / height * 100.0:.1}%",
                            "limit"
                        }
                    }
                    for mark in chart.marks.iter() {
                        span {
                            class: "chart-mark-label",
                            "data-tone": tone(mark.tone),
                            // Near the right edge the label goes to the
                            // left of its line, so it is not cut off.
                            "data-side": if across(mark.at, count) > 70.0 { "before" } else { "after" },
                            left: "{across(mark.at, count):.1}%",
                            "{mark.label}"
                        }
                    }
                    for series in chart.series.iter().take(1) {
                        for (from , wide) in plot::gaps(&series.points) {
                            span {
                                class: "chart-gap-label",
                                left: "{from / width * 100.0:.1}%",
                                width: "{wide / width * 100.0:.1}%",
                                "no data"
                            }
                        }
                    }
                    // One invisible column per point: coming into one says
                    // which point the pointer is over, with no measuring.
                    div { class: "chart-columns", aria_hidden: "true",
                        for index in 0..count {
                            span { class: "chart-column", onmouseenter: move |_| pointed.set(Some(index)) }
                        }
                    }
                }
            }
            if !chart.times.is_empty() {
                div { class: "chart-times", aria_hidden: "true",
                    for time in chart.times.iter() {
                        span { "{time}" }
                    }
                }
            }
            p { class: "chart-readout", "{readout}" }
        }
    }
}
