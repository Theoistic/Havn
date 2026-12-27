//! Apps linked to databases: each gets the address of its database as a
//! variable of its own.

use std::collections::BTreeMap;

use havn_ui_contract::data::apps::Restart;
use havn_ui_contract::data::{Outcome, Receipt};

use super::passwords::credentials;
use super::{find, find_mut, plugin};
use crate::deploys;
use crate::world::World;

pub(super) fn link(world: &mut World, name: &str, app: &str) -> Outcome {
    world.app(app)?;
    find(world, name)?.may_link(&world.data, app)?;
    find_mut(world, name)?.apps.push(app.to_owned());
    let restart = relink(world, app, &format!("Linked to the database {name}")).says("with it");
    Ok(Receipt::note(format!(
        "{app} got the address of {name} and {restart}"
    )))
}

pub(super) fn unlink(world: &mut World, name: &str, app: &str) -> Outcome {
    let database = find_mut(world, name)?;
    database.may_unlink(app)?;
    database.apps.retain(|linked| linked != app);
    let restart = if world.data.app(app).is_some() {
        let change = format!("No longer linked to the database {name}");
        relink(world, app, &change)
    } else {
        Restart::NotRunning
    };
    Ok(Receipt::note(format!(
        "{app} no longer has the address of {name} and {}",
        restart.says("without it")
    )))
}

/// Makes `app` use `name` in place of the database that gives it the same
/// variable now.
pub(super) fn point(world: &mut World, app: &str, name: &str) -> Outcome {
    world.app(app)?;
    let target = find(world, name)?;
    target.may_point(&world.data, app)?;
    let variable = target.kind.variable();
    for other in &mut world.data.databases.list {
        if other.kind.variable() == variable {
            other.apps.retain(|linked| linked != app);
        }
    }
    find_mut(world, name)?.apps.push(app.to_owned());
    let restart =
        relink(world, app, &format!("Uses the database {name}")).says("with the new address");
    Ok(Receipt::note(format!(
        "{app} now uses {name} and {restart}"
    )))
}

/// The variables Havn gives `app` from the databases it is linked to.
pub(crate) fn env_for(world: &World, app: &str) -> BTreeMap<String, String> {
    world
        .data
        .databases
        .list
        .iter()
        .filter(|database| database.is_linked(app))
        .filter_map(|database| {
            let plugin = plugin(database.kind);
            let credentials = credentials(world, &database.name)?;
            let url = plugin.url(&database.host(), database.kind.port(), &credentials);
            let config = world.data.config.of(app).into_iter();
            let parts = config
                .flat_map(|config| &config.from_database)
                .filter(|one| one.kind == database.kind)
                .map(move |one| {
                    let value = database.part(one.part, &credentials.password);
                    (one.name.clone(), value)
                });
            Some(parts.chain([(plugin.variable().to_owned(), url)]))
        })
        .flatten()
        .collect()
}

/// What is secret of that: each address that has a password in it, and the
/// password.
pub(crate) fn secret_values(world: &World, app: &str) -> Vec<String> {
    let databases = world.data.databases.used_by(app);
    let passwords = databases.filter_map(|database| credentials(world, &database.name));
    let passwords: Vec<String> = passwords.map(|credentials| credentials.password).collect();
    let values = env_for(world, app).into_values();
    let mut secret: Vec<String> = values
        .filter(|value| passwords.iter().any(|password| value.contains(password)))
        .collect();
    secret.extend(passwords);
    secret
}

/// Brings the managed variables `app` shows in line with its links, and
/// restarts it with them. `change` says why, on the release.
pub(super) fn relink(world: &mut World, app: &str, change: &str) -> Restart {
    let owned = world.data.names_from_databases(app);
    let wanted = world.data.variables_from_databases(app);
    deploys::restart_with(world, app, &owned, wanted, change)
}
