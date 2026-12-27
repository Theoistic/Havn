//! What pushing code to Havn does to the world.
//!
//! An app set up for it is deployed when its branch is pushed. Before Git
//! takes a push in, the state says so, with where every branch was: Havn may
//! stop at any moment, and what arrived is then deployed when it starts
//! again. That note goes with the same save that keeps the deploy.

use havn_types::AppName;
use havn_ui_contract::data::audit;
use havn_ui_contract::data::deploys::{Cmd, NO_GIT, Setup, Source, short_commit};
use havn_ui_contract::data::{Command, Describe, Refusal, Why};
use serde::{Deserialize, Serialize};

use super::Job;
use super::pusher::Pusher;
use super::repositories::Branches;
use crate::identity;
use crate::world::World;

/// How soon Havn looks again at a repository it could not read.
const LOOK_AGAIN_SECS: i64 = 60;

/// A push that is being taken in: whose it is, and where the branches were
/// before it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Arriving {
    by: Pusher,
    before: Branches,
}

/// What came of a push: what to tell who pushed, and the deploy it started.
#[derive(Debug, Default)]
pub(super) struct Arrived {
    pub lines: Vec<String>,
    pub deploy: Option<u32>,
}

/// Havn has started: what it knew of the pushed branches may be old, for a
/// state restored from a backup comes without the repositories.
pub(super) fn start(world: &mut World) {
    for app in pushed_apps(world) {
        world.data.work.upstream_mut(&app).looked = None;
    }
}

/// The apps set up for pushes, those that nobody ever set up included.
fn pushed_apps(world: &World) -> Vec<String> {
    let apps = world.data.apps.iter().map(|app| app.name.clone());
    apps.filter(|app| world.data.work.setup(app).source == Source::GitPush)
        .collect()
}

/// Refuses a deploy of `setup`, which takes what was pushed, when nothing
/// can be there.
pub(super) fn check(world: &World, setup: &Setup) -> Result<(), Refusal> {
    if world.setting.repositories.is_none() {
        return Err(Refusal::new(Why::Refused, NO_GIT));
    }
    if world.data.work.upstream(&setup.app).nothing_pushed() {
        return Err(Refusal::new(Why::Missing, setup.nothing_pushed()));
    }
    Ok(())
}

/// A push of `app` is about to be taken in, and `before` is where the
/// branches are.
pub(super) fn begin(
    world: &mut World,
    by: Pusher,
    app: &str,
    before: Branches,
) -> Result<(), Refusal> {
    world.app(app)?;
    // What came of one that a restart cut off is still its pusher's.
    if world.builds.arriving.contains_key(app) {
        arrived(world, app, Ok(before.clone()));
    }
    let arriving = Arriving { by, before };
    world.builds.arriving.insert(app.to_owned(), arriving);
    world.builds.receiving.insert(app.to_owned());
    Ok(())
}

/// The push of `app` that [`begin`] noted is over, and the branches are at
/// `after` now: deploys the app if its branch moved.
pub(super) fn arrived(world: &mut World, app: &str, after: Result<Branches, String>) -> Arrived {
    world.builds.receiving.remove(app);
    let mut told = Arrived::default();
    if world.data.app(app).is_none() {
        let line = format!("{app} was deleted meanwhile, and with it what was pushed.");
        told.lines.push(line);
        return told;
    }
    let after = match after {
        Ok(after) => after,
        Err(error) => {
            // The note stays: the next look finds what arrived.
            let line = format!(
                "Havn could not look at what was pushed: {error}. It tries again by itself, and deploys it then."
            );
            told.lines.push(line);
            return told;
        }
    };
    let Some(arriving) = world.builds.arriving.remove(app) else {
        return told;
    };
    let before = arriving.before;
    let setup = world.data.work.setup(app);
    let moved: Vec<(&String, Option<&String>)> = before
        .keys()
        .chain(after.keys().filter(|branch| !before.contains_key(*branch)))
        .map(|branch| (branch, after.get(branch)))
        .filter(|(branch, commit)| before.get(*branch) != *commit)
        .collect();
    if moved.is_empty() {
        return told;
    }
    let pushed: Vec<String> = moved
        .iter()
        .map(|(branch, commit)| match commit {
            Some(commit) => format!("{branch} {}", short_commit(commit)),
            None => format!("{branch} deleted"),
        })
        .collect();
    identity::write(
        world,
        &arriving.by.actor(),
        "push",
        &format!("{app}, {}", pushed.join(", ")),
        audit::Result::Succeeded,
        "",
    );
    let deployed = setup.source == Source::GitPush;
    for (branch, commit) in moved {
        match commit {
            Some(commit) if *branch == setup.branch && deployed => {
                saw(world, app, Some(commit.clone()));
                deploy(world, &arriving.by, &setup, commit, &mut told);
            }
            None if *branch == setup.branch && deployed => saw(world, app, None),
            Some(_) if deployed => told.lines.push(format!(
                "{branch} is kept and not deployed: {app} deploys {}.",
                setup.branch
            )),
            _ => {}
        }
    }
    if !deployed {
        told.lines.push(format!(
            "Kept and not deployed: the source of {app} is \"{}\". Choose \"{}\" on its deploy page to deploy what is pushed.",
            setup.source.label(),
            Source::GitPush.label()
        ));
    }
    told
}

/// Deploys `commit`, which was just pushed to the branch of `setup`.
fn deploy(world: &mut World, by: &Pusher, setup: &Setup, commit: &str, told: &mut Arrived) {
    let app = &setup.app;
    let (branch, short) = (&setup.branch, short_commit(commit));
    let start = Command::Deploys(Cmd::Start {
        app: app.clone(),
        source: setup.source_line(),
        anyway: false,
    });
    let started = match by.check(world, app, &start) {
        Ok(()) => world.execute(&by.actor(), start),
        Err(refusal) => {
            let start = start.describe();
            let denied = audit::Result::Denied(refusal.message.clone());
            identity::write(world, &by.actor(), start.action, &start.target, denied, "");
            Err(refusal)
        }
    };
    match started {
        Ok(receipt) => {
            told.deploy = receipt.deploy;
            if let Some(id) = receipt.deploy {
                told.lines
                    .push(format!("Deploying {branch} at {short} as deploy {id}."));
            }
        }
        Err(refusal) => told.lines.extend([
            format!("Not deployed: {}", refusal.message),
            format!("{short} is kept: \"Deploy now\" on the deploy page of {app} deploys it."),
        ]),
    }
}

/// The newest commit pushed to the branch of `app` is `head`.
pub(super) fn saw(world: &mut World, app: &str, head: Option<String>) {
    let now = world.now();
    let upstream = world.data.work.upstream_mut(app);
    upstream.head = head;
    upstream.looked = Some(now);
    upstream.trouble = None;
}

/// Looks at the repositories where it is not known what was pushed: after a
/// start, after another branch was chosen, where the last look failed, and
/// where a push was cut off by a restart.
pub(super) fn tick(world: &mut World) {
    if world.setting.repositories.is_none() {
        return;
    }
    let mut unknown = pushed_apps(world);
    unknown.retain(|app| {
        let known = world.data.work.upstream(app);
        known.looked.is_none() || known.trouble.is_some()
    });
    unknown.extend(world.builds.arriving.keys().cloned());
    for app in unknown {
        let looked = world.data.work.upstream(&app).looked;
        let due = looked.is_none_or(|looked| world.since(looked) >= LOOK_AGAIN_SECS);
        if due
            && !world.builds.receiving.contains(&app)
            && let Ok(name) = AppName::parse(&app)
            && world.builds.looking.insert(app)
        {
            world.builds.jobs.push(Job::LookAtPushed { app: name });
        }
    }
}

/// Takes in where the branches of `app`'s repository are.
pub(super) fn found(world: &mut World, app: &str, branches: Result<Branches, String>) {
    if world.data.app(app).is_none() || world.builds.receiving.contains(app) {
        return;
    }
    let setup = world.data.work.setup(app);
    let cut_off = world.builds.arriving.contains_key(app);
    // A push that came after Havn looked knew better.
    let known = world.data.work.upstream(app);
    if !cut_off && known.looked.is_some() && known.trouble.is_none() {
        return;
    }
    match branches {
        Ok(branches) => {
            if setup.source == Source::GitPush {
                saw(world, app, branches.get(&setup.branch).cloned());
            }
            if cut_off {
                arrived(world, app, Ok(branches));
            }
        }
        Err(trouble) => {
            let now = world.now();
            let upstream = world.data.work.upstream_mut(app);
            upstream.looked = Some(now);
            upstream.trouble = Some(trouble);
        }
    }
}

/// What was pushed to `app` goes, with the app or before a new one of that
/// name is made.
pub(crate) fn remove(world: &mut World, app: &str) -> Result<(), Refusal> {
    let (Some(repositories), Ok(name)) = (&world.setting.repositories, AppName::parse(app)) else {
        return Ok(());
    };
    repositories.remove(&name).map_err(|error| {
        Refusal::new(
            Why::Failed,
            format!("The code pushed to {app} could not be removed: {error}. Nothing was changed."),
        )
    })
}
