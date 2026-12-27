//! What is remembered of an agent between two requests: how much it asks,
//! and whether it waits for an answer. In memory only.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::{Mutex as Turn, OwnedMutexGuard};

/// The most tools one token calls in a minute: far more than an agent at
/// work needs, and few enough that one in a loop does no harm.
const MOST_CALLS: u32 = 120;
const MINUTE: Duration = Duration::from_secs(60);

/// Every token that called a tool since Havn started, by name.
#[derive(Clone, Default)]
pub(crate) struct Agents(Arc<Mutex<BTreeMap<String, Agent>>>);

struct Agent {
    /// When the minute began that `calls` counts.
    minute: Instant,
    calls: u32,
    turn: Arc<Turn<()>>,
}

impl Agents {
    /// Counts a call of `token` at `now`, or says how many seconds it has
    /// to wait before the next.
    pub(super) fn count(&self, token: &str, now: Instant) -> Result<(), u64> {
        self.with(token, now, |agent| {
            let passed = now.duration_since(agent.minute);
            if passed >= MINUTE {
                (agent.minute, agent.calls) = (now, 0);
            } else if agent.calls >= MOST_CALLS {
                return Err((MINUTE - passed).as_secs() + 1);
            }
            agent.calls += 1;
            Ok(())
        })
    }

    /// Waits until no other question of `token` is open. Havn keeps one
    /// answer for each caller, to a query and to a search in older logs, and
    /// an agent likes to ask several things at once.
    pub(super) async fn turn(&self, token: &str) -> OwnedMutexGuard<()> {
        let turn = self.with(token, Instant::now(), |agent| agent.turn.clone());
        turn.lock_owned().await
    }

    fn with<T>(&self, token: &str, now: Instant, act: impl FnOnce(&mut Agent) -> T) -> T {
        let mut agents = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        act(agents.entry(token.to_owned()).or_insert_with(|| Agent {
            minute: now,
            calls: 0,
            turn: Arc::default(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_token_in_a_loop_is_stopped_for_the_rest_of_the_minute_and_no_other() {
        let agents = Agents::default();
        let start = Instant::now();
        for _ in 0..MOST_CALLS {
            assert_eq!(agents.count("assistant", start), Ok(()));
        }
        let later = start + Duration::from_secs(20);
        assert_eq!(agents.count("assistant", later), Err(41));
        assert_eq!(agents.count("other", later), Ok(()));
        assert_eq!(agents.count("assistant", start + MINUTE), Ok(()));
    }
}
