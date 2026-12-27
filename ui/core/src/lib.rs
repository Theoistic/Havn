//! The web UI without a UI framework.
//!
//! The whole UI is three pure functions over one value, [`Ui`]:
//!
//! - [`Ui::dispatch`] takes what a person did and returns commands to send;
//! - [`Ui::apply`] takes what the backend said;
//! - [`Ui::frame`] describes the window: a [`kit::Frame`] of plain data.
//!
//! A rendering crate (today `ui/dioxus`) draws frames and forwards clicks.
//! It decides nothing, so moving to another UI framework means rewriting
//! the drawing of some twenty kinds of block, not the screens. It also
//! means every screen and every flow runs under plain `cargo test`, where
//! `ui/demo` supplies a simulated cluster to run them against.
//!
//! Where things are:
//!
//! - [`kit`]: the vocabulary pages are written in;
//! - [`data`]: what the UI knows, the commands it can send, and the
//!   [`data::Backend`] a real server connection has to implement. It lives
//!   in `havn-ui-contract`, shared with the server, and is re-exported here
//!   with [`clock`] and [`format`], so screens name it as before;
//! - [`route`]: every place and its address;
//! - [`screens`]: one module per screen;
//! - [`shell`]: the menu, banners, search and messages around every page.
//!
//! Rules for this crate (checked by `tools/arch-check`):
//! - no dependency on Dioxus or any other UI framework;
//! - no I/O, no clock, no randomness: the backend brings time and data;
//! - builds for `wasm32-unknown-unknown` and natively.

pub mod action;
pub mod kit;
mod pressure;
pub mod route;
pub mod screens;
pub mod shell;
pub mod spark;
mod ui;

pub use havn_ui_contract::{clock, data, format};

pub use action::Action;
pub use pressure::Pressure;
pub use route::Route;
pub use ui::{Cx, Link, Outgoing, Pending, Said, Ui, View};
