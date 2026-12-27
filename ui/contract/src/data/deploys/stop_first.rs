//! Stopping the old release before the new one starts, and the words for it.
//!
//! A deploy runs both releases side by side for a while. Some programs lock
//! their files, so that a second copy does not start while the first one has
//! the volume open. The setting for them is `AppConfig::stop_first`. A deploy
//! goes by the one that was set when it began, which its steps tell
//! ([`Deploy::stops_first`]).
//!
//! Nothing of the app serves from when the old containers stop until the new
//! ones are healthy. If the deploy does not get that far, the backend starts
//! the release that is live again, as it does whenever containers of it are
//! missing.

use super::{Deploy, Old, StepKind, StepProgress};
use crate::data::Snapshot;
use crate::data::apps::App;

/// The steps, when the old containers stop before the new ones start. What
/// can go wrong without harm to the old release comes before that.
pub const ORDER: [StepKind; 7] = [
    StepKind::Build,
    StepKind::Scan,
    StepKind::ReleaseCommand,
    StepKind::StopOld,
    StepKind::Start,
    StepKind::HealthCheck,
    StepKind::SwitchTraffic,
];

/// Why no traffic is moved.
pub const NO_TRAFFIC: &str = "Not needed: the old containers stop first";
/// What the step that starts containers says when it failed before the old
/// ones were stopped: there is nowhere to run them.
pub const NO_ROOM: &str = "Checked before the old containers were stopped: there is no room";
/// Why the new containers do not start yet.
pub const STILL_STOPPING: &str = "Waiting for the containers that stop.";
/// What visitors get while nothing of the app serves.
pub const MEANWHILE: &str = "Until the new release is healthy, visitors get an error, or the maintenance page while that is on.";

/// How the containers of a new release take over from those there are.
pub const fn takes_over(stop_first: bool) -> &'static str {
    if stop_first {
        "The old replicas stop before the new ones start, as a release. Until the new ones are healthy, visitors get an error, or the maintenance page while that is on."
    } else {
        "New replicas start beside the old ones, as a release, and take over once they are healthy."
    }
}

/// How a new limit reaches the replicas.
pub const fn takes_limit(stop_first: bool) -> &'static str {
    if stop_first {
        "The old replicas stop before those with the new limit start, as a deploy."
    } else {
        "New replicas with the new limit start beside the old ones, as a deploy."
    }
}

/// The first line of the step that stops `count` old containers.
pub fn stopping(count: usize) -> String {
    format!("Stopping {count} old containers before the new ones start.")
}

/// Why the deploy fails when the old containers are still there after
/// `minutes`.
pub fn not_stopped(minutes: i64) -> String {
    format!("The old containers did not stop within {minutes} minutes.")
}

/// Said when the deploy failed after it had stopped release `version`.
pub fn starts_again(version: u32) -> String {
    format!("v{version} starts again.")
}

impl Snapshot {
    /// What a deploy of `app` that begins now does with the release before.
    pub fn old_release(&self, app: &App) -> Old {
        let stops_first = self.config.stops_first(&app.name);
        if app.live.is_none() || (stops_first && app.stopped) {
            Old::None
        } else if stops_first {
            Old::StopsFirst
        } else {
            Old::StopsLast
        }
    }
}

impl Deploy {
    /// Whether it stops the old containers before it starts the new ones.
    pub fn stops_first(&self) -> bool {
        let at = |kind| self.steps.iter().position(|step| step.kind == kind);
        at(StepKind::StopOld) < at(StepKind::Start)
    }

    /// Whether the old containers, which stop first, have yet to be told so.
    pub fn is_yet_to_stop_old(&self) -> bool {
        let step = self.step(StepKind::StopOld);
        self.stops_first() && step.is_some_and(|step| step.progress == StepProgress::Waiting)
    }

    /// Whether it stopped the old release without knowing that the new one
    /// works. If it does not go through, the old one has to start again.
    pub fn stopped_old(&self) -> bool {
        let step = self.step(StepKind::StopOld);
        self.stops_first() && step.is_some_and(|step| step.started.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Needs, scan::Scanning};
    use super::*;

    fn steps(old: Old) -> Vec<(StepKind, StepProgress)> {
        let needs = Needs {
            build: false,
            scan: Scanning::Off,
            new_code: false,
            release_command: false,
            old,
        };
        let steps = needs.steps().into_iter();
        steps.map(|step| (step.kind, step.progress)).collect()
    }

    #[test]
    fn the_old_release_stops_before_or_after_the_new_one_starts() {
        use StepKind::{Build, HealthCheck, ReleaseCommand, Start, StopOld, SwitchTraffic};
        use StepProgress::{Skipped, Waiting};
        assert_eq!(
            steps(Old::StopsLast)[2..],
            [
                (Start, Waiting),
                (HealthCheck, Waiting),
                (SwitchTraffic, Waiting),
                (StopOld, Waiting),
            ]
        );
        assert_eq!(
            steps(Old::StopsFirst),
            [
                (Build, Skipped),
                (ReleaseCommand, Skipped),
                (StopOld, Waiting),
                (Start, Waiting),
                (HealthCheck, Waiting),
                (SwitchTraffic, Skipped),
            ]
        );
        assert_eq!(
            steps(Old::None)[4..],
            [(SwitchTraffic, Skipped), (StopOld, Skipped)]
        );
    }
}
