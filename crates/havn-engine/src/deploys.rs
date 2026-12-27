//! Deploys: a new release is started beside the old one, checked, given
//! the traffic, and only then is the old one stopped. A failure anywhere
//! before the traffic moves leaves the old release untouched.
//!
//! An app can have the old release stopped before the new one starts
//! (`AppConfig::stop_first`). Whether there is room for the new one is then
//! known before the old one stops, and after a failure `apps.rs` starts the
//! old one again, as it does whenever containers of the live release are
//! missing.
//!
//! Ported from `ui/demo/src/deploys.rs`, whose steps, refusals and log
//! lines are the specification. What differs, because it is real:
//!
//! - images, and Git repositories and code pushed to Havn, whose image the
//!   container engine builds in the Build step (`builds.rs`); compose files
//!   are refused;
//! - while a rule asks for it, the image is scanned for secrets and known
//!   holes before anything of it runs, in a step of its own (`scan.rs`); a
//!   person in the web UI can deploy an image that this stopped anyway;
//! - the release command runs in a container of the new release
//!   ([`release_command`]);
//! - a step ends when the runtime says so, not after a set time: "start"
//!   when every new container runs, "health" when every one has been up
//!   (and passing its own health check, if it has one) for
//!   [`HEALTHY_FOR_SECS`], "stop old" when the old containers are gone;
//! - with the reverse proxy on, the traffic moves a fifth at a time, one
//!   step a second, by weights in the routing table (`routes.rs`); without
//!   it the step is skipped and the release is live once healthy;
//! - the rules under Rules are checked when a deploy is asked for, before
//!   anything is pulled (`rules.rs`): an image from an unlisted registry
//!   and a deploy during a freeze window are refused, unless a person in
//!   the web UI chose "Deploy anyway", which the audit log records; with
//!   the second-admin rule on, a deploy waits after the build and the scan
//!   until someone other than its starter approves it, and agents never can.
//!   A rollback, and a restart that takes a new database address or key to
//!   an app, run what was let through before: neither freeze nor second
//!   admin holds them up.

use havn_runtime_api::ImageRef;
use havn_types::HealthState;
use havn_ui_contract::data::apps::{App, Release, ReleaseState, Restart};
use havn_ui_contract::data::audit::{self, Via};
use havn_ui_contract::data::cluster::{Container, ContainerState};
use havn_ui_contract::data::config::Variable;
use havn_ui_contract::data::deploys::scan::{self, Scan, Scanning};
use havn_ui_contract::data::deploys::{
    Cmd, Deploy, DeployState, LogEntry, Needs, REPLACED_BY, RESTART, StepKind, StepProgress,
    brings_code, is_settings_only, rollback_to, short_commit, stop_first,
};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};

use crate::identity;
use crate::rules;
use crate::world::{Actor, Place, World, bring_back};

mod logs;
mod release_command;

use logs::{drop_old_logs, hidden};
pub(crate) use logs::{log, write};
pub(crate) use release_command::{
    ended as release_command_ended, held as release_command_held,
    started as release_command_started,
};

/// How long every new container must stay up before the release is called
/// healthy.
pub const HEALTHY_FOR_SECS: i64 = 5;
/// How long the new containers get to become healthy.
pub const HEALTH_TIMEOUT_SECS: i64 = 120;
/// How long the new containers get to start, image pull included.
pub const START_TIMEOUT_SECS: i64 = 600;
/// How long a build gets, fetching the repository included.
pub const BUILD_TIMEOUT_SECS: i64 = 1_800;
/// How long old containers may take to go, beyond their grace.
pub const STOP_OLD_EXTRA_SECS: i64 = 300;

/// How much of the traffic moves to the new release each second while the
/// proxy switches it.
pub const TRAFFIC_STEP_PERCENT: u8 = 20;
/// The traffic step's detail when no proxy is in front of the apps.
const NO_PROXY: &str = "No proxy: the new containers are reachable as soon as they are healthy";

/// What `source` asks to deploy: the image of `image …`.
fn image_of_source(source: &str) -> Option<&str> {
    source.strip_prefix("image ").map(str::trim)
}

/// A release whose image a deploy runs again.
#[derive(Clone, Copy)]
enum Earlier {
    /// One to go back to.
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
    let earlier = rollback_to.map(Earlier::Release);
    begin(world, app, source, earlier, false)
}

/// [`start`], during a freeze window too when `anyway` and the rules let
/// the person asking do that.
fn begin(
    world: &mut World,
    app: &str,
    source: String,
    earlier: Option<Earlier>,
    anyway: bool,
) -> Result<u32, Refusal> {
    let now = world.now();
    let by = world.actor.name.clone();

    // A deploy of new code that is not an image is built from the app's
    // repository; its image is known once it is built.
    let rollback_to = match earlier {
        Some(Earlier::Release(version)) => Some(version),
        _ => None,
    };
    let new_code = rollback_to.is_none() && brings_code(&source);
    let built = earlier.is_none() && new_code && image_of_source(&source).is_none();
    let source = if built {
        crate::builds::check(world, app)?.source_line()
    } else {
        source
    };
    world.data.volumes_are_whole(app)?;
    let again = runs_again(world, app, &source, earlier)?;
    let (image, scan) = match again {
        Some(release) => (release.image.clone(), release.scan.clone()),
        None => (
            image_of_source(&source).unwrap_or_default().to_owned(),
            None,
        ),
    };
    let note = match (earlier, again) {
        (Some(Earlier::Release(to)), Some(release)) => {
            format!("Back to v{to}: {}", release.note)
        }
        (Some(Earlier::Stopped(_)), Some(release)) => release.note.clone(),
        _ if is_settings_only(&source) => "Settings changed".to_owned(),
        _ => format!("Deployed from the {}", world.actor.via.label()),
    };
    if !built && let Err(error) = ImageRef::parse(&image) {
        return Err(Refusal::new(Why::Invalid, error.to_string()));
    }
    let checked = (!built).then_some(image.as_str());
    let kind = if rollback_to.is_some() || source == RESTART {
        rules::Release::Again
    } else if is_settings_only(&source) {
        rules::Release::Settings
    } else {
        rules::Release::New
    };
    let passed = rules::check(world, checked, kind, anyway)?;
    if built {
        // The newest commit goes with this one.
        world.data.work.upstream_mut(app).held = None;
    }
    let scanning = match earlier {
        Some(Earlier::Stopped(id)) => Scanning::accepted(&world.data, id, &by),
        _ => Scanning::of(&world.data.system, &source),
    };

    let found = world.app_mut(app)?;
    let version = found.next_version();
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
    let release_command = world.data.config.release_command(app, &source);
    let needs = Needs {
        build: built,
        scan: scanning,
        new_code,
        release_command: !release_command.is_empty(),
        old: world.data.old_release(world.app(app)?),
    };
    let changes = match earlier {
        Some(Earlier::Stopped(id)) => world.data.known_deploy(id)?.changes.clone(),
        _ => changes(&source, rollback_to, from),
    };
    let id = world.next_deploy;
    world.next_deploy += 1;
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
            log: passed
                .lines
                .iter()
                .map(|line| LogEntry {
                    at: now,
                    step: StepKind::Build,
                    text: line.clone(),
                    is_error: false,
                })
                .collect(),
            traffic: 0,
            release_command,
        },
    );
    if passed.approval {
        world.system.needs_approval.insert(id);
    }
    if let Some(detail) = &passed.overrode {
        world.audit(
            "deploy_during_freeze",
            &format!("{app}, deploy {id}"),
            audit::Result::Succeeded,
            detail,
        );
    }
    if !busy {
        advance(world, id);
    }
    Ok(id)
}

/// What a deploy of `source` changes, for its page.
fn changes(source: &str, rollback_to: Option<u32>, live: Option<u32>) -> Vec<String> {
    match rollback_to {
        Some(to) => vec![
            format!("Code and variables as they were in v{to}"),
            "The database is not touched".to_owned(),
        ],
        None if is_settings_only(source) => vec![
            live.map_or("Code: the same image".to_owned(), |live| {
                format!("Code: the same image as v{live}")
            }),
            "Settings: changed".to_owned(),
        ],
        None => vec![format!("Code: the {source}")],
    }
}

/// The release whose image a deploy of `source` to `app` runs again: the
/// `earlier` one, or the live one for settings alone. None for new code.
fn runs_again<'a>(
    world: &'a World,
    app: &str,
    source: &str,
    earlier: Option<Earlier>,
) -> Result<Option<&'a Release>, Refusal> {
    let found = world.app(app)?;
    let version = match earlier {
        Some(Earlier::Release(to)) => to,
        Some(Earlier::Stopped(id)) => world.data.known_deploy(id)?.release,
        None if is_settings_only(source) => {
            let live = found.live_release().ok_or_else(|| {
                Refusal::new(
                    Why::Refused,
                    format!("{app} has no live release to release new settings with."),
                )
            })?;
            return Ok(Some(live));
        }
        None => return Ok(None),
    };
    match found.release(version) {
        Some(release) if release.image.is_empty() => Err(Refusal::new(
            Why::Refused,
            format!("v{version} was never built, so there is nothing to run."),
        )),
        Some(release) => Ok(Some(release)),
        None => Err(Refusal::new(
            Why::Missing,
            format!("{app} has no release v{version}."),
        )),
    }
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
        world.system.needs_approval.remove(&id);
        if let Some(release) = world.release_mut(app, version) {
            release.state = ReleaseState::Failed;
        }
        record_end(world, id);
    }
}

/// Carries on counting after the deploys in a loaded state: one kept by an
/// earlier Havn does not say which number is next.
pub(crate) fn resume_numbers(world: &mut World) {
    let deploys = world.data.deploys.iter().map(|deploy| deploy.id);
    let given = deploys
        .chain(world.system.needs_approval.iter().copied())
        .max()
        .unwrap_or(0);
    world.next_deploy = world.next_deploy.max(given + 1);
}

/// The deploys of `app` go with it, and what they waited for.
pub(crate) fn forget(world: &mut World, app: &str) {
    let needs_approval = &mut world.system.needs_approval;
    world.data.deploys.retain(|deploy| {
        let stays = deploy.app != app;
        if !stays {
            needs_approval.remove(&deploy.id);
        }
        stays
    });
}

/// Gives `app` the variables `wanted` in place of the managed ones named in
/// `owned`, and restarts it with them. `change` says why, on the release.
pub(crate) fn restart_with(
    world: &mut World,
    app: &str,
    owned: &[impl AsRef<str>],
    wanted: Vec<Variable>,
    change: &str,
) -> Restart {
    crate::config::set_managed(world, app, owned, wanted);
    restart(world, app, change)
}

/// Deploys the live image of `app` again, so that new containers start with
/// settings that changed, such as the address of a linked database: the
/// containers that run keep the environment they were made with.
fn restart(world: &mut World, app: &str, change: &str) -> Restart {
    let runs = world.app(app).is_ok_and(App::runs);
    if let Some(deploy) = world.data.active_deploy(app)
        // One that never ran takes the settings up when that begins.
        && (runs || deploy.state != DeployState::Queued)
    {
        // Its containers may be made already, and which image is live once
        // it ends is not known.
        world
            .restart_after_deploy
            .insert(app.to_owned(), change.to_owned());
        return Restart::AfterDeploy;
    }
    if !runs {
        return Restart::NotRunning;
    }
    let id = match start(world, app, RESTART.to_owned(), None) {
        Ok(id) => id,
        Err(refusal) => {
            tracing::warn!(app, change, reason = %refusal.message, "could not restart an app with its new settings");
            return Restart::Refused(refusal.message);
        }
    };
    if let Some(deploy) = world.deploy_mut(id) {
        deploy.changes = vec![change.to_owned()];
        let version = deploy.release;
        if let Some(release) = world.release_mut(app, version) {
            change.clone_into(&mut release.note);
        }
    }
    Restart::Started
}

/// Restarts the apps whose restart waited for a deploy that has ended by
/// now. Runs after the settings have taken in how that deploy ended, since
/// the new containers start with what they say.
pub fn restart_waiting(world: &mut World) {
    if !world.seen.any() {
        return;
    }
    let due: Vec<String> = world
        .restart_after_deploy
        .keys()
        .filter(|app| world.data.active_deploy(app).is_none())
        .cloned()
        .collect();
    for app in due {
        let Some(change) = world.restart_after_deploy.remove(&app) else {
            continue;
        };
        // Whoever asked is gone, so the audit log says it.
        if let Restart::Refused(why) = restart(world, &app, &change) {
            world.audit("restart_app", &app, audit::Result::Failed(why), &change);
        }
    }
}

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    match command {
        Cmd::Start {
            app,
            source,
            anyway,
        } => {
            let id = begin(world, &app, source, None, anyway)?;
            let approval = world.system.needs_approval.contains(&id);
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
            if world.actor.via == Via::Agent {
                return Err(Refusal::new(
                    Why::Refused,
                    "Agents can never approve a deploy. A person has to.",
                ));
            }
            if deploy.by == world.actor.name {
                return Err(Refusal::new(
                    Why::Refused,
                    "You started this deploy, so someone else has to approve it.",
                ));
            }
            // Approved once is approved: the deploy does not stop to ask again.
            world.system.needs_approval.remove(&id);
            if let Some(deploy) = world.deploy_mut(id) {
                deploy.state = DeployState::Running;
            }
            let line = format!("{} approved it.", world.actor.name);
            log(world, id, StepKind::Build, &line, false);
            advance(world, id);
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
            // Running a rollback again is a rollback again.
            let to = rollback_to(&source);
            let again = start(world, &app, source, to)?;
            let approval = world.system.needs_approval.contains(&again);
            let deploy = world.data.known_deploy(again)?;
            let note = match to {
                Some(to) => deploy.rolling_back(to),
                None => deploy.begun(approval),
            };
            Ok(Receipt::deploy(note, again))
        }
        Cmd::Anyway { id } => {
            rules::person_decides(world)?;
            let deploy = world.data.known_deploy(id)?;
            let reason = world.data.check_anyway(deploy)?;
            let (app, source) = (deploy.app.clone(), deploy.source.clone());
            let again = begin(world, &app, source, Some(Earlier::Stopped(id)), true)?;
            let detail = scan::passed(&world.actor.name, id, &reason);
            log(world, again, StepKind::Scan, &detail, false);
            world.audit(
                scan::PASSED,
                &format!("{app}, deploy {again}"),
                audit::Result::Succeeded,
                &detail,
            );
            let approval = world.system.needs_approval.contains(&again);
            let note = world.data.known_deploy(again)?.begun(approval);
            Ok(Receipt::deploy(note, again))
        }
        Cmd::Configure { setup } => crate::work::configure(world, setup),
        Cmd::SetToken { app, token } => crate::builds::set_token(world, &app, &token),
        Cmd::NewHook { app } => crate::builds::make_hook(world, &app),
        Cmd::RemoveHook { app } => crate::builds::remove_hook(world, &app),
    }
}

/// Stops the new containers and marks the deploy and its release as over.
fn abandon(world: &mut World, id: u32, state: DeployState, line: &str) {
    let now = world.now();
    world.system.needs_approval.remove(&id);
    let Some(deploy) = world.deploy_mut(id) else {
        return;
    };
    let (app, release) = (deploy.app.clone(), deploy.release);
    let mut reached = StepKind::Start;
    for step in &mut deploy.steps {
        if step.progress == StepProgress::Running {
            step.progress = if matches!(state, DeployState::Failed { .. }) {
                StepProgress::Failed
            } else {
                StepProgress::Skipped
            };
            step.ended = Some(now);
            step.detail = line.to_owned();
            reached = step.kind;
        }
    }
    deploy.skip_waiting();
    deploy.state = state;
    deploy.ended = Some(now);
    deploy.traffic = 0;
    log(world, id, reached, line, true);
    ended(world, &app);

    release_command::stop(world, id);
    world.stop_containers(&app, |c| c.release == release);
    if let Some(release) = world.release_mut(&app, release) {
        release.state = ReleaseState::Failed;
    }
    crate::config::release_ended(world, &app);
}

pub(crate) fn fail(world: &mut World, id: u32, reason: String) {
    // It can quote the last words of what failed.
    let reason = hidden(world, id).out_of(&reason);
    abandon(
        world,
        id,
        DeployState::Failed {
            reason: reason.clone(),
        },
        &reason,
    );
    let stopped = world.deploy(id).filter(|deploy| deploy.stopped_old());
    if let Some(old) = stopped.and_then(|deploy| deploy.from) {
        let line = stop_first::starts_again(old);
        log(world, id, StepKind::StopOld, &line, false);
    }
    record_end(world, id);
}

/// Writes down that deploy `id` failed, or was called off by Havn. The entry
/// of whoever started it says only that it was started.
fn record_end(world: &mut World, id: u32) {
    let Some(deploy) = world.deploy(id) else {
        return;
    };
    let Some(why) = deploy.state.failure() else {
        return;
    };
    let (target, detail) = deploy.on_record();
    let result = audit::Result::Failed(why);
    identity::write(world, &Actor::havn(), "deploy", &target, result, &detail);
}

/// Ends the deploys of `apps` that wait their turn: what they waited for left
/// nothing the apps can start on, as `reason` says.
pub(crate) fn end_waiting(world: &mut World, apps: &[String], reason: &str) {
    let deploys = world.data.deploys.iter();
    let waiting: Vec<u32> = deploys
        .filter(|deploy| deploy.state == DeployState::Queued && apps.contains(&deploy.app))
        .map(|deploy| deploy.id)
        .collect();
    for id in waiting {
        fail(world, id, reason.to_owned());
    }
}

/// Deploy `id` builds `commit`: its source and its release say which,
/// where the deploy history shows where a release came from.
pub(crate) fn committed(world: &mut World, id: u32, commit: &str) {
    let short = short_commit(commit);
    let Some(deploy) = world.deploy_mut(id) else {
        return;
    };
    deploy.source = format!("{} {short}", deploy.source);
    deploy.changes = vec![format!("Code: commit {short}")];
    let (app, release, source) = (deploy.app.clone(), deploy.release, deploy.source.clone());
    if let Some(release) = world.release_mut(&app, release) {
        release.source = source;
        release.note = format!("Commit {short}");
    }
}

/// The image of deploy `id` is built and tagged `image`: the release runs
/// it, and the deploy carries on as an image deploy.
pub(crate) fn built(world: &mut World, id: u32, image: String) {
    let Some(deploy) = world.deploy(id) else {
        return;
    };
    let (app, release) = (deploy.app.clone(), deploy.release);
    log(
        world,
        id,
        StepKind::Build,
        &format!("Built {image}."),
        false,
    );
    if let Some(release) = world.release_mut(&app, release) {
        release.image = image;
    }
    finish(world, id, StepKind::Build);
}

/// The image of the release of deploy `id` is exactly `image`, whatever its
/// tag points at later.
pub(crate) fn pinned(world: &mut World, id: u32, image: String) {
    let release = world.deploy(id).map(|d| (d.app.clone(), d.release));
    if let Some((app, version)) = release
        && let Some(release) = world.release_mut(&app, version)
    {
        release.image = image;
    }
}

/// Begins the next step that is waiting, or finishes the deploy.
fn advance(world: &mut World, id: u32) {
    let Some(deploy) = world.deploy(id) else {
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
                && world.system.needs_approval.contains(&id) =>
        {
            wait_for_approval(world, id);
        }
        Some(kind @ (StepKind::ReleaseCommand | StepKind::Start)) => {
            make_way(world, id, kind);
        }
        Some(StepKind::StopOld) if deploy.is_yet_to_stop_old() => {
            make_way(world, id, StepKind::StopOld);
        }
        Some(kind) => begin_step(world, id, kind),
    }
}

/// Begins step `kind`, which needs to know that the new containers have
/// somewhere to go, unless it has to wait for that.
fn make_way(world: &mut World, id: u32, kind: StepKind) {
    let Some(app) = world.deploy(id).map(|deploy| deploy.app.clone()) else {
        return;
    };
    let line = if let Some(why) = waits_for_room(world, id) {
        format!("Waiting for room: {why}.")
    } else if kind == StepKind::Start && is_locked(world, &app) {
        stop_first::STILL_STOPPING.to_owned()
    } else {
        return match kind {
            StepKind::ReleaseCommand => release_command::begin(world, id),
            StepKind::StopOld => stop_old_first(world, id),
            _ => begin_step(world, id, kind),
        };
    };
    wait(world, id, StepKind::Start, &line);
}

/// Whether nothing of `app` may start yet: it locks its files
/// (`AppConfig::stop_first`), and containers that stop still have them.
pub(crate) fn is_locked(world: &World, app: &str) -> bool {
    world.data.config.stops_first(app) && still_stopping(world, app)
}

/// Whether containers of `app` are on their way out, and not for so long
/// that they may never go.
fn still_stopping(world: &World, app: &str) -> bool {
    let patience = stop_patience(world, app);
    let mut containers = world.data.cluster.of_app(app);
    containers.any(|c| c.state == ContainerState::Stopping && world.since(c.since) < patience)
}

/// Why the containers of `deploy` have nowhere to go, if they have not. Old
/// ones that stop first count as gone.
fn check_room(world: &World, deploy: &Deploy) -> Result<(), String> {
    let app = world.app(&deploy.app).map_err(|refusal| refusal.message)?;
    let placed = if deploy.is_yet_to_stop_old() {
        world.data.place_all_instead(app)
    } else {
        world.data.place_all(app)
    };
    placed.map(drop)
}

/// Stops the old containers of deploy `id` before the new ones start, unless
/// those would have nowhere to go afterwards.
fn stop_old_first(world: &mut World, id: u32) {
    let Some(deploy) = world.deploy(id) else {
        return;
    };
    match check_room(world, deploy) {
        Ok(()) => begin_step(world, id, StepKind::StopOld),
        Err(reason) => fail_before_start(world, id, stop_first::NO_ROOM, reason),
    }
}

/// Deploy `id` fails for `reason` before the step that starts containers:
/// there is no room for them. `when` says when that was looked at.
fn fail_before_start(world: &mut World, id: u32, when: &str, reason: String) {
    let now = world.now();
    let deploy = world.deploy_mut(id);
    if let Some(step) = deploy.and_then(|deploy| deploy.step_mut(StepKind::Start)) {
        step.progress = StepProgress::Failed;
        (step.started, step.ended) = (Some(now), Some(now));
        when.clone_into(&mut step.detail);
    }
    fail(world, id, reason);
}

fn wait_for_approval(world: &mut World, id: u32) {
    if let Some(deploy) = world.deploy_mut(id) {
        deploy.state = DeployState::WaitingForApproval;
    }
    log(
        world,
        id,
        StepKind::Build,
        "Waiting for a second admin to approve.",
        false,
    );
}

/// What deploy `id` waits for when there is no room yet for its containers,
/// but may be in a moment.
fn waits_for_room(world: &World, id: u32) -> Option<String> {
    let deploy = world.deploy(id)?;
    let app = world.app(&deploy.app).ok()?;
    if check_room(world, deploy).is_ok() {
        return None;
    }
    // Those of a deploy that was called off have their memory until they
    // are gone.
    if still_stopping(world, &app.name) {
        return Some("containers of this app are still stopping".to_owned());
    }
    let quiet = world.data.just_gone_quiet()?;
    Some(format!("{quiet} does not answer at the moment"))
}

/// Step `kind` cannot begin yet, which `line` says once. It is tried again
/// every second.
pub(crate) fn wait(world: &mut World, id: u32, kind: StepKind, line: &str) {
    let line = hidden(world, id).out_of(line);
    let last = world.deploy(id).and_then(|deploy| deploy.log.last());
    if last.is_none_or(|last| last.text != line) {
        log(world, id, kind, &line, false);
    }
}

/// No step is left: the release is live.
fn finish_deploy(world: &mut World, id: u32) {
    let now = world.now();
    let Some(deploy) = world.deploy_mut(id) else {
        return;
    };
    deploy.state = DeployState::Succeeded;
    deploy.ended = Some(now);
    deploy.traffic = 100;
    let (app, release) = (deploy.app.clone(), deploy.release);
    // A first deploy has no traffic to move: it is live once healthy.
    go_live(world, &app, release);
    log(
        world,
        id,
        StepKind::StopOld,
        &format!("v{release} is live."),
        false,
    );
    ended(world, &app);
}

/// A deploy of `app` is over, however it went. A Havn that is killed now does
/// not take it up again.
fn ended(world: &mut World, app: &str) {
    drop_old_logs(world, app);
    world.save_now = true;
}

fn begin_step(world: &mut World, id: u32, kind: StepKind) {
    let now = world.now();
    let Some(deploy) = world.deploy_mut(id) else {
        return;
    };
    if let Some(step) = deploy.step_mut(kind) {
        step.progress = StepProgress::Running;
        step.started = Some(now);
    }
    let (app, release) = (deploy.app.clone(), deploy.release);

    match kind {
        StepKind::Build => {
            let from = world.data.work.setup(&app).source;
            log(world, id, kind, crate::builds::first_line(from), false);
            crate::builds::ask(world, id);
        }
        // The next tick of `scan.rs` takes it from here.
        StepKind::Scan => {}
        // Begun by `release_command`, which may have to wait first.
        StepKind::ReleaseCommand => {}
        StepKind::Start => start_containers(world, id, &app, release),
        StepKind::HealthCheck => log(
            world,
            id,
            kind,
            &format!(
                "Waiting for every new container to stay up for {HEALTHY_FOR_SECS} s, and to pass its own health check if it has one."
            ),
            false,
        ),
        StepKind::SwitchTraffic if world.setting.proxy => log(
            world,
            id,
            kind,
            "Moving requests to the new containers.",
            false,
        ),
        StepKind::SwitchTraffic => skip_traffic(world, id),
        StepKind::StopOld if world.deploy(id).is_some_and(Deploy::stops_first) => {
            let old = world.stop_containers(&app, |c| c.release != release);
            log(world, id, kind, &stop_first::stopping(old), false);
            // A Havn that is killed now still knows that they are to go.
            world.save_now = true;
        }
        StepKind::StopOld => {
            let old = world.stop_containers(&app, |c| c.release != release);
            log(
                world,
                id,
                kind,
                &format!("Stopping {old} old containers once their requests are done."),
                false,
            );
        }
    }
}

/// Starts every container of `release`, or none and fails the deploy when no
/// server has room for one of them.
fn start_containers(world: &mut World, id: u32, app: &str, release: u32) {
    let kind = StepKind::Start;
    let Ok(found) = world.app(app).cloned() else {
        return;
    };
    let Some(image) = world.image_of(app, release) else {
        return;
    };
    log(world, id, kind, &format!("Running {image}."), false);
    let placed = match world.data.place_all(&found) {
        Ok(placed) => placed,
        Err(reason) => return fail(world, id, reason),
    };
    for (process, node) in placed {
        let container = world.start_container(app, process, release, &image, &node);
        let line = format!("Starting {container} on {node}.");
        log(world, id, kind, &line, false);
    }
}

/// Without a proxy there is no traffic to move: the step is skipped and the
/// new release is live as soon as it is healthy.
fn skip_traffic(world: &mut World, id: u32) {
    let now = world.now();
    let Some(deploy) = world.deploy_mut(id) else {
        return;
    };
    deploy.traffic = 100;
    let (app, release) = (deploy.app.clone(), deploy.release);
    if let Some(step) = deploy.step_mut(StepKind::SwitchTraffic) {
        step.progress = StepProgress::Skipped;
        step.ended = Some(now);
        step.detail = NO_PROXY.to_owned();
    }
    go_live(world, &app, release);
    advance(world, id);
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

/// The step that is running is over, and went well.
pub(crate) fn finish(world: &mut World, id: u32, kind: StepKind) {
    let now = world.now();
    let scan = world.data.scan_of(id).map(Scan::summary);
    let Some(deploy) = world.deploy_mut(id) else {
        return;
    };
    let (app, release) = (deploy.app.clone(), deploy.release);
    if let Some(step) = deploy.step_mut(kind) {
        step.progress = StepProgress::Done;
        step.ended = Some(now);
        step.detail = match kind {
            StepKind::Build => "Image built".to_owned(),
            StepKind::Scan => scan.unwrap_or_default(),
            StepKind::ReleaseCommand => "Release command finished".to_owned(),
            StepKind::Start => "All new containers started".to_owned(),
            StepKind::HealthCheck => "Every new container stays up".to_owned(),
            StepKind::SwitchTraffic => "All requests go to the new release".to_owned(),
            StepKind::StopOld => "Old containers are gone".to_owned(),
        };
    }
    if kind == StepKind::SwitchTraffic {
        deploy.traffic = 100;
        go_live(world, &app, release);
    }
    advance(world, id);
}

/// The containers of the release `deploy` makes.
fn new_containers<'a>(world: &'a World, deploy: &'a Deploy) -> impl Iterator<Item = &'a Container> {
    let of_app = world.data.cluster.of_app(&deploy.app);
    of_app.filter(|c| c.release == deploy.release)
}

/// The ids of the containers of the releases before it.
fn old_containers<'a>(world: &'a World, deploy: &'a Deploy) -> Vec<&'a str> {
    let of_app = world.data.cluster.of_app(&deploy.app);
    of_app
        .filter(|c| c.release != deploy.release)
        .map(|c| c.id.as_str())
        .collect()
}

/// What is wrong with the deploy's new containers, if anything is.
fn trouble(world: &World, deploy: &Deploy) -> Option<String> {
    new_containers(world, deploy).find_map(|c| trouble_with(world, c))
}

/// What is wrong with the container `c`, which was started a moment ago, if
/// anything is.
pub(crate) fn trouble_with(world: &World, c: &Container) -> Option<String> {
    if let Some(failure) = world.failures.get(&Place::of(c)) {
        return Some(format!("{} could not be started: {failure}.", c.id));
    }
    if c.state == ContainerState::Exited {
        return Some(match c.last_exit {
            Some(code) => format!("{} exited with code {code}.", c.id),
            None => format!("{} stopped.", c.id),
        });
    }
    let unhealthy = (world.seen(&c.id)).filter(|seen| seen.health == HealthState::Unhealthy);
    unhealthy.map(|seen| match &seen.unfit {
        Some(why) => format!(
            "{} failed its health check: {why}. What is asked for is set under Scaling and health.",
            c.id
        ),
        None => format!("{} failed the health check of its image.", c.id),
    })
}

/// The servers of its new containers that cannot be seen.
fn unseen<'a>(world: &'a World, deploy: &'a Deploy) -> impl Iterator<Item = &'a str> {
    let unknown = new_containers(world, deploy).filter(|c| c.state == ContainerState::Unknown);
    unknown.map(|c| c.node.as_str())
}

/// How long containers of `app` that are told to stop are waited for.
pub(crate) fn stop_patience(world: &World, app: &str) -> i64 {
    crate::config::stop_grace(world, app).as_secs() as i64 + STOP_OLD_EXTRA_SECS
}

/// Whether step `kind` of `deploy`, which has run for `elapsed` seconds, can
/// move on by what the runtime says, or why the deploy fails in it.
fn can_move_on(
    world: &World,
    deploy: &Deploy,
    kind: StepKind,
    elapsed: i64,
) -> Result<bool, String> {
    let new: Vec<&Container> = new_containers(world, deploy)
        .filter(|c| c.state != ContainerState::Stopping)
        .collect();
    if matches!(
        kind,
        StepKind::Start | StepKind::HealthCheck | StepKind::SwitchTraffic
    ) {
        // Nothing to judge is not the same as nothing wrong.
        if new.is_empty() {
            return Err("The new containers are gone.".to_owned());
        }
        if unseen(world, deploy).next().is_some() {
            let mut servers = unseen(world, deploy);
            let is_over = servers.any(|server| world.data.is_out_of_sight(server));
            let reason = deploy.unreachable(&world.data.cluster);
            return reason.filter(|_| is_over).map_or(Ok(false), Err);
        }
    }
    let not_yet = |limit: i64, failed: &str| {
        if elapsed < limit {
            return Ok(false);
        }
        Err(format!("{failed} within {} minutes.", limit / 60))
    };
    match kind {
        // The build's own news moves it on (`builds.rs`).
        StepKind::Build => not_yet(BUILD_TIMEOUT_SECS, "The image was not built"),
        // What the scanner says moves it on, or that it takes too long
        // (`scan.rs`).
        StepKind::Scan => Ok(false),
        // Its container's own end moves it on (`release_command`).
        StepKind::ReleaseCommand => Ok(false),
        StepKind::Start => {
            let failed = "The new containers did not start";
            if let Some(problem) = trouble(world, deploy) {
                return Err(format!("{failed}: {problem}"));
            }
            let running = new
                .iter()
                .all(|c| world.seen(&c.id).is_some_and(|seen| seen.running));
            if running {
                return Ok(true);
            }
            not_yet(START_TIMEOUT_SECS, failed)
        }
        StepKind::HealthCheck => {
            let failed = "The new containers did not become healthy";
            if let Some(problem) = trouble(world, deploy) {
                return Err(format!("{failed}: {problem}"));
            }
            let healthy = new.iter().all(|c| {
                c.state == ContainerState::Running && world.since(c.since) >= HEALTHY_FOR_SECS
            });
            if healthy {
                return Ok(true);
            }
            not_yet(HEALTH_TIMEOUT_SECS, failed)
        }
        StepKind::SwitchTraffic => {
            if let Some(problem) = trouble(world, deploy) {
                return Err(format!(
                    "A new container failed while requests moved to it: {problem}"
                ));
            }
            let ready = new.iter().all(|c| c.state == ContainerState::Running);
            if !ready && elapsed >= HEALTH_TIMEOUT_SECS {
                return Err("A target lost readiness during the traffic switch.".to_owned());
            }
            Ok(ready)
        }
        // The new containers would find the files locked.
        StepKind::StopOld if deploy.stops_first() => {
            let patience = stop_patience(world, &deploy.app);
            if old_containers(world, deploy).is_empty() {
                Ok(true)
            } else if elapsed < patience {
                Ok(false)
            } else {
                Err(stop_first::not_stopped(patience / 60))
            }
        }
        // The old containers take no requests any more, so those that will
        // not go do not hold up the app's next deploy.
        StepKind::StopOld => {
            let gone = old_containers(world, deploy).is_empty();
            Ok(gone || elapsed >= stop_patience(world, &deploy.app))
        }
    }
}

/// Moves a running step on, by what the runtime says.
fn step(world: &mut World, id: u32, kind: StepKind, elapsed: i64) {
    let Some(deploy) = world.deploy(id) else {
        return;
    };
    match can_move_on(world, deploy, kind, elapsed) {
        Err(reason) => fail(world, id, reason),
        Ok(false) => {}
        Ok(true) => match kind {
            StepKind::SwitchTraffic => move_traffic(world, id),
            StepKind::StopOld => leave_old(world, id),
            _ => finish(world, id, kind),
        },
    }
}

/// Gives the new release its next share of the requests.
fn move_traffic(world: &mut World, id: u32) {
    let Some(deploy) = world.deploy_mut(id) else {
        return;
    };
    deploy.traffic = deploy.traffic.saturating_add(TRAFFIC_STEP_PERCENT).min(100);
    if deploy.traffic >= 100 {
        finish(world, id, StepKind::SwitchTraffic);
    }
}

/// The old containers are gone, or had long enough: the log names those
/// that are still there.
fn leave_old(world: &mut World, id: u32) {
    let kind = StepKind::StopOld;
    let Some(deploy) = world.deploy(id) else {
        return;
    };
    let left = old_containers(world, deploy).join(", ");
    if left.is_empty() {
        return finish(world, id, kind);
    }
    let line = format!(
        "Not removed yet: {left}. Requests no longer go there, and Havn keeps trying to remove what is left."
    );
    log(world, id, kind, &line, true);
    finish(world, id, kind);
    let deploy = world.deploy_mut(id);
    if let Some(step) = deploy.and_then(|deploy| deploy.step_mut(kind)) {
        step.detail = "Some old containers are still there; see the log".to_owned();
    }
}

pub fn tick(world: &mut World) {
    let active = world.data.deploys.iter().filter(|d| d.state.is_active());
    let ids: Vec<u32> = active.map(|deploy| deploy.id).collect();
    for id in ids {
        let Some(deploy) = world.deploy(id) else {
            continue;
        };
        // While no server answers nothing can begin, and all there is to
        // judge is how long that has been so.
        if !world.seen.any() && unseen(world, deploy).next().is_none() {
            continue;
        }
        match deploy.state {
            DeployState::Queued => take_turn(world, id),
            DeployState::Running => carry_on(world, id),
            _ => {}
        }
    }
}

/// Deploy `id`, which waits its turn, begins once none of its app is under
/// way any more and nothing holds the app back, as a restore over its data
/// does.
fn take_turn(world: &mut World, id: u32) {
    let Some(app) = world.deploy(id).map(|deploy| deploy.app.clone()) else {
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
    let running = found.live_release();
    let running = running.map(|release| (release.image.clone(), release.scan.clone()));
    let Some(source) = world.deploy(id).map(|deploy| deploy.source.clone()) else {
        return;
    };
    let release_command = world.data.config.release_command(&app, &source);
    let Some(deploy) = world.deploy_mut(id) else {
        return;
    };
    let build = deploy
        .step(StepKind::Build)
        .is_some_and(|step| step.progress != StepProgress::Skipped);
    let needs = Needs {
        build,
        scan: Scanning::as_asked(deploy),
        new_code: brings_code(&source),
        release_command: !release_command.is_empty(),
        old,
    };
    deploy.steps = needs.steps();
    deploy.release_command = release_command;
    deploy.state = DeployState::Running;
    let before = std::mem::replace(&mut deploy.from, live);
    if is_settings_only(&deploy.source) {
        // So is the image it runs again.
        if deploy.changes == changes(&deploy.source, None, before) {
            deploy.changes = changes(&deploy.source, None, live);
        }
        let version = deploy.release;
        if let (Some(release), Some((image, scan))) = (world.release_mut(&app, version), running) {
            release.image = image;
            release.scan = scan;
        }
    }
    advance(world, id);
}

/// The server's clock was ahead: steps, releases and the looks at the
/// branches are from now at the latest.
pub fn clock_set_back(world: &mut World) {
    let now = world.now();
    let data = &mut world.data;
    let steps = data.deploys.iter_mut().flat_map(|deploy| &mut deploy.steps);
    bring_back(steps.filter_map(|step| step.started.as_mut()), now);
    let releases = data.apps.iter_mut().flat_map(|app| &mut app.releases);
    bring_back(releases.map(|release| &mut release.at), now);
    let upstreams = data.work.upstreams.iter_mut();
    bring_back(
        upstreams.filter_map(|upstream| upstream.looked.as_mut()),
        now,
    );
}

/// Looks whether the step that deploy `id` is in can move on.
fn carry_on(world: &mut World, id: u32) {
    let current = world.deploy(id).and_then(Deploy::current);
    let Some((kind, started)) = current.map(|step| (step.kind, step.started)) else {
        return advance(world, id);
    };
    let elapsed = started.map_or(0, |started| world.since(started));
    step(world, id, kind, elapsed);
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use havn_types::{ByteSize, ContainerId, Timestamp};
    use havn_ui_contract::data::apps;
    use havn_ui_contract::data::cluster::{NodeState, OUT_OF_SIGHT_SECS};
    use havn_ui_contract::data::system::{self, Rule};

    use super::*;
    use crate::observe::Seen;
    use crate::world::Actor;

    /// The one new container of the deploys below.
    const NEW: &str = "shop-web-r2-0";

    fn deploy(world: &mut World, image: &str) -> u32 {
        start(world, "shop", format!("image {image}"), None).unwrap()
    }

    /// An app called shop, whose first deploy is starting its container.
    fn shop() -> World {
        let mut world = crate::cluster::world_on("linux");
        let name = "shop".to_owned();
        crate::apps::exec(&mut world, apps::Cmd::Create { name }).unwrap();
        deploy(&mut world, "shop:1");
        world
    }

    /// shop with v1 live, behind a proxy.
    fn shop_live() -> World {
        let mut world = shop();
        world.setting.proxy = true;
        pass(&mut world, 5);
        pass(&mut world, 5);
        assert_eq!(world.app("shop").unwrap().live, Some(1));
        world
    }

    fn seen(health: HealthState) -> Seen {
        Seen {
            runtime_id: ContainerId::new("1"),
            running: true,
            created: false,
            endpoint: None,
            health,
            unfit: None,
            exit_code: None,
            volumes: Vec::new(),
            ours: true,
        }
    }

    /// The runtime does all it was asked, and Havn looks `seconds` later.
    fn pass(world: &mut World, seconds: i64) {
        let containers = &mut world.data.cluster.containers;
        containers.retain(|c| c.state != ContainerState::Stopping);
        for container in containers.iter_mut() {
            container.state = ContainerState::Running;
        }
        let up = |id: &String| (id.clone(), seen(HealthState::Unknown));
        let there = containers.iter().map(|c| up(&c.id)).collect();
        world.seen.take_in("local", there);
        world.data.now = Timestamp::from_millis(world.now().as_millis() + seconds * 1_000);
        tick(world);
    }

    /// The new container is in `state`, having exited with `code` if it did.
    fn is(world: &mut World, state: ContainerState, code: Option<i32>) {
        let new = world.container_mut(NEW).unwrap();
        (new.state, new.last_exit) = (state, code);
    }

    #[test]
    fn a_release_without_containers_never_goes_live() {
        let mut world = shop();
        assert_eq!(world.data.cluster.containers.len(), 1);
        world.data.cluster.containers.clear();
        tick(&mut world);
        let reason = "The new containers are gone.".to_owned();
        assert_eq!(
            world.deploy(1).unwrap().state,
            DeployState::Failed { reason }
        );
        assert_eq!(world.app("shop").unwrap().live, None);
    }

    #[test]
    fn a_deploy_says_each_thing_it_does() {
        let mut world = shop_live();
        let (rule, on) = (Rule::SecondAdmin, true);
        crate::system::exec(&mut world, system::Cmd::SetRule { rule, on }).unwrap();
        let id = deploy(&mut world, "shop:2");
        world.actor = Actor {
            name: "Tóra".to_owned(),
            via: Via::WebUi,
            ..Actor::havn()
        };
        exec(&mut world, Cmd::Approve { id }).unwrap();
        for _ in 0..10 {
            pass(&mut world, 5);
        }
        let deploy = world.deploy(id).unwrap();
        assert_eq!(deploy.state, DeployState::Succeeded);
        let log: Vec<&str> = deploy.log.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            log,
            [
                "Waiting for a second admin to approve.",
                "Tóra approved it.",
                "Running shop:2.",
                "Starting shop-web-r2-0 on local.",
                "Waiting for every new container to stay up for 5 s, and to pass its own health check if it has one.",
                "Moving requests to the new containers.",
                "Stopping 1 old containers once their requests are done.",
                "v2 is live.",
            ]
        );
        let steps: Vec<(StepProgress, &str)> = deploy
            .steps
            .iter()
            .map(|step| (step.progress, step.detail.as_str()))
            .collect();
        assert_eq!(
            steps,
            [
                (StepProgress::Skipped, "Not needed for this deploy"),
                (StepProgress::Skipped, "No release command is set"),
                (StepProgress::Done, "All new containers started"),
                (StepProgress::Done, "Every new container stays up"),
                (StepProgress::Done, "All requests go to the new release"),
                (StepProgress::Done, "Old containers are gone"),
            ]
        );
    }

    #[test]
    fn a_deploy_that_waited_for_the_first_one_moves_the_traffic_too() {
        let mut world = shop();
        world.setting.proxy = true;
        let replaced = deploy(&mut world, "shop:2");
        world.system.needs_approval.insert(replaced);
        let id = deploy(&mut world, "shop:3");
        assert!(world.system.needs_approval.is_empty());
        let moves = |world: &World| world.deploy(id).unwrap().steps[4].progress;
        assert_eq!(moves(&world), StepProgress::Skipped);
        for _ in 0..12 {
            pass(&mut world, 5);
        }
        let deploy = world.deploy(id).unwrap();
        assert_eq!(
            (&deploy.state, deploy.from),
            (&DeployState::Succeeded, Some(1))
        );
        assert_eq!(moves(&world), StepProgress::Done);
    }

    #[test]
    fn the_end_of_a_deploy_is_written_down_at_once() {
        let mut world = shop_live();
        for image in ["shop:2", "shop:3"] {
            let id = deploy(&mut world, image);
            world.save_now = false;
            if image == "shop:3" {
                fail(&mut world, id, "It did not start.".to_owned());
            }
            for _ in 0..20 {
                if world.deploy(id).unwrap().state.is_active() {
                    assert!(!world.save_now, "{image} is not over");
                    pass(&mut world, 5);
                }
            }
            assert!(!world.deploy(id).unwrap().state.is_active());
            assert!(world.save_now, "{image}");
        }
    }

    #[test]
    fn a_restart_that_waited_runs_the_image_that_is_live_by_then() {
        let mut world = shop_live();
        let failed = start(&mut world, "shop", RESTART.to_owned(), None).unwrap();
        is(&mut world, ContainerState::Exited, Some(1));
        tick(&mut world);
        let state = &world.deploy(failed).unwrap().state;
        assert!(matches!(state, DeployState::Failed { .. }), "{state:?}");

        deploy(&mut world, "shop:2");
        exec(&mut world, Cmd::Retry { id: failed }).unwrap();
        for _ in 0..20 {
            pass(&mut world, 5);
        }
        let again = &world.data.deploys[0];
        assert_eq!(again.state, DeployState::Succeeded);
        assert_eq!(again.changes[0], "Code: the same image as v3");
        let live = world.app("shop").unwrap().live_release().unwrap();
        assert_eq!((live.version, live.image.as_str()), (4, "shop:2"));
    }

    #[test]
    fn a_deploy_waits_for_the_room_of_one_that_was_called_off() {
        let mut world = shop();
        world.app_mut("shop").unwrap().processes[0].memory = ByteSize::gib(8);
        let cancelled = deploy(&mut world, "shop:2");
        pass(&mut world, 5);
        pass(&mut world, 5);
        pass(&mut world, 1);
        assert_eq!(world.data.cluster.containers.len(), 2, "v1 and v2 run");
        exec(&mut world, Cmd::Cancel { id: cancelled }).unwrap();

        // 16 GiB hold two of the three.
        let id = deploy(&mut world, "shop:3");
        tick(&mut world);
        let waiting = world.deploy(id).unwrap();
        assert_eq!(waiting.state, DeployState::Running);
        assert_eq!(waiting.log.len(), 1, "it says so once: {:?}", waiting.log);
        for _ in 0..6 {
            pass(&mut world, 5);
        }
        assert_eq!(world.deploy(id).unwrap().state, DeployState::Succeeded);
    }

    #[test]
    fn a_step_that_fails_says_why_and_leaves_what_was_live() {
        use StepKind::{Build, HealthCheck, Start, SwitchTraffic};
        /// The step, how long it has run, what happened, and what is said.
        type Case = (StepKind, i64, fn(&mut World), &'static str);
        let cases: [Case; 10] = [
            (
                Build,
                BUILD_TIMEOUT_SECS,
                |_| {},
                "The image was not built within 30 minutes.",
            ),
            (
                Start,
                0,
                |world| {
                    let why = "no such image".to_owned();
                    world.failures.insert(Place::new("local", NEW), why);
                },
                "The new containers did not start: shop-web-r2-0 could not be started: no such image.",
            ),
            (
                Start,
                START_TIMEOUT_SECS,
                |_| {},
                "The new containers did not start within 10 minutes.",
            ),
            (
                HealthCheck,
                0,
                |world| is(world, ContainerState::Exited, Some(3)),
                "The new containers did not become healthy: shop-web-r2-0 exited with code 3.",
            ),
            (
                HealthCheck,
                0,
                |world| {
                    let sick = seen(HealthState::Unhealthy);
                    let there = [(NEW.to_owned(), sick)].into();
                    world.seen.take_in("local", there);
                },
                "The new containers did not become healthy: shop-web-r2-0 failed the health check of its image.",
            ),
            (
                HealthCheck,
                0,
                |world| {
                    let mut sick = seen(HealthState::Unhealthy);
                    sick.unfit = Some("GET / was answered with 404".to_owned());
                    let there = [(NEW.to_owned(), sick)].into();
                    world.seen.take_in("local", there);
                },
                "The new containers did not become healthy: shop-web-r2-0 failed its health check: GET / was answered with 404. What is asked for is set under Scaling and health.",
            ),
            (
                HealthCheck,
                0,
                |world| {
                    is(world, ContainerState::Unknown, None);
                    let since =
                        Timestamp::from_millis(world.now().as_millis() - OUT_OF_SIGHT_SECS * 1_000);
                    world.data.cluster.nodes[0].state = NodeState::NotReporting { since };
                },
                "The new containers on local cannot be checked: it stopped reporting during the deploy.",
            ),
            (
                HealthCheck,
                HEALTH_TIMEOUT_SECS,
                |_| {},
                "The new containers did not become healthy within 2 minutes.",
            ),
            (
                SwitchTraffic,
                0,
                |world| is(world, ContainerState::Exited, None),
                "A new container failed while requests moved to it: shop-web-r2-0 stopped.",
            ),
            (
                SwitchTraffic,
                HEALTH_TIMEOUT_SECS,
                |_| {},
                "A target lost readiness during the traffic switch.",
            ),
        ];
        for (kind, elapsed, happens, reason) in cases {
            let mut world = shop_live();
            let id = deploy(&mut world, "shop:2");
            happens(&mut world);
            if elapsed > 0 {
                step(&mut world, id, kind, elapsed - 1);
                let deploy = world.deploy(id).unwrap();
                assert_eq!(deploy.state, DeployState::Running, "too early: {reason}");
            }
            step(&mut world, id, kind, elapsed);
            let deploy = world.deploy(id).unwrap();
            let reason = reason.to_owned();
            assert_eq!(deploy.log.last().unwrap().text, reason);
            assert_eq!(deploy.current().unwrap().detail, reason);
            assert_eq!(deploy.state, DeployState::Failed { reason });
            assert_eq!(deploy.steps[5].detail, "Not reached");
            let app = world.app("shop").unwrap();
            assert_eq!(app.live, Some(1));
            assert_eq!(app.release(2).unwrap().state, ReleaseState::Failed);
            let state = |id: &str| world.data.container(id).unwrap().state;
            assert_eq!(state("shop-web-r1-0"), ContainerState::Running);
            assert_eq!(state(NEW), ContainerState::Stopping);
        }
    }
}
