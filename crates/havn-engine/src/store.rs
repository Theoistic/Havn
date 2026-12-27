//! The engine's state on disk: one JSON file in the data directory,
//! replaced whole on every save so a crash mid-write leaves the old one.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use havn_ui_contract::data::cluster::Cluster;
use serde::{Deserialize, Serialize};

use crate::backup::STATE_FILE;
use crate::earlier;
use crate::world::World;

/// Bumped when the file's shape changes in a way old files cannot be read
/// as. A newer file is refused rather than misread.
const VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("cannot use the data directory {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("{path} is not a state file this version of Havn can read: {reason}")]
    Unreadable { path: PathBuf, reason: String },
}

/// What an installation and the server it runs on are called, as its state in
/// `dir` has it. `None` for what is not known: there is none yet, or it cannot
/// be read, which loading it says.
#[derive(Debug, Default, PartialEq)]
pub struct Names {
    pub cluster: Option<String>,
    pub server: Option<String>,
}

impl Names {
    pub fn read(dir: &Path) -> Self {
        #[derive(Deserialize)]
        struct Saved {
            world: World,
        }
        #[derive(Deserialize)]
        struct World {
            data: Data,
        }
        #[derive(Deserialize)]
        struct Data {
            cluster: Cluster,
        }
        let state = fs::read(dir.join(STATE_FILE)).unwrap_or_default();
        let Ok(saved) = serde_json::from_slice::<Saved>(&state) else {
            return Self::default();
        };
        let Cluster { name, nodes, .. } = saved.world.data.cluster;
        let own = nodes.into_iter().find(|node| node.control_plane);
        Self {
            cluster: Some(name),
            server: own.map(|node| node.name),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

#[derive(Serialize)]
struct Saving<'a> {
    version: u32,
    world: &'a World,
}

#[derive(Deserialize)]
struct Loading {
    version: u32,
    world: World,
}

impl Store {
    /// Uses `dir`, creating it if needed. Only its owner may look inside:
    /// the state and the audit log tell much about the apps.
    pub fn open(dir: &Path) -> Result<Self, StoreError> {
        fs::create_dir_all(dir).map_err(|source| StoreError::Io {
            path: dir.to_owned(),
            source,
        })?;
        #[cfg(unix)]
        if let Err(error) =
            fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        {
            tracing::warn!(dir = %dir.display(), %error, "other users of this server may read the data directory: its permissions could not be set");
        }
        Ok(Self {
            dir: dir.to_owned(),
        })
    }

    fn path(&self) -> PathBuf {
        self.dir.join(STATE_FILE)
    }

    /// The saved world, or `None` for a fresh installation.
    pub fn load(&self) -> Result<Option<World>, StoreError> {
        let path = self.path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(StoreError::Io { path, source }),
        };
        let unreadable = |error: serde_json::Error| StoreError::Unreadable {
            path: path.clone(),
            reason: error.to_string(),
        };
        let mut loaded: Loading = serde_json::from_slice(&bytes).map_err(unreadable)?;
        if loaded.version != VERSION {
            return Err(StoreError::Unreadable {
                path,
                reason: format!(
                    "it is version {}, and this Havn reads version {VERSION}",
                    loaded.version
                ),
            });
        }
        let earlier: earlier::State = serde_json::from_slice(&bytes).map_err(unreadable)?;
        earlier.take_over(&mut loaded.world);
        Ok(Some(loaded.world))
    }

    pub fn save(&self, world: &World) -> Result<(), StoreError> {
        let path = self.path();
        let bytes = serde_json::to_vec(&Saving {
            version: VERSION,
            world,
        })
        .map_err(|error| StoreError::Unreadable {
            path: path.clone(),
            reason: error.to_string(),
        })?;
        replace_file(&path, &bytes, false).map_err(|source| StoreError::Io { path, source })
    }
}

/// Puts `bytes` in the file at `path`, whole: after a crash or a power cut
/// it holds the old contents or the new ones. A `private` file can be read
/// by its owner alone, from the moment it exists; on Windows by the system
/// and the administrators too.
pub fn replace_file(path: &Path, bytes: &[u8], private: bool) -> io::Result<()> {
    replace_file_with(path, private, |file| file.write_all(bytes))
}

/// Like [`replace_file`], for more than should be held in memory: `write`
/// puts it in the file. If that fails nothing is left of it.
pub fn replace_file_with<T>(
    path: &Path,
    private: bool,
    write: impl FnOnce(&mut fs::File) -> io::Result<T>,
) -> io::Result<T> {
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    if private {
        // Only a new file gets the mode asked for, so one left by a crash
        // goes first. If it cannot go, making the new one says why.
        let _ = fs::remove_file(&partial);
        options.create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        // Nobody else can open it before it is kept from them.
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 0);
    }
    let mut file = options.open(&partial)?;
    let restricted = if private {
        keep_from_others(&partial)
    } else {
        Ok(())
    };
    let written = restricted
        .and_then(|()| write(&mut file))
        .and_then(|told| file.sync_all().map(|()| told));
    drop(file);
    // Replaces the old file in one step, also on Windows.
    let told = written
        .and_then(|told| fs::rename(&partial, path).map(|()| told))
        .inspect_err(|_| {
            let _ = fs::remove_file(&partial);
        })?;
    if let Some(dir) = path.parent() {
        sync_folder(dir)?;
    }
    Ok(told)
}

/// Lets nobody open `file` but its owner, the system and the administrators.
/// It has the access list of its folder before, which often lets every user
/// read.
#[cfg(windows)]
fn keep_from_others(file: &Path) -> io::Result<()> {
    // By their numbers: the names are in the language of the system.
    const OWNER: &str = "*S-1-3-4:F";
    const SYSTEM: &str = "*S-1-5-18:F";
    const ADMINISTRATORS: &str = "*S-1-5-32-544:F";
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let icacls = Path::new(&windows).join("System32\\icacls.exe");
    // In a folder that hands nothing down, a new file has a list of its own.
    // The first call empties that one, the second what the folder gives.
    let calls: [&[&str]; 2] = [
        &["/reset"],
        &["/inheritance:r", "/grant:r", OWNER, SYSTEM, ADMINISTRATORS],
    ];
    for call in calls {
        let mut icacls = std::process::Command::new(&icacls);
        let said = icacls.arg(file).args(call).output()?;
        if !said.status.success() {
            return Err(io::Error::other(format!(
                "it cannot be kept from the other users of this computer: {}",
                String::from_utf8_lossy(&said.stderr).trim()
            )));
        }
    }
    Ok(())
}

/// The mode it was made with does.
#[cfg(not(windows))]
#[allow(clippy::unnecessary_wraps)]
fn keep_from_others(_: &Path) -> io::Result<()> {
    Ok(())
}

/// Puts the names in `folder` on the disk: what was renamed or removed there
/// stays so when the power goes. Windows does that by itself, and cannot open
/// a folder.
pub fn sync_folder(folder: &Path) -> io::Result<()> {
    if cfg!(unix) {
        match fs::File::open(folder)?.sync_all() {
            // A network share, where backups may go, need not offer this.
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => {}
            synced => synced?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[cfg(unix)]
    #[test]
    fn only_the_owner_may_look_into_the_data_directory() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("havn-store-open-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        Store::open(&dir).unwrap();
        let mode = fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_is_replaced_whole_and_a_private_one_is_the_owners_alone() {
        let dir = std::env::temp_dir().join(format!("havn-replace-file-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("havn.key");
        // Left behind by a crash, readable by everyone and longer than
        // what is written now.
        let partial = dir.join("havn.key.partial");
        for private in [false, true] {
            fs::write(&partial, "left behind by a crash").unwrap();
            replace_file(&path, b"new", private).unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"new");
            assert!(!partial.exists());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        #[cfg(windows)]
        {
            let icacls = |on: &Path, args: &[&str]| {
                let mut icacls = std::process::Command::new("icacls");
                let said = icacls.arg(on).args(args).output().unwrap();
                String::from_utf8_lossy(&said.stdout).into_owned()
            };
            let only_the_three = || {
                let listed = icacls(&path, &[]);
                assert_eq!(listed.matches(":(F)").count(), 3, "{listed}");
                assert!(!listed.contains("(I)"), "nothing of its folder's: {listed}");
            };
            only_the_three();
            // The same in a folder that hands nothing down to its files.
            icacls(&dir, &["/inheritance:r", "/grant", "*S-1-1-0:F"]);
            replace_file(&path, b"new", true).unwrap();
            only_the_three();
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
