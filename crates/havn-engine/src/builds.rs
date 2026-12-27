//! Building an app's image from its Git repository, and what starts such
//! deploys besides a person.
//!
//! - A deploy from a repository has a real Build step: Havn asks the
//!   repository which commit the branch points at ([`git`]), has the
//!   container engine build that commit from its Dockerfile, and gives the
//!   image a name under [`BUILT_HERE`] that no other build ever gets. The
//!   build's lines go into the deploy's log as they come; a failed build
//!   fails the deploy, and what runs is untouched. The rest of the deploy is
//!   an image deploy's.
//! - Code can be pushed to Havn instead, into a repository it keeps for the
//!   app ([`repositories`]). A push of the app's branch deploys it
//!   ([`pushed`]), and whoever pushes is told how that goes ([`push`]). The
//!   engine that builds it is sent the commit's files.
//! - The token for a private repository is locked with Havn's key. In clear
//!   it goes only into the request to the repository and the build request,
//!   and it is scrubbed from every line Havn keeps.
//! - "Deploy when the branch changes": every minute Havn looks at the
//!   branch and deploys a commit it has not seen ([`watch`]).
//! - The deploy hook: a secret address that deploys the app's source when
//!   something posts to it ([`hooks`]).
//!
//! Work that touches the network or the engine does not run in `exec` or
//! `tick`: it is written down as a [`Job`], carried out by the engine off
//! the tick, and what it learns comes back as [`News`] with the next tick.

mod git;
mod hooks;
mod job;
mod push;
mod pushed;
mod pusher;
mod repositories;
mod watch;

use std::collections::{BTreeMap, BTreeSet};

use havn_types::{AppName, ImageId};
use havn_ui_contract::data::apps::App;
use havn_ui_contract::data::deploys::{
    Deploy, DeployState, LogEntry, NO_GIT, Setup, Source, StepKind, StepProgress,
};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};
use serde::{Deserialize, Serialize};

use self::pushed::Arriving;
use crate::secrets::Sealed;
use crate::system::Relock;
use crate::world::{Reached, World};

pub use git::{GitRemote, advertised_head, credentials, refs_url};
pub use hooks::HOOK_PATH;
pub(crate) use hooks::{make as make_hook, remove as remove_hook};
pub use job::{BUILT_HERE, Job, News, Sources};
pub use push::Told;
pub use repositories::{
    Branches, PUSH_LIMIT_BYTES, PUSH_PATH, Pieces, REPOSITORIES_DIR, Repositories, Service,
};

/// What this area keeps beside the snapshot.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    /// Each app's repository token, locked with the key.
    #[serde(default)]
    tokens: BTreeMap<String, Sealed>,
    /// The hash of each app's deploy hook secret.
    #[serde(default)]
    hooks: BTreeMap<String, String>,
    /// The apps something is being pushed to. One that is not in
    /// [`State::receiving`] was cut off by a restart.
    #[serde(default)]
    arriving: BTreeMap<String, Arriving>,
    /// The image of each release that was built here, by its name. One that is
    /// not here is from before there was more than one server.
    #[serde(default)]
    built: BTreeMap<String, Built>,

    // What follows is rebuilt on every start, not kept on disk.
    #[serde(skip)]
    jobs: Vec<Job>,
    /// Deploys whose build was handed out and has not ended, and where it is
    /// built. A deploy that builds and is not here lost its build to a restart
    /// or with a connection.
    #[serde(skip)]
    building: BTreeMap<u32, Reached>,
    /// Apps whose branch is being looked at.
    #[serde(skip)]
    looking: BTreeSet<String>,
    /// Apps this Havn is receiving a push of.
    #[serde(skip)]
    receiving: BTreeSet<String>,
}

/// What is known of an image Havn built.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Built {
    /// The server that built it.
    pub server: String,
    /// The ids engines have for it. Under its name a server can hold
    /// something else; nothing else has one of these.
    pub ids: Vec<ImageId>,
}

impl State {
    pub fn take_jobs(&mut self) -> Vec<Job> {
        std::mem::take(&mut self.jobs)
    }

    /// Whether deploy `id` waits for a build that was handed out.
    pub(crate) fn is_building(&self, id: u32) -> bool {
        self.building.contains_key(&id)
    }

    /// What is known of `image`, when that was noted.
    pub(crate) fn built(&self, image: &str) -> Option<&Built> {
        self.built.get(image)
    }

    /// The servers that built the images, to change them.
    pub(crate) fn servers_mut(&mut self) -> impl Iterator<Item = &mut String> {
        self.built.values_mut().map(|built| &mut built.server)
    }

    /// `image`, which was built on `server`, has `ids` too.
    pub(crate) fn know(&mut self, image: &str, server: &str, ids: Vec<ImageId>) {
        let built = self.built.entry(image.to_owned()).or_insert_with(|| Built {
            server: server.to_owned(),
            ids: Vec::new(),
        });
        for id in ids {
            if !built.ids.contains(&id) {
                built.ids.push(id);
            }
        }
    }

    /// Whether anything sealed is kept, which only the key can open.
    pub(crate) fn holds_secrets(&self) -> bool {
        !self.tokens.is_empty()
    }

    /// Every token locked again by `relock`, to be kept with
    /// [`State::relock_with`]; or the first one that did not open.
    pub(crate) fn relocked(&self, relock: &Relock<'_>) -> Result<BTreeMap<String, Sealed>, String> {
        self.tokens
            .iter()
            .map(|(app, sealed)| match relock(sealed, &token_context(app)) {
                Some(sealed) => Ok((app.clone(), sealed)),
                None => Err(format!("The repository token of {app}")),
            })
            .collect()
    }

    pub(crate) fn relock_with(&mut self, tokens: BTreeMap<String, Sealed>) {
        self.tokens = tokens;
    }
}

fn token_context(app: &str) -> String {
    format!("repository token for {app}")
}

/// Havn has started, with a state that was saved some time ago.
pub(crate) fn start(world: &mut World) {
    pushed::start(world);
}

/// What is held of the code of `app` goes with it: the token, the hook, and
/// what was pushed.
pub(crate) fn forget(world: &mut World, app: &str) -> Result<(), Refusal> {
    pushed::remove(world, app)?;
    world.builds.tokens.remove(app);
    world.builds.hooks.remove(app);
    world.builds.arriving.remove(app);
    let upstreams = &mut world.data.work.upstreams;
    upstreams.retain(|upstream| upstream.app != app);
    Ok(())
}

/// `app` is new and set up for pushes, and none has come.
pub(crate) fn nothing_pushed(world: &mut World, app: &str) {
    pushed::saw(world, app, None);
}

/// Whether `image` was built here, and so is in no registry.
pub fn is_built(image: &str) -> bool {
    image
        .strip_prefix(BUILT_HERE)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// The server that built `image`, if Havn did. One of which nothing was noted
/// is from before Havn had other servers.
pub(crate) fn built_on(world: &World, image: &str) -> Option<String> {
    match world.builds.built(image) {
        Some(built) => Some(built.server.clone()),
        None => is_built(image).then(|| world.setting.node.clone()),
    }
}

/// Whether `node` builds the image of a deploy, or has built one whose
/// containers are still to be started: until they are, no other server is sure
/// to have it.
pub(crate) fn is_needed(world: &World, node: &str) -> bool {
    let is_to_start = |deploy: &&Deploy| {
        let start = deploy.step(StepKind::Start).map(|step| step.progress);
        deploy.state.is_active()
            && matches!(start, Some(StepProgress::Waiting | StepProgress::Running))
    };
    let deploys = world.data.deploys.iter().filter(is_to_start);
    let mut images = deploys.filter_map(|deploy| world.image_of(&deploy.app, deploy.release));
    let mut building = world.builds.building.values();
    building.any(|on| on.server == node)
        || images.any(|image| built_on(world, &image).as_deref() == Some(node))
}

/// Keeps `token` for `app`'s repository, or forgets it when it is empty.
pub(crate) fn set_token(world: &mut World, app: &str, token: &str) -> Outcome {
    world.app(app)?;
    let token = token.trim();
    if token.is_empty() {
        forget_token(world, app);
        return Ok(Receipt::note(format!(
            "Forgotten. Havn reads the repository of {app} without a token from now on."
        )));
    }
    let Some(sealed) = world.seal(token, &token_context(app)) else {
        return Err(Refusal::new(
            Why::Failed,
            "Havn has no key loaded, so it cannot keep a token. Nothing was changed.",
        ));
    };
    world.builds.tokens.insert(app.to_owned(), sealed);
    world.data.work.upstream_mut(app).token = true;
    Ok(Receipt::note(format!(
        "Kept. Havn reads the repository of {app} with it from the next deploy; it is never shown again."
    )))
}

/// Forgets the token of `app`'s repository, and says whether there was one.
pub(crate) fn forget_token(world: &mut World, app: &str) -> bool {
    world.data.work.upstream_mut(app).token = false;
    world.builds.tokens.remove(app).is_some()
}

/// The set-up a deploy of `app` builds from, or the refusal of a deploy
/// that needs a build Havn cannot make.
pub(crate) fn check(world: &World, app: &str) -> Result<Setup, Refusal> {
    let setup = world.data.work.setup(app);
    let builder = world.app(app)?.check_builder(&world.data.cluster);
    if !setup.source.has_dockerfile() || builder.is_err() {
        return Err(crate::work::cannot_build(world, app));
    }
    match setup.source {
        Source::GitPush => pushed::check(world, &setup)?,
        Source::Repository if !world.data.capabilities.fetches => {
            return Err(Refusal::new(Why::Refused, NO_GIT));
        }
        _ => {}
    }
    Ok(setup)
}

/// The server to build an image of `app` on: the one it would run on if that
/// can, so that the image is there already, or else any of its kind that can.
/// `None` while none of them reports.
pub(crate) fn builder(world: &World, app: &App) -> Option<String> {
    let nodes = world.data.cluster.nodes.iter();
    let can: Vec<&str> = nodes
        .filter(|node| node.builds && node.state.is_reporting())
        .filter(|node| node.os.is_windows() == app.windows)
        .map(|node| node.name.as_str())
        .collect();
    let mut processes = app.processes.iter();
    let web = processes.find(|process| process.web);
    let runs = web.or(app.processes.first());
    let runs = runs.and_then(|process| world.data.place(app, process).ok());
    runs.filter(|node| can.contains(&node.as_str()))
        .or_else(|| can.first().map(|&node| node.to_owned()))
}

/// How the log of a deploy from `source` begins to build.
pub(crate) fn first_line(source: Source) -> &'static str {
    match source {
        Source::GitPush => "Taking the newest commit that was pushed.",
        _ => "Asking the repository for the newest commit.",
    }
}

/// Asks for the image of deploy `id` to be built: the newest commit of its
/// app's repository, as the app is set up now. While no server can build it,
/// it is asked for again by the next tick.
pub(crate) fn ask(world: &mut World, id: u32) {
    let Some(app) = world.deploy(id).map(|deploy| deploy.app.clone()) else {
        return;
    };
    let server = world.data.app(&app).map(|app| builder(world, app));
    let Some(Some(server)) = server else {
        let line = "Waiting for a server that builds images to report.";
        return crate::deploys::wait(world, id, StepKind::Build, line);
    };
    let setup = world.data.work.setup(&app);
    let source = setup.source_line();
    let folder = setup.build_folder();
    let code = match (setup.source, AppName::parse(&app)) {
        (Source::Repository, _) => job::Code::Elsewhere(repository(world, &setup)),
        (Source::GitPush, Ok(app)) => job::Code::Pushed {
            app,
            branch: setup.branch,
        },
        _ => {
            return crate::deploys::fail(
                world,
                id,
                format!(
                    "{app} is no longer deployed from a Git repository, so there is nothing to build."
                ),
            );
        }
    };
    if let Some(deploy) = world.deploy_mut(id) {
        // Without the commit of a build that was cut off.
        deploy.source = source;
    }
    let on = world.reached(&server);
    world.builds.building.insert(id, on);
    let installation = world.installation.clone();
    world.builds.jobs.push(Job::Build {
        deploy: id,
        installation,
        server,
        code,
        folder,
        dockerfile: setup.dockerfile,
    });
}

/// Where `setup`'s code is, with its token opened.
fn repository(world: &World, setup: &Setup) -> job::Repository {
    let app = &setup.app;
    job::Repository {
        app: app.clone(),
        address: setup.repository.clone(),
        reference: setup.branch.clone(),
        token: world
            .builds
            .tokens
            .get(app)
            .and_then(|sealed| world.unseal(sealed, &token_context(app)))
            .map(job::Token),
    }
}

/// What Havn last saw of `app`'s branch no longer applies: the repository
/// or the branch changed.
pub(crate) fn forget_head(world: &mut World, app: &str) {
    let upstream = world.data.work.upstream_mut(app);
    upstream.head = None;
    upstream.looked = None;
    upstream.trouble = None;
    upstream.held = None;
}

pub fn tick(world: &mut World, news: &[News]) {
    let apps: BTreeSet<String> = world.data.apps.iter().map(|app| app.name.clone()).collect();
    world.builds.tokens.retain(|app, _| apps.contains(app));
    world.builds.hooks.retain(|app, _| apps.contains(app));
    world.builds.arriving.retain(|app, _| apps.contains(app));
    for together in news.chunk_by(News::prints_with) {
        if let [News::Line { deploy, .. }, ..] = together {
            printed(world, *deploy, together);
        } else {
            for item in together {
                settle(world, item.clone());
            }
        }
    }
    let releases = world.data.apps.iter().flat_map(|app| &app.releases);
    let images: BTreeSet<&str> = releases.map(|release| release.image.as_str()).collect();
    let built = &mut world.builds.built;
    built.retain(|image, _| images.contains(image.as_str()));
    let wanted: BTreeSet<u32> = world
        .data
        .deploys
        .iter()
        .filter(|deploy| in_build(deploy))
        .map(|deploy| deploy.id)
        .collect();
    // The engine stops a build whose deploy is no longer listed.
    world.builds.building.retain(|id, _| wanted.contains(id));
    // A build that was cut off is asked for again.
    for id in wanted {
        if !world.builds.is_building(id) {
            ask(world, id);
        }
    }
    watch::tick(world);
    pushed::tick(world);
}

/// Takes in lines the build of `deploy` printed, all at once: finding the
/// app's secrets in them is work for each time and not for each line.
fn printed(world: &mut World, deploy: u32, lines: &[News]) {
    if !builds_now(world, deploy) {
        return;
    }
    let at = world.now();
    let lines = lines.iter().filter_map(|line| match line {
        News::Line { text, .. } => Some(LogEntry {
            at,
            step: StepKind::Build,
            text: text.clone(),
            is_error: false,
        }),
        _ => None,
    });
    crate::deploys::write(world, deploy, lines.collect());
}

/// Takes in what a job learnt. News of a deploy that was cancelled or
/// ended meanwhile changes nothing.
fn settle(world: &mut World, news: News) {
    match news {
        News::Resolved { deploy, commit } => {
            if builds_now(world, deploy) {
                if let Some(app) = world.deploy(deploy).map(|known| known.app.clone()) {
                    world.data.work.upstream_mut(&app).head = Some(commit.clone());
                }
                crate::deploys::committed(world, deploy, &commit);
            }
        }
        // Taken in together, by [`printed`].
        News::Line { .. } => {}
        News::Built {
            deploy,
            server,
            image,
            id,
        } => {
            world.builds.building.remove(&deploy);
            if builds_now(world, deploy) {
                let ids = vec![id];
                world
                    .builds
                    .built
                    .insert(image.clone(), Built { server, ids });
                crate::deploys::built(world, deploy, image);
            }
        }
        News::Failed { deploy, reason } => {
            let on = world.builds.building.remove(&deploy);
            let is_cut_off = on.is_some_and(|on| world.is_cut_off(&on));
            if builds_now(world, deploy) && !is_cut_off {
                crate::deploys::fail(world, deploy, reason);
            }
        }
        News::Looked { app, head } => {
            world.builds.looking.remove(&app);
            watch::looked(world, &app, head);
        }
        News::LookedAtPushed { app, branches } => {
            world.builds.looking.remove(&app);
            pushed::found(world, &app, branches);
        }
    }
}

/// Whether deploy `id` is in its Build step now.
fn builds_now(world: &World, id: u32) -> bool {
    world.deploy(id).is_some_and(in_build)
}

fn in_build(deploy: &Deploy) -> bool {
    deploy.state == DeployState::Running
        && deploy
            .step(StepKind::Build)
            .is_some_and(|step| step.progress == StepProgress::Running)
}
