//! Reads releases of Havn from the folder on a web server where the owner
//! published them, and downloads the program for this system.
//!
//! What comes from there is not trusted: the list counts once its signature
//! was checked, and a program once it is the one that the list names.

use std::io;
use std::path::Path;
use std::time::Duration;

use havn_release::{LIST, Program, Release, SIGNATURE, Scale, Source, system};
use reqwest::Response;
use tokio::fs::File;
use tokio::io::{AsyncWrite, AsyncWriteExt as _};

/// Far more than a list or a signature is long.
const MOST_TEXT: u64 = 64 * 1024;
/// How long a server may say nothing.
const SILENCE: Duration = Duration::from_secs(30);
/// How long the list may take, and a program.
const LIST_WITHIN: Duration = Duration::from_secs(60);
const PROGRAM_WITHIN: Duration = Duration::from_secs(60 * 60);

#[derive(Debug)]
pub struct Feed {
    client: reqwest::Client,
    source: Source,
}

impl Feed {
    pub fn new(source: Source) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(SILENCE)
            .read_timeout(SILENCE)
            .user_agent(concat!("havn/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self { client, source })
    }

    /// The newest release, signed with Havn's key.
    pub async fn newest(&self) -> Result<Release, String> {
        let list = self.text(LIST).await?;
        let signature = self.text(SIGNATURE).await?;
        let signature = String::from_utf8_lossy(&signature);
        Release::open(&list, &signature, &self.source.key)
            .map_err(|error| format!("{} cannot be used: {error}.", self.address(LIST)))
    }

    /// Downloads the program of `version` for this system to the new file
    /// `to`, whole and as it was signed.
    pub async fn download(&self, version: &str, to: &Path) -> Result<(), String> {
        let release = self.newest().await?;
        if release.version != version {
            return Err(format!(
                "The newest version is {} now, not {version}.",
                release.version
            ));
        }
        let program = release
            .programs
            .get(&system())
            .ok_or_else(|| format!("There is no program of {version} for {}.", system()))?;
        let address = self.address(&program.file);
        let response = self.ask(&address, PROGRAM_WITHIN).await?;
        let cannot = |error: io::Error| {
            let to = to.display();
            format!("The new version cannot be written to {to}: {error}.")
        };
        let mut file = File::create(to).await.map_err(cannot)?;
        take_in(response, &address, program, &mut file, cannot).await?;
        file.sync_all().await.map_err(cannot)?;
        // Closed before anything runs it: the system runs no file that is
        // being written.
        drop(file.into_std().await);
        Ok(())
    }

    fn address(&self, file: &str) -> String {
        format!("{}/{file}", self.source.feed)
    }

    async fn ask(&self, address: &str, within: Duration) -> Result<Response, String> {
        let response = (self.client.get(address).timeout(within).send().await)
            .map_err(|error| lost(address, &error))?;
        if response.status().is_success() {
            Ok(response)
        } else {
            Err(format!("{address} answered with {}.", response.status()))
        }
    }

    async fn text(&self, file: &str) -> Result<Vec<u8>, String> {
        let address = self.address(file);
        let mut response = self.ask(&address, LIST_WITHIN).await?;
        let mut text = Vec::new();
        let broken = |error| lost(&address, &error);
        while let Some(piece) = response.chunk().await.map_err(broken)? {
            text.extend_from_slice(&piece);
            if text.len() as u64 > MOST_TEXT {
                return Err(format!("{address} is too long to be Havn's."));
            }
        }
        Ok(text)
    }
}

/// What went wrong on the way to `address`.
fn lost(address: &str, error: &reqwest::Error) -> String {
    let what = if error.is_timeout() {
        "took too long to answer"
    } else if error.is_connect() {
        "could not be connected to"
    } else {
        "broke off its answer"
    };
    format!("{address} {what}.")
}

/// Writes what is answered to `file`, never more than `program` is long, and
/// checks that it is `program`. `cannot` says that the file refused it.
async fn take_in(
    mut response: Response,
    address: &str,
    program: &Program,
    file: &mut (impl AsyncWrite + Unpin),
    cannot: impl Fn(io::Error) -> String,
) -> Result<(), String> {
    let mut scale = Scale::default();
    let broken = |error| lost(address, &error);
    while let Some(piece) = response.chunk().await.map_err(broken)? {
        scale.add(&piece);
        if scale.size() > program.size {
            return Err(format!("{address} is not the program that was signed."));
        }
        file.write_all(&piece).await.map_err(&cannot)?;
    }
    // Tokio writes a piece after it has said yes to it, and only says here
    // that the last one did not fit on the disk.
    file.flush().await.map_err(&cannot)?;
    if scale.program(program.file.clone()) == *program {
        Ok(())
    } else {
        Err(format!("{address} is not the program that was signed."))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::path::PathBuf;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use havn_release::ReleaseKey;
    use tokio::net::TcpListener;

    use super::*;
    use crate::update::published::{self, Files, PROGRAM, VERSION, release, serve};

    async fn feed(key: &ReleaseKey, files: Files) -> Feed {
        Feed::new(serve(key.public(), files).await).unwrap()
    }

    fn target(test: &str) -> PathBuf {
        std::env::temp_dir().join(format!("havn-feed-{test}-{}", std::process::id()))
    }

    #[tokio::test]
    async fn a_signed_release_is_read_and_its_program_downloaded() {
        let key = ReleaseKey::generate();
        let feed = feed(&key, release(&key, |_| {})).await;
        let newest = feed.newest().await.unwrap();
        assert_eq!(
            (newest.version.as_str(), newest.note.as_str()),
            (VERSION, "Faster deploys")
        );
        let to = target("whole");
        feed.download(VERSION, &to).await.unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), PROGRAM);
        std::fs::remove_file(to).unwrap();
        let error = feed.download("98.0.0", &target("other")).await.unwrap_err();
        assert_eq!(error, "The newest version is 99.0.0 now, not 98.0.0.");
    }

    #[tokio::test]
    async fn a_release_on_github_is_found_where_the_newest_one_leads() {
        let key = ReleaseKey::generate();
        let mut source = serve(key.public(), release(&key, |_| {})).await;
        source.feed = source.feed.replace("/havn", "/latest");
        let feed = Feed::new(source).unwrap();
        assert_eq!(feed.newest().await.unwrap().version, VERSION);
        let to = target("latest");
        feed.download(VERSION, &to).await.unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), PROGRAM);
        std::fs::remove_file(to).unwrap();
    }

    #[tokio::test]
    async fn a_list_that_is_not_signed_with_the_key_is_not_used() {
        let key = ReleaseKey::generate();
        let foreign = release(&ReleaseKey::generate(), |_| {});
        let error = feed(&key, foreign).await.newest().await.unwrap_err();
        assert!(
            error.contains("not signed with Havn's release key"),
            "{error}"
        );

        let mut unsigned = release(&key, |_| {});
        unsigned.remove(&format!("havn/{SIGNATURE}"));
        let error = feed(&key, unsigned).await.newest().await.unwrap_err();
        assert!(
            error.contains("releases.json.sig answered with 404"),
            "{error}"
        );

        let mut long = release(&key, |_| {});
        long.insert(format!("havn/{LIST}"), vec![b' '; 100_000]);
        let error = feed(&key, long).await.newest().await.unwrap_err();
        assert!(error.contains("too long"), "{error}");
    }

    #[tokio::test]
    async fn a_program_that_is_not_the_signed_one_is_refused() {
        let key = ReleaseKey::generate();
        for (test, program) in [
            ("longer", [PROGRAM, b" and more"].concat()),
            ("shorter", PROGRAM[1..].to_vec()),
            ("another", PROGRAM.to_ascii_uppercase()),
        ] {
            let mut files = release(&key, |_| {});
            files.insert(published::program(), program);
            let feed = feed(&key, files).await;
            let to = target(test);
            let error = feed.download(VERSION, &to).await.unwrap_err();
            assert!(
                error.contains("not the program that was signed"),
                "{test}: {error}"
            );
            let _ = std::fs::remove_file(to);
        }
    }

    #[tokio::test]
    async fn a_download_that_breaks_off_or_was_never_there_says_so() {
        let key = ReleaseKey::generate();
        let mut files = release(&key, |release| {
            release.programs.get_mut(&system()).unwrap().file = "cut".to_owned();
        });
        files.insert("havn/cut".to_owned(), PROGRAM.to_vec());
        let to = target("cut");
        let error = feed(&key, files)
            .await
            .download(VERSION, &to)
            .await
            .unwrap_err();
        assert!(error.contains("broke off its answer"), "{error}");
        let _ = std::fs::remove_file(to);

        let elsewhere = release(&key, |release| release.programs.clear());
        let feed = feed(&key, elsewhere).await;
        let error = feed.download(VERSION, &target("none")).await.unwrap_err();
        assert_eq!(
            error,
            format!("There is no program of {VERSION} for {}.", system())
        );
    }

    /// A disk that is full, told as Tokio's files tell it: every piece is
    /// taken, and what became of it is only said when it is asked for.
    struct Full;

    impl AsyncWrite for Full {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            piece: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Ok(piece.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Err(io::Error::other("no space is left")))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn a_last_piece_that_does_not_fit_on_the_disk_is_noticed() {
        let key = ReleaseKey::generate();
        let feed = feed(&key, release(&key, |_| {})).await;
        let release = feed.newest().await.unwrap();
        let program = &release.programs[&system()];
        let address = feed.address(&program.file);
        let response = feed.ask(&address, PROGRAM_WITHIN).await.unwrap();
        let cannot = |error| format!("it cannot be written: {error}");
        let taken = take_in(response, &address, program, &mut Full, cannot).await;
        assert_eq!(taken.unwrap_err(), "it cannot be written: no space is left");
    }

    /// The same with a real file that has no room.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_program_that_does_not_fit_on_the_disk_is_noticed() {
        let key = ReleaseKey::generate();
        let feed = feed(&key, release(&key, |_| {})).await;
        let error = feed
            .download(VERSION, Path::new("/dev/full"))
            .await
            .unwrap_err();
        assert!(error.contains("cannot be written to /dev/full"), "{error}");
    }

    #[tokio::test]
    async fn a_feed_that_cannot_be_reached_is_named() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let source = Source {
            key: ReleaseKey::generate().public(),
            feed: address.clone(),
        };
        let error = Feed::new(source).unwrap().newest().await.unwrap_err();
        assert_eq!(
            error,
            format!("{address}/releases.json could not be connected to.")
        );
    }
}
