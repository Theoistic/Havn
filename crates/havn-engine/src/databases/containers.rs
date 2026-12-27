//! A database's containers, and the requests that go to them.
//!
//! Every request to the runtime carries a ticket that says who asked and
//! what for; its report comes back on a later tick and is handed to that
//! purpose here. Between operations each database is looked at now and
//! then: whether it answers (and if it does not, its container is made to
//! run again), how much disk it takes, which extensions it has.
//!
//! Which version a container runs and which volume its data is on is
//! decided in one place, [`place`], and written on the container. One that
//! says something else than Havn has reason to expect is not touched: the
//! record is older than it then ([`upgrades::found_at`]).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use havn_runtime_api::{ContainerSpec, ImageRef, Mount, MountSource, Resources, RestartPolicy};
use havn_services::{BACKUPS, Exec, Instance, Output};
use havn_types::{ByteSize, ContainerId, Timestamp};
use havn_ui_contract::data::databases::{Database, Kind, Way, Work};

use super::passwords::{self, credentials};
use super::{backups, console, plugin, steps, upgrades};
use crate::ops::Op;
use crate::services::{Action, Done, Failure, File, PLACE_LABEL, Report, SERVICE_LABEL, ServiceOp};
use crate::world::World;

/// Seconds between two looks at whether a database answers.
const PROBE_SECS: i64 = 10;
/// Seconds between two measurements of its disk and extensions.
const MEASURE_SECS: i64 = 60;

// How long Havn waits for a command before it counts as stuck. One that
// never ended would keep its database busy until Havn restarts.
const PROBE_LIMIT: Duration = Duration::from_secs(10);
pub(super) const SHORT_LIMIT: Duration = Duration::from_secs(60);
/// For a dump or a restore. A large database takes hours, and one given up
/// too early goes on behind Havn's back; but the next night's has to start.
pub(super) const COPY_LIMIT: Duration = Duration::from_secs(12 * 3_600);

/// Which container of a database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// The database itself.
    Own,
    /// The database itself, where no app can reach it: nothing but Havn's
    /// own commands can write to it.
    Alone,
    /// A server of the version it is upgraded to, beside it.
    Next,
    /// A throwaway copy a restore is tested in.
    Throwaway,
}

/// What a request to the runtime was for.
#[derive(Clone, Debug)]
pub(crate) struct Ticket {
    database: String,
    /// The server that is to answer.
    server: String,
    purpose: Purpose,
}

#[derive(Clone, Debug)]
pub(crate) enum Purpose {
    /// The current step of the database's operation.
    Step,
    /// Whether it answers.
    Probe,
    /// How much disk it takes.
    Measure,
    Extensions,
    /// A query from the console.
    Query(console::Asked),
    Nightly {
        backup: u32,
    },
    /// The removal of the files from before an upgrade.
    OldFiles {
        volume: String,
    },
    /// The end of an old password's grace.
    DropOld,
    /// Its container goes and its data stays, because its server is removed.
    LetGo,
    /// Housekeeping nobody waits for.
    Chore,
}

/// When a database was last looked at.
#[derive(Clone, Debug, Default)]
pub(crate) struct Watch {
    probed: Option<Timestamp>,
    measured: Option<Timestamp>,
    probing: bool,
    /// The runtime container that answered last.
    pub(super) container: Option<ContainerId>,
    /// An old password is being ended.
    pub(super) dropping: bool,
    /// Its container is to go because its server is removed, and whether it
    /// has gone.
    let_go: Option<bool>,
}

impl super::Keep {
    /// Whether the container of `name` is to go, or gone, with its server.
    pub(super) fn is_let_go(&self, name: &str) -> bool {
        let watch = self.watched.get(name);
        watch.is_some_and(|watch| watch.let_go.is_some())
    }
}

impl Watch {
    /// The server's clock was ahead: it is looked at again now.
    pub(super) fn clock_set_back(&mut self) {
        self.probed = None;
        self.measured = None;
    }
}

/// `db:pg-shop`: the key its container carries in [`SERVICE_LABEL`].
fn key(name: &str, target: Target) -> String {
    match target {
        Target::Own | Target::Alone => format!("db:{name}"),
        Target::Next => format!("db:{name}:next"),
        Target::Throwaway => format!("db:{name}:test"),
    }
}

/// The container's name. No name of a database has a `_` in it, so none can
/// be taken for the next one of another.
pub(super) fn runtime_name(name: &str, target: Target) -> String {
    match target {
        Target::Own | Target::Alone => format!("havn-db-{name}"),
        Target::Next => format!("havn-db-{name}_next"),
        Target::Throwaway => format!("havn-db-{name}-test"),
    }
}

/// What a container of a database runs, and where its data is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Place {
    pub version: String,
    pub volume: String,
}

impl Place {
    /// What the container of `target` of a database of `kind` says of it.
    fn label(&self, kind: Kind, target: Target) -> String {
        let image = plugin(kind).image(&self.version);
        let apart = if target == Target::Alone {
            ", apart"
        } else {
            ""
        };
        format!("{image} on the volume {}{apart}", self.volume)
    }

    /// Reads such a label, if it is one of a database of `kind`.
    pub(super) fn read(label: &str, kind: Kind) -> Option<Self> {
        let (image, volume) = label.split_once(" on the volume ")?;
        let version = image.strip_prefix(&plugin(kind).image(""))?;
        Some(Self {
            version: version.to_owned(),
            volume: volume.trim_end_matches(", apart").to_owned(),
        })
    }
}

/// Where the record has `database`.
pub(super) fn on_record(world: &World, database: &Database) -> Place {
    Place {
        version: database.version.clone(),
        volume: upgrades::volume_of(world, &database.name),
    }
}

/// Whether an upgrade of `database` copies its data into new files.
fn is_copied(database: &Database) -> bool {
    matches!(
        database.work(),
        Some(Work::Upgrading { way: Way::Copy, .. })
    )
}

/// Where the server is that `database` is upgraded to.
fn beside(world: &World, database: &Database) -> Option<Place> {
    let progress = world.databases.progress.get(&database.name)?;
    Some(Place {
        version: database.work()?.new_version()?.to_owned(),
        volume: progress.volume()?.to_owned(),
    })
}

/// Where `database` is once it is upgraded: on the files of the server beside
/// it, or on its own.
fn upgraded(world: &World, database: &Database) -> Option<Place> {
    let Some(Work::Upgrading { way, .. }) = database.work() else {
        return None;
    };
    let mut place = beside(world, database)?;
    if *way != Way::Copy {
        place.volume = upgrades::volume_of(world, &database.name);
    }
    Some(place)
}

/// Where `target` of `database` is to be.
fn place(world: &World, database: &Database, target: Target) -> Option<Place> {
    let progress = world.databases.progress.get(&database.name);
    match target {
        Target::Next => beside(world, database),
        Target::Own | Target::Alone if progress.is_some_and(steps::Progress::has_taken_place) => {
            upgraded(world, database)
        }
        Target::Own | Target::Alone => Some(on_record(world, database)),
        Target::Throwaway => {
            // A copy of a backup runs what the backup was taken on.
            let backup = progress.and_then(steps::Progress::backup);
            let backup = database.backups.iter().find(|b| Some(b.id) == backup);
            let version = backup.map_or(database.version.as_str(), |b| database.version_of(b));
            Some(Place {
                version: version.to_owned(),
                volume: runtime_name(&database.name, target),
            })
        }
    }
}

/// What the container of `database` itself may say of its place, as far as
/// what is written down goes. Anything else came after that was written.
fn expected(world: &World, database: &Database) -> Vec<String> {
    let kind = database.kind;
    let progress = world.databases.progress.get(&database.name);
    let taken_place = progress.is_some_and(steps::Progress::has_taken_place);
    let left_place = progress.is_some_and(steps::Progress::has_left_place);
    let old = on_record(world, database);
    let mut places = vec![old.label(kind, Target::Alone)];
    // The new version takes the place of one that was made apart. If the old
    // one is back among the apps, the upgrade was taken back, and they have
    // written to it since.
    if !is_copied(database) || !taken_place {
        places.push(old.label(kind, Target::Own));
    }
    if (taken_place || left_place)
        && let Some(new) = upgraded(world, database)
    {
        places.extend([Target::Own, Target::Alone].map(|target| new.label(kind, target)));
    }
    places
}

/// Whether `database` has yet to get a container.
fn is_being_made(database: &Database) -> bool {
    matches!(
        database.work(),
        Some(Work::Creating { .. } | Work::RestoringFrom { .. })
    )
}

/// What the container that `action` is for may say of its place. Empty where
/// that does not matter: any but the database's own holds nothing that is
/// not somewhere else too.
fn places(world: &World, name: &str, target: Target, action: &Action) -> Vec<String> {
    let database = world.data.databases.get(name);
    let own = matches!(target, Target::Own | Target::Alone);
    let Some(database) = database.filter(|_| own) else {
        return Vec::new();
    };
    match action {
        // A command is meant for one server.
        Action::Exec { .. } => place(world, database, target)
            .map(|place| place.label(database.kind, target))
            .into_iter()
            .collect(),
        // What is there before it is made is from a deleted one of its name,
        // whose server was gone then. It makes room.
        Action::Ensure { .. } if is_being_made(database) => Vec::new(),
        Action::Ensure { .. } => expected(world, database),
        _ => Vec::new(),
    }
}

/// Writes down a request for the runtime and returns its ticket.
pub(crate) fn ask(
    world: &mut World,
    name: &str,
    target: Target,
    purpose: Purpose,
    action: Action,
) -> u64 {
    world.databases.next_ticket += 1;
    let ticket = world.databases.next_ticket;
    let database = world.data.databases.get(name);
    let server = match (&action, database) {
        (Action::Copy { .. } | Action::Discard { .. } | Action::WriteDown, _) | (_, None) => {
            &world.setting.node
        }
        (_, Some(database)) => &database.node,
    };
    let server = server.clone();
    world.databases.tickets.insert(
        ticket,
        Ticket {
            database: name.to_owned(),
            server: server.clone(),
            purpose,
        },
    );
    let goes_by_the_record = goes_by_the_record(world, name, target, &action);
    let op = Op::Service(ServiceOp {
        key: key(name, target),
        ticket,
        places: places(world, name, target, &action),
        action,
    });
    if goes_by_the_record {
        world.op_once_saved(&server, op);
    } else {
        world.op(&server, op);
    }
    ticket
}

/// Whether `action` may only go out once the state is on disk. An upgrade
/// that has made the database's own container again is taken on or back after
/// a crash by what is written there, and files that are deleted are gone for
/// good. What starts the old version again does not wait: a disk that is
/// full may be why the upgrade is taken back.
fn goes_by_the_record(world: &World, name: &str, target: Target, action: &Action) -> bool {
    let work = world.data.databases.get(name).and_then(Database::work);
    let progress = world.databases.progress.get(name);
    match action {
        Action::DestroyVolume { .. } | Action::WriteDown => true,
        Action::Destroy { volume: Some(_) } => target == Target::Next,
        Action::Ensure { replace: true, .. } => {
            matches!(target, Target::Own | Target::Alone)
                && matches!(work, Some(Work::Upgrading { .. }))
                && !progress.is_some_and(steps::Progress::goes_back)
        }
        _ => false,
    }
}

/// The container `name` runs in. `None` when its secrets cannot be opened.
fn spec(world: &World, name: &str, target: Target) -> Option<(ContainerSpec, Vec<PathBuf>)> {
    let database = world.data.databases.get(name)?;
    let place = place(world, database, target)?;
    let label = place.label(database.kind, target);
    let Place { version, volume } = place;
    let credentials = credentials(world, name)?;
    let plugin = plugin(database.kind);
    let instance = Instance {
        version: &version,
        credentials: &credentials,
    };
    let image = ImageRef::parse(&plugin.image(&version)).ok()?;
    let mut spec = ContainerSpec::new(runtime_name(name, target), image);
    match target {
        Target::Own => {
            let host = Some(database.host());
            spec.networks.insert(format!("havn-db-{name}"), host);
        }
        // One that no app is on. With none at all Docker would put it on the
        // one that every container without a network shares.
        Target::Alone | Target::Next => {
            let apart = runtime_name(name, Target::Next);
            spec.networks.insert(apart, None);
        }
        Target::Throwaway => {}
    }
    spec.env = plugin.env(instance);
    spec.command = plugin.command(instance);
    spec.labels = BTreeMap::from([
        (SERVICE_LABEL.to_owned(), key(name, target)),
        (PLACE_LABEL.to_owned(), label),
        ("havn.database".to_owned(), name.to_owned()),
    ]);
    spec.mounts = vec![Mount {
        source: MountSource::Volume(volume),
        target: plugin.data_dir(&version).to_owned(),
        read_only: false,
    }];
    let mut dirs = Vec::new();
    // On another server there is no folder to mount: what is written there
    // is carried here.
    let dir = backups::dir_of(world, name).filter(|_| database.node == world.setting.node);
    if let Some(dir) = dir {
        spec.mounts.push(Mount {
            source: MountSource::HostPath(dir.display().to_string()),
            target: BACKUPS.to_owned(),
            // What only takes a backup in may read them, never change them.
            read_only: matches!(target, Target::Throwaway | Target::Next),
        });
        if target == Target::Alone && is_copied(database) {
            dirs.push(dir.join(upgrades::HANDED_OVER_DIR));
        }
        dirs.push(dir);
    }
    spec.resources = Resources {
        memory: Some(match target {
            Target::Next => database.memory_beside(),
            Target::Own | Target::Alone | Target::Throwaway => database.memory,
        }),
        cpu: None,
        pids: None,
    };
    spec.restart = match target {
        Target::Own | Target::Alone => RestartPolicy::Always,
        Target::Next | Target::Throwaway => RestartPolicy::Never,
    };
    Some((spec, dirs))
}

/// Asks for the container to run, made again if `replace`: that is how a
/// changed limit takes effect. `None` when its secrets cannot be opened.
pub(crate) fn ensure(
    world: &mut World,
    name: &str,
    target: Target,
    replace: bool,
    purpose: Purpose,
) -> Option<u64> {
    let (spec, dirs) = spec(world, name, target)?;
    Some(ask(
        world,
        name,
        target,
        purpose,
        Action::Ensure {
            spec: Box::new(spec),
            replace,
            dirs,
        },
    ))
}

/// Asks for `exec` to run in the container, about `files` if it is about any,
/// and to be given up after `limit`.
pub(crate) fn run(
    world: &mut World,
    name: &str,
    target: Target,
    exec: Exec,
    limit: Duration,
    files: Vec<File>,
    purpose: Purpose,
) -> u64 {
    ask(
        world,
        name,
        target,
        purpose,
        Action::Exec {
            command: exec.command,
            env: exec.env,
            files,
            limit,
        },
    )
}

/// Removes the database's container and its volume, with what is on it.
pub(crate) fn destroy(world: &mut World, name: &str) {
    destroy_target(world, name, Target::Own);
}

pub(crate) fn destroy_target(world: &mut World, name: &str, target: Target) {
    remove(world, name, target, true, Purpose::Chore);
}

/// Asks for the container to be removed, and with `files` its volume too.
pub(crate) fn remove(
    world: &mut World,
    name: &str,
    target: Target,
    files: bool,
    purpose: Purpose,
) -> u64 {
    let database = world.data.databases.get(name).filter(|_| files);
    let place = database.and_then(|database| place(world, database, target));
    let volume = place.map(|place| place.volume);
    ask(world, name, target, purpose, Action::Destroy { volume })
}

/// Takes away the containers of the databases on `server`, which is being
/// removed, and leaves their data there. Answers whether all are gone.
pub(crate) fn let_go(world: &mut World, server: &str) -> bool {
    let there = world.data.databases.list.iter();
    let there = there.filter(|database| database.node == server);
    let there: Vec<_> = there
        .map(|database| (database.name.clone(), database.operation.is_some()))
        .collect();
    let mut all_gone = true;
    for (name, is_busy) in there {
        let watch = world.databases.watched.entry(name.clone()).or_default();
        all_gone &= watch.let_go == Some(true);
        // What is under way ends first.
        if watch.let_go.is_none() && !is_busy {
            watch.let_go = Some(false);
            let action = Action::Destroy { volume: None };
            ask(world, &name, Target::Own, Purpose::LetGo, action);
        }
    }
    all_gone
}

/// `server` stays, or is gone: its databases are looked after as before, and
/// run again if they were let go.
pub(crate) fn keep(world: &mut World, server: &str) {
    let there = world.data.databases.list.iter();
    for database in there.filter(|database| database.node == server) {
        if world.databases.is_let_go(&database.name) {
            world.databases.watched.remove(&database.name);
        }
    }
}

/// `server` was taken out, so nothing asked of it is answered any more: that
/// is what whoever waits for an answer is told.
pub(crate) fn server_removed(world: &mut World, server: &str) {
    let tickets = &world.databases.tickets;
    let there = tickets.iter().filter(|(_, ticket)| ticket.server == server);
    let open: Vec<u64> = there.map(|(number, _)| *number).collect();
    for ticket in open {
        let outcome = Err(Failure::Broke("its server was removed".to_owned()));
        heard(world, &Report { ticket, outcome });
    }
    // What that led to asks for something there again, which is not done.
    let tickets = &mut world.databases.tickets;
    tickets.retain(|_, ticket| ticket.server != server);
    let databases = world.data.databases.list.iter();
    for database in databases.filter(|database| database.node == server) {
        world.databases.watched.remove(&database.name);
    }
}

/// The command `make` gives for the database `name`, with its secrets.
pub(crate) fn command(
    world: &World,
    name: &str,
    make: impl FnOnce(&dyn havn_services::ServicePlugin, Instance<'_>) -> Option<Exec>,
) -> Option<Exec> {
    command_in(world, name, Target::Own, make)
}

/// The same for the container `target` of the database.
pub(crate) fn command_in(
    world: &World,
    name: &str,
    target: Target,
    make: impl FnOnce(&dyn havn_services::ServicePlugin, Instance<'_>) -> Option<Exec>,
) -> Option<Exec> {
    let database = world.data.databases.get(name)?;
    let place = place(world, database, target)?;
    let credentials = credentials(world, name)?;
    let plugin = plugin(database.kind);
    make(
        &*plugin,
        Instance {
            version: &place.version,
            credentials: &credentials,
        },
    )
}

/// What a command in a container of `name` came to, or why it did not do
/// what it was asked.
pub(crate) fn checked<'a>(
    world: &World,
    name: &str,
    outcome: &'a Result<Done, Failure>,
) -> Result<&'a Done, String> {
    match outcome {
        Ok(done) if worked(world, name, done) => Ok(done),
        Ok(done) => Err(output(done).complaint()),
        Err(failure) => Err(failure.words()),
    }
}

/// Whether a command of `name`'s kind did what it was asked.
fn worked(world: &World, name: &str, done: &Done) -> bool {
    world
        .data
        .databases
        .get(name)
        .is_some_and(|database| plugin(database.kind).worked(&output(done)))
}

pub(crate) fn output(done: &Done) -> Output<'_> {
    Output {
        code: done.code,
        stdout: &done.stdout,
        stderr: &done.stderr,
    }
}

/// A report from the runtime, handed to whoever asked.
pub(crate) fn heard(world: &mut World, report: &Report) {
    let Some(ticket) = world.databases.tickets.remove(&report.ticket) else {
        return;
    };
    let name = ticket.database;
    let outcome = &report.outcome;
    // An operation sees to its own container. Outside its steps, one that
    // began meanwhile may just be making it again.
    let is_step = matches!(ticket.purpose, Purpose::Step);
    if let Err(Failure::Elsewhere(label)) = outcome
        && let Ok(database) = super::find(world, &name)
        && (is_step || database.operation.is_none())
        && !expected(world, database).contains(label)
    {
        upgrades::found_at(world, &name, label);
        if is_step {
            return;
        }
    }
    match ticket.purpose {
        Purpose::Step => steps::heard(world, &name, report.ticket, outcome),
        Purpose::Probe => {
            if let Some(watch) = world.databases.watched.get_mut(&name) {
                watch.probing = false;
                if let Ok(done) = outcome {
                    watch.container.clone_from(&done.container);
                }
            }
            let answers = checked(world, &name, outcome).is_ok();
            // An operation that began meanwhile sees to the container itself,
            // and may be making it again.
            let idle = super::find(world, &name).is_ok_and(|database| database.operation.is_none());
            if !answers && idle && !world.databases.is_let_go(&name) {
                // Gone, stopped or still starting: making sure it runs does
                // no harm in any case.
                ensure(world, &name, Target::Own, false, Purpose::Chore);
            }
        }
        Purpose::Measure => {
            if let Ok(done) = outcome
                && let Some(database) = world.data.databases.get(&name)
                && let Some(bytes) = plugin(database.kind).parse_disk_used(&output(done))
                && let Ok(database) = super::find_mut(world, &name)
            {
                database.used = ByteSize(bytes);
            }
        }
        Purpose::Extensions => {
            if let Ok(done) = outcome
                && done.code == 0
            {
                keep_extensions(world, &name, done);
            }
        }
        Purpose::Query(asked) => console::answered(world, &name, asked, outcome),
        Purpose::Nightly { backup } => {
            let _ = backups::settle(world, &name, backup, outcome);
        }
        Purpose::OldFiles { volume } => upgrades::old_files_tried(world, &volume, outcome),
        Purpose::DropOld => {
            if let Some(watch) = world.databases.watched.get_mut(&name) {
                watch.dropping = false;
            }
            let ended = checked(world, &name, outcome).map(drop);
            if let Err(reason) = &ended {
                tracing::warn!(database = %name, %reason, "could not end the old password");
            }
            passwords::old_tried(world, &name, ended.is_ok());
        }
        Purpose::LetGo => {
            let watch = world.databases.watched.get_mut(&name);
            if let Some(watch) = watch.filter(|watch| watch.let_go.is_some()) {
                // One that did not go is asked again.
                let is_gone = outcome.is_ok() || *outcome == Err(Failure::Missing);
                watch.let_go = is_gone.then_some(true);
            }
        }
        Purpose::Chore => {
            if let Err(failure) = outcome
                && *failure != Failure::Missing
            {
                tracing::warn!(database = %name, reason = %failure.words(), "a database chore failed");
            }
        }
    }
}

/// Writes down the extensions that `done` listed.
pub(crate) fn keep_extensions(world: &mut World, name: &str, done: &Done) {
    if let Ok(database) = super::find_mut(world, name) {
        let lines = done.stdout.lines().map(str::trim);
        let named = lines.filter(|line| !line.is_empty());
        database.extensions = named.map(str::to_owned).collect();
    }
}

/// Looks at an idle database when it is time to.
pub(crate) fn watch(world: &mut World, name: &str) {
    let now = world.now();
    let watch = world
        .databases
        .watched
        .entry(name.to_owned())
        .or_default()
        .clone();
    let due =
        |last: Option<Timestamp>, every: i64| last.is_none_or(|last| world.since(last) >= every);
    let probe = !watch.probing && due(watch.probed, PROBE_SECS);
    let measure = due(watch.measured, MEASURE_SECS);
    if probe
        && let Some(exec) = command(world, name, |plugin, instance| Some(plugin.ready(instance)))
    {
        run(
            world,
            name,
            Target::Own,
            exec,
            PROBE_LIMIT,
            Vec::new(),
            Purpose::Probe,
        );
        if let Some(watch) = world.databases.watched.get_mut(name) {
            watch.probed = Some(now);
            watch.probing = true;
        }
    }
    if measure {
        if let Some(exec) = command(world, name, |plugin, instance| {
            Some(plugin.disk_used(instance))
        }) {
            run(
                world,
                name,
                Target::Own,
                exec,
                SHORT_LIMIT,
                Vec::new(),
                Purpose::Measure,
            );
        }
        if let Some(exec) = command(world, name, |plugin, instance| plugin.extensions(instance)) {
            run(
                world,
                name,
                Target::Own,
                exec,
                SHORT_LIMIT,
                Vec::new(),
                Purpose::Extensions,
            );
        }
        if let Some(watch) = world.databases.watched.get_mut(name) {
            watch.measured = Some(now);
        }
    }
}
