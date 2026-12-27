//! Deleting objects by age, every night. Each bucket's turn is a chore for
//! the engine to run off the tick: there may be very many objects to delete.
//! One that a restart cuts off is finished the next night.

use std::sync::Arc;
use std::time::Duration;

use havn_types::Timestamp;

use super::{ObjectStore, bucket_mut};
use crate::blocking;
use crate::world::World;

/// Deletes what was written to a bucket before a moment.
#[derive(Clone, Debug)]
pub struct Chore {
    store: Arc<dyn ObjectStore>,
    bucket: String,
    before: Timestamp,
}

/// What came of a [`Chore`]: how many objects went.
#[derive(Clone, Debug)]
pub struct Done {
    bucket: String,
    came: Result<u64, String>,
}

impl Chore {
    pub async fn perform(self) -> Done {
        let Chore {
            store,
            bucket,
            before,
        } = self;
        let name = bucket.clone();
        let came = blocking(move || store.expire(&name, before)).await;
        Done { bucket, came }
    }
}

/// Every bucket that has a rule gets its turn.
pub(super) fn nightly(world: &mut World) {
    let Ok(store) = super::store(world) else {
        return;
    };
    let now = world.now();
    let aged = world.data.storage.buckets.iter().filter_map(|bucket| {
        let days = u64::from(bucket.expire_days?);
        Some(Chore {
            store: Arc::clone(&store),
            bucket: bucket.name.clone(),
            before: now.minus(Duration::from_secs(days * 86_400)),
        })
    });
    let aged: Vec<Chore> = aged.collect();
    world.storage.chores.extend(aged);
}

pub(crate) fn settle(world: &mut World, done: Done) {
    let Done { bucket, came } = done;
    match &came {
        Ok(0) => {}
        Ok(objects) => tracing::info!(bucket, objects, "deleted objects by age"),
        Err(why) => tracing::warn!(bucket, %why, "could not delete objects by age"),
    }
    if let Ok(bucket) = bucket_mut(world, &bucket) {
        bucket.expiry_failing = came.err();
    }
}
