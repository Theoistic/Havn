//! A server's own figures: what its operating system says about the machine,
//! as opposed to what the container engine says.
//!
//! [`HostProbe`] is the boundary, so tests can say what the host is.
//! [`SystemHost`] reads the real one through `sysinfo`, on Linux and
//! Windows. A [`Lookout`] turns either into a [`HostReport`] a second: Havn's
//! own server is asked for one here, and the agent of another sends one. What
//! a platform does not give (sensors without a stated limit, system services,
//! waiting updates) is left out, never made up.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use havn_types::{ByteSize, Timestamp};
use serde::{Deserialize, Serialize};
use sysinfo::{
    Components, CpuRefreshKind, Disks, MemoryRefreshKind, Pid, Process, ProcessRefreshKind,
    ProcessesToUpdate, System, UpdateKind, Users,
};
use tokio::task::JoinHandle;
use tokio::time::timeout;

/// Reads the host. Both calls may block for a moment; neither may fail
/// loudly: what cannot be read is `None`.
pub trait HostProbe: Send + Sync {
    /// The load right now. Cheap; read every second.
    fn load(&self) -> Option<HostLoad>;
    /// Everything else. Dearer; read every few seconds.
    fn survey(&self) -> Option<HostSurvey>;
    /// What is free on the disk that `folder` is on.
    fn room_at(&self, _folder: &Path) -> Option<ByteSize> {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HostLoad {
    /// Share of each core in use, 0 to 1.
    pub cores: Vec<f64>,
    pub memory_total: ByteSize,
    /// Memory in use by everything, containers included.
    pub memory_used: ByteSize,
}

impl HostLoad {
    /// Cores in use, all together.
    pub fn cores_in_use(&self) -> f64 {
        self.cores.iter().sum()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HostSurvey {
    /// `Ubuntu 24.04 LTS`, `Windows 11 Pro`.
    pub system: String,
    /// The kernel's version, which on Windows is the build.
    pub kernel: String,
    pub windows: bool,
    pub processor: Option<String>,
    pub booted: Option<Timestamp>,
    pub disks: Vec<HostDisk>,
    /// Where the container engine keeps images, containers and volumes, as
    /// an index into `disks`.
    pub main_disk: Option<usize>,
    /// The programs using most CPU and most memory. Not containers.
    pub processes: Vec<HostProcess>,
    /// Only sensors that state the temperature where the hardware protects
    /// itself; a reading without its limit says nothing.
    pub sensors: Vec<Sensor>,
}

impl HostSurvey {
    pub fn main_disk(&self) -> Option<&HostDisk> {
        self.disks.get(self.main_disk?)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HostDisk {
    pub mount: String,
    /// The device and its file system.
    pub what: String,
    pub size: ByteSize,
    pub used: ByteSize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HostProcess {
    pub pid: u32,
    pub name: String,
    pub user: String,
    /// The command line, or the program's path when it has none.
    pub command: String,
    /// Cores in use.
    pub cpu: f64,
    pub memory: ByteSize,
    pub since: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sensor {
    pub label: String,
    pub celsius: f64,
    pub critical: f64,
}

/// What a look at a server found. A server sends it to Havn as it is, so what
/// one version says less than another is `None`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostReport {
    pub load: Option<HostLoad>,
    /// Only every few looks: it takes longer.
    pub survey: Option<HostSurvey>,
    /// What is free on the disk Havn keeps its data on, just as often. Only
    /// Havn's own server says that, so it is never sent.
    #[serde(skip)]
    pub room: Option<ByteSize>,
}

/// The most of each that is taken of a report: more than any server has, and
/// little enough to keep and to send to every page.
const MOST_CORES: usize = 1_024;
const MOST_DISKS: usize = 64;
const MOST_SENSORS: usize = 64;
/// Bytes of one text, such as the command line of a program.
const LONGEST_TEXT: usize = 1_024;

impl HostReport {
    /// It with no more than Havn keeps of each. What a server says of itself
    /// goes into the state and to every page that is open.
    pub fn cut(mut self) -> Self {
        if let Some(load) = &mut self.load {
            load.cores.truncate(MOST_CORES);
        }
        if let Some(survey) = &mut self.survey {
            survey.cut();
        }
        self
    }
}

impl HostSurvey {
    fn cut(&mut self) {
        self.disks.truncate(MOST_DISKS);
        self.processes.truncate(2 * BUSIEST);
        self.sensors.truncate(MOST_SENSORS);
        let disks = self.disks.iter_mut();
        let processes = self.processes.iter_mut();
        let texts = [&mut self.system, &mut self.kernel]
            .into_iter()
            .chain(&mut self.processor)
            .chain(disks.flat_map(|disk| [&mut disk.mount, &mut disk.what]))
            .chain(processes.flat_map(|one| [&mut one.name, &mut one.user, &mut one.command]))
            .chain(self.sensors.iter_mut().map(|sensor| &mut sensor.label));
        for text in texts {
            text.truncate(text.floor_char_boundary(LONGEST_TEXT));
        }
    }
}

/// Where the report of a server comes from: its own operating system, or the
/// connection to it.
#[async_trait]
pub trait HostSource: Send + Sync {
    /// Empty when the server could not say.
    async fn report(&self) -> HostReport;
}

/// What the machine this process runs on is called.
pub fn name() -> Option<String> {
    System::host_name().ok().filter(|name| !name.is_empty())
}

/// How many looks there are to one survey.
const LOOKS_PER_SURVEY: u64 = 5;

/// How long a report waits for the look it is about. Much less than Havn
/// waits for the report of another server: what comes later than that is
/// lost, and on a busy server every survey would be.
const LOOKS_WITHIN: Duration = Duration::from_secs(4);

/// Looks at the machine it runs on.
pub struct Lookout {
    probe: Arc<dyn HostProbe>,
    /// Where Havn keeps its data, on the server it runs on.
    data_dir: Option<PathBuf>,
    looks: AtomicU64,
    /// The look that no report has told of yet.
    under_way: tokio::sync::Mutex<Option<JoinHandle<HostReport>>>,
}

impl Lookout {
    pub fn new(host: &Host) -> Self {
        Self {
            probe: Arc::clone(&host.0),
            data_dir: None,
            looks: AtomicU64::new(0),
            under_way: tokio::sync::Mutex::default(),
        }
    }

    /// Also says what is free on the disk that `data_dir` is on.
    pub fn beside(self, data_dir: Option<PathBuf>) -> Self {
        Self { data_dir, ..self }
    }

    fn look(&self) -> JoinHandle<HostReport> {
        let surveys = self
            .looks
            .fetch_add(1, Ordering::Relaxed)
            .is_multiple_of(LOOKS_PER_SURVEY);
        let probe = Arc::clone(&self.probe);
        let data_dir = self.data_dir.clone().filter(|_| surveys);
        // Listing programs and disks can take a while.
        tokio::task::spawn_blocking(move || {
            let report = HostReport {
                load: probe.load(),
                survey: surveys.then(|| probe.survey()).flatten(),
                room: data_dir.and_then(|dir| probe.room_at(&dir)),
            };
            report.cut()
        })
    }
}

#[async_trait]
impl HostSource for Lookout {
    /// Empty while a look takes long. The next report tells of it.
    async fn report(&self) -> HostReport {
        let mut under_way = self.under_way.lock().await;
        let look = under_way.get_or_insert_with(|| self.look());
        let Ok(report) = timeout(LOOKS_WITHIN, look).await else {
            return HostReport::default();
        };
        *under_way = None;
        report.unwrap_or_default()
    }
}

/// The host an engine reads. Cheap to clone.
#[derive(Clone)]
pub struct Host(Arc<dyn HostProbe>);

impl Host {
    pub fn new(probe: impl HostProbe + 'static) -> Self {
        Self(Arc::new(probe))
    }

    /// The machine this process runs on.
    pub fn system() -> Self {
        Self::new(SystemHost::new())
    }
}

impl fmt::Debug for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Host")
    }
}

/// How many of the busiest programs are listed, by CPU and by memory each.
const BUSIEST: usize = 10;

/// The real host, through `sysinfo`.
pub struct SystemHost {
    readers: Mutex<Option<Readers>>,
}

struct Readers {
    system: System,
    disks: Disks,
    components: Components,
    users: Users,
}

impl SystemHost {
    /// A platform `sysinfo` cannot read gives a host that reports nothing.
    pub fn new() -> Self {
        let readers = (|| {
            Some(Readers {
                system: System::new().ok()?,
                disks: Disks::new().ok()?,
                components: Components::new().ok()?,
                users: Users::new().ok()?,
            })
        })();
        if readers.is_none() {
            tracing::warn!("this platform does not let Havn read the host's figures");
        }
        Self {
            readers: Mutex::new(readers),
        }
    }

    fn with<T>(&self, read: impl FnOnce(&mut Readers) -> T) -> Option<T> {
        let mut readers = self.readers.lock().unwrap_or_else(PoisonError::into_inner);
        readers.as_mut().map(read)
    }
}

impl Default for SystemHost {
    fn default() -> Self {
        Self::new()
    }
}

impl HostProbe for SystemHost {
    fn load(&self) -> Option<HostLoad> {
        self.with(|readers| {
            let system = &mut readers.system;
            system.refresh_cpu_specifics(CpuRefreshKind::nothing().with_usage());
            system.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
            let total = system.total_memory();
            HostLoad {
                cores: system
                    .cpus()
                    .iter()
                    .map(|cpu| (f64::from(cpu.usage()) / 100.0).clamp(0.0, 1.0))
                    .collect(),
                memory_total: ByteSize(total),
                memory_used: ByteSize(total.saturating_sub(system.available_memory())),
            }
        })
    }

    fn survey(&self) -> Option<HostSurvey> {
        self.with(|readers| {
            readers.system.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing()
                    .without_tasks()
                    .with_cpu()
                    .with_memory()
                    .with_user(UpdateKind::OnlyIfNotSet)
                    .with_cmd(UpdateKind::OnlyIfNotSet)
                    .with_exe(UpdateKind::OnlyIfNotSet),
            );
            readers.disks.refresh(true);
            readers.components.refresh(true);
            readers.users.refresh();
            let windows = cfg!(windows);
            let disks = disks(&readers.disks);
            HostSurvey {
                system: System::long_os_version()
                    .or_else(|_| System::name())
                    .unwrap_or_else(|_| std::env::consts::OS.to_owned()),
                kernel: System::kernel_version().unwrap_or_default(),
                windows,
                processor: readers
                    .system
                    .cpus()
                    .first()
                    .map(|cpu| cpu.brand().trim().to_owned())
                    .filter(|brand| !brand.is_empty()),
                booted: System::boot_time().ok().map(seconds),
                main_disk: main_disk(&disks, &engine_storage()),
                disks,
                processes: busiest(&readers.system, &readers.users),
                sensors: sensors(&readers.components),
            }
        })
    }

    fn room_at(&self, folder: &Path) -> Option<ByteSize> {
        room_at(folder)
    }
}

/// Whether `folder` is on the disk that is mounted at `mount`. Going by its
/// path alone, one on a disk that is not listed, as those of other servers
/// are not, would be taken for one on the disk around it.
#[cfg(unix)]
fn is_on(folder: &Path, mount: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let device = |path: &Path| std::fs::metadata(path).ok().map(|found| found.dev());
    device(folder).is_some_and(|there| device(mount) == Some(there))
}

#[cfg(not(unix))]
fn is_on(folder: &Path, mount: &Path) -> bool {
    std::path::absolute(folder).is_ok_and(|folder| folder.starts_with(mount))
}

fn seconds(since_epoch: u64) -> Timestamp {
    Timestamp::from_millis(i64::try_from(since_epoch.saturating_mul(1_000)).unwrap_or(i64::MAX))
}

fn text(value: &OsStr) -> String {
    value.to_string_lossy().into_owned()
}

/// File systems that hold no data of their own.
const NOT_DISKS: [&str; 8] = [
    "squashfs", "overlay", "tmpfs", "devtmpfs", "proc", "sysfs", "nsfs", "autofs",
];

fn disks(disks: &Disks) -> Vec<HostDisk> {
    let found = disks
        .iter()
        .filter(|disk| disk.total_space() > 0 && !disk.is_removable())
        .filter(|disk| !NOT_DISKS.contains(&text(disk.file_system()).as_str()))
        .map(|disk| {
            let (device, file_system) = (text(disk.name()), text(disk.file_system()));
            let shown = HostDisk {
                mount: disk.mount_point().display().to_string(),
                what: if device.is_empty() {
                    file_system
                } else {
                    format!("{device}, {file_system}")
                },
                size: ByteSize(disk.total_space()),
                used: ByteSize(disk.total_space().saturating_sub(disk.available_space())),
            };
            (device, shown)
        })
        .collect();
    each_once(found, &engine_storage())
}

/// `found` by device. One that is mounted in several places (bind mounts)
/// is one disk: at the mount that leads to `place` if there is one, or else
/// at the shortest. Windows names no devices; there each drive letter is a
/// disk.
fn each_once(mut found: Vec<(String, HostDisk)>, place: &Path) -> Vec<HostDisk> {
    found.sort_by_key(|(_, disk)| (!place.starts_with(&disk.mount), disk.mount.len()));
    let mut seen = BTreeSet::new();
    found.retain(|(device, _)| device.is_empty() || seen.insert(device.clone()));
    found.into_iter().map(|(_, disk)| disk).collect()
}

/// Where the container engine keeps its data, going by its usual place.
fn engine_storage() -> PathBuf {
    if cfg!(windows) {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_owned());
        PathBuf::from(format!("{drive}\\"))
    } else {
        PathBuf::from("/var/lib/docker")
    }
}

/// The disk mounted deepest along `place`.
fn main_disk(disks: &[HostDisk], place: &Path) -> Option<usize> {
    disks
        .iter()
        .enumerate()
        .filter(|(_, disk)| {
            let mount = Path::new(&disk.mount);
            place.starts_with(mount)
                || place
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&mount.to_string_lossy())
        })
        .max_by_key(|(_, disk)| disk.mount.len())
        .map(|(index, _)| index)
}

/// How much still fits on the disk that `folder` is on. `None` where that
/// cannot be read.
pub(crate) fn room_at(folder: &Path) -> Option<ByteSize> {
    let mut disks = Disks::new().ok()?;
    disks.refresh(true);
    let along = disks
        .iter()
        .filter(|disk| is_on(folder, disk.mount_point()));
    let deepest = along.max_by_key(|disk| disk.mount_point().as_os_str().len())?;
    Some(ByteSize(deepest.available_space()))
}

/// The processes using most CPU and most memory, leaving out what runs in
/// containers (on Linux they show up on the host, under the engine's shim).
fn busiest(system: &System, users: &Users) -> Vec<HostProcess> {
    let processes = system.processes();
    let in_container = |pid: Pid| {
        let mut current = processes.get(&pid).and_then(Process::parent);
        // Bounded, in case the table is momentarily inconsistent.
        for _ in 0..64 {
            let Some(parent) = current.and_then(|pid| processes.get(&pid)) else {
                return false;
            };
            if text(parent.name()).starts_with("containerd-shim") {
                return true;
            }
            current = parent.parent();
        }
        false
    };
    // Pid 0 is the idle process on Windows and the scheduler on Linux.
    let candidates: Vec<&Process> = processes
        .values()
        .filter(|process| process.pid().as_u32() != 0 && !in_container(process.pid()))
        .collect();
    let mut by_cpu = candidates.clone();
    by_cpu.sort_by(|a, b| b.cpu_usage().total_cmp(&a.cpu_usage()));
    let mut by_memory = candidates;
    by_memory.sort_by_key(|process| std::cmp::Reverse(process.memory()));
    let mut chosen: HashMap<u32, &Process> = HashMap::new();
    for process in by_cpu
        .into_iter()
        .take(BUSIEST)
        .chain(by_memory.into_iter().take(BUSIEST))
    {
        chosen.insert(process.pid().as_u32(), process);
    }
    let mut busiest: Vec<HostProcess> = chosen
        .into_values()
        .map(|process| HostProcess {
            pid: process.pid().as_u32(),
            name: text(process.name()),
            user: process
                .user_id()
                .and_then(|id| users.get_user_by_id(id))
                .map(|user| user.name().to_owned())
                .unwrap_or_default(),
            command: command(process),
            cpu: f64::from(process.cpu_usage()) / 100.0,
            memory: ByteSize(process.memory()),
            since: seconds(process.start_time()),
        })
        .collect();
    busiest.sort_by_key(|process| process.pid);
    busiest
}

fn command(process: &Process) -> String {
    let words: Vec<String> = process.cmd().iter().map(|word| text(word)).collect();
    if words.is_empty() {
        process
            .exe()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| text(process.name()))
    } else {
        words.join(" ")
    }
}

fn sensors(components: &Components) -> Vec<Sensor> {
    components
        .iter()
        .filter_map(|component| {
            let celsius = component.temperature().filter(|value| value.is_finite())?;
            let critical = component
                .critical()
                .filter(|value| value.is_finite() && *value > 0.0)?;
            Some(Sensor {
                label: component.label().to_owned(),
                celsius: f64::from(celsius),
                critical: f64::from(critical),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    fn disk(mount: &str) -> HostDisk {
        HostDisk {
            mount: mount.to_owned(),
            what: String::new(),
            size: ByteSize::gib(10),
            used: ByteSize::gib(1),
        }
    }

    #[test]
    fn no_more_is_taken_of_a_report_than_is_kept() {
        let long = "\u{e6}".repeat(1_000_000);
        let program = HostProcess {
            pid: 1,
            name: long.clone(),
            user: long.clone(),
            command: long.clone(),
            cpu: 0.0,
            memory: ByteSize(0),
            since: Timestamp::from_millis(0),
        };
        let sensor = Sensor {
            label: long.clone(),
            celsius: 40.0,
            critical: 90.0,
        };
        let report = HostReport {
            load: Some(HostLoad {
                cores: vec![0.123_456_789_012_345_6; 100_000],
                memory_total: ByteSize(u64::MAX),
                memory_used: ByteSize(u64::MAX),
            }),
            survey: Some(HostSurvey {
                system: long.clone(),
                kernel: long.clone(),
                windows: false,
                processor: Some(long.clone()),
                booted: None,
                disks: vec![disk(&long); 1_000],
                main_disk: Some(999),
                processes: vec![program; 1_000],
                sensors: vec![sensor; 1_000],
            }),
            room: None,
        };
        let report = report.cut();
        let survey = report.survey.as_ref().unwrap();
        assert_eq!(survey.processes.len(), 20);
        assert_eq!((survey.disks.len(), survey.sensors.len()), (64, 64));
        assert_eq!(survey.main_disk(), None);
        assert_eq!(survey.system.len(), 1_024);
        assert_eq!(report.load.as_ref().unwrap().cores.len(), 1_024);
        // The link reads up to a MiB of it.
        let sent = serde_json::to_vec(&report).unwrap();
        assert!(sent.len() < 512 * 1024, "{}", sent.len());
        assert_eq!(report.clone().cut(), report);
    }

    /// A server too busy to say anything until it is told to.
    struct Busy(Mutex<mpsc::Receiver<()>>);

    impl HostProbe for Busy {
        fn load(&self) -> Option<HostLoad> {
            self.0.lock().unwrap().recv().unwrap();
            Some(HostLoad {
                cores: vec![1.0],
                memory_total: ByteSize::gib(1),
                memory_used: ByteSize::gib(1),
            })
        }

        fn survey(&self) -> Option<HostSurvey> {
            SystemHost::new().survey()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_look_that_takes_long_is_told_of_by_a_later_report() {
        let (go_on, told) = mpsc::channel();
        let lookout = Lookout::new(&Host::new(Busy(Mutex::new(told))));
        for _ in 0..2 {
            let (report, ()) = tokio::join!(lookout.report(), tokio::time::advance(LOOKS_WITHIN));
            assert_eq!(report, HostReport::default());
        }
        go_on.send(()).unwrap();
        let report = lookout.report().await;
        assert!(report.load.is_some() && report.survey.is_some());
        // The next is a new look, and no survey.
        go_on.send(()).unwrap();
        let report = lookout.report().await;
        assert!(report.load.is_some() && report.survey.is_none());
    }

    #[test]
    fn the_room_on_a_disk_is_that_of_the_one_a_folder_is_on() {
        let room = room_at(&std::env::temp_dir()).unwrap();
        assert!(room.bytes() > 0);
    }

    #[test]
    fn the_main_disk_is_the_one_mounted_deepest_along_the_engines_place() {
        let disks = [disk("/"), disk("/var"), disk("/home")];
        assert_eq!(main_disk(&disks, Path::new("/var/lib/docker")), Some(1));
        assert_eq!(
            main_disk(&disks[..1], Path::new("/var/lib/docker")),
            Some(0)
        );
        assert_eq!(main_disk(&[], Path::new("/var/lib/docker")), None);
    }

    #[test]
    fn a_device_mounted_twice_is_one_disk_where_the_engine_keeps_its_data() {
        let place = Path::new("/var/lib/docker");
        let on = |device: &str, mount: &str| (device.to_owned(), disk(mount));
        let found = vec![
            on("/dev/sdb", "/etc/hosts"),
            on("/dev/sda", "/srv/backups"),
            on("/dev/sdb", "/var/lib/docker"),
            on("/dev/sda", "/srv"),
        ];
        let disks = each_once(found, place);
        assert_eq!(disks, [disk("/var/lib/docker"), disk("/srv")]);
        assert_eq!(main_disk(&disks, place), Some(0));
        let letters = vec![on("", "C:\\"), on("", "D:\\")];
        assert_eq!(each_once(letters, Path::new("C:\\")).len(), 2);
    }

    #[test]
    fn the_real_host_answers_or_says_nothing() {
        let host = SystemHost::new();
        if let Some(load) = host.load() {
            assert!(load.memory_total.bytes() > 0);
            assert!(load.cores.iter().all(|share| (0.0..=1.0).contains(share)));
        }
        if let Some(survey) = host.survey() {
            assert!(!survey.system.is_empty());
        }
        if let Some(room) = host.room_at(&std::env::temp_dir()) {
            assert!(room.bytes() > 0);
        }
    }
}
