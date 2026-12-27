//! Reading the tar of a build as far as the mock cares: the names of its
//! files, what tells it from another, and that it is all there.

use std::io::{Error, ErrorKind, Result};

use futures_util::TryStreamExt;
use havn_runtime_api::ArchiveStream;

use crate::synthetic::fnv;

/// A tar is made of blocks of this size: a header per file, then the
/// file's bytes, filled up to a whole block.
const BLOCK: usize = 512;

/// The files a build was given.
pub(crate) struct Taken {
    pub names: Vec<String>,
    /// The same for the same files.
    pub hash: u64,
}

/// What is in `tar`, which is read to its end.
pub(crate) async fn read(mut tar: ArchiveStream) -> Result<Taken> {
    let mut names = Vec::new();
    let mut hash = 0;
    let mut held = Vec::new();
    // What is left of the file being passed over.
    let mut content = 0;
    let mut ended = false;
    while let Some(piece) = tar.try_next().await? {
        hash = fnv(hash, &piece);
        held.extend_from_slice(&piece);
        let mut at = 0;
        while !ended {
            let skipped = content.min(held.len() - at);
            at += skipped;
            content -= skipped;
            let Some(header) = held.get(at..at + BLOCK).filter(|_| content == 0) else {
                break;
            };
            at += BLOCK;
            // The archive ends with empty blocks.
            if header.iter().all(|byte| *byte == 0) {
                ended = true;
                break;
            }
            content = size(header)?.next_multiple_of(BLOCK);
            if matches!(header[156], b'0' | 0) {
                names.push(name(header));
            }
        }
        held.drain(..if ended { held.len() } else { at });
    }
    if ended {
        Ok(Taken { names, hash })
    } else {
        Err(Error::new(
            ErrorKind::UnexpectedEof,
            "the archive was cut off",
        ))
    }
}

fn name(header: &[u8]) -> String {
    let field = |field: &[u8]| {
        let end = field.iter().position(|byte| *byte == 0);
        String::from_utf8_lossy(&field[..end.unwrap_or(field.len())]).into_owned()
    };
    match field(&header[345..500]) {
        folder if folder.is_empty() => field(&header[..100]),
        folder => format!("{folder}/{}", field(&header[..100])),
    }
}

/// The file's size, which a header gives in octal digits.
fn size(header: &[u8]) -> Result<usize> {
    std::str::from_utf8(&header[124..136])
        .ok()
        .map(|text| text.trim_matches(['\0', ' ']))
        .and_then(|digits| usize::from_str_radix(digits, 8).ok())
        .ok_or_else(|| Error::new(ErrorKind::InvalidData, "the archive is not a tar"))
}
