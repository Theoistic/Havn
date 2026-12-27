//! Changing the processes of an app: their bounds and limits, what they run,
//! and which there are.
//!
//! Limits and commands go onto containers when they are made. A change of a
//! running app but for its bounds comes with new containers: a settings-only
//! deploy, which each backend starts for itself. When that does not go
//! through, no container has the change, and it is taken back.

use super::{AppConfig, FailedRelease};
use crate::data::apps::{App, Process, ProcessChange, ProcessRelease};
use crate::data::deploys::DeployState;
use crate::data::{Receipt, Refusal, Snapshot, Why};

/// What is left to do for a change that is in the settings.
#[derive(Clone, Debug)]
pub enum Changed {
    /// Nothing, and this is the answer.
    Done(Receipt),
    /// The app runs, so a deploy has to bring it: from
    /// [`ProcessChange::source`], on record as a [`ProcessRelease`]. If the
    /// deploy is refused, the processes are the ones from `before` again.
    Deploy {
        change: ProcessChange,
        before: Vec<Process>,
    },
}

impl AppConfig {
    /// `change` is on its way or done: what was said about one that failed
    /// is old, and a process made later with the name of one that is removed
    /// starts without the advisor's hand.
    pub fn change_began(&mut self, change: &ProcessChange) {
        self.process_failed = None;
        if let ProcessChange::Removed(process) = change {
            self.advisor_applies.retain(|known| known != process);
        }
    }
}

impl Snapshot {
    /// New bounds and limits for `process`. Bounds alone hold at once.
    pub fn set_limits(
        &mut self,
        app: &str,
        process: &str,
        min: u32,
        max: u32,
        cpu_millis: u32,
        memory_mib: u64,
    ) -> Result<Changed, Refusal> {
        let found = self.known_app(app)?.clone();
        let current = found.known_process(process)?;
        let next = current.resized(min, max, cpu_millis, memory_mib, &self.cluster)?;
        let same = next.same_limits(current);
        let processes = found.with(next);
        let change = ProcessChange::Limits(process.to_owned());
        if !same {
            return self.change_processes(found, processes, change);
        }
        self.check_room(&found, &processes)?;
        self.known_app_mut(app)?.processes = processes;
        self.config.of_mut(app).change_began(&change);
        Ok(Changed::Done(Receipt::note("Saved.")))
    }

    /// Gives `app` another process, which runs `command` in the background.
    pub fn add_process(
        &mut self,
        app: &str,
        process: &str,
        command: &str,
    ) -> Result<Changed, Refusal> {
        let found = self.known_app(app)?.clone();
        let processes = found.with_process(process, command.trim())?;
        self.change_processes(found, processes, ProcessChange::Added(process.to_owned()))
    }

    /// What `process` runs from now on; nothing is the image's own command.
    pub fn set_command(
        &mut self,
        app: &str,
        process: &str,
        command: &str,
    ) -> Result<Changed, Refusal> {
        let found = self.known_app(app)?.clone();
        let command = command.trim();
        let processes = found.with_command(process, command)?;
        if found.known_process(process)?.command == command {
            return Ok(Changed::Done(Receipt::note("Nothing changed.")));
        }
        self.change_processes(found, processes, ProcessChange::Command(process.to_owned()))
    }

    pub fn remove_process(&mut self, app: &str, process: &str) -> Result<Changed, Refusal> {
        let found = self.known_app(app)?.clone();
        let processes = found.without_process(process, &self.config.get(app).volumes)?;
        self.change_processes(found, processes, ProcessChange::Removed(process.to_owned()))
    }

    /// Puts `processes` in the place of those of `app`. A release takes its
    /// processes from the app, so that is done before its deploy starts.
    fn change_processes(
        &mut self,
        app: App,
        processes: Vec<Process>,
        change: ProcessChange,
    ) -> Result<Changed, Refusal> {
        let name = app.name.as_str();
        if self.active_deploy(name).is_some() {
            return Refusal::err(Why::Refused, change.while_deploying(name));
        }
        self.check_room(&app, &processes)?;
        self.known_app_mut(name)?.processes = processes;
        if app.runs() {
            let before = app.processes;
            return Ok(Changed::Deploy { change, before });
        }
        self.config.of_mut(name).change_began(&change);
        Ok(Changed::Done(Receipt::note(change.saved(name))))
    }

    /// Takes in how the deploy that brings `release` to `app` ended, and
    /// answers the release again if it has not. If it failed, no container
    /// has the change, so what was before is the truth again.
    pub fn release_of_processes_ended(
        &mut self,
        app: &str,
        release: ProcessRelease,
    ) -> Option<ProcessRelease> {
        let deploy = self.deploy(app, release.deploy);
        let state = deploy.map(|deploy| &deploy.state);
        if state.is_some_and(DeployState::is_active) {
            return Some(release);
        }
        let reason = state.and_then(DeployState::failure)?;
        let deploy = release.deploy;
        let failed = FailedRelease { deploy, reason };
        self.config.of_mut(app).process_failed = Some((release.change, failed));
        if let Ok(found) = self.known_app_mut(app) {
            found.take_back(release.before);
        }
        None
    }
}
