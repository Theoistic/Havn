//! What auto-apply may do without a person. Advice is always shown;
//! guardrails only decide whether Havn may act on it by itself.
//!
//! Nothing calls this yet: it is kept for applying advice automatically,
//! which is not built.

use std::time::Duration;

use crate::{Action, ProcessProfile};

#[derive(Clone, Debug, PartialEq)]
pub struct Guardrails {
    /// Minimum time between two automatic changes to the same process.
    pub cooldown: Duration,
}

impl Default for Guardrails {
    fn default() -> Self {
        Self {
            cooldown: Duration::from_secs(10 * 60),
        }
    }
}

/// Why an action may not be applied automatically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// Stateful processes are never changed automatically.
    Stateful,
    /// The replica count would leave the process's bounds.
    OutOfBounds,
    CoolingDown {
        remaining: Duration,
    },
    /// The action is a prompt for a person, not a change.
    NeedsHuman,
}

impl Guardrails {
    /// `since_last_change` is the time since the last automatic change to
    /// this process, or `None` if there never was one.
    pub fn check(
        &self,
        profile: &ProcessProfile,
        action: Action,
        since_last_change: Option<Duration>,
    ) -> Result<(), Blocked> {
        if profile.stateful {
            return Err(Blocked::Stateful);
        }
        match action {
            Action::Investigate => return Err(Blocked::NeedsHuman),
            Action::SetReplicas(replicas) => {
                if !(profile.min_replicas..=profile.max_replicas).contains(&replicas) {
                    return Err(Blocked::OutOfBounds);
                }
            }
            Action::SetMemoryLimit(_) | Action::SetCpuLimit(_) => {}
        }
        match since_last_change {
            Some(elapsed) if elapsed < self.cooldown => Err(Blocked::CoolingDown {
                remaining: self.cooldown - elapsed,
            }),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use havn_types::{AppName, ProcessName};

    use super::*;
    use crate::Usage;

    fn profile(stateful: bool) -> ProcessProfile {
        ProcessProfile {
            app: AppName::parse("shop").unwrap(),
            process: ProcessName::parse("web").unwrap(),
            stateful,
            replicas: 2,
            min_replicas: 1,
            max_replicas: 4,
            cpu_limit: None,
            memory_limit: None,
            usage: Usage::default(),
        }
    }

    #[test]
    fn never_touches_stateful_processes() {
        let verdict = Guardrails::default().check(&profile(true), Action::SetReplicas(3), None);
        assert_eq!(verdict, Err(Blocked::Stateful));
    }

    #[test]
    fn keeps_replicas_within_bounds() {
        let guardrails = Guardrails::default();
        let p = profile(false);
        assert_eq!(guardrails.check(&p, Action::SetReplicas(4), None), Ok(()));
        assert_eq!(
            guardrails.check(&p, Action::SetReplicas(5), None),
            Err(Blocked::OutOfBounds)
        );
        assert_eq!(
            guardrails.check(&p, Action::SetReplicas(0), None),
            Err(Blocked::OutOfBounds)
        );
    }

    #[test]
    fn waits_out_the_cooldown() {
        let guardrails = Guardrails::default();
        let p = profile(false);
        let recent = Some(Duration::from_secs(60));
        assert!(matches!(
            guardrails.check(&p, Action::SetReplicas(3), recent),
            Err(Blocked::CoolingDown { .. })
        ));
        let long_ago = Some(Duration::from_secs(3600));
        assert_eq!(
            guardrails.check(&p, Action::SetReplicas(3), long_ago),
            Ok(())
        );
    }
}
