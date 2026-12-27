//! The release command: run once in a container of the new release before
//! anything goes live, its output in the deploy's log.
//!
//! The container is a one-off one ([`once`]), so a restart of Havn finds it
//! again, running or ended. It is never run a second time by itself: it is
//! asked for only once a state that knows of it is on disk
//! ([`World::op_once_saved`]). What a crash can lose after that is how it
//! ended, and then the deploy fails and says so.
//!
//! Its step runs from when the container is asked for, which includes
//! fetching the image. It has a start from when the command began, and only
//! then is it said that the database may have changed.

use havn_ui_contract::data::cluster::reasons_text;
use havn_ui_contract::data::deploys::{StepKind, StepProgress, release_command};

use super::{fail, fail_before_start, finish, log};
use crate::work::once::{self, Ending, Purpose, Task};
use crate::world::World;

const KIND: StepKind = StepKind::ReleaseCommand;

/// Asks for its container for deploy `id`, unless the release would have
/// nowhere to go afterwards: what it does to a database cannot be undone.
pub fn begin(world: &mut World, id: u32) {
    let Some(deploy) = world.deploy(id) else {
        return;
    };
    let (version, command) = (deploy.release, deploy.release_command.clone());
    let Ok(app) = world.app(&deploy.app).cloned() else {
        return;
    };
    let Some(release) = app.release(version) else {
        return;
    };
    let earlier: Vec<String> = once::release_commands(world, &app.name)
        .map(str::to_owned)
        .collect();
    let (gone, there): (Vec<_>, Vec<_>) = earlier
        .into_iter()
        .partition(|server| world.data.is_out_of_sight(server));
    if let Some(server) = there.first() {
        let line =
            format!("Waiting for the release command of an earlier deploy to stop on {server}.");
        return super::wait(world, id, KIND, &line);
    }
    let room = super::check_room(world, deploy).and_then(|()| {
        let room = world.data.place(&app, &app.release_one_off());
        room.map_err(|reasons| {
            let reasons = reasons_text(&reasons);
            format!("No server has room for the release command: {reasons}.")
        })
    });
    let node = match room {
        Ok(node) => node,
        Err(reason) => {
            return fail_before_start(world, id, release_command::NO_ROOM, reason);
        }
    };
    let deploy = world.deploy_mut(id);
    if let Some(step) = deploy.and_then(|deploy| deploy.step_mut(KIND)) {
        step.progress = StepProgress::Running;
        release_command::PREPARING.clone_into(&mut step.detail);
    }
    for server in gone {
        let line = format!(
            "The release command of an earlier deploy may still run on {server}, which does not report."
        );
        log(world, id, KIND, &line, true);
    }
    log(world, id, KIND, release_command::PREPARING, false);
    once::start(
        world,
        node,
        &app,
        release,
        Task {
            key: format!("{}-release-{id}", app.name),
            purpose: Purpose::Release(id),
            command: &command,
            longest_secs: release_command::LONGEST_SECS,
        },
    );
}

/// The one-off container `key` is not asked for yet: the state could not be
/// saved.
pub(crate) fn held(world: &mut World, server: &str, key: &str) {
    if let Some(Purpose::Release(id)) = once::purpose_of(world, server, key) {
        super::wait(world, id, KIND, release_command::NOT_SAVED);
    }
}

/// The deploy is over: what is left of its release command stops.
pub fn stop(world: &mut World, id: u32) {
    once::stop(world, Purpose::Release(id));
}

/// Takes in which release commands began. One may turn out to have done so
/// just before its deploy was called off.
pub(crate) fn started(world: &mut World, purposes: &[Purpose]) {
    let now = world.now();
    for purpose in purposes {
        let Purpose::Release(id) = *purpose else {
            continue;
        };
        let Some(deploy) = world.deploy_mut(id) else {
            continue;
        };
        let command = deploy.release_command.clone();
        let over = !deploy.state.is_active();
        let Some(step) = deploy.step_mut(KIND) else {
            continue;
        };
        step.started = Some(now);
        if over {
            let (begun, undo) = (
                release_command::BEGUN_AFTER_ALL,
                release_command::CANNOT_UNDO,
            );
            log(world, id, KIND, &format!("{begun} {undo}"), true);
        } else {
            let line = release_command::begins(&command);
            step.detail = command;
            log(world, id, KIND, &line, false);
        }
    }
}

/// Takes in how release commands ended.
pub(crate) fn ended(world: &mut World, endings: &[(Purpose, Ending)]) {
    let now = world.now();
    for (purpose, ending) in endings {
        let Purpose::Release(id) = *purpose else {
            continue;
        };
        // Before its container goes, so that a restart knows how it ended.
        world.save_now = true;
        let deploy = world.deploy_mut(id);
        let Some(step) = deploy.and_then(|deploy| deploy.step_mut(KIND)) else {
            continue;
        };
        if step.progress != StepProgress::Running {
            continue;
        }
        let reason = match ending {
            Ending::Exited(0) => {
                finish(world, id, KIND);
                continue;
            }
            Ending::Exited(code) => release_command::exited(*code),
            Ending::TimedOut => release_command::too_long(step.started.is_some()),
            Ending::DidNotStart(why) => format!("The release command did not start: {why}."),
            Ending::Vanished { by } => {
                // It may have begun without Havn seeing it.
                step.started.get_or_insert(now);
                format!(
                    "Havn does not know how the release command ended: its container went away, taken by {by}. It is not run again by itself. {}",
                    release_command::CANNOT_UNDO
                )
            }
            Ending::Lost { server } => {
                step.started.get_or_insert(now);
                format!(
                    "Havn does not know how the release command ended: {server} stopped reporting. The command may still run there, and is not run again by itself. {}",
                    release_command::CANNOT_UNDO
                )
            }
        };
        fail(world, id, reason);
    }
}
