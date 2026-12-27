//! How each app is deployed: where its code comes from.
//!
//! Every source can be chosen, is checked with the same words the form
//! uses, and is kept. An image, a Git repository and what is pushed to Havn
//! can be deployed (the last two built by the container engine,
//! `builds.rs`); compose files cannot yet, and a deploy of one says so.

use havn_ui_contract::data::deploys::{Setup, Source, repository_host};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};

use crate::world::World;

/// Keeps `setup` as how its app is deployed from the next deploy on.
pub fn configure(world: &mut World, setup: Setup) -> Outcome {
    world.app(&setup.app)?;
    if let Some((_, problem)) = setup.problems().into_iter().next() {
        return Err(Refusal::new(Why::Invalid, problem));
    }
    let before = world.data.work.setup(&setup.app);
    let branch_of = |setup: &Setup| {
        let pushed = setup.source == Source::GitPush;
        (pushed, setup.repository.clone(), setup.branch.clone())
    };
    if branch_of(&before) != branch_of(&setup) {
        crate::builds::forget_head(world, &setup.app);
    }
    // The token was given for the server the address named. Another one
    // must not get it: whoever runs that server would then have it.
    let moved = repository_host(&before.repository) != repository_host(&setup.repository);
    let forgotten = moved && crate::builds::forget_token(world, &setup.app);
    let setups = &mut world.data.work.deploy_setups;
    setups.retain(|known| known.app != setup.app);
    setups.push(setup);
    Ok(Receipt::note(if forgotten {
        "Saved. It applies from the next deploy. The repository's token was for another server, so it was removed. Give one for this server if the repository is private."
    } else {
        "Saved. It applies from the next deploy."
    }))
}

/// Why a deploy of `app` that needs a build cannot start: no server here
/// builds images for it, or its source is not code that Havn can build: an
/// image, or a compose file for now.
pub fn cannot_build(world: &World, app: &str) -> Refusal {
    let checked = world.app(app);
    let checked = checked.and_then(|app| app.check_builder(&world.data.cluster));
    checked.err().unwrap_or_else(|| {
        let why = match world.data.work.setup(app).source {
            Source::Image => format!(
                "{app} is set up to deploy an image, so there is no code to build. Choose another source on its deploy page first."
            ),
            _ => "Havn cannot build from a compose file yet. Push the code, or deploy from a Git repository or an image built elsewhere.".to_owned(),
        };
        Refusal::new(Why::Refused, why)
    })
}
