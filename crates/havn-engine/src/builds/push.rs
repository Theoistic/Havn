//! Taking a push in, and telling whoever pushes what becomes of it while
//! they wait: `git push` shows it line by line as `remote: …`.
//!
//! The work goes on without them. What Git has received is deployed whether
//! or not anyone still listens, and a request that breaks off half-way
//! changes nothing, for Git takes in a push whole or not at all.
//!
//! In answer to the push itself Git shows a refusal only as part of its own
//! protocol, so there a refusal is something to tell like any other.

use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::{self, BoxStream};
use futures_util::{StreamExt, TryStreamExt};
use havn_types::{AppName, Timestamp};
use havn_ui_contract::data::audit::Via;
use havn_ui_contract::data::deploys::{Cmd, Deploy, DeployState, NO_GIT, Source};
use havn_ui_contract::data::{Command, Refusal, Why};
use tokio::sync::{OwnedMutexGuard, mpsc};
use tokio::time::timeout;

use super::pushed::{self, Arrived};
use super::pusher::{Pusher, let_in};
use super::repositories::{Pieces, Repositories, Service};
use crate::engine::Engine;
use crate::world::Actor;

/// How long a push may take to arrive.
const RECEIVE_LIMIT: Duration = Duration::from_secs(3_600);
/// How long a client may say nothing while it pushes, or not listen to what
/// it is told, before it counts as gone.
const SILENCE_LIMIT: Duration = Duration::from_secs(120);
/// How long a push waits for the one before it to have arrived. Shorter
/// than a proxy in front of Havn waits for the answer to begin.
const TURN_LIMIT: Duration = Duration::from_secs(20);
/// How long a client that asks what is there, before it pushes, waits for
/// that. Long enough for a push that broke off to be tidied up, so that
/// whoever pushes again at once is let in.
const ASK_LIMIT: Duration = Duration::from_secs(5);

/// What whoever pushes is sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Told {
    /// Git's own answer, a piece at a time.
    Git(Vec<u8>),
    /// A line from Havn.
    Line(String),
}

/// An app's repository, for someone who may use it.
struct Opened {
    app: AppName,
    repositories: Arc<dyn Repositories>,
    by: Pusher,
}

/// What whoever pushes is sent, until the push and its deploy are over or
/// an error says why there is nothing to wait for.
type Telling = BoxStream<'static, Result<Told, String>>;

impl Engine {
    /// Git's answer to a client that asks what `app`'s repository has, as
    /// it does before it pushes or fetches.
    pub async fn git_refs(
        &self,
        actor: &Actor,
        app: &str,
        service: Service,
    ) -> Result<Vec<u8>, Refusal> {
        let opened = self.open(actor, app, service)?;
        if service == Service::Receive {
            drop(self.turn(app, ASK_LIMIT).await?);
        }
        // The branch of another source does not count here, and may be one
        // that Git refuses.
        let setup = self.world().data.work.setup(app);
        let branch = (setup.source == Source::GitPush).then_some(setup.branch.as_str());
        let repositories = &opened.repositories;
        let ready = repositories.prepare(&opened.app, branch).await;
        ready.map_err(failed)?;
        let refs = repositories.advertise(&opened.app, service).await;
        refs.map_err(failed)
    }

    /// Git's answer to `request`, of a client that clones or fetches.
    pub fn git_fetch(&self, actor: &Actor, app: &str, request: Pieces) -> Result<Pieces, Refusal> {
        let opened = self.open(actor, app, Service::Upload)?;
        let request = patient(request);
        let repositories = &opened.repositories;
        Ok(repositories.answer(&opened.app, Service::Upload, request))
    }

    /// Takes in the push in `request`, and deploys `app` if its branch was
    /// pushed. What comes back ends with the deploy, or with an error if
    /// the push was refused or did not arrive. Letting go of it stops
    /// neither.
    pub async fn git_push(&self, actor: &Actor, app: &str, request: Pieces) -> Telling {
        let request = patient(request);
        let (push, turn) = match self.begin_push(actor, app).await {
            Ok(begun) => begun,
            Err(refusal) => return refused(request, refusal),
        };
        let (to, told) = mpsc::channel(16);
        tokio::spawn(push.run(request, Listener { to, gone: false }, turn));
        stream::unfold(told, |mut told| async move {
            told.recv().await.map(|piece| (piece, told))
        })
        .boxed()
    }

    /// Notes that a push of `app` by `actor` is about to arrive. From then
    /// on it has to be seen to its end.
    async fn begin_push(
        &self,
        actor: &Actor,
        app: &str,
    ) -> Result<(Push, OwnedMutexGuard<()>), Refusal> {
        let opened = self.open(actor, app, Service::Receive)?;
        let turn = self.turn(app, TURN_LIMIT).await?;
        let before = opened.repositories.branches(&opened.app).await;
        let before = before.map_err(failed)?;
        let by = opened.by.clone();
        let (begun, saved) = self.change(|world| pushed::begin(world, by, app, before));
        begun?;
        // On a full disk Git refuses the push itself.
        if let Err(refusal) = saved {
            tracing::warn!(
                app,
                "a push is taken in without a note on disk: {refusal:?}"
            );
        }
        let push = Push {
            engine: self.clone(),
            opened,
        };
        Ok((push, turn))
    }

    /// The repository of `app`, if `actor` may use it: whoever may deploy
    /// the app may push to it and fetch from it.
    fn open(&self, actor: &Actor, app: &str, service: Service) -> Result<Opened, Refusal> {
        let mut actor = actor.clone();
        if actor.via != Via::Agent {
            actor.via = Via::GitPush;
        }
        let deploy = Command::Deploys(Cmd::Start {
            app: app.to_owned(),
            source: self.world().data.work.setup(app).source_line(),
            anyway: false,
        });
        if let Err(refusal) = let_in(self.admit(&actor, &deploy), app) {
            if service == Service::Upload {
                return Err(Refusal::new(
                    Why::Refused,
                    format!("Only a token that may deploy {app} can fetch its code."),
                ));
            }
            let _ = self.deny(&actor, &deploy, refusal.clone());
            return Err(refusal);
        }
        let world = self.world();
        let name = AppName::parse(app).ok();
        let name = name.filter(|_| world.data.app(app).is_some());
        let Some(name) = name else {
            return Err(Refusal::new(
                Why::Missing,
                format!("There is no app called {app}. Create it first: havn apps:create {app}"),
            ));
        };
        let repositories = world.setting.repositories.clone();
        Ok(Opened {
            app: name,
            repositories: repositories.ok_or_else(|| Refusal::new(Why::Refused, NO_GIT))?,
            by: Pusher::new(&world, &actor)?,
        })
    }

    /// The turn to push to `app`, for which this waits no longer than
    /// `limit`.
    async fn turn(&self, app: &str, limit: Duration) -> Result<OwnedMutexGuard<()>, Refusal> {
        let turn = timeout(limit, self.pushing(app).lock_owned()).await;
        turn.map_err(|_| under_way(app))
    }

    /// Held by the push of `app` that is arriving.
    fn pushing(&self, app: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut pushing = crate::engine::lock(&self.inner.pushing);
        // Those nobody holds or waits for are forgotten.
        pushing.retain(|_, turn| Arc::strong_count(turn) > 1);
        Arc::clone(pushing.entry(app.to_owned()).or_default())
    }
}

fn under_way(app: &str) -> Refusal {
    Refusal::new(
        Why::Conflict,
        format!("Another push to {app} is still arriving. Push again when it is done."),
    )
}

/// The repository could not be worked on.
fn failed(error: String) -> Refusal {
    Refusal::new(Why::Failed, format!("Havn's own Git failed: {error}."))
}

/// Tells why the push in `request` is refused, once all of it is here: Git
/// does not listen while it sends.
fn refused(request: Pieces, refusal: Refusal) -> Telling {
    stream::once(async move {
        let sent = request.try_for_each(|_| std::future::ready(Ok(())));
        // Whoever breaks it off is not there to hear anything.
        let _ = timeout(RECEIVE_LIMIT, sent).await;
        Err(refusal.message)
    })
    .boxed()
}

/// `request`, given up when the client says nothing for too long.
fn patient(request: Pieces) -> Pieces {
    stream::try_unfold(request, |mut request| async move {
        match timeout(SILENCE_LIMIT, request.next()).await {
            Ok(piece) => Ok(piece.transpose()?.map(|piece| (piece, request))),
            Err(_) => Err(std::io::Error::other("the client went silent")),
        }
    })
    .boxed()
}

/// Whoever pushed, for as long as they listen.
struct Listener {
    to: mpsc::Sender<Result<Told, String>>,
    gone: bool,
}

impl Listener {
    async fn tell(&mut self, told: Result<Told, String>) {
        self.gone = self.gone || self.to.send_timeout(told, SILENCE_LIMIT).await.is_err();
    }

    /// Says `text`, which may be what a program printed, as plain lines.
    async fn say(&mut self, text: &str) {
        for line in text.lines() {
            let line = line.replace(|c: char| c.is_control() && c != '\t', "");
            self.tell(Ok(Told::Line(line))).await;
        }
    }
}

/// One push, from its first byte to the end of the deploy it starts.
struct Push {
    engine: Engine,
    opened: Opened,
}

impl Push {
    async fn run(self, request: Pieces, mut listener: Listener, turn: OwnedMutexGuard<()>) {
        let received = self.receive(request, &mut listener).await;
        let after = self.opened.repositories.branches(&self.opened.app).await;
        let app = self.opened.app.as_str();
        let (arrived, saved) = self
            .engine
            .change(|world| pushed::arrived(world, app, after));
        drop(turn);
        let Arrived { lines, deploy } = arrived;
        if let Err(error) = received {
            tracing::info!(app, error, "a push did not end well");
            let told = if lines.is_empty() {
                format!("The push did not arrive: {error}. Nothing was changed.")
            } else {
                format!("Git did not end well: {error}. {}", lines.join(" "))
            };
            return listener.tell(Err(told)).await;
        }
        for line in lines {
            listener.say(&line).await;
        }
        if let Err(refusal) = saved {
            listener.say(&refusal.message).await;
        }
        if let Some(id) = deploy {
            self.follow(id, &mut listener).await;
        }
    }

    /// Has Git take `request` in, and passes its answer on. Git is not
    /// stopped when nobody listens: by then it may have all it needs.
    async fn receive(&self, request: Pieces, listener: &mut Listener) -> Result<(), String> {
        let Opened {
            app, repositories, ..
        } = &self.opened;
        let mut answer = repositories.answer(app, Service::Receive, request);
        let passing_on = async {
            while let Some(piece) = answer.next().await {
                let piece = piece.map_err(|error| error.to_string())?;
                listener.tell(Ok(Told::Git(piece))).await;
            }
            Ok(())
        };
        let minutes = RECEIVE_LIMIT.as_secs() / 60;
        timeout(RECEIVE_LIMIT, passing_on)
            .await
            .unwrap_or_else(|_| Err(format!("it did not arrive within {minutes} minutes")))
    }

    /// Says what deploy `id` does until it ends, and how it ended.
    async fn follow(&self, id: u32, listener: &mut Listener) {
        let link = {
            let world = self.engine.world();
            let app = &self.opened.app;
            format!("{}/apps/{app}/deploys/{id}", world.setting.origin)
        };
        let line = format!("It goes on if you leave. Watch it at {link}");
        listener.say(&line).await;
        let mut seen = 0;
        let mut said_until = None;
        let mut waits = false;
        while !listener.gone {
            seen = self.engine.changed_after(seen, SILENCE_LIMIT).await;
            let Some((lines, state)) = self.news_of(id, &mut said_until) else {
                let line = "The app was deleted, and this deploy with it.";
                return listener.say(line).await;
            };
            for line in lines {
                listener.say(&line).await;
            }
            if let Some(end) = self.end_of(id, &state) {
                return listener.say(&end).await;
            }
            if state == DeployState::Queued && !waits {
                waits = true;
                let line = "Another deploy of this app is under way. This one waits its turn.";
                listener.say(line).await;
            }
            if self.engine.is_stopping() {
                let line = "Havn is stopping. The deploy goes on when it is started again.";
                return listener.say(line).await;
            }
        }
    }

    /// What the log of deploy `id` says since `until`, and how it stands.
    fn news_of(
        &self,
        id: u32,
        until: &mut Option<Timestamp>,
    ) -> Option<(Vec<String>, DeployState)> {
        let world = self.engine.world();
        let deploy = world.deploy(id)?;
        let lines = deploy.said_since(*until);
        let lines = lines.map(|line| line.text.clone()).collect();
        *until = (*until).max(deploy.log.last().map(|line| line.at));
        Some((lines, deploy.state.clone()))
    }

    /// What is left to say once nothing more happens to deploy `id`.
    fn end_of(&self, id: u32, state: &DeployState) -> Option<String> {
        Some(match state {
            DeployState::Queued | DeployState::Running => return None,
            DeployState::WaitingForApproval => {
                "It goes live once someone else approves it. This push is done.".to_owned()
            }
            DeployState::Succeeded => {
                let app = &self.opened.app;
                match self.engine.world().address_of_app(app.as_str()) {
                    Some(address) => format!("{app} is at {address}"),
                    None => format!("{app} is deployed. No address leads to it: the proxy is off."),
                }
            }
            // Why is the last line of its log.
            DeployState::Failed { .. } => {
                let world = self.engine.world();
                let live = if world.deploy(id).is_some_and(Deploy::stopped_old) {
                    "starts again"
                } else {
                    "is untouched"
                };
                format!("Deploy {id} failed. What was live {live}.")
            }
            DeployState::Cancelled { .. } | DeployState::Denied { .. } => {
                let why = state.failure().unwrap_or_default();
                format!("Deploy {id} did not go through. {why}")
            }
        })
    }
}
