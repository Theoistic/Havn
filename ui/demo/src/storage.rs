//! Object storage: buckets and access keys.

mod copies;

use std::collections::BTreeSet;
use std::time::Duration;

use havn_types::{ByteSize, Timestamp};
use havn_ui_core::data::storage::{Bucket, Cmd, Fresh, Key, SECRET_SECS, missing_bucket};
use havn_ui_core::data::{Outcome, Receipt, Refusal};

use crate::World;

/// What the simulation keeps to itself about object storage.
#[derive(Clone, Debug, Default)]
pub(crate) struct Keep {
    /// The number of the last key made: ids follow from it.
    last_key: u32,
    copies: copies::Keep,
    /// The buckets whose rule on age is new: tonight is its first pass.
    to_age: BTreeSet<String>,
}

/// Where buckets are copied to, if anywhere.
fn target(world: &World) -> Option<String> {
    world.data.databases.elsewhere().map(str::to_owned)
}

fn bucket(
    world: &World,
    name: &str,
    days_old: u64,
    mib: u64,
    objects: u64,
    apps: &[&str],
) -> Bucket {
    Bucket {
        size: ByteSize::mib(mib),
        objects,
        apps: apps.iter().map(|app| (*app).to_owned()).collect(),
        ..Bucket::new(name, world.ago(days_old * 86_400))
    }
}

/// The public half of key number `number`: sixteen letters and digits.
fn key_id(number: u32) -> String {
    const LETTERS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let tail: String = (0..12u64)
        .map(|index| {
            let pick =
                World::noise("storage-key", u64::from(number) * 100 + index) * LETTERS.len() as f64;
            LETTERS[(pick as usize).min(LETTERS.len() - 1)] as char
        })
        .collect();
    format!("HAVN{tail}")
}

fn secret(id: &str, moment: i64) -> String {
    const LETTERS: &[u8] = b"abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    (0..40u64)
        .map(|index| {
            let pick = World::noise(id, moment as u64 + index) * LETTERS.len() as f64;
            LETTERS[(pick as usize).min(LETTERS.len() - 1)] as char
        })
        .collect()
}

fn new_key(
    world: &mut World,
    label: &str,
    bucket: &str,
    by: &str,
    days_old: u64,
    used_days_ago: Option<u64>,
) -> String {
    world.storage.last_key += 1;
    let id = key_id(world.storage.last_key);
    let key = Key {
        id: id.clone(),
        label: label.to_owned(),
        bucket: bucket.to_owned(),
        created: world.ago(days_old * 86_400),
        by: by.to_owned(),
        last_used: used_days_ago.map(|days| world.ago(days * 86_400 + 240)),
        read_only: false,
        app: None,
    };
    world.data.storage.keys.push(key);
    id
}

/// The key a link makes for `app` to `bucket`.
fn link_key(world: &mut World, app: &str, bucket: &str, by: &str, days_old: u64) {
    let id = new_key(
        world,
        &format!("{app}, linked"),
        bucket,
        by,
        days_old,
        Some(0),
    );
    if let Some(key) = world.data.storage.keys.iter_mut().find(|key| key.id == id) {
        key.app = Some(app.to_owned());
    }
}

pub fn seed(world: &mut World) {
    let mut buckets = vec![
        // Product pictures, served straight to visitors.
        Bucket {
            public: true,
            ..bucket(world, "shop-media", 380, 39_117, 412_300, &["shop"])
        },
        // Nearly at its limit: 9.6 of 10 GiB.
        Bucket {
            limit: Some(ByteSize::gib(10)),
            ..bucket(
                world,
                "booking-attachments",
                290,
                9_830,
                58_120,
                &["booking-api"],
            )
        },
        Bucket {
            expire_days: Some(365),
            ..bucket(world, "reports-archive", 600, 123_904, 9_412, &["reports"])
        },
        // No app uses it, but it is not empty.
        bucket(world, "old-exports", 700, 2_150, 1_804, &[]),
        // Empty and unused: it can simply be deleted.
        bucket(world, "scratch", 12, 0, 0, &[]),
    ];
    buckets.sort_by(|a, b| a.name.cmp(&b.name));
    world.data.storage.buckets = buckets;
    copies::seed(world);
    world.data.storage.node = "tor-1".to_owned();
    world.data.storage.endpoint = Some("https://s3.acme.example".to_owned());

    new_key(
        world,
        "shop, product pictures",
        "shop-media",
        "Marin J.",
        380,
        Some(0),
    );
    new_key(
        world,
        "booking-api, attachments",
        "booking-attachments",
        "Marin J.",
        290,
        Some(0),
    );
    new_key(
        world,
        "reports, archive",
        "reports-archive",
        "Anna P.",
        600,
        Some(1),
    );
    // Made for a migration long ago and not used since.
    new_key(world, "export migration", "", "Jógvan H.", 700, Some(212));
    new_key(world, "ci uploads", "scratch", "Jógvan H.", 12, None);
    // What the links of the apps that use buckets made.
    link_key(world, "shop", "shop-media", "Marin J.", 380);
    link_key(world, "booking-api", "booking-attachments", "Marin J.", 290);
    link_key(world, "reports", "reports-archive", "Anna P.", 600);
}

fn bucket_mut<'a>(world: &'a mut World, name: &str) -> Result<&'a mut Bucket, Refusal> {
    world
        .data
        .storage
        .buckets
        .iter_mut()
        .find(|bucket| bucket.name == name)
        .ok_or_else(|| missing_bucket(name))
}

fn hand_out(world: &mut World, id: &str) {
    let now = world.now();
    world.data.storage.fresh = Some(Fresh {
        id: id.to_owned(),
        secret: secret(id, now.as_millis() / 1_000),
        until: now.plus(Duration::from_secs(SECRET_SECS)),
    });
}

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    match command {
        Cmd::CreateBucket { name } => create_bucket(world, &name),
        Cmd::EmptyBucket { name } => empty_bucket(world, &name),
        Cmd::DeleteBucket { name } => delete_bucket(world, &name),
        Cmd::SetPublic { name, on } => set_public(world, &name, on),
        Cmd::SetLifecycle { name, days } => {
            let set = bucket_mut(world, &name)?.set_lifecycle(days)?;
            world.storage.to_age.insert(name);
            Ok(set)
        }
        Cmd::SetCopied { name, on } => {
            let target = world.data.copies_go_to().map(str::to_owned);
            bucket_mut(world, &name)?.set_copied(on, target.as_deref().map_err(|why| *why))
        }
        Cmd::CopyNow { name } => copies::copy_now(world, &name),
        Cmd::PutBack { name, to } => bucket_mut(world, &name)?.begin_put_back(to),
        Cmd::SetLimit { name, gib } => set_limit(world, &name, gib),
        Cmd::CreateKey {
            label,
            bucket,
            read_only,
        } => create_key(world, &label, &bucket, read_only),
        Cmd::RotateKey { id } => rotate_key(world, &id),
        Cmd::RevokeKey { id } => revoke_key(world, &id),
        Cmd::ForgetSecret => {
            world.data.storage.fresh = None;
            Ok(Receipt::silent())
        }
        Cmd::Link { bucket, app } => link(world, &bucket, &app),
        Cmd::Unlink { bucket, app } => unlink(world, &bucket, &app),
    }
}

fn create_bucket(world: &mut World, name: &str) -> Outcome {
    world.data.storage.may_create(name)?;
    let bucket = Bucket::new(name, world.now());
    let buckets = &mut world.data.storage.buckets;
    buckets.push(bucket);
    buckets.sort_by(|a, b| a.name.cmp(&b.name));
    copies::made(world, name);
    Ok(Receipt::note(format!(
        "Created the bucket {name}. It is private until you say otherwise."
    )))
}

fn empty_bucket(world: &mut World, name: &str) -> Outcome {
    let bucket = bucket_mut(world, name)?;
    bucket.may_empty()?;
    let objects = std::mem::take(&mut bucket.objects);
    bucket.size = ByteSize(0);
    Ok(Receipt::note(format!(
        "Deleted the {objects} objects in {name}. The bucket itself is still there."
    )))
}

fn delete_bucket(world: &mut World, name: &str) -> Outcome {
    let bucket = bucket_mut(world, name)?.clone();
    bucket.may_delete()?;
    copies::deleted(world, &bucket);
    let storage = &mut world.data.storage;
    storage.buckets.retain(|bucket| bucket.name != name);
    // A key for a bucket that is gone opens nothing.
    storage.keys.retain(|key| key.bucket != name);
    Ok(Receipt::note(format!(
        "Deleted the bucket {name} and the keys that opened only it."
    )))
}

fn set_public(world: &mut World, name: &str, on: bool) -> Outcome {
    let bucket = bucket_mut(world, name)?;
    bucket.may_set_public(on)?;
    bucket.public = on;
    Ok(Receipt::note(if on {
        format!("{name} is public: anyone with the address can read its objects.")
    } else {
        format!("{name} is private: only keys open it now.")
    }))
}

fn set_limit(world: &mut World, name: &str, gib: Option<u64>) -> Outcome {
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

fn create_key(world: &mut World, label: &str, bucket: &str, read_only: bool) -> Outcome {
    world.data.storage.may_create_key(label, bucket)?;
    let by = world.actor.name.clone();
    let id = new_key(world, label.trim(), bucket, &by, 0, None);
    if let Some(key) = world.data.storage.keys.iter_mut().find(|key| key.id == id) {
        key.read_only = read_only;
    }
    hand_out(world, &id);
    Ok(Receipt::silent())
}

fn rotate_key(world: &mut World, id: &str) -> Outcome {
    let app = world.data.storage.may_rotate(id)?.app.clone();
    if let Some(app) = app {
        // The app is given the new secret; nobody needs to copy it.
        let restart = crate::databases::restart(world, &app).says("with it");
        return Ok(Receipt::note(format!(
            "{id} has a new secret. {app} {restart}"
        )));
    }
    hand_out(world, id);
    Ok(Receipt::silent())
}

fn revoke_key(world: &mut World, id: &str) -> Outcome {
    let storage = &mut world.data.storage;
    storage.may_revoke(id)?;
    storage.keys.retain(|key| key.id != id);
    if storage.fresh.as_ref().is_some_and(|fresh| fresh.id == id) {
        storage.fresh = None;
    }
    Ok(Receipt::note(format!(
        "Revoked {id}. Whatever used it is refused from now on."
    )))
}

fn link(world: &mut World, bucket: &str, app: &str) -> Outcome {
    world.app(app)?;
    world.data.storage.may_link(bucket, app)?;
    let by = world.actor.name.clone();
    link_key(world, app, bucket, &by, 0);
    bucket_mut(world, bucket)?.apps.push(app.to_owned());
    let restart = crate::databases::restart(world, app).says("with it");
    Ok(Receipt::note(format!(
        "{app} got a key to {bucket} and {restart}"
    )))
}

fn unlink(world: &mut World, bucket: &str, app: &str) -> Outcome {
    let found = bucket_mut(world, bucket)?;
    found.may_unlink(app)?;
    found.apps.retain(|linked| linked != app);
    forget_keys_of(world, app);
    let restart = crate::databases::restart(world, app).says("without it");
    Ok(Receipt::note(format!(
        "{app} no longer has a key to {bucket} and {restart}"
    )))
}

/// Revokes the keys a link made for `app`.
fn forget_keys_of(world: &mut World, app: &str) {
    world
        .data
        .storage
        .keys
        .retain(|key| key.app.as_deref() != Some(app));
}

/// What is due every night: objects that are too old go, and every bucket is
/// copied.
pub(crate) fn nightly(world: &mut World) {
    let now = world.now();
    for name in std::mem::take(&mut world.storage.to_age) {
        let Ok(bucket) = bucket_mut(world, &name) else {
            continue;
        };
        if let Some(objects) = within_age(bucket, bucket.objects, now) {
            let each = bucket.size.bytes() / bucket.objects.max(1);
            bucket.objects = objects;
            bucket.size = ByteSize(each * objects);
        }
    }
    copies::nightly(world);
}

/// How many of `objects` are younger than the age the rule of `bucket`
/// deletes at, taking uploads as spread evenly over the bucket's life.
/// `None`: the rule takes none.
fn within_age(bucket: &Bucket, objects: u64, now: Timestamp) -> Option<u64> {
    let age = (now.duration_since(bucket.created).as_secs() / 86_400).max(1);
    let days = bucket.expire_days.map(u64::from)?;
    (age > days).then(|| objects * days / age)
}

pub fn tick(world: &mut World) {
    copies::tick(world);
    let now = world.now();
    if world
        .data
        .storage
        .fresh
        .as_ref()
        .is_some_and(|fresh| fresh.until <= now)
    {
        world.data.storage.fresh = None;
    }
    // An app that is gone uses nothing, and its keys go with its links.
    let apps: Vec<String> = world.data.apps.iter().map(|app| app.name.clone()).collect();
    for bucket in &mut world.data.storage.buckets {
        bucket.apps.retain(|app| apps.contains(app));
    }
    world
        .data
        .storage
        .keys
        .retain(|key| key.app.as_ref().is_none_or(|app| apps.contains(app)));
}

/// Things this area can make go wrong on request: a label for the demo
/// panel and what it does to the world.
pub fn scenarios() -> crate::Switches {
    let fill: fn(&mut World) = |world| {
        if let Some(bucket) = world
            .data
            .storage
            .buckets
            .iter_mut()
            .find(|bucket| bucket.limit.is_some())
            && let Some(limit) = bucket.limit
        {
            bucket.size = limit;
        }
    };
    vec![("booking-attachments reaches its size limit", fill)]
}
