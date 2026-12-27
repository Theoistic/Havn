//! What is on the volumes of the mock: what is copied there, and what a test
//! writes, as if a container had.

use std::collections::BTreeMap;
use std::io::{Error, Read, Result};
use std::path::{Component, Path, PathBuf};

use havn_types::Timestamp;
use tar::{EntryType, Header};

pub(crate) struct Volume {
    pub made: Timestamp,
    pub labels: BTreeMap<String, String>,
    /// By their path below the volume. The volume itself has an empty one.
    files: BTreeMap<PathBuf, File>,
}

struct File {
    header: Header,
    link: Option<PathBuf>,
    contents: Vec<u8>,
}

impl File {
    fn new(kind: EntryType, mode: u32, contents: &[u8]) -> Self {
        let mut header = Header::new_gnu();
        header.set_entry_type(kind);
        header.set_mode(mode);
        header.set_uid(0);
        header.set_gid(0);
        header.set_size(contents.len() as u64);
        Self {
            header,
            link: None,
            contents: contents.to_vec(),
        }
    }
}

impl Volume {
    pub fn new(made: Timestamp, labels: BTreeMap<String, String>) -> Self {
        let root = File::new(EntryType::Directory, 0o755, &[]);
        Self {
            made,
            labels,
            files: BTreeMap::from([(PathBuf::new(), root)]),
        }
    }

    pub fn write(&mut self, path: &str, contents: &[u8]) {
        let file = File::new(EntryType::Regular, 0o644, contents);
        self.files.insert(PathBuf::from(path), file);
    }

    /// The files on it, by path, folders and links aside.
    pub fn contents(&self) -> BTreeMap<String, Vec<u8>> {
        let files = self.files.iter();
        let files = files.filter(|(_, file)| file.header.entry_type().is_file());
        files
            .map(|(path, file)| {
                let parts: Vec<_> = path.iter().map(|part| part.to_string_lossy()).collect();
                (parts.join("/"), file.contents.clone())
            })
            .collect()
    }

    /// All that is on it, as a tar of the folder `name`.
    pub fn packed(&self, name: &str) -> Result<Vec<u8>> {
        let mut tar = tar::Builder::new(Vec::new());
        for (path, file) in &self.files {
            let mut header = file.header.clone();
            let path = Path::new(name).join(path);
            match &file.link {
                Some(link) => tar.append_link(&mut header, path, link)?,
                None => tar.append_data(&mut header, path, &file.contents[..])?,
            }
        }
        tar.into_inner()
    }
}

/// One file of a tar, with where it goes.
pub(crate) struct Unpacked {
    /// Its full path in the container.
    pub path: PathBuf,
    file: File,
}

impl Unpacked {
    /// Puts it on `volume`, which the container finds at `mount`.
    pub fn onto(self, volume: &mut Volume, mount: &str) {
        if let Ok(path) = self.path.strip_prefix(mount) {
            volume.files.insert(path.to_owned(), self.file);
        }
    }
}

/// The files of `tar`, for the folder `into`. One that was cut off is an
/// error.
pub(crate) fn unpack(tar: &[u8], into: &str) -> Result<Vec<Unpacked>> {
    let mut files = Vec::new();
    for entry in tar::Archive::new(tar).entries()? {
        let mut entry = entry?;
        let name = entry.path()?.into_owned();
        if !name
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(Error::other(format!("{} is outside", name.display())));
        }
        let mut contents = Vec::new();
        entry.read_to_end(&mut contents)?;
        if contents.len() as u64 != entry.size() {
            return Err(Error::other("the archive was cut off"));
        }
        files.push(Unpacked {
            path: Path::new(into).join(name),
            file: File {
                link: entry.link_name()?.map(|link| link.into_owned()),
                header: entry.header().clone(),
                contents,
            },
        });
    }
    Ok(files)
}
