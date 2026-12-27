//! Havn's dependency rules, as a test.
//!
//! The design depends on a few boundaries holding: `havn-engine` never
//! reaches a container engine, the UI logic never reaches a UI framework,
//! and so on. Conventions like these erode one convenient import at a time, so
//! `tests/layering.rs` reads the real dependency graph from `cargo
//! metadata` and fails when a boundary is crossed.
//!
//! To change a rule, change the tables at the top of that test, and the
//! matching section of docs/architecture.md.
