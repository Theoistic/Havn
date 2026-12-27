//! Access keys: made, rotated and revoked, their secrets sealed, and the
//! list the store checks requests against.

use std::time::Duration;

use havn_types::storage::{Access, BucketRule, KeyRule};
use havn_ui_contract::data::storage::{Fresh, Key, SECRET_SECS};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};

use super::links;
use crate::secrets::{PASSWORD_LETTERS, Sealed, random_text};
use crate::world::World;

/// Letters and digits of a key's public half: upper case, none that can be
/// mistaken for another.
const ID_LETTERS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// What the secret of key `id` is bound to.
pub fn context(id: &str) -> String {
    format!("storage key {id}")
}

pub fn create(world: &mut World, label: &str, bucket: &str, read_only: bool) -> Outcome {
    world.data.storage.may_create_key(label, bucket)?;
    let by = world.actor.name.clone();
    let (id, secret) = make(world, label.trim(), bucket, &by, read_only, None)?;
    hand_out(world, &id, secret);
    Ok(Receipt::silent())
}

/// Adds a key and seals its secret; returns its id and the secret.
pub fn make(
    world: &mut World,
    label: &str,
    bucket: &str,
    by: &str,
    read_only: bool,
    app: Option<&str>,
) -> Result<(String, String), Refusal> {
    let id = loop {
        let id = format!("HAVN{}", random_text(ID_LETTERS, 16));
        if world.data.storage.key(&id).is_none() {
            break id;
        }
    };
    let secret = new_secret(world, &id)?;
    let now = world.now();
    world.data.storage.keys.push(Key {
        id: id.clone(),
        label: label.to_owned(),
        bucket: bucket.to_owned(),
        created: now,
        by: by.to_owned(),
        last_used: None,
        read_only,
        app: app.map(str::to_owned),
    });
    Ok((id, secret))
}

/// A new secret for key `id`, kept sealed. Refused without a key to seal
/// it with.
fn new_secret(world: &mut World, id: &str) -> Result<String, Refusal> {
    let secret = random_text(PASSWORD_LETTERS, 40);
    let sealed = world.seal(&secret, &context(id)).ok_or_else(|| {
        Refusal::new(
            Why::Failed,
            "Havn has no encryption key loaded, so it cannot keep a secret. Nothing was changed.",
        )
    })?;
    world.storage.secrets.insert(id.to_owned(), sealed);
    Ok(secret)
}

/// Shows `secret` of key `id` to the person who asked, for a short while.
fn hand_out(world: &mut World, id: &str, secret: String) {
    let viewer = world.viewer();
    let until = world.now().plus(Duration::from_secs(SECRET_SECS));
    world.storage.fresh.insert(
        viewer,
        Fresh {
            id: id.to_owned(),
            secret,
            until,
        },
    );
}

pub fn rotate(world: &mut World, id: &str) -> Outcome {
    let app = world.data.storage.may_rotate(id)?.app.clone();
    let secret = new_secret(world, id)?;
    forget_shown(world, id);
    match app {
        // The app is given the new secret; nobody needs to copy it.
        Some(app) => {
            let change = format!("New secret for the storage key {id}");
            let restart = links::relink(world, &app, &change).says("with it");
            Ok(Receipt::note(format!(
                "{id} has a new secret. {app} {restart}"
            )))
        }
        None => {
            hand_out(world, id, secret);
            Ok(Receipt::silent())
        }
    }
}

pub fn revoke(world: &mut World, id: &str) -> Outcome {
    world.data.storage.may_revoke(id)?;
    forget(world, id);
    Ok(Receipt::note(format!(
        "Revoked {id}. Whatever used it is refused from now on."
    )))
}

/// Removes key `id`, its secret and any showing of it.
pub fn forget(world: &mut World, id: &str) {
    world.data.storage.keys.retain(|key| key.id != id);
    world.storage.secrets.remove(id);
    forget_shown(world, id);
}

fn forget_shown(world: &mut World, id: &str) {
    world.storage.fresh.retain(|_, fresh| fresh.id != id);
}

/// The secret of key `id`, opened.
pub fn secret(world: &World, id: &str) -> Option<String> {
    let sealed: &Sealed = world.storage.secrets.get(id)?;
    let opened = world.unseal(sealed, &context(id));
    if opened.is_none() {
        tracing::error!(
            key = id,
            "the secret of a storage key could not be decrypted; the key is left out"
        );
    }
    opened
}

/// What the store should serve, and to whom.
pub fn access(world: &World) -> Access {
    let storage = &world.data.storage;
    Access {
        buckets: storage
            .buckets
            .iter()
            .map(|bucket| BucketRule {
                name: bucket.name.clone(),
                limit: bucket.limit.map(|limit| limit.bytes()),
                public: bucket.public,
            })
            .collect(),
        keys: storage
            .keys
            .iter()
            .filter_map(|key| {
                Some(KeyRule {
                    id: key.id.clone(),
                    secret: secret(world, &key.id)?,
                    bucket: (!key.bucket.is_empty()).then(|| key.bucket.clone()),
                    read_only: key.read_only,
                })
            })
            .collect(),
    }
}
