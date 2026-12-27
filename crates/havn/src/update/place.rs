//! Putting a new version of Havn in the place of this one, and the old one
//! back when the new one does not stay up. Files only: what starts and stops
//! programs is the caller's, so that every step can be tested by itself.
//!
//! Beside the program lie, while they are of use:
//!
//! - `havn.next`: the new version, as it was fetched;
//! - `havn.previous`: the version before this one;
//! - `havn.update`: the record of an attempt ([`Attempt`]).
//!
//! The record is there and not in the data directory because it must be read
//! before the settings are, which say where that is: a new version may be one
//! that cannot read them. The files of the data directory that a new version
//! may rewrite are copied to its folder `before-update`.
//!
//! `havn.previous` is only there while the whole state that goes with it is,
//! so that whoever goes back by hand cannot take a program with the wrong one.
//!
//! Power may go at any moment. Every file is replaced whole, and the steps
//! are in an order in which each beginning of them leaves a server that
//! starts:
//!
//! | Putting in place               | When it ends after this step        |
//! |--------------------------------|-------------------------------------|
//! | 1. write the record            | this version starts, clears away what came of the others, and forgets it |
//! | 2. drop the last way back      | the same                            |
//! | 3. copy the state              | the same                            |
//! | 4. copy `havn.previous`        | the same                            |
//! | 5. `next` over the program     | the new version starts, on trial    |
//! | 6. copy the state again        | the same; each file is of 3 or of 6 |
//!
//! | Putting back                   | When it ends after this step        |
//! |--------------------------------|-------------------------------------|
//! | 1. note why                    | the new version starts, and does it again |
//! | 2. copy the state back         | the same                            |
//! | 3. `previous` over the program | the old version starts and says why |
//! | 4. clear away, the record last | it says why once more, or is done   |
//!
//! The new version stays from the moment the record is gone.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use havn_engine::backup::BEFORE_UPDATE_DIR;
use havn_engine::update::REWRITTEN;
use havn_engine::{replace_file, replace_file_with, sync_folder};
use serde::{Deserialize, Serialize};

/// Where a program and the parts of its update are.
#[derive(Clone, Debug)]
pub struct Place {
    program: PathBuf,
    /// Puts the names in the program's folder on the disk: [`sync_folder`],
    /// or in a test one that fails.
    sync: fn(&Path) -> io::Result<()>,
}

/// An update, from when the new version is about to be put in place until it
/// has shown that it stays up. Written by one version and read by another, so
/// a field that is not there has its default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Attempt {
    pub from: String,
    pub to: String,
    /// Where the state that goes with it is.
    pub data_dir: PathBuf,
    stage: Stage,
}

/// How far an attempt has come.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    /// The new version is being put in place, and had no start yet.
    #[default]
    Placing,
    /// It was started, and has not said that it ended.
    Started,
    /// It was asked to stop, which says nothing against it: its next start
    /// is again the first.
    Stopped,
    /// It ended with this error.
    Failed(String),
    /// The version before it is being put back, for this reason.
    PutBack(String),
}

/// What a start of Havn is to the attempt on record.
#[derive(Debug, PartialEq, Eq)]
pub enum Begun {
    /// Nothing.
    Plain,
    /// The first start of the new version.
    OnTrial { to: String },
    /// The old version again, after the new one did not stay up.
    PutBack { to: String, why: String },
    /// The new version did not stay up. The old program is in its place now:
    /// start that instead of going on.
    StartPrevious { to: String, why: String },
}

impl Place {
    pub fn of(program: PathBuf) -> Self {
        Self {
            program,
            sync: sync_folder,
        }
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    /// Where a fetched version goes.
    pub fn next(&self) -> PathBuf {
        self.program.with_extension("next")
    }

    fn previous(&self) -> PathBuf {
        self.program.with_extension("previous")
    }

    fn record(&self) -> PathBuf {
        self.program.with_extension("update")
    }

    pub fn folder(&self) -> &Path {
        self.program.parent().unwrap_or(Path::new("."))
    }

    /// Whether Havn may write where its program is. Clears away what an
    /// update that was cut off had fetched.
    pub fn is_writable(&self) -> bool {
        let next = self.next();
        File::create(&next)
            .and_then(|_| fs::remove_file(&next))
            .is_ok()
    }

    /// The attempt on record. One that cannot be read is told about and
    /// counts as none: the program that is in place goes on.
    pub fn attempt(&self) -> Option<Attempt> {
        let path = self.record();
        let attempt = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
            Err(error) => Err(error),
        };
        attempt
            .inspect_err(|error| eprintln!("cannot read {}: {error}", path.display()))
            .ok()
    }

    fn write(&self, attempt: &Attempt) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(attempt).map_err(io::Error::other)?;
        replace_file(&self.record(), &bytes, false)
    }

    /// Puts what was just renamed or removed beside the program on the disk.
    /// It is done by then, whatever comes of this: an error, which is told
    /// about, only means that a power cut could undo it.
    fn settle(&self) {
        let folder = self.folder();
        if let Err(error) = (self.sync)(folder) {
            eprintln!("cannot sync {}: {error}", folder.display());
        }
    }

    /// Takes the record away: whichever version runs stays.
    pub fn forget(&self) -> io::Result<()> {
        remove(&self.record())?;
        self.settle();
        Ok(())
    }

    /// Throws away a fetched version.
    pub fn discard(&self) -> io::Result<()> {
        remove(&self.next())
    }

    // ---- the version before ----

    /// Keeps what the way back from the next version takes, in the place of
    /// what the last update kept.
    fn keep_way_back(&self, data_dir: &Path) -> io::Result<()> {
        self.drop_way_back(data_dir)?;
        copy_state(data_dir, &data_dir.join(BEFORE_UPDATE_DIR))?;
        copy(&self.program, &self.previous())
    }

    fn drop_way_back(&self, data_dir: &Path) -> io::Result<()> {
        remove(&self.previous())?;
        self.settle();
        absent(fs::remove_dir_all(data_dir.join(BEFORE_UPDATE_DIR)))
    }

    /// Takes away all that an attempt left when the version before it runs.
    /// The record goes last, so that what is cut off or fails is done again
    /// at the next start.
    fn clear_away(&self, data_dir: &Path) -> io::Result<()> {
        let next = self.discard();
        self.drop_way_back(data_dir).and(next)?;
        self.forget()
    }

    /// Puts the fetched version `to` in the place of `from`, which runs on
    /// the state in `data_dir`. After an error `from` is still in place, and
    /// the fetched version is gone.
    pub fn put_in_place(&self, from: &str, to: &str, data_dir: &Path) -> io::Result<()> {
        self.write(&Attempt {
            from: from.to_owned(),
            to: to.to_owned(),
            data_dir: data_dir.to_owned(),
            stage: Stage::Placing,
        })
        .and_then(|()| self.keep_way_back(data_dir))
        .and_then(|()| fs::rename(self.next(), &self.program))
        .inspect_err(|_| {
            // What does not go now goes when `from` is started again.
            let _ = self.clear_away(data_dir);
        })?;
        self.settle();
        Ok(())
    }

    // ---- a start ----

    /// What this start of the version `running` is to the attempt on record.
    /// Puts the old version back if the new one had its start.
    pub fn begin(&self, running: &str) -> Begun {
        let Some(mut attempt) = self.attempt() else {
            return Begun::Plain;
        };
        let to = attempt.to.clone();
        if running != to {
            let cleared = match attempt.stage {
                Stage::PutBack(why) if running == attempt.from => {
                    return Begun::PutBack { to, why };
                }
                // It never got as far as the new version.
                Stage::Placing if running == attempt.from => self.clear_away(&attempt.data_dir),
                // Someone put this one here by hand, and may still need what
                // was kept.
                _ => self.forget(),
            };
            if let Err(error) = cleared {
                eprintln!("cannot clear away what is left of the update to {to}: {error}");
            }
            return Begun::Plain;
        }
        let failed = match std::mem::replace(&mut attempt.stage, Stage::Started) {
            Stage::Placing | Stage::Stopped => None,
            Stage::Started => Some("it stopped without saying why, or the power went".to_owned()),
            Stage::Failed(why) | Stage::PutBack(why) => Some(why),
        };
        if let Some(why) = failed {
            match self.put_back(&attempt, &why) {
                Ok(()) => return Begun::StartPrevious { to, why },
                // Better this one, once more, than none.
                Err(error) => eprintln!("cannot put {} back: {error}", attempt.from),
            }
        }
        if let Err(error) = self.write(&attempt) {
            eprintln!("cannot write {}: {error}", self.record().display());
        }
        Begun::OnTrial { to }
    }

    fn put_back(&self, attempt: &Attempt, why: &str) -> io::Result<()> {
        // First whether it can be done at all: a state without its program,
        // or the other way round, is worse than either version.
        let kept = attempt.data_dir.join(BEFORE_UPDATE_DIR);
        for needed in [&self.previous(), &kept.join(REWRITTEN[0])] {
            fs::metadata(needed).map_err(|error| {
                io::Error::new(error.kind(), format!("{}: {error}", needed.display()))
            })?;
        }
        self.write(&Attempt {
            stage: Stage::PutBack(why.to_owned()),
            ..attempt.clone()
        })?;
        copy_state(&kept, &attempt.data_dir)?;
        fs::rename(self.previous(), &self.program)?;
        self.settle();
        Ok(())
    }

    /// The old version runs again, and its state says why: nothing of the
    /// attempt is needed any more.
    pub fn noted(&self) -> io::Result<()> {
        self.attempt()
            .map_or(Ok(()), |attempt| self.clear_away(&attempt.data_dir))
    }

    // ---- an end ----

    /// Havn, which is version `running`, has stopped: because it was asked
    /// to, or with an error.
    pub fn stopped(&self, running: &str, how: Result<(), String>) -> io::Result<()> {
        let Some(mut attempt) = self.attempt() else {
            return Ok(());
        };
        if running == attempt.to {
            attempt.stage = how.map_or_else(Stage::Failed, |()| Stage::Stopped);
            self.write(&attempt)
        } else if attempt.stage == Stage::Placing {
            // The new version is in place. What this one did since the state
            // was copied goes along with it if it is put back.
            let data_dir = &attempt.data_dir;
            copy_state(data_dir, &data_dir.join(BEFORE_UPDATE_DIR))
        } else {
            Ok(())
        }
    }
}

/// Copies the files that a newer version may rewrite, each whole.
fn copy_state(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for name in REWRITTEN {
        let file = from.join(name);
        if file.exists() {
            let bytes = fs::read(file)?;
            // Private, as the key among them is.
            replace_file(&to.join(name), &bytes, true)?;
        }
    }
    Ok(())
}

/// Copies a program, whole, with its permissions.
fn copy(from: &Path, to: &Path) -> io::Result<()> {
    let mut program = File::open(from)?;
    let permissions = program.metadata()?.permissions();
    replace_file_with(to, false, |file| {
        io::copy(&mut program, file)?;
        file.set_permissions(permissions)
    })
}

/// Removes `file`, if it is there.
fn remove(file: &Path) -> io::Result<()> {
    absent(fs::remove_file(file))
}

/// Nothing to remove is as good as removed.
fn absent(removed: io::Result<()>) -> io::Result<()> {
    match removed {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const OLD: &str = "0.1.0";
    const NEW: &str = "0.2.0";
    const STATE: &str = REWRITTEN[0];

    /// A server with version `OLD` on it, and `NEW` fetched. Its programs
    /// are files that hold their version.
    struct Server {
        place: Place,
        data: PathBuf,
    }

    impl Server {
        fn new(test: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("havn-place-{test}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let data = dir.join("data");
            fs::create_dir_all(&data).unwrap();
            let place = Place::of(dir.join("havn"));
            fs::write(place.program(), OLD).unwrap();
            fs::write(place.next(), NEW).unwrap();
            let server = Self { place, data };
            server.write_state("written by the old");
            fs::write(server.data.join(REWRITTEN[2]), "the key").unwrap();
            server
        }

        fn write_state(&self, text: &str) {
            fs::write(self.data.join(STATE), text).unwrap();
        }

        fn state(&self) -> String {
            fs::read_to_string(self.data.join(STATE)).unwrap()
        }

        /// The version that the service manager would start.
        fn program(&self) -> String {
            fs::read_to_string(self.place.program()).unwrap()
        }

        fn put_in_place(&self) -> io::Result<()> {
            self.place.put_in_place(OLD, NEW, &self.data)
        }

        /// The service manager starts Havn. Answers the version that runs
        /// in the end, and what its start was.
        fn start(&self) -> (String, Begun) {
            let version = self.program();
            match self.place.begin(&version) {
                Begun::StartPrevious { .. } => self.start(),
                begun => (version, begun),
            }
        }

        fn kept(&self) -> PathBuf {
            self.data.join(BEFORE_UPDATE_DIR)
        }

        fn is_old_and_whole(&self) {
            assert_eq!(self.start(), (OLD.to_owned(), Begun::Plain));
            assert_eq!(self.state(), "written by the old");
            assert_eq!(self.place.attempt(), None, "nothing is left to undo");
        }

        /// Nothing of an attempt lies about, nor a way back that is none.
        fn is_clear(&self) {
            for left in [self.place.next(), self.place.previous(), self.kept()] {
                assert!(!left.exists(), "{}", left.display());
            }
            assert_eq!(self.place.attempt(), None);
        }

        fn is_put_back(&self, reason: &str) {
            let (version, begun) = self.start();
            let Begun::PutBack { to, why } = begun else {
                panic!("{version} started as {begun:?}");
            };
            assert_eq!((version.as_str(), to.as_str()), (OLD, NEW));
            assert!(why.contains(reason), "{why}");
            assert_eq!(self.state(), "written by the old");
        }
    }

    fn on_trial() -> (String, Begun) {
        let to = NEW.to_owned();
        (to.clone(), Begun::OnTrial { to })
    }

    #[test]
    fn a_new_version_that_stays_up_is_kept() {
        let server = Server::new("kept");
        server.put_in_place().unwrap();
        server.write_state("the last the old one wrote");
        server.place.stopped(OLD, Ok(())).unwrap();
        assert_eq!(server.start(), on_trial());
        server.write_state("written by the new");
        server.place.forget().unwrap();
        // Whatever happens later is not the update's.
        server.place.stopped(NEW, Err("a bug".into())).unwrap();
        assert_eq!(server.start(), (NEW.to_owned(), Begun::Plain));
        assert_eq!(server.state(), "written by the new");
        // What going back by hand needs is still there.
        let previous = fs::read_to_string(server.place.previous()).unwrap();
        assert_eq!(previous, OLD);
        let kept = fs::read_to_string(server.kept().join(STATE)).unwrap();
        assert_eq!(kept, "the last the old one wrote");
    }

    /// Going back by hand is the program's move and then the state's copy.
    #[test]
    fn going_back_by_hand_while_the_new_one_is_on_trial_ends_that() {
        let server = Server::new("back-by-hand");
        server.put_in_place().unwrap();
        assert_eq!(server.start(), on_trial());
        let place = &server.place;
        fs::rename(place.previous(), place.program()).unwrap();
        place.stopped(NEW, Ok(())).unwrap();
        assert_eq!(server.start(), (OLD.to_owned(), Begun::Plain));
        assert_eq!(place.attempt(), None);
        assert!(
            server.kept().join(STATE).exists(),
            "whoever forgot to copy the state still can"
        );
    }

    #[test]
    fn a_new_version_that_fails_is_replaced_by_the_old_one_and_its_state() {
        let server = Server::new("fails");
        server.put_in_place().unwrap();
        server.place.stopped(OLD, Ok(())).unwrap();
        assert_eq!(server.start(), on_trial());
        server.write_state("written by the new");
        let why = "cannot listen on 0.0.0.0:7080".to_owned();
        server.place.stopped(NEW, Err(why)).unwrap();
        server.is_put_back("cannot listen on 0.0.0.0:7080");
        // Until that is noted it is said again, and then no more.
        server.is_put_back("cannot listen on 0.0.0.0:7080");
        // Not even when this one ends too before it could.
        server.place.stopped(OLD, Err("the same".into())).unwrap();
        server.is_put_back("cannot listen on 0.0.0.0:7080");
        server.place.noted().unwrap();
        // The state of then would be weeks old when someone finds it.
        server.is_clear();
        server.is_old_and_whole();
    }

    #[test]
    fn a_new_version_that_dies_is_replaced_without_a_guess_at_why() {
        let server = Server::new("dies");
        server.put_in_place().unwrap();
        assert_eq!(server.start(), on_trial());
        server.write_state("half written by the new");
        server.is_put_back("without saying why");
    }

    #[test]
    fn stopping_a_new_version_on_trial_says_nothing_against_it() {
        let server = Server::new("asked");
        server.put_in_place().unwrap();
        for _ in 0..3 {
            assert_eq!(server.start(), on_trial());
            server.place.stopped(NEW, Ok(())).unwrap();
        }
    }

    // ---- the power goes ----

    /// The steps of [`Place::put_in_place`], done by hand up to one of them.
    #[test]
    fn the_power_may_go_after_each_step_of_putting_in_place() {
        for steps in 0..=6 {
            let server = Server::new(&format!("cut-placing-{steps}"));
            let Server { place, data } = &server;
            // What the last update kept.
            fs::write(place.previous(), "0.0.9").unwrap();
            fs::create_dir(server.kept()).unwrap();
            fs::write(server.kept().join(STATE), "of long ago").unwrap();
            if steps >= 1 {
                place
                    .write(&Attempt {
                        from: OLD.into(),
                        to: NEW.into(),
                        data_dir: data.clone(),
                        stage: Stage::Placing,
                    })
                    .unwrap();
            }
            if steps >= 2 {
                place.drop_way_back(data).unwrap();
            }
            if steps >= 3 {
                copy_state(data, &server.kept()).unwrap();
            }
            if steps >= 4 {
                copy(place.program(), &place.previous()).unwrap();
            }
            if steps < 5 {
                server.is_old_and_whole();
                if steps == 0 {
                    assert!(place.previous().exists() && server.kept().exists());
                } else {
                    server.is_clear();
                }
                // And the update can be made once more.
                fs::write(place.next(), NEW).unwrap();
                server.put_in_place().unwrap();
                assert_eq!(server.start(), on_trial());
                continue;
            }
            fs::rename(place.next(), place.program()).unwrap();
            if steps >= 6 {
                copy_state(data, &server.kept()).unwrap();
            }
            assert_eq!(server.start(), on_trial(), "after step {steps}");
            server.is_put_back("the power went");
        }
    }

    /// The same for [`Place::put_back`].
    #[test]
    fn the_power_may_go_after_each_step_of_putting_back() {
        for steps in 0..=3 {
            let server = Server::new(&format!("cut-back-{steps}"));
            let Server { place, data } = &server;
            server.put_in_place().unwrap();
            assert_eq!(server.start(), on_trial());
            server.write_state("written by the new");
            place.stopped(NEW, Err("a bug".into())).unwrap();
            let mut attempt = place.attempt().unwrap();
            if steps >= 1 {
                attempt.stage = Stage::PutBack("a bug".into());
                place.write(&attempt).unwrap();
            }
            if steps >= 2 {
                copy_state(&server.kept(), data).unwrap();
            }
            if steps >= 3 {
                fs::rename(place.previous(), place.program()).unwrap();
            }
            server.is_put_back("a bug");
            // Step 4, cut off before the record is gone, and whole.
            place.drop_way_back(data).unwrap();
            server.is_put_back("a bug");
            place.noted().unwrap();
            server.is_clear();
            server.is_old_and_whole();
        }
    }

    #[test]
    fn a_file_half_written_when_the_power_went_is_in_nobodys_way() {
        let server = Server::new("partial");
        let partial = server.place.folder().join("havn.update.partial");
        fs::write(&partial, "{\"from\":").unwrap();
        fs::write(server.data.join("state.json.partial"), "{").unwrap();
        server.is_old_and_whole();
        server.put_in_place().unwrap();
        assert_eq!(server.start(), on_trial());
        assert!(!partial.exists());
    }

    // ---- what goes wrong ----

    #[test]
    fn what_cannot_be_put_in_place_leaves_everything_as_it_was() {
        let server = Server::new("no-next");
        fs::remove_file(server.place.next()).unwrap();
        server.put_in_place().unwrap_err();
        server.is_clear();
        server.is_old_and_whole();
    }

    #[test]
    fn a_program_that_cannot_be_put_in_place_is_not_left_on_a_full_disk() {
        let server = Server::new("no-room");
        // The state cannot be copied: a folder is where a file should be.
        fs::remove_file(server.data.join(STATE)).unwrap();
        fs::create_dir(server.data.join(STATE)).unwrap();
        server.put_in_place().unwrap_err();
        server.is_clear();
        assert_eq!(server.start(), (OLD.to_owned(), Begun::Plain));
    }

    /// Some filesystems refuse it, and by then the program is in its place.
    #[test]
    fn a_folder_that_cannot_be_synced_does_not_undo_what_was_done_in_it() {
        let mut server = Server::new("no-sync");
        server.place.sync = |_| Err(io::Error::other("the disk does not answer"));
        server.put_in_place().unwrap();
        assert_eq!(server.program(), NEW);
        assert_eq!(server.place.attempt().unwrap().to, NEW);
        assert_eq!(server.start(), on_trial());
        server.write_state("written by the new");
        server.is_put_back("the power went");
        server.place.noted().unwrap();
        server.is_clear();

        fs::write(server.place.next(), NEW).unwrap();
        server.put_in_place().unwrap();
        assert_eq!(server.start(), on_trial());
        server.place.forget().unwrap();
        assert_eq!(server.start(), (NEW.to_owned(), Begun::Plain));
    }

    #[test]
    fn a_new_version_goes_on_when_the_old_one_is_gone() {
        for (test, gone) in [("no-previous", true), ("no-state", false)] {
            let server = Server::new(test);
            server.put_in_place().unwrap();
            assert_eq!(server.start(), on_trial());
            server.write_state("written by the new");
            if gone {
                fs::remove_file(server.place.previous()).unwrap();
            } else {
                fs::remove_dir_all(server.kept()).unwrap();
            }
            assert_eq!(server.start(), on_trial(), "{test}");
            assert_eq!(server.state(), "written by the new", "{test}");
        }
    }

    #[test]
    fn a_version_put_there_by_hand_ends_the_attempt() {
        for (test, version) in [("by-hand-newer", "0.3.0"), ("by-hand-older", OLD)] {
            let server = Server::new(test);
            server.put_in_place().unwrap();
            assert_eq!(server.start(), on_trial());
            fs::write(server.place.program(), version).unwrap();
            assert_eq!(server.start(), (version.to_owned(), Begun::Plain));
            assert_eq!(server.place.attempt(), None);
        }
    }

    #[test]
    fn a_record_that_cannot_be_read_stops_no_start() {
        let server = Server::new("record");
        fs::write(server.place.record(), "not a record").unwrap();
        assert_eq!(server.start(), (OLD.to_owned(), Begun::Plain));
        // One of another version, with other things in it.
        let other = format!(r#"{{"from":"{OLD}","to":"{NEW}","mood":"good"}}"#);
        fs::write(server.place.record(), other).unwrap();
        assert_eq!(server.place.attempt().unwrap().to, NEW);
    }

    #[test]
    fn whether_the_folder_can_be_written_is_tried_and_leaves_nothing() {
        let server = Server::new("writable");
        assert!(server.place.is_writable());
        assert!(!server.place.next().exists());
        let nowhere = Place::of(server.data.join("missing").join("havn"));
        assert!(!nowhere.is_writable());
    }

    #[cfg(unix)]
    #[test]
    fn the_copy_of_a_program_can_be_run_and_that_of_the_key_only_read_by_its_owner() {
        use std::os::unix::fs::PermissionsExt as _;
        let server = Server::new("modes");
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let executable = fs::Permissions::from_mode(0o755);
        fs::set_permissions(server.place.program(), executable).unwrap();
        server.put_in_place().unwrap();
        assert_eq!(mode(&server.place.previous()), 0o755);
        let key = server.kept().join(REWRITTEN[2]);
        assert_eq!(mode(&key), 0o600);
    }
}
