//! Installing from the marketplace: an app, all that belongs to it and its
//! first deploy, in one go.
//!
//! What an entry takes is the contract's to say
//! ([`havn_ui_contract::data::market`]). Here it is made with the commands a
//! person would use one after the other, so that nothing about such an app
//! is out of the ordinary.

use havn_ui_contract::data::market::{Install, Plan};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, apps, config as settings};

use crate::world::World;
use crate::{config, databases, deploys, rules, secrets};

pub fn install(world: &mut World, asked: &Install) -> Outcome {
    let plan = world.data.plan_install(asked)?;
    // The deploy comes last. What a rule has against it is said before
    // anything is made.
    let image = Some(plan.recipe.image);
    rules::check(world, image, rules::Release::New, false)?;
    let name = plan.app.clone();
    crate::apps::exec(world, apps::Cmd::Create { name })?;
    match set_up(world, &plan) {
        Ok(deploy) => Ok(Receipt::deploy(plan.began(), deploy)),
        Err(refusal) => {
            let app = plan.app.clone();
            if let Err(kept) = crate::apps::exec(world, apps::Cmd::Delete { app }) {
                tracing::warn!(app = plan.app, reason = %kept.message, "could not take back an app that was not installed");
            }
            Err(refusal)
        }
    }
}

/// Gives the new app all it needs and deploys it. The deploy waits for the
/// database, if there is to be one.
fn set_up(world: &mut World, plan: &Plan) -> Result<u32, Refusal> {
    world.data.furnish(plan)?;
    let address = world.address_to_be(&plan.app);
    let changes = plan.variables(&address, secrets::random_password);
    if !changes.is_empty() {
        let app = plan.app.clone();
        config::exec(world, settings::Cmd::Stage { app, changes })?;
        // Nothing runs yet, so this only stores them.
        let app = plan.app.clone();
        let seen = world.data.config.get(&app).staged_rev;
        config::exec(world, settings::Cmd::Release { app, seen })?;
    }
    if let Some(create) = plan.new_database() {
        databases::exec(world, create)?;
    }
    let source = format!("image {}", plan.recipe.image);
    deploys::start(world, &plan.app, source, None)
}
