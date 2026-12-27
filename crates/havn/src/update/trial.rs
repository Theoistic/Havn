//! Watches over a new version of Havn from its first moment until it has
//! shown that it works. One that ends by itself needs no watching; one that
//! stands still has to be ended, so that its next start puts the version
//! before it back.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

/// How long a new version may take until everything it serves is open, and
/// after that until its engine has moved for long enough. The first is less
/// than `TimeoutStartSec` in `packaging/havn.service`, so that it can still
/// say what went wrong.
pub const WITHIN: Duration = Duration::from_secs(5 * 60);

/// Tells whoever watches how far the new version is. The trial is also over
/// when nobody holds this any more.
#[derive(Clone, Debug)]
pub struct Trial(Sender<Shown>);

#[derive(Debug)]
enum Shown {
    /// Everything it serves is open.
    Ready,
    /// It works, or was asked to stop.
    Over,
}

impl Trial {
    /// Calls `end` with the reason once the new version has not come further
    /// for as long as `within`.
    pub fn watched(within: Duration, end: impl FnOnce(String) + Send + 'static) -> Self {
        let (tell, told) = channel();
        // A thread of its own: what stands still may hold up all others.
        std::thread::spawn(move || {
            if let Some(why) = stands_still(&told, within) {
                end(why);
            }
        });
        Self(tell)
    }

    pub fn ready(&self) {
        // It fails when the trial is over already.
        let _ = self.0.send(Shown::Ready);
    }

    pub fn over(&self) {
        let _ = self.0.send(Shown::Over);
    }
}

fn stands_still(told: &Receiver<Shown>, within: Duration) -> Option<String> {
    match told.recv_timeout(within) {
        Ok(Shown::Ready) => {}
        Err(RecvTimeoutError::Timeout) => {
            let minutes = within.as_secs() / 60;
            return Some(format!("it was not ready within {minutes} minutes"));
        }
        Ok(Shown::Over) | Err(RecvTimeoutError::Disconnected) => return None,
    }
    match told.recv_timeout(within) {
        Err(RecvTimeoutError::Timeout) => Some("it was ready, but then stood still".to_owned()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const SOON: Duration = Duration::from_millis(50);
    const LONG: Duration = Duration::from_secs(60);

    /// A trial, and what it was ended for.
    fn trial(within: Duration) -> (Trial, Receiver<String>) {
        let (tell, ended) = channel();
        let end = move |why| tell.send(why).unwrap();
        (Trial::watched(within, end), ended)
    }

    #[test]
    fn a_new_version_that_never_gets_ready_is_ended() {
        let (_trial, ended) = trial(SOON);
        let why = ended.recv_timeout(LONG).unwrap();
        assert!(why.starts_with("it was not ready within"), "{why}");
    }

    #[test]
    fn one_that_stands_still_once_it_was_ready_is_ended_too() {
        let (trial, ended) = trial(SOON);
        trial.ready();
        let why = ended.recv_timeout(LONG).unwrap();
        assert_eq!(why, "it was ready, but then stood still");
    }

    #[test]
    fn one_that_works_or_was_asked_to_stop_is_left_alone() {
        for ready in [true, false] {
            let (trial, ended) = trial(LONG);
            if ready {
                trial.ready();
            }
            trial.over();
            // The thread is done, without a reason.
            assert_eq!(
                ended.recv_timeout(LONG),
                Err(RecvTimeoutError::Disconnected)
            );
            // Said again it does no harm.
            trial.over();
        }
    }
}
