//! The contract between the web UI and whatever stands behind it.
//!
//! A [`data::Snapshot`] comes in, [`data::Command`]s go out, and
//! [`data::Event`]s come back, among them each command's [`data::Outcome`].
//! The UI (`havn-ui-core`) reads and sends nothing else, so anything that
//! speaks these types can stand behind it: the simulated cluster of
//! `havn-ui-demo` in the browser and in tests, or the server's engine
//! (`havn-engine`) over HTTP.
//!
//! Every type is plain data and serialisable with serde, so the same values
//! cross the wire as JSON. [`clock`] and [`format`] are here because the
//! data uses them to describe itself in words (a refusal names sizes and
//! times the way the screens do).
//!
//! Rules for this crate (checked by `tools/arch-check`):
//! - data only: no I/O, no async runtime, no UI framework;
//! - builds for `wasm32-unknown-unknown` and natively.

pub mod clock;
pub mod data;
pub mod format;
