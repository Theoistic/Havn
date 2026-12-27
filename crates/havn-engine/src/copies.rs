//! Copies on another server, at the target set on the page "Databases":
//! every finished backup of a database or a volume (`dumps`), and every
//! bucket each night (`buckets`).
//!
//! Nothing waits for them. They are made off the tick, one after the other,
//! backups and buckets each at their own pace, so that a large bucket
//! holds up no backup. What did not work is tried again every ten minutes,
//! and until it works the page and an alert say so. What a person waits for
//! (a backup fetched back, a bucket put back) is begun at once.
//!
//! What was copied is written down with what it is a copy of, and what is
//! at the target is looked up there where it matters. So a restart at any
//! moment costs no more than sending a file again.
//!
//! At the target are `databases/NAME/ID.dump`, `volumes/NAME/ID.tar.gz` and
//! `buckets/NAME/…`. Two
//! installations of Havn that share an address would take each other's for
//! their own: each needs a path of its own there. A Havn that was restored
//! shares it with the one it was made from. So nothing is sent or deleted
//! before a person says that it takes over; what is there can be read.

pub(crate) mod buckets;
pub(crate) mod dumps;
mod found;

use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_contract::data::Outcome;
use havn_ui_contract::data::target::{self, Login};
use serde::{Deserialize, Serialize};

use crate::remote::{self, Elsewhere, Visit};
use crate::secrets::Sealed;
use crate::system::Relock;
use crate::world::World;

/// How long after a failure the target is tried again.
const AGAIN: Duration = Duration::from_secs(600);
/// What the target's secret is sealed for.
const SECRET: &str = "the backup target of the databases";

/// What is kept of the copies beyond the snapshot.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Keep {
    /// What Havn signs in with at the target.
    #[serde(default)]
    secret: Option<Sealed>,
    #[serde(default)]
    dumps: dumps::Keep,
    #[serde(skip)]
    buckets: buckets::Keep,
    #[serde(skip)]
    chores: Vec<Chore>,
}

impl Keep {
    pub(crate) fn holds_secrets(&self) -> bool {
        self.secret.is_some()
    }

    pub(crate) fn relocked(&self, relock: &Relock<'_>) -> Result<Option<Sealed>, String> {
        remote::relocked(self.secret.as_ref(), relock, SECRET)
    }

    pub(crate) fn relock_with(&mut self, secret: Option<Sealed>) {
        self.secret = secret;
    }

    pub(crate) fn take_chores(&mut self) -> Vec<Chore> {
        std::mem::take(&mut self.chores)
    }

    /// The server's clock was ahead: nothing waits for the time it showed.
    pub(crate) fn clock_set_back(&mut self) {
        self.dumps.try_now();
        self.buckets.try_now();
    }
}

/// One thing to do at the target.
#[derive(Clone, Debug)]
enum Errand {
    Dump(dumps::Errand),
    Bucket(buckets::Errand),
}

/// An errand for the engine to run off the tick.
#[derive(Clone, Debug)]
pub struct Chore {
    place: Elsewhere,
    errand: Errand,
}

/// An errand that was run.
#[derive(Clone, Debug)]
pub struct Done {
    place: Elsewhere,
    errand: Errand,
    came: Visit<Came>,
}

/// What came of an errand that worked.
#[derive(Clone, Debug)]
enum Came {
    /// Nothing more to say.
    Done,
    /// A bucket was copied.
    Copied(buckets::Copied),
    /// When the objects that were put back were written.
    PutBack(Vec<Timestamp>),
    /// The target was looked at.
    Found(found::Found),
}

impl Chore {
    pub async fn perform(self) -> Done {
        let errand = self.errand.clone();
        let came = self
            .place
            .visit(|files| async move {
                match errand {
                    Errand::Dump(errand) => errand.run(&*files).await,
                    Errand::Bucket(errand) => errand.run(&*files).await,
                }
            })
            .await;
        Done {
            place: self.place,
            errand: self.errand,
            came,
        }
    }
}

pub(crate) fn set_target(world: &mut World, address: &str, login: Option<Login>) -> Outcome {
    let (_, login) = target::check(target::parse_elsewhere(address), login)?;
    let (account, secret) = world.seal_login(login, SECRET)?.unzip();
    let before = world.data.databases.site();
    let set = world.data.copy_backups_to(address, account);
    if world.data.databases.site() != before {
        forget_what_is_there(world);
    }
    world.copies.secret = secret;
    world.copies.dumps.try_now();
    world.copies.dumps.look();
    world.copies.buckets.try_now();
    world.data.storage.tidying_failing = None;
    Ok(set)
}

pub(crate) fn drop_target(world: &mut World) -> Outcome {
    let stopped = world.data.databases.stop_copying()?;
    world.copies.secret = None;
    forget_what_is_there(world);
    Ok(stopped)
}

/// Havn goes to the target of until now no more: what is there stays.
fn forget_what_is_there(world: &mut World) {
    world.copies.dumps.leave_all();
    world.data.storage.forget_copies();
    crate::volumes::leave_target(world);
}

/// The way to the target, or why Havn has none. `None`: nothing is copied.
fn place(world: &World) -> Option<Result<Elsewhere, String>> {
    let data = &world.data.databases;
    let secret = world.copies.secret.as_ref();
    Some(world.elsewhere(data.elsewhere()?, data.account.as_ref(), secret, SECRET))
}

pub(crate) fn tick(world: &mut World) {
    let place = place(world);
    buckets::tick(world, place.as_ref());
    if let Some(place) = place {
        dumps::tick(world, place);
    }
}

fn hand_out(world: &mut World, place: Elsewhere, errand: Errand) {
    world.copies.chores.push(Chore { place, errand });
}

/// Takes in how an errand went.
pub(crate) fn settle(world: &mut World, done: Done) {
    // What was done at an earlier target says nothing about this one.
    let still = matches!(place(world), Some(Ok(place)) if place.is(&done.place));
    if still {
        remote::pin(&mut world.data.databases.account, done.came.host_key);
    }
    let came = done.came.result;
    match done.errand {
        Errand::Dump(errand) => dumps::settle(world, still, errand, came),
        Errand::Bucket(errand) => buckets::settle(world, still, errand, came),
    }
}

/// Failing since `now`, or since when it did before, for this reason.
fn failing(
    before: Option<&(Timestamp, String)>,
    now: Timestamp,
    why: String,
) -> (Timestamp, String) {
    (before.map_or(now, |(since, _)| *since), why)
}
