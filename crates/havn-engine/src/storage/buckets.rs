//! Making, emptying and deleting buckets, and their settings.

use havn_types::ByteSize;
use havn_ui_contract::data::storage::{Bucket, still_holds};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};

use super::{StoreRefusal, bucket_mut, store};
use crate::copies;
use crate::world::World;

pub fn create(world: &mut World, name: &str) -> Outcome {
    let store = store(world)?;
    world.data.storage.may_create(name)?;
    store.create(name).map_err(|error| {
        Refusal::new(
            Why::Failed,
            format!("Havn could not make the folder of {name}: {error}. Nothing was changed."),
        )
    })?;
    let now = world.now();
    let buckets = &mut world.data.storage.buckets;
    buckets.push(Bucket::new(name, now));
    buckets.sort_by(|a, b| a.name.cmp(&b.name));
    copies::buckets::made(world, name);
    Ok(Receipt::note(format!(
        "Created the bucket {name}. It is private until you say otherwise."
    )))
}

pub fn empty(world: &mut World, name: &str) -> Outcome {
    let store = store(world)?;
    bucket_mut(world, name)?.may_empty()?;
    let objects = store.empty(name).map_err(|error| {
        Refusal::new(
            Why::Failed,
            format!("Havn could not empty {name}: {error}. Nothing was deleted."),
        )
    })?;
    let bucket = bucket_mut(world, name)?;
    bucket.objects = 0;
    bucket.size = ByteSize(0);
    Ok(Receipt::note(format!(
        "Deleted the {objects} objects in {name}. The bucket itself is still there."
    )))
}

pub fn delete(world: &mut World, name: &str) -> Outcome {
    let store = store(world)?;
    let bucket = bucket_mut(world, name)?.clone();
    bucket.may_delete()?;
    match store.delete(name) {
        Ok(()) => {}
        Err(StoreRefusal::NotEmpty) => {
            let objects = store.usage().get(name).map_or(1, |usage| usage.objects);
            return Err(still_holds(name, objects));
        }
        Err(StoreRefusal::Failed(error)) => {
            return Err(Refusal::new(
                Why::Failed,
                format!(
                    "Havn could not delete the folder of {name}: {error}. Try again in a moment."
                ),
            ));
        }
    }
    world
        .data
        .storage
        .buckets
        .retain(|bucket| bucket.name != name);
    copies::buckets::deleted(world, &bucket);
    // A key for a bucket that is gone opens nothing.
    let gone: Vec<String> = world
        .data
        .storage
        .keys
        .iter()
        .filter(|key| key.bucket == name)
        .map(|key| key.id.clone())
        .collect();
    for id in gone {
        super::keys::forget(world, &id);
    }
    Ok(Receipt::note(format!(
        "Deleted the bucket {name} and the keys that opened only it."
    )))
}

pub fn set_public(world: &mut World, name: &str, on: bool) -> Outcome {
    let bucket = bucket_mut(world, name)?;
    bucket.may_set_public(on)?;
    bucket.public = on;
    Ok(Receipt::note(if on {
        format!("{name} is public: anyone with the address can read its objects.")
    } else {
        format!("{name} is private: only keys open it now.")
    }))
}

pub fn set_limit(world: &mut World, name: &str, gib: Option<u64>) -> Outcome {
    let bucket = bucket_mut(world, name)?;
    let Some(gib) = gib else {
        bucket.limit = None;
        return Ok(Receipt::note(format!(
            "{name} may grow as far as the disk lets it."
        )));
    };
    bucket.limit = Some(bucket.may_limit(gib)?);
    Ok(Receipt::note(format!("{name} may hold up to {gib} GiB.")))
}
