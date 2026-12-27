//! `havn restore` and `havn key:export`, run as the executable they are:
//! an installation is backed up, its key copied off, and it is brought back
//! into an empty folder that a new Havn then starts on.

#![allow(clippy::unwrap_used)]

mod support;

use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;

use havn_engine::{Actor, Config, Engine, Settle, SystemClock};
use havn_runtime_mock::MockRuntime;
use havn_ui_contract::data::target::Login;
use havn_ui_contract::data::{apps, system};
use support::{dir, object_store};

/// `havn` with `args`, in a folder with no havn.toml.
fn havn(args: &[&str]) -> Output {
    // Tests that run beside this one are in folders of their own.
    let cwd = dir(&format!("cwd-{:?}", std::thread::current().id()));
    Command::new(env!("CARGO_BIN_EXE_havn"))
        .args(args)
        .current_dir(cwd)
        .env_remove("HAVN_CONFIG")
        .env_remove("HAVN_DATA_DIR")
        .output()
        .unwrap()
}

async fn engine(data: &Path) -> Engine {
    let mut config = Config::new("local");
    config.data_dir = Some(data.to_owned());
    config.settle = Settle::Inline;
    config.remote = Some(Arc::new(havn_remote::Carrier::default()));
    Engine::start(
        Arc::new(MockRuntime::default()),
        Arc::new(SystemClock),
        config,
    )
    .await
    .unwrap()
}

/// An installation in `data` with an app called shop, backed up to `address`.
async fn backed_up(data: &Path, address: String, login: Option<Login>) {
    let havn_engine = engine(data).await;
    let admin = Actor {
        name: "admin".into(),
        via: havn_ui_contract::data::audit::Via::Cli,
        address: String::new(),
        ..Actor::havn()
    };
    let name = "shop".into();
    let create = apps::Cmd::Create { name };
    havn_engine.execute(&admin, create.into()).unwrap();
    let set = system::Cmd::SetBackupTarget { address, login };
    havn_engine.execute(&admin, set.into()).unwrap();
    havn_engine.tick().await;
    let backup = havn_engine.snapshot().1.system.backup;
    assert!(backup.last.is_some(), "{backup:?}");
}

#[tokio::test]
async fn an_installation_comes_back_from_its_backup_and_its_key() {
    let (old, target, new) = (dir("old"), dir("target"), dir("new"));
    backed_up(&old, target.display().to_string(), None).await;

    let exported = havn(&["key:export", "--data-dir", old.to_str().unwrap()]);
    assert!(
        exported.status.success(),
        "{}",
        String::from_utf8_lossy(&exported.stderr)
    );
    let key = String::from_utf8(exported.stdout).unwrap();
    assert_eq!(key, std::fs::read_to_string(old.join("havn.key")).unwrap());
    // The copy as Windows PowerShell saves it serves as the key file, and is
    // exported as any other.
    let saved: Vec<u8> = std::iter::once(0xFEFF)
        .chain(key.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    std::fs::write(old.join("havn.key"), saved).unwrap();
    let again = havn(&["key:export", "--data-dir", old.to_str().unwrap()]);
    assert_eq!(String::from_utf8(again.stdout).unwrap(), key);
    let copy = dir("copy").join("havn-recovery-key.txt");
    std::fs::write(&copy, key).unwrap();

    let restored = havn(&[
        "restore",
        "--from",
        target.to_str().unwrap(),
        "--key",
        copy.to_str().unwrap(),
        "--data-dir",
        new.to_str().unwrap(),
    ]);
    let said = String::from_utf8_lossy(&restored.stdout);
    assert!(
        restored.status.success(),
        "{}",
        String::from_utf8_lossy(&restored.stderr)
    );
    assert!(said.starts_with("Restored "), "{said}");

    let back = engine(&new).await;
    assert!(back.snapshot().1.app("shop").is_some(), "the app came back");
    drop(back);

    let again = havn(&[
        "restore",
        "--from",
        target.to_str().unwrap(),
        "--key",
        copy.to_str().unwrap(),
        "--data-dir",
        new.to_str().unwrap(),
    ]);
    assert!(!again.status.success());
    assert!(
        String::from_utf8_lossy(&again.stderr).contains("already holds an installation of Havn")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_installation_comes_back_from_storage_on_another_server() {
    let (old, new) = (dir("old-s3"), dir("new-s3"));
    let endpoint = object_store("s3").await;
    let address = "s3://backups/havn";
    let login = Login {
        user: "KEY".into(),
        secret: "the-secret".into(),
        endpoint: endpoint.clone(),
        region: String::new(),
    };
    backed_up(&old, address.to_owned(), Some(login)).await;

    let secret = dir("secret").join("secret.txt");
    let restore = |typed: &str| {
        std::fs::write(&secret, typed).unwrap();
        let (key, new) = (old.join("havn.key"), new.clone());
        let output = havn(&[
            "restore",
            "--from",
            address,
            "--key",
            key.to_str().unwrap(),
            "--user",
            "KEY",
            "--secret-file",
            secret.to_str().unwrap(),
            "--endpoint",
            &endpoint,
            "--data-dir",
            new.to_str().unwrap(),
        ]);
        let said = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
        (output.status.success(), said)
    };
    let (worked, said) = restore("a wrong one");
    assert!(
        !worked && said.contains("the secret does not belong to the access key"),
        "{said}"
    );
    assert!(!new.join("state.json").exists());

    let (worked, said) = restore("the-secret\n");
    assert!(worked, "{said}");
    assert!(said.contains("Restored "), "{said}");
    assert!(said.contains(system::HOLDS_BACK), "{said}");
    let back = engine(&new).await;
    let data = back.snapshot().1;
    assert!(data.app("shop").is_some(), "the app came back");
    assert!(data.system.holds_back());
}

#[test]
fn a_key_that_is_not_there_is_said_plainly() {
    let empty = dir("no-key");
    let output = havn(&["key:export", "--data-dir", empty.to_str().unwrap()]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Is this the server Havn runs on"));
}
