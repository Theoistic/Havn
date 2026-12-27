//! What an archive holds, locked a piece at a time: writing one and reading
//! one take the memory of a piece or two, whatever its size.
//!
//! What is written to [`Locking`] is cut into pieces of 1 MiB, the last one
//! as long as what is left. Each is locked on its own with
//! ChaCha20-Poly1305, which makes it 16 bytes longer. In front of them is
//! the archive's own key, locked with the installation's:
//!
//! ```text
//! <the archive's own key: 60 bytes> <piece> <piece> .. <last piece>
//! ```
//!
//! # Why this is sound
//!
//! The cipher is safe as long as no nonce is used twice with one key. So
//! every archive has a key of its own: 32 random bytes, made for it and
//! used for nothing else. What locks a piece never meets what locked a
//! piece of another archive or a stored secret, and within the archive the
//! nonce is the piece's number and whether it is the last one, which no two
//! pieces share. Only the archive's own key is locked with the
//! installation's key, with a random nonce, exactly as a secret is
//! ([`Key::seal`]).
//!
//! The pieces are the STREAM construction (Hoang, Reyhanitabar, Rogaway and
//! Vizar, 2015), as [`chacha20poly1305::aead::stream`] has it. A piece opens
//! only in its own place in its own archive, and the last one only as the
//! last. One that is changed, missing, repeated or moved does not open, and
//! neither does the end of an archive that was cut off, wherever that was,
//! or that something was added to. Nothing of a piece is handed on before it
//! has opened.

use std::io::{self, BufRead, Read, Write};

use chacha20poly1305::ChaCha20Poly1305;
use chacha20poly1305::aead::stream::{DecryptorBE32, EncryptorBE32};
use chacha20poly1305::aead::{KeyInit, OsRng};

use crate::secrets::Key;

/// How much is locked at a time, and how much longer that makes it.
const PIECE: usize = 1024 * 1024;
const TAG: usize = 16;
/// The archive's own key as it is written: a nonce, the key and a tag.
const OWN_KEY: usize = 12 + 32 + TAG;

/// Locks what is written to it, and writes that to `to`.
pub struct Locking<W> {
    to: W,
    stream: EncryptorBE32<ChaCha20Poly1305>,
    /// What came since the last piece.
    piece: Vec<u8>,
}

impl<W: Write> Locking<W> {
    /// Begins an archive that opens with `key` and the same `head`.
    pub fn start(mut to: W, key: &Key, head: &[u8]) -> io::Result<Self> {
        let own = ChaCha20Poly1305::generate_key(&mut OsRng);
        to.write_all(&key.seal(&own, head))?;
        Ok(Self {
            to,
            stream: EncryptorBE32::new(&own, &Default::default()),
            piece: Vec::with_capacity(PIECE + TAG),
        })
    }

    /// Writes the last piece. An archive without it does not open.
    pub fn finish(mut self) -> io::Result<()> {
        self.stream
            .encrypt_last_in_place(b"", &mut self.piece)
            .map_err(too_large)?;
        self.to.write_all(&self.piece)
    }
}

impl<W: Write> Write for Locking<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // A full piece waits until more comes: it may be the last one.
        if self.piece.len() == PIECE && !bytes.is_empty() {
            self.stream
                .encrypt_next_in_place(b"", &mut self.piece)
                .map_err(too_large)?;
            let written = self.to.write_all(&self.piece);
            self.piece.clear();
            written?;
        }
        let taken = bytes.len().min(PIECE - self.piece.len());
        self.piece.extend_from_slice(&bytes[..taken]);
        Ok(taken)
    }

    /// Pieces are written when they are full, not before.
    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

/// Reads back what [`Locking`] wrote.
pub struct Unlocking<R> {
    from: R,
    /// `None` once the last piece was read, or one did not open.
    stream: Option<DecryptorBE32<ChaCha20Poly1305>>,
    piece: io::Cursor<Vec<u8>>,
}

impl<R: BufRead> Unlocking<R> {
    pub fn start(mut from: R, key: &Key, head: &[u8]) -> io::Result<Self> {
        let sealed = up_to(&mut from, OWN_KEY)?;
        let own = key.open(&sealed, head).ok_or_else(damaged)?;
        let cipher = ChaCha20Poly1305::new_from_slice(&own).map_err(|_| damaged())?;
        Ok(Self {
            from,
            stream: Some(DecryptorBE32::from_aead(cipher, &Default::default())),
            piece: io::Cursor::default(),
        })
    }
}

impl<R: BufRead> Read for Unlocking<R> {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        if self.piece.position() == self.piece.get_ref().len() as u64
            && let Some(mut stream) = self.stream.take()
        {
            let mut piece = up_to(&mut self.from, PIECE + TAG)?;
            if self.from.fill_buf()?.is_empty() {
                stream.decrypt_last_in_place(b"", &mut piece)
            } else {
                let opened = stream.decrypt_next_in_place(b"", &mut piece);
                self.stream = opened.is_ok().then_some(stream);
                opened
            }
            .map_err(|_| damaged())?;
            self.piece = io::Cursor::new(piece);
        }
        self.piece.read(to)
    }
}

/// The next `most` bytes of `from`, or as many as are left.
fn up_to(from: &mut impl Read, most: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(most);
    from.take(most as u64).read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub fn damaged() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "the archive is damaged: a part of it is missing, moved or changed.",
    )
}

/// Only at 4 PiB, where the numbers of the pieces run out.
fn too_large(_: chacha20poly1305::Error) -> io::Error {
    io::Error::other("there is too much to back up.")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const LOCKED: usize = PIECE + TAG;

    fn bytes(length: usize) -> Vec<u8> {
        (0..length).map(|at| (at / 7) as u8).collect()
    }

    fn lock(key: &Key, plain: &[u8]) -> Vec<u8> {
        let mut locked = Vec::new();
        let mut locking = Locking::start(&mut locked, key, b"head").unwrap();
        locking.write_all(plain).unwrap();
        locking.finish().unwrap();
        locked
    }

    fn unlock(key: &Key, locked: &[u8]) -> io::Result<Vec<u8>> {
        let mut plain = Vec::new();
        Unlocking::start(locked, key, b"head")?.read_to_end(&mut plain)?;
        Ok(plain)
    }

    #[test]
    fn what_is_locked_comes_back_whatever_its_length() {
        let key = Key::generate();
        for (length, pieces) in [(0, 1), (1, 1), (PIECE, 1), (PIECE + 1, 2), (2 * PIECE, 2)] {
            let locked = lock(&key, &bytes(length));
            assert_eq!(locked.len(), OWN_KEY + length + pieces * TAG);
            assert!(unlock(&key, &locked).unwrap() == bytes(length), "{length}");
        }
    }

    #[test]
    fn no_more_than_a_piece_is_held_on_to() {
        let key = Key::generate();
        let mut locked = Vec::new();
        let mut locking = Locking::start(&mut locked, &key, b"head").unwrap();
        locking.write_all(&bytes(2 * PIECE + 1)).unwrap();
        assert_eq!(locking.to.len(), OWN_KEY + 2 * LOCKED);
        locking.finish().unwrap();

        let mut unlocking = Unlocking::start(&locked[..], &key, b"head").unwrap();
        unlocking.read_exact(&mut [0]).unwrap();
        assert_eq!(unlocking.from.len(), LOCKED + 1 + TAG);
    }

    #[test]
    fn an_archive_that_is_not_as_it_was_written_does_not_open() {
        let key = Key::generate();
        let whole = lock(&key, &bytes(2 * PIECE + 9));
        let other = lock(&key, &bytes(2 * PIECE + 9));
        let (own, pieces) = whole.split_at(OWN_KEY);
        let (first, second, last) = (
            &pieces[..LOCKED],
            &pieces[LOCKED..2 * LOCKED],
            &pieces[2 * LOCKED..],
        );
        assert!(unlock(&key, &[own, first, second, last].concat()).is_ok());

        let mut changed = second.to_vec();
        changed[PIECE / 2] ^= 1;
        for (how, parts) in [
            ("a byte changed", [own, first, &changed, last].concat()),
            ("two swapped", [own, second, first, last].concat()),
            ("one repeated", [own, first, first, last].concat()),
            ("one missing", [own, first, last].concat()),
            ("the last missing", [own, first, second].concat()),
            ("cut in a piece", whole[..whole.len() - 1].to_vec()),
            ("only its key", own.to_vec()),
            ("cut in its key", own[..9].to_vec()),
            ("something added", [&whole[..], b"more"].concat()),
            ("the last twice", [&whole[..], last].concat()),
            (
                "one of another archive",
                [own, first, &other[OWN_KEY + LOCKED..][..LOCKED], last].concat(),
            ),
            ("another's key", [&other[..OWN_KEY], pieces].concat()),
        ] {
            let error = unlock(&key, &parts).expect_err(how);
            assert!(error.to_string().contains("is damaged"), "{how}: {error}");
        }
        assert!(unlock(&Key::generate(), &whole).is_err(), "another key");
        assert!(
            Unlocking::start(&whole[..], &key, b"HEAD").is_err(),
            "another head"
        );
    }

    #[test]
    fn no_two_archives_have_the_same_key() {
        let key = Key::generate();
        let (one, two) = (lock(&key, b"the same"), lock(&key, b"the same"));
        assert_ne!(
            key.open(&one[..OWN_KEY], b"head").unwrap(),
            key.open(&two[..OWN_KEY], b"head").unwrap()
        );
        assert_ne!(one[OWN_KEY..], two[OWN_KEY..]);
    }
}
