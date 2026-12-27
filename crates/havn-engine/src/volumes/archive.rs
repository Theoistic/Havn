//! A backup of a volume as a file: a gzipped tar, written and read a piece at
//! a time.
//!
//! An engine that finds a file shorter than it was when it began to send it
//! ends the tar there and says nothing. So a tar is believed only when it has
//! the end that a whole one has, and when it is read as a backup is taken.
//!
//! An engine that hangs says nothing either: when nothing comes for a while
//! the copy is given up, for the app may stand still meanwhile.
//!
//! The work is done on threads of its own. Each ends when the task that asked
//! for it does, so that nothing holds up the end of Havn.

use std::cell::Cell;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use futures_util::{StreamExt, stream};
use havn_runtime_api::ArchiveStream;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::timeout;

const PIECE: usize = 256 * 1_024;
/// How long an engine may take to send the next piece.
const QUIET: Duration = Duration::from_secs(300);
const CUT_OFF: &str = "the files changed while they were read, and the copy ended early. Try again, or have the app stopped while it is copied";

type Sender = mpsc::Sender<io::Result<Vec<u8>>>;

/// Writes `tar` into the file `to`. Returns its size once it is whole and on
/// the disk.
pub(super) async fn write(mut tar: ArchiveStream, to: PathBuf) -> Result<u64, String> {
    let (pieces, from) = pipe();
    let written = spawn_blocking(move || {
        let file = BufWriter::new(File::create(to)?);
        let mut copied = Copied {
            from,
            to: GzEncoder::new(file, Compression::default()),
        };
        if !read_through(&mut copied)? {
            return Err(io::Error::other(CUT_OFF));
        }
        let file = copied.to.finish()?.into_inner()?;
        file.sync_all()?;
        Ok(file.metadata()?.len())
    });
    let mut next = timeout(QUIET, tar.next()).await;
    while let Ok(Some(piece)) = next {
        if pieces.send(piece).await.is_err() {
            return ended(written).await;
        }
        next = timeout(QUIET, tar.next()).await;
    }
    drop(pieces);
    let written = ended(written).await;
    match next {
        Ok(_) => written,
        Err(_) => Err(format!(
            "the container engine sent nothing more of the files for {} minutes",
            QUIET.as_secs() / 60
        )),
    }
}

/// Reads the backup in `file` through to its end.
pub(super) async fn check(file: &Path) -> Result<(), String> {
    let cannot = |error: io::Error| format!("{} cannot be read: {error}", file.display());
    let mut opened = tokio::fs::File::open(file).await.map_err(cannot)?;
    let (pieces, from) = pipe();
    let read = spawn_blocking(move || {
        if read_through(GzDecoder::new(from))? {
            Ok(())
        } else {
            Err(io::Error::other("it has no end"))
        }
    });
    loop {
        let mut piece = vec![0; PIECE];
        let read = tokio::io::AsyncReadExt::read(&mut opened, &mut piece).await;
        let piece = read.map(|length| {
            piece.truncate(length);
            piece
        });
        let last = !matches!(&piece, Ok(piece) if !piece.is_empty());
        if pieces.send(piece).await.is_err() || last {
            break;
        }
    }
    drop(pieces);
    let read = ended(read).await;
    read.map_err(|why| format!("the backup is damaged: {why}"))
}

/// The tar in the backup `file`, and how reading it ended.
pub(super) fn unpacked(file: PathBuf) -> (ArchiveStream, Reading) {
    let (pieces, mut from) = mpsc::channel(4);
    let reading = spawn_blocking(move || {
        let sent = send_all(&file, &pieces);
        if let Err(error) = &sent {
            // The engine must not take what it got for all of it.
            let _ = pieces.blocking_send(Err(io::Error::other(error.to_string())));
        }
        sent
    });
    let tar = stream::poll_fn(move |context| from.poll_recv(context));
    (tar.boxed(), Reading(reading))
}

/// How reading a backup goes.
pub(super) struct Reading(JoinHandle<io::Result<()>>);

impl Reading {
    /// Why the backup could not be read, if it could not. Call it when
    /// nobody takes any more of it.
    pub(super) async fn failure(self) -> Option<String> {
        let ended = ended(self.0).await;
        ended
            .err()
            .map(|why| format!("the backup cannot be read: {why}"))
    }
}

fn send_all(file: &Path, pieces: &Sender) -> io::Result<()> {
    let mut tar = GzDecoder::new(BufReader::new(File::open(file)?));
    loop {
        let mut piece = Vec::with_capacity(PIECE);
        (&mut tar).take(PIECE as u64).read_to_end(&mut piece)?;
        if piece.is_empty() || pieces.blocking_send(Ok(piece)).is_err() {
            return Ok(());
        }
    }
}

async fn ended<T>(work: JoinHandle<io::Result<T>>) -> Result<T, String> {
    match work.await {
        Ok(done) => done.map_err(|error| error.to_string()),
        Err(error) => Err(format!("the work stopped unexpectedly: {error}")),
    }
}

/// Reads a tar to the end of `from`. Whether it was whole: a tar says itself
/// where it ends.
fn read_through(from: impl Read) -> io::Result<bool> {
    let ran_out = Cell::new(false);
    let mut tar = tar::Archive::new(Watched {
        from,
        ran_out: &ran_out,
    });
    let read = tar
        .entries()
        .and_then(|mut entries| entries.try_for_each(|entry| entry.map(drop)));
    if ran_out.get() {
        return Ok(false);
    }
    read?;
    io::copy(&mut tar.into_inner(), &mut io::sink())?;
    Ok(true)
}

/// Notes when there is nothing more to read.
struct Watched<'a, R> {
    from: R,
    ran_out: &'a Cell<bool>,
}

impl<R: Read> Read for Watched<'_, R> {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        let read = self.from.read(into)?;
        if read == 0 && !into.is_empty() {
            self.ran_out.set(true);
        }
        Ok(read)
    }
}

/// Writes down all that is read.
struct Copied<R, W> {
    from: R,
    to: W,
}

impl<R: Read, W: Write> Read for Copied<R, W> {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        let read = self.from.read(into)?;
        self.to.write_all(&into[..read])?;
        Ok(read)
    }
}

/// What a task sends, for a thread to read.
struct Pieces {
    from: mpsc::Receiver<io::Result<Vec<u8>>>,
    held: io::Cursor<Vec<u8>>,
}

fn pipe() -> (Sender, Pieces) {
    let (pieces, from) = mpsc::channel(4);
    let held = io::Cursor::default();
    (pieces, Pieces { from, held })
}

impl Read for Pieces {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        loop {
            let read = self.held.read(into)?;
            if read > 0 || into.is_empty() {
                return Ok(read);
            }
            match self.from.blocking_recv() {
                Some(piece) => self.held = io::Cursor::new(piece?),
                None => return Ok(0),
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A tar with a file that ends in zeros, as its end does, and an empty
    /// one after it.
    fn tar() -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        for (name, contents) in [("data/zeros", vec![0; 1_500]), ("data/none", Vec::new())] {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            tar.append_data(&mut header, name, &contents[..]).unwrap();
        }
        tar.into_inner().unwrap()
    }

    #[test]
    fn a_tar_is_whole_only_with_its_own_end() {
        let tar = tar();
        assert!(read_through(&tar[..]).unwrap());
        // Wherever it ends early: in a header, in a file, or right after one.
        for cut in (0..tar.len() - 1_024).step_by(256) {
            assert!(!read_through(&tar[..cut]).unwrap(), "cut at {cut}");
        }
    }

    #[test]
    fn what_is_no_tar_is_an_error() {
        assert!(read_through(&[7; 4_096][..]).is_err());
    }

    #[tokio::test]
    async fn what_is_written_is_checked_and_read_back() {
        let folder = std::env::temp_dir().join(format!("havn-archive-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("1.tar.gz");
        let pieces = |tar: &[u8]| {
            let pieces: Vec<_> = tar.chunks(700).map(|piece| Ok(piece.to_vec())).collect();
            stream::iter(pieces).boxed()
        };
        let tar = tar();

        let size = write(pieces(&tar), file.clone()).await.unwrap();
        assert_eq!(size, std::fs::metadata(&file).unwrap().len());
        check(&file).await.unwrap();
        let (back, reading) = unpacked(file.clone());
        let back: Vec<Vec<u8>> = back.map(Result::unwrap).collect().await;
        assert_eq!(back.concat(), tar);
        assert_eq!(reading.failure().await, None);

        let whole = std::fs::read(&file).unwrap();
        std::fs::write(&file, &whole[..whole.len() - 20]).unwrap();
        let why = check(&file).await.unwrap_err();
        assert!(why.starts_with("the backup is damaged"), "{why}");
        let (back, reading) = unpacked(file.clone());
        let back: Vec<io::Result<Vec<u8>>> = back.collect().await;
        assert!(
            back.last().unwrap().is_err(),
            "whoever takes it hears of it"
        );
        assert!(reading.failure().await.is_some());

        let why = write(pieces(&tar[..1_000]), file).await.unwrap_err();
        assert_eq!(why, CUT_OFF);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
