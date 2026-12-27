//! What the rules find wrong, and why it is over.
//!
//! A real server and the simulation raise the same alerts, so the rules
//! are here once. They read the snapshot, and the little a backend has to
//! count for itself: since when an app has had nothing running
//! ([`note_down`]) and how often a process restarted lately
//! ([`Restarted`]).

use std::collections::BTreeMap;

use havn_types::Timestamp;

use super::super::Snapshot;
use super::super::apps::App;
use super::super::cluster::{ContainerState, Node, NodeState};
use super::super::config::{Cert, Domain, HAVN};
use super::super::databases::{self, RestoreTest, last_failed};
use super::super::deploys::{Deploy, DeployState};
use super::super::storage;
use super::super::system::{AgentAge, Backup, MIXED, agent_age};
use super::super::work::{Job, Run, RunState, Trigger};
use super::{Alert, RuleKind, Subject};

/// Who most alerts are for, in words: there are no groups, so everyone hears.
pub const EVERYONE: &str = "Every admin";
/// Restarts older than this no longer count towards a restart loop, for
/// the alert and for the incident alike.
pub const LOOP_WINDOW_SECS: i64 = 600;

const DAY_MS: i64 = 86_400_000;
const GIB: f64 = (1u64 << 30) as f64;
/// A restored Havn that goes on holding back backs up nothing. It is said once
/// that has gone on for so long: bringing everything back takes a while.
const HELD_BACK_MS: i64 = 2 * DAY_MS;
/// The alert about that.
pub(super) const HOLDS_BACK: &str = "holds-back";
/// The two alerts about Havn's own backup: copying it, and reading it back.
pub(super) const BACKUP: &str = "havn-backup";
pub(super) const RESTORE_TEST: &str = "havn-restore-test";
/// The alert about the copies of databases' backups on another server.
pub(super) const COPIES: &str = "backup-copies";
/// The alert about the copies of buckets there.
pub(super) const BUCKETS: &str = "bucket-copies";
/// The alert about the backups of apps' volumes.
pub(super) const VOLUMES: &str = "volume-backups";
/// The two about databases: their backups, and restoring one as a test.
pub(super) const DATABASES: &str = "database-backups";
pub(super) const DATABASE_TESTS: &str = "database-restore-tests";
/// What comes before the domain in the key of an alert about its certificate.
const CERTIFICATE: &str = "certificate:";

/// Something a rule finds wrong right now.
pub struct Firing {
    /// One alert at a time has this key.
    pub key: String,
    pub rule: RuleKind,
    pub subject: Subject,
    pub title: String,
    pub text: String,
    pub since: Timestamp,
}

/// The restarts of one process within the last [`LOOP_WINDOW_SECS`]. Only
/// those of a container that stopped by itself count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restarted {
    pub app: String,
    pub process: String,
    /// How often its containers were, taken together.
    pub in_all: usize,
    /// How often the one was that was most often.
    pub times: usize,
    /// When the first of those was.
    pub since: Timestamp,
    /// How it ended before the last of them, if that was seen.
    pub exit: Option<i32>,
}

fn should_run(app: &App) -> bool {
    app.runs() && !app.maintenance
}

fn has_container(data: &Snapshot, app: &App, state: ContainerState) -> bool {
    let mut containers = data.cluster.of_app(&app.name);
    containers.any(|container| container.state == state)
}

/// Whether `app` should run and nothing of it does. While a deploy of it is
/// under way nothing is said. Nor is it when a replica sits on a silent
/// server: it is not known to be down, and the alert about the server says
/// so already.
pub(crate) fn nothing_runs(data: &Snapshot, app: &App) -> bool {
    should_run(app)
        && data.active_deploy(&app.name).is_none()
        && !has_container(data, app, ContainerState::Running)
        && !has_container(data, app, ContainerState::Unknown)
}

/// The same, for an app that people may have been told is down. Neither a
/// deploy that only waits nor a server that went silent brings it back: the
/// alert is over once something of the app runs, or nothing of it should.
/// Nor does a deploy whose container ran for a moment only.
fn is_down(data: &Snapshot, app: &App) -> bool {
    let key = down_key(&app.name);
    let latest = data.alerts.alerts.iter().find(|alert| alert.key == key);
    let raised = latest.is_some_and(|alert| !alert.is_over());
    let lately = latest.is_some_and(|alert| !alert.is_over_for_good(data.now));
    let silent = has_container(data, app, ContainerState::Unknown);
    nothing_runs(data, app)
        || (should_run(app)
            && !has_container(data, app, ContainerState::Running)
            && (raised || (lately && !silent)))
}

/// Keeps `since` in step with the apps that are down: when each was first
/// seen so.
pub fn note_down(data: &Snapshot, since: &mut BTreeMap<String, Timestamp>) {
    let down: Vec<&App> = data.apps.iter().filter(|app| is_down(data, app)).collect();
    since.retain(|name, _| down.iter().any(|app| app.name == *name));
    for app in down {
        since.entry(app.name.clone()).or_insert(data.now);
    }
}

/// Whether there is an alert `key` whose cause has not gone away.
fn is_raised(data: &Snapshot, key: &str) -> bool {
    let mut alerts = data.alerts.alerts.iter();
    alerts.any(|alert| alert.key == key && !alert.is_over())
}

/// Everything that is wrong right now, by the rules that are on.
pub fn firing(
    data: &Snapshot,
    down_since: &BTreeMap<String, Timestamp>,
    restarted: &[Restarted],
) -> Vec<Firing> {
    let mut found = Vec::new();
    let threshold = |kind| data.alerts.threshold(kind);
    let nodes = &data.cluster.nodes;
    if let Some(after) = threshold(RuleKind::ServerSilent) {
        found.extend(
            nodes
                .iter()
                .filter_map(|node| silent_server(data, node, after)),
        );
    }
    if let Some(after) = threshold(RuleKind::AppDown) {
        found.extend(
            down_since
                .iter()
                .filter(|(app, since)| {
                    // What was raised is not over because the number changed.
                    data.now.as_millis() - since.as_millis() >= after * 1_000
                        || is_raised(data, &down_key(app))
                })
                .map(|(app, since)| app_down(app, *since)),
        );
    }
    if let Some(at_least) = threshold(RuleKind::RestartLoop) {
        found.extend(
            restarted
                .iter()
                .filter(|process| process.times as i64 >= at_least)
                .filter(|process| data.app(&process.app).is_some())
                .map(restart_loop),
        );
    }
    if threshold(RuleKind::DeployFailed).is_some() {
        found.extend(data.apps.iter().filter_map(|app| failed_deploy(data, app)));
    }
    if let Some(within) = threshold(RuleKind::DiskFilling) {
        found.extend(
            nodes
                .iter()
                .filter_map(|node| filling_disk(data, node, within as f64)),
        );
    }
    if threshold(RuleKind::AgentBehind).is_some()
        && let Some(havn) = nodes.iter().find(|node| node.control_plane)
    {
        found.extend(
            nodes
                .iter()
                .filter(|node| {
                    agent_age(&node.agent_version, &havn.agent_version) != AgentAge::Current
                })
                .map(|node| agent_behind(data, node, &havn.agent_version)),
        );
    }
    if threshold(RuleKind::JobFailed).is_some() {
        found.extend(
            data.work
                .jobs
                .iter()
                .filter_map(|job| failed_job(data, job)),
        );
    }
    if threshold(RuleKind::BackupFailing).is_some() {
        found.extend(forgotten_restore(data));
        found.extend(failing_backup(&data.system.backup));
        found.extend(unreadable_backup(&data.system.backup));
        found.extend(failing_copies(data));
        found.extend(failing_buckets(&data.storage));
        found.extend(failing_volumes(data));
        found.extend(failing_databases(&data.databases));
        found.extend(failing_restore_tests(&data.databases));
    }
    if let Some(within) = threshold(RuleKind::CertificateEnding) {
        found.extend(
            data.config
                .domains()
                .filter_map(|domain| ending_certificate(data, domain, within * DAY_MS)),
        );
    }
    found
}

/// Why what `alert` is about is no longer wrong.
pub(super) fn how_it_ended(data: &Snapshot, alert: &Alert) -> String {
    let app = match &alert.subject {
        Subject::Server(name) if data.node(name).is_none() => {
            return format!("{name} is no longer part of the cluster.");
        }
        Subject::App(app) | Subject::Deploy { app, .. } if data.app(app).is_none() => {
            return format!("{app} was deleted.");
        }
        Subject::App(app) | Subject::Deploy { app, .. } => app,
        Subject::Server(_) | Subject::Nothing => "",
    };
    if data.alerts.threshold(alert.rule).is_none() {
        return "Its rule was switched off.".to_owned();
    }
    match alert.rule {
        RuleKind::ServerSilent => "It is reporting again.",
        RuleKind::AppDown => no_longer_down(data, app),
        RuleKind::RestartLoop => "It no longer restarts often enough to count as a loop.",
        RuleKind::DeployFailed
            if last_outcome(data, app)
                .is_some_and(|deploy| deploy.state != DeployState::Succeeded) =>
        {
            "A later deploy of it failed too."
        }
        RuleKind::DeployFailed => "A later deploy of it went through.",
        RuleKind::DiskFilling => "The disk has room again.",
        RuleKind::AgentBehind => "Its agent was updated.",
        RuleKind::JobFailed | RuleKind::BackupFailing | RuleKind::CertificateEnding => {
            over(data, &alert.key)
        }
    }
    .to_owned()
}

/// The same for jobs, backups and certificates, whose key says
/// which one it was.
fn over(data: &Snapshot, key: &str) -> &'static str {
    let backup = &data.system.backup;
    match key {
        HOLDS_BACK => "It has taken over.",
        BACKUP if backup.last.is_some() => "A backup went through.",
        RESTORE_TEST if backup.restore_tested.is_some() => {
            "The newest backup was read back in full."
        }
        // Nothing known of an earlier target holds for the one in use.
        BACKUP | RESTORE_TEST => "Another backup target was set.",
        COPIES if data.databases.elsewhere().is_some() => "Backups are copied again.",
        COPIES => "Backups are no longer copied to another server.",
        BUCKETS => "Every bucket that is to be copied was copied again.",
        VOLUMES => "The last backup of every volume that is to have one went through.",
        DATABASES => "The last backup of every database that is to have one went through.",
        DATABASE_TESTS => "The last restore test of every database went through.",
        _ => match key.strip_prefix(CERTIFICATE) {
            Some(host) if data.config.owner_of(host).is_some() => {
                "Its certificate no longer ends that soon."
            }
            Some(_) => "The domain was removed.",
            None => match data.work.jobs.iter().find(|job| job_key(job) == key) {
                Some(job) if !job.spec.alert => "The job no longer asks for an alert.",
                Some(_) => "A later run of it succeeded.",
                None => "The job was deleted or renamed.",
            },
        },
    }
}

fn no_longer_down(data: &Snapshot, app: &str) -> &'static str {
    let found = data.app(app);
    if found.is_some_and(|app| app.stopped) {
        "It was stopped."
    } else if found.is_some_and(|app| app.maintenance) {
        "It is in maintenance."
    } else {
        "It has containers running again."
    }
}

// ---- servers ----

fn silent_server(data: &Snapshot, node: &Node, after_secs: i64) -> Option<Firing> {
    let NodeState::NotReporting { since } = node.state else {
        return None;
    };
    if data.now.as_millis() - since.as_millis() < after_secs * 1_000 {
        return None;
    }
    let containers = data.cluster.on_node(&node.name).count();
    let alone = data.cluster.only_on(&node.name);
    let running = match containers {
        // One given up on may run containers that Havn no longer counts.
        0 => "Havn counts no container of an app on it.".to_owned(),
        1 => "Its container may well be running; Havn cannot check, so it shows as unknown."
            .to_owned(),
        _ => format!(
            "Its {containers} containers may well be running; Havn cannot check, so they show as unknown."
        ),
    };
    let effect = if containers == 0 {
        String::new()
    } else if alone.is_empty() {
        "Every app on it also runs elsewhere, so visitors should notice nothing.".to_owned()
    } else {
        let (run, them) = if alone.len() == 1 {
            ("runs", "it")
        } else {
            ("run", "them")
        };
        let alone = alone.join(", ");
        format!("{alone} {run} only there, so nothing is known about {them}.")
    };
    let mut text = format!("Nothing has been heard from its agent. {running} {effect}");
    let stays = data.stays_on(&node.name);
    if !stays.is_empty() {
        text = format!(
            "{} Out of reach with it: {}.",
            text.trim_end(),
            stays.join(", ")
        );
    }
    Some(Firing {
        key: format!("server-silent:{}", node.name),
        rule: RuleKind::ServerSilent,
        subject: Subject::Server(node.name.clone()),
        title: format!("{} is not reporting", node.name),
        text: text.trim_end().to_owned(),
        since,
    })
}

fn filling_disk(data: &Snapshot, node: &Node, within_days: f64) -> Option<Firing> {
    let per_day = data.nodes.detail(&node.name)?.fills_per_day;
    let days = node
        .days_until_full(per_day)
        .filter(|days| *days < within_days)?;
    let free = node.disk.bytes().saturating_sub(node.disk_used.bytes()) as f64 / GIB;
    Some(Firing {
        key: format!("disk-filling:{}", node.name),
        rule: RuleKind::DiskFilling,
        subject: Subject::Server(node.name.clone()),
        title: format!(
            "{}: the disk is full in about {:.0} days",
            node.name,
            days.max(1.0)
        ),
        text: format!(
            "It fills by {:.1} GiB a day and {free:.0} GiB are left. A full disk stops builds, logs and databases on that server; unused images are usually the first thing to clear.",
            per_day.bytes() as f64 / GIB
        ),
        since: data.now,
    })
}

fn agent_behind(data: &Snapshot, node: &Node, current: &str) -> Firing {
    Firing {
        key: format!("agent-behind:{}", node.name),
        rule: RuleKind::AgentBehind,
        subject: Subject::Server(node.name.clone()),
        title: format!("{}: its agent is behind", node.name),
        text: format!(
            "It runs {} and Havn itself {current}. {MIXED}",
            node.agent_version
        ),
        since: data.now,
    }
}

// ---- apps ----

fn down_key(app: &str) -> String {
    format!("app-down:{app}")
}

fn app_down(app: &str, since: Timestamp) -> Firing {
    Firing {
        key: down_key(app),
        rule: RuleKind::AppDown,
        subject: Subject::App(app.to_owned()),
        title: format!("{app} has nothing running"),
        text: "No container of it is running, so every request fails. Look at its last deploy, its logs, and whether a server has room for it.".to_owned(),
        since,
    }
}

fn restart_loop(restarted: &Restarted) -> Firing {
    let Restarted { app, process, .. } = restarted;
    let how = match restarted.exit {
        Some(137) => {
            "the last ending with exit code 137: killed for using too much memory".to_owned()
        }
        Some(code) => format!("the last ending with exit code {code}"),
        None => "for a reason Havn did not see".to_owned(),
    };
    Firing {
        key: format!("restart-loop:{app}/{process}"),
        rule: RuleKind::RestartLoop,
        subject: Subject::App(app.clone()),
        title: format!("{app} / {process} is in a restart loop"),
        text: format!(
            "{} restarts of a container in the last 10 minutes, {how}. Whatever it was doing each time is lost or started over. Restarts caused by a deploy are not counted.",
            restarted.times
        ),
        since: restarted.since,
    }
}

/// The newest deploy of `app` that went through or failed. One that is
/// under way or was called off says nothing about whether the app deploys.
fn last_outcome<'a>(data: &'a Snapshot, app: &str) -> Option<&'a Deploy> {
    data.deploys
        .iter()
        .filter(|deploy| {
            deploy.app == app
                && matches!(
                    deploy.state,
                    DeployState::Succeeded | DeployState::Failed { .. }
                )
        })
        .max_by_key(|deploy| deploy.id)
}

fn failed_deploy(data: &Snapshot, app: &App) -> Option<Firing> {
    let deploy = last_outcome(data, &app.name)?;
    let DeployState::Failed { reason } = &deploy.state else {
        return None;
    };
    let still = match app.live {
        None => "Nothing was live before, so nothing serves.".to_owned(),
        Some(live) if app.stopped => {
            format!("v{live} is still its release, but the app is stopped, so nothing serves.")
        }
        Some(live) if deploy.stopped_old() => {
            format!("v{live} was stopped for it, and starts again.")
        }
        Some(live) => format!("v{live} was not touched and still serves."),
    };
    Some(Firing {
        // Each failure is news of its own, so the deploy is in the key.
        key: format!("deploy-failed:{}:{}", app.name, deploy.id),
        rule: RuleKind::DeployFailed,
        subject: Subject::Deploy {
            app: app.name.clone(),
            id: deploy.id,
        },
        title: format!("{}: the deploy of v{} failed", app.name, deploy.release),
        text: format!("{}. {still}", reason.trim_end_matches('.')),
        since: deploy.ended.unwrap_or(deploy.started),
    })
}

// ---- jobs ----

fn job_key(job: &Job) -> String {
    format!("job-failed:{}/{}", job.app, job.spec.name)
}

/// The run `job` failed for good with: its tries are used up, or it could
/// not start and nothing makes up for it, now or once the run before it has
/// ended. Once an alert
/// says so, only a run that succeeds ends it: one that is going or is being
/// tried again says nothing yet.
fn failed_for_good<'a>(data: &'a Snapshot, job: &'a Job) -> Option<&'a Run> {
    let run = data.work.last_outcome(job)?;
    if !run.state.went_wrong() {
        return None;
    }
    let raised = is_raised(data, &job_key(job));
    let made_up_for = || {
        let mut runs = data.work.runs_of(&job.app, &job.spec.name);
        let waits = job.waiting && job.spec.catch_up;
        waits
            || runs.any(|run| {
                run.state.is_running() && matches!(run.trigger, Trigger::Retry | Trigger::CatchUp)
            })
    };
    let for_good = match run.state {
        RunState::Missed { .. } => !made_up_for(),
        RunState::Lost { .. } => true,
        _ => run.attempt > job.spec.retries,
    };
    (raised || for_good).then_some(run)
}

fn failed_job(data: &Snapshot, job: &Job) -> Option<Firing> {
    if !job.spec.alert {
        return None;
    }
    let run = failed_for_good(data, job)?;
    let how = match &run.state {
        RunState::Missed { why } => format!("could not start: {}", why.trim_end_matches('.')),
        RunState::TimedOut => {
            let minutes = job.spec.timeout_minutes;
            format!("was stopped for taking longer than {minutes} min")
        }
        RunState::Failed { exit } => format!("ended with exit code {exit}"),
        RunState::Lost { why } => format!("was lost: {why}"),
        other => other.label(),
    };
    let tries = match run.attempt {
        1 => String::new(),
        tries => format!(", at try {tries}"),
    };
    let next = if job.paused {
        "It is paused, so it does not run again by itself."
    } else {
        "It runs again at its next time on the schedule."
    };
    Some(Firing {
        key: job_key(job),
        rule: RuleKind::JobFailed,
        subject: Subject::App(job.app.clone()),
        title: match &run.state {
            RunState::Lost { .. } => format!("{}: a run of {} was lost", job.app, job.spec.name),
            _ => format!("{}: the job {} failed", job.app, job.spec.name),
        },
        text: format!("Its last run {how}{tries}. {next}"),
        since: run.ended.unwrap_or(run.started),
    })
}

// ---- a restored Havn ----

fn forgotten_restore(data: &Snapshot) -> Option<Firing> {
    let since = data.system.restored.as_ref()?.at;
    if data.now.as_millis() - since.as_millis() < HELD_BACK_MS {
        return None;
    }
    Some(Firing {
        key: HOLDS_BACK.to_owned(),
        rule: RuleKind::BackupFailing,
        subject: Subject::Nothing,
        title: "This Havn has not taken over yet, so nothing is backed up".to_owned(),
        text: "It was restored from a backup and holds back since: it makes no backups by itself and copies none to the backup targets. Once the old Havn is off for good and the data of your apps is back, press Take over on the page Havn itself.".to_owned(),
        since,
    })
}

// ---- Havn's own backup ----

fn failing_backup(backup: &Backup) -> Option<Firing> {
    let (since, why) = backup.failing.as_ref()?;
    let lost = if backup.last.is_some() {
        "what changed since the last good backup is on this server only"
    } else {
        "there is no good backup"
    };
    Some(Firing {
        key: BACKUP.to_owned(),
        rule: RuleKind::BackupFailing,
        subject: Subject::Nothing,
        title: "Havn's own data is not being backed up".to_owned(),
        text: format!("{why} Havn tries again every hour; until one works, {lost}."),
        since: *since,
    })
}

fn unreadable_backup(backup: &Backup) -> Option<Firing> {
    let (at, why) = backup.restore_failed.as_ref()?;
    Some(Firing {
        key: RESTORE_TEST.to_owned(),
        rule: RuleKind::BackupFailing,
        subject: Subject::Nothing,
        title: "Havn's newest backup could not be read back".to_owned(),
        text: format!(
            "The restore test failed: {}. Until one works, do not count on rebuilding Havn from it. Havn tests again after the next backup.",
            why.trim_end_matches('.')
        ),
        since: *at,
    })
}

fn failing_copies(data: &Snapshot) -> Option<Firing> {
    let (since, why) = data.databases.copy_failing.as_ref()?;
    let address = data.databases.elsewhere()?;
    // One that was restored copies nothing until it takes over. It looks there.
    let (title, text) = if data.system.holds_back() {
        (
            format!("Havn cannot look at {address}"),
            format!(
                "What the old Havn sent there last is in no list yet: {why}. Havn tries again every 10 minutes."
            ),
        )
    } else {
        (
            format!("Nothing is copied to {address}"),
            format!(
                "Copying backups there fails: {why}. Backups are still taken, but the new ones are on this server only. Havn tries again every 10 minutes."
            ),
        )
    };
    Some(Firing {
        key: COPIES.to_owned(),
        rule: RuleKind::BackupFailing,
        subject: Subject::Nothing,
        title,
        text,
        since: *since,
    })
}

fn failing_buckets(storage: &storage::Data) -> Option<Firing> {
    let failing: Vec<(&str, &(Timestamp, String))> = storage
        .buckets
        .iter()
        .filter_map(|bucket| Some((bucket.name.as_str(), bucket.copy_failing.as_ref()?)))
        .collect();
    let (name, (_, why)) = failing.first()?;
    let since = failing.iter().map(|(_, (since, _))| *since).min()?;
    let title = match failing.len() {
        1 => format!("The bucket {name} is not copied"),
        more => format!("{more} buckets are not copied"),
    };
    Some(Firing {
        key: BUCKETS.to_owned(),
        rule: RuleKind::BackupFailing,
        subject: Subject::Nothing,
        title,
        text: format!(
            "Copying {name} to the backup target fails: {why}. What is in it is on this server only. Havn tries again every 10 minutes."
        ),
        since,
    })
}

/// Volumes without a good backup of last night, or since.
fn failing_volumes(data: &Snapshot) -> Option<Firing> {
    data.databases.target.as_ref()?;
    let volumes = data.volumes.list.iter();
    let kept = volumes.filter(|held| held.nightly && held.deleted.is_none());
    let failing = kept.filter_map(|held| Some((held.name(), held.last_failed()?)));
    not_backed_up(VOLUMES, "volume", failing.collect())
}

/// Databases without one.
fn failing_databases(databases: &databases::Data) -> Option<Firing> {
    databases.target.as_ref()?;
    let kept = databases.list.iter().filter(|database| database.nightly);
    let failing = kept.filter_map(|database| {
        let failed = last_failed(&database.backups)?;
        Some((database.name.as_str(), failed))
    });
    not_backed_up(DATABASES, "database", failing.collect())
}

/// The alert `key` about those `failing`, each with when its last backup was
/// due and why there is none. Each is a `what`.
fn not_backed_up(key: &str, what: &str, failing: Vec<(&str, (Timestamp, &str))>) -> Option<Firing> {
    let (name, (_, why)) = failing.first()?;
    let since = failing.iter().map(|(_, (at, _))| *at).min()?;
    let title = match failing.len() {
        1 => format!("The {what} {name} was not backed up"),
        more => format!("{more} {what}s were not backed up"),
    };
    Some(Firing {
        key: key.to_owned(),
        rule: RuleKind::BackupFailing,
        subject: Subject::Nothing,
        title,
        text: format!(
            "The last backup of {name} was not taken: {why}. Its earlier backups are still there. Take one by hand once the cause is gone, or Havn tries again next night."
        ),
        since,
    })
}

/// Databases whose newest backup could not be restored when that was tried.
fn failing_restore_tests(databases: &databases::Data) -> Option<Firing> {
    let failing: Vec<(&str, &RestoreTest)> = databases
        .list
        .iter()
        .filter_map(|database| Some((database.name.as_str(), database.restore_test.as_ref()?)))
        .filter(|(_, test)| !test.ok)
        .collect();
    let (name, test) = failing.first()?;
    let since = failing.iter().map(|(_, test)| test.at).min()?;
    let title = match failing.len() {
        1 => format!("A backup of the database {name} could not be restored"),
        more => format!("Backups of {more} databases could not be restored"),
    };
    Some(Firing {
        key: DATABASE_TESTS.to_owned(),
        rule: RuleKind::BackupFailing,
        subject: Subject::Nothing,
        title,
        text: format!(
            "The restore test of backup {} of {name} failed. {} Do not count on that backup: take another one and test it. Otherwise Havn tests the newest one on Sunday night.",
            test.backup, test.note
        ),
        since,
    })
}

// ---- certificates ----

fn ending_certificate(data: &Snapshot, domain: &Domain, within_ms: i64) -> Option<Firing> {
    let now = data.now;
    let left_ms = domain.cert.expires()?.as_millis() - now.as_millis();
    if left_ms > within_ms {
        return None;
    }
    let (ends, visitors) = match left_ms.div_euclid(DAY_MS) {
        ..0 => (
            "has ended".to_owned(),
            "Browsers show visitors a warning instead of the page.",
        ),
        days => (
            match days {
                0 => "ends within a day".to_owned(),
                1 => "ends in 1 day".to_owned(),
                days => format!("ends in {days} days"),
            },
            "After that, browsers warn visitors away.",
        ),
    };
    Some(Firing {
        key: format!("{CERTIFICATE}{}", domain.host),
        rule: RuleKind::CertificateEnding,
        subject: match data.config.owner_of(&domain.host) {
            None | Some(HAVN) => Subject::Nothing,
            Some(app) => Subject::App(app.to_owned()),
        },
        title: format!("{}: its certificate {ends}", domain.host),
        text: format!("{visitors} {}", not_renewed(data, domain)),
        since: now,
    })
}

/// What stands in the way of a new certificate for `domain`.
fn not_renewed(data: &Snapshot, domain: &Domain) -> String {
    if let Some(why) = data.config.unproven(domain) {
        return format!("It is not renewed: {why}.");
    }
    let uploaded = matches!(domain.cert, Cert::Own { .. });
    match domain.last_failure() {
        // The DNS provider can be what stands in the way of a wildcard.
        Some(failing) => format!(
            "{}: {}. Havn keeps trying.",
            if domain.is_wildcard() {
                "Havn could not get a new one"
            } else {
                "Let's Encrypt refused a new one"
            },
            failing.reason.trim_end_matches('.')
        ),
        None if uploaded && !domain.switching => {
            "It was uploaded, and Havn does not renew it: upload a new one.".to_owned()
        }
        None => {
            "Havn has not got a new one yet: the page about the domain says what is in the way."
                .to_owned()
        }
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::clock::{Zone, utc};
    use crate::data::alerts::Rule;
    use crate::data::config::{AppConfig, DomainState, Failing};
    use crate::data::databases::BackupState;
    use crate::data::system::Restored;
    use crate::data::work::{JobSpec, Overlap};
    use havn_types::ByteSize;
    use std::time::Duration;

    fn now() -> Timestamp {
        utc(2026, 12, 19, 15, 58, 0)
    }

    #[test]
    fn a_restored_havn_that_nobody_has_take_over_says_so() {
        let mut data = Snapshot::empty(now());
        data.alerts.rules = vec![Rule::standard(RuleKind::BackupFailing)];
        let restored = |hours: u64| Restored {
            at: now().minus(Duration::from_secs(hours * 3_600)),
            from: "/mnt/backups".to_owned(),
        };
        let fires = |data: &Snapshot| firing(data).len();
        assert_eq!(fires(&data), 0);
        data.system.was_restored(restored(47));
        assert_eq!(fires(&data), 0, "somebody may be at it");
        data.system.was_restored(restored(48));
        assert_eq!(fires(&data), 1);
        data.system.take_over().unwrap();
        assert_eq!(fires(&data), 0);
    }

    /// One app with one domain, whose certificate is `cert`.
    fn with(cert: Cert) -> Snapshot {
        let mut data = Snapshot::empty(now());
        data.alerts.rules = vec![Rule {
            kind: RuleKind::CertificateEnding,
            on: true,
            threshold: 14,
        }];
        let mut config = AppConfig::new("shop");
        config.domains.push(Domain {
            host: "shop.example.com".to_owned(),
            added: now(),
            state: DomainState::Serving,
            cert,
            switching: false,
            switch_failing: None,
            to_https: true,
        });
        data.config.apps.push(config);
        data
    }

    fn own(expires: Timestamp) -> Cert {
        Cert::Own {
            issuer: "DigiCert".to_owned(),
            expires,
        }
    }

    /// What fires with nothing counted beside the snapshot.
    fn firing(data: &Snapshot) -> Vec<Firing> {
        super::firing(data, &BTreeMap::new(), &[])
    }

    /// The title and the text of the one alert there is.
    fn said(data: &Snapshot) -> (String, String) {
        let mut found = firing(data);
        assert_eq!(found.len(), 1);
        let firing = found.remove(0);
        assert_eq!(firing.key, "certificate:shop.example.com");
        (firing.title, firing.text)
    }

    #[test]
    fn a_database_without_a_good_backup_is_told_and_so_is_one_that_cannot_be_restored() {
        let mut data = Snapshot::empty(now());
        data.alerts.rules = vec![Rule::standard(RuleKind::BackupFailing)];
        data.databases.target = Some("/var/lib/havn/backups".to_owned());
        let database = |name: &str| {
            let (kind, some) = (databases::Kind::Postgres, ByteSize::gib(1));
            databases::Database::new(name, kind, "18.7", "local", some, some, now())
        };
        data.databases.list = vec![database("shop-db"), database("crm-db")];
        let backup = |id, state| databases::Backup {
            id,
            at: now(),
            kind: databases::BackupKind::Nightly,
            size: ByteSize(0),
            state,
            tested: None,
            copied: None,
            version: None,
        };
        let missed = BackupState::Missed("fra-1 was not reporting".to_owned());
        let list = &mut data.databases.list;
        list[1].backups = vec![backup(2, missed), backup(1, BackupState::Done)];
        list[0].restore_test = Some(RestoreTest {
            at: now(),
            backup: 1,
            ok: false,
            note: "It broke off.".to_owned(),
        });
        let found = firing(&data);
        let titles: Vec<&str> = found.iter().map(|firing| firing.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "The database crm-db was not backed up",
                "A backup of the database shop-db could not be restored"
            ]
        );
        assert!(found[0].text.contains(": fra-1 was not reporting."));
        assert!(
            found[1]
                .text
                .contains("backup 1 of shop-db failed. It broke off.")
        );

        // Nobody asked for a backup of it every night.
        data.databases.list[1].nightly = false;
        assert_eq!(firing(&data).len(), 1);
        let list = &mut data.databases.list;
        list[1].nightly = true;
        list[1].backups.insert(0, backup(3, BackupState::Done));
        list[0].restore_test = None;
        assert!(firing(&data).is_empty());
    }

    #[test]
    fn a_job_failed_for_good_once_nothing_can_make_up_for_it() {
        let mut data = Snapshot::empty(now());
        data.alerts.rules = vec![Rule::standard(RuleKind::JobFailed)];
        data.work.jobs.push(Job {
            app: "shop".to_owned(),
            spec: JobSpec {
                name: "export".to_owned(),
                command: "bin/export".to_owned(),
                cron: "0 * * * *".to_owned(),
                zone: Zone::Utc,
                overlap: Overlap::Wait,
                timeout_minutes: 90,
                retries: 1,
                alert: true,
                catch_up: true,
            },
            paused: false,
            by: "admin".to_owned(),
            changed: now(),
            first_run: 1,
            next: None,
            served: None,
            owed: false,
            waiting: false,
        });
        let run = |state: &RunState, trigger, attempt| Run {
            id: 1,
            app: "shop".to_owned(),
            job: "export".to_owned(),
            command: "bin/export".to_owned(),
            trigger,
            by: String::new(),
            started: now(),
            ended: (!state.is_running()).then(now),
            state: state.clone(),
            attempt,
            node: "local".to_owned(),
            times: 1,
        };
        let mut fires = |runs: &[Run]| {
            data.work.runs = runs.to_vec();
            !firing(&data).is_empty()
        };
        let next = run(&RunState::Running, Trigger::Schedule, 1);
        let retry = run(&RunState::Running, Trigger::Retry, 2);
        let catch_up = run(&RunState::Running, Trigger::CatchUp, 1);

        let first_try = run(&RunState::TimedOut, Trigger::Schedule, 1);
        assert!(!fires(&[first_try]), "it has a try left");
        let last_try = run(&RunState::TimedOut, Trigger::Retry, 2);
        // The run that waited for it starts as it ends, every time.
        assert!(fires(&[next.clone(), last_try.clone()]));

        let why = "no server could take it".to_owned();
        let missed = run(&RunState::Missed { why }, Trigger::Schedule, 1);
        assert!(fires(&[next, missed.clone()]));
        assert!(!fires(&[catch_up, missed.clone()]), "being made up for");
        assert!(!fires(&[retry, missed.clone()]), "being tried again");

        // The run that makes up for it waits for the one before to end.
        let before = run(&RunState::Running, Trigger::Schedule, 1);
        data.work.runs = vec![missed, before];
        data.work.jobs[0].waiting = true;
        assert!(firing(&data).is_empty(), "about to be made up for");
        data.work.jobs[0].waiting = false;
        assert!(!firing(&data).is_empty());

        // Another job had the name before, and that one failed.
        data.work.jobs[0].first_run = 2;
        data.work.runs = vec![last_try];
        assert!(firing(&data).is_empty());
    }

    #[test]
    fn a_certificate_is_said_to_end_from_the_threshold_on() {
        let early = with(own(utc(2027, 1, 2, 15, 58, 1)));
        assert!(firing(&early).is_empty(), "14 days and a second");
        let mut data = with(own(utc(2027, 1, 2, 15, 58, 0)));
        let (title, text) = said(&data);
        assert_eq!(title, "shop.example.com: its certificate ends in 14 days");
        assert_eq!(
            text,
            "After that, browsers warn visitors away. It was uploaded, and Havn does not renew it: upload a new one."
        );
        data.alerts.rules[0].on = false;
        assert!(firing(&data).is_empty(), "the rule is off");

        let title = |expires| said(&with(own(expires))).0;
        assert!(title(utc(2026, 12, 20, 16, 0, 0)).ends_with("ends in 1 day"));
        assert!(title(utc(2026, 12, 20, 15, 0, 0)).ends_with("ends within a day"));
        assert!(title(utc(2026, 12, 19, 15, 0, 0)).ends_with("has ended"));
    }

    #[test]
    fn a_certificate_that_is_not_renewed_says_why() {
        let failing = |failing| Cert::LetsEncrypt {
            expires: utc(2026, 12, 25, 0, 0, 0),
            failing,
        };
        let refused = Failing {
            since: now(),
            reason: "port 80 did not answer.".to_owned(),
            next_try: now(),
        };
        let (_, text) = said(&with(failing(Some(refused.clone()))));
        let reason = "Let's Encrypt refused a new one: port 80 did not answer. Havn keeps trying.";
        assert!(text.ends_with(reason), "{text}");
        let (_, text) = said(&with(failing(None)));
        assert!(text.contains("the page about the domain"), "{text}");

        // An uploaded one that Let's Encrypt is to take over from.
        let mut data = with(own(utc(2026, 12, 25, 0, 0, 0)));
        data.config.apps[0].domains[0].switching = true;
        data.config.apps[0].domains[0].switch_failing = Some(refused);
        assert!(said(&data).1.ends_with(reason));
    }

    #[test]
    fn a_certificate_alert_is_over_when_renewed_or_when_the_domain_goes() {
        let mut data = with(own(utc(2027, 6, 1, 0, 0, 0)));
        let key = "certificate:shop.example.com";
        assert_eq!(
            over(&data, key),
            "Its certificate no longer ends that soon."
        );
        data.config.apps[0].domains.clear();
        assert_eq!(over(&data, key), "The domain was removed.");
    }
}
