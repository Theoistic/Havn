//! What a person may change about the processes of an app. A change reaches
//! a running app with a deploy, and is taken back when that deploy fails.

use havn_types::{ByteSize, ProcessName};
use serde::{Deserialize, Serialize};

use super::{App, Process, command_problem};
use crate::data::config::Volume;
use crate::data::{Refusal, Why};

/// The process that gets an app's web requests, which a new app starts out
/// with. The others work in the background.
pub const WEB: &str = "web";

/// `command` as a person reads it: one that is empty is the image's own.
pub fn command_text(command: &str) -> &str {
    if command.is_empty() {
        "the image's own command"
    } else {
        command
    }
}

/// One change of the processes of an app, with the process it is about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProcessChange {
    Limits(String),
    Command(String),
    Added(String),
    Removed(String),
}

impl ProcessChange {
    /// The source of the deploy that brings it to a running app.
    pub fn source(&self) -> String {
        match self {
            Self::Limits(process) => format!("config: limits of {process}"),
            Self::Command(process) => format!("config: command of {process}"),
            Self::Added(process) => format!("config: process {process} added"),
            Self::Removed(process) => format!("config: process {process} removed"),
        }
    }

    /// What is said once `deploy` brings it. `stop_first`: it stops the old
    /// replicas before the new ones start.
    pub fn released(&self, deploy: u32, stop_first: bool) -> String {
        match self {
            Self::Limits(_) if stop_first => format!(
                "Saved. Deploy {deploy} stops the replicas and then starts new ones with the new limits."
            ),
            Self::Command(_) if stop_first => format!(
                "Saved. Deploy {deploy} stops the replicas and then starts new ones with the new command."
            ),
            Self::Limits(_) => format!(
                "Saved. Replicas with the new limits start beside the old ones as deploy {deploy}."
            ),
            Self::Command(_) => format!(
                "Saved. Replicas with the new command start beside the old ones as deploy {deploy}."
            ),
            Self::Added(process) => format!("Added {process}. It starts with deploy {deploy}."),
            Self::Removed(process) => {
                format!("Removed {process}. Its replicas stop with deploy {deploy}.")
            }
        }
    }

    /// What is said when nothing of `app` runs, so nothing is deployed.
    pub fn saved(&self, app: &str) -> String {
        match self {
            Self::Limits(_) => {
                format!("Saved. {app} is not running, so the limits apply when it next starts.")
            }
            Self::Command(_) => {
                format!("Saved. {app} is not running, so the command applies when it next starts.")
            }
            Self::Added(process) => {
                format!("Added {process}. {app} is not running, so it starts when {app} does.")
            }
            Self::Removed(process) => format!("Removed {process}."),
        }
    }

    /// What is said when its deploy did not go through: what happened, and
    /// how things are.
    pub fn taken_back(&self) -> (String, &'static str) {
        match self {
            Self::Limits(process) => (
                format!("The new limits of {process} did not go live."),
                "Its replicas keep the limits they had, and those are shown again below.",
            ),
            Self::Command(process) => (
                format!("The new command of {process} did not go live."),
                "Its replicas run the command they had, and that is shown again below.",
            ),
            Self::Added(process) => (
                format!("The new process {process} did not go live."),
                "It is taken away again, and what ran before still runs.",
            ),
            Self::Removed(process) => (
                format!("{process} was not removed."),
                "Its replicas still run, and it is listed again below.",
            ),
        }
    }

    /// Why it has to wait while a deploy of `app` runs.
    pub fn while_deploying(&self, app: &str) -> String {
        let what = match self {
            Self::Limits(_) => "the limits",
            _ => "its processes",
        };
        format!("A deploy of {app} is running. Change {what} once it is done.")
    }
}

/// A change on its way to a running app.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcessRelease {
    /// The deploy that brings it.
    pub deploy: u32,
    pub change: ProcessChange,
    /// The app's processes without it.
    pub before: Vec<Process>,
}

/// What is wrong with `name` as the name of a process, if anything.
pub fn process_name_problem(name: &str) -> Option<String> {
    ProcessName::parse(name)
        .err()
        .map(|error| error.to_string())
}

impl App {
    /// Its processes and a new one called `name`, which runs `command`.
    pub fn with_process(&self, name: &str, command: &str) -> Result<Vec<Process>, Refusal> {
        if let Some(problem) = process_name_problem(name) {
            return Refusal::err(Why::Invalid, problem);
        }
        if self.process(name).is_some() {
            return Refusal::err(
                Why::Conflict,
                format!("{} already has a process called {name}.", self.name),
            );
        }
        if command.is_empty() {
            return Refusal::err(
                Why::Invalid,
                format!("Say what {name} runs, such as bin/{name}."),
            );
        }
        check_command(command)?;
        let mut processes = self.processes.clone();
        processes.push(Process::new(name, command));
        Ok(processes)
    }

    /// Its processes with `command` for the one called `name`; an empty one
    /// is the image's own.
    pub fn with_command(&self, name: &str, command: &str) -> Result<Vec<Process>, Refusal> {
        check_command(command)?;
        let process = Process {
            command: command.to_owned(),
            ..self.known_process(name)?.clone()
        };
        Ok(self.with(process))
    }

    /// Its processes without the one called `name`, unless that would leave
    /// none, or one of `volumes` is its.
    pub fn without_process(&self, name: &str, volumes: &[Volume]) -> Result<Vec<Process>, Refusal> {
        if self.known_process(name)?.web {
            return Refusal::err(
                Why::Refused,
                format!(
                    "{name} serves the web requests of {}, so it stays. To run nothing, stop the app.",
                    self.name
                ),
            );
        }
        if self.processes.len() == 1 {
            return Refusal::err(
                Why::Refused,
                format!(
                    "{name} is the only process of {}, so it stays. To run nothing, stop the app.",
                    self.name
                ),
            );
        }
        if let Some(volume) = volumes.iter().find(|volume| volume.process == name) {
            return Refusal::err(
                Why::Refused,
                format!(
                    "{name} keeps data on the volume {}. Delete the volume first.",
                    volume.name
                ),
            );
        }
        let mut processes = self.processes.clone();
        processes.retain(|process| process.name != name);
        Ok(processes)
    }

    /// Its processes with `changed` in the place of the one with its name.
    pub fn with(&self, changed: Process) -> Vec<Process> {
        let mut processes = self.processes.clone();
        let mut same = processes.iter_mut();
        if let Some(process) = same.find(|process| process.name == changed.name) {
            *process = changed;
        }
        processes
    }

    /// Takes a change back whose release failed: the processes are the ones
    /// from `before` it. How many replicas run, and may, is as it is now:
    /// that needed no release.
    pub fn take_back(&mut self, before: Vec<Process>) {
        let now = std::mem::replace(&mut self.processes, before);
        for process in &mut self.processes {
            if let Some(now) = now.iter().find(|now| now.name == process.name) {
                (process.replicas, process.min, process.max) = (now.replicas, now.min, now.max);
            }
        }
    }

    /// Gives a new app the process that gets its web requests, with the
    /// image's own command. One that has processes is left as it is.
    pub fn ensure_web(&mut self) {
        if self.processes.is_empty() {
            self.processes.push(Process::new(WEB, ""));
        }
    }
}

fn check_command(command: &str) -> Result<(), Refusal> {
    match command_problem(command) {
        Some(problem) => Refusal::err(Why::Invalid, problem),
        None => Ok(()),
    }
}

impl Process {
    /// A new process: one replica of a common size.
    fn new(name: &str, command: &str) -> Self {
        Self {
            name: name.to_owned(),
            command: command.to_owned(),
            replicas: 1,
            min: 1,
            max: 6,
            cpu: 0.5,
            memory: ByteSize::mib(512),
            web: name == WEB,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use havn_types::Timestamp;

    use super::*;

    fn shop() -> App {
        App {
            name: "shop".to_owned(),
            created: Timestamp::from_millis(0),
            processes: Vec::new(),
            releases: Vec::new(),
            live: None,
            stopped: false,
            maintenance: false,
            preview_of: None,
            windows: false,
        }
    }

    fn names(processes: &[Process]) -> Vec<&str> {
        processes.iter().map(|p| p.name.as_str()).collect()
    }

    #[test]
    fn only_the_process_called_web_gets_web_requests_and_it_comes_first() {
        let mut app = shop();
        app.ensure_web();
        app.processes = app.with_process("worker", "bin/worker").unwrap();
        app.ensure_web();
        assert_eq!(names(&app.processes), ["web", "worker"]);
        assert!(app.processes[0].web && !app.processes[1].web);
    }

    #[test]
    fn a_change_that_makes_no_sense_is_refused() {
        let mut app = shop();
        app.ensure_web();
        let refused = |result: Result<Vec<Process>, Refusal>| result.unwrap_err().why;
        for (name, command, why) in [
            ("web", "bin/server", Why::Conflict),
            ("Mail Worker", "bin/mail", Why::Invalid),
            ("mail", "", Why::Invalid),
            ("mail", &"x".repeat(501), Why::Invalid),
        ] {
            assert_eq!(refused(app.with_process(name, command)), why, "{name}");
        }
        assert_eq!(refused(app.with_command("mail", "x")), Why::Missing);
        assert_eq!(refused(app.without_process("mail", &[])), Why::Missing);
        assert_eq!(refused(app.without_process("web", &[])), Why::Refused);
    }

    #[test]
    fn taking_a_change_back_keeps_the_replicas_that_were_asked_for_since() {
        let mut app = shop();
        app.ensure_web();
        app.processes = app.with_process("worker", "bin/worker").unwrap();
        let before = app.processes.clone();
        app.processes = app.without_process("worker", &[]).unwrap();
        app.processes = app.with_command("web", "bin/server").unwrap();
        (app.processes[0].replicas, app.processes[0].max) = (3, 9);
        app.take_back(before);
        assert_eq!(names(&app.processes), ["web", "worker"]);
        let web = &app.processes[0];
        assert_eq!((web.command.as_str(), web.replicas, web.max), ("", 3, 9));
    }

    #[test]
    fn the_only_process_stays() {
        let mut app = shop();
        app.processes = app.with_process("worker", "bin/worker").unwrap();
        let refusal = app.without_process("worker", &[]).unwrap_err();
        assert_eq!(
            refusal.message,
            "worker is the only process of shop, so it stays. To run nothing, stop the app."
        );
    }
}
