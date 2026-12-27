//! A start of the executable in the middle of an update, with the test in
//! the place of systemd. What the files look like after each step is tested
//! in `src/update/place.rs`; here the program itself goes on as another.

#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod support;

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use support::dir;

/// A server on which this version was just put in the place of 0.0.0, which
/// is a script that says how it was started.
struct Server {
    dir: PathBuf,
    /// What systemd listens on.
    systemd: UnixDatagram,
}

impl Server {
    fn new(test: &str) -> Self {
        let dir = dir(&format!("update-{test}"));
        fs::create_dir_all(dir.join("data/before-update")).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_havn"), dir.join("havn")).unwrap();
        let previous = dir.join("havn.previous");
        fs::write(&previous, "#!/bin/sh\necho \"the old one: $*\"\n").unwrap();
        fs::set_permissions(&previous, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(dir.join("data/before-update/state.json"), "the old state").unwrap();
        let systemd = UnixDatagram::bind(dir.join("systemd")).unwrap();
        systemd
            .set_read_timeout(Some(Duration::from_secs(60)))
            .unwrap();
        let server = Self { dir, systemd };
        let record = format!(
            r#"{{"from":"0.0.0","to":"{}","data_dir":"{}"}}"#,
            env!("CARGO_PKG_VERSION"),
            server.data().display()
        );
        fs::write(server.dir.join("havn.update"), record).unwrap();
        server
    }

    fn data(&self) -> PathBuf {
        self.dir.join("data")
    }

    fn havn(&self, args: &[&str]) -> Command {
        let mut command = Command::new(self.dir.join("havn"));
        command
            .arg("server")
            .args(args)
            .current_dir(&self.dir)
            .env("NOTIFY_SOCKET", self.dir.join("systemd"))
            .stdin(Stdio::null());
        command
    }

    /// Asks `havn` to stop, as systemd does, and waits until it has.
    fn stop(&self, mut havn: Child) {
        let asked = Command::new("kill").arg(havn.id().to_string()).status();
        assert!(asked.unwrap().success());
        assert_eq!(self.told(), "STOPPING=1");
        assert!(havn.wait().unwrap().success());
    }

    fn told(&self) -> String {
        let mut told = [0; 64];
        let length = self.systemd.recv(&mut told).unwrap();
        String::from_utf8(told[..length].to_vec()).unwrap()
    }

    /// What is in `file`; the program itself is not all text.
    fn read(&self, file: impl AsRef<Path>) -> String {
        String::from_utf8_lossy(&fs::read(self.dir.join(file)).unwrap()).into_owned()
    }
}

#[test]
fn a_new_version_that_fails_at_its_start_goes_on_as_the_old_one_at_the_next() {
    let server = Server::new("fails");
    let data = server.data().display().to_string();

    // It comes up, and is stopped before it has proven itself.
    let args = ["--runtime", "mock", "--listen", "127.0.0.1:0"];
    let havn = server
        .havn(&args)
        .args(["--data-dir", &data])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert_eq!(server.told(), "READY=1");
    server.stop(havn);
    assert_ne!(server.read("data/state.json"), "the old state");

    // Its next start is still its first, and fails before anything is read.
    let args = ["--an-option-it-does-not-know"];
    let failed = server.havn(&args).output().unwrap();
    assert!(!failed.status.success());
    let record = server.read("havn.update");
    assert!(record.contains("--an-option-it-does-not-know"), "{record}");

    // So the one after that is the old version's, with the same arguments.
    let old = server.havn(&args).output().unwrap();
    assert!(old.status.success(), "{old:?}");
    assert_eq!(
        String::from_utf8(old.stdout).unwrap(),
        "the old one: server --an-option-it-does-not-know\n"
    );
    assert_eq!(server.read("data/state.json"), "the old state");
    assert!(server.read("havn").starts_with("#!/bin/sh"));
    assert!(server.read("havn.update").contains("put_back"));
    fs::remove_dir_all(&server.dir).unwrap();
}

#[test]
fn a_new_version_that_is_stopped_before_it_was_ready_has_not_failed() {
    let server = Server::new("stopped-early");
    let data = server.data().display().to_string();
    // A container engine that takes the connection and says nothing.
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let engine = format!("tcp://{}", silent.local_addr().unwrap());
    let args = ["--runtime", "docker", "--listen", "127.0.0.1:0"];
    let havn = server
        .havn(&args)
        .args(["--data-dir", &data, "--engine", &engine])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _asked = silent.accept().unwrap();
    assert!(server.read("havn.update").contains("started"));
    server.stop(havn);
    let record = server.read("havn.update");
    assert!(record.contains("stopped"), "{record}");
    assert!(!server.read("havn").starts_with("#!/bin/sh"));
    fs::remove_dir_all(&server.dir).unwrap();
}
