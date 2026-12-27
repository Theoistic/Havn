//! Object storage: buckets and access keys.

use std::net::IpAddr;
use std::time::Duration;

use havn_types::{ByteSize, Timestamp};
use serde::{Deserialize, Serialize};

use super::databases::{Finished, KEEP_DAYS};
use super::{Describe, Described, Outcome, Receipt, Refusal, Why};
use crate::format;

/// Seconds a new secret stays in what the server sends.
pub const SECRET_SECS: u64 = 120;
/// Days a lifecycle rule may be set to.
pub const LIFECYCLE_DAYS: std::ops::RangeInclusive<u32> = 1..=3_650;
/// From this share of its size limit a bucket counts as nearly full.
pub const NEARLY_FULL: f64 = 0.9;
/// GiB a size limit may be set to.
pub const LIMIT_GIB: std::ops::RangeInclusive<u64> = 1..=10_000;
/// The region buckets say they are in. Clients may sign for any region.
pub const REGION: &str = "us-east-1";
/// What an app linked to a bucket is given: the common names, and the ones
/// the AWS SDKs read by themselves.
pub const LINKED_VARIABLES: [&str; 9] = [
    "S3_ENDPOINT",
    "S3_BUCKET",
    "S3_REGION",
    "S3_ACCESS_KEY_ID",
    "S3_SECRET_ACCESS_KEY",
    "AWS_ENDPOINT_URL_S3",
    "AWS_REGION",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
];

/// Said where a bucket cannot be copied for want of a place.
pub const NO_TARGET: &str =
    "There is no other server to copy buckets to yet. Say where backups go on the databases page.";

/// Said where an app is linked while [`Data::reachable_from_apps`] is not so.
pub const UNREACHABLE_FROM_APPS: &str = "Apps cannot reach the address they are given: inside a container it is the container itself. In havn.toml, set storage_url to one that containers can reach and storage_listen so that Havn answers there, then restart Havn and deploy the linked apps again.";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Bucket {
    pub name: String,
    pub created: Timestamp,
    pub size: ByteSize,
    /// The most it may hold, if a limit is set. Uploads past it are refused.
    pub limit: Option<ByteSize>,
    pub objects: u64,
    /// The apps that use it.
    pub apps: Vec<String>,
    /// Anyone who has the address can read every object.
    pub public: bool,
    /// Objects older than this many days are deleted, if set.
    pub expire_days: Option<u32>,
    /// Why the last night's deleting by age did not work, if it did not.
    #[serde(default)]
    pub expiry_failing: Option<String>,
    /// It is copied to the backup target every night, when there is one.
    #[serde(default = "yes")]
    pub copied: bool,
    /// The moments it can be put back to, newest first.
    #[serde(default)]
    pub copies: Vec<Timestamp>,
    /// It is being copied, or about to be.
    #[serde(default)]
    pub copying: bool,
    /// Since when copying it fails, and why, in words that follow a colon.
    #[serde(default)]
    pub copy_failing: Option<(Timestamp, String)>,
    /// The moment it is being put back to now.
    #[serde(default)]
    pub putting_back: Option<Timestamp>,
    /// How the last time of that ended.
    #[serde(default)]
    pub put_back: Option<Finished>,
}

fn yes() -> bool {
    true
}

/// What is left at the backup target of a bucket that was deleted. A new
/// bucket of its name can be put back from it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Kept {
    pub name: String,
    pub deleted: Timestamp,
    pub copies: Vec<Timestamp>,
    pub until: Timestamp,
}

impl Bucket {
    /// One that was just made: private and empty.
    pub fn new(name: &str, created: Timestamp) -> Self {
        Self {
            name: name.to_owned(),
            created,
            size: ByteSize(0),
            limit: None,
            objects: 0,
            apps: Vec::new(),
            public: false,
            expire_days: None,
            expiry_failing: None,
            copied: true,
            copies: Vec::new(),
            copying: false,
            copy_failing: None,
            putting_back: None,
            put_back: None,
        }
    }

    pub fn is_linked(&self, app: &str) -> bool {
        self.apps.iter().any(|linked| linked == app)
    }

    /// The share of its limit that is used, if it has one.
    pub fn fullness(&self) -> Option<f64> {
        self.limit
            .map(|limit| self.size.bytes() as f64 / limit.bytes().max(1) as f64)
    }

    pub fn nearly_full(&self) -> bool {
        self.fullness().is_some_and(|share| share >= NEARLY_FULL)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Key {
    /// The public half: `HAVN3K7Q9M2XA4TB`.
    pub id: String,
    pub label: String,
    /// The one bucket it opens, or empty for every bucket.
    pub bucket: String,
    pub created: Timestamp,
    pub by: String,
    pub last_used: Option<Timestamp>,
    /// It may read and list, and nothing more.
    #[serde(default)]
    pub read_only: bool,
    /// The app it was made for when that app was linked to the bucket. It
    /// goes when the link goes.
    #[serde(default)]
    pub app: Option<String>,
}

/// A secret that was just made. It is sent once and then forgotten.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fresh {
    pub id: String,
    pub secret: String,
    pub until: Timestamp,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Data {
    pub buckets: Vec<Bucket>,
    pub keys: Vec<Key>,
    pub fresh: Option<Fresh>,
    /// The server whose disk holds the objects.
    pub node: String,
    /// The address S3 clients reach the buckets at. `None`: object storage
    /// is off on this server.
    #[serde(default)]
    pub endpoint: Option<String>,
    /// Deleted buckets that copies are left of.
    #[serde(default)]
    pub kept: Vec<Kept>,
    /// Since when copies that are no longer kept cannot be deleted at the
    /// backup target, and why, in words that follow a colon. New copies are
    /// made meanwhile.
    #[serde(default)]
    pub tidying_failing: Option<(Timestamp, String)>,
}

impl Data {
    pub fn bucket(&self, name: &str) -> Option<&Bucket> {
        self.buckets.iter().find(|bucket| bucket.name == name)
    }

    pub fn key(&self, id: &str) -> Option<&Key> {
        self.keys.iter().find(|key| key.id == id)
    }

    /// Nothing is known of copies any more: they were at a target that
    /// buckets are no longer copied to.
    pub fn forget_copies(&mut self) {
        self.kept.clear();
        self.tidying_failing = None;
        for bucket in &mut self.buckets {
            bucket.copies.clear();
            bucket.copying = false;
            bucket.copy_failing = None;
        }
    }

    /// The bucket `app` is linked to, if any. An app has at most one.
    pub fn linked(&self, app: &str) -> Option<&Bucket> {
        self.buckets.iter().find(|bucket| bucket.is_linked(app))
    }

    /// Whether containers can reach `endpoint`. They cannot when it names
    /// this server only to itself, as `localhost` does.
    pub fn reachable_from_apps(&self) -> bool {
        let Some(endpoint) = &self.endpoint else {
            return true;
        };
        let host = endpoint
            .split_once("://")
            .map_or(endpoint.as_str(), |(_, host)| host);
        // A port follows the host, and an IPv6 address stands in brackets.
        let host = match host.strip_prefix('[') {
            Some(host) => host.split(']').next(),
            None => host.split(':').next(),
        }
        .unwrap_or_default();
        match host.parse::<IpAddr>() {
            Ok(ip) => !(ip.is_loopback() || ip.is_unspecified()),
            Err(_) => host != "localhost",
        }
    }
}

/// What is wrong with `name` as the name of a new bucket, if anything.
/// The rules are those of S3, less the dots.
pub fn bucket_name_problem(name: &str, data: &Data) -> Option<String> {
    let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    if name.is_empty() {
        Some("A bucket needs a name.".to_owned())
    } else if name.len() < 3 || name.len() > 63 {
        Some("Between 3 and 63 characters.".to_owned())
    } else if !name.chars().all(allowed) {
        Some("Only lower-case letters, digits and dashes.".to_owned())
    } else if name.starts_with('-') || name.ends_with('-') {
        Some("It cannot start or end with a dash.".to_owned())
    } else if data.bucket(name).is_some() {
        Some(format!("There is already a bucket called {name}."))
    } else {
        None
    }
}

/// Refuses `days` as the age objects are deleted at, if it cannot be one.
pub fn lifecycle_days(days: u32) -> Result<(), Refusal> {
    if LIFECYCLE_DAYS.contains(&days) {
        return Ok(());
    }
    Refusal::err(
        Why::Invalid,
        format!(
            "Between {} and {} days.",
            LIFECYCLE_DAYS.start(),
            LIFECYCLE_DAYS.end()
        ),
    )
}

/// What is wrong with `label` as the label of a new key, if anything.
pub fn key_label_problem(label: &str) -> Option<String> {
    if label.trim().is_empty() {
        Some("Say what the key is for, so it can be recognised later.".to_owned())
    } else if label.chars().count() > 40 {
        Some("At most 40 characters.".to_owned())
    } else {
        None
    }
}

// ---- what is refused, in the simulation and by the engine alike ----

pub fn missing_bucket(name: &str) -> Refusal {
    Refusal::new(
        Why::Missing,
        format!("There is no bucket called {name}. It may have been deleted."),
    )
}

/// Refuses to delete a bucket that is not empty.
pub fn still_holds(bucket: &str, objects: u64) -> Refusal {
    Refusal::new(
        Why::Refused,
        format!("{bucket} still holds {objects} objects. Empty it first."),
    )
}

/// The `may_…` functions answer a command: `Ok` when it can be carried
/// out, or else the refusal that says why not.
impl Bucket {
    pub fn may_empty(&self) -> Result<(), Refusal> {
        if self.objects == 0 {
            return Refusal::err(Why::Conflict, format!("{} is already empty.", self.name));
        }
        Ok(())
    }

    pub fn may_delete(&self) -> Result<(), Refusal> {
        if !self.apps.is_empty() {
            return Refusal::err(
                Why::Refused,
                format!(
                    "{} is used by {}. It cannot be deleted while an app uses it.",
                    self.name,
                    self.apps.join(" and ")
                ),
            );
        }
        if self.objects > 0 {
            return Err(still_holds(&self.name, self.objects));
        }
        Ok(())
    }

    pub fn may_set_public(&self, on: bool) -> Result<(), Refusal> {
        if self.public == on {
            return Refusal::err(
                Why::Conflict,
                format!(
                    "{} is already {}.",
                    self.name,
                    if on { "public" } else { "private" }
                ),
            );
        }
        Ok(())
    }

    /// Deletes its objects once they are `days` old from now on, or none by
    /// age any more.
    pub fn set_lifecycle(&mut self, days: Option<u32>) -> Outcome {
        if let Some(days) = days {
            lifecycle_days(days)?;
        }
        self.expire_days = days;
        self.expiry_failing = None;
        let name = &self.name;
        Ok(Receipt::note(match days {
            Some(days) => format!(
                "Objects in {name} are deleted once they are {days} days old. The first pass runs tonight."
            ),
            None => format!("Nothing in {name} is deleted by age any more."),
        }))
    }

    /// Copies it every night from now on, or no more. `target`: where to, or
    /// why nowhere now ([`Snapshot::copies_go_to`](super::Snapshot::copies_go_to)).
    pub fn set_copied(&mut self, on: bool, target: Result<&str, &str>) -> Outcome {
        self.may_set_copied(on)?;
        self.copied = on;
        self.copying = on && target.is_ok();
        self.copy_failing = None;
        let name = &self.name;
        Ok(Receipt::note(match (on, target) {
            (true, Ok(target)) => {
                format!(
                    "{name} is copied to {target} every night from now on, and for the first time now."
                )
            }
            (true, Err(why)) => {
                format!("{name} is copied every night once that can be done. {why}")
            }
            (false, _) => format!(
                "{name} is no longer copied. The copies there are go {KEEP_DAYS} days after the last one."
            ),
        }))
    }

    /// Puts it back to how it was at `to` from now on.
    pub fn begin_put_back(&mut self, to: Timestamp) -> Outcome {
        self.may_put_back(to)?;
        self.putting_back = Some(to);
        self.put_back = None;
        let mut note = format!(
            "Putting {} back. How it went is said on its settings.",
            self.name
        );
        if let Some(warning) = self.put_back_warning() {
            note = format!("{note} {warning}");
        }
        Ok(Receipt::note(note))
    }

    /// What a person who puts it back has to know of the rule that deletes
    /// its objects by age: they come back with the age they have.
    pub fn put_back_warning(&self) -> Option<String> {
        let days = self.expire_days?;
        Some(format!(
            "Objects in {} are deleted once they are {days} days old, counted from when they were written, so older ones that are put back go again the next night. Stop deleting by age first to keep them.",
            self.name
        ))
    }

    /// Whether the rule that deletes by age takes an object that was written
    /// at `written` the next night.
    pub fn is_past_its_age(&self, written: Timestamp, now: Timestamp) -> bool {
        self.expire_days
            .is_some_and(|days| written <= now.minus(Duration::from_secs(u64::from(days) * 86_400)))
    }

    /// What is said once `objects` were put back to how they were at a
    /// moment, which a page writes as `when`. `old` of them are past the age
    /// they are deleted at.
    pub fn was_put_back(&self, objects: u64, old: u64, when: &str) -> String {
        let name = &self.name;
        let back = match objects {
            0 => {
                return format!(
                    "{name} still holds everything it held on {when}, so nothing was put back."
                );
            }
            1 => format!("1 object of {name} is as it was on {when} again."),
            _ => format!("{objects} objects of {name} are as they were on {when} again."),
        };
        let goes_again = match (old, self.expire_days) {
            (1.., Some(days)) => format!(
                " {old} of them {} older than {days} days and will be deleted the next night: stop deleting by age before then to keep {}.",
                if old == 1 { "is" } else { "are" },
                if old == 1 { "it" } else { "them" },
            ),
            _ => String::new(),
        };
        format!("{back} What was added since is still there.{goes_again}")
    }

    /// The limit of `gib` GiB, if it may have that one.
    pub fn may_limit(&self, gib: u64) -> Result<ByteSize, Refusal> {
        if !LIMIT_GIB.contains(&gib) {
            return Refusal::err(
                Why::Invalid,
                format!("Between {} and {} GiB.", LIMIT_GIB.start(), LIMIT_GIB.end()),
            );
        }
        let limit = ByteSize::gib(gib);
        if limit < self.size {
            return Refusal::err(
                Why::Invalid,
                format!(
                    "{} already holds {}, so its limit cannot be below that.",
                    self.name,
                    format::bytes(self.size)
                ),
            );
        }
        Ok(limit)
    }

    pub fn may_set_copied(&self, on: bool) -> Result<(), Refusal> {
        if self.copied == on {
            let now = if on { "copied already" } else { "not copied" };
            return Refusal::err(Why::Conflict, format!("{} is {now}.", self.name));
        }
        Ok(())
    }

    /// `target`: the address buckets are copied to, or why they are not now.
    pub fn may_copy_now(&self, target: Result<&str, &str>) -> Result<(), Refusal> {
        if let Err(why) = target {
            return Refusal::err(Why::Refused, why);
        }
        if !self.copied {
            return Refusal::err(
                Why::Refused,
                format!("{} is not copied. Switch that on first.", self.name),
            );
        }
        // One that failed waits for its next try: a person need not.
        if self.copying && self.copy_failing.is_none() {
            return Refusal::err(
                Why::Conflict,
                format!("{} is being copied already.", self.name),
            );
        }
        Ok(())
    }

    pub fn may_put_back(&self, to: Timestamp) -> Result<(), Refusal> {
        if self.putting_back.is_some() {
            return Refusal::err(
                Why::Conflict,
                format!("{} is being put back already.", self.name),
            );
        }
        if !self.copies.contains(&to) {
            return Refusal::err(
                Why::Missing,
                format!("There is no copy of {} from then.", self.name),
            );
        }
        Ok(())
    }

    pub fn may_unlink(&self, app: &str) -> Result<(), Refusal> {
        if !self.is_linked(app) {
            return Refusal::err(
                Why::Conflict,
                format!("{app} is not linked to {}.", self.name),
            );
        }
        Ok(())
    }
}

impl Data {
    pub fn may_create(&self, bucket: &str) -> Result<(), Refusal> {
        let Some(problem) = bucket_name_problem(bucket, self) else {
            return Ok(());
        };
        let taken = self.bucket(bucket).is_some();
        Refusal::err(if taken { Why::Conflict } else { Why::Invalid }, problem)
    }

    /// `bucket` empty asks for a key to every bucket.
    pub fn may_create_key(&self, label: &str, bucket: &str) -> Result<(), Refusal> {
        if let Some(problem) = key_label_problem(label) {
            return Refusal::err(Why::Invalid, problem);
        }
        if !bucket.is_empty() && self.bucket(bucket).is_none() {
            return Err(missing_bucket(bucket));
        }
        Ok(())
    }

    /// Key `id`, if it can be given a new secret.
    pub fn may_rotate(&self, id: &str) -> Result<&Key, Refusal> {
        self.key(id).ok_or_else(|| {
            Refusal::new(
                Why::Missing,
                format!("There is no key {id}. It may have been revoked."),
            )
        })
    }

    pub fn may_revoke(&self, id: &str) -> Result<(), Refusal> {
        let Some(key) = self.key(id) else {
            return Refusal::err(
                Why::Missing,
                format!("There is no key {id}. It may have been revoked already."),
            );
        };
        if let Some(app) = &key.app {
            return Refusal::err(
                Why::Refused,
                format!(
                    "{id} is the key of {app} to {}. Unlink {app} from the bucket instead.",
                    key.bucket
                ),
            );
        }
        Ok(())
    }

    pub fn may_link(&self, bucket: &str, app: &str) -> Result<(), Refusal> {
        let found = self.bucket(bucket).ok_or_else(|| missing_bucket(bucket))?;
        if found.is_linked(app) {
            return Refusal::err(
                Why::Conflict,
                format!("{app} is already linked to {bucket}."),
            );
        }
        if let Some(other) = self.linked(app) {
            return Refusal::err(
                Why::Conflict,
                format!(
                    "{app} already uses the bucket {}. An app is linked to one bucket: unlink it from {} first.",
                    other.name, other.name
                ),
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Cmd {
    CreateBucket {
        name: String,
    },
    /// Deletes every object in it and keeps the bucket.
    EmptyBucket {
        name: String,
    },
    DeleteBucket {
        name: String,
    },
    SetPublic {
        name: String,
        on: bool,
    },
    /// Deletes objects older than `days`; `None` switches the rule off.
    SetLifecycle {
        name: String,
        days: Option<u32>,
    },
    /// Whether the bucket is copied to the backup target every night.
    SetCopied {
        name: String,
        on: bool,
    },
    /// Copies it now, beside the nightly copy.
    CopyNow {
        name: String,
    },
    /// Puts the objects that are missing or changed since the copy of `to`
    /// back as they were then. What was added since stays.
    PutBack {
        name: String,
        to: Timestamp,
    },
    /// The most the bucket may hold, in GiB; `None` removes the limit.
    SetLimit {
        name: String,
        gib: Option<u64>,
    },
    /// `bucket` empty makes a key for every bucket.
    CreateKey {
        label: String,
        bucket: String,
        #[serde(default)]
        read_only: bool,
    },
    /// A new secret for the same key. The old one stops working at once.
    RotateKey {
        id: String,
    },
    RevokeKey {
        id: String,
    },
    /// The person has copied the new secret: stop sending it.
    ForgetSecret,
    /// Gives `app` a key to `bucket` and the variables to use it with, and
    /// restarts it with them.
    Link {
        bucket: String,
        app: String,
    },
    /// Takes the key and the variables away again, and restarts the app.
    Unlink {
        bucket: String,
        app: String,
    },
}

impl Describe for Cmd {
    fn describe(&self) -> Described {
        match self {
            Cmd::CreateBucket { name } => Described::new("create_bucket", name),
            Cmd::EmptyBucket { name } => Described::new("empty_bucket", name).destructive(),
            Cmd::DeleteBucket { name } => Described::new("delete_bucket", name).destructive(),
            Cmd::SetPublic { name, on } => {
                let described = Described::new(
                    if *on {
                        "make_bucket_public"
                    } else {
                        "make_bucket_private"
                    },
                    name,
                );
                // Either way something changes for other people: readers
                // lose access, or everyone gains it.
                described.destructive()
            }
            Cmd::SetLifecycle { name, days } => match days {
                Some(days) => Described::new(
                    "set_bucket_lifecycle",
                    format!("{name}: delete after {days} days"),
                )
                .destructive(),
                None => Described::new("clear_bucket_lifecycle", name),
            },
            Cmd::SetCopied { name, on: true } => Described::new("copy_bucket_nightly", name),
            Cmd::SetCopied { name, on: false } => {
                Described::new("stop_copying_bucket", name).destructive()
            }
            Cmd::CopyNow { name } => Described::new("copy_bucket", name),
            Cmd::PutBack { name, .. } => Described::new("put_bucket_back", name).destructive(),
            Cmd::SetLimit { name, gib } => match gib {
                Some(gib) => Described::new("set_bucket_limit", format!("{name}: {gib} GiB")),
                None => Described::new("clear_bucket_limit", name),
            },
            Cmd::CreateKey {
                label,
                bucket,
                read_only,
            } => Described::new(
                "create_storage_key",
                format!(
                    "{label}, {}{}",
                    if bucket.is_empty() {
                        "every bucket"
                    } else {
                        bucket.as_str()
                    },
                    if *read_only { ", read only" } else { "" }
                ),
            ),
            Cmd::RotateKey { id } => Described::new("rotate_storage_key", id).destructive(),
            Cmd::RevokeKey { id } => Described::new("revoke_storage_key", id).destructive(),
            Cmd::ForgetSecret => Described::new("forget_storage_secret", "").reading(),
            Cmd::Link { bucket, app } => {
                Described::new("link_bucket", format!("{bucket} to {app}"))
            }
            Cmd::Unlink { bucket, app } => {
                Described::new("unlink_bucket", format!("{bucket} from {app}")).destructive()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock;

    #[test]
    fn an_endpoint_that_names_the_server_to_itself_is_out_of_reach_of_apps() {
        let reachable = |endpoint: &str| {
            Data {
                endpoint: Some(endpoint.to_owned()),
                ..Data::default()
            }
            .reachable_from_apps()
        };
        for endpoint in [
            "http://localhost:7090",
            "http://127.0.0.1:7090",
            "http://[::1]:7090",
            "http://0.0.0.0:7090",
            "https://localhost",
        ] {
            assert!(!reachable(endpoint), "{endpoint}");
        }
        for endpoint in [
            "https://s3.example.com",
            "http://192.168.1.20:7090",
            "http://[2001:db8::1]:7090",
            "http://host.docker.internal:7090",
        ] {
            assert!(reachable(endpoint), "{endpoint}");
        }
        assert!(Data::default().reachable_from_apps(), "nothing to reach");
    }

    #[test]
    fn what_is_put_back_under_a_rule_says_that_old_objects_go_again() {
        let day = |day: u32| clock::utc(2026, 12, day, 12, 0, 0);
        let mut bucket = Bucket::new("media", day(1));
        assert_eq!(bucket.put_back_warning(), None);
        assert!(!bucket.is_past_its_age(day(1), day(20)));
        assert_eq!(
            bucket.was_put_back(3, 0, "Sat 19 Dec"),
            "3 objects of media are as they were on Sat 19 Dec again. What was added since is still there."
        );

        bucket.set_lifecycle(Some(7)).unwrap();
        assert!(bucket.is_past_its_age(day(1), day(20)));
        assert!(!bucket.is_past_its_age(day(19), day(20)));
        let warning = bucket.put_back_warning().unwrap();
        assert!(warning.contains("once they are 7 days old"), "{warning}");
        bucket.copies = vec![day(19)];
        let Receipt { note, .. } = bucket.begin_put_back(day(19)).unwrap();
        assert!(note.is_some_and(|note| note.ends_with(&warning)));
        let said = bucket.was_put_back(3, 1, "Sat 19 Dec");
        assert!(
            said.ends_with("1 of them is older than 7 days and will be deleted the next night: stop deleting by age before then to keep it."),
            "{said}"
        );
    }
}
