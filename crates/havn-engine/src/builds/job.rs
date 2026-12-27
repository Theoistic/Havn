//! The network and engine work of this area, carried out by the engine off
//! the tick: a build, or a look at a branch. What it learns comes back as
//! [`News`], a piece at a time, so a build's lines reach the deploy's log
//! while it runs.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::{StreamExt, TryStreamExt};
use havn_runtime_api::{BuildContext, BuildEvent, ContainerRuntime, ImageRef};
use havn_types::{AppName, ImageId};
use havn_ui_contract::data::deploys::{NO_GIT, short_commit};

use super::git::{GitRemote, scrub};
use super::repositories::{Branches, Pieces, Repositories};

/// The registry name every image Havn builds is tagged with. No registry
/// answers to it: the images stay with the engine that built them.
pub const BUILT_HERE: &str = "registry.havn.internal";

/// A repository's token in clear, on its way to the repository. Never
/// printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(pub String);

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(kept)")
    }
}

/// Where a build reads code from.
#[derive(Clone, Debug, Default)]
pub struct Sources {
    /// Asks Git repositories elsewhere, and fetches from them.
    pub git: Option<Arc<dyn GitRemote>>,
    /// What was pushed to Havn.
    pub pushed: Option<Arc<dyn Repositories>>,
}

/// The code a build is of: the newest commit of a branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Code {
    /// In a repository elsewhere.
    Elsewhere(Repository),
    /// Pushed to Havn.
    Pushed { app: AppName, branch: String },
}

/// Where an app's code is, as a job needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repository {
    pub app: String,
    pub address: String,
    /// The branch or tag.
    pub reference: String,
    pub token: Option<Token>,
}

impl Repository {
    fn token(&self) -> Option<&str> {
        self.token.as_ref().map(|token| token.0.as_str())
    }

    /// `text` with the token taken out.
    fn scrub(&self, text: &str) -> String {
        scrub(text, self.token())
    }

    /// The commit its branch points at now.
    async fn head(&self, sources: &Sources) -> Result<String, String> {
        let Some(git) = &sources.git else {
            return Err(NO_REMOTES.to_owned());
        };
        git.head(&self.address, &self.reference, self.token())
            .await
            .map_err(|error| self.scrub(&error))
    }
}

impl Code {
    fn app(&self) -> &str {
        match self {
            Self::Elsewhere(repository) => &repository.app,
            Self::Pushed { app, .. } => app.as_str(),
        }
    }

    fn branch(&self) -> &str {
        match self {
            Self::Elsewhere(repository) => &repository.reference,
            Self::Pushed { branch, .. } => branch,
        }
    }

    /// The commit the branch points at now, or why it is not known.
    async fn head(&self, sources: &Sources) -> Result<String, String> {
        match self {
            Self::Elsewhere(repository) => {
                let head = repository.head(sources).await;
                head.map_err(|error| match sources.git {
                    Some(_) => format!(
                        "Havn could not read {} of {}: {error}",
                        repository.reference, repository.address
                    ),
                    None => error,
                })
            }
            Self::Pushed { app, branch } => {
                let mut branches = pushed_branches(app, sources).await?;
                let head = branches.remove(branch);
                head.ok_or_else(|| format!("{branch} was never pushed to Havn"))
            }
        }
    }

    /// `folder` of `commit`, for an engine to build from. Why it could not
    /// be read is left in `trouble`: the engine only says that it broke off.
    fn files(
        &self,
        sources: &Sources,
        commit: &str,
        folder: &str,
        trouble: &Arc<Mutex<Option<String>>>,
    ) -> Result<Pieces, String> {
        let trouble = Arc::clone(trouble);
        let leave = move |why: String| {
            *trouble.lock().unwrap_or_else(PoisonError::into_inner) = Some(why);
        };
        Ok(match self {
            Self::Elsewhere(repository) => {
                let git = sources.git.as_ref().ok_or(NO_REMOTES)?;
                let address = &repository.address;
                let files = git.archive(address, commit, folder, repository.token());
                let repository = repository.clone();
                let failed = move |error: &std::io::Error| {
                    let why = repository.scrub(&error.to_string());
                    leave(format!(
                        "{} could not be fetched: {why}",
                        repository.address
                    ));
                };
                files.inspect_err(failed).boxed()
            }
            Self::Pushed { app, .. } => {
                let pushed = sources.pushed.as_ref().ok_or(NO_GIT)?;
                let failed = move |error: &std::io::Error| {
                    leave(format!("what was pushed could not be read: {error}"));
                };
                let files = pushed.archive(app, commit, folder);
                files.inspect_err(failed).boxed()
            }
        })
    }
}

async fn pushed_branches(app: &AppName, sources: &Sources) -> Result<Branches, String> {
    let pushed = sources.pushed.as_ref().ok_or(NO_GIT)?;
    pushed.branches(app).await
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Job {
    /// Builds the newest commit of `code` for deploy `deploy`.
    Build {
        deploy: u32,
        /// This installation of Havn.
        installation: String,
        /// The server whose engine builds it.
        server: String,
        code: Code,
        /// The build folder inside the repository; empty for the top.
        folder: String,
        dockerfile: String,
    },
    /// Asks which commit the branch of `repository` points at.
    Look { repository: Repository },
    /// Asks where the branches pushed to `app`'s repository are.
    LookAtPushed { app: AppName },
}

/// What a job learnt, for the next tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum News {
    /// The deploy builds `commit`, which its branch points at.
    Resolved { deploy: u32, commit: String },
    /// A line of the build's output.
    Line { deploy: u32, text: String },
    /// The deploy's image is built on `server` and tagged `image`.
    Built {
        deploy: u32,
        server: String,
        image: String,
        id: ImageId,
    },
    /// The deploy's image could not be built, for `reason`.
    Failed { deploy: u32, reason: String },
    /// The branch of `app` points at a commit, or could not be read.
    Looked {
        app: String,
        head: Result<String, String>,
    },
    /// The branches of what was pushed to `app`, or why they could not be
    /// read.
    LookedAtPushed {
        app: String,
        branches: Result<Branches, String>,
    },
}

impl News {
    /// Whether both are lines of one build.
    pub(crate) fn prints_with(&self, next: &Self) -> bool {
        match (self, next) {
            (Self::Line { deploy, .. }, Self::Line { deploy: other, .. }) => deploy == other,
            _ => false,
        }
    }
}

impl Job {
    /// The deploy it builds the image of, if it builds one.
    pub(crate) fn deploy(&self) -> Option<u32> {
        match self {
            Job::Build { deploy, .. } => Some(*deploy),
            Job::Look { .. } | Job::LookAtPushed { .. } => None,
        }
    }

    /// Carries the job out, telling each piece of news as it comes. `servers`
    /// gives the runtime of a server, or says why there is none.
    pub async fn perform(
        self,
        servers: impl Fn(&str) -> Result<Arc<dyn ContainerRuntime>, String>,
        sources: &Sources,
        tell: impl Fn(News),
    ) {
        match self {
            Job::Look { repository } => {
                let head = repository.head(sources).await;
                tell(News::Looked {
                    app: repository.app,
                    head,
                });
            }
            Job::LookAtPushed { app } => {
                let branches = pushed_branches(&app, sources).await;
                tell(News::LookedAtPushed {
                    app: app.as_str().to_owned(),
                    branches,
                });
            }
            Job::Build {
                deploy,
                installation,
                server,
                code,
                folder,
                dockerfile,
            } => {
                let commit = match code.head(sources).await {
                    Ok(commit) => commit,
                    Err(reason) => {
                        let reason = format!("{reason}. Nothing was built.");
                        return tell(News::Failed { deploy, reason });
                    }
                };
                tell(News::Resolved {
                    deploy,
                    commit: commit.clone(),
                });
                let image = tag(code.app(), &commit, deploy, &installation);
                let trouble = Arc::default();
                let files = code.files(sources, &commit, &folder, &trouble);
                let outcome = match files {
                    Ok(files) => match servers(&server) {
                        Ok(runtime) => {
                            let line = |text| tell(News::Line { deploy, text });
                            build(&*runtime, &code, &commit, files, dockerfile, &image, line).await
                        }
                        Err(why) => Err(why),
                    },
                    Err(error) => Err(error),
                };
                tell(match outcome {
                    Ok(id) => News::Built {
                        deploy,
                        server,
                        image,
                        id,
                    },
                    Err(error) => {
                        let trouble = trouble.lock().unwrap_or_else(PoisonError::into_inner);
                        let error = trouble.as_ref().unwrap_or(&error);
                        let reason = format!(
                            "The image could not be built: {}.",
                            error.trim_end_matches('.')
                        );
                        News::Failed { deploy, reason }
                    }
                });
            }
        }
    }
}

/// Why nothing can be read from a repository elsewhere.
const NO_REMOTES: &str = "git is not installed on Havn's server";

/// The name of the image that deploy `deploy` of `app` builds from `commit`.
///
/// No other build gets it, not one of the same commit and not one of another
/// installation of Havn on the same engine. A release goes by the name of its
/// image, and a name that moved to a later build would have it run something
/// else, such as an image that was just stopped for what is in it.
fn tag(app: &str, commit: &str, deploy: u32, installation: &str) -> String {
    let commit = commit.get(..12).unwrap_or(commit);
    let installation = installation.get(..8).unwrap_or(installation);
    format!("{BUILT_HERE}/{app}:{commit}-{deploy}-{installation}")
}

/// Has the engine build `files`, which are of `commit` of `code`, as `image`,
/// saying each line of its output. The engine's id for it, or what went
/// wrong.
async fn build(
    runtime: &dyn ContainerRuntime,
    code: &Code,
    commit: &str,
    files: Pieces,
    dockerfile: String,
    image: &str,
    line: impl Fn(String),
) -> Result<ImageId, String> {
    let tag = ImageRef::parse(image).map_err(|error| error.to_string())?;
    line(format!(
        "Building commit {} of {} from {dockerfile}.",
        short_commit(commit),
        code.branch()
    ));
    let request = BuildContext {
        files,
        dockerfile,
        tag,
    };
    let events = runtime.build(request).await;
    let mut events = events.map_err(|error| error.to_string())?;
    while let Some(event) = events.next().await {
        match event {
            Ok(BuildEvent::Log(text)) => line(text),
            Ok(BuildEvent::Built(id)) => return Ok(id),
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("the build ended without an image".to_owned())
}
