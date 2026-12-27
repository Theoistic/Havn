//! Starts the web UI in the browser. Everything else is in the library.

fn main() {
    dioxus::launch(havn_ui_dioxus::App);
}
