//! Keeps the code people push to Havn: a bare repository for each app in
//! the data directory.

use std::path::{Path, PathBuf};
use std::{fs, io};

use anyhow::Context as _;
use async_trait::async_trait;
use futures_util::stream::{self, StreamExt as _};
use havn_engine::Repositories;
use havn_engine::builds::{Branches, Pieces, REPOSITORIES_DIR, Service};
use havn_types::AppName;
use tokio::process::Command;

use super::{archive, delete, git, half, init, output, piped, printed};

const BRANCHES: &str = "refs/heads/";

#[derive(Debug)]
pub struct GitRepositories {
    root: PathBuf,
}

impl GitRepositories {
    /// The repositories in `data_dir`. `None` without `git` on this server.
    pub async fn open(data_dir: &Path) -> anyhow::Result<Option<Self>> {
        let mut version = git();
        version.arg("--version");
        match printed(version).await {
            Ok(version) => {
                tracing::info!(
                    version = version.trim(),
                    "Havn builds images from code, also from code that is pushed to it"
                );
            }
            Err(error) => {
                tracing::warn!(
                    error,
                    "Havn builds no images from code, because git is not installed: install it and start Havn again"
                );
                return Ok(None);
            }
        }
        let root = data_dir.join(REPOSITORIES_DIR);
        fs::create_dir_all(&root).with_context(|| format!("cannot make {}", root.display()))?;
        let repositories = Self { root };
        for half in repositories.halves()? {
            delete(half);
        }
        Ok(Some(repositories))
    }

    fn path(&self, app: &AppName) -> PathBuf {
        self.root.join(format!("{app}.git"))
    }

    /// What a restart left of repositories that were being made or deleted.
    fn halves(&self) -> io::Result<Vec<PathBuf>> {
        let mut halves = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with('.') {
                halves.push(entry.path());
            }
        }
        Ok(halves)
    }

    /// `git` for the repository of `app`.
    fn git_in(&self, app: &AppName) -> Command {
        let mut git = git();
        git.arg("--git-dir").arg(self.path(app));
        git
    }

    async fn make(&self, app: &AppName) -> Result<(), String> {
        let half = half(&self.root);
        init(&half).await?;
        let made = fs::rename(&half, self.path(app));
        if made.is_err() {
            delete(half);
        }
        // Someone else may have made it meanwhile.
        match made {
            Err(error) if !self.path(app).exists() => Err(error.to_string()),
            _ => Ok(()),
        }
    }
}

#[async_trait]
impl Repositories for GitRepositories {
    async fn prepare(&self, app: &AppName, branch: Option<&str>) -> Result<(), String> {
        if !self.path(app).exists() {
            self.make(app).await?;
        }
        let Some(branch) = branch else {
            return Ok(());
        };
        // The branch a clone checks out, and which Git does not let anyone
        // delete.
        let main = format!("{BRANCHES}{branch}");
        let mut read = self.git_in(app);
        read.args(["symbolic-ref", "HEAD"]);
        if printed(read).await?.trim_end() != main {
            let mut set = self.git_in(app);
            set.args(["symbolic-ref", "HEAD", &main]);
            printed(set).await?;
        }
        Ok(())
    }

    async fn advertise(&self, app: &AppName, service: Service) -> Result<Vec<u8>, String> {
        let mut refs = serve(service);
        refs.arg("--advertise-refs").arg(self.path(app));
        output(refs).await
    }

    fn answer(&self, app: &AppName, service: Service, request: Pieces) -> Pieces {
        let repository = self.path(app);
        let mut command = serve(service);
        command.arg(&repository);
        piped(request, async move {
            if service == Service::Receive {
                clear_leftovers(&repository)?;
            }
            Ok(command)
        })
    }

    async fn branches(&self, app: &AppName) -> Result<Branches, String> {
        if !self.path(app).exists() {
            return Ok(Branches::new());
        }
        let mut list = self.git_in(app);
        list.args([
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            BRANCHES,
        ]);
        let listed = printed(list).await?;
        let branch = |line: &str| {
            let (commit, name) = line.split_once(' ')?;
            Some((name.strip_prefix(BRANCHES)?.to_owned(), commit.to_owned()))
        };
        Ok(listed.lines().filter_map(branch).collect())
    }

    fn archive(&self, app: &AppName, commit: &str, folder: &str) -> Pieces {
        let archive = archive(self.path(app), commit.to_owned(), folder.to_owned());
        piped(stream::empty().boxed(), archive)
    }

    fn remove(&self, app: &AppName) -> Result<(), String> {
        let gone = half(&self.root);
        match fs::rename(self.path(app), &gone) {
            Ok(()) => delete(gone),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
        Ok(())
    }
}

/// `git`, answering what a client asks of `service` over HTTP.
fn serve(service: Service) -> Command {
    let mut git = git();
    git.arg(match service {
        Service::Receive => "receive-pack",
        Service::Upload => "upload-pack",
    });
    git.arg("--stateless-rpc");
    git
}

/// Deletes what a push left in `repository` when Git had no time to tidy
/// up, as in a power cut: files it had taken in, and locks nobody would
/// ever let go of. No other push may be running.
fn clear_leftovers(repository: &Path) -> io::Result<()> {
    for entry in fs::read_dir(repository.join("objects"))? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("tmp_objdir-") || name.starts_with("incoming-") {
            fs::remove_dir_all(entry.path())?;
        }
    }
    clear_locks(repository)
}

/// Deletes every lock in `folder` and below. One left among the objects
/// would stop Git from tidying up ever again, without a word.
fn clear_locks(folder: &Path) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            clear_locks(&path)?;
        } else if path
            .extension()
            .is_some_and(|extension| extension == "lock")
        {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use futures_util::TryStreamExt as _;

    use super::*;

    #[tokio::test]
    async fn a_build_gets_the_line_endings_that_were_committed() {
        let data = std::env::temp_dir().join(format!("havn-archive-{}", std::process::id()));
        let _ = fs::remove_dir_all(&data);
        let Some(repositories) = GitRepositories::open(&data).await.unwrap() else {
            eprintln!("SKIPPED: there is no git on this computer");
            return;
        };
        let app = AppName::parse("shop").unwrap();
        repositories.prepare(&app, Some("main")).await.unwrap();

        // Someone's working copy, which GitHub Desktop would set up so.
        let copy = data.join("copy");
        fs::create_dir(&copy).unwrap();
        fs::write(copy.join(".gitattributes"), "* text=auto\n").unwrap();
        fs::write(copy.join("start.sh"), "#!/bin/sh\nexec shop\n").unwrap();
        let in_copy = async |args: &[&str]| {
            let mut git = git();
            git.current_dir(&copy)
                .args([
                    "-c",
                    "user.name=Marin",
                    "-c",
                    "user.email=marin@example.com",
                ])
                .args(args);
            printed(git).await.unwrap()
        };
        in_copy(&["init", "--quiet"]).await;
        in_copy(&["add", "--all"]).await;
        in_copy(&["commit", "--quiet", "--message", "Start"]).await;
        let path = repositories.path(&app);
        let push = [
            "push",
            "--quiet",
            path.to_str().unwrap(),
            "HEAD:refs/heads/main",
        ];
        in_copy(&push).await;

        let commit = &repositories.branches(&app).await.unwrap()["main"];
        let tar = repositories.archive(&app, commit, "").try_concat().await;
        let tar = String::from_utf8(tar.unwrap()).unwrap();
        assert!(tar.contains("#!/bin/sh\nexec shop\n"), "{tar:?}");
        fs::remove_dir_all(data).unwrap();
    }
}
