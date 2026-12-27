//! What tests of the executable share.

#![allow(dead_code)] // each test file uses its own part of this

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Mutex;

use havn_storage::{Access, BucketRule, KeyRule, Options, Storage};

thread_local! {
    /// The folders of the test that runs on this thread. They go with it.
    static FOLDERS: Folders = const { Folders(RefCell::new(Vec::new())) };
}

struct Folders(RefCell<Vec<PathBuf>>);

impl Drop for Folders {
    fn drop(&mut self) {
        for folder in self.0.take() {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

/// An empty folder of the test's own, gone after its end.
pub fn dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("havn-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    FOLDERS.with(|folders| folders.0.borrow_mut().push(dir.clone()));
    dir
}

/// A port of this computer that nothing listens on. The system may offer one
/// again as soon as it is free, so no two tests are given the same.
pub fn free_port() -> u16 {
    static GIVEN: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());
    loop {
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        if GIVEN.lock().unwrap().insert(port) {
            return port;
        }
    }
}

/// An object store with a bucket called `backups`, as an S3 provider would
/// have one, kept in the folder `name`. Answers with its address. Its key is
/// `KEY`, with `the-secret`.
pub async fn object_store(name: &str) -> String {
    let storage = Storage::open(&dir(name), Options::default()).unwrap();
    storage.grant(Access {
        buckets: vec![BucketRule {
            name: "backups".to_owned(),
            limit: None,
            public: false,
        }],
        keys: vec![KeyRule {
            id: "KEY".to_owned(),
            secret: "the-secret".to_owned(),
            bucket: Some("backups".to_owned()),
            read_only: false,
        }],
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = storage.serve(listener, std::future::pending()).await;
    });
    endpoint
}
