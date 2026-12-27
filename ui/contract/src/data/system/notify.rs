//! What a person wants to be told about, and when they do not.

use serde::{Deserialize, Serialize};

use crate::data::alerts::channels::ChannelKind;
use crate::data::{Outcome, Receipt, Refusal, Why};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notify {
    pub email: bool,
    /// A message in the chat channels alerts go to.
    pub chat: bool,
    pub quiet: bool,
    /// Hours of the day, 0 to 23, in the person's own time zone.
    pub quiet_from: u32,
    pub quiet_to: u32,
}

impl Default for Notify {
    fn default() -> Self {
        Self {
            email: true,
            chat: true,
            quiet: false,
            quiet_from: 22,
            quiet_to: 7,
        }
    }
}

impl Notify {
    /// Whether the person wants alerts through `kind`. The webhook is read
    /// by a program, so nobody's choice is about it.
    pub fn wants(&self, kind: ChannelKind) -> bool {
        match kind {
            ChannelKind::Email => self.email,
            ChannelKind::Webhook => true,
            ChannelKind::Slack | ChannelKind::Mattermost | ChannelKind::Teams => self.chat,
        }
    }

    /// Whether the person is not to be told at `hour` of their day.
    pub fn is_quiet(&self, hour: u32) -> bool {
        self.quiet
            && if self.quiet_from < self.quiet_to {
                (self.quiet_from..self.quiet_to).contains(&hour)
            } else {
                hour >= self.quiet_from || hour < self.quiet_to
            }
    }

    /// Sets the quiet hours. `on_call` says whether anyone can be phoned.
    pub fn set_quiet_hours(&mut self, on: bool, from: u32, to: u32, on_call: bool) -> Outcome {
        if from > 23 || to > 23 {
            return Refusal::err(
                Why::Invalid,
                "Quiet hours start and end on an hour from 00 to 23.",
            );
        }
        if on && from == to {
            return Refusal::err(
                Why::Invalid,
                "Quiet hours that start and end at the same hour would be never or always. Pick two different hours.",
            );
        }
        (self.quiet, self.quiet_from, self.quiet_to) = (on, from, to);
        if !on {
            return Ok(Receipt::note("Quiet hours are off."));
        }
        let but = if on_call {
            " A critical alert while you are on call still gets through."
        } else {
            ""
        };
        Ok(Receipt::note(format!(
            "Quiet from {from:02}:00 to {to:02}:00. What happens meanwhile is told afterwards.{but}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_hours_may_run_over_midnight() {
        let mut notify = Notify::default();
        assert!(!notify.is_quiet(23), "they are off");
        notify.set_quiet_hours(true, 22, 7, false).unwrap();
        let quiet: Vec<u32> = (0..24).filter(|hour| notify.is_quiet(*hour)).collect();
        assert_eq!(quiet, [0, 1, 2, 3, 4, 5, 6, 22, 23]);
        notify.set_quiet_hours(true, 12, 14, false).unwrap();
        let quiet: Vec<u32> = (0..24).filter(|hour| notify.is_quiet(*hour)).collect();
        assert_eq!(quiet, [12, 13]);
    }

    #[test]
    fn quiet_hours_that_cannot_be_are_refused_and_change_nothing() {
        let mut notify = Notify::default();
        for (from, to) in [(24, 7), (22, 24), (7, 7)] {
            let refusal = notify.set_quiet_hours(true, from, to, false).unwrap_err();
            assert_eq!(refusal.why, Why::Invalid);
        }
        assert_eq!(notify, Notify::default());
    }

    #[test]
    fn each_choice_is_about_its_own_channels() {
        let notify = Notify {
            chat: false,
            ..Notify::default()
        };
        let wanted: Vec<ChannelKind> = ChannelKind::ALL
            .into_iter()
            .filter(|kind| notify.wants(*kind))
            .collect();
        assert_eq!(wanted, [ChannelKind::Email, ChannelKind::Webhook]);
    }
}
