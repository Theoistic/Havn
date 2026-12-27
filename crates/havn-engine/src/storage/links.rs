//! Apps linked to buckets: each gets a key of its own and the variables to
//! use it with, as a linked database gives its `DATABASE_URL`.

use std::collections::BTreeMap;

use havn_ui_contract::data::apps::Restart;
use havn_ui_contract::data::config::Variable;
use havn_ui_contract::data::storage::{LINKED_VARIABLES, REGION, UNREACHABLE_FROM_APPS};
use havn_ui_contract::data::{Outcome, Receipt};

use super::{bucket_mut, keys, store};
use crate::deploys;
use crate::world::World;

/// The variables that hold the secret, of [`LINKED_VARIABLES`].
const SECRET_VARIABLES: [&str; 2] = ["S3_SECRET_ACCESS_KEY", "AWS_SECRET_ACCESS_KEY"];

pub fn link(world: &mut World, bucket: &str, app: &str) -> Outcome {
    store(world)?;
    world.app(app)?;
    world.data.storage.may_link(bucket, app)?;
    let by = world.actor.name.clone();
    keys::make(
        world,
        &format!("{app}, linked"),
        bucket,
        &by,
        false,
        Some(app),
    )?;
    bucket_mut(world, bucket)?.apps.push(app.to_owned());
    let restart = relink(world, app, &format!("Linked to the bucket {bucket}"));
    let mut note = format!(
        "{app} got a key to {bucket} and {}",
        restart.says("with it")
    );
    if !world.data.storage.reachable_from_apps() {
        note = format!("{note} {UNREACHABLE_FROM_APPS}");
    }
    Ok(Receipt::note(note))
}

pub fn unlink(world: &mut World, bucket: &str, app: &str) -> Outcome {
    let found = bucket_mut(world, bucket)?;
    found.may_unlink(app)?;
    found.apps.retain(|linked| linked != app);
    forget_keys_of(world, app);
    let restart = if world.data.app(app).is_some() {
        let change = format!("No longer linked to the bucket {bucket}");
        relink(world, app, &change)
    } else {
        Restart::NotRunning
    };
    Ok(Receipt::note(format!(
        "{app} no longer has a key to {bucket} and {}",
        restart.says("without it")
    )))
}

/// Revokes the keys made for `app` by a link.
fn forget_keys_of(world: &mut World, app: &str) {
    let ids: Vec<String> = world
        .data
        .storage
        .keys
        .iter()
        .filter(|key| key.app.as_deref() == Some(app))
        .map(|key| key.id.clone())
        .collect();
    for id in ids {
        keys::forget(world, &id);
    }
}

/// Links of apps that are gone go, with their keys: there is nothing to
/// restart. Says whether any went.
pub fn forget_gone_apps(world: &mut World) -> bool {
    let gone: Vec<String> = world
        .data
        .storage
        .keys
        .iter()
        .filter_map(|key| key.app.clone())
        .filter(|app| world.data.app(app).is_none())
        .collect();
    for app in &gone {
        for bucket in &mut world.data.storage.buckets {
            bucket.apps.retain(|linked| linked != app);
        }
        forget_keys_of(world, app);
    }
    !gone.is_empty()
}

/// Brings the managed variables `app` shows in line with its link, and
/// restarts it with them. `change` says why, on the release.
pub fn relink(world: &mut World, app: &str, change: &str) -> Restart {
    let now = world.now();
    let shown = env_for(world, app);
    let wanted = LINKED_VARIABLES
        .iter()
        .filter_map(|name| {
            let value = shown.get(*name)?;
            let secret = SECRET_VARIABLES.contains(name);
            Some(Variable {
                name: (*name).to_owned(),
                // A secret's value is Havn's to keep.
                value: if secret { String::new() } else { value.clone() },
                secret,
                managed: Some(format!(
                    "Havn sets it from the linked bucket {}. It changes when the key is rotated or the link is removed, on the page Object storage, under Databases.",
                    shown.get("S3_BUCKET").map_or("", String::as_str)
                )),
                changed_by: "Havn".to_owned(),
                changed_at: now,
            })
        })
        .collect();
    deploys::restart_with(world, app, &LINKED_VARIABLES, wanted, change)
}

/// The variables Havn gives `app` from the bucket it is linked to.
pub(crate) fn env_for(world: &World, app: &str) -> BTreeMap<String, String> {
    let storage = &world.data.storage;
    let Some(bucket) = storage.linked(app) else {
        return BTreeMap::new();
    };
    let Some(endpoint) = world
        .setting
        .objects
        .as_ref()
        .map(|objects| objects.endpoint.clone())
    else {
        return BTreeMap::new();
    };
    let Some(key) = storage
        .keys
        .iter()
        .find(|key| key.app.as_deref() == Some(app) && key.bucket == bucket.name)
    else {
        return BTreeMap::new();
    };
    let Some(secret) = keys::secret(world, &key.id) else {
        return BTreeMap::new();
    };
    [
        ("S3_ENDPOINT", endpoint.clone()),
        ("S3_BUCKET", bucket.name.clone()),
        ("S3_REGION", REGION.to_owned()),
        ("S3_ACCESS_KEY_ID", key.id.clone()),
        ("S3_SECRET_ACCESS_KEY", secret.clone()),
        ("AWS_ENDPOINT_URL_S3", endpoint),
        ("AWS_REGION", REGION.to_owned()),
        ("AWS_ACCESS_KEY_ID", key.id.clone()),
        ("AWS_SECRET_ACCESS_KEY", secret),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect()
}

/// What is secret of that: the secret of the key.
pub(crate) fn secret_values(world: &World, app: &str) -> Vec<String> {
    let given = env_for(world, app).into_iter();
    given
        .filter(|(name, _)| SECRET_VARIABLES.contains(&name.as_str()))
        .map(|(_, value)| value)
        .collect()
}
