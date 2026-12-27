//! Drawing a frame.
//!
//! One function for each kind of thing in `havn_ui_core::kit`. Each takes
//! the thing and where actions go, and returns markup: class names and
//! data attributes for `ui/web/havn.css` to style. No function here looks
//! at the product's data or decides what a click means; a control forwards
//! the action it carries.

mod blocks;
mod chart;
mod controls;
mod table;
mod text;

use std::ops::Deref;
use std::rc::Rc;

use dioxus::prelude::*;
use havn_ui_core::kit::{Dialog, Frame, MenuItem, Page, Palette, SearchHit, Tab, Tone};
use havn_ui_core::route::Section;
use havn_ui_core::{Action, Route};

pub use chart::ChartView;

/// Where actions go.
pub type Send = EventHandler<Action>;

/// A value handed to a component by reference. Two are equal only when
/// they are the same value, which is all a component needs to know to
/// decide whether to draw again.
pub struct Shared<T>(Rc<T>);

impl<T> Shared<T> {
    pub fn new(value: T) -> Self {
        Self(Rc::new(value))
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(Rc::clone(&self.0))
    }
}

impl<T> PartialEq for Shared<T> {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl<T> Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

/// The name the stylesheet knows a tone by, as in `[data-tone="warn"]`.
pub(crate) const fn tone(tone: Tone) -> &'static str {
    match tone {
        Tone::Plain => "plain",
        Tone::Good => "good",
        Tone::Warn => "warn",
        Tone::Bad => "bad",
        Tone::Info => "info",
        Tone::Quiet => "quiet",
    }
}

/// The whole window.
#[component]
pub fn FrameView(frame: Shared<Frame>, on_action: EventHandler<Action>) -> Element {
    let on = on_action;
    let frame: &Frame = &frame;
    // While a question or search is open, nothing behind it can be used.
    let covered = frame.page.dialog.is_some() || frame.palette.is_some();

    rsx! {
        div { class: "app", "data-chrome": if frame.chrome { "true" } else { "false" },
            if frame.chrome {
                {topbar(frame, covered, on)}
            } else {
                div { class: "welcome-mark", {brand_mark()} }
            }
            if !frame.banners.is_empty() {
                div { class: "banners", "inert": if covered { "true" },
                    for banner in frame.banners.iter() {
                        {controls::notice(banner, on)}
                    }
                }
            }
            {page(&frame.page, covered, on)}
            if let Some(dialog) = &frame.page.dialog {
                {question(dialog, on)}
            }
            if let Some(palette) = &frame.palette {
                {search(palette, on)}
            }
            if !frame.toasts.is_empty() {
                div { class: "toasts", aria_live: "polite",
                    for toast in frame.toasts.iter() {
                        div {
                            key: "{toast.id}",
                            class: "toast",
                            role: "status",
                            "data-tone": tone(toast.tone),
                            span { class: "toast-text", "{toast.text}" }
                            {controls::button(&toast.dismiss, on)}
                        }
                    }
                }
            }
        }
    }
}

fn brand_mark() -> Element {
    rsx! {
        svg { class: "brand-mark", view_box: "0 0 32 32", "aria-hidden": "true",
            path { fill: "currentColor", d: "M3 6 10 3v12l12-5V6l7-3v23l-7 3V17l-12 5v4l-7 3Z" }
            path { fill: "currentColor", opacity: ".55", d: "m3 18 26-11v4L3 22Z" }
        }
    }
}

fn icon(path: &str) -> Element {
    rsx! {
        svg { class: "icon", view_box: "0 0 24 24", "aria-hidden": "true",
            fill: "none", stroke: "currentColor", stroke_width: "1.75",
            stroke_linecap: "round", stroke_linejoin: "round",
            path { d: "{path}" }
        }
    }
}

fn section_icon(section: Section) -> Element {
    icon(match section {
        Section::Fleet => {
            "M4 3h16a1 1 0 0 1 1 1v5a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1ZM4 14h16a1 1 0 0 1 1 1v5a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1v-5a1 1 0 0 1 1-1ZM7 6.5h1M7 17.5h1"
        }
        Section::Apps => "M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h7v7h-7z",
        Section::Attention => "M5 10a7 7 0 0 1 14 0c0 5 2 5 2 7H3c0-2 2-2 2-7ZM10 20q2 2 4 0",
        Section::Databases => {
            "M4 6a8 3.5 0 1 0 16 0a8 3.5 0 1 0-16 0v12a8 3.5 0 0 0 16 0V6M4 12a8 3.5 0 0 0 16 0"
        }
        Section::Analytics => "M4 20V10m5 10V4m6 16v-7m5 7V7",
        Section::Admin => "M12 2 3 6v5c0 5 4 9 9 11 5-2 9-6 9-11V6ZM8 12l3 3 5-6",
    })
}

fn topbar(frame: &Frame, covered: bool, on: Send) -> Element {
    let search = frame.search.action.clone();
    rsx! {
        header { class: "topbar", "inert": if covered { "true" },
            {
                text::link(
                    &Route::Fleet,
                    "brand",
                    on,
                    rsx! {
                        {brand_mark()}
                        span { "Havn" }
                    },
                )
            }
            nav { class: "menu", aria_label: "Main",
                for item in frame.menu.iter() {
                    {menu_item(item, on)}
                }
            }
            div { class: "topbar-end",
                button {
                    class: "search-open",
                    r#type: "button",
                    aria_label: "{frame.search.label}",
                    aria_keyshortcuts: "Control+k Meta+k",
                    onclick: move |_| on.call(search.clone()),
                    {icon("M18 10.5a7.5 7.5 0 1 1-15 0 7.5 7.5 0 1 1 15 0ZM16 16l5 5")}
                    span { "{frame.search.label}" }
                    kbd { "Ctrl K" }
                }
                div { class: "context",
                    span { class: "cluster", "{frame.cluster}" }
                    {text::link(&frame.account, "zone", on, rsx! { "{frame.zone}" })}
                }
                {
                    text::link(
                        &frame.account,
                        "avatar",
                        on,
                        rsx! {
                            span { class: "sr", "Your account: " }
                            span { class: "avatar-initials", "{frame.initials}" }
                        },
                    )
                }
            }
        }
    }
}

fn menu_item(item: &MenuItem, on: Send) -> Element {
    let path = item.to.path();
    let route = item.to.clone();
    rsx! {
        a {
            class: "menu-item",
            href: "{path}",
            aria_current: if item.on { "page" },
            onclick: move |event| text::follow(&event, &route, on),
            if let Some(section) = item.to.section() {
                {section_icon(section)}
            }
            span { "{item.label}" }
            if let Some(badge) = &item.badge {
                span { class: "badge", "data-tone": tone(badge.tone), "{badge.label}" }
            }
        }
    }
}

fn page(page: &Page, covered: bool, on: Send) -> Element {
    rsx! {
        main { class: "page", "inert": if covered { "true" },
            if !page.crumbs.is_empty() {
                nav { class: "crumbs", aria_label: "You are in",
                    for (at , (label , to)) in page.crumbs.iter().enumerate() {
                        if at > 0 {
                            span { class: "crumb-sep", aria_hidden: "true", "/" }
                        }
                        {text::link(to, "crumb", on, rsx! { "{label}" })}
                    }
                }
            }
            div { class: "page-head",
                div { class: "page-intro",
                    div { class: "page-title",
                        h1 { "{page.title}" }
                        if let Some(chip) = &page.status {
                            {controls::chip(chip)}
                        }
                    }
                    if let Some(summary) = &page.summary {
                        p { class: "summary", {text::text(summary, on)} }
                    }
                }
                if !page.actions.is_empty() {
                    div { class: "page-actions",
                        for action in page.actions.iter() {
                            {controls::button(action, on)}
                        }
                    }
                }
            }
            if !page.tabs.is_empty() {
                nav { class: "tabs", aria_label: "Pages of this section",
                    for tab in page.tabs.iter() {
                        {tab_link(tab, on)}
                    }
                }
            }
            for notice in page.notices.iter() {
                {controls::notice(notice, on)}
            }
            div { class: "blocks", {blocks::blocks(&page.body, on)} }
        }
    }
}

fn tab_link(tab: &Tab, on: Send) -> Element {
    let path = tab.to.path();
    let route = tab.to.clone();
    rsx! {
        a {
            class: "tab",
            href: "{path}",
            aria_current: if tab.on { "page" },
            onclick: move |event| text::follow(&event, &route, on),
            "{tab.label}"
        }
    }
}

/// A question that must be answered first, drawn over the page. Focus
/// moves into it; Escape presses its cancel button (see `Runtime::escape`).
fn question(dialog: &Dialog, on: Send) -> Element {
    rsx! {
        div { class: "scrim",
            div {
                class: "dialog",
                role: "dialog",
                aria_modal: "true",
                aria_label: "{dialog.title}",
                tabindex: "-1",
                onmounted: move |element: MountedEvent| async move {
                    // Without focus the dialog still works, only less well.
                    let _ = element.set_focus(true).await;
                },
                h2 { class: "dialog-title", "{dialog.title}" }
                div { class: "blocks", {blocks::blocks(&dialog.body, on)} }
                div { class: "dialog-actions",
                    {controls::button(&dialog.cancel, on)}
                    {controls::button(&dialog.confirm, on)}
                }
            }
        }
    }
}

fn search(palette: &Palette, on: Send) -> Element {
    // A heading wherever the group changes.
    let mut last = None;
    let hits: Vec<(Option<&str>, &SearchHit)> = palette
        .hits
        .iter()
        .map(|hit| {
            let heading = (last != Some(hit.group.as_str())).then_some(hit.group.as_str());
            last = Some(hit.group.as_str());
            (heading, hit)
        })
        .collect();

    rsx! {
        div { class: "scrim",
            div { class: "palette", role: "dialog", aria_modal: "true", aria_label: "Search",
                div { class: "palette-head",
                    {controls::field(&palette.field, on, true)}
                    {controls::button(&palette.close, on)}
                }
                div { class: "palette-hits",
                    for (heading , hit) in hits {
                        if let Some(heading) = heading {
                            div { class: "palette-group", "{heading}" }
                        }
                        {search_hit(hit, on)}
                    }
                    if let Some(empty) = &palette.empty {
                        {controls::empty(empty, on)}
                    }
                }
            }
        }
    }
}

fn search_hit(hit: &SearchHit, on: Send) -> Element {
    let inside = rsx! {
        span { class: "hit-label", {text::plain(&hit.label)} }
        span { class: "hit-note", "{hit.note}" }
    };
    match &hit.button.action {
        Action::Go(route) => text::link(route, "hit", on, inside),
        action => {
            let action = action.clone();
            rsx! {
                button {
                    class: "hit",
                    r#type: "button",
                    disabled: !hit.button.is_enabled(),
                    onclick: move |_| on.call(action.clone()),
                    {inside}
                }
            }
        }
    }
}
