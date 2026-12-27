use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{StreamExt, TryStreamExt};
use havn_runtime_api::{
    ArchiveStream, BuildContext, BuildEvent, ContainerRuntime, EventKind, ExecEvent, ExecSpec,
    ListFilter, LogOpts, Mount, MountSource, Result, RuntimeError, labels,
};
use havn_types::{ContainerId, ContainerState, ImageId};

use crate::{Fixture, SUITE_LABEL};

mod files;

const STOP_GRACE: Duration = Duration::from_secs(1);

/// Runs every runtime check. Panics on the first expectation that fails.
pub async fn run_runtime_suite(runtime: Arc<dyn ContainerRuntime>, fixture: &Fixture) {
    let runtime = runtime.as_ref();
    remove_leftovers(runtime, fixture).await;
    let image = runtime
        .pull(&fixture.image, None)
        .await
        .expect("the fixture image can be pulled");

    lifecycle(runtime, fixture).await;
    unknown_container_is_not_found(runtime).await;
    duplicate_name_is_a_conflict(runtime, fixture).await;
    running_container_needs_force_to_remove(runtime, fixture).await;
    list_filters_by_state_and_label(runtime, fixture).await;
    events_report_start_and_exit(runtime, fixture).await;
    stats_flow_for_running_containers(runtime, fixture).await;
    capabilities_are_honest(runtime, fixture).await;
    exec_runs_a_command_in_a_running_container(runtime, fixture).await;
    a_command_takes_in_what_it_is_sent(runtime, fixture).await;
    a_build_ends_with_an_image_containers_can_be_made_from(runtime, fixture).await;
    an_archive_that_is_cut_off_builds_nothing(runtime, fixture).await;
    an_exported_image_can_be_taken_in_again(runtime, fixture).await;
    files::survive_the_way_out_and_in(runtime, fixture).await;
    an_entrypoint_runs_the_command_it_is_given(runtime, fixture).await;
    disk_usage_says_who_uses_what(runtime, fixture, &image).await;

    remove_leftovers(runtime, fixture).await;
}

/// Removes what an earlier, failed run of this fixture left behind.
async fn remove_leftovers(runtime: &dyn ContainerRuntime, fixture: &Fixture) {
    let filter = ListFilter {
        has_label: None,
        labels: BTreeMap::from([(SUITE_LABEL.to_owned(), fixture.prefix.clone())]),
        include_stopped: true,
    };
    let leftovers = runtime.list(&filter).await.expect("list containers");
    for container in leftovers {
        runtime
            .remove(&container.id, true)
            .await
            .expect("remove a leftover container");
    }
    // Only possible once no container mounts it; gone already is fine.
    let _ = runtime.remove_volume(&volume_name(fixture)).await;
}

fn volume_name(fixture: &Fixture) -> String {
    format!("{}-volume", fixture.prefix)
}

async fn state_of(runtime: &dyn ContainerRuntime, id: &ContainerId) -> ContainerState {
    runtime.inspect(id).await.expect("inspect").state
}

fn is_not_found<T>(result: &Result<T, RuntimeError>) -> bool {
    matches!(result, Err(RuntimeError::NotFound { .. }))
}

async fn lifecycle(runtime: &dyn ContainerRuntime, fixture: &Fixture) {
    let id = runtime
        .create(&fixture.container("lifecycle"))
        .await
        .expect("create");
    assert_eq!(state_of(runtime, &id).await, ContainerState::Created);

    runtime.start(&id).await.expect("start");
    assert_eq!(state_of(runtime, &id).await, ContainerState::Running);
    runtime
        .start(&id)
        .await
        .expect("starting a running container succeeds");

    runtime.stop(&id, STOP_GRACE).await.expect("stop");
    assert_eq!(state_of(runtime, &id).await, ContainerState::Exited);
    runtime
        .stop(&id, STOP_GRACE)
        .await
        .expect("stopping a stopped container succeeds");

    runtime
        .remove(&id, false)
        .await
        .expect("remove a stopped container");
    assert!(
        is_not_found(&runtime.inspect(&id).await),
        "a removed container is gone"
    );
}

async fn unknown_container_is_not_found(runtime: &dyn ContainerRuntime) {
    let id = ContainerId::new("havn-conformance-no-such-container");
    assert!(is_not_found(&runtime.inspect(&id).await), "inspect");
    assert!(is_not_found(&runtime.start(&id).await), "start");
    assert!(is_not_found(&runtime.stop(&id, STOP_GRACE).await), "stop");
    assert!(is_not_found(&runtime.remove(&id, true).await), "remove");
    assert!(
        is_not_found(&runtime.logs(&id, LogOpts::default()).await),
        "logs"
    );
    assert!(
        is_not_found(&runtime.copy_out(&id, "/tmp").await),
        "copy out"
    );
    let nothing = futures_util::stream::empty().boxed();
    let taken = runtime.copy_in(&id, "/", nothing).await;
    assert!(is_not_found(&taken), "copy in");
    assert!(is_not_found(&runtime.stats(&[id]).await), "stats");
    assert!(
        is_not_found(
            &runtime
                .remove_volume("havn-conformance-no-such-volume")
                .await
        ),
        "remove a volume"
    );
    let image = ImageId::new(format!("sha256:{}", "0".repeat(64)));
    assert!(
        is_not_found(&runtime.remove_image(&image).await),
        "remove an image"
    );
}

async fn duplicate_name_is_a_conflict(runtime: &dyn ContainerRuntime, fixture: &Fixture) {
    let spec = fixture.container("duplicate");
    let first = runtime.create(&spec).await.expect("create");
    assert!(
        matches!(runtime.create(&spec).await, Err(RuntimeError::Conflict(_))),
        "a second container with the same name is a conflict"
    );
    runtime.remove(&first, true).await.expect("remove");
}

async fn running_container_needs_force_to_remove(
    runtime: &dyn ContainerRuntime,
    fixture: &Fixture,
) {
    let id = runtime
        .create(&fixture.container("force"))
        .await
        .expect("create");
    runtime.start(&id).await.expect("start");

    assert!(
        matches!(
            runtime.remove(&id, false).await,
            Err(RuntimeError::Conflict(_))
        ),
        "removing a running container without force is a conflict"
    );
    runtime
        .remove(&id, true)
        .await
        .expect("remove a running container with force");
}

async fn list_filters_by_state_and_label(runtime: &dyn ContainerRuntime, fixture: &Fixture) {
    const ROLE: &str = "havn.conformance.role";
    let mut running = fixture.container("list-running");
    running.labels.insert(ROLE.to_owned(), "running".to_owned());
    let mut stopped = fixture.container("list-stopped");
    stopped.labels.insert(ROLE.to_owned(), "stopped".to_owned());

    let running_id = runtime.create(&running).await.expect("create");
    let stopped_id = runtime.create(&stopped).await.expect("create");
    runtime.start(&running_id).await.expect("start");

    let ids = |include_stopped: bool, role: Option<&str>, key: Option<&str>| {
        let mut labels = BTreeMap::from([(SUITE_LABEL.to_owned(), fixture.prefix.clone())]);
        if let Some(role) = role {
            labels.insert(ROLE.to_owned(), role.to_owned());
        }
        let filter = ListFilter {
            has_label: key.map(str::to_owned),
            labels,
            include_stopped,
        };
        async move {
            let mut ids: Vec<ContainerId> = runtime
                .list(&filter)
                .await
                .expect("list")
                .into_iter()
                .map(|container| container.id)
                .collect();
            ids.sort();
            ids
        }
    };
    let mut both = vec![running_id.clone(), stopped_id.clone()];
    both.sort();

    assert_eq!(
        ids(false, None, None).await,
        std::slice::from_ref(&running_id),
        "only running containers by default"
    );
    assert_eq!(ids(true, None, None).await, both, "stopped ones on request");
    assert_eq!(ids(true, None, Some(ROLE)).await, both, "any role value");
    assert!(
        ids(true, None, Some("havn.conformance.absent"))
            .await
            .is_empty()
    );
    assert_eq!(
        ids(true, Some("stopped"), None).await,
        std::slice::from_ref(&stopped_id),
        "every label in the filter must match"
    );

    runtime.remove(&running_id, true).await.expect("remove");
    runtime.remove(&stopped_id, true).await.expect("remove");
}

async fn events_report_start_and_exit(runtime: &dyn ContainerRuntime, fixture: &Fixture) {
    let mut events = runtime.events().await.expect("subscribe to events");

    let id = runtime
        .create(&fixture.container("events"))
        .await
        .expect("create");
    runtime.start(&id).await.expect("start");
    runtime.stop(&id, STOP_GRACE).await.expect("stop");

    let (mut started, mut died) = (false, false);
    fixture
        .within("start and exit events", async {
            while !(started && died) {
                let event = events
                    .next()
                    .await
                    .expect("the event stream stays open")
                    .expect("event");
                if event.container != id {
                    continue;
                }
                match event.kind {
                    EventKind::Started => started = true,
                    EventKind::Died { .. } => {
                        assert!(started, "a container starts before it dies");
                        died = true;
                    }
                    _ => {}
                }
            }
        })
        .await;

    runtime.remove(&id, true).await.expect("remove");
}

async fn stats_flow_for_running_containers(runtime: &dyn ContainerRuntime, fixture: &Fixture) {
    let id = runtime
        .create(&fixture.container("stats"))
        .await
        .expect("create");
    runtime.start(&id).await.expect("start");

    let mut stats = runtime
        .stats(std::slice::from_ref(&id))
        .await
        .expect("subscribe to stats");
    let (first, second) = fixture
        .within("two stats samples", async {
            let first = stats.next().await.expect("a sample").expect("sample");
            let second = stats.next().await.expect("a sample").expect("sample");
            (first, second)
        })
        .await;

    assert_eq!(first.container, id);
    assert_eq!(second.container, id);
    assert!(second.at >= first.at, "samples arrive in time order");
    assert!(
        second.cpu_usage_total >= first.cpu_usage_total,
        "cumulative counters never decrease"
    );

    drop(stats);
    runtime.remove(&id, true).await.expect("remove");
}

/// A capability flag that is off must mean `Unsupported`, not a surprise.
async fn capabilities_are_honest(runtime: &dyn ContainerRuntime, fixture: &Fixture) {
    let caps = runtime.caps();
    let id = runtime
        .create(&fixture.container("caps"))
        .await
        .expect("create");
    runtime.start(&id).await.expect("start");

    if !caps.exec {
        let exec = ExecSpec {
            command: vec!["true".to_owned()],
            ..ExecSpec::default()
        };
        assert!(
            matches!(
                runtime.exec(&id, exec).await,
                Err(RuntimeError::Unsupported(_))
            ),
            "exec is reported as unsupported when the capability is off"
        );
    }
    if !caps.build {
        let build = fixture.build("unsupported", archive(fixture));
        assert!(
            matches!(
                runtime.build(build).await,
                Err(RuntimeError::Unsupported(_))
            ),
            "build is reported as unsupported when the capability is off"
        );
    }

    runtime.remove(&id, true).await.expect("remove");
}

async fn a_build_ends_with_an_image_containers_can_be_made_from(
    runtime: &dyn ContainerRuntime,
    fixture: &Fixture,
) {
    if !runtime.caps().build {
        return;
    }
    // The engine has to fetch this one: nobody pulled it by its name.
    let files = archive_from("busybox:1.36-musl", fixture);
    let events = build_events(runtime, fixture, fixture.build("fetched", files)).await;
    let events = events.expect("the engine fetches the image a build begins with");
    if let Some(BuildEvent::Built(id)) = events.last() {
        runtime.remove_image(id).await.expect("remove the image");
    }
    let build = fixture.build("built", archive(fixture));
    let mut spec = fixture.container("built");
    spec.image = build.tag.clone();
    let events = build_events(runtime, fixture, build).await;
    let events = events.expect("the build succeeds");
    assert!(
        matches!(events.last(), Some(BuildEvent::Built(_))),
        "a build ends with the image it made: {events:?}"
    );
    let id = runtime.create(&spec).await;
    let id = id.expect("a container can be made from the built image");
    runtime.remove(&id, true).await.expect("remove");
}

async fn an_archive_that_is_cut_off_builds_nothing(
    runtime: &dyn ContainerRuntime,
    fixture: &Fixture,
) {
    if !runtime.caps().build {
        return;
    }
    let cut = futures_util::stream::iter([Err(std::io::Error::other("the disk went away"))]);
    let files = archive(fixture).take(1).chain(cut).boxed();
    let events = build_events(runtime, fixture, fixture.build("cut-off", files)).await;
    assert!(
        events.is_err(),
        "a build whose archive fails half-way fails: {events:?}"
    );
}

async fn an_exported_image_can_be_taken_in_again(
    runtime: &dyn ContainerRuntime,
    fixture: &Fixture,
) {
    if !runtime.caps().build {
        return;
    }
    let build = fixture.build("carried", archive(fixture));
    let name = build.tag.clone();
    let events = build_events(runtime, fixture, build)
        .await
        .expect("a build");
    let Some(BuildEvent::Built(id)) = events.last() else {
        panic!("a build ends with the image it made: {events:?}");
    };
    let archive = runtime.export_image(&name).await.expect("export");
    let archive: Vec<Vec<u8>> = archive.try_collect().await.expect("the whole image");
    runtime.remove_image(id).await.expect("remove the image");
    assert!(matches!(
        runtime.export_image(&name).await,
        Err(RuntimeError::NotFound { .. })
    ));

    let half = archive.iter().take(archive.len() / 2).cloned().map(Ok);
    let cut = half.chain([Err(std::io::Error::other("the line went away"))]);
    let cut = futures_util::stream::iter(cut.collect::<Vec<_>>()).boxed();
    let known = std::slice::from_ref(id);
    let taken = runtime.import_image(&name, known, cut).await;
    assert!(taken.is_err(), "half an image is none");

    let whole = || futures_util::stream::iter(archive.clone().into_iter().map(Ok)).boxed();
    let another = ImageId::new(format!("sha256:{}", "0".repeat(64)));
    let taken = runtime.import_image(&name, &[another], whole()).await;
    assert!(taken.is_err(), "it is not the image that was asked for");
    let elsewhere = fixture.build("elsewhere", self::archive(fixture)).tag;
    let taken = runtime.import_image(&elsewhere, known, whole()).await;
    assert!(taken.is_err(), "it has another name");
    for name in [&name, &elsewhere] {
        assert!(
            matches!(
                runtime.export_image(name).await,
                Err(RuntimeError::NotFound { .. })
            ),
            "nothing is taken in of what is refused"
        );
    }

    let taken = runtime.import_image(&name, known, whole()).await;
    let taken = taken.expect("import");
    let usage = runtime.disk_usage().await.expect("disk usage");
    assert!(usage.images.iter().any(|image| taken.contains(&image.id)));
    let mut spec = fixture.container("carried");
    spec.image = name;
    let container = runtime.create(&spec).await.expect("made from the image");
    runtime.remove(&container, true).await.expect("remove");
}

/// A build folder with a Dockerfile, in two pieces: the file, and the
/// blocks that end the archive. Each takes a moment, as from a slow Git: an
/// engine has begun to answer by then. The image is the fixture's own:
/// engines give two builds of the same thing one id.
fn archive(fixture: &Fixture) -> ArchiveStream {
    archive_from(fixture.image.as_str(), fixture)
}

/// The same, for an image that begins with `base`.
fn archive_from(base: &str, fixture: &Fixture) -> ArchiveStream {
    let dockerfile = format!("FROM {base}\nLABEL conformance={}\n", fixture.prefix);
    let mut header = tar::Header::new_ustar();
    header.set_size(dockerfile.len() as u64);
    header.set_mode(0o644);
    let mut tar = tar::Builder::new(Vec::new());
    tar.append_data(&mut header, "Dockerfile", dockerfile.as_bytes())
        .expect("a file can be put in an archive");
    let mut file = tar.into_inner().expect("the archive is written");
    let end = file.split_off(file.len() - 1024);
    futures_util::stream::iter([file, end])
        .then(async |piece| {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok(piece)
        })
        .boxed()
}

/// Everything a build said, or why it failed.
async fn build_events(
    runtime: &dyn ContainerRuntime,
    fixture: &Fixture,
    build: BuildContext,
) -> Result<Vec<BuildEvent>> {
    let events = async { runtime.build(build).await?.try_collect().await };
    fixture.within("a build", events).await
}

async fn exec_runs_a_command_in_a_running_container(
    runtime: &dyn ContainerRuntime,
    fixture: &Fixture,
) {
    if !runtime.caps().exec {
        return;
    }
    let id = runtime
        .create(&fixture.container("exec"))
        .await
        .expect("create");
    let echo = ExecSpec {
        command: vec!["sh".to_owned(), "-c".to_owned(), "echo hello".to_owned()],
        ..ExecSpec::default()
    };
    assert!(
        matches!(
            runtime.exec(&id, echo.clone()).await,
            Err(RuntimeError::Conflict(_))
        ),
        "nothing runs in a container that is not running"
    );
    runtime.start(&id).await.expect("start");

    let session = runtime.exec(&id, echo).await.expect("exec");
    let events: Vec<ExecEvent> = fixture
        .within(
            "the output of a command",
            session.output.collect::<Vec<_>>(),
        )
        .await
        .into_iter()
        .map(|event| event.expect("exec output"))
        .collect();
    let printed: Vec<u8> = events
        .iter()
        .filter_map(|event| match event {
            ExecEvent::Stdout(bytes) => Some(bytes.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(
        String::from_utf8_lossy(&printed).trim(),
        "hello",
        "the command's output arrives"
    );
    assert_eq!(
        events.last(),
        Some(&ExecEvent::Exited { code: 0 }),
        "the exit code comes last"
    );

    runtime.remove(&id, true).await.expect("remove");
}

/// The way an image gets into the container that scans it: one command writes
/// its input to a file and is never told that the input is over, and another
/// one sees all of the file meanwhile.
async fn a_command_takes_in_what_it_is_sent(runtime: &dyn ContainerRuntime, fixture: &Fixture) {
    if !runtime.caps().exec {
        return;
    }
    let id = runtime
        .create(&fixture.container("input"))
        .await
        .expect("create");
    runtime.start(&id).await.expect("start");
    let command = |line: &str| ExecSpec {
        command: ["sh", "-c", line].map(str::to_owned).to_vec(),
        ..ExecSpec::default()
    };

    let taking = runtime.exec(&id, command("cat > /tmp/taken")).await;
    let mut taking = taking.expect("exec");
    let piece = vec![7; 100_000];
    for _ in 0..20 {
        taking.input.write(&piece).await.expect("it takes it in");
    }
    let whole = (20 * piece.len()).to_string();
    let arrived = async {
        loop {
            let size = runtime.exec(&id, command("stat -c %s /tmp/taken")).await;
            let events: Vec<_> = size.expect("exec").output.collect().await;
            let printed = events.into_iter().filter_map(|event| match event {
                Ok(ExecEvent::Stdout(bytes)) => Some(bytes),
                _ => None,
            });
            let printed = printed.flatten().collect::<Vec<u8>>();
            if String::from_utf8_lossy(&printed).trim() == whole {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    fixture.within("all of the input", arrived).await;
    drop(taking);
    runtime.remove(&id, true).await.expect("remove");
}

/// The way every command a person wrote is run: the shell in the place of
/// the image's entrypoint, and the command as its argument.
async fn an_entrypoint_runs_the_command_it_is_given(
    runtime: &dyn ContainerRuntime,
    fixture: &Fixture,
) {
    let mut spec = fixture.container("entrypoint");
    // The mock plays the commands of one-off containers alone.
    spec.labels
        .insert(labels::ONCE.to_owned(), fixture.prefix.clone());
    spec.entrypoint = Some(vec!["/bin/sh".to_owned(), "-c".to_owned()]);
    spec.command = Some(vec!["echo one && exit 3".to_owned()]);
    let id = runtime.create(&spec).await.expect("create");
    runtime.start(&id).await.expect("start");
    let follow = LogOpts {
        follow: true,
        tail: None,
        since: None,
    };
    let log = runtime.logs(&id, follow).await.expect("logs");
    let written: Vec<String> = fixture
        .within("the end of the log", log.collect::<Vec<_>>())
        .await
        .into_iter()
        .map(|line| line.expect("a log line").line)
        .collect();
    assert_eq!(written, ["one"], "it is the command that ran");
    let ended = async {
        loop {
            let info = runtime.inspect(&id).await.expect("inspect");
            if info.state == ContainerState::Exited {
                return info.exit_code;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let code = fixture.within("the exit", ended).await;
    assert_eq!(code, Some(3), "the command's exit code is the container's");
    runtime.remove(&id, false).await.expect("remove");
}

async fn disk_usage_says_who_uses_what(
    runtime: &dyn ContainerRuntime,
    fixture: &Fixture,
    image: &ImageId,
) {
    let volume = volume_name(fixture);
    assert!(matches!(
        runtime.volume_labels(&volume).await,
        Err(RuntimeError::NotFound { .. })
    ));
    let mut spec = fixture.container("disk");
    let installation = (labels::INSTALLATION.to_owned(), fixture.prefix.clone());
    spec.labels.extend([installation.clone()]);
    spec.mounts.push(Mount {
        source: MountSource::Volume(volume.clone()),
        target: "/data".to_owned(),
        read_only: false,
    });
    let id = runtime.create(&spec).await.expect("create");
    // As when a new container of a process starts beside the old one.
    let mut beside = fixture.container("disk-beside");
    beside.mounts.clone_from(&spec.mounts);
    let beside = runtime.create(&beside).await.expect("create beside");

    let usage = runtime.disk_usage().await.expect("disk usage");
    let listed = usage
        .images
        .iter()
        .find(|candidate| candidate.id == *image)
        .expect("the fixture image is listed");
    assert!(listed.containers >= 1, "a stopped container uses its image");
    let container = usage
        .containers
        .iter()
        .find(|candidate| candidate.id == id)
        .expect("the container is listed");
    assert!(!container.running, "a created container does not run");
    let mounted = usage
        .volumes
        .iter()
        .find(|candidate| candidate.name == volume)
        .expect("a mounted volume is made and listed");
    assert_eq!(
        mounted.containers, 2,
        "one volume can be mounted in two containers"
    );
    // Nobody waits while the engine finds out, so it is said a little later.
    let is_measured = async || {
        let usage = runtime.disk_usage().await.expect("disk usage");
        let mut volumes = usage.volumes.iter();
        volumes.any(|candidate| candidate.name == volume && candidate.size.is_some())
    };
    let mut looks = 0;
    while !is_measured().await {
        looks += 1;
        assert!(looks < 240, "the size of a volume is known in the end");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let marked = BTreeMap::from([installation]);
    assert_eq!(mounted.labels, marked, "it is marked as its container is");
    let labels = runtime.volume_labels(&volume).await.expect("its labels");
    assert_eq!(labels, marked);

    assert!(
        matches!(
            runtime.remove_image(image).await,
            Err(RuntimeError::Conflict(_))
        ),
        "an image a container uses is not removed"
    );
    for container in [&beside, &id] {
        assert!(
            matches!(
                runtime.remove_volume(&volume).await,
                Err(RuntimeError::Conflict(_))
            ),
            "a volume a container mounts is not removed"
        );
        runtime.remove(container, true).await.expect("remove");
    }
    let usage = runtime.disk_usage().await.expect("disk usage");
    assert!(
        usage
            .volumes
            .iter()
            .any(|candidate| candidate.name == volume && candidate.containers == 0),
        "a volume outlives its container, unused"
    );
    runtime
        .remove_volume(&volume)
        .await
        .expect("remove an unused volume");
    assert!(
        is_not_found(&runtime.remove_volume(&volume).await),
        "a removed volume is gone"
    );
    runtime
        .prune_build_cache()
        .await
        .expect("emptying the build cache succeeds, even when it is empty");
}
