//! The scaling advisor's rules.
//!
//! This crate is pure: figures in, recommendations out. It reads no store,
//! no clock and no engine. `havn-engine` builds a [`ProcessProfile`] from the
//! figures it keeps, calls [`evaluate`], and words the advice. That keeps every rule a small function
//! that a unit test can pin down, and it keeps the promise that every
//! suggestion can be explained: a rule can only cite what is in the profile.
//!
//! Rules that are not written yet: scheduled scaling,
//! rebalance and capacity warnings. Each needs what one server and a few
//! hours of figures cannot give (weeks of history, a second server).

mod guardrails;
mod profile;
mod recommendation;
mod rules;
mod thresholds;

pub use guardrails::{Blocked, Guardrails};
pub use profile::{CpuWindow, MemoryWindow, ProcessProfile, Usage};
pub use recommendation::{Action, Evidence, Recommendation, Rule};
pub use thresholds::Thresholds;

type RuleFn = fn(&ProcessProfile, &Thresholds) -> Option<Recommendation>;

/// Every rule, most urgent first.
const RULES: [RuleFn; 5] = [
    rules::restart_loop,
    rules::scale_out,
    rules::scale_in,
    rules::right_size_memory,
    rules::right_size_cpu,
];

/// Runs every rule against one process.
pub fn evaluate(profile: &ProcessProfile, thresholds: &Thresholds) -> Vec<Recommendation> {
    RULES
        .iter()
        .filter_map(|rule| rule(profile, thresholds))
        .collect()
}
