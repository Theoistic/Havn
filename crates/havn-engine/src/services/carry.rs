//! Files carried between the server Havn runs on and a container on another,
//! through commands run in that container: nothing of this server is mounted
//! there. While it is there, a file takes room in the container itself.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use havn_runtime_api::{ContainerRuntime, ExecEvent, ExecInput, ExecSession};
use havn_types::{ByteSize, ContainerId};
use havn_ui_contract::data::databases::FREE_FOR_HAVN;
use havn_ui_contract::format;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{Done, Failure, NO_EXIT_CODE, begin, broke, finish, keep, run};
use crate::host;

/// How much of a file is sent in one go.
const PIECE: usize = 64 * 1024;
/// What a file ends in until it is whole.
const PART: &str = "part";

/// Reads as many bytes as the file has, since a container is not told where
/// its input ends.
const TAKE: &str = r#"mkdir -p "${1%/*}" && head -c "$2" > "$1""#;
const SIZE: &str = r#"wc -c < "$1""#;
/// What is left there of a command that was cut off goes, which can have been
/// large. Another one may be writing beside this one, so only what is older
/// than `$2` minutes does: no command takes longer.
const MAKE_FOLDER: &str =
    r#"mkdir -p "${1%/*}" && { find "${1%/*}" -type f -mmin +"$2" -delete || true; }"#;

fn shell(script: &str, arguments: &[&str]) -> Vec<String> {
    let start = ["sh", "-c", script, "sh"];
    let words = start.iter().chain(arguments);
    words.map(|&word| word.to_owned()).collect()
}

fn on_disk(path: &Path, error: &std::io::Error) -> Failure {
    Failure::Broke(format!("{}: {error}", path.display()))
}

/// What went wrong with a helper command, if anything did.
fn worked(done: &Done) -> Result<(), Failure> {
    if done.code == 0 {
        return Ok(());
    }
    let said = done.stderr.trim();
    Err(Failure::Broke(if said.is_empty() {
        format!("the backup could not be carried (exit {})", done.code)
    } else {
        format!("the backup could not be carried: {said}")
    }))
}

/// Makes the folder `there` is to be written in, by a command that is given up
/// after `limit`.
pub(super) async fn make_folder(
    runtime: &dyn ContainerRuntime,
    id: &ContainerId,
    there: &str,
    limit: Duration,
) -> Result<(), Failure> {
    let minutes = limit.as_secs().div_ceil(60).to_string();
    let command = shell(MAKE_FOLDER, &[there, &minutes]);
    worked(&run(runtime, id, command, BTreeMap::new()).await?)
}

/// Copies the file `here` into the container, as `there`.
pub(super) async fn put(
    runtime: &dyn ContainerRuntime,
    id: &ContainerId,
    here: &Path,
    there: &str,
) -> Result<(), Failure> {
    let open = async {
        let file = File::open(here).await?;
        let size = file.metadata().await?.len();
        Ok((file, size))
    };
    let (file, size) = open.await.map_err(|error| on_disk(here, &error))?;
    let command = shell(TAKE, &[there, &size.to_string()]);
    let ExecSession { output, mut input } = begin(runtime, id, command, BTreeMap::new()).await?;
    let sending = async {
        let sent = send(file, here, &mut *input).await;
        // Nothing more comes.
        drop(input);
        sent
    };
    // What the command says went wrong says more than that it took no more.
    let (sent, done) = tokio::join!(sending, finish(output));
    worked(&done?)?;
    sent
}

async fn send(mut file: File, here: &Path, input: &mut dyn ExecInput) -> Result<(), Failure> {
    let mut piece = vec![0; PIECE];
    loop {
        let read = file.read(&mut piece).await;
        match read.map_err(|error| on_disk(here, &error))? {
            0 => return Ok(()),
            read => {
                let sent = input.write(&piece[..read]).await;
                sent.map_err(|error| broke(&error))?;
            }
        }
    }
}

/// Where a file is written until it is whole.
pub(super) fn part_of(whole: &Path) -> PathBuf {
    whole.with_extension(PART)
}

/// A file that is not whole yet. It is deleted unless it is [kept](Part::keep),
/// also when nobody waits for it any more.
struct Part(PathBuf);

impl Part {
    async fn keep(self, whole: &Path) -> Result<(), Failure> {
        let placed = tokio::fs::rename(&self.0, whole).await;
        placed.map_err(|error| on_disk(whole, &error))
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        // Once it is kept, or was never made, there is none.
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Deletes what is left in `folder` of files that never became whole. Only
/// before anything is fetched.
pub(crate) fn sweep(folder: &Path) {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    for path in entries.map(|entry| entry.path()) {
        if path.is_dir() {
            sweep(&path);
        } else if path.extension().is_some_and(|extension| extension == PART) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Copies the file `there` of the container to `here`, which is there only
/// once it is whole. That server says how large it is, and no more than that
/// is taken.
pub(super) async fn fetch(
    runtime: &dyn ContainerRuntime,
    id: &ContainerId,
    there: &str,
    here: &Path,
) -> Result<(), Failure> {
    let size = size_of(runtime, id, there).await?;
    let folder = here.parent().unwrap_or(here).to_owned();
    let made = tokio::fs::create_dir_all(&folder).await;
    made.map_err(|error| on_disk(&folder, &error))?;
    let room = tokio::task::spawn_blocking(move || host::room_at(&folder)).await;
    fits(ByteSize(size), room.ok().flatten())?;
    let part = Part(part_of(here));
    receive(runtime, id, there, size, &part.0).await?;
    part.keep(here).await
}

/// The size of the file `there`, in bytes.
async fn size_of(
    runtime: &dyn ContainerRuntime,
    id: &ContainerId,
    there: &str,
) -> Result<u64, Failure> {
    let done = run(runtime, id, shell(SIZE, &[there]), BTreeMap::new()).await?;
    worked(&done)?;
    let size = done.stdout.trim().parse();
    size.map_err(|_| Failure::Broke("the server did not say how large the backup is".to_owned()))
}

/// Refuses a file of `size` that would leave less than [`FREE_FOR_HAVN`] of
/// `room`. What is not known stops nothing.
fn fits(size: ByteSize, room: Option<ByteSize>) -> Result<(), Failure> {
    let Some(room) = room else {
        return Ok(());
    };
    if size.bytes().saturating_add(FREE_FOR_HAVN.bytes()) <= room.bytes() {
        return Ok(());
    }
    Err(Failure::Broke(format!(
        "the backup is {}, and the disk of this server has {} free, of which {} stay free for Havn itself",
        format::bytes(size),
        format::bytes(room),
        format::bytes(FREE_FOR_HAVN)
    )))
}

/// Writes the file `there`, which has `size` bytes, to `part`.
async fn receive(
    runtime: &dyn ContainerRuntime,
    id: &ContainerId,
    there: &str,
    size: u64,
    part: &Path,
) -> Result<(), Failure> {
    let file = File::create(part).await;
    let mut file = file.map_err(|error| on_disk(part, &error))?;
    let command = vec!["cat".to_owned(), there.to_owned()];
    let mut session = begin(runtime, id, command, BTreeMap::new()).await?;
    let mut done = Done::default();
    let (mut stderr, mut code) = (Vec::new(), None);
    let mut left = size;
    while let Some(event) = session.output.next().await {
        match event.map_err(|error| broke(&error))? {
            ExecEvent::Stdout(bytes) => {
                let more = left.checked_sub(bytes.len() as u64);
                left = more.ok_or_else(|| {
                    Failure::Broke("the server sent more than the backup has".to_owned())
                })?;
                let written = file.write_all(&bytes).await;
                written.map_err(|error| on_disk(part, &error))?;
            }
            ExecEvent::Stderr(bytes) => keep(&mut stderr, &bytes, &mut done.truncated),
            ExecEvent::Exited { code: exit } => code = Some(exit),
        }
    }
    done.code = code.ok_or_else(|| Failure::Broke(NO_EXIT_CODE.to_owned()))?;
    done.stderr = String::from_utf8_lossy(&stderr).into_owned();
    worked(&done)?;
    if left > 0 {
        return Err(Failure::Broke("only a part of the backup came".to_owned()));
    }
    file.sync_all().await.map_err(|error| on_disk(part, &error))
}

/// Deletes the file `there`. One that stays goes with its container.
pub(super) async fn remove(runtime: &dyn ContainerRuntime, id: &ContainerId, there: &str) {
    let command = ["rm", "-f", there].map(str::to_owned).to_vec();
    let _ = run(runtime, id, command, BTreeMap::new()).await;
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use havn_runtime_api::{ContainerSpec, ImageRef};
    use havn_runtime_mock::{ExecReply, MockRuntime};

    use super::*;

    /// A container that says its file has `size` bytes and gives `content`,
    /// and an empty folder here.
    async fn with_file(
        test: &str,
        size: &str,
        content: &str,
    ) -> (MockRuntime, ContainerId, PathBuf) {
        let mock = MockRuntime::default();
        let (size, content) = (size.to_owned(), content.to_owned());
        mock.respond_to_exec(move |call| ExecReply {
            stdout: match call.spec.command[0].as_str() {
                "cat" => content.clone().into_bytes(),
                _ => format!("{size}\n").into_bytes(),
            },
            ..ExecReply::default()
        });
        let image = ImageRef::parse("postgres:17.2").unwrap();
        mock.pull(&image, None).await.unwrap();
        let id = mock.create(&ContainerSpec::new("pg", image)).await.unwrap();
        mock.start(&id).await.unwrap();
        let folder = std::env::temp_dir().join(format!("havn-carry-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        (mock, id, folder)
    }

    fn files(folder: &Path) -> usize {
        std::fs::read_dir(folder).map_or(0, Iterator::count)
    }

    #[tokio::test]
    async fn a_file_is_taken_when_it_is_as_large_as_was_said() {
        let (mock, id, folder) = with_file("whole", "9", "PGDMP row").await;
        let here = folder.join("1.dump");
        fetch(&mock, &id, "/b/1.dump", &here).await.unwrap();
        assert_eq!(std::fs::read(&here).unwrap(), b"PGDMP row");
        assert_eq!(files(&folder), 1);
    }

    #[tokio::test]
    async fn nothing_is_left_of_a_file_that_is_not_what_was_said() {
        for (size, says) in [
            ("8", "more than the backup has"),
            ("10", "only a part"),
            ("", "did not say how large"),
            ("9000000000000000000", "has"),
        ] {
            let (mock, id, folder) = with_file("wrong", size, "PGDMP row").await;
            let fetched = fetch(&mock, &id, "/b/1.dump", &folder.join("1.dump")).await;
            let why = fetched.unwrap_err().words();
            assert!(why.contains(says), "{size}: {why}");
            assert_eq!(files(&folder), 0, "{size}");
        }
    }

    #[tokio::test]
    async fn nothing_is_left_of_a_file_nobody_waits_for_any_more() {
        let (mock, id, folder) = with_file("dropped", "9", "PGDMP row").await;
        mock.hang_exec("cat");
        let here = folder.join("1.dump");
        let fetched = fetch(&mock, &id, "/b/1.dump", &here);
        let fetched = tokio::time::timeout(Duration::from_millis(300), fetched).await;
        assert!(fetched.is_err(), "it hangs");
        assert_eq!(files(&folder), 0);
    }

    #[test]
    fn room_is_left_for_havn_itself() {
        let gib = ByteSize::gib;
        assert_eq!(fits(gib(3), Some(gib(4))), Ok(()));
        assert_eq!(fits(gib(3), None), Ok(()));
        let why = fits(gib(3), Some(gib(3))).unwrap_err().words();
        assert!(why.starts_with("the backup is 3"), "{why}");
        assert!(fits(ByteSize(u64::MAX), Some(gib(4))).is_err());
    }

    #[test]
    fn what_a_stop_of_havn_left_half_fetched_goes() {
        let folder = std::env::temp_dir().join(format!("havn-sweep-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("pg-shop")).unwrap();
        for file in ["1.dump", "2.part"] {
            std::fs::write(folder.join("pg-shop").join(file), b"x").unwrap();
        }
        sweep(&folder);
        assert!(folder.join("pg-shop/1.dump").exists());
        assert_eq!(files(&folder.join("pg-shop")), 1);
        sweep(Path::new("/there/is/no/such/folder"));
    }
}
