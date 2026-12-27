//! Copies of buckets at the backup target, simulated: what each copy held is
//! a count of objects and bytes.

use std::collections::BTreeMap;
use std::time::Duration;

use havn_types::{ByteSize, Timestamp};
use havn_ui_core::clock::Clock;
use havn_ui_core::data::databases::{Finished, KEEP_DAYS};
use havn_ui_core::data::storage::{Bucket, Kept};
use havn_ui_core::data::{Outcome, Receipt};

use super::{bucket_mut, target, within_age};
use crate::World;

const KEPT_FOR: Duration = Duration::from_secs(KEEP_DAYS * 86_400);
/// Seconds a copy or a put-back takes.
const TAKES: i64 = 4;

/// What the simulation keeps to itself about them.
#[derive(Clone, Debug, Default)]
pub(super) struct Keep {
    /// What each copy of a bucket held.
    held: BTreeMap<(String, Timestamp), (u64, ByteSize)>,
    /// When the work on each bucket began.
    began: BTreeMap<String, Timestamp>,
}

/// The nights the simulation starts with.
pub(super) fn seed(world: &mut World) {
    let nights: Vec<Timestamp> = (0..KEEP_DAYS)
        .map(|night| world.ago(12 * 3_600 + 48 * 60 + night * 86_400))
        .collect();
    for bucket in &mut world.data.storage.buckets {
        // Nobody needs what is in there twice.
        bucket.copied = bucket.name != "scratch";
        if bucket.copied {
            bucket.copies.clone_from(&nights);
            let held = &mut world.storage.copies.held;
            held.extend(
                nights
                    .iter()
                    .map(|at| ((bucket.name.clone(), *at), (bucket.objects, bucket.size))),
            );
        }
    }
}

pub(super) fn copy_now(world: &mut World, name: &str) -> Outcome {
    let target = world.data.copies_go_to().map(str::to_owned);
    let bucket = bucket_mut(world, name)?;
    bucket.may_copy_now(target.as_deref().map_err(|why| *why))?;
    bucket.copying = true;
    Ok(Receipt::note(format!(
        "Copying {name}. Only what is new or changed since the last copy is sent."
    )))
}

pub(super) fn nightly(world: &mut World) {
    let copied = target(world).is_some();
    for bucket in &mut world.data.storage.buckets {
        bucket.copying |= copied && bucket.copied;
    }
}

/// The new bucket `name` can be put back from what is left of an earlier one.
pub(super) fn made(world: &mut World, name: &str) {
    let kept = &mut world.data.storage.kept;
    let Some(at) = kept.iter().position(|kept| kept.name == name) else {
        return;
    };
    let copies = kept.remove(at).copies;
    if let Ok(bucket) = bucket_mut(world, name) {
        bucket.copies = copies;
    }
}

/// The copies of `bucket`, which is deleted, stay for a while.
pub(super) fn deleted(world: &mut World, bucket: &Bucket) {
    if bucket.copies.is_empty() {
        return;
    }
    let now = world.now();
    world.data.storage.kept.push(Kept {
        name: bucket.name.clone(),
        deleted: now,
        copies: bucket.copies.clone(),
        until: now.plus(KEPT_FOR),
    });
}

pub(super) fn tick(world: &mut World) {
    let now = world.now();
    let elsewhere = target(world).is_some();
    let down = world.databases.target_is_down();
    let storage = &mut world.data.storage;
    let keep = &mut world.storage.copies;
    storage.kept.retain(|kept| kept.until > now);
    for bucket in &mut storage.buckets {
        if !(bucket.copying || bucket.putting_back.is_some()) {
            keep.began.remove(&bucket.name);
            continue;
        }
        let began = *keep.began.entry(bucket.name.clone()).or_insert(now);
        if now.as_millis() - began.as_millis() < TAKES * 1_000 {
            continue;
        }
        let failed = "it did not answer";
        if let Some(to) = bucket.putting_back.take() {
            let when = Clock::default().stamp(to);
            let held = keep.held.get(&(bucket.name.clone(), to)).copied();
            let (ok, text) = match held {
                Some((objects, size)) if !down && elsewhere => {
                    let back = objects.saturating_sub(bucket.objects);
                    bucket.objects = bucket.objects.max(objects);
                    bucket.size = bucket.size.max(size);
                    // The next night looks at them again.
                    world.storage.to_age.insert(bucket.name.clone());
                    let stay = within_age(bucket, objects, now).unwrap_or(objects);
                    let old = back.min(objects - stay);
                    (true, bucket.was_put_back(back, old, &when))
                }
                _ => (
                    false,
                    format!(
                        "{} is not back to how it was on {when}: {failed}. What is back stays. Put it back again to go on from there.",
                        bucket.name
                    ),
                ),
            };
            bucket.put_back = Some(Finished { at: now, ok, text });
        } else if down {
            let since = bucket
                .copy_failing
                .as_ref()
                .map_or(now, |(since, _)| *since);
            bucket.copy_failing = Some((since, failed.to_owned()));
        } else {
            bucket.copying = false;
            bucket.copy_failing = None;
            bucket.copies.insert(0, now);
            bucket.copies.retain(|at| at.plus(KEPT_FOR) > now);
            let held = (bucket.objects, bucket.size);
            keep.held.insert((bucket.name.clone(), now), held);
        }
    }
}
