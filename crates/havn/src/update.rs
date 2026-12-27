//! Havn's updates of itself, for the engine that decides on them: a
//! [`Feed`] tells of versions and gives them, a [`Place`] puts them in place
//! and the old one back. How the two are used around a start of Havn is
//! [`Start`]'s, and a new version that stands still is ended by [`trial`].
//!
//! The new version runs because the service manager starts what is in the
//! program's place once Havn has stopped, so an update needs one that does
//! ([`service::is_told`]).

mod feed;
mod place;
#[cfg(test)]
mod published;
mod start;
mod trial;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use havn_engine::{Updater, Updates};
use havn_release::{Source, system};
use havn_ui_contract::data::system::Available;
use tokio::process::Command;

use self::feed::Feed;
use self::place::Place;
pub use self::start::Start;
use self::trial::Trial;
use crate::service;
use crate::settings::Settings;

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The release key and the feed of this build.
const BUILT_IN: &str = include_str!("../../../packaging/release.toml");

/// How long a program may take to say which version it is.
const VERSION_WITHIN: Duration = Duration::from_secs(30);

/// What the engine needs to keep this Havn up to date.
pub fn updates(settings: &Settings, start: &Start) -> anyhow::Result<Updates> {
    let mut updates = Updates {
        restarted: start.restarted.clone(),
        ..Updates::default()
    };
    let Some(source) = source(BUILT_IN, settings.update_from.as_deref())? else {
        if settings.update_from.is_some() {
            tracing::warn!(
                "update_from is set, but this Havn was built without a release key: it cannot look for updates"
            );
        }
        return Ok(updates);
    };
    let place = Place::of_this_program();
    updates.by_hand = by_hand(service::is_told(), place.as_ref());
    updates.updater = Some(Arc::new(HavnUpdater {
        feed: Feed::new(source)?,
        // Without one `by_hand` keeps the steps that use it from being asked.
        place: place.unwrap_or_else(|| Place::of(PathBuf::new())),
        data_dir: std::path::absolute(&settings.data_dir)?,
        trial: start.trial.clone(),
    }));
    Ok(updates)
}

/// Where new versions come from: the key and the address that are `built_in`,
/// or those files at a `mirror`, signed with that same key.
fn source(built_in: &str, mirror: Option<&str>) -> anyhow::Result<Option<Source>> {
    let mut source = Source::parse(built_in)?;
    if let (Some(source), Some(mirror)) = (&mut source, mirror) {
        mirror.clone_into(&mut source.feed);
    }
    Ok(source)
}

/// Why a new version cannot be put in place here, if it cannot.
/// `managed`: a service manager starts Havn again when it stops.
fn by_hand(managed: bool, place: Option<&Place>) -> Option<String> {
    if !managed {
        return Some(
            "it was not started by systemd as install.sh sets it up, so nothing would start the new version"
                .to_owned(),
        );
    }
    match place {
        None => Some("the system does not say where its program is".to_owned()),
        Some(place) if !place.is_writable() => Some(format!(
            "it may not write in {}, where its program is",
            place.folder().display()
        )),
        Some(_) => None,
    }
}

impl Place {
    /// `None` when the system does not say where the program is.
    fn of_this_program() -> Option<Self> {
        std::env::current_exe().ok().map(Self::of)
    }
}

// ---- the steps the engine asks for ----

#[derive(Debug)]
struct HavnUpdater {
    feed: Feed,
    place: Place,
    data_dir: PathBuf,
    /// While this Havn is itself a new version on trial.
    trial: Option<Trial>,
}

#[async_trait]
impl Updater for HavnUpdater {
    async fn newest(&self) -> Result<Available, String> {
        let release = self.feed.newest().await?;
        let system = system();
        let not_here = (!release.programs.contains_key(&system)).then(|| {
            format!(
                "{} was published without a program for {system}",
                release.version
            )
        });
        Ok(Available {
            version: release.version,
            note: release.note,
            not_here,
        })
    }

    async fn fetch(&self, version: &str) -> Result<(), String> {
        let next = self.place.next();
        let fetched = async {
            self.feed.download(version, &next).await?;
            make_executable(&next)
                .map_err(|error| format!("The new version cannot be made to run: {error}."))?;
            let says = version_of(&next)
                .await
                .map_err(|why| format!("The new version does not run on this server: {why}."))?;
            if says == version {
                Ok(())
            } else {
                Err(format!(
                    "What was published as {version} says that it is \"{says}\"."
                ))
            }
        }
        .await;
        if fetched.is_err() {
            self.discard().await;
        }
        fetched
    }

    async fn discard(&self) {
        if let Err(error) = self.place.discard() {
            let next = self.place.next();
            tracing::warn!(%error, next = %next.display(), "cannot remove a program that is not needed");
        }
    }

    async fn place(&self, version: &str) -> Result<(), String> {
        let (place, data_dir) = (self.place.clone(), self.data_dir.clone());
        let version = version.to_owned();
        off_the_runtime(move || place.put_in_place(VERSION, &version, &data_dir))
            .await
            .map_err(|error| format!("The new version could not be put in place: {error}."))
    }

    async fn keep(&self) -> Result<(), String> {
        // It works, also when that cannot be written down.
        if let Some(trial) = &self.trial {
            trial.over();
        }
        let place = self.place.clone();
        off_the_runtime(move || place.forget())
            .await
            .map_err(|error| format!("The update could not be concluded: {error}."))
    }
}

/// Runs `work`, which waits for the disk, where that holds up nothing.
async fn off_the_runtime(
    work: impl FnOnce() -> std::io::Result<()> + Send + 'static,
) -> std::io::Result<()> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(std::io::Error::other(error)))
}

fn make_executable(program: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(not(unix))]
    let _ = program;
    Ok(())
}

/// The version that `program` says it is.
async fn version_of(program: &Path) -> Result<String, String> {
    let output = Command::new(program)
        .arg("--version")
        // It must not speak for the Havn that runs.
        .env_remove(service::SOCKET)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(VERSION_WITHIN, output)
        .await
        .map_err(|_| "it does not say which version it is".to_owned())?
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!("it stopped with {}", output.status));
    }
    let says = String::from_utf8_lossy(&output.stdout);
    let says = says.trim();
    Ok(says.strip_prefix("havn ").unwrap_or(says).to_owned())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use havn_release::ReleaseKey;

    use super::published::{self, PROGRAM, VERSION as NEWER, release, serve};
    use super::*;

    /// What updates a Havn in a folder of its own from the release `files`.
    async fn updater(test: &str, key: &ReleaseKey, files: published::Files) -> HavnUpdater {
        let dir = std::env::temp_dir().join(format!("havn-updater-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::write(dir.join("havn"), "the version that runs").unwrap();
        HavnUpdater {
            feed: Feed::new(serve(key.public(), files).await).unwrap(),
            place: Place::of(dir.join("havn")),
            data_dir: dir.join("data"),
            trial: None,
        }
    }

    /// Fails to fetch the release `files`, and leaves nothing of it.
    async fn refused(test: &str, key: &ReleaseKey, files: published::Files) -> String {
        let updater = updater(test, key, files).await;
        let why = updater.fetch(NEWER).await.unwrap_err();
        assert!(!updater.place.next().exists(), "{why}");
        why
    }

    #[tokio::test]
    async fn a_version_is_told_of_with_whether_it_can_be_installed_here() {
        let key = ReleaseKey::generate();
        let here = updater("here", &key, release(&key, |_| {})).await;
        let newest = here.newest().await.unwrap();
        assert_eq!(
            (newest.version.as_str(), newest.not_here),
            (NEWER, None),
            "there is a program for this system"
        );
        let elsewhere = release(&key, |release| {
            let program = release.programs.pop_first().unwrap().1;
            release.programs.insert("plan9-mips".to_owned(), program);
        });
        let elsewhere = updater("elsewhere", &key, elsewhere).await;
        assert_eq!(
            elsewhere.newest().await.unwrap().not_here,
            Some(format!(
                "{NEWER} was published without a program for {}",
                system()
            ))
        );
    }

    #[tokio::test]
    async fn a_program_that_does_not_run_here_is_refused_and_not_left() {
        let key = ReleaseKey::generate();
        // Signed and whole, and no program.
        let why = refused("no-program", &key, release(&key, |_| {})).await;
        assert!(why.contains("does not run on this server"), "{why}");
        let mut cut = release(&key, |_| {});
        cut.insert(published::program(), PROGRAM[..3].to_vec());
        let why = refused("not-whole", &key, cut).await;
        assert!(why.contains("not the program that was signed"), "{why}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_program_is_fetched_when_it_says_the_version_it_was_published_as() {
        let key = ReleaseKey::generate();
        let script = |says: &str| format!("#!/bin/sh\n{says}\n").into_bytes();
        let says_it = published::release_of(&key, &script(&format!("echo havn {NEWER}")), |_| {});
        let updater = updater("right", &key, says_it).await;
        updater.fetch(NEWER).await.unwrap();
        assert!(updater.place.next().exists());
        updater.place(NEWER).await.unwrap();
        assert_eq!(
            version_of(updater.place.program()).await,
            Ok(NEWER.to_owned())
        );

        let another = published::release_of(&key, &script("echo havn 98.0.0"), |_| {});
        let why = refused("another", &key, another).await;
        assert_eq!(
            why,
            "What was published as 99.0.0 says that it is \"98.0.0\"."
        );
        let broken = published::release_of(&key, &script("exit 1"), |_| {});
        let why = refused("broken", &key, broken).await;
        assert!(why.contains("does not run on this server"), "{why}");
    }

    #[tokio::test]
    async fn a_program_that_is_not_wanted_after_all_or_cannot_be_placed_is_not_left() {
        let key = ReleaseKey::generate();
        let mut updater = updater("unwanted", &key, release(&key, |_| {})).await;
        let next = updater.place.next();
        std::fs::write(&next, "fetched").unwrap();
        updater.discard().await;
        assert!(!next.exists());
        // Nothing there is no trouble either.
        updater.discard().await;

        std::fs::write(&next, "fetched").unwrap();
        // There is a file where the folder of the data should be.
        updater.data_dir = updater.place.program().to_owned();
        let why = updater.place(NEWER).await.unwrap_err();
        assert!(why.contains("could not be put in place"), "{why}");
        assert!(!next.exists());
        let runs = std::fs::read(updater.place.program()).unwrap();
        assert_eq!(runs, b"the version that runs");
    }

    /// Otherwise every update would be ended when the time of its trial is up.
    #[tokio::test]
    async fn a_version_that_is_kept_is_no_longer_watched() {
        let key = ReleaseKey::generate();
        let mut updater = updater("kept", &key, release(&key, |_| {})).await;
        std::fs::write(updater.place.next(), "fetched").unwrap();
        updater.place(NEWER).await.unwrap();
        assert!(updater.place.attempt().is_some());
        let (tell, ended) = std::sync::mpsc::channel();
        let long = Duration::from_secs(60);
        updater.trial = Some(Trial::watched(long, move |why| tell.send(why).unwrap()));
        updater.keep().await.unwrap();
        assert_eq!(updater.place.attempt(), None);
        assert_eq!(
            ended.recv_timeout(long),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[tokio::test]
    async fn a_mirror_is_held_to_the_key_that_is_built_in() {
        let key = ReleaseKey::generate();
        let built_in = Source {
            key: key.public(),
            feed: "https://example.com/havn".to_owned(),
        }
        .render();
        let own = source(&built_in, None).unwrap().unwrap();
        assert_eq!(own.feed, "https://example.com/havn");
        let foreign = ReleaseKey::generate();
        for (signed_with, trusted) in [(&key, true), (&foreign, false)] {
            let files = release(signed_with, |_| {});
            let mirror = serve(signed_with.public(), files).await.feed;
            let source = source(&built_in, Some(&mirror)).unwrap().unwrap();
            assert_eq!(source.feed, mirror);
            let newest = Feed::new(source).unwrap().newest().await;
            match newest {
                Ok(release) => assert!(trusted, "{release:?}"),
                Err(why) => assert!(!trusted && why.contains("not signed"), "{why}"),
            }
        }
        assert_eq!(source("", Some("https://example.com")).unwrap(), None);
    }

    #[test]
    fn where_an_update_cannot_be_made_it_says_why() {
        let this = std::env::current_exe().unwrap();
        let place = Place::of(this.with_file_name("havn-by-hand"));
        assert_eq!(by_hand(true, Some(&place)), None);
        let why = by_hand(false, Some(&place)).unwrap();
        assert!(why.contains("not started by systemd"), "{why}");
        let nowhere = Place::of(this.with_file_name("no-such-folder").join("havn"));
        let why = by_hand(true, Some(&nowhere)).unwrap();
        assert!(why.contains("may not write in"), "{why}");
        assert!(why.contains("no-such-folder"), "{why}");
        assert!(by_hand(true, None).is_some());
    }

    #[tokio::test]
    async fn a_program_that_does_not_run_or_say_its_version_is_told_apart() {
        let missing = version_of(Path::new("no-such-program")).await;
        assert!(missing.is_err());
        // The test program knows no --version, and stops with an error.
        let this = std::env::current_exe().unwrap();
        let error = version_of(&this).await.unwrap_err();
        assert!(error.contains("stopped with"), "{error}");
    }
}
