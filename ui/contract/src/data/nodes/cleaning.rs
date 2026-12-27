//! When Havn cleans up a server by itself, and how much it keeps to go back
//! to.

use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

use crate::data::cluster::Node;
use crate::data::{Receipt, Refusal, Why};

/// How the servers are kept from filling up with what nothing uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cleaning {
    /// Havn cleans up by itself.
    pub on: bool,
    /// From how full a disk it does so, in percent.
    pub from: u32,
    /// How many images that Havn built are kept for each app, counting from
    /// the newest that was live. No registry has them, so a release whose
    /// image is removed cannot be gone back to. This holds for whoever cleans
    /// up.
    pub keep: u32,
}

impl Default for Cleaning {
    fn default() -> Self {
        Self {
            on: true,
            from: 85,
            keep: 5,
        }
    }
}

impl Cleaning {
    /// Below, a disk is not in trouble; above, there is no time left to act.
    pub const FROM: RangeInclusive<u64> = 50..=95;
    pub const KEEP: RangeInclusive<u64> = 1..=50;

    /// How full the disk of `node` is, if that is reason to clean up now.
    pub fn is_due(&self, node: &Node) -> Option<u32> {
        let full = node.percent_full()?;
        (self.on && node.state.is_reporting() && full >= self.from).then_some(full)
    }

    pub(super) fn check(&self) -> Result<(), Refusal> {
        let from = Self::FROM;
        if !from.contains(&u64::from(self.from)) {
            return Refusal::err(
                Why::Invalid,
                format!(
                    "Havn can clean up from {}% to {}% full, not from {}%.",
                    from.start(),
                    from.end(),
                    self.from
                ),
            );
        }
        let keep = Self::KEEP;
        if !keep.contains(&u64::from(self.keep)) {
            return Refusal::err(
                Why::Invalid,
                format!(
                    "Havn can keep {} to {} builds of each app, not {}.",
                    keep.start(),
                    keep.end(),
                    self.keep
                ),
            );
        }
        Ok(())
    }

    /// What the setting means from now on.
    pub fn says(&self) -> String {
        let keep = match self.keep {
            1 => "the build that is live".to_owned(),
            keep => format!("the newest {keep} builds"),
        };
        if self.on {
            format!(
                "Havn cleans up a server by itself once its disk is {}% full, and keeps {keep} of each app.",
                self.from
            )
        } else {
            format!(
                "Havn does not clean up by itself. Whoever does so by hand keeps {keep} of each app."
            )
        }
    }

    /// The setting is in: what to tell the person.
    pub fn saved(&self) -> Receipt {
        Receipt::note(format!("Saved. {}", self.says()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_that_make_no_sense_are_refused() {
        let usual = Cleaning::default();
        assert_eq!(usual.check(), Ok(()));
        for wrong in [
            Cleaning { from: 49, ..usual },
            Cleaning { from: 96, ..usual },
            Cleaning { keep: 0, ..usual },
            Cleaning { keep: 51, ..usual },
        ] {
            assert!(wrong.check().is_err(), "{wrong:?}");
        }
    }
}
