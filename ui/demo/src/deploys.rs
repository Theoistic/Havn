//! Deploys: a new release is started beside the old one, checked, given
//! the traffic, and only then is the old one stopped. A failure anywhere
//! before the traffic moves leaves the old release untouched.

use havn_ui_core::data::apps::{Release, ReleaseState};
use havn_ui_core::data::audit::{self, Via};
use havn_ui_core::data::cluster::{ContainerState, Node};
use havn_ui_core::data::deploys::scan::{PASSED, Scan, Scanning, passed};
use havn_ui_core::data::deploys::{
    Cmd, Deploy, DeployState, LogEntry, Needs, REPLACED_BY, Setup, Source, StepKind, StepProgress,
    brings_code, is_settings_only, release_command, repository_host, rollback_to, stop_first,
};
use havn_ui_core::data::{Outcome, Receipt, Refusal, Why};

use crate::World;

pub mod scan;

/// How a deploy goes. Set through [`crate::Scenario::NextDeploy`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Plan {
    #[default]
    Succeeds,
    BuildFails,
    SecretInImage,
    CriticalHole,
    /// The scanner cannot do its work.
    ScanFails,
    ReleaseCommandFails,
    HealthCheckFails,
    /// Stops after the build and the scan until a second admin approves.
    NeedsApproval,
}

impl Plan {
    pub const ALL: [Plan; 8] = [
        Self::Succeeds,
        Self::BuildFails,
        Self::SecretInImage,
        Self::CriticalHole,
        Self::ScanFails,
        Self::ReleaseCommandFails,
        Self::HealthCheckFails,
        Self::NeedsApproval,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Succeeds => "succeeds",
            Self::BuildFails => "fails to build",
            Self::SecretInImage => "has a secret in its image",
            Self::CriticalHole => "has a critical hole in its image",
            Self::ScanFails => "cannot be scanned",
            Self::ReleaseCommandFails => "fails in the release command",
            Self::HealthCheckFails => "fails its health check",
            Self::NeedsApproval => "waits for approval",
        }
    }
}

/// Seconds each step takes.
const fn duration(kind: StepKind) -> i64 {
    match kind {
        StepKind::Build => 8,
        StepKind::Scan => 2,
        StepKind::ReleaseCommand => 3,
        StepKind::Start => 4,
        StepKind::HealthCheck => 5,
        StepKind::SwitchTraffic => 4,
        StepKind::StopOld => 4,
    }
}

/// A release whose image a deploy runs again, so nothing is built.
#[derive(Clone, Copy)]
enum Earlier {
    /// One to go back to. No release command runs either.
    Release(u32),
    /// The one of this deploy, which the scan of its image stopped.
    Stopped(u32),
}

/// Starts a deploy of `app` and returns its number. `rollback_to` reuses
/// the image of an earlier release.
pub fn start(
    world: &mut World,
    app: &str,
    source: String,
    rollback_to: Option<u32>,
) -> Result<u32, Refusal> {
    begin(world, app, source, rollback_to.map(Earlier::Release))
}

fn begin(
    world: &mut World,
    app: &str,
    source: String,
    earlier: Option<Earlier>,
) -> Result<u32, Refusal> {
    let now = world.now();
    let by = world.actor.name.clone();

    // A change of settings alone reuses the image that is live: nothing is
    // built and the release command does not run again.
    let rollback_to = match earlier {
        Some(Earlier::Release(to)) => Some(to),
        _ => None,
    };
    let new_code = rollback_to.is_none() && brings_code(&source);
    let builds = earlier.is_none() && new_code && !source.starts_with("image");
    let known = world.app(app)?;
    world.data.volumes_are_whole(app)?;
    let again = match earlier {
        Some(Earlier::Release(to)) => Some(to),
        Some(Earlier::Stopped(id)) => Some(world.data.known_deploy(id)?.release),
        None if new_code => None,
        None => known.live,
    };
    let again = match again {
        Some(version) => Some(known.release(version).cloned().ok_or_else(|| {
            Refusal::new(
                Why::Missing,
                format!("{app} has no release v{version} to go back to."),
            )
        })?),
        None => None,
    };
    if builds {
        known.check_builder(&world.data.cluster)?;
    }

    let note = match (earlier, &again) {
        (Some(Earlier::Release(to)), Some(release)) => format!("Back to v{to}: {}", release.note),
        (Some(Earlier::Stopped(_)), Some(release)) => release.note.clone(),
        _ if new_code => "Deployed from the web UI".to_owned(),
        _ => "Settings changed".to_owned(),
    };
    let (scanning, changes) = match earlier {
        Some(Earlier::Stopped(id)) => (
            Scanning::accepted(&world.data, id, &by),
            world.data.known_deploy(id)?.changes.clone(),
        ),
        _ => (
            Scanning::of(&world.data.system, &source),
            changes(&source, rollback_to, known.live),
        ),
    };

    let found = world.app_mut(app)?;
    let version = found.next_version();
    let (image, scan) = match again {
        Some(release) => (release.image, release.scan),
        None => (format!("registry.havn.internal/{app}:v{version}"), None),
    };
    found.releases.insert(
        0,
        Release {
            version,
            image,
            source: source.clone(),
            by: by.clone(),
            at: now,
            note,
            state: ReleaseState::Pending,
            scan,
            image_removed: false,
        },
    );
    let from = found.live;

    // One deploy per app at a time, and none while something holds it back,
    // as a restore over its data does. A newer one waits its turn and takes the place of any
    // that was already waiting.
    let busy = world.data.active_deploy(app).is_some() || world.data.held_back(app).is_some();
    replace_queued(world, app);
    let ids = world.data.deploys.iter().map(|deploy| deploy.id);
    let id = ids.max().unwrap_or(0) + 1;
    let plan = if earlier.is_some() {
        Plan::Succeeds
    } else {
        std::mem::take(&mut world.plan)
    };
    world.deploy_plans.push((id, plan));
    let release_command = world.data.config.release_command(app, &source);
    let needs = Needs {
        build: builds,
        scan: scanning,
        new_code,
        release_command: !release_command.is_empty(),
        old: world.data.old_release(world.app(app)?),
    };
    world.data.deploys.insert(
        0,
        Deploy {
            id,
            app: app.to_owned(),
            release: version,
            from,
            changes,
            source,
            by,
            started: now,
            ended: None,
            state: if busy {
                DeployState::Queued
            } else {
                DeployState::Running
            },
            steps: needs.steps(),
            log: Vec::new(),
            traffic: 0,
            release_command,
        },
    );
    if !busy {
        advance(world, id);
    }
    Ok(id)
}

/// What a deploy of `source` changes, for its page.
fn changes(source: &str, rollback_to: Option<u32>, live: Option<u32>) -> Vec<String> {
    let lines = match rollback_to {
        Some(to) => [
            format!("Code and variables as they were in v{to}"),
            "The database is not touched".to_owned(),
        ],
        None if is_settings_only(source) => [
            live.map_or("Code: the same image".to_owned(), |live| {
                format!("Code: the same image as v{live}")
            }),
            "Settings: changed".to_owned(),
        ],
        None => [
            if source.starts_with("image") {
                format!("Code: the {source}")
            } else {
                "Code: the newest commit".to_owned()
            },
            "Variables: unchanged".to_owned(),
        ],
    };
    lines.to_vec()
}

/// Calls off the deploys of `app` that wait their turn, for a newer one.
fn replace_queued(world: &mut World, app: &str) {
    let now = world.now();
    let mut replaced = Vec::new();
    for deploy in &mut world.data.deploys {
        if deploy.app == app && deploy.state == DeployState::Queued {
            deploy.state = DeployState::Cancelled {
                by: REPLACED_BY.to_owned(),
            };
            deploy.ended = Some(now);
            deploy.skip_waiting();
            replaced.push((deploy.id, deploy.release));
        }
    }
    for (id, version) in replaced {
        release_failed(world, app, version);
        record_end(world, id);
    }
}

/// Writes down that deploy `id` failed, or was called off by Havn.
fn record_end(world: &mut World, id: u32) {
    let ended =
        deploy(world, id).and_then(|deploy| Some((deploy.on_record(), deploy.state.failure()?)));
    if let Some(((target, detail), why)) = ended {
        let result = audit::Result::Failed(why);
        world.audit_as("Havn", Via::Havn, "deploy", &target, result, &detail);
    }
}

/// The release that deploy `id` makes.
fn release_mut(world: &mut World, id: u32) -> Option<&mut Release> {
    let (app, version) = deploy(world, id).map(|d| (d.app.clone(), d.release))?;
    let releases = &mut world.app_mut(&app).ok()?.releases;
    releases.iter_mut().find(|r| r.version == version)
}

/// Release `version` of `app` never goes live.
fn release_failed(world: &mut World, app: &str, version: u32) {
    if let Ok(found) = world.app_mut(app)
        && let Some(release) = found.releases.iter_mut().find(|r| r.version == version)
    {
        release.state = ReleaseState::Failed;
    }
}

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    match command {
        Cmd::Start { app, source, .. } => {
            let work = &world.data.work;
            let setup = work.setup(&app);
            if setup.source == Source::GitPush && work.upstream(&app).nothing_pushed() {
                return Err(Refusal::new(Why::Missing, setup.nothing_pushed()));
            }
            let id = start(world, &app, source, None)?;
            let approval = world.deploy_plans.contains(&(id, Plan::NeedsApproval));
            let note = world.data.known_deploy(id)?.begun(approval);
            Ok(Receipt::deploy(note, id))
        }
        Cmd::Cancel { id } => {
            let deploy = world.data.known_deploy(id)?;
            deploy.check_cancel()?;
            let (line, note) = (deploy.cancelled_line(), deploy.cancelled_note());
            let by = world.actor.name.clone();
            abandon(world, id, DeployState::Cancelled { by }, &line);
            Ok(Receipt::note(note))
        }
        Cmd::Approve { id } => {
            let deploy = world.data.known_deploy(id)?;
            deploy.check_waiting()?;
            if deploy.by == world.actor.name {
                return Err(Refusal::new(
                    Why::Refused,
                    "You started this deploy, so someone else has to approve it.",
                ));
            }
            approve(world, id, &world.actor.name.clone());
            Ok(Receipt::note(format!(
                "Deploy {id} approved. It carries on."
            )))
        }
        Cmd::Deny { id } => {
            world.data.known_deploy(id)?.check_waiting()?;
            let by = world.actor.name.clone();
            abandon(
                world,
                id,
                DeployState::Denied { by },
                "Denied. The release that was live is untouched.",
            );
            Ok(Receipt::note(format!(
                "Deploy {id} denied. Nothing changed."
            )))
        }
        Cmd::Retry { id } => {
            let deploy = world.data.known_deploy(id)?;
            world.data.may_run_again(deploy)?;
            let (app, source) = (deploy.app.clone(), deploy.source.clone());
            // Running a rollback again is a rollback again, not a build.
            let to = rollback_to(&source);
            let again = start(world, &app, source, to)?;
            let approval = world.deploy_plans.contains(&(again, Plan::NeedsApproval));
            let deploy = world.data.known_deploy(again)?;
            let note = match to {
                Some(to) => deploy.rolling_back(to),
                None => deploy.begun(approval),
            };
            Ok(Receipt::deploy(note, again))
        }
        Cmd::Anyway { id } => {
            let deploy = world.data.known_deploy(id)?;
            let reason = world.data.check_anyway(deploy)?;
            let (app, source) = (deploy.app.clone(), deploy.source.clone());
            let again = begin(world, &app, source, Some(Earlier::Stopped(id)))?;
            let detail = passed(&world.actor.name, id, &reason);
            log(world, again, StepKind::Scan, &detail, false);
            let target = format!("{app}, deploy {again}");
            world.audit(PASSED, &target, audit::Result::Succeeded, &detail);
            let note = world.data.known_deploy(again)?.begun(false);
            Ok(Receipt::deploy(note, again))
        }
        Cmd::Configure { setup } => configure(world, setup),
        Cmd::SetToken { app, token } => {
            world.app(&app)?;
            let kept = !token.trim().is_empty();
            world.data.work.upstream_mut(&app).token = kept;
            Ok(Receipt::note(if kept {
                format!(
                    "Kept. Havn reads the repository of {app} with it from the next deploy; it is never shown again."
                )
            } else {
                format!(
                    "Forgotten. Havn reads the repository of {app} without a token from now on."
                )
            }))
        }
        Cmd::NewHook { app } => new_hook(world, &app),
        Cmd::RemoveHook { app } => {
            world.app(&app)?;
            if world.data.work.upstream_mut(&app).hook.take().is_none() {
                return Err(Refusal::new(
                    Why::Missing,
                    format!("{app} has no deploy hook."),
                ));
            }
            Ok(Receipt::note(format!(
                "The deploy hook of {app} is removed. Its address no longer deploys anything."
            )))
        }
    }
}

fn configure(world: &mut World, setup: Setup) -> Outcome {
    world.app(&setup.app)?;
    if let Some((_, problem)) = setup.problems().into_iter().next() {
        return Err(Refusal::new(Why::Invalid, problem));
    }
    let before = world.data.work.setup(&setup.app);
    if (before.source, &before.branch) != (setup.source, &setup.branch) {
        pushed(world, &setup.app, None);
    }
    let work = &mut world.data.work;
    // A token is only for the server it was given for.
    let forgotten = repository_host(&before.repository) != repository_host(&setup.repository)
        && std::mem::take(&mut work.upstream_mut(&setup.app).token);
    work.deploy_setups.retain(|known| known.app != setup.app);
    work.deploy_setups.push(setup);
    Ok(Receipt::note(if forgotten {
        "Saved. It applies from the next deploy. The repository's token was for another server, so it was removed. Give one for this server if the repository is private."
    } else {
        "Saved. It applies from the next deploy."
    }))
}

/// The newest commit pushed to the branch of `app` is `head`.
pub fn pushed(world: &mut World, app: &str, head: Option<String>) {
    let now = world.now();
    let upstream = world.data.work.upstream_mut(app);
    upstream.head = head;
    upstream.looked = Some(now);
}

fn new_hook(world: &mut World, app: &str) -> Outcome {
    world.app(app)?;
    let now = world.now();
    let earlier = world.data.work.upstream_mut(app).hook.replace(now);
    let note = format!(
        "A new deploy hook for {app} is made. Copy its address now: it is shown this once.{}",
        if earlier.is_some() {
            " The earlier address stops working."
        } else {
            ""
        }
    );
    // The simulation hands out an address that leads nowhere.
    let address = format!(
        "{}/api/hooks/deploy/{:016x}",
        world.data.system.installation.url,
        now.as_millis()
    );
    Ok(Receipt::handing(note, address))
}

pub(crate) fn approve(world: &mut World, id: u32, by: &str) {
    if let Some(deploy) = deploy_mut(world, id) {
        deploy.state = DeployState::Running;
    }
    // Approved once is approved: the deploy does not stop to ask again.
    for (deploy, plan) in &mut world.deploy_plans {
        if *deploy == id {
            *plan = Plan::Succeeds;
        }
    }
    log(
        world,
        id,
        StepKind::Build,
        &format!("{by} approved it."),
        false,
    );
    advance(world, id);
}

fn deploy(world: &World, id: u32) -> Option<&Deploy> {
    world.data.deploys.iter().find(|deploy| deploy.id == id)
}

fn deploy_mut(world: &mut World, id: u32) -> Option<&mut Deploy> {
    world.data.deploys.iter_mut().find(|deploy| deploy.id == id)
}

fn log(world: &mut World, id: u32, step: StepKind, text: &str, is_error: bool) {
    let at = world.now();
    if let Some(deploy) = deploy_mut(world, id) {
        deploy.log.push(LogEntry {
            at,
            step,
            text: text.to_owned(),
            is_error,
        });
    }
}

fn plan_of(world: &World, id: u32) -> Plan {
    world
        .deploy_plans
        .iter()
        .find(|(deploy, _)| *deploy == id)
        .map_or(Plan::Succeeds, |(_, plan)| *plan)
}

/// Stops the new containers and marks the deploy and its release as over.
fn abandon(world: &mut World, id: u32, state: DeployState, line: &str) {
    let now = world.now();
    let Some(deploy) = deploy_mut(world, id) else {
        return;
    };
    let (app, release) = (deploy.app.clone(), deploy.release);
    let reached = deploy.current().map_or(StepKind::Start, |step| step.kind);
    for step in &mut deploy.steps {
        if step.progress == StepProgress::Running {
            step.progress = if matches!(state, DeployState::Failed { .. }) {
                StepProgress::Failed
            } else {
                StepProgress::Skipped
            };
            step.ended = Some(now);
            step.detail = line.to_owned();
        }
    }
    deploy.skip_waiting();
    deploy.state = state;
    deploy.ended = Some(now);
    deploy.traffic = 0;
    log(world, id, reached, line, true);
    world.stop_containers(&app, |c| c.release == release);
    release_failed(world, &app, release);
    crate::config::release_ended(world, &app);
}

fn fail(world: &mut World, id: u32, reason: String) {
    let state = DeployState::Failed {
        reason: reason.clone(),
    };
    abandon(world, id, state, &reason);
    let stopped = deploy(world, id).filter(|deploy| deploy.stopped_old());
    if let Some(old) = stopped.and_then(|deploy| deploy.from) {
        let line = stop_first::starts_again(old);
        log(world, id, StepKind::StopOld, &line, false);
    }
    record_end(world, id);
}

/// Begins the next step that is waiting, or finishes the deploy.
fn advance(world: &mut World, id: u32) {
    let Some(deploy) = deploy(world, id) else {
        return;
    };
    let mut steps = deploy.steps.iter();
    let next = steps.find(|step| step.progress == StepProgress::Waiting);
    match next.map(|step| step.kind) {
        None => finish_deploy(world, id),
        // The pause for a second admin comes once it is known what the image
        // is and what is in it, and before anything touches the database or
        // the traffic.
        Some(kind)
            if !matches!(kind, StepKind::Build | StepKind::Scan)
                && plan_of(world, id) == Plan::NeedsApproval =>
        {
            wait_for_approval(world, id);
        }
        // The release command changes the database for good. Before it runs,
        // make sure the new containers will have somewhere to go.
        Some(StepKind::ReleaseCommand) => match no_room(world, id) {
            Some(reason) => fail_before_start(world, id, release_command::NO_ROOM, reason),
            None => begin_step(world, id, StepKind::ReleaseCommand),
        },
        // Nor does the old release stop for a new one that cannot start.
        Some(StepKind::StopOld) if deploy.is_yet_to_stop_old() => match no_room(world, id) {
            Some(reason) => fail_before_start(world, id, stop_first::NO_ROOM, reason),
            None => begin_step(world, id, StepKind::StopOld),
        },
        // Those of an earlier deploy may still have the app's files.
        Some(StepKind::Start) if crate::apps::is_locked(world, &deploy.app) => {}
        Some(kind) => begin_step(world, id, kind),
    }
}

fn wait_for_approval(world: &mut World, id: u32) {
    if let Some(deploy) = deploy_mut(world, id) {
        deploy.state = DeployState::WaitingForApproval;
    }
    let line = "Waiting for a second admin to approve.";
    log(world, id, StepKind::Build, line, false);
}

/// Deploy `id` fails for `reason` before the step that starts containers:
/// there is no room for them. `when` says when that was looked at.
fn fail_before_start(world: &mut World, id: u32, when: &str, reason: String) {
    let now = world.now();
    if let Some(step) = deploy_mut(world, id).and_then(|deploy| deploy.step_mut(StepKind::Start)) {
        step.progress = StepProgress::Failed;
        step.started = Some(now);
        step.ended = Some(now);
        when.clone_into(&mut step.detail);
    }
    fail(world, id, reason);
}

/// No step is left: the release is live.
fn finish_deploy(world: &mut World, id: u32) {
    let now = world.now();
    let Some(deploy) = deploy_mut(world, id) else {
        return;
    };
    deploy.state = DeployState::Succeeded;
    deploy.ended = Some(now);
    deploy.traffic = 100;
    let (app, release) = (deploy.app.clone(), deploy.release);
    // A first deploy has no traffic to move: it is live once healthy.
    go_live(world, &app, release);
    let line = format!("v{release} is live.");
    log(world, id, StepKind::StopOld, &line, false);
}

fn begin_step(world: &mut World, id: u32, kind: StepKind) {
    let now = world.now();
    let Some(deploy) = deploy_mut(world, id) else {
        return;
    };
    let command = deploy.release_command.clone();
    if let Some(step) = deploy.step_mut(kind) {
        step.progress = StepProgress::Running;
        step.started = Some(now);
        if kind == StepKind::ReleaseCommand {
            step.detail.clone_from(&command);
        }
    }
    let (app, release) = (deploy.app.clone(), deploy.release);
    let line = match kind {
        StepKind::Build => return begin_build(world, id, &app),
        StepKind::Start => return start_containers(world, id, &app, release),
        StepKind::Scan => scan::begins(world, id),
        StepKind::ReleaseCommand => release_command::begins(&command),
        StepKind::HealthCheck => {
            let path = world.data.config.get(&app).health.path;
            format!("Asking each new container for {path}.")
        }
        StepKind::SwitchTraffic => "Moving requests to the new containers.".to_owned(),
        StepKind::StopOld => {
            let first = deploy.stops_first();
            let old = world.stop_containers(&app, |c| c.release != release);
            if first {
                stop_first::stopping(old)
            } else {
                format!("Stopping {old} old containers once their requests are done.")
            }
        }
    };
    log(world, id, kind, &line, false);
}

/// Builds on the first server that can, or fails the deploy when none of
/// those reports.
fn begin_build(world: &mut World, id: u32, app: &str) {
    let windows = world.app(app).is_ok_and(|found| found.windows);
    let nodes = &world.data.cluster.nodes;
    let builders: Vec<&Node> = nodes
        .iter()
        .filter(|node| node.builds && node.os.is_windows() == windows)
        .collect();
    if let Some(node) = builders.iter().find(|node| node.state.is_reporting()) {
        let line = format!(
            "Building the image from the newest commit, on {}.",
            node.name
        );
        return log(world, id, StepKind::Build, &line, false);
    }
    let names: Vec<&str> = builders.iter().map(|node| node.name.as_str()).collect();
    let reason = format!(
        "No server that can build is reporting ({}). Nothing was built.",
        names.join(", ")
    );
    fail(world, id, reason);
}

/// Starts every container of `release`, or none and fails the deploy when no
/// server has room for one of them.
fn start_containers(world: &mut World, id: u32, app: &str, release: u32) {
    let Ok(found) = world.app(app).cloned() else {
        return;
    };
    let placed = match world.data.place_all(&found) {
        Ok(placed) => placed,
        Err(reason) => return fail(world, id, reason),
    };
    for (process, node) in placed {
        let container = world.start_container(app, process, release, &node);
        let line = format!("Started {container} on {node}.");
        log(world, id, StepKind::Start, &line, false);
    }
}

fn go_live(world: &mut World, app: &str, release: u32) {
    if let Ok(found) = world.app_mut(app) {
        found.live = Some(release);
        // Deploying a stopped app starts it, once there is something new to
        // run: a deploy that fails leaves it stopped.
        found.stopped = false;
        for entry in &mut found.releases {
            if entry.version == release {
                entry.state = ReleaseState::Live;
            } else if entry.state == ReleaseState::Live {
                entry.state = ReleaseState::Superseded;
            }
        }
    }
}

/// Why the deploy's containers would have nowhere to run, if that is so.
fn no_room(world: &World, id: u32) -> Option<String> {
    let deploy = deploy(world, id)?;
    let app = world.data.app(&deploy.app)?;
    let placed = if deploy.is_yet_to_stop_old() {
        world.data.place_all_instead(app)
    } else {
        world.data.place_all(app)
    };
    placed.err()
}

/// What a step says while it runs, by the second it is said at.
fn chatter(kind: StepKind, elapsed: i64) -> Option<&'static str> {
    match (kind, elapsed) {
        (StepKind::Build, 2) => Some("Step 3/9: COPY package.json package-lock.json ./"),
        (StepKind::Build, 4) => Some("Step 5/9: RUN npm ci (from cache)"),
        (StepKind::Build, 6) => Some("Step 8/9: RUN npm run build"),
        (StepKind::ReleaseCommand, 1) => Some("== 20261219 AddWaitlist: migrating"),
        (StepKind::ReleaseCommand, 2) => Some("== 20261219 AddWaitlist: migrated (0.41 s)"),
        (StepKind::HealthCheck, 2) => {
            Some("Waiting for every new container to answer 200 three times in a row.")
        }
        _ => None,
    }
}

/// How step `kind` of deploy `id` ends badly, if it does: as planned, or
/// because the server under a new container went silent.
fn failure(world: &World, id: u32, kind: StepKind) -> Option<String> {
    let planned = match (kind, plan_of(world, id)) {
        (StepKind::Build, Plan::BuildFails) => {
            "The build failed: npm ERR! missing script \"build\" (exit 1)."
        }
        (StepKind::ReleaseCommand, Plan::ReleaseCommandFails) => {
            return Some(release_command::exited(1));
        }
        (StepKind::HealthCheck, Plan::HealthCheckFails) => {
            let path = world.data.config.get(&deploy(world, id)?.app).health.path;
            return Some(format!(
                "The new containers did not become healthy: GET {path} was answered with 503."
            ));
        }
        (StepKind::HealthCheck, _) => {
            return deploy(world, id)?.unreachable(&world.data.cluster);
        }
        _ => return None,
    };
    Some(planned.to_owned())
}

/// The step that is running has had its time: it ends, well or badly.
fn finish(world: &mut World, id: u32, kind: StepKind) {
    let failure = match kind {
        StepKind::Scan => scan::ends(world, id),
        _ => failure(world, id, kind),
    };
    if let Some(reason) = failure {
        return fail(world, id, reason);
    }
    let now = world.now();
    let scanned = world.data.scan_of(id).map(Scan::summary);
    let Some(deploy) = deploy_mut(world, id) else {
        return;
    };
    let (app, release) = (deploy.app.clone(), deploy.release);
    if let Some(step) = deploy.step_mut(kind) {
        step.progress = StepProgress::Done;
        step.ended = Some(now);
        step.detail = match kind {
            StepKind::Build => "Image built and pushed".to_owned(),
            StepKind::Scan => scanned.unwrap_or_default(),
            StepKind::ReleaseCommand => "Release command finished".to_owned(),
            StepKind::Start => "All new containers started".to_owned(),
            StepKind::HealthCheck => "Every new container answers".to_owned(),
            StepKind::SwitchTraffic => "All requests go to the new release".to_owned(),
            StepKind::StopOld => "Old containers are gone".to_owned(),
        };
    }
    match kind {
        StepKind::HealthCheck => {
            for container in &mut world.data.cluster.containers {
                if container.app == app
                    && container.release == release
                    && container.state == ContainerState::Starting
                {
                    container.state = ContainerState::Running;
                    container.since = now;
                }
            }
        }
        StepKind::SwitchTraffic => {
            deploy.traffic = 100;
            go_live(world, &app, release);
        }
        _ => {}
    }
    advance(world, id);
}

pub fn tick(world: &mut World) {
    let active = world.data.deploys.iter().filter(|d| d.state.is_active());
    let ids: Vec<u32> = active.map(|deploy| deploy.id).collect();
    for id in ids {
        match deploy(world, id).map(|deploy| &deploy.state) {
            Some(DeployState::Queued) => take_turn(world, id),
            Some(DeployState::Running) => carry_on(world, id),
            _ => {}
        }
    }
}

/// Deploy `id`, which waits its turn, begins once none of its app is under
/// way any more and nothing holds the app back, as a restore over its data
/// does.
fn take_turn(world: &mut World, id: u32) {
    let Some(app) = deploy(world, id).map(|deploy| deploy.app.clone()) else {
        return;
    };
    let ahead = world.data.active_deploy(&app);
    if ahead.is_some_and(|ahead| ahead.state != DeployState::Queued)
        || world.data.held_back(&app).is_some()
    {
        return;
    }
    // The release it builds on is whatever is live now. It may have been
    // asked for while nothing was.
    let Ok(found) = world.app(&app) else {
        return;
    };
    let (live, old) = (found.live, world.data.old_release(found));
    let Some(source) = deploy(world, id).map(|deploy| deploy.source.clone()) else {
        return;
    };
    let release_command = world.data.config.release_command(&app, &source);
    if let Some(deploy) = deploy_mut(world, id) {
        let build = deploy.step(StepKind::Build);
        let needs = Needs {
            build: build.is_some_and(|step| step.progress != StepProgress::Skipped),
            scan: Scanning::as_asked(deploy),
            new_code: brings_code(&source),
            release_command: !release_command.is_empty(),
            old,
        };
        deploy.steps = needs.steps();
        deploy.release_command = release_command;
        deploy.state = DeployState::Running;
        deploy.from = live;
    }
    advance(world, id);
}

/// One second of the step that deploy `id` is in.
fn carry_on(world: &mut World, id: u32) {
    let now = world.now();
    let Some(deploy) = deploy_mut(world, id) else {
        return;
    };
    let Some((kind, started)) = deploy.current().map(|step| (step.kind, step.started)) else {
        return advance(world, id);
    };
    let app = deploy.app.clone();
    let elapsed = started.map_or(0, |started| now.duration_since(started).as_secs() as i64);
    if kind == StepKind::SwitchTraffic {
        deploy.traffic = (elapsed * 100 / duration(kind)).clamp(0, 99) as u8;
    }
    if let Some(line) = chatter(kind, elapsed) {
        log(world, id, kind, line, false);
    }
    // The new release starts next, and needs the files.
    let locked = kind == StepKind::StopOld && crate::apps::is_locked(world, &app);
    if elapsed >= duration(kind) && !locked {
        finish(world, id, kind);
    }
}
