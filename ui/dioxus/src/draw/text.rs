//! Words and links.

use dioxus::html::input_data::MouseButton;
use dioxus::html::point_interaction::{ModifiersInteraction, PointerInteraction};
use dioxus::prelude::*;
use havn_ui_core::kit::{Span, Text, Tone};
use havn_ui_core::{Action, Route};

use super::{Send, tone};

/// A click on a link. A plain click is ours: the UI opens the place itself,
/// without loading the page again. Anything else (a new tab, a new window,
/// a download) is the browser's, and the real address in `href` serves it.
pub(crate) fn follow(event: &MouseEvent, route: &Route, on: Send) {
    let held = event.modifiers();
    let plain =
        !held.intersects(Modifiers::CONTROL | Modifiers::META | Modifiers::SHIFT | Modifiers::ALT);
    if plain && event.trigger_button() == Some(MouseButton::Primary) {
        event.prevent_default();
        on.call(Action::Go(route.clone()));
    }
}

/// A link to a place in the UI, with whatever is inside it.
pub(crate) fn link(to: &Route, class: &str, on: Send, inside: Element) -> Element {
    let path = to.path();
    let route = to.clone();
    rsx! {
        a {
            class: "{class}",
            href: "{path}",
            onclick: move |event| follow(&event, &route, on),
            {inside}
        }
    }
}

fn classes(span: &Span) -> &'static str {
    match (span.strong, span.mono) {
        (true, true) => "t strong mono",
        (true, false) => "t strong",
        (false, true) => "t mono",
        (false, false) => "t",
    }
}

fn span(span: &Span, on: Option<Send>) -> Element {
    let class = classes(span);
    let styled = span.strong || span.mono || span.tone != Tone::Plain;
    let words = rsx! {
        if styled {
            span { class: "{class}", "data-tone": tone(span.tone), "{span.text}" }
        } else {
            "{span.text}"
        }
    };
    match (&span.to, on) {
        (Some(route), Some(on)) => link(route, "link", on, words),
        _ => words,
    }
}

/// A line of text, with its links.
pub(crate) fn text(text: &Text, on: Send) -> Element {
    rsx! {
        for piece in text.0.iter() {
            {span(piece, Some(on))}
        }
    }
}

/// A line of text for inside something that is itself a link or a button,
/// where a link within would be a link in a link.
pub(crate) fn plain(text: &Text) -> Element {
    rsx! {
        for piece in text.0.iter() {
            {span(piece, None)}
        }
    }
}
