//! Deploys: how an app's code arrives ([`Setup`]), and a deploy as it
//! runs: its steps, its outcome, its log.

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

use super::cluster::{Cluster, ContainerState};
use super::{Describe, Described, Refusal, Why};

pub mod release_command;
pub mod scan;
pub mod stop_first;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StepKind {
    Build,
    /// Looks for secrets and known holes in the image, while a rule asks.
    Scan,
    /// The command that runs once before the release goes live: migrations.
    ReleaseCommand,
    Start,
    HealthCheck,
    SwitchTraffic,
    StopOld,
}

impl StepKind {
    pub const ALL: [StepKind; 7] = [
        Self::Build,
        Self::Scan,
        Self::ReleaseCommand,
        Self::Start,
        Self::HealthCheck,
        Self::SwitchTraffic,
        Self::StopOld,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Build => "Build the image",
            Self::Scan => "Scan the image",
            Self::ReleaseCommand => "Run the release command",
            Self::Start => "Start the new containers",
            Self::HealthCheck => "Wait for them to be healthy",
            Self::SwitchTraffic => "Move traffic over",
            Self::StopOld => "Stop the old containers",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StepProgress {
    Waiting,
    Running,
    Done,
    Failed,
    /// Not needed for this deploy, or never reached.
    Skipped,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Step {
    pub kind: StepKind,
    pub progress: StepProgress,
    pub started: Option<Timestamp>,
    pub ended: Option<Timestamp>,
    /// What happened, in a line.
    pub detail: String,
}

/// The version a release or a deploy from `source` went back to, if it was
/// a rollback.
pub fn rollback_to(source: &str) -> Option<u32> {
    source.strip_prefix("rollback to v")?.parse().ok()
}

/// The source of a deploy that only makes the containers anew.
pub const RESTART: &str = "restart of the live image";

/// Whether a deploy from `source` changes settings alone and runs the image
/// that is live.
pub fn is_settings_only(source: &str) -> bool {
    source == RESTART || source.starts_with("config:")
}

/// Whether a deploy from `source` brings code that has not been live: the
/// ones the release command runs for.
pub fn brings_code(source: &str) -> bool {
    rollback_to(source).is_none() && !is_settings_only(source)
}

/// What a deploy goes through, which decides the steps it skips.
#[derive(Clone, Debug)]
pub struct Needs {
    /// Its image is built here.
    pub build: bool,
    pub scan: scan::Scanning,
    /// It brings new code ([`brings_code`]).
    pub new_code: bool,
    /// The app has a release command.
    pub release_command: bool,
    /// What there is of the release before it.
    pub old: Old,
}

/// What a deploy finds of the release before it, and when that stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Old {
    /// Nothing of it runs.
    None,
    /// It serves until the new release has all the requests.
    StopsLast,
    /// It stops before the new release starts ([`stop_first`]).
    StopsFirst,
}

impl Needs {
    /// The steps of the deploy, none begun, with those skipped that it does
    /// not need: the traffic and the old release when nothing of one runs.
    /// There is a step for the scan only while a rule asks for one.
    pub fn steps(self) -> Vec<Step> {
        const NOT_NEEDED: &str = "Not needed for this deploy";
        let step = |kind| {
            let skipped = match kind {
                StepKind::Build => (!self.build).then_some(NOT_NEEDED),
                StepKind::Scan => match &self.scan {
                    scan::Scanning::Skipped(why) => Some(why.as_str()),
                    scan::Scanning::Off | scan::Scanning::Needed => None,
                },
                StepKind::ReleaseCommand if !self.new_code => Some(NOT_NEEDED),
                StepKind::ReleaseCommand => {
                    (!self.release_command).then_some(release_command::NOT_SET)
                }
                StepKind::SwitchTraffic => match self.old {
                    Old::None => Some(NOT_NEEDED),
                    Old::StopsLast => None,
                    Old::StopsFirst => Some(stop_first::NO_TRAFFIC),
                },
                StepKind::StopOld => (self.old == Old::None).then_some(NOT_NEEDED),
                StepKind::Start | StepKind::HealthCheck => None,
            };
            Step {
                kind,
                progress: match skipped {
                    Some(_) => StepProgress::Skipped,
                    None => StepProgress::Waiting,
                },
                started: None,
                ended: None,
                detail: skipped.unwrap_or_default().to_owned(),
            }
        };
        let order = match self.old {
            Old::None | Old::StopsLast => StepKind::ALL,
            Old::StopsFirst => stop_first::ORDER,
        };
        order
            .into_iter()
            .filter(|kind| *kind != StepKind::Scan || self.scan != scan::Scanning::Off)
            .map(step)
            .collect()
    }
}

/// Who a waiting deploy was cancelled by when a newer one took its place.
pub const REPLACED_BY: &str = "a newer deploy";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeployState {
    /// Behind another deploy of the same app.
    Queued,
    Running,
    /// A rule wants a second admin to say yes.
    WaitingForApproval,
    Succeeded,
    /// The release before it still serves, or starts again if this deploy
    /// had stopped it ([`Deploy::stopped_old`]).
    Failed {
        reason: String,
    },
    Cancelled {
        by: String,
    },
    /// A second admin said no. Nothing that was live changed.
    Denied {
        by: String,
    },
}

impl DeployState {
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Running | Self::WaitingForApproval
        )
    }

    /// Why the release did not go live, once it is certain that it will not.
    pub fn failure(&self) -> Option<String> {
        match self {
            Self::Failed { reason } => Some(reason.clone()),
            Self::Cancelled { by } => Some(format!("It was cancelled by {by}.")),
            Self::Denied { by } => Some(format!("It was denied by {by}.")),
            Self::Queued | Self::Running | Self::WaitingForApproval | Self::Succeeded => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogEntry {
    pub at: Timestamp,
    pub step: StepKind,
    pub text: String,
    pub is_error: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Deploy {
    /// Counts up per installation.
    pub id: u32,
    pub app: String,
    /// The version this deploy makes.
    pub release: u32,
    /// The version that serves while it runs.
    pub from: Option<u32>,
    /// `git main 4f2c1a9`, `rollback to v13`, `image ghcr.io/…`,
    /// `config: LOG_LEVEL`, `restart of the live image`.
    pub source: String,
    pub by: String,
    pub started: Timestamp,
    pub ended: Option<Timestamp>,
    pub state: DeployState,
    pub steps: Vec<Step>,
    pub log: Vec<LogEntry>,
    /// Share of requests the new release receives, 0 to 100.
    pub traffic: u8,
    /// What changes with this release, a line each.
    pub changes: Vec<String>,
    /// The release command it runs: the one that was set when it began, or
    /// nothing. A change of the setting is for the deploys after it.
    #[serde(default)]
    pub release_command: String,
}

impl Deploy {
    /// What it is about and the detail, in the audit entry for a deploy that
    /// failed or that Havn called off. The entry of whoever started it says
    /// only that it began.
    pub fn on_record(&self) -> (String, String) {
        (
            format!("{}, deploy {}", self.app, self.id),
            format!("Started by {}: {}", self.by, self.source),
        )
    }

    pub fn step(&self, kind: StepKind) -> Option<&Step> {
        self.steps.iter().find(|step| step.kind == kind)
    }

    pub fn step_mut(&mut self, kind: StepKind) -> Option<&mut Step> {
        self.steps.iter_mut().find(|step| step.kind == kind)
    }

    /// Its steps that wait are not reached any more: it ends before them.
    pub fn skip_waiting(&mut self) {
        for step in &mut self.steps {
            if step.progress == StepProgress::Waiting {
                step.progress = StepProgress::Skipped;
                step.detail = "Not reached".to_owned();
            }
        }
    }

    /// What is said to whoever asked for it. `approval`: a rule wants a
    /// second admin to approve it first, now or once its image is built.
    pub fn begun(&self, approval: bool) -> String {
        let (id, app) = (self.id, &self.app);
        let started = match self.state {
            DeployState::WaitingForApproval => {
                return format!("Deploy {id} of {app} waits for a second admin to approve it.");
            }
            DeployState::Queued => "waits its turn",
            _ => "started",
        };
        if approval {
            format!(
                "Deploy {id} of {app} {started}. It waits for a second admin to approve it before anything goes live."
            )
        } else {
            format!("Deploy {id} of {app} {started}.")
        }
    }

    /// What is said to whoever rolled its app back to release `to` with it.
    pub fn rolling_back(&self, to: u32) -> String {
        let (id, app) = (self.id, &self.app);
        if self.state == DeployState::Queued {
            format!("Deploy {id} takes {app} back to v{to}. It waits its turn.")
        } else {
            format!("Rolling {app} back to v{to} as deploy {id}.")
        }
    }

    /// Whether its release command ran, if only partly. What that changed
    /// stays changed, however the deploy ends. The step runs from when a
    /// container is asked for, and has a start from when the command began.
    pub fn release_command_ran(&self) -> bool {
        self.step(StepKind::ReleaseCommand)
            .is_some_and(|step| step.started.is_some())
    }

    /// The last line of its log when a person calls it off.
    pub fn cancelled_line(&self) -> String {
        let live = if self.stopped_old() {
            "Cancelled. The release that was live starts again."
        } else {
            "Cancelled. The release that was live is untouched."
        };
        if self.release_command_ran() {
            format!(
                "{live} The release command had begun. {}",
                release_command::CANNOT_UNDO
            )
        } else {
            live.to_owned()
        }
    }

    /// What the person who calls it off is told.
    pub fn cancelled_note(&self) -> String {
        let id = self.id;
        match (self.stopped_old(), self.release_command_ran()) {
            (false, false) => format!("Deploy {id} cancelled. Nothing that was live changed."),
            (true, false) => {
                format!("Deploy {id} cancelled. The release that was live starts again.")
            }
            (stopped, true) => format!(
                "Deploy {id} cancelled. The release that was live {}, but the release command had begun. {}",
                if stopped {
                    "starts again"
                } else {
                    "is untouched"
                },
                release_command::CANNOT_UNDO
            ),
        }
    }

    /// Refuses to cancel it once it has ended or has all the traffic.
    pub fn check_cancel(&self) -> Result<(), Refusal> {
        self.check_active()?;
        if self.traffic >= 100 {
            return Refusal::err(
                Why::Conflict,
                "The new release already has all the traffic. Roll back instead of cancelling.",
            );
        }
        Ok(())
    }

    /// Refuses a yes or a no from a second admin unless it waits for one.
    pub fn check_waiting(&self) -> Result<(), Refusal> {
        self.check_active()?;
        if self.state != DeployState::WaitingForApproval {
            return Refusal::err(
                Why::Conflict,
                format!("Deploy {} is not waiting for approval.", self.id),
            );
        }
        Ok(())
    }

    fn check_active(&self) -> Result<(), Refusal> {
        if !self.state.is_active() {
            return Refusal::err(
                Why::Conflict,
                format!("Deploy {} has already finished.", self.id),
            );
        }
        Ok(())
    }

    /// Refuses to run it again unless it did not go through and still can.
    pub fn check_again(&self) -> Result<(), Refusal> {
        if self.state.is_active() || self.state == DeployState::Succeeded {
            return Refusal::err(
                Why::Conflict,
                format!(
                    "Deploy {} did not fail, so there is nothing to run again.",
                    self.id
                ),
            );
        }
        match self.not_again() {
            Some(why) => Refusal::err(Why::Refused, why),
            None => Ok(()),
        }
    }

    /// Why its new containers cannot be judged although nothing went wrong:
    /// a server under them stopped reporting.
    pub fn unreachable(&self, cluster: &Cluster) -> Option<String> {
        let mut silent: Vec<&str> = cluster
            .of_app(&self.app)
            .filter(|c| c.release == self.release && c.state == ContainerState::Unknown)
            .map(|c| c.node.as_str())
            .collect();
        silent.sort_unstable();
        silent.dedup();
        (!silent.is_empty()).then(|| {
            format!(
                "The new containers on {} cannot be checked: it stopped reporting during the deploy.",
                silent.join(" and ")
            )
        })
    }

    /// Why it cannot be run again after it did not go through: the settings
    /// it was to release were taken back out of it when it ended.
    pub fn not_again(&self) -> Option<&'static str> {
        let settings = self.source.strip_prefix("config: ")?;
        // The sources of `ProcessChange`; what else there is are variables.
        let of = |kind: &str| settings.starts_with(kind);
        Some(if of("limits of ") {
            "The limits are back to what they were. Change them again under Scaling and health."
        } else if of("command of ") || of("process ") {
            "The processes are back to what they were. Change them again under Scaling and health."
        } else {
            "What is still wanted of its changes is pending again. Release it under Variables."
        })
    }

    /// The lines of its log from after `until`, for whoever prints it as it
    /// grows. By time, not by count: a long log loses lines from its middle.
    pub fn said_since(&self, until: Option<Timestamp>) -> impl Iterator<Item = &LogEntry> {
        self.log.iter().filter(move |line| Some(line.at) > until)
    }

    /// The step that is running or has failed.
    pub fn current(&self) -> Option<&Step> {
        self.steps
            .iter()
            .find(|step| matches!(step.progress, StepProgress::Running | StepProgress::Failed))
    }
}

/// Where an app's code comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Source {
    /// `git push havn main` from a developer's machine or a CI job.
    GitPush,
    /// A Git repository Havn fetches over HTTPS and builds from its
    /// Dockerfile.
    #[serde(alias = "Provider")]
    Repository,
    /// An image built somewhere else.
    Image,
    /// A compose file in the repository.
    Compose,
}

impl Source {
    pub const ALL: [Source; 4] = [Self::GitPush, Self::Repository, Self::Image, Self::Compose];

    pub const fn label(self) -> &'static str {
        match self {
            Self::GitPush => "Push to Havn",
            Self::Repository => "Git repository",
            Self::Image => "Image",
            Self::Compose => "Compose file",
        }
    }

    /// Whether Havn builds an image for this source itself.
    pub const fn builds(self) -> bool {
        !matches!(self, Self::Image)
    }

    /// Whether that build is of a Dockerfile in a folder of a repository,
    /// which the setup names.
    pub const fn has_dockerfile(self) -> bool {
        matches!(self, Self::GitPush | Self::Repository)
    }
}

/// A part of a [`Setup`] that a person fills in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SetupField {
    Branch,
    Repository,
    Dockerfile,
    Context,
    Image,
    ComposeFile,
}

/// How an app is deployed: where its code comes from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Setup {
    pub app: String,
    pub source: Source,
    /// The branch (or, for a repository, the tag) that is deployed, for
    /// the Git sources and compose.
    pub branch: String,
    /// `https://github.com/acme/booking-api`, for a repository.
    pub repository: String,
    /// Deploy each new commit of the branch by itself, for a repository.
    pub on_push: bool,
    /// The Dockerfile's path inside the build folder, for the Git sources.
    #[serde(default = "default_dockerfile")]
    pub dockerfile: String,
    /// The folder inside the repository the build starts from, for the Git
    /// sources; empty for the top.
    #[serde(default)]
    pub context: String,
    /// `ghcr.io/acme/booking-api:4.2`, for an image.
    pub image: String,
    /// The compose file's path in the repository.
    pub compose_file: String,
}

fn default_dockerfile() -> String {
    "Dockerfile".to_owned()
}

/// A path inside a repository: relative, without `..`, without spaces.
fn path_problem(path: &str) -> bool {
    path.starts_with('/')
        || path.starts_with('\\')
        || path.split(['/', '\\']).any(|part| part == "..")
        || path.chars().any(char::is_whitespace)
}

/// What Git refuses in the name of a branch (`git check-ref-format`).
fn branch_problem(branch: &str) -> bool {
    let refused = |c: char| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c);
    branch.starts_with('-')
        || branch.ends_with('.')
        || branch.contains("..")
        || branch.contains("@{")
        || branch.contains(refused)
        || branch
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
}

impl Setup {
    /// What an app has until someone changes it: `git push` of `main`.
    pub fn new(app: impl Into<String>) -> Self {
        Self {
            app: app.into(),
            source: Source::GitPush,
            branch: "main".to_owned(),
            repository: String::new(),
            on_push: true,
            dockerfile: default_dockerfile(),
            context: String::new(),
            image: String::new(),
            compose_file: "compose.yaml".to_owned(),
        }
    }

    /// What is wrong with the parts the chosen source uses, if anything.
    /// Parts of the other sources are kept as typed and not judged.
    pub fn problems(&self) -> Vec<(SetupField, String)> {
        let mut found = Vec::new();
        let spaced = |value: &str| value.contains(char::is_whitespace);
        if matches!(
            self.source,
            Source::GitPush | Source::Repository | Source::Compose
        ) {
            let branch = self.branch.as_str();
            if branch.is_empty() {
                found.push((
                    SetupField::Branch,
                    "Say which branch is deployed.".to_owned(),
                ));
            } else if branch_problem(branch) || branch.len() > 100 {
                found.push((
                    SetupField::Branch,
                    "That is not a branch name Git accepts. Give one such as main or release/2."
                        .to_owned(),
                ));
            }
        }
        if self.source == Source::Repository
            && let Some(problem) = repository_problem(&self.repository)
        {
            found.push((SetupField::Repository, problem.to_owned()));
        }
        if self.source.has_dockerfile() {
            let dockerfile = self.dockerfile.as_str();
            if dockerfile.is_empty() {
                found.push((
                    SetupField::Dockerfile,
                    "Say where the Dockerfile is, such as Dockerfile.".to_owned(),
                ));
            } else if path_problem(dockerfile) || dockerfile.ends_with('/') {
                found.push((
                    SetupField::Dockerfile,
                    "Give its path inside the build folder, such as docker/web.Dockerfile."
                        .to_owned(),
                ));
            }
            if path_problem(&self.context) {
                found.push((
                    SetupField::Context,
                    "Give a folder inside the repository, such as services/web, or leave it empty for the top.".to_owned(),
                ));
            }
        }
        if self.source == Source::Image {
            let image = self.image.as_str();
            if image.is_empty() {
                found.push((
                    SetupField::Image,
                    "Say which image, such as ghcr.io/acme/booking-api:4.2.".to_owned(),
                ));
            } else if spaced(image)
                || image.starts_with('-')
                || image.contains("://")
                || image_name(image).chars().any(|c| c.is_ascii_uppercase())
            {
                found.push((
                    SetupField::Image,
                    "An image name is lower case with no spaces and no https://, such as ghcr.io/acme/booking-api:4.2.".to_owned(),
                ));
            }
        }
        if self.source == Source::Compose {
            let file = self.compose_file.as_str();
            if file.is_empty() {
                found.push((
                    SetupField::ComposeFile,
                    "Say where the compose file is in the repository.".to_owned(),
                ));
            } else if file.starts_with('/') || file.contains("..") || spaced(file) {
                found.push((
                    SetupField::ComposeFile,
                    "Give its path inside the repository, such as deploy/compose.yaml.".to_owned(),
                ));
            } else if !(file.ends_with(".yaml") || file.ends_with(".yml")) {
                found.push((
                    SetupField::ComposeFile,
                    "A compose file ends in .yaml or .yml.".to_owned(),
                ));
            }
        }
        found
    }

    /// The build folder as Git names it, whichever way it was typed: `web`
    /// for `./web/`, and nothing for `.`, the top.
    pub fn build_folder(&self) -> String {
        let parts = self.context.split('/');
        let parts: Vec<_> = parts.filter(|part| !matches!(*part, "" | ".")).collect();
        parts.join("/")
    }

    /// What to send, in this order, so that its app is deployed this way,
    /// when `known` is how it is set up now: the deploy, and the new set-up
    /// if it differs. An image is deployed first, so that one a rule refuses
    /// leaves the app set up as it was. A build goes by the set-up, which
    /// has to be saved before it. Refused when something is wrong with it.
    pub fn to_deploy(self, known: &Self) -> Result<Vec<Cmd>, Refusal> {
        if let Some((_, problem)) = self.problems().into_iter().next() {
            return Refusal::err(Why::Invalid, problem);
        }
        let start = Cmd::Start {
            app: self.app.clone(),
            source: self.source_line(),
            // A freeze is the web UI's to override, with a person's name.
            anyway: false,
        };
        let first = self.source.builds();
        let configure = (self != *known).then_some(Cmd::Configure { setup: self });
        Ok(match configure {
            None => vec![start],
            Some(configure) if first => vec![configure, start],
            Some(configure) => vec![start, configure],
        })
    }

    /// Something worth a second thought that does not stop a deploy.
    pub fn warning(&self) -> Option<String> {
        if self.source != Source::Image || self.image.is_empty() || self.image.contains('@') {
            return None;
        }
        let tag = self
            .image
            .rsplit('/')
            .next()
            .and_then(|name| name.split_once(':'))
            .map(|(_, tag)| tag);
        match tag {
            None | Some("latest") => Some(
                "This tag moves. A new deploy can pull different contents. Use a digest to select an exact image."
                    .to_owned(),
            ),
            Some(_) => None,
        }
    }

    /// Why there is nothing to deploy while its branch was never pushed.
    pub fn nothing_pushed(&self) -> String {
        format!(
            "Nothing was pushed to {} yet, so there is nothing to deploy. A git push of it deploys it.",
            self.branch
        )
    }

    /// The source as a deploy records it: `git main`, `image ghcr.io/…`,
    /// `git https://github.com/acme/shop main`. A deploy that builds a
    /// commit adds it once it knows it.
    pub fn source_line(&self) -> String {
        match self.source {
            Source::GitPush => format!("git {}", self.branch),
            Source::Repository => format!("git {} {}", self.repository, self.branch),
            Source::Image => format!("image {}", self.image),
            Source::Compose => format!("compose {}@{}", self.compose_file, self.branch),
        }
    }
}

/// Why nothing can be pushed to a Havn without git.
pub const NO_GIT: &str = "Havn cannot build from code: git is not installed on its server. Install git there and start Havn again, or deploy an image.";

/// What to say about the password that `git push` asks for.
pub fn push_password(app: &str) -> String {
    format!("git asks for a password: a token that may deploy {app}.")
}

/// What to run on one's own machine to push `branch` to the repository at
/// `address` ([`super::Capabilities::push_address`]).
pub fn push_commands(address: &str, branch: &str) -> String {
    format!("git remote add havn {address}\ngit push havn {branch}")
}

/// The server a repository's address names, with its port if it has one:
/// `github.com`. A token for a repository is for this server alone.
pub fn repository_host(repository: &str) -> &str {
    let rest = repository.strip_prefix("https://").unwrap_or(repository);
    rest.split('/').next().unwrap_or_default()
}

/// What is wrong with a repository's address, if anything. The token for
/// a private one is given apart and kept locked, so an address with a
/// user or password in it is refused: it would be shown to everyone.
pub fn repository_problem(repository: &str) -> Option<&'static str> {
    if repository.is_empty() {
        return Some("Say which repository, such as https://github.com/acme/booking-api.");
    }
    let Some(rest) = repository.strip_prefix("https://") else {
        return Some("Give its HTTPS address, such as https://github.com/acme/booking-api.");
    };
    let host = repository_host(repository);
    if host.contains('@') {
        return Some(
            "Leave the user and token out of the address. Give the token under \"Private repository\", where it is kept locked.",
        );
    }
    let parts = rest.split('/').filter(|part| !part.is_empty()).count();
    if repository.chars().any(char::is_whitespace)
        || repository.contains(['?', '#'])
        || host.is_empty()
        || parts < 3
    {
        return Some(
            "Write it as https://host/owner/name, such as https://github.com/acme/booking-api.",
        );
    }
    None
}

/// What Havn holds for an app's repository beside its [`Setup`]. Kept by
/// the server; no command carries it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Upstream {
    pub app: String,
    /// An access token is kept for a private repository. It is never
    /// shown again.
    pub token: bool,
    /// When the deploy hook was made. Its address was shown once, then.
    pub hook: Option<Timestamp>,
    /// The commit the branch pointed at when Havn last looked, and when.
    /// For code pushed to Havn: the newest that was pushed.
    pub head: Option<String>,
    pub looked: Option<Timestamp>,
    /// Why the last look at the branch failed, if it did.
    pub trouble: Option<String>,
    /// Why the newest commit was not deployed by itself, until the next
    /// deploy.
    #[serde(default)]
    pub held: Option<Held>,
}

/// What kept Havn from deploying a new commit by itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Held {
    /// It came in a freeze window, and is deployed when that ends.
    Freeze,
    /// The deploy was refused, in these words. It is not tried again.
    Refused(String),
}

impl Upstream {
    /// Whether an app whose code is pushed to Havn has nothing to deploy:
    /// Havn looked, and its branch was never pushed.
    pub fn nothing_pushed(&self) -> bool {
        self.looked.is_some() && self.head.is_none() && self.trouble.is_none()
    }
}

/// The part of a commit id people are shown: `4f2c1a9`.
pub fn short_commit(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}

/// An image reference without its tag or digest: `ghcr.io/acme/shop`.
fn image_name(image: &str) -> &str {
    let image = image.split('@').next().unwrap_or(image);
    match image.rfind(':') {
        // A colon before the last slash is a port, not a tag.
        Some(colon) if !image[colon..].contains('/') => &image[..colon],
        _ => image,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Cmd {
    /// Deploy the newest code or image of `app`.
    Start {
        app: String,
        source: String,
        /// Deploy although a freeze window applies. Only a person in the
        /// web UI may; it is written to the audit log with their name.
        #[serde(default)]
        anyway: bool,
    },
    Cancel {
        id: u32,
    },
    Approve {
        id: u32,
    },
    Deny {
        id: u32,
    },
    /// Run a failed or cancelled deploy again.
    Retry {
        id: u32,
    },
    /// Deploy the image of a deploy that its scan stopped, whatever was found
    /// in it. Only a person in the web UI may; it is written to the audit log
    /// with their name.
    Anyway {
        id: u32,
    },
    /// Change where an app's code comes from. Nothing is deployed by it.
    Configure {
        setup: Setup,
    },
    /// Keeps the token Havn reads a private repository with, or forgets
    /// it when `token` is empty. It is never shown again.
    SetToken {
        app: String,
        token: String,
    },
    /// Makes a deploy hook for `app`: a secret address that deploys the
    /// app's source whenever something posts to it. The address comes back
    /// once, as the receipt's value; an earlier one stops working.
    NewHook {
        app: String,
    },
    /// The deploy hook stops working.
    RemoveHook {
        app: String,
    },
}

impl Describe for Cmd {
    fn describe(&self) -> Described {
        match self {
            Cmd::Start {
                app,
                source,
                anyway,
            } => Described::new(
                "deploy",
                if *anyway {
                    format!("{app}, {source}, deploy anyway")
                } else {
                    format!("{app}, {source}")
                },
            ),
            Cmd::Cancel { id } => Described::new("cancel_deploy", format!("deploy {id}")),
            Cmd::Approve { id } => Described::new("approve_deploy", format!("deploy {id}")),
            Cmd::Deny { id } => Described::new("deny_deploy", format!("deploy {id}")),
            Cmd::Retry { id } => Described::new("retry_deploy", format!("deploy {id}")),
            Cmd::Anyway { id } => Described::new("deploy_anyway", format!("deploy {id}")),
            Cmd::Configure { setup } => Described::new(
                "configure_deploy",
                format!("{}, {}", setup.app, setup.source_line()),
            ),
            // The token itself is never written down.
            Cmd::SetToken { app, token } => Described::new(
                "set_repository_token",
                if token.is_empty() {
                    format!("{app}, forgotten")
                } else {
                    format!("{app}, kept")
                },
            ),
            Cmd::NewHook { app } => Described::new("new_deploy_hook", app.clone()),
            Cmd::RemoveHook { app } => Described::new("remove_deploy_hook", app.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(source: Source, edit: impl FnOnce(&mut Setup)) -> Setup {
        let mut setup = Setup::new("shop");
        setup.source = source;
        edit(&mut setup);
        setup
    }

    #[test]
    fn a_fresh_setup_is_git_push_of_main_and_has_no_problems() {
        let setup = Setup::new("shop");
        assert!(setup.problems().is_empty());
        assert_eq!(setup.source_line(), "git main");
    }

    #[test]
    fn only_the_parts_the_source_uses_are_judged() {
        // An empty image is fine while the source is Git.
        assert!(
            with(Source::GitPush, |s| s.image.clear())
                .problems()
                .is_empty()
        );
        let image = with(Source::Image, |s| s.branch.clear());
        assert_eq!(image.problems().len(), 1);
        assert_eq!(image.problems()[0].0, SetupField::Image);
    }

    #[test]
    fn each_part_says_what_is_wrong_with_it() {
        let field = |setup: Setup| setup.problems().first().map(|(field, _)| *field);
        assert_eq!(
            field(with(Source::GitPush, |s| s.branch = "my branch".into())),
            Some(SetupField::Branch)
        );
        for refused in [
            "",
            "-x",
            "a..b",
            "a~b",
            "a^b",
            "feature:x",
            "a?",
            "a*",
            "a[b",
            "a\\b",
            "a\u{7f}",
            "/a",
            "a/",
            "a//b",
            ".a",
            "a/.b",
            "a.",
            "a.lock",
            "a.lock/b",
            "a@{b",
        ] {
            let found = field(with(Source::GitPush, |s| s.branch = refused.into()));
            assert_eq!(found, Some(SetupField::Branch), "{refused:?}");
        }
        for good in ["main", "release/2.1", "fix-#12", "marin@home", "a.locked"] {
            let found = field(with(Source::GitPush, |s| s.branch = good.into()));
            assert_eq!(found, None, "{good}");
        }
        assert_eq!(
            field(with(Source::Repository, |s| s.repository =
                "github.com/acme/shop".into())),
            Some(SetupField::Repository)
        );
        assert_eq!(
            field(with(Source::Repository, |s| s.repository =
                "https://github.com/acme".into())),
            Some(SetupField::Repository)
        );
        assert_eq!(
            field(with(Source::Repository, |s| s.repository =
                "https://bot:ghp_s3cret@github.com/acme/shop".into())),
            Some(SetupField::Repository),
            "a token never goes into the address, which everyone sees"
        );
        let repository = |edit: fn(&mut Setup)| {
            field(with(Source::Repository, |s| {
                s.repository = "https://github.com/acme/shop".into();
                edit(s);
            }))
        };
        assert_eq!(repository(|_| {}), None);
        assert_eq!(
            repository(|s| s.dockerfile.clear()),
            Some(SetupField::Dockerfile)
        );
        assert_eq!(
            repository(|s| s.dockerfile = "../Dockerfile".into()),
            Some(SetupField::Dockerfile)
        );
        assert_eq!(
            repository(|s| s.context = "/srv".into()),
            Some(SetupField::Context)
        );
        assert_eq!(repository(|s| s.context = "services/web".into()), None);
        assert_eq!(
            field(with(Source::GitPush, |s| s.dockerfile.clear())),
            Some(SetupField::Dockerfile),
            "what is pushed is built from a Dockerfile too"
        );
        assert_eq!(
            field(with(Source::Image, |s| s.image = "Ghcr.io/Acme/Shop:1".into())),
            Some(SetupField::Image)
        );
        assert_eq!(
            field(with(Source::Image, |s| s.image = "ghcr.io/acme/shop:1".into())),
            None
        );
        assert_eq!(
            field(with(Source::Image, |s| s.image =
                "registry.local:5000/shop:RC1".into())),
            None
        );
        assert_eq!(
            field(with(Source::Compose, |s| s.compose_file =
                "../compose.yaml".into())),
            Some(SetupField::ComposeFile)
        );
        assert_eq!(
            field(with(Source::Compose, |s| s.compose_file = "compose.json".into())),
            Some(SetupField::ComposeFile)
        );
    }

    #[test]
    fn a_build_folder_is_the_same_however_it_is_typed() {
        for (typed, folder) in [
            ("", ""),
            (".", ""),
            ("./", ""),
            ("services/web", "services/web"),
            ("./web", "web"),
            ("web/.", "web"),
            ("services//web/", "services/web"),
            (".config", ".config"),
        ] {
            let setup = with(Source::GitPush, |s| s.context = typed.into());
            assert!(setup.problems().is_empty(), "{typed}");
            assert_eq!(setup.build_folder(), folder, "{typed}");
        }
    }

    #[test]
    fn a_repository_deploy_records_its_address_and_branch() {
        let setup = with(Source::Repository, |s| {
            s.repository = "https://github.com/acme/shop".into();
        });
        assert_eq!(setup.source_line(), "git https://github.com/acme/shop main");
        assert_eq!(short_commit("4f2c1a9e0b"), "4f2c1a9");
    }

    #[test]
    fn a_deploy_saves_the_set_up_only_when_it_is_new_and_before_a_build() {
        let known = with(Source::Image, |s| s.image = "ghcr.io/acme/shop:1".into());
        let start = |image: &str| Cmd::Start {
            app: known.app.clone(),
            source: format!("image {image}"),
            anyway: false,
        };
        assert_eq!(
            known.clone().to_deploy(&known),
            Ok(vec![start("ghcr.io/acme/shop:1")])
        );
        let newer = with(Source::Image, |s| s.image = "ghcr.io/acme/shop:2".into());
        assert_eq!(
            newer.clone().to_deploy(&known),
            Ok(vec![
                start("ghcr.io/acme/shop:2"),
                Cmd::Configure {
                    setup: newer.clone()
                },
            ]),
            "an image that is refused leaves the set-up alone"
        );
        let built = with(Source::Repository, |s| {
            s.repository = "https://github.com/acme/shop".into();
        });
        let sent = built.clone().to_deploy(&known).unwrap();
        assert_eq!(sent[0], Cmd::Configure { setup: built });
        assert!(matches!(sent[1], Cmd::Start { .. }));
        let nothing = with(Source::Image, |_| {});
        assert!(nothing.to_deploy(&known).is_err());
    }

    #[test]
    fn an_app_is_pushed_to_its_own_address() {
        let mut here = crate::data::Capabilities::default();
        assert_eq!(here.push_address("shop"), None);
        here.pushes = Some("https://havn.example.com/git".into());
        assert_eq!(
            push_commands(&here.push_address("shop").unwrap(), "main"),
            "git remote add havn https://shop@havn.example.com/git/shop.git\ngit push havn main"
        );
    }

    #[test]
    fn a_repository_is_on_the_server_its_address_names() {
        assert_eq!(
            repository_host("https://github.com/acme/shop"),
            "github.com"
        );
        assert_eq!(
            repository_host("https://git.acme.io:8443/a/b"),
            "git.acme.io:8443"
        );
        assert_eq!(repository_host(""), "");
    }

    #[test]
    fn a_token_is_never_described() {
        let described = Cmd::SetToken {
            app: "shop".into(),
            token: "ghp_s3cret".into(),
        }
        .describe();
        assert!(!described.target.contains("s3cret"));
    }

    #[test]
    fn a_tag_that_moves_is_warned_about_and_a_pinned_one_is_not() {
        let warns = |image: &str| {
            with(Source::Image, |s| s.image = image.into())
                .warning()
                .is_some()
        };
        assert!(warns("ghcr.io/acme/shop"));
        assert!(warns("ghcr.io/acme/shop:latest"));
        assert!(warns("registry.local:5000/shop"));
        assert!(!warns("ghcr.io/acme/shop:4.2"));
        assert!(!warns("ghcr.io/acme/shop@sha256:abc"));
        assert!(!warns(""));
    }
}
