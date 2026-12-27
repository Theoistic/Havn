//! The code in repositories elsewhere, over HTTPS: which commit a branch
//! points at, asked the way `git ls-remote` does, and the files of a commit.
//! They are fetched here and not by the container engine that builds them:
//! one keeps the address it fetches from on its disk, and the token of a
//! private repository would be in that.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream::{self, StreamExt as _};
use havn_engine::GitRemote;
use havn_engine::builds::{Pieces, REPOSITORIES_DIR, advertised_head, credentials, refs_url};
use reqwest::StatusCode;

use super::{archive, delete, git, half, init, piped, printed};

/// Tells Git the token when a repository asks for one. It is in no address:
/// Git gives that to the programs it starts, and everybody on this server
/// can list what runs, with its arguments.
const HELPER: &str = r#"!f() { test "$1" = get && printf 'username=%s\npassword=%s\n' "$HAVN_GIT_USER" "$HAVN_GIT_SECRET"; }; f"#;

#[derive(Debug)]
pub struct GitRemotes {
    client: reqwest::Client,
    /// Where a commit is until it is built.
    root: PathBuf,
    /// How a repository may be reached, also one it sends Git on to.
    protocol: &'static str,
}

impl GitRemotes {
    pub fn new(data_dir: &Path) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent(concat!("git/havn-", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            client,
            root: data_dir.join(REPOSITORIES_DIR),
            protocol: "https",
        })
    }

    /// Fetches `commit` alone into the new repository `copy`.
    async fn fetch(
        protocol: &str,
        copy: &Path,
        repository: &str,
        commit: &str,
        token: Option<&str>,
    ) -> Result<(), String> {
        init(copy).await?;
        let mut fetch = git();
        if let Some(token) = token.filter(|token| !token.is_empty()) {
            let (user, secret) = credentials(token);
            fetch.env("HAVN_GIT_USER", user);
            fetch.env("HAVN_GIT_SECRET", secret);
            // For this server alone, wherever it sends Git on to.
            let helper = format!("credential.{}.helper={HELPER}", server(repository));
            fetch.args(["-c", &helper]);
        }
        for setting in [
            "protocol.allow=never",
            &format!("protocol.{protocol}.allow=always"),
            // One that is silent for ten minutes is given up on. Some take
            // long to put a large commit together, and say little meanwhile.
            "http.lowSpeedLimit=1",
            "http.lowSpeedTime=600",
        ] {
            fetch.args(["-c", setting]);
        }
        fetch.arg("--git-dir").arg(copy);
        fetch.args(["fetch", "--quiet", "--depth=1", "--no-tags", "--"]);
        fetch.args([repository, commit]);
        printed(fetch).await.map(drop)
    }
}

/// The start of the address `repository`: how it is reached, and where.
fn server(repository: &str) -> &str {
    let host = repository.find("://").map_or(0, |scheme| scheme + 3);
    let end = repository[host..].find('/').map(|end| host + end);
    &repository[..end.unwrap_or(repository.len())]
}

/// A repository that is deleted once nobody needs it.
struct Copy(PathBuf);

impl Drop for Copy {
    fn drop(&mut self) {
        delete(std::mem::take(&mut self.0));
    }
}

#[async_trait]
impl GitRemote for GitRemotes {
    async fn head(
        &self,
        repository: &str,
        reference: &str,
        token: Option<&str>,
    ) -> Result<String, String> {
        let mut request = self.client.get(refs_url(repository));
        if let Some(token) = token.filter(|token| !token.is_empty()) {
            let (user, secret) = credentials(token);
            request = request.basic_auth(user, Some(secret));
        }
        // The address is the repository's own, without the token, so the
        // client's error may name it.
        let answer = request.send().await.map_err(|error| {
            if error.is_timeout() {
                "it did not answer within 15 seconds".to_owned()
            } else if error.is_connect() {
                "it could not be connected to".to_owned()
            } else {
                format!("asking it failed: {error}")
            }
        })?;
        match answer.status() {
            status if status.is_success() => {}
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN if token.is_some() => {
                return Err("it refused the token".to_owned());
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(
                    "it asked for a token that may read it: it is private, or does not exist"
                        .to_owned(),
                );
            }
            StatusCode::NOT_FOUND => return Err("it was not found".to_owned()),
            other => return Err(format!("it answered {other}")),
        }
        let body = answer
            .bytes()
            .await
            .map_err(|error| format!("its answer could not be read: {error}"))?;
        advertised_head(&body, reference)
    }

    fn archive(&self, repository: &str, commit: &str, folder: &str, token: Option<&str>) -> Pieces {
        let copy = Copy(half(&self.root));
        let (path, protocol) = (copy.0.clone(), self.protocol);
        let [repository, commit, folder] = [repository, commit, folder].map(str::to_owned);
        let token = token.map(str::to_owned);
        let prepare = async move {
            let fetched = Self::fetch(protocol, &path, &repository, &commit, token.as_deref());
            fetched.await.map_err(io::Error::other)?;
            archive(path, commit, folder).await
        };
        let pieces = piped(stream::empty().boxed(), prepare);
        // Kept for as long as somebody reads from it.
        pieces
            .inspect(move |_| {
                let _copy = &copy;
            })
            .boxed()
    }
}

#[cfg(test)]
mod tests {
    use futures_util::TryStreamExt as _;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn a_commit_is_fetched_for_one_build_and_leaves_nothing() {
        let data = std::env::temp_dir().join(format!("havn-fetch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let mut remotes = GitRemotes::new(&data).unwrap();
        // As from anywhere else, without a server.
        remotes.protocol = "file";
        std::fs::create_dir_all(&remotes.root).unwrap();

        let shop = data.join("shop");
        std::fs::create_dir_all(shop.join("web")).unwrap();
        std::fs::write(shop.join("web/Dockerfile"), "FROM scratch\n").unwrap();
        let in_shop = async |args: &[&str]| {
            let mut git = git();
            git.current_dir(&shop);
            git.args(["-c", "user.name=Marin"]);
            git.args(["-c", "user.email=marin@example.com"]);
            git.args(args);
            printed(git).await
        };
        if in_shop(&["init", "--quiet"]).await.is_err() {
            eprintln!("SKIPPED: there is no git on this computer");
            return;
        }
        in_shop(&["add", "--all"]).await.unwrap();
        in_shop(&["commit", "--quiet", "--message", "Start"])
            .await
            .unwrap();
        let commit = in_shop(&["rev-parse", "HEAD"]).await.unwrap();
        let commit = commit.trim();
        let address = format!("file:///{}", shop.display()).replace('\\', "/");
        let address = address.replace("file:////", "file:///");

        let built = async |folder: &str| {
            let pieces = remotes.archive(&address, commit, folder, None);
            pieces.try_concat().await
        };
        let tar = String::from_utf8(built("web").await.unwrap()).unwrap();
        assert!(tar.starts_with("Dockerfile"), "{tar:?}");
        assert!(tar.contains("FROM scratch\n"), "{tar:?}");
        // Cron and ssh take no file that others than its owner may change.
        assert_eq!(&tar[100..107], "0000644");
        let missing = built("api").await.unwrap_err().to_string();
        let commit = &commit[..7];
        assert_eq!(missing, format!("commit {commit} has no folder api"));

        let left = || std::fs::read_dir(&remotes.root).unwrap().count();
        for _ in 0..200 {
            if left() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(left(), 0, "copies are deleted");
        std::fs::remove_dir_all(data).unwrap();
    }

    #[tokio::test]
    async fn a_token_is_told_to_its_server_alone_and_is_in_no_argument() {
        let data = std::env::temp_dir().join(format!("havn-token-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        // A server that wants to know who asks, and then has nothing.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/acme/shop", listener.local_addr().unwrap());
        let asked = tokio::spawn(async move {
            let mut asked = Vec::new();
            while asked.len() < 2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(stream.read_u8().await.unwrap());
                }
                let request = String::from_utf8(request).unwrap();
                let status = if request.contains("Authorization") {
                    "404 Not Found"
                } else {
                    "401 Unauthorized\r\nwww-authenticate: Basic realm=\"git\""
                };
                let answer =
                    format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                stream.write_all(answer.as_bytes()).await.unwrap();
                asked.push(request);
            }
            asked
        });
        let (commit, token) = ("a".repeat(40), "oauth2:s3cret/%");
        let failed = GitRemotes::fetch("http", &data, &address, &commit, Some(token)).await;
        let failed = failed.unwrap_err();
        if failed.contains("git is not installed") {
            eprintln!("SKIPPED: there is no git on this computer");
            return;
        }
        assert!(!failed.contains("s3cret"), "{failed}");
        let asked = tokio::time::timeout(Duration::from_secs(20), asked);
        let asked = asked.await.expect("it is asked twice").unwrap();
        assert!(!asked[0].contains("Authorization"), "{asked:?}");
        // The token, as a browser would write a user and a password.
        let known = "Authorization: Basic b2F1dGgyOnMzY3JldC8l\r\n";
        assert!(asked[1].contains(known), "{asked:?}");

        assert_eq!(server(&address), address.trim_end_matches("/acme/shop"));
        assert_eq!(server("https://git.example.com"), "https://git.example.com");
        std::fs::remove_dir_all(data).unwrap();
    }
}
