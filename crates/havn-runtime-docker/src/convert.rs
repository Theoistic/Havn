//! Docker's API types to Havn's and back. All of it is pure, so it is
//! tested here without an engine.

use std::collections::HashMap;
use std::time::Duration;

use bollard::auth::DockerCredentials;
use bollard::container::LogOutput;
use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum,
    ContainerStatsResponse, ContainerSummary, ContainerSummaryStateEnum, EventMessage,
    HealthConfig, HealthStatusEnum, HostConfig, ImageSummary, Mount, MountType, MountVolumeOptions,
    PortBinding, RestartPolicy, RestartPolicyNameEnum, SystemInfo, Volume,
};
use havn_runtime_api::{
    ContainerInfo, ContainerSpec, ContainerUsage, Event, EventKind, HealthCheck, ImageRef,
    ImageUsage, LogLine, LogSource, MountSource, Protocol, RegistryAuth, Resources, Result,
    RuntimeCaps, RuntimeError, RuntimeInfo, StatsSample, VolumeUsage, labels,
};
use havn_types::{
    ByteSize, ContainerId, ContainerState, HealthState, ImageId, MilliCpu, Timestamp,
};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::RUNTIME_NAME;

/// Docker counts CPU limits in billionths of a core, Havn in thousandths.
const NANO_CPUS_PER_MILLI: i64 = 1_000_000;

// ---------------------------------------------------------------- engine

pub(crate) fn caps(info: &SystemInfo) -> RuntimeCaps {
    let rootless = info
        .security_options
        .iter()
        .flatten()
        .any(|option| option.contains("rootless"));
    RuntimeCaps {
        web_endpoints: true,
        rootless,
        exec: true,
        build: true,
        ..RuntimeCaps::default()
    }
}

pub(crate) fn runtime_info(info: &SystemInfo) -> RuntimeInfo {
    let text = |value: &Option<String>| value.clone().unwrap_or_else(|| "unknown".to_owned());
    RuntimeInfo {
        engine: RUNTIME_NAME.to_owned(),
        engine_version: text(&info.server_version),
        os: text(&info.os_type),
        arch: text(&info.architecture),
        cpus: info.ncpu.and_then(|n| u32::try_from(n).ok()).unwrap_or(0),
        memory: ByteSize(positive(info.mem_total).unwrap_or(0)),
    }
}

/// The engine's current time in the form its events endpoint takes as
/// `since`: seconds and nanoseconds since the Unix epoch.
pub(crate) fn event_cursor(system_time: Option<&str>) -> Option<String> {
    let now = OffsetDateTime::parse(system_time?, &Rfc3339).ok()?;
    Some(format!("{}.{:09}", now.unix_timestamp(), now.nanosecond()))
}

pub(crate) fn credentials(auth: &RegistryAuth) -> DockerCredentials {
    DockerCredentials {
        username: Some(auth.username.clone()),
        password: Some(auth.password.clone()),
        ..DockerCredentials::default()
    }
}

/// The reference to pull. Without a tag or digest the engine would pull
/// every tag of the repository, so `latest` is made explicit, as the
/// Docker CLI does.
pub(crate) fn pull_reference(image: &ImageRef) -> String {
    let reference = image.as_str();
    let name = reference.rsplit('/').next().unwrap_or(reference);
    if name.contains(':') || name.contains('@') {
        reference.to_owned()
    } else {
        format!("{reference}:latest")
    }
}

// ---------------------------------------------------------------- create

/// `limits_swap`: whether the engine can limit swap. One without swap
/// accounting would only warn, but one on Windows refuses to be asked.
pub(crate) fn create_body(spec: &ContainerSpec, limits_swap: bool) -> ContainerCreateBody {
    let port_key = |port: &havn_runtime_api::PortBinding| {
        let protocol = match port.protocol {
            Protocol::Tcp => "tcp",
            Protocol::Udp => "udp",
        };
        format!("{}/{protocol}", port.container_port)
    };
    let published: HashMap<String, Option<Vec<PortBinding>>> = spec
        .ports
        .iter()
        .filter_map(|port| {
            let binding = PortBinding {
                host_ip: spec.web.then(|| "127.0.0.1".to_owned()),
                host_port: Some(port.host_port?.to_string()),
            };
            Some((port_key(port), Some(vec![binding])))
        })
        .collect();

    let memory = spec
        .resources
        .memory
        .and_then(|memory| i64::try_from(memory.bytes()).ok());

    ContainerCreateBody {
        networking_config: (!spec.networks.is_empty()).then(|| bollard::models::NetworkingConfig {
            endpoints_config: Some(
                spec.networks
                    .iter()
                    .map(|(name, alias)| {
                        (
                            name.clone(),
                            bollard::models::EndpointSettings {
                                aliases: alias.clone().map(|a| vec![a]),
                                ..Default::default()
                            },
                        )
                    })
                    .collect(),
            ),
        }),
        image: Some(spec.image.as_str().to_owned()),
        entrypoint: spec.entrypoint.clone(),
        cmd: spec.command.clone(),
        env: Some(
            spec.env
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect(),
        ),
        labels: Some(spec.labels.clone().into_iter().collect()),
        exposed_ports: Some(spec.ports.iter().map(port_key).collect()),
        healthcheck: spec.health_check.as_ref().map(health_config),
        host_config: Some(HostConfig {
            memory,
            // Memory and swap together: left out, Docker gives a container
            // as much swap again as its memory.
            memory_swap: memory.filter(|_| limits_swap),
            nano_cpus: spec
                .resources
                .cpu
                .map(|cpu| i64::from(cpu.0) * NANO_CPUS_PER_MILLI),
            pids_limit: spec.resources.pids.map(i64::from),
            restart_policy: Some(restart_policy(spec.restart)),
            mounts: Some(spec.mounts.iter().map(|one| mount(one, spec)).collect()),
            network_mode: spec.networks.keys().next().cloned(),
            port_bindings: Some(published),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    }
}

fn health_config(check: &HealthCheck) -> HealthConfig {
    let nanos = |duration: Duration| i64::try_from(duration.as_nanos()).ok();
    let mut test = vec!["CMD".to_owned()];
    test.extend(check.command.iter().cloned());
    HealthConfig {
        test: Some(test),
        interval: nanos(check.interval),
        timeout: nanos(check.timeout),
        retries: Some(i64::from(check.retries)),
        ..HealthConfig::default()
    }
}

fn restart_policy(policy: havn_runtime_api::RestartPolicy) -> RestartPolicy {
    use havn_runtime_api::RestartPolicy as Policy;
    let (name, retries) = match policy {
        Policy::Never => (RestartPolicyNameEnum::NO, None),
        Policy::Always => (RestartPolicyNameEnum::ALWAYS, None),
        Policy::OnFailure { max_retries } => (
            RestartPolicyNameEnum::ON_FAILURE,
            Some(i64::from(max_retries)),
        ),
    };
    RestartPolicy {
        name: Some(name),
        maximum_retry_count: retries,
    }
}

fn mount(mount: &havn_runtime_api::Mount, of: &ContainerSpec) -> Mount {
    let (kind, source) = match &mount.source {
        MountSource::Volume(name) => (MountType::VOLUME, name),
        MountSource::HostPath(path) => (MountType::BIND, path),
    };
    // What a volume is given if this makes it.
    let labels = (of.labels.get_key_value(labels::INSTALLATION))
        .filter(|_| kind == MountType::VOLUME)
        .map(|(label, id)| HashMap::from([(label.clone(), id.clone())]));
    Mount {
        typ: Some(kind),
        source: Some(source.clone()),
        target: Some(mount.target.clone()),
        read_only: Some(mount.read_only),
        volume_options: labels.map(|labels| MountVolumeOptions {
            labels: Some(labels),
            ..MountVolumeOptions::default()
        }),
        ..Mount::default()
    }
}

// ---------------------------------------------------------------- inspect

pub(crate) fn container_info(inspected: ContainerInspectResponse) -> Result<ContainerInfo> {
    let missing = |field: &str| {
        RuntimeError::engine(format!("the engine returned a container without `{field}`"))
    };
    let id = inspected.id.ok_or_else(|| missing("Id"))?;
    let config = inspected.config.ok_or_else(|| missing("Config"))?;
    let image = config.image.ok_or_else(|| missing("Config.Image"))?;
    let state = inspected.state.unwrap_or_default();
    let host = inspected.host_config.unwrap_or_default();

    let container_state = container_state(state.status);
    let endpoint = inspected
        .network_settings
        .and_then(|settings| settings.ports)
        .unwrap_or_default()
        .into_iter()
        .filter(|(key, _)| key.ends_with("/tcp"))
        .flat_map(|(_, bindings)| bindings.unwrap_or_default())
        .find_map(|binding| {
            if binding.host_ip.as_deref() != Some("127.0.0.1") {
                return None;
            }
            Some(std::net::SocketAddr::from((
                [127, 0, 0, 1],
                binding.host_port?.parse().ok()?,
            )))
        });
    Ok(ContainerInfo {
        endpoint,
        id: ContainerId::new(id),
        // The engine reports names with a leading slash.
        name: inspected
            .name
            .unwrap_or_default()
            .trim_start_matches('/')
            .to_owned(),
        image: ImageRef::parse(&image)?,
        state: container_state,
        health: health_state(state.health.and_then(|health| health.status)),
        labels: config.labels.unwrap_or_default().into_iter().collect(),
        resources: Resources {
            memory: positive(host.memory).map(ByteSize),
            cpu: positive(host.nano_cpus)
                .and_then(|nanos| u32::try_from(nanos / NANO_CPUS_PER_MILLI.unsigned_abs()).ok())
                .map(MilliCpu),
            pids: positive(host.pids_limit).and_then(|limit| u32::try_from(limit).ok()),
        },
        exit_code: match container_state {
            ContainerState::Exited | ContainerState::Dead => state.exit_code,
            _ => None,
        },
    })
}

/// Docker uses zero and negative numbers for "not set".
fn positive(value: Option<i64>) -> Option<u64> {
    value.and_then(|v| u64::try_from(v).ok()).filter(|v| *v > 0)
}

fn container_state(status: Option<ContainerStateStatusEnum>) -> ContainerState {
    use ContainerStateStatusEnum as Status;
    match status {
        Some(Status::CREATED) => ContainerState::Created,
        // A stopping container still runs until the engine says otherwise.
        Some(Status::RUNNING | Status::STOPPING) => ContainerState::Running,
        Some(Status::PAUSED) => ContainerState::Paused,
        Some(Status::RESTARTING) => ContainerState::Restarting,
        Some(Status::EXITED | Status::STOPPED | Status::REMOVING) => ContainerState::Exited,
        Some(Status::DEAD | Status::EMPTY) | None => ContainerState::Dead,
    }
}

fn health_state(status: Option<HealthStatusEnum>) -> HealthState {
    match status {
        Some(HealthStatusEnum::STARTING) => HealthState::Starting,
        Some(HealthStatusEnum::HEALTHY) => HealthState::Healthy,
        Some(HealthStatusEnum::UNHEALTHY) => HealthState::Unhealthy,
        Some(HealthStatusEnum::NONE | HealthStatusEnum::EMPTY) | None => HealthState::Unknown,
    }
}

// ---------------------------------------------------------------- stats

/// `None` for the empty reading the engine sends for a container that is
/// not running.
pub(crate) fn stats_sample(
    container: &ContainerId,
    stats: &ContainerStatsResponse,
) -> Option<StatsSample> {
    let read_ms = i64::try_from(stats.read?.unix_timestamp_nanos() / 1_000_000).ok()?;
    if read_ms <= 0 {
        return None;
    }

    let cpu = stats.cpu_stats.as_ref();
    let cpu_nanos = cpu.and_then(|cpu| cpu.cpu_usage.as_ref()?.total_usage);
    let throttled_nanos = cpu.and_then(|cpu| cpu.throttling_data.as_ref()?.throttled_time);

    let memory = stats.memory_stats.as_ref();
    let counter = |names: [&str; 2]| {
        let counters = memory?.stats.as_ref()?;
        names.iter().find_map(|name| counters.get(*name).copied())
    };
    // cgroup v2 names first, then cgroup v1.
    let cache = counter(["file", "cache"]).unwrap_or(0);
    let rss = counter(["anon", "rss"])
        .or_else(|| Some(memory?.usage?.saturating_sub(cache)))
        .unwrap_or(0);

    let (rx, tx) =
        stats
            .networks
            .iter()
            .flat_map(HashMap::values)
            .fold((0, 0), |(rx, tx), interface| {
                (
                    rx + interface.rx_bytes.unwrap_or(0),
                    tx + interface.tx_bytes.unwrap_or(0),
                )
            });

    let disk = |operation: &str| -> u64 {
        stats
            .blkio_stats
            .as_ref()
            .and_then(|blkio| blkio.io_service_bytes_recursive.as_ref())
            .into_iter()
            .flatten()
            .filter(|entry| {
                entry
                    .op
                    .as_deref()
                    .is_some_and(|op| op.eq_ignore_ascii_case(operation))
            })
            .filter_map(|entry| entry.value)
            .sum()
    };

    Some(StatsSample {
        container: container.clone(),
        at: Timestamp::from_millis(read_ms),
        cpu_usage_total: Duration::from_nanos(cpu_nanos.unwrap_or(0)),
        cpu_throttled_total: Duration::from_nanos(throttled_nanos.unwrap_or(0)),
        memory_rss: ByteSize(rss),
        memory_cache: ByteSize(cache),
        memory_limit: memory.and_then(|memory| memory.limit).map(ByteSize),
        network_rx_total: rx,
        network_tx_total: tx,
        disk_read_total: disk("read"),
        disk_write_total: disk("write"),
        pids: stats
            .pids_stats
            .as_ref()
            .and_then(|pids| pids.current)
            .and_then(|current| u32::try_from(current).ok())
            .unwrap_or(0),
    })
}

// ---------------------------------------------------------------- events and logs

/// `None` for the many container events Havn has no use for.
pub(crate) fn event(message: EventMessage) -> Option<Event> {
    let actor = message.actor?;
    let action = message.action?;
    let kind = match action.as_str() {
        "create" => EventKind::Created,
        "start" => EventKind::Started,
        "die" => EventKind::Died {
            exit_code: actor
                .attributes
                .as_ref()
                .and_then(|attributes| attributes.get("exitCode")?.parse().ok())
                .unwrap_or(-1),
        },
        "oom" => EventKind::OomKilled,
        "destroy" => EventKind::Removed,
        "health_status: healthy" => EventKind::HealthChanged(HealthState::Healthy),
        "health_status: unhealthy" => EventKind::HealthChanged(HealthState::Unhealthy),
        _ => return None,
    };
    Some(Event {
        at: Timestamp::from_millis(message.time_nano.unwrap_or(0) / 1_000_000),
        container: ContainerId::new(actor.id?),
        kind,
    })
}

/// One frame of log output as one line. The engine frames by write, which
/// is nearly always a line; a very long line can arrive in several frames.
pub(crate) fn log_line(output: LogOutput) -> Option<LogLine> {
    let (source, message) = match output {
        LogOutput::StdOut { message } | LogOutput::Console { message } => {
            (LogSource::Stdout, message)
        }
        LogOutput::StdErr { message } => (LogSource::Stderr, message),
        LogOutput::StdIn { .. } => return None,
    };
    Some(LogLine {
        at: None,
        source,
        line: String::from_utf8_lossy(&message)
            .trim_end_matches(['\r', '\n'])
            .to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use bollard::models::{
        ContainerBlkioStatEntry, ContainerBlkioStats, ContainerCpuStats, ContainerCpuUsage,
        ContainerMemoryStats, ContainerNetworkStats, EventActor,
    };
    use havn_runtime_api::PortBinding as Port;

    use super::*;

    fn image(reference: &str) -> ImageRef {
        ImageRef::parse(reference).unwrap()
    }

    #[test]
    fn an_untagged_reference_pulls_latest_only() {
        assert_eq!(pull_reference(&image("busybox")), "busybox:latest");
        assert_eq!(pull_reference(&image("busybox:1.36")), "busybox:1.36");
        assert_eq!(
            pull_reference(&image("localhost:5000/team/app")),
            "localhost:5000/team/app:latest",
            "a registry port is not a tag"
        );
        assert_eq!(pull_reference(&image("app@sha256:abc")), "app@sha256:abc");
    }

    #[test]
    fn a_spec_becomes_a_create_request() {
        let mut spec = ContainerSpec::new("shop-web", image("shop:1"));
        spec.env.insert("PORT".to_owned(), "8080".to_owned());
        spec.resources = Resources {
            memory: Some(ByteSize::mib(512)),
            cpu: Some(MilliCpu(1500)),
            pids: None,
        };
        spec.ports = vec![
            Port {
                container_port: 8080,
                host_port: Some(80),
                protocol: Protocol::Tcp,
            },
            Port {
                container_port: 9090,
                host_port: None,
                protocol: Protocol::Tcp,
            },
        ];

        spec.entrypoint = Some(vec!["/bin/sh".to_owned(), "-c".to_owned()]);
        spec.command = Some(vec!["bin/worker --all".to_owned()]);
        spec.mounts = vec![havn_runtime_api::Mount {
            source: MountSource::Volume("havn-vol-shop-data".to_owned()),
            target: "/data".to_owned(),
            read_only: false,
        }];

        let body = create_body(&spec, true);
        let host = body.host_config.unwrap();

        assert_eq!(body.image.as_deref(), Some("shop:1"));
        assert_eq!(body.entrypoint.unwrap(), ["/bin/sh", "-c"]);
        assert_eq!(body.cmd.unwrap(), ["bin/worker --all"]);
        let mounts = host.mounts.unwrap();
        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts[0].typ, Some(MountType::VOLUME));
        assert_eq!(mounts[0].source.as_deref(), Some("havn-vol-shop-data"));
        assert_eq!(mounts[0].target.as_deref(), Some("/data"));
        assert_eq!(body.env.unwrap(), ["PORT=8080"]);
        assert_eq!(host.memory, Some(512 * 1024 * 1024));
        assert_eq!(host.nano_cpus, Some(1_500_000_000));
        assert_eq!(body.exposed_ports.unwrap(), ["8080/tcp", "9090/tcp"]);
        let published = host.port_bindings.unwrap();
        assert_eq!(
            published.len(),
            1,
            "only ports with a host port are published"
        );
        assert!(published.contains_key("8080/tcp"));
    }

    #[test]
    fn a_memory_limit_leaves_no_swap_where_the_engine_can_limit_it() {
        let mut spec = ContainerSpec::new("shop-web", image("shop:1"));
        let swap = |spec: &ContainerSpec, limits_swap| {
            let host = create_body(spec, limits_swap).host_config.unwrap();
            host.memory_swap
        };
        assert_eq!(swap(&spec, true), None, "without a limit there is none");
        spec.resources.memory = Some(ByteSize::mib(512));
        assert_eq!(swap(&spec, true), Some(512 * 1024 * 1024));
        assert_eq!(swap(&spec, false), None);
    }

    #[test]
    fn stats_are_read_from_either_cgroup_version() {
        let reading = |memory_counters: [(&str, u64); 2]| ContainerStatsResponse {
            read: Some(OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap()),
            cpu_stats: Some(ContainerCpuStats {
                cpu_usage: Some(ContainerCpuUsage {
                    total_usage: Some(2_000_000_000),
                    ..ContainerCpuUsage::default()
                }),
                ..ContainerCpuStats::default()
            }),
            memory_stats: Some(ContainerMemoryStats {
                usage: Some(300),
                limit: Some(1000),
                stats: Some(
                    memory_counters
                        .into_iter()
                        .map(|(name, value)| (name.to_owned(), value))
                        .collect(),
                ),
                ..ContainerMemoryStats::default()
            }),
            networks: Some(HashMap::from([(
                "eth0".to_owned(),
                ContainerNetworkStats {
                    rx_bytes: Some(10),
                    tx_bytes: Some(20),
                    ..ContainerNetworkStats::default()
                },
            )])),
            blkio_stats: Some(ContainerBlkioStats {
                io_service_bytes_recursive: Some(vec![
                    ContainerBlkioStatEntry {
                        op: Some("Read".to_owned()),
                        value: Some(7),
                        ..ContainerBlkioStatEntry::default()
                    },
                    ContainerBlkioStatEntry {
                        op: Some("write".to_owned()),
                        value: Some(9),
                        ..ContainerBlkioStatEntry::default()
                    },
                ]),
                ..ContainerBlkioStats::default()
            }),
            ..ContainerStatsResponse::default()
        };
        let id = ContainerId::new("c1");

        for counters in [[("anon", 200), ("file", 50)], [("rss", 200), ("cache", 50)]] {
            let sample = stats_sample(&id, &reading(counters)).unwrap();
            assert_eq!(sample.at, Timestamp::from_millis(1_800_000_000_000));
            assert_eq!(sample.cpu_usage_total, Duration::from_secs(2));
            assert_eq!(sample.memory_rss, ByteSize(200));
            assert_eq!(sample.memory_cache, ByteSize(50));
            assert_eq!(sample.memory_limit, Some(ByteSize(1000)));
            assert_eq!((sample.network_rx_total, sample.network_tx_total), (10, 20));
            assert_eq!((sample.disk_read_total, sample.disk_write_total), (7, 9));
        }
    }

    #[test]
    fn the_empty_reading_of_a_stopped_container_is_skipped() {
        let id = ContainerId::new("c1");
        assert_eq!(stats_sample(&id, &ContainerStatsResponse::default()), None);

        let year_one = ContainerStatsResponse {
            read: Some(OffsetDateTime::from_unix_timestamp(-62_135_596_800).unwrap()),
            ..ContainerStatsResponse::default()
        };
        assert_eq!(stats_sample(&id, &year_one), None);
    }

    #[test]
    fn engine_events_map_to_havn_events() {
        let message = |action: &str| EventMessage {
            action: Some(action.to_owned()),
            actor: Some(EventActor {
                id: Some("c1".to_owned()),
                attributes: Some(HashMap::from([("exitCode".to_owned(), "137".to_owned())])),
            }),
            time_nano: Some(5_000_000_000),
            ..EventMessage::default()
        };

        let died = event(message("die")).unwrap();
        assert_eq!(died.kind, EventKind::Died { exit_code: 137 });
        assert_eq!(died.at, Timestamp::from_millis(5000));
        assert_eq!(event(message("start")).unwrap().kind, EventKind::Started);
        assert_eq!(event(message("exec_start: sh")), None);
    }

    #[test]
    fn the_event_cursor_is_seconds_and_nanoseconds() {
        assert_eq!(
            event_cursor(Some("2027-01-15T08:00:00.5Z")).as_deref(),
            Some("1800000000.500000000")
        );
        assert_eq!(event_cursor(Some("not a time")), None);
        assert_eq!(event_cursor(None), None);
    }

    #[test]
    fn unset_limits_read_as_none() {
        assert_eq!(positive(Some(0)), None);
        assert_eq!(positive(Some(-1)), None);
        assert_eq!(positive(Some(5)), Some(5));
    }
}

// ---------------------------------------------------------------- disk

fn bytes(value: i64) -> ByteSize {
    ByteSize(u64::try_from(value).unwrap_or(0))
}

/// Volumes that containers mount, by name, with how many mount each.
pub(crate) fn mounted_volumes(containers: &[ContainerSummary]) -> HashMap<String, u32> {
    let mut mounted = HashMap::new();
    let names = containers
        .iter()
        .flat_map(|container| container.mounts.iter().flatten())
        .filter(|mount| mount.typ.as_deref() == Some("volume"))
        .filter_map(|mount| mount.name.clone());
    for name in names {
        *mounted.entry(name).or_insert(0) += 1;
    }
    mounted
}

/// Images that containers are made from, by image id, with how many each.
pub(crate) fn used_images(containers: &[ContainerSummary]) -> HashMap<String, u32> {
    let mut used = HashMap::new();
    for id in containers
        .iter()
        .filter_map(|container| container.image_id.clone())
    {
        *used.entry(id).or_insert(0) += 1;
    }
    used
}

pub(crate) fn image_usage(image: ImageSummary, used: &HashMap<String, u32>) -> ImageUsage {
    ImageUsage {
        containers: used.get(&image.id).copied().unwrap_or(0),
        id: ImageId::new(image.id),
        // An image nothing names any more is listed as `<none>:<none>`.
        tags: image
            .repo_tags
            .into_iter()
            .filter(|tag| tag != "<none>:<none>")
            .collect(),
        digests: image
            .repo_digests
            .into_iter()
            .filter(|digest| digest != "<none>@<none>")
            .collect(),
        size: bytes(image.size),
    }
}

pub(crate) fn container_usage(container: ContainerSummary) -> Option<ContainerUsage> {
    Some(ContainerUsage {
        id: ContainerId::new(container.id?),
        name: container
            .names
            .iter()
            .flatten()
            .next()
            .map(|name| name.trim_start_matches('/').to_owned())
            .unwrap_or_default(),
        running: matches!(
            container.state,
            Some(ContainerSummaryStateEnum::RUNNING | ContainerSummaryStateEnum::RESTARTING)
        ),
        size: container.size_rw.map_or(ByteSize(0), bytes),
        labels: container.labels.unwrap_or_default().into_iter().collect(),
    })
}

pub(crate) fn volume_usage(
    volume: Volume,
    mounted: &HashMap<String, u32>,
    sizes: &HashMap<String, ByteSize>,
) -> VolumeUsage {
    VolumeUsage {
        containers: mounted.get(&volume.name).copied().unwrap_or(0),
        size: sizes.get(&volume.name).copied(),
        created: volume
            .created_at
            .map(|at| Timestamp::from_millis((at.unix_timestamp_nanos() / 1_000_000) as i64)),
        labels: volume.labels.into_iter().collect(),
        name: volume.name,
    }
}

#[cfg(test)]
mod disk_tests {
    use bollard::models::MountPoint;

    use super::*;

    fn container(id: &str, image: &str, volume: Option<&str>) -> ContainerSummary {
        ContainerSummary {
            id: Some(id.to_owned()),
            names: Some(vec![format!("/{id}")]),
            image_id: Some(image.to_owned()),
            state: Some(ContainerSummaryStateEnum::EXITED),
            size_rw: Some(4_096),
            mounts: volume.map(|name| {
                vec![MountPoint {
                    typ: Some("volume".to_owned()),
                    name: Some(name.to_owned()),
                    ..MountPoint::default()
                }]
            }),
            ..ContainerSummary::default()
        }
    }

    #[test]
    fn users_of_images_and_volumes_are_counted() {
        let containers = [
            container("a", "sha256:1", Some("data")),
            container("b", "sha256:1", None),
        ];
        assert_eq!(used_images(&containers).get("sha256:1"), Some(&2));
        assert_eq!(mounted_volumes(&containers).get("data"), Some(&1));
        let usage = container_usage(containers[0].clone()).unwrap();
        assert_eq!(usage.name, "a");
        assert!(!usage.running);
        assert_eq!(usage.size, ByteSize(4_096));
    }

    #[test]
    fn untagged_images_have_no_tags_and_unmeasured_volumes_no_size() {
        let image = ImageSummary {
            id: "sha256:2".to_owned(),
            repo_tags: vec!["<none>:<none>".to_owned()],
            repo_digests: vec!["redis@sha256:ab".to_owned()],
            size: 1_000,
            ..ImageSummary::default()
        };
        let usage = image_usage(image, &HashMap::new());
        assert!(usage.tags.is_empty());
        assert_eq!(usage.digests, ["redis@sha256:ab"]);
        assert_eq!(usage.containers, 0);
    }
}
