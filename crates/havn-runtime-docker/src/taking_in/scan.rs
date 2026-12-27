//! Reading a tar as it goes by.
//!
//! Only what an engine writes when it exports an image is let through: files
//! under the names it gives them, each once. A tar that could be read in
//! another way than here, or that is something else as well, does not pass.

use std::collections::{BTreeMap, BTreeSet};

/// A tar is made of blocks of this size: a header per file, then the file's
/// bytes, filled up to a whole block.
const BLOCK: usize = 512;
/// What ends a tar.
pub(super) const END: [u8; 2 * BLOCK] = [0; 2 * BLOCK];
/// The most that is kept of an archive: what describes the image, but no
/// layers.
const MOST_KEPT: usize = 8 * 1024 * 1024;
/// The most files. An image has up to 127 layers, and a few files for each.
const MOST_FILES: usize = 2_000;
/// The longest list of more things about a file.
const LONGEST_EXTRAS: u64 = 64 * 1024;

/// The small files of an archive, by name.
#[derive(Debug, Default)]
pub(super) struct Files {
    names: BTreeSet<String>,
    /// Those that can be JSON.
    kept: BTreeMap<String, Vec<u8>>,
    size: usize,
}

impl Files {
    pub fn has(&self, name: &str) -> bool {
        self.names.contains(name)
    }

    pub fn get(&self, name: &str) -> Result<&[u8], String> {
        let kept = self.kept.get(name).map(Vec::as_slice);
        kept.ok_or_else(|| format!("it has no {name} that says what is in it"))
    }

    fn keep(&mut self, name: &str, piece: &[u8]) -> Result<(), String> {
        self.size += piece.len();
        if self.size > MOST_KEPT {
            return Err("it says more about its image than an image needs".to_owned());
        }
        let kept = self.kept.entry(name.to_owned()).or_default();
        kept.extend_from_slice(piece);
        Ok(())
    }
}

/// A tar on its way through, up to where it is now.
#[derive(Default)]
pub(super) struct Scan {
    files: Files,
    headers: usize,
    at: At,
}

enum At {
    /// In a header, of which this has come.
    Header(Vec<u8>),
    /// In the bytes of a file.
    Content {
        what: What,
        left: u64,
        /// What fills it up to a whole block.
        filling: u64,
    },
    /// Behind the last file.
    End,
}

impl Default for At {
    fn default() -> Self {
        Self::Header(Vec::with_capacity(BLOCK))
    }
}

enum What {
    /// It can be JSON as far as it has come.
    Described(String),
    /// More about the file that follows.
    Extras(Vec<u8>),
    /// A layer.
    Rest,
}

impl Scan {
    /// Takes in the next `piece` and gives what may go on, which leaves out
    /// the end of the tar.
    pub fn take(&mut self, mut piece: &[u8]) -> Result<Vec<u8>, String> {
        let mut passed = Vec::with_capacity(piece.len() + BLOCK);
        while !piece.is_empty() {
            match &mut self.at {
                At::Header(header) => {
                    let (now, later) = piece.split_at(piece.len().min(BLOCK - header.len()));
                    header.extend_from_slice(now);
                    piece = later;
                    if header.len() == BLOCK {
                        let header = std::mem::take(header);
                        self.at = self.begins(&header)?;
                        if !matches!(self.at, At::End) {
                            passed.extend_from_slice(&header);
                        }
                    }
                }
                At::Content {
                    what,
                    left,
                    filling,
                } => {
                    let of_it = usize::try_from(*left).unwrap_or(usize::MAX);
                    let (now, later) = piece.split_at(piece.len().min(of_it));
                    what.goes_on(now, &mut self.files)?;
                    *left -= now.len() as u64;
                    passed.extend_from_slice(now);
                    piece = later;
                    if *left > 0 {
                        break;
                    }
                    let fills = usize::try_from(*filling).unwrap_or(usize::MAX);
                    let (now, later) = piece.split_at(piece.len().min(fills));
                    *filling -= now.len() as u64;
                    passed.extend_from_slice(now);
                    piece = later;
                    if *filling == 0 {
                        what.ends()?;
                        self.at = At::default();
                    }
                }
                At::End => break,
            }
        }
        Ok(passed)
    }

    /// What was read, once nothing more comes.
    pub fn end(self) -> Result<Files, String> {
        match self.at {
            At::End => Ok(self.files),
            At::Header(_) | At::Content { .. } => Err("it was cut off".to_owned()),
        }
    }

    fn begins(&mut self, header: &[u8]) -> Result<At, String> {
        if header.iter().all(|byte| *byte == 0) {
            return Ok(At::End);
        }
        self.headers += 1;
        if self.headers > MOST_FILES {
            return Err("it has more files than an image needs".to_owned());
        }
        let name = name(header)?;
        let size = size(header)?;
        let what = match header[156] {
            b'0' | 0 if is_file(&name) => {
                if !self.files.names.insert(name.clone()) {
                    return Err(format!("it has {name} twice"));
                }
                What::Described(name)
            }
            b'5' if is_folder(name.trim_end_matches('/')) && size == 0 => What::Rest,
            // A layer that is in the image more than once.
            b'2' if is_layer(&name) && leads_to_a_layer(header) && size == 0 => What::Rest,
            b'x' if is_file(&name.replacen("PaxHeaders.0/", "", 1)) && size <= LONGEST_EXTRAS => {
                What::Extras(Vec::new())
            }
            _ => {
                return Err(format!(
                    "{name:?} does not belong in the archive of an image"
                ));
            }
        };
        Ok(match size {
            0 => At::default(),
            _ => At::Content {
                what,
                left: size,
                filling: size.next_multiple_of(BLOCK as u64) - size,
            },
        })
    }
}

impl What {
    fn goes_on(&mut self, piece: &[u8], files: &mut Files) -> Result<(), String> {
        match self {
            Self::Described(name) => {
                let is_new = !files.kept.contains_key(name);
                let can_be = matches!(piece.first(), Some(b'{' | b'['));
                if is_new && !can_be && !piece.is_empty() {
                    *self = Self::Rest;
                    return Ok(());
                }
                files.keep(name, piece)
            }
            Self::Extras(all) => {
                all.extend_from_slice(piece);
                Ok(())
            }
            Self::Rest => Ok(()),
        }
    }

    /// Nothing about a file may say otherwise than its header where it goes
    /// or how long it is.
    fn ends(&self) -> Result<(), String> {
        let Self::Extras(all) = self else {
            return Ok(());
        };
        let says = |what: &str| all.windows(what.len()).any(|at| at == what.as_bytes());
        if [" path=", " linkpath=", " size=", " GNU."]
            .into_iter()
            .any(says)
        {
            return Err("it has a file that is too large, or is not what it seems".to_owned());
        }
        Ok(())
    }
}

/// The text in `field`, which ends with the first empty byte.
fn field(field: &[u8]) -> Result<&str, String> {
    let end = field.iter().position(|byte| *byte == 0);
    std::str::from_utf8(&field[..end.unwrap_or(field.len())])
        .map_err(|_| "it has a file without a name".to_owned())
}

fn name(header: &[u8]) -> Result<String, String> {
    // No name in such an archive needs the field for longer ones.
    if header[345..500].iter().any(|byte| *byte != 0) {
        return Err("it has a file with a long name".to_owned());
    }
    field(&header[..100]).map(str::to_owned)
}

/// The file's size, which a header gives in octal digits.
fn size(header: &[u8]) -> Result<u64, String> {
    let digits = std::str::from_utf8(&header[124..136]).unwrap_or_default();
    let digits = digits.trim_matches(['\0', ' ']);
    let is_octal = digits.bytes().all(|byte| matches!(byte, b'0'..=b'7'));
    let size = u64::from_str_radix(digits, 8).ok().filter(|_| is_octal);
    size.ok_or_else(|| "it has a file of a size that cannot be read".to_owned())
}

fn is_digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_file(name: &str) -> bool {
    if let Some(blob) = name.strip_prefix("blobs/sha256/") {
        return is_digest(blob);
    }
    match name.split_once('/') {
        Some((layer, file)) => is_digest(layer) && matches!(file, "layer.tar" | "json" | "VERSION"),
        None => {
            matches!(
                name,
                "manifest.json" | "index.json" | "oci-layout" | "repositories"
            ) || name.strip_suffix(".json").is_some_and(is_digest)
        }
    }
}

fn is_folder(name: &str) -> bool {
    matches!(name, "blobs" | "blobs/sha256") || is_digest(name)
}

fn is_layer(name: &str) -> bool {
    name.strip_suffix("/layer.tar").is_some_and(is_digest)
}

fn leads_to_a_layer(header: &[u8]) -> bool {
    let target = field(&header[157..257]).ok();
    target
        .and_then(|target| target.strip_prefix("../"))
        .is_some_and(is_layer)
}
