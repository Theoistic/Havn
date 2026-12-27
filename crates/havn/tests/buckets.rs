//! A bucket of `havn server`, run as the executable it is, copied to S3
//! storage elsewhere and put back from there with the command line.

#![allow(clippy::unwrap_used)]

mod support;

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use havn_engine::remote::{Files, Place, Remote as _};
use havn_remote::Carrier;
use havn_ui_contract::data::target::{Account, parse};
use support::{dir, free_port, object_store};

const TOKEN: &str = "a-token-for-tests";

/// A server that is stopped with the test.
struct Server {
    process: Child,
    url: String,
    storage: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// An address of this machine that nothing listens on.
fn free() -> String {
    format!("127.0.0.1:{}", free_port())
}

impl Server {
    fn start(data: &Path) -> Self {
        let (api, storage) = (free(), free());
        let process = Command::new(env!("CARGO_BIN_EXE_havn"))
            .args(["server", "--runtime", "mock", "--listen", &api])
            .args(["--storage-listen", &storage, "--data-dir"])
            .arg(data)
            .current_dir(data)
            .env("HAVN_BOOTSTRAP_TOKEN", TOKEN)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Self {
            process,
            url: format!("http://{api}"),
            storage: format!("http://{storage}"),
        }
    }

    /// Runs `havn` with `args`: what it printed, or the error it failed with.
    fn havn(&self, args: &[&str]) -> Result<String, String> {
        let output = Command::new(env!("CARGO_BIN_EXE_havn"))
            .args(args)
            .env("HAVN_URL", &self.url)
            .env("HAVN_TOKEN", TOKEN)
            .env("HAVN_TARGET_SECRET", "the-secret")
            .output()
            .unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        if output.status.success() {
            Ok(text(output.stdout))
        } else {
            Err(text(output.stderr))
        }
    }

    /// Runs `args` until what is printed is `wanted`.
    async fn until(&self, args: &[&str], wanted: impl Fn(&str) -> bool) -> String {
        let mut said = Err("nothing".to_owned());
        for _ in 0..120 {
            said = self.havn(args);
            if let Ok(said) = &said
                && wanted(said)
            {
                return said.clone();
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("{args:?} said last: {said:?}");
    }

    /// The bucket media, as an app with a key of its own has it.
    async fn media(&self) -> Box<dyn Files> {
        let key = ["storage:key", "media", "--label", "test"];
        let said = self.havn(&key).unwrap();
        let after = |label: &str| {
            let line = said.lines().find_map(|line| line.strip_prefix(label));
            line.unwrap().trim().to_owned()
        };
        let account = Account {
            user: after("Access key:"),
            endpoint: self.storage.clone(),
            ..Account::default()
        };
        let address = parse("s3://media/files").unwrap();
        let place = Place::new(&address, &account, after("Secret:")).unwrap();
        Carrier::default().open(&place).await.unwrap().files
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_is_copied_elsewhere_and_put_back() {
    let elsewhere = object_store("buckets-elsewhere").await;
    let server = Server::start(&dir("buckets-server"));
    server.until(&["storage:list"], |_| true).await;
    server.havn(&["storage:create", "media"]).unwrap();
    let media = server.media().await;
    let files = dir("buckets-files");
    let write = |name: &str, text: &str| {
        let file = files.join(name);
        std::fs::write(&file, text).unwrap();
        file
    };
    media.put(&write("a", "a logo"), "logo.png").await.unwrap();
    media.put(&write("b", "10"), "price.txt").await.unwrap();

    let nowhere = server.havn(&["storage:copy", "media"]).unwrap_err();
    assert!(nowhere.contains("There is no other server"), "{nowhere}");
    let target = ["db:copy-to", "s3://backups/havn", "--user", "KEY"];
    let target = [&target[..], &["--endpoint", &elsewhere]].concat();
    server.havn(&target).unwrap();
    server.havn(&["storage:copy", "media"]).unwrap();
    let copies = ["storage:copies", "media"];
    let made = server.until(&copies, |said| !said.is_empty()).await;

    media.delete("logo.png").await.unwrap();
    media.put(&write("b", "12"), "price.txt").await.unwrap();
    let put_back = ["storage:put-back", "media", "--copy", made.trim()];
    let unsure = server.havn(&put_back).unwrap_err();
    assert!(unsure.contains("add --yes to do it"), "{unsure}");
    let sure = [&put_back[..], &["--yes"]].concat();
    server.havn(&sure).unwrap();
    for (name, text) in [("logo.png", "a logo"), ("price.txt", "10")] {
        let (file, mut read) = (files.join("read"), String::new());
        for _ in 0..120 {
            if media.get(name, &file).await.is_ok() {
                read = std::fs::read_to_string(&file).unwrap();
            }
            if read == text {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        assert_eq!(read, text, "{name}");
    }
    let listed = server.havn(&["storage:list"]).unwrap();
    assert!(listed.contains(made.trim()), "{listed}");
}
