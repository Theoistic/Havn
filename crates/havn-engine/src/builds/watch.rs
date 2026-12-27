//! "Deploy when the branch changes": every minute Havn asks which commit
//! the branch of each app that wants it points at, and deploys a commit it
//! has not seen. The first look only learns where the branch is. A commit
//! that comes in a freeze window is deployed when the window ends.

use havn_ui_contract::data::Command;
use havn_ui_contract::data::deploys::{Cmd, Held, Setup, Source};

use super::Job;
use crate::world::{Actor, World};

/// How often each branch is looked at.
const LOOK_EVERY_SECS: i64 = 60;

/// Asks again about every branch that is due, and deploys what waited for
/// the end of a freeze window.
pub(super) fn tick(world: &mut World) {
    let watched: Vec<Setup> = world
        .data
        .work
        .deploy_setups
        .iter()
        .filter(|setup| setup.source == Source::Repository && setup.on_push)
        .filter(|setup| world.data.app(&setup.app).is_some())
        .cloned()
        .collect();
    if world.data.system.frozen(world.now()).is_none() {
        for setup in &watched {
            if world.data.work.upstream(&setup.app).held == Some(Held::Freeze) {
                deploy(world, setup);
            }
        }
    }
    let due: Vec<Setup> = watched
        .into_iter()
        .filter(|setup| !world.builds.looking.contains(&setup.app))
        .filter(|setup| {
            world
                .data
                .work
                .upstream(&setup.app)
                .looked
                .is_none_or(|looked| world.since(looked) >= LOOK_EVERY_SECS)
        })
        .collect();
    for setup in due {
        world.builds.looking.insert(setup.app.clone());
        let repository = super::repository(world, &setup);
        world.builds.jobs.push(Job::Look { repository });
    }
}

/// Takes in where the branch of `app` is, and deploys it if it moved.
pub(super) fn looked(world: &mut World, app: &str, head: Result<String, String>) {
    let now = world.now();
    let setup = world.data.work.setup(app);
    if setup.source != Source::Repository {
        // Another source was chosen while Havn looked.
        return;
    }
    let upstream = world.data.work.upstream_mut(app);
    upstream.looked = Some(now);
    let commit = match head {
        Ok(commit) => commit,
        Err(trouble) => {
            upstream.trouble = Some(trouble);
            return;
        }
    };
    upstream.trouble = None;
    let moved = upstream
        .head
        .replace(commit.clone())
        .is_some_and(|known| known != commit);
    if moved && setup.on_push {
        deploy(world, &setup);
    }
}

/// Deploys the newest commit of `setup`'s branch as Havn. The audit log says
/// how that went, and the app's page why it did not start.
fn deploy(world: &mut World, setup: &Setup) {
    let start = Cmd::Start {
        app: setup.app.clone(),
        source: setup.source_line(),
        anyway: false,
    };
    let started = world.execute(&Actor::havn(), Command::Deploys(start));
    let is_frozen = world.data.system.frozen(world.now()).is_some();
    world.data.work.upstream_mut(&setup.app).held = match started {
        Ok(_) => None,
        Err(_) if is_frozen => Some(Held::Freeze),
        Err(refusal) => Some(Held::Refused(refusal.message)),
    };
}

#[cfg(test)]
mod tests {
    use havn_types::Timestamp;
    use havn_ui_contract::data::apps;

    use super::*;

    #[test]
    fn a_refused_deploy_is_kept_for_people_to_see_and_not_tried_again() {
        let mut world = World::new(Timestamp::from_millis(1_797_695_880_000));
        let name = "shop".to_owned();
        crate::apps::exec(&mut world, apps::Cmd::Create { name }).unwrap();
        let mut setup = Setup::new("shop");
        setup.source = Source::Repository;
        setup.repository = "https://github.com/acme/shop".to_owned();
        crate::work::configure(&mut world, setup).unwrap();

        looked(&mut world, "shop", Ok("4f2c1a9".to_owned()));
        assert_eq!(world.data.work.upstream("shop").held, None);
        // No server is there to build it.
        looked(&mut world, "shop", Ok("9a8b7c6".to_owned()));
        let held = world.data.work.upstream("shop").held;
        assert!(
            matches!(&held, Some(Held::Refused(why)) if why.contains("build")),
            "{held:?}"
        );
        let asked = world.data.audit.len();
        tick(&mut world);
        looked(&mut world, "shop", Ok("9a8b7c6".to_owned()));
        assert_eq!(world.data.audit.len(), asked);
        assert_eq!(world.data.work.upstream("shop").held, held);
    }
}
