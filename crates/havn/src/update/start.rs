//! A start of `havn server`, and what it is to an update of Havn. The new
//! version runs because the service manager starts what is in the program's
//! place once Havn has stopped, and so does the way back.

use std::path::Path;

use havn_engine::Restarted;

use super::VERSION;
use super::place::{Begun, Place};
use super::trial::{Trial, WITHIN};
use crate::service;

/// What one start of `havn server` is to an update.
#[derive(Clone, Debug, Default)]
pub struct Start {
    /// Where the record of an update is, now or later. `None` when no update
    /// can be this start's: nobody would start the new version.
    place: Option<Place>,
    pub(super) restarted: Option<Restarted>,
    /// While this is a new version that has yet to show that it works.
    pub(super) trial: Option<Trial>,
}

impl Start {
    /// Looks at the record of an update, before anything else is read: if
    /// the new version did not stay up, this puts the old one back and does
    /// not return, but goes on as that one.
    pub fn of_this_process() -> anyhow::Result<Self> {
        // Someone who runs it by hand is not the service manager starting
        // the new version.
        if !service::is_told() {
            return Ok(Self::default());
        }
        let Some(place) = Place::of_this_program() else {
            return Ok(Self::default());
        };
        // Two services may share the program. The update is that of the one
        // whose data it is, which nobody else runs on then.
        let claimed = (place.attempt()).map(|attempt| crate::local::claim(&attempt.data_dir));
        let Ok(claimed) = claimed.transpose() else {
            return Ok(Self::default());
        };
        let begun = place.begin(VERSION);
        drop(claimed);
        let mut trial = None;
        let restarted = match begun {
            Begun::Plain => None,
            Begun::OnTrial { to } => {
                trial = Some(watched(place.clone()));
                Some(Restarted::OnTrial { to })
            }
            Begun::PutBack { to, why } => Some(Restarted::PutBack { to, why }),
            Begun::StartPrevious { to, why } => {
                eprintln!("Havn {to} did not stay up ({why}). The version before it is put back.");
                return Err(start_instead(place.program()));
            }
        };
        Ok(Self {
            place: Some(place),
            restarted,
            trial,
        })
    }

    /// The state that says what became of the update is on the disk.
    pub fn noted(&self) {
        if let (Some(place), Some(Restarted::PutBack { .. })) = (&self.place, &self.restarted)
            && let Err(error) = place.noted()
        {
            tracing::error!(%error, "cannot clear away what is left of the update: it is told about again at the next start");
        }
    }

    /// Everything Havn serves is open.
    pub fn ready(&self) {
        if let Some(trial) = &self.trial {
            trial.ready();
        }
    }

    /// Someone asked Havn to stop, which says nothing against a new version.
    /// Noted at once: it may be killed before it has stopped.
    pub fn stop_asked(&self) {
        if let (Some(place), Some(trial)) = (&self.place, &self.trial) {
            trial.over();
            stopped(place, Ok(()));
        }
    }

    /// `havn server` has ended, or could not begin.
    pub fn ended(&self, how: Result<(), String>) {
        if let Some(place) = &self.place {
            stopped(place, how);
        }
    }
}

/// Ends this process, with the reason on record, if it stands still.
fn watched(place: Place) -> Trial {
    Trial::watched(WITHIN, move |why| {
        eprintln!("Havn {VERSION} is on trial after an update and ends here: {why}.");
        stopped(&place, Err(why));
        std::process::exit(1);
    })
}

fn stopped(place: &Place, how: Result<(), String>) {
    if let Err(error) = place.stopped(VERSION, how.map_err(|why| in_a_line(&why))) {
        eprintln!("cannot note that Havn stopped: {error}");
    }
}

/// An error as part of a sentence on the page Havn itself.
fn in_a_line(why: &str) -> String {
    const MOST: usize = 300;
    let line = why.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(MOST) {
        Some((end, _)) => format!("{} ...", &line[..end]),
        None => line,
    }
}

/// Goes on as `program`, in this process and with its arguments: for the
/// service manager nothing happened. Only returns if that failed.
fn start_instead(program: &Path) -> anyhow::Error {
    #[cfg(unix)]
    let error = {
        use std::os::unix::process::CommandExt as _;
        std::process::Command::new(program)
            .args(std::env::args_os().skip(1))
            .exec()
    };
    #[cfg(not(unix))]
    let error = "this system starts it anew";
    anyhow::anyhow!("cannot go on as {}: {error}", program.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_is_a_line_of_a_sensible_length() {
        let toml = "TOML parse error at line 1\n  |\n1 | colour = 1\n";
        assert_eq!(
            in_a_line(toml),
            "TOML parse error at line 1 | 1 | colour = 1"
        );
        assert_eq!(in_a_line(&"é".repeat(1_000)).chars().count(), 304);
    }
}
