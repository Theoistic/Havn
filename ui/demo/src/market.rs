//! Installing from the marketplace: an app, all that belongs to it and its
//! first deploy, in one go.

use havn_ui_core::data::config::default_address;
use havn_ui_core::data::market::{Install, Plan};
use havn_ui_core::data::{Outcome, Receipt, Refusal, apps, config as settings};

use crate::{World, config, databases, deploys};

pub fn install(world: &mut World, asked: &Install) -> Outcome {
    let plan = world.data.plan_install(asked)?;
    let name = plan.app.clone();
    crate::apps::exec(world, apps::Cmd::Create { name })?;
    match set_up(world, &plan) {
        Ok(deploy) => Ok(Receipt::deploy(plan.began(), deploy)),
        Err(refusal) => {
            let app = plan.app.clone();
            crate::apps::exec(world, apps::Cmd::Delete { app })?;
            Err(refusal)
        }
    }
}

fn set_up(world: &mut World, plan: &Plan) -> Result<u32, Refusal> {
    world.data.furnish(plan)?;
    let suffix = &world.data.system.installation.suffix;
    let address = format!("https://{}", default_address(&plan.app, suffix));
    let changes = plan.variables(&address, || databases::password(&plan.app, 0));
    if !changes.is_empty() {
        let app = plan.app.clone();
        config::exec(world, settings::Cmd::Stage { app, changes })?;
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
