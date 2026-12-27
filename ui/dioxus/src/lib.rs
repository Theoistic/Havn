//! The Havn web UI, drawn with Dioxus.
//!
//! This crate is the only one that depends on Dioxus, and it is thin on
//! purpose: it draws and forwards, and decides nothing.
//!
//! - What is on screen is decided in `havn-ui-core`: `Ui::frame()` returns
//!   a `kit::Frame`, plain data, and [`FrameView`] draws it. There is one
//!   small drawing function per kind of thing in `kit`, in [`draw`].
//! - What a click means is decided there too: every control carries its
//!   `Action`, and this crate hands it to `Ui::dispatch`.
//! - How it looks is in `ui/web/havn.css`: this crate only sets class
//!   names and data attributes.
//!
//! What is left here is the loop between the UI and what stands behind it
//! ([`Runtime`]), the address bar ([`browser`]), chart geometry ([`plot`])
//! and the demo panel.
//!
//! What stands behind the UI is chosen once, when the page loads (see
//! [`browser::server`]): the Havn server that served the page, over HTTP
//! (`havn-ui-http`), or the simulated cluster of `havn-ui-demo` when the
//! page came from `cargo xtask ui` or its address has `?demo`. The demo panel is
//! there only on the simulated cluster.
//!
//! Keep it that way. If a function here grows an `if` about the product's
//! data rather than about drawing, that logic belongs in `havn-ui-core`,
//! with a test. Replacing Dioxus then means rewriting only this crate.

// `rsx!` writes a `format!` for each "{text}" in it, which newer lints take
// for ours.
#![allow(clippy::useless_format)]

pub mod browser;
mod demo;
pub mod draw;
pub mod plot;
mod runtime;

use dioxus::prelude::*;
use havn_types::Timestamp;
use havn_ui_core::data::Snapshot;
use havn_ui_core::{Action, Route, shell};
use havn_ui_demo::World;

pub use demo::DemoPanel;
pub use draw::{FrameView, Shared};
pub use runtime::{Behind, Runtime, Speed};

const STYLES: &str = include_str!("../../web/havn.css");

/// How often time is let pass, in real milliseconds.
const BEAT_MS: u32 = 250;

/// Tells the app about keys and about Back and Forward. It never ends, so
/// the channel it sends on stays open.
const LISTEN: &str = r#"
window.addEventListener("keydown", (event) => {
    const k = event.key ? event.key.toLowerCase() : "";
    if ((event.ctrlKey || event.metaKey) && !event.shiftKey && !event.altKey && k === "k") {
        event.preventDefault();
        dioxus.send("search");
    } else if (k === "escape") {
        dioxus.send("escape");
    }
});
window.addEventListener("popstate", () => dioxus.send("go:" + window.location.pathname));
await new Promise(() => {});
"#;

/// The app as it runs in a browser tab.
#[component]
pub fn App() -> Element {
    let mut runtime = use_signal(|| {
        let route = Route::parse(&browser::path());
        let mut runtime = match browser::server() {
            Some(server) => {
                let now = Timestamp::from_millis(browser::now_ms() as i64);
                Runtime::server(server, Snapshot::empty(now), route)
            }
            None => Runtime::demo(World::seeded(), route),
        };
        runtime.ui.browser_offset = browser::offset_minutes();
        runtime
    });
    let on_action = use_callback(move |action: Action| runtime.write().act(action));

    // Time passes, by the real clock, so a tab that was in the background
    // (where timers slow down) does not fall behind.
    use_future(move || async move {
        let mut last = browser::now_ms();
        loop {
            browser::sleep(BEAT_MS).await;
            let now = browser::now_ms();
            let elapsed = (now - last).max(0.0) as u64;
            last = now;
            // Taking the runtime for writing draws the whole window again.
            if runtime.peek().has_news() {
                runtime.write().pass(elapsed);
            }
        }
    });

    // Ctrl+K, Escape, Back and Forward.
    use_future(move || async move {
        let mut heard = document::eval(LISTEN);
        while let Ok(message) = heard.recv::<String>().await {
            let mut runtime = runtime.write();
            match message.as_str() {
                "search" => runtime.act(shell::Msg::OpenSearch.into()),
                "escape" => runtime.escape(),
                other => {
                    if let Some(path) = other.strip_prefix("go:") {
                        runtime.act(Action::Go(Route::parse(path)));
                    }
                }
            }
        }
    });

    // The address bar follows the place the UI is at.
    use_effect(move || browser::show(&runtime.read().ui.route.path()));

    let frame = runtime.read().ui.frame();
    let title = format!("{} · Havn", frame.page.title);
    rsx! {
        document::Title { "{title}" }
        style { {STYLES} }
        FrameView { frame: Shared::new(frame), on_action }
        DemoPanel { runtime }
    }
}
