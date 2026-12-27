//! Scanning the image of a deploy for secrets and known holes, before
//! anything of it runs, while a rule under Rules asks for that.
//!
//! - The scanner ([`trivy`]) runs in a container of its own ([`job`]). It is
//!   given the image as a file and never the engine's socket, so it can do
//!   nothing to the server whatever is in the image, or in the scanner.
//! - One image is scanned at a time: the scanner's own data can be open in
//!   one place only. A deploy that waits for that says so.
//! - What is found is kept with the release, and [`Scan::stops`] says
//!   whether it stops the deploy. An image that could not be scanned stops it
//!   too: a rule that lets those through would keep nothing out.
//! - The same image is not scanned again within a day, and one that ran
//!   before is not scanned at all ([`Scanning`]).
//!
//! The work is off the tick, as for builds: a [`Job`] goes out and [`News`]
//! comes back. A deploy whose scan was cut off, by a restart or with the
//! connection to its server, is simply still in that step, so it is scanned
//! from the beginning. The container of a scan that ended, was called off or
//! was cut off is removed before the next one.

mod job;
mod trivy;

use std::collections::{BTreeMap, BTreeSet};

use havn_types::Timestamp;
use havn_ui_contract::data::deploys::scan::{Found, IN_LINE, Scan, scanned_before};
use havn_ui_contract::data::deploys::{Deploy, DeployState, StepKind, StepProgress};
use serde::{Deserialize, Serialize};

pub use job::{Job, News, Order};

use crate::world::{Reached, World, bring_back};
use crate::{builds, deploys};

/// How long a scan may take, fetching the image and the scanner included, and
/// what of it was cut off.
const LONGEST_SECS: i64 = 1_800;
/// How long after a container could not be removed that is tried again.
const TRY_AGAIN_SECS: i64 = 60;
/// Said when a scan cannot begin for this.
const SILENT: &str = "The container engine does not answer. The scan begins once it does.";

/// What this area keeps beside the snapshot.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    // Rebuilt on every start, not kept on disk.
    #[serde(skip)]
    jobs: Vec<Job>,
    #[serde(skip)]
    busy: Option<Busy>,
    /// When the image of a deploy was first handed out to be scanned.
    #[serde(skip)]
    begun: BTreeMap<u32, Timestamp>,
    /// The servers that have no container of an earlier scan. None is known
    /// when Havn starts.
    #[serde(skip)]
    cleared: BTreeSet<String>,
    /// When one could not be removed, by its server.
    #[serde(skip)]
    stuck: BTreeMap<String, Timestamp>,
}

/// What was handed out and has not ended.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Busy {
    Scanning { deploy: u32, on: Reached },
    Clearing(Reached),
}

impl State {
    pub fn take_jobs(&mut self) -> Vec<Job> {
        std::mem::take(&mut self.jobs)
    }

    /// Whether the image of deploy `id` is being scanned.
    pub(crate) fn is_scanning(&self, id: u32) -> bool {
        matches!(self.busy, Some(Busy::Scanning { deploy, .. }) if deploy == id)
    }

    /// Whether an image is being scanned on `server`.
    pub(crate) fn runs_on(&self, server: &str) -> bool {
        matches!(&self.busy, Some(Busy::Scanning { on, .. }) if on.server == server)
    }
}

/// Whether `volume` is where the scanner keeps its list of known holes.
pub(crate) fn keeps_its_list_in(volume: &str) -> bool {
    volume.starts_with(job::VOLUME)
}

/// What the scanner's image is called for a person. It has no tag, because it
/// is pulled by its digest.
pub(crate) const SCANNER: &str = "Havn's image scanner";

/// The scanner's image, and whether the next deploys need it.
pub(crate) fn scanner(world: &World) -> (&'static str, bool) {
    (trivy::IMAGE, world.data.system.scans_images())
}

/// The server's clock was ahead: the scan under way began now at the latest,
/// and those of before do not count for longer than they should.
pub(crate) fn clock_set_back(world: &mut World) {
    let now = world.now();
    let releases = (world.data.apps.iter_mut()).flat_map(|app| &mut app.releases);
    let scans = releases.filter_map(|release| release.scan.as_mut());
    let begun = world.scans.begun.values_mut();
    bring_back(scans.map(|scan| &mut scan.at).chain(begun), now);
}

pub fn tick(world: &mut World, news: &[News]) {
    for item in news {
        settle(world, item.clone());
    }
    give_up(world);
    give_up_images(world);
    let waiting = waiting(world);
    world.scans.begun.retain(|id, _| waiting.contains(id));
    if let Some(Busy::Scanning { deploy, .. }) = world.scans.busy
        && !waiting.contains(&deploy)
    {
        // It was called off, or went with its app: the engine stops the job.
        world.scans.busy = None;
    }
    if world.scans.busy.is_none() {
        hand_out(world, &waiting);
    }
    for id in waiting {
        if let Some(why) = held_up(world, id) {
            deploys::wait(world, id, StepKind::Scan, &why);
        }
    }
}

/// The deploys in the step that scans their image, the oldest first.
fn waiting(world: &World) -> Vec<u32> {
    let deploys = world.data.deploys.iter().rev();
    deploys.filter(|d| in_scan(d)).map(|d| d.id).collect()
}

/// Stops waiting for what a server will not do any more.
fn give_up(world: &mut World) {
    match &world.scans.busy {
        Some(Busy::Scanning { deploy, on }) => {
            let begun = world.scans.begun.get(deploy);
            let why = if is_gone(world, &on.server) {
                format!("{} before that was done.", lost(world, &on.server))
            } else if begun.is_some_and(|at| world.since(*at) >= LONGEST_SECS) {
                format!("it was not done within {} minutes.", LONGEST_SECS / 60)
            } else {
                return;
            };
            let deploy = *deploy;
            ended(world, deploy, String::new(), Err(why));
        }
        // No deploy waits for a server that is silent and not its own.
        Some(Busy::Clearing(on)) if !world.answers(&on.server) => world.scans.busy = None,
        Some(Busy::Clearing(_)) | None => {}
    }
}

/// Fails the deploys whose image only a server has that is gone.
fn give_up_images(world: &mut World) {
    for id in waiting(world) {
        let place = world.deploy(id).and_then(|deploy| place(world, deploy));
        if let Some(Place::Gone(server)) = place {
            let reason = format!(
                "{} before the image it had built was scanned, and no other server has that. Deploy again to build it anew.",
                lost(world, &server)
            );
            deploys::fail(world, id, reason);
        }
    }
}

/// Whether `server` is waited for no longer. While none answers all are:
/// there is no other to go on with.
fn is_gone(world: &World, server: &str) -> bool {
    world.seen.any() && world.data.is_out_of_sight(server)
}

/// What became of `server`, which is gone.
fn lost(world: &World, server: &str) -> String {
    match world.data.node(server) {
        Some(_) => format!("{server} stopped reporting"),
        None => format!("{server} was removed"),
    }
}

/// Where the image of a deploy is scanned.
enum Place {
    On(String),
    /// Nowhere before this server, which has the image, answers; or before any
    /// does.
    Waits(Option<String>),
    /// Nowhere: this server alone has the image, and is gone.
    Gone(String),
}

/// An image Havn built is scanned where it was built: only that server is
/// sure to have it. Any other is scanned where the app would run, which needs
/// it next.
fn place(world: &World, deploy: &Deploy) -> Option<Place> {
    let image = world.image_of(&deploy.app, deploy.release)?;
    let Some(server) = builds::built_on(world, &image) else {
        let server = builds::builder(world, world.data.app(&deploy.app)?);
        let answers = server.filter(|server| world.answers(server));
        return Some(answers.map_or(Place::Waits(None), Place::On));
    };
    Some(if world.answers(&server) {
        Place::On(server)
    } else if is_gone(world, &server) {
        Place::Gone(server)
    } else {
        Place::Waits(Some(server))
    })
}

/// What the image of deploy `id` waits for before it is scanned, if that is
/// more than the next tick.
fn held_up(world: &World, id: u32) -> Option<String> {
    if world.scans.is_scanning(id) {
        return None;
    }
    match (place(world, world.deploy(id)?)?, &world.scans.busy) {
        (Place::Waits(Some(server)), _) => Some(format!(
            "{server} built the image and does not answer. The scan begins once it does."
        )),
        (Place::Waits(None), _) => Some(SILENT.to_owned()),
        (_, Some(Busy::Scanning { .. })) => Some(IN_LINE.to_owned()),
        (_, Some(Busy::Clearing(_)) | None) => None,
    }
}

/// Has what an earlier scan left on a server removed, and then the image of
/// the first of the deploys `waiting` scanned whose server answers.
fn hand_out(world: &mut World, waiting: &[u32]) {
    if let Some(server) = to_clear(world) {
        let job = Job::Clear {
            server: server.clone(),
        };
        world.scans.busy = Some(Busy::Clearing(world.reached(&server)));
        return world.scans.jobs.push(job);
    }
    for &id in waiting {
        let place = world.deploy(id).and_then(|deploy| place(world, deploy));
        if let Some(Place::On(server)) = place
            && let Some(order) = order(world, id, server.clone())
        {
            let (on, now) = (world.reached(&server), world.now());
            world.scans.cleared.remove(&server);
            world.scans.busy = Some(Busy::Scanning { deploy: id, on });
            world.scans.begun.entry(id).or_insert(now);
            return world.scans.jobs.push(Job::Scan(Box::new(order)));
        }
    }
}

/// A server that answers and may have the container of an earlier scan.
fn to_clear(world: &World) -> Option<String> {
    let State { cleared, stuck, .. } = &world.scans;
    let lately = |at: &Timestamp| world.since(*at) < TRY_AGAIN_SECS;
    let nodes = world.data.cluster.nodes.iter().map(|node| &node.name);
    let mut there = nodes.filter(|name| world.answers(name) && !cleared.contains(*name));
    let next = there.find(|name| !stuck.get(*name).is_some_and(lately));
    next.cloned()
}

fn order(world: &World, id: u32, server: String) -> Option<Order> {
    let deploy = world.deploy(id)?;
    let image = world.image_of(&deploy.app, deploy.release)?;
    let built = world.builds.built(&image).into_iter();
    let ids = built.flat_map(|built| &built.ids);
    let releases = world.data.apps.iter().flat_map(|app| &app.releases);
    let known = releases.filter_map(|release| release.scan.as_ref());
    let known = known.filter(|scan| !scan.image.is_empty() && scan.is_fresh(world.now()));
    Some(Order {
        deploy: id,
        server,
        built: ids.map(ToString::to_string).collect(),
        auth: crate::system::pull_auth(world, &image),
        known: known.map(|scan| scan.image.clone()).collect(),
        installation: world.installation.clone(),
        image,
    })
}

/// Takes in what a job learnt. News of a deploy that was called off or ended
/// meanwhile changes nothing.
fn settle(world: &mut World, news: News) {
    if is_cut_off(world, &news) {
        // This tick hands it out again, if its server answers.
        world.scans.busy = None;
        return;
    }
    match news {
        News::Line { deploy, text } => {
            if scans_now(world, deploy) {
                deploys::log(world, deploy, StepKind::Scan, &text, false);
            }
        }
        News::Pinned { deploy, image } => {
            if scans_now(world, deploy) {
                deploys::pinned(world, deploy, image);
            }
        }
        News::NotPulled { deploy, reason } => {
            if scans_now(world, deploy) {
                world.scans.busy = None;
                deploys::fail(world, deploy, reason);
            }
        }
        News::Known { deploy, exact } => {
            if scans_now(world, deploy) {
                known(world, deploy, &exact);
            }
        }
        News::Scanned {
            deploy,
            exact,
            found,
        } => {
            if scans_now(world, deploy) {
                ended(world, deploy, exact, found);
            }
        }
        News::Cleared { server, failure } => {
            let busy = &mut world.scans.busy;
            busy.take_if(|busy| matches!(busy, Busy::Clearing(on) if on.server == server));
            if let Some(why) = failure {
                tracing::warn!(%server, %why, "the container of a scan could not be removed");
                let now = world.now();
                world.scans.stuck.insert(server, now);
            } else {
                world.scans.stuck.remove(&server);
                world.scans.cleared.insert(server);
            }
        }
    }
}

/// Whether `news` is that what is under way failed, and only because its
/// server was lost.
fn is_cut_off(world: &World, news: &News) -> bool {
    let on = match (news, &world.scans.busy) {
        (
            News::NotPulled { deploy: of, .. }
            | News::Scanned {
                deploy: of,
                found: Err(_),
                ..
            },
            Some(Busy::Scanning { deploy, on, .. }),
        ) if of == deploy => on,
        (
            News::Cleared {
                server,
                failure: Some(_),
            },
            Some(Busy::Clearing(on)),
        ) if *server == on.server => on,
        _ => return false,
    };
    world.is_cut_off(on)
}

/// Exactly the image of deploy `id` was scanned a short while ago. If that
/// has just become too long ago, the next tick has it scanned after all.
fn known(world: &mut World, id: u32, exact: &str) {
    world.scans.busy = None;
    let Some((app, release)) = world.data.fresh_scan(exact) else {
        return;
    };
    let line = scanned_before(app, release.version);
    if let Some(scan) = release.scan.clone() {
        deploys::log(world, id, StepKind::Scan, &line, false);
        judge(world, id, scan);
    }
}

/// The scan of the image of deploy `id`, which is exactly `image`, is over.
fn ended(world: &mut World, id: u32, image: String, result: Result<Found, String>) {
    world.scans.busy = None;
    let scan = Scan {
        image,
        at: world.now(),
        result,
    };
    judge(world, id, scan);
}

/// Keeps `scan` with the release of deploy `id`, which carries on or is
/// stopped by the rules that are on now.
fn judge(world: &mut World, id: u32, scan: Scan) {
    let lines = scan.lines(&world.data.system);
    for (line, is_error) in lines {
        deploys::log(world, id, StepKind::Scan, &line, is_error);
    }
    let stops = scan.stops(&world.data.system);
    let release = world.deploy(id).map(|d| (d.app.clone(), d.release));
    if let Some((app, version)) = release
        && let Some(release) = world.release_mut(&app, version)
    {
        release.scan = Some(scan);
    }
    match stops {
        Some(reason) => deploys::fail(world, id, reason),
        None => deploys::finish(world, id, StepKind::Scan),
    }
}

/// Lets go of the findings of the releases `versions` of `app`, but for the
/// live one. How many there were stays.
pub(crate) fn drop_findings(world: &mut World, app: &str, versions: &[u32]) {
    let Ok(app) = world.app_mut(app) else {
        return;
    };
    let live = app.live;
    let old = (app.releases.iter_mut())
        .filter(|release| versions.contains(&release.version) && Some(release.version) != live);
    for scan in old.filter_map(|release| release.scan.as_mut()) {
        if let Ok(found) = &mut scan.result {
            found.worst.clear();
        }
    }
}

/// Whether what a job says of deploy `id` still counts.
fn scans_now(world: &World, id: u32) -> bool {
    world.scans.is_scanning(id) && world.deploy(id).is_some_and(in_scan)
}

fn in_scan(deploy: &Deploy) -> bool {
    deploy.state == DeployState::Running
        && deploy
            .step(StepKind::Scan)
            .is_some_and(|step| step.progress == StepProgress::Running)
}
