//! What an app does besides serving: its logs, scheduled jobs and one-off
//! commands.
//!
//! The deploy set-up of each app is kept here too, in
//! [`Data::deploy_setups`], because this is the area's one place in the
//! snapshot; its types live with the deploys.

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

use crate::clock::Zone;

use super::apps::{App, Release, command_problem};
use super::deploys::{Setup, Upstream};
use super::{Describe, Described, Refusal, Why};

mod schedule;

pub use schedule::Schedule;

// ---- logs ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Level {
    Info,
    Warn,
    Error,
}

/// One line a container wrote. The app's log page and the container page
/// both read these, so the fields here are a contract: add, do not rename.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogLine {
    pub at: Timestamp,
    pub app: String,
    pub process: String,
    /// The container that wrote it, which may no longer exist.
    pub container: String,
    pub level: Level,
    /// May hold several lines: a stack trace stays one entry.
    pub text: String,
    /// Set when the line is not output but something that happened to the
    /// container at this point, such as `restarted`. `text` then says what.
    pub event: Option<String>,
}

/// How far back the log page looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LogRange {
    /// The newest lines, which the server keeps at hand and keeps sending.
    #[default]
    Live,
    Hour,
    Day,
    Week,
    /// As far back as logs are kept. Pages and states of an earlier Havn may
    /// still say a month.
    #[serde(alias = "Month")]
    Fortnight,
}

impl LogRange {
    pub const ALL: [LogRange; 5] = [
        Self::Live,
        Self::Hour,
        Self::Day,
        Self::Week,
        Self::Fortnight,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Live => "Live",
            Self::Hour => "Last hour",
            Self::Day => "Last 24 hours",
            Self::Week => "Last 7 days",
            Self::Fortnight => "Last 14 days",
        }
    }

    /// The same, inside a sentence.
    pub const fn words(self) -> &'static str {
        match self {
            Self::Live => "right now",
            Self::Hour => "the last hour",
            Self::Day => "the last 24 hours",
            Self::Week => "the last 7 days",
            Self::Fortnight => "the last 14 days",
        }
    }

    pub const fn seconds(self) -> u64 {
        match self {
            Self::Live => 0,
            Self::Hour => 3_600,
            Self::Day => 86_400,
            Self::Week => 7 * 86_400,
            Self::Fortnight => 14 * 86_400,
        }
    }
}

/// Which lines are let through by how serious they are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Levels {
    #[default]
    All,
    Warnings,
    Errors,
}

/// Which of an app's lines are shown, and go into a file made of them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogFilter {
    /// Empty lets every process through.
    pub process: String,
    /// A container id; empty lets every replica through.
    pub replica: String,
    pub levels: Levels,
    /// Text in the line, or in the container's id.
    pub search: String,
}

impl LogFilter {
    pub fn passes(&self, line: &LogLine) -> bool {
        let needle = self.search.trim().to_lowercase();
        (self.process.is_empty() || line.process == self.process)
            && (self.replica.is_empty() || line.container == self.replica)
            && match self.levels {
                Levels::All => true,
                Levels::Warnings => line.level != Level::Info,
                Levels::Errors => line.level == Level::Error,
            }
            && (needle.is_empty()
                || line.text.to_lowercase().contains(&needle)
                || line.container.contains(&needle))
    }
}

/// The answer to a request for lines further back than the server keeps
/// at hand. Each viewer has one at a time: asking again replaces it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Older {
    pub app: String,
    pub range: LogRange,
    /// The text that was searched for; empty for everything.
    pub search: String,
    /// When the search was made. Lines written since are not in it.
    pub as_of: Timestamp,
    /// The newest lines that match, or those next to an answer before it,
    /// oldest first: [`Older::MOST`] of them.
    pub lines: Vec<LogLine>,
    /// How many lines match in the whole range.
    pub total: u64,
    /// How many of those are older than `lines`.
    #[serde(default)]
    pub earlier: u64,
    /// Lines from before this moment are gone: it is how long logs are kept.
    pub kept_from: Timestamp,
}

impl Older {
    /// The most lines one answer carries.
    pub const MOST: usize = 120;

    /// Where the lines before these end, if there are any.
    pub fn before(&self) -> Option<Before> {
        (self.earlier > 0).then(|| self.place(self.earlier))
    }

    /// Where the lines after these end, if there are any.
    pub fn after(&self) -> Option<Before> {
        let last = self.earlier + self.lines.len() as u64;
        (last < self.total).then(|| self.place(last + Self::MOST as u64))
    }

    fn place(&self, lines: u64) -> Before {
        Before {
            as_of: self.as_of,
            lines,
            total: self.total,
        }
    }
}

/// A place among the lines that match a search, to go on from in another
/// answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Before {
    /// When the search was made that counted them.
    pub as_of: Timestamp,
    /// How many lines there are before it, counted from the oldest.
    pub lines: u64,
    /// How many matched then. When it is fewer now, the oldest were let go.
    pub total: u64,
}

// ---- jobs ----

/// What happens when a job is due and its last run is still going.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Overlap {
    /// This run is left out.
    #[default]
    Skip,
    /// This run starts when the last one ends. Only one waits.
    Wait,
    /// Both run at once.
    Alongside,
}

impl Overlap {
    pub const ALL: [Overlap; 3] = [Self::Skip, Self::Wait, Self::Alongside];

    pub const fn key(self) -> &'static str {
        match self {
            Self::Skip => "skip",
            Self::Wait => "wait",
            Self::Alongside => "alongside",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Skip => "Skip this run",
            Self::Wait => "Wait, then run",
            Self::Alongside => "Run both at once",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|overlap| overlap.key() == key)
    }
}

/// A part of a job that a person fills in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum JobField {
    Name,
    Command,
    Schedule,
    Timeout,
    Retries,
}

/// A scheduled job as a person writes it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobSpec {
    pub name: String,
    pub command: String,
    /// The schedule as cron writes it.
    pub cron: String,
    /// The zone the schedule is read in.
    pub zone: Zone,
    pub overlap: Overlap,
    /// A run still going after this long is stopped and counts as failed.
    pub timeout_minutes: u32,
    /// How often a failed run is tried again straight away.
    pub retries: u32,
    /// Raise an alert when a run fails for good.
    pub alert: bool,
    /// A run that could not start, because no server could take it or Havn
    /// was not running, is run once as soon as it can.
    pub catch_up: bool,
}

impl JobSpec {
    pub const LONGEST_TIMEOUT_MINUTES: u32 = 24 * 60;
    pub const MOST_RETRIES: u32 = 5;

    /// What is wrong with it, part by part. Empty when it can be saved.
    pub fn problems(&self) -> Vec<(JobField, String)> {
        let mut found = Vec::new();
        let name = self.name.as_str();
        let slug = name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if name.is_empty() {
            found.push((JobField::Name, "Give the job a name.".to_owned()));
        } else if !slug || !name.starts_with(|c: char| c.is_ascii_lowercase()) || name.len() > 30 {
            found.push((
                JobField::Name,
                "A job name is lower-case letters, digits and dashes, starts with a letter and is 30 long at most.".to_owned(),
            ));
        }
        if self.command.trim().is_empty() {
            found.push((
                JobField::Command,
                "Say what to run, such as bin/export --yesterday.".to_owned(),
            ));
        } else if let Some(problem) = command_problem(&self.command) {
            found.push((JobField::Command, problem.to_owned()));
        }
        if let Err(problem) = Schedule::parse(&self.cron) {
            found.push((JobField::Schedule, problem));
        }
        if self.timeout_minutes == 0 || self.timeout_minutes > Self::LONGEST_TIMEOUT_MINUTES {
            found.push((
                JobField::Timeout,
                format!(
                    "A run may take from 1 minute to {} (24 hours).",
                    Self::LONGEST_TIMEOUT_MINUTES
                ),
            ));
        }
        if self.retries > Self::MOST_RETRIES {
            found.push((
                JobField::Retries,
                format!("{} tries again at most.", Self::MOST_RETRIES),
            ));
        }
        found
    }

    /// Something worth a second thought that does not stop it being saved:
    /// runs that come faster than they may take.
    pub fn warning(&self, now: Timestamp) -> Option<String> {
        let schedule = Schedule::parse(&self.cron).ok()?;
        let gap = schedule.shortest_gap_minutes(now, self.zone)?;
        if gap >= u64::from(self.timeout_minutes) {
            return None;
        }
        let consequence = match self.overlap {
            Overlap::Skip => "A run that is due while the last is still going is skipped.",
            Overlap::Wait => {
                "A run that is due while the last is still going waits for it; only one waits, the rest are skipped."
            }
            Overlap::Alongside => "Runs pile up beside each other if they keep taking that long.",
        };
        Some(format!(
            "It is due every {gap} min at its closest, and one run may take up to {} min. {consequence}",
            self.timeout_minutes
        ))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub app: String,
    pub spec: JobSpec,
    pub paused: bool,
    /// Who made or last changed it, and when.
    pub by: String,
    pub changed: Timestamp,
    /// The first number a run of it can have. Runs numbered before that are
    /// of a deleted job that had its name.
    #[serde(default)]
    pub first_run: u64,
    /// When it is next due. `None` while paused, or when its schedule
    /// names no time in the coming years.
    pub next: Option<Timestamp>,
    /// The latest due time a run has started for. When the clock is set
    /// back a little, that time comes a second time.
    #[serde(default)]
    pub served: Option<Timestamp>,
    /// A run was missed and is owed once a server can take it.
    pub owed: bool,
    /// A run is waiting for the one before it to end.
    pub waiting: bool,
}

impl Job {
    /// Works out when it is next due after `now`, passing over the time it
    /// has run for already.
    pub fn schedule_next(&mut self, now: Timestamp) {
        let schedule = Schedule::parse(&self.spec.cron).ok();
        let after = |at| schedule.as_ref()?.next_after(at, self.spec.zone);
        self.next = match after(now) {
            _ if self.paused => None,
            Some(next) if self.served == Some(next) => after(next),
            next => next,
        };
    }

    /// Whether the run numbered `run` is its own, and not of a deleted job
    /// that had its name.
    pub fn owns(&self, run: u64) -> bool {
        run >= self.first_run
    }
}

/// How a run, or a one-off command, stands or ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunState {
    Running,
    Succeeded,
    Failed {
        exit: i32,
    },
    /// Stopped by Havn for going on past its time.
    TimedOut,
    Stopped {
        by: String,
    },
    /// Left out on purpose: the last run was still going, the app was stopped.
    Skipped {
        why: String,
    },
    /// Could not start: no server could take it.
    Missed {
        why: String,
    },
    /// Its server went away, so how it ended is not known. It may still run
    /// there.
    Lost {
        why: String,
    },
}

impl RunState {
    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running)
    }

    /// Ended without doing its work, as far as is known.
    pub fn went_wrong(&self) -> bool {
        matches!(
            self,
            Self::Failed { .. } | Self::TimedOut | Self::Missed { .. } | Self::Lost { .. }
        )
    }

    /// Whether another try is due where one is allowed. What may still run
    /// is not started beside itself.
    pub fn can_be_retried(&self) -> bool {
        self.went_wrong() && !matches!(self, Self::Lost { .. })
    }

    /// Lost with `server`.
    pub fn lost_with(server: &str) -> Self {
        Self::Lost {
            why: format!("{server} went away, and how it ended is not known"),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Running => "running".to_owned(),
            Self::Succeeded => "succeeded".to_owned(),
            Self::Failed { exit } => format!("failed, exit {exit}"),
            Self::TimedOut => "timed out".to_owned(),
            Self::Stopped { by } => format!("stopped by {by}"),
            Self::Skipped { .. } => "skipped".to_owned(),
            Self::Missed { .. } => "missed".to_owned(),
            Self::Lost { .. } => "unknown".to_owned(),
        }
    }
}

impl OneOff {
    /// The last line of a command that was lost with `server`.
    pub fn lost_line(server: &str) -> String {
        format!(
            "{server} went away. How the command ended is not known, and it may still run there."
        )
    }
}

/// Why a run started.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Trigger {
    Schedule,
    /// A person pressed "Run now".
    Manual,
    /// Made up for a run that was missed.
    CatchUp,
    /// Tried again after failing.
    Retry,
}

impl Trigger {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Schedule => "on schedule",
            Self::Manual => "run by hand",
            Self::CatchUp => "catching up",
            Self::Retry => "tried again",
        }
    }
}

/// One run of a scheduled job.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Run {
    pub id: u64,
    pub app: String,
    pub job: String,
    /// The command as it was when the run started.
    pub command: String,
    pub trigger: Trigger,
    /// The person, for a run by hand.
    pub by: String,
    pub started: Timestamp,
    pub ended: Option<Timestamp>,
    pub state: RunState,
    /// 1 for the first try.
    pub attempt: u32,
    /// The server it ran on; empty when it never started.
    pub node: String,
    /// How many times in a row this happened, for runs that were skipped
    /// or missed again and again for the same reason.
    pub times: u32,
}

impl Run {
    /// The name its container gets, under which its lines are in the logs.
    pub fn container(&self) -> String {
        format!("{}-{}-run-{}", self.app, self.job, self.id)
    }

    /// Whether `container` is its own. The job may have got another name
    /// since it started.
    pub fn is_in(&self, container: &str) -> bool {
        container.ends_with(&format!("-run-{}", self.id))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OutputLine {
    pub at: Timestamp,
    pub text: String,
    pub is_error: bool,
}

/// A command someone ran once, in a fresh container of the live release.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OneOff {
    pub id: u64,
    pub app: String,
    pub command: String,
    pub by: String,
    /// `by` is a token, which can have the name of a person.
    #[serde(default)]
    pub by_token: bool,
    /// The release it ran in.
    pub release: u32,
    pub node: String,
    pub started: Timestamp,
    pub ended: Option<Timestamp>,
    pub state: RunState,
    pub output: Vec<OutputLine>,
    /// Lines that came before `output` and were let go: only the end of a
    /// long output is kept.
    #[serde(default)]
    pub dropped: u64,
    /// The viewer is a token that may not read secrets, and somebody else
    /// ran this: what it printed can hold some, so `output` was left out.
    #[serde(default)]
    pub withheld: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Data {
    /// The newest lines the server keeps at hand, oldest first.
    pub logs: Vec<LogLine>,
    /// How many days the server keeps log lines.
    pub log_days: u32,
    /// The answer to this viewer's last request for older lines.
    pub older: Option<Older>,
    pub jobs: Vec<Job>,
    /// Runs of scheduled jobs, newest first.
    pub runs: Vec<Run>,
    /// One-off commands, newest first.
    pub commands: Vec<OneOff>,
    /// How each app is deployed. An app that is not listed has the default.
    pub deploy_setups: Vec<Setup>,
    /// What is held for each app's repository. An app that is not listed
    /// has nothing held.
    #[serde(default)]
    pub upstreams: Vec<Upstream>,
}

impl Default for Data {
    fn default() -> Self {
        Self {
            logs: Vec::new(),
            log_days: 14,
            older: None,
            jobs: Vec::new(),
            runs: Vec::new(),
            commands: Vec::new(),
            deploy_setups: Vec::new(),
            upstreams: Vec::new(),
        }
    }
}

impl Data {
    /// The most one-off commands an app may have running at once.
    pub const COMMANDS_AT_ONCE: usize = 3;
    const JOBS_PER_APP: usize = 20;
    /// Runs of scheduled jobs, and one-off commands, kept once they ended.
    const RUNS_KEPT: usize = 300;
    const COMMANDS_KEPT: usize = 60;

    /// How `app` is deployed.
    pub fn setup(&self, app: &str) -> Setup {
        self.deploy_setups
            .iter()
            .find(|setup| setup.app == app)
            .cloned()
            .unwrap_or_else(|| Setup::new(app))
    }

    /// What is held for `app`'s repository.
    pub fn upstream(&self, app: &str) -> Upstream {
        self.upstreams
            .iter()
            .find(|upstream| upstream.app == app)
            .cloned()
            .unwrap_or_else(|| Upstream {
                app: app.to_owned(),
                ..Upstream::default()
            })
    }

    /// What is held for `app`'s repository, to change it.
    pub fn upstream_mut(&mut self, app: &str) -> &mut Upstream {
        let upstreams = &mut self.upstreams;
        let at = match upstreams.iter().position(|upstream| upstream.app == app) {
            Some(at) => at,
            None => {
                upstreams.push(Upstream {
                    app: app.to_owned(),
                    ..Upstream::default()
                });
                upstreams.len() - 1
            }
        };
        &mut upstreams[at]
    }

    pub fn job(&self, app: &str, name: &str) -> Option<&Job> {
        self.jobs
            .iter()
            .find(|job| job.app == app && job.spec.name == name)
    }

    pub fn jobs_of<'a>(&'a self, app: &'a str) -> impl Iterator<Item = &'a Job> {
        self.jobs.iter().filter(move |job| job.app == app)
    }

    pub fn runs_of<'a>(&'a self, app: &'a str, job: &'a str) -> impl Iterator<Item = &'a Run> {
        self.runs
            .iter()
            .filter(move |run| run.app == app && run.job == job)
    }

    /// The runs of `job`, newest first, without those of a deleted one that
    /// had its name.
    pub fn own_runs<'a>(&'a self, job: &'a Job) -> impl Iterator<Item = &'a Run> {
        self.runs_of(&job.app, &job.spec.name)
            .filter(|run| job.owns(run.id))
    }

    /// The run of `job` that ended last by itself, well or badly. One that
    /// is going, was skipped or was stopped says nothing about the job.
    pub fn last_outcome<'a>(&'a self, job: &'a Job) -> Option<&'a Run> {
        self.own_runs(job)
            .filter(|run| run.state == RunState::Succeeded || run.state.went_wrong())
            .max_by_key(|run| (run.ended, run.id))
    }

    /// Takes the run that waits for the one before it to end, if there is
    /// one, and says what it is for: the times that were missed, when those
    /// are the last thing that happened to a job that catches up.
    pub fn take_waiting(&mut self, app: &str, name: &str) -> Option<Trigger> {
        let job = self.job(app, name).filter(|job| job.waiting)?;
        let last = self
            .own_runs(job)
            .find(|run| !matches!(run.state, RunState::Skipped { .. }));
        let missed = last.is_some_and(|run| matches!(run.state, RunState::Missed { .. }));
        let trigger = if missed && job.spec.catch_up {
            Trigger::CatchUp
        } else {
            Trigger::Schedule
        };
        self.known_job_mut(app, name).ok()?.waiting = false;
        Some(trigger)
    }

    /// Counts a run of a job that did not start on the entry before it, if
    /// the same happened then: it is one entry that counts, not a list that
    /// fills up. Returns whether it did.
    pub fn happened_again(
        &mut self,
        (app, name): (&str, &str),
        state: &RunState,
        times: u32,
        now: Timestamp,
    ) -> bool {
        let first_run = self.job(app, name).map(|job| job.first_run);
        let mut runs = self.runs.iter_mut();
        let last = runs.find(|run| run.app == app && run.job == name);
        let Some(last) = last.filter(|run| run.state == *state && Some(run.id) >= first_run) else {
            return false;
        };
        last.times += times;
        last.ended = Some(now);
        true
    }

    pub fn command(&self, id: u64) -> Option<&OneOff> {
        self.commands.iter().find(|command| command.id == id)
    }

    /// The job `name` of `app`, or the refusal when there is none.
    pub fn known_job(&self, app: &str, name: &str) -> Result<&Job, Refusal> {
        self.job(app, name).ok_or_else(|| no_job(app, name))
    }

    /// The job `name` of `app`, to change it.
    pub fn known_job_mut(&mut self, app: &str, name: &str) -> Result<&mut Job, Refusal> {
        self.jobs
            .iter_mut()
            .find(|job| job.app == app && job.spec.name == name)
            .ok_or_else(|| no_job(app, name))
    }

    /// Refuses to keep `spec` as a job of `app`: a new one, or in the place
    /// of the one called `original`.
    pub fn check_job(
        &self,
        app: &str,
        original: Option<&str>,
        spec: &JobSpec,
    ) -> Result<(), Refusal> {
        if let Some((_, problem)) = spec.problems().into_iter().next() {
            return Refusal::err(Why::Invalid, problem);
        }
        if original != Some(spec.name.as_str()) && self.job(app, &spec.name).is_some() {
            return Refusal::err(
                Why::Conflict,
                format!("{app} already has a job called {}.", spec.name),
            );
        }
        let most = Self::JOBS_PER_APP;
        match original {
            Some(name) if self.job(app, name).is_none() => Refusal::err(
                Why::Missing,
                format!(
                    "The job {name} is gone: someone deleted it while you were changing it. Nothing was saved."
                ),
            ),
            None if self.jobs_of(app).count() >= most => Refusal::err(
                Why::Refused,
                format!("An app may have {most} jobs, and {app} has that many."),
            ),
            _ => Ok(()),
        }
    }

    /// The version of `app` that `command` would run in, or why it cannot
    /// run now: whether a server has room for it is another question.
    pub fn check_command<'a>(&self, app: &'a App, command: &str) -> Result<&'a Release, Refusal> {
        if command.is_empty() {
            return Refusal::err(Why::Invalid, "Say what to run.");
        }
        if let Some(problem) = command_problem(command) {
            return Refusal::err(Why::Invalid, problem);
        }
        let name = &app.name;
        let Some(live) = app.live_release() else {
            return Refusal::err(
                Why::Refused,
                format!("{name} has nothing deployed, so there is no release to run it in."),
            );
        };
        let commands = self.commands.iter();
        let going = commands
            .filter(|known| known.app == *name && known.state.is_running())
            .count();
        if going >= Self::COMMANDS_AT_ONCE {
            return Refusal::err(
                Why::Refused,
                format!(
                    "{going} commands are already running for {name}, which is the most at once. Stop one or wait."
                ),
            );
        }
        Ok(live)
    }

    /// How many runs and commands are under way on the server `node`.
    pub fn going_on(&self, node: &str) -> usize {
        let runs = self.runs.iter().map(|run| (&run.node, &run.state));
        let commands = self.commands.iter();
        let all = runs.chain(commands.map(|command| (&command.node, &command.state)));
        all.filter(|(on, state)| *on == node && state.is_running())
            .count()
    }

    /// The run `id`, to stop it, or the refusal when it is not going.
    pub fn going_run_mut(&mut self, id: u64) -> Result<&mut Run, Refusal> {
        match self.runs.iter_mut().find(|run| run.id == id) {
            None => Refusal::err(Why::Missing, "That run is no longer in the list."),
            Some(run) if !run.state.is_running() => Refusal::err(
                Why::Conflict,
                format!("That run of {} had already ended.", run.job),
            ),
            Some(run) => Ok(run),
        }
    }

    /// The command `id`, to stop it, or the refusal when it is not going.
    pub fn going_command_mut(&mut self, id: u64) -> Result<&mut OneOff, Refusal> {
        match self.commands.iter_mut().find(|command| command.id == id) {
            None => Refusal::err(Why::Missing, "That command is no longer in the list."),
            Some(command) if !command.state.is_running() => {
                Refusal::err(Why::Conflict, "That command had already ended.")
            }
            Some(command) => Ok(command),
        }
    }

    /// Lets go of what belongs to an app that is not in `apps` any more.
    pub fn keep_apps(&mut self, apps: &[App]) {
        let known = |name: &str| apps.iter().any(|app| app.name == name);
        self.jobs.retain(|job| known(&job.app));
        self.runs.retain(|run| known(&run.app));
        self.commands.retain(|command| known(&command.app));
        self.deploy_setups.retain(|setup| known(&setup.app));
        self.upstreams.retain(|upstream| known(&upstream.app));
        self.older = self.older.take().filter(|older| known(&older.app));
    }

    /// Keeps the newest runs, every run that is going, and how each job
    /// last ended: the alert about a job that fails rests on it.
    pub fn trim_runs(&mut self) {
        if self.runs.len() <= Self::RUNS_KEPT {
            return;
        }
        let last: Vec<u64> = self
            .jobs
            .iter()
            .filter_map(|job| self.last_outcome(job))
            .map(|run| run.id)
            .collect();
        let mut ended = 0;
        self.runs.retain(|run| {
            if run.state.is_running() || last.contains(&run.id) {
                return true;
            }
            ended += 1;
            ended <= Self::RUNS_KEPT
        });
    }

    /// Keeps the newest commands, and every command that is going.
    pub fn trim_commands(&mut self) {
        let mut ended = 0;
        self.commands.retain(|command| {
            if command.state.is_running() {
                return true;
            }
            ended += 1;
            ended <= Self::COMMANDS_KEPT
        });
    }
}

fn no_job(app: &str, name: &str) -> Refusal {
    Refusal::new(
        Why::Missing,
        format!("{app} has no job called {name}. It may have been deleted."),
    )
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Cmd {
    /// Ask for lines further back than the server keeps at hand.
    LoadLogs {
        app: String,
        range: LogRange,
        search: String,
        /// The newest lines, or those before this place in an earlier
        /// answer.
        #[serde(default)]
        before: Option<Before>,
    },
    /// Ask for lines as a file: those that `filter` lets through, of the
    /// ones at hand or of everything written in `range`.
    ExportLogs {
        app: String,
        /// Only the newest so many.
        #[serde(default)]
        lines: Option<u32>,
        #[serde(default)]
        range: LogRange,
        #[serde(default)]
        filter: LogFilter,
        /// Lines written after this moment are left out.
        #[serde(default)]
        until: Option<Timestamp>,
    },
    /// Make a job, or change the one called `original`.
    SaveJob {
        app: String,
        original: Option<String>,
        spec: JobSpec,
    },
    PauseJob {
        app: String,
        job: String,
        paused: bool,
    },
    RunJob {
        app: String,
        job: String,
    },
    DeleteJob {
        app: String,
        job: String,
    },
    /// Stop a run of a job that is going.
    StopRun {
        id: u64,
    },
    /// Run a command once, in a fresh container of the live release.
    RunCommand {
        app: String,
        command: String,
    },
    StopCommand {
        id: u64,
    },
}

impl Describe for Cmd {
    fn describe(&self) -> Described {
        match self {
            Cmd::LoadLogs { app, range, .. } => {
                Described::new("read_logs", format!("{app}, {}", range.words())).reading()
            }
            Cmd::ExportLogs { app, range, .. } => {
                Described::new("export_logs", format!("{app}, {}", range.words())).reading()
            }
            Cmd::SaveJob { app, spec, .. } => {
                Described::new("save_job", format!("{app} / {}", spec.name))
            }
            Cmd::PauseJob { app, job, paused } => Described::new(
                if *paused { "pause_job" } else { "resume_job" },
                format!("{app} / {job}"),
            ),
            Cmd::RunJob { app, job } => Described::new("run_job", format!("{app} / {job}")),
            Cmd::DeleteJob { app, job } => {
                Described::new("delete_job", format!("{app} / {job}")).destructive()
            }
            Cmd::StopRun { id } => {
                Described::new("stop_job_run", format!("run {id}")).destructive()
            }
            Cmd::RunCommand { app, command } => {
                Described::new("run_command", format!("{app}: {command}"))
            }
            Cmd::StopCommand { id } => {
                Described::new("stop_command", format!("command {id}")).destructive()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::utc;

    fn spec() -> JobSpec {
        JobSpec {
            name: "nightly-export".to_owned(),
            command: "bin/export".to_owned(),
            cron: "0 3 * * *".to_owned(),
            zone: Zone::Faroe,
            overlap: Overlap::Skip,
            timeout_minutes: 30,
            retries: 1,
            alert: true,
            catch_up: true,
        }
    }

    #[test]
    fn no_range_is_longer_than_logs_are_kept() {
        let kept = u64::from(Data::default().log_days) * 86_400;
        assert!(LogRange::ALL.iter().all(|range| range.seconds() <= kept));
        let of_before: LogRange = serde_json::from_str("\"Month\"").unwrap();
        assert_eq!(of_before, LogRange::Fortnight, "saved by an earlier Havn");
    }

    #[test]
    fn a_job_says_what_is_wrong_part_by_part() {
        assert!(spec().problems().is_empty());
        let fields = |edit: fn(&mut JobSpec)| {
            let mut job = spec();
            edit(&mut job);
            job.problems()
                .into_iter()
                .map(|(field, _)| field)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            fields(|job| job.name = "Nightly Export".into()),
            vec![JobField::Name]
        );
        assert_eq!(fields(|job| job.name.clear()), vec![JobField::Name]);
        assert_eq!(
            fields(|job| job.command = "   ".into()),
            vec![JobField::Command]
        );
        assert_eq!(
            fields(|job| job.cron = "every night".into()),
            vec![JobField::Schedule]
        );
        assert_eq!(
            fields(|job| job.timeout_minutes = 0),
            vec![JobField::Timeout]
        );
        assert_eq!(
            fields(|job| job.timeout_minutes = 100_000),
            vec![JobField::Timeout]
        );
        assert_eq!(fields(|job| job.retries = 9), vec![JobField::Retries]);
    }

    #[test]
    fn a_job_that_comes_faster_than_it_may_take_is_warned_about() {
        let now = utc(2026, 12, 19, 15, 58, 0);
        assert_eq!(spec().warning(now), None);
        let mut hasty = spec();
        hasty.cron = "*/5 * * * *".to_owned();
        let warning = hasty.warning(now).unwrap();
        assert!(
            warning.contains("every 5 min") && warning.contains("up to 30 min"),
            "{warning}"
        );
        assert!(warning.contains("skipped"));
    }

    const NOW: Timestamp = Timestamp::from_millis(1_797_695_880_000);

    fn job(name: &str) -> Job {
        Job {
            app: "shop".to_owned(),
            spec: JobSpec {
                name: name.to_owned(),
                ..spec()
            },
            paused: false,
            by: "admin".to_owned(),
            changed: NOW,
            first_run: 1,
            next: None,
            served: None,
            owed: false,
            waiting: false,
        }
    }

    /// A run of `job` that failed.
    fn run(id: u64, job: &str) -> Run {
        Run {
            id,
            app: "shop".to_owned(),
            job: job.to_owned(),
            command: "exit 1".to_owned(),
            trigger: Trigger::Schedule,
            by: String::new(),
            started: NOW,
            ended: Some(NOW),
            state: RunState::Failed { exit: 1 },
            attempt: 1,
            node: "local".to_owned(),
            times: 1,
        }
    }

    #[test]
    fn a_job_made_again_leaves_the_runs_of_the_deleted_one_alone() {
        let export = ("shop", "export");
        let mut work = Data {
            jobs: vec![job("export")],
            runs: vec![run(1, "export")],
            ..Data::default()
        };
        let failed = work.runs[0].state.clone();
        assert!(work.happened_again(export, &failed, 2, NOW));
        assert_eq!((work.runs.len(), work.runs[0].times), (1, 3));
        assert!(!work.happened_again(export, &RunState::TimedOut, 1, NOW));
        assert!(work.last_outcome(&work.jobs[0]).is_some());

        work.jobs[0].first_run = 2;
        assert!(!work.happened_again(export, &failed, 1, NOW));
        assert!(work.last_outcome(&work.jobs[0]).is_none());
    }

    #[test]
    fn a_busy_job_does_not_push_out_how_another_last_ended() {
        let mut work = Data {
            jobs: vec![job("yearly"), job("busy")],
            ..Data::default()
        };
        let busy = 3..=Data::RUNS_KEPT as u64 + 3;
        work.runs = busy.rev().map(|id| run(id, "busy")).collect();
        work.runs.extend([run(2, "yearly"), run(1, "yearly")]);
        work.trim_runs();
        let kept: Vec<u64> = work.runs_of("shop", "yearly").map(|run| run.id).collect();
        assert_eq!(kept, [2], "what its alert rests on, and no more");
        // The newest run of the busy job is kept for that reason too.
        assert_eq!(work.runs.len(), Data::RUNS_KEPT + 2);
    }
}
