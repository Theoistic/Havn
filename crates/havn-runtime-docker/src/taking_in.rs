//! What another server gives for an image, checked on its way into this
//! engine.
//!
//! That server may be broken, or in other hands, and an engine takes in
//! whatever an archive names: another image under the name of a database's,
//! say. So an archive has to hold one image, under the one name that was
//! asked for, and that image has to be one whose id is known.
//!
//! An engine calls an image by the digest of its configuration, or, when it
//! keeps images in containerd's store, by the digest of its manifest or
//! index. Whichever of them is known leads to the rest: a digest names what
//! it is made of. The layers are not looked at here. The engine compares each
//! with the configuration when it unpacks it.
//!
//! The archive goes through piece by piece, and is kept nowhere. Only its end
//! is held back until all was looked at, and never comes if anything is
//! wrong: of an archive that breaks off an engine takes nothing.

mod scan;
mod strict;

use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::{StreamExt, TryStreamExt, stream};
use havn_runtime_api::{ArchiveStream, ImageRef};
use havn_types::ImageId;
use serde_json::Value;
use sha2::{Digest, Sha256};

use self::scan::{END, Files, Scan};

/// The name an image gets in an engine with containerd's store.
const NAME: &str = "io.containerd.image.name";

/// Each id that engines have for an image, or why its archive is refused.
type Ids = Result<Vec<ImageId>, String>;

/// What became of the check. `None` while it goes on.
#[derive(Clone, Default)]
pub(crate) struct Verdict(Arc<Mutex<Option<Ids>>>);

impl Verdict {
    pub fn given(&self) -> Option<Ids> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn give(&self, verdict: Ids) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(verdict);
    }

    fn refuse(&self, why: String) -> io::Error {
        self.give(Err(why.clone()));
        io::Error::new(io::ErrorKind::InvalidData, why)
    }
}

/// `archive`, which ends only if it holds `image` and nothing else, and that
/// is one of those `known`.
pub(crate) fn checked(
    archive: ArchiveStream,
    image: &ImageRef,
    known: &[ImageId],
) -> (ArchiveStream, Verdict) {
    let verdict = Verdict::default();
    let asked = Asked {
        name: short(image.as_str()).to_owned(),
        known: known.to_vec(),
    };
    let start = Some((archive, Scan::default()));
    let given = verdict.clone();
    let passed = stream::try_unfold(start, move |state| {
        let (asked, verdict) = (asked.clone(), given.clone());
        async move {
            let Some((mut archive, mut scan)) = state else {
                return Ok(None);
            };
            while let Some(piece) = archive.try_next().await? {
                let passed = scan.take(&piece).map_err(|why| verdict.refuse(why))?;
                if !passed.is_empty() {
                    return Ok(Some((passed, Some((archive, scan)))));
                }
            }
            let ids = scan.end().and_then(|files| asked.ids_in(&files));
            verdict.give(Ok(ids.map_err(|why| verdict.refuse(why))?));
            Ok(Some((END.to_vec(), None)))
        }
    });
    (passed.boxed(), verdict)
}

#[derive(Clone)]
struct Asked {
    name: String,
    known: Vec<ImageId>,
}

impl Asked {
    /// The ids of this image, if what an archive says of itself is about it
    /// alone.
    fn ids_in(&self, files: &Files) -> Ids {
        let list = strict::read(files.get("manifest.json")?)?;
        let [listed] = items(&list) else {
            return Err("it does not hold exactly one image".to_owned());
        };
        let [name] = items(&listed["RepoTags"]) else {
            return Err("its image does not have exactly one name".to_owned());
        };
        self.is_name(name)?;
        let config = files.get(text(&listed["Config"])?)?;
        let config = digest(config);
        // An engine with containerd's store goes by this one instead.
        let root = if files.has("index.json") {
            Some(self.root(files)?)
        } else {
            None
        };
        let is_known = |digest: &str| self.known.iter().any(|id| id.as_str() == digest);
        let is_right = match &root {
            None => is_known(&config),
            Some(root) if is_known(root) => leads_to(files, root, &config)?,
            // The configuration names no manifest, so what does has to be
            // about that alone.
            Some(root) => is_known(&config) && is_manifest_of(files, root, &config)?,
        };
        if is_right {
            let ids = [Some(config), root].into_iter().flatten();
            Ok(ids.map(ImageId::new).collect())
        } else {
            Err(format!("it is not the image Havn knows as {}", self.name))
        }
    }

    /// The digest of the one thing the index of the archive names.
    fn root(&self, files: &Files) -> Result<String, String> {
        let index = strict::read(files.get("index.json")?)?;
        let [listed] = items(&index["manifests"]) else {
            return Err("its index does not name exactly one image".to_owned());
        };
        self.is_name(&listed["annotations"][NAME])?;
        text(&listed["digest"]).map(str::to_owned)
    }

    fn is_name(&self, name: &Value) -> Result<(), String> {
        let name = short(text(name)?);
        if name == self.name {
            Ok(())
        } else {
            Err(format!("it holds {name:?}, not {}", self.name))
        }
    }
}

/// `name` without the registry it is in when none is given.
fn short(name: &str) -> &str {
    let name = name.strip_prefix("docker.io/").unwrap_or(name);
    name.strip_prefix("library/").unwrap_or(name)
}

fn items(list: &Value) -> &[Value] {
    list.as_array().map_or(&[], Vec::as_slice)
}

fn text(value: &Value) -> Result<&str, String> {
    let text = value.as_str();
    text.ok_or_else(|| "it does not say what an archive of an image says".to_owned())
}

fn digest(bytes: &[u8]) -> String {
    let hash = Sha256::digest(bytes);
    let digits: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("sha256:{digits}")
}

/// What the archive has under `wanted`, if it is that.
fn blob(files: &Files, wanted: &str) -> Result<Value, String> {
    let name = wanted.replacen(':', "/", 1);
    let bytes = files.get(&format!("blobs/{name}"))?;
    if digest(bytes) != wanted {
        return Err(format!("{wanted} in it is something else"));
    }
    strict::read(bytes)
}

/// Whether `root` is a manifest whose configuration is `config`, or an index
/// that names one.
fn leads_to(files: &Files, root: &str, config: &str) -> Result<bool, String> {
    if is_manifest_of(files, root, config)? {
        return Ok(true);
    }
    let index = blob(files, root)?;
    for listed in items(&index["manifests"]) {
        let named = text(&listed["digest"])?;
        // Those of other systems are named and not in the archive.
        let is_there = files.has(&format!("blobs/{}", named.replacen(':', "/", 1)));
        if is_there && is_manifest_of(files, named, config)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_manifest_of(files: &Files, manifest: &str, config: &str) -> Result<bool, String> {
    let manifest = blob(files, manifest)?;
    Ok(manifest["config"]["digest"] == config && manifest.get("manifests").is_none())
}

#[cfg(test)]
mod tests;
