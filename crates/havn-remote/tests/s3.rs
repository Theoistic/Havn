//! The carrier against Havn's own object store over real HTTP, and against
//! servers that are down, slow, busy or full of nonsense.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use havn_engine::Remote as _;
use havn_engine::remote::{Files, Place, Secret};
use havn_remote::{Carrier, Patience};
use havn_storage::{Access, BucketRule, KeyRule, Options, Storage};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

use self::support::{Scratch, names};

/// Havn's object store with a bucket called `backups` and a key for it.
/// Answers with its address.
async fn store(root: &std::path::Path) -> String {
    let storage = Storage::open(root, Options::default()).unwrap();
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
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = storage.serve(listener, std::future::pending()).await;
    });
    format!("http://{address}")
}

fn place(endpoint: &str) -> Place {
    Place::S3 {
        endpoint: Some(endpoint.to_owned()),
        region: "us-east-1".to_owned(),
        bucket: "backups".to_owned(),
        prefix: "havn/one".to_owned(),
        access_key: "KEY".to_owned(),
        secret_key: Secret("the-secret".to_owned()),
    }
}

fn hurried() -> Carrier {
    Carrier {
        patience: Patience {
            tries: 3,
            first_wait: Duration::from_millis(5),
            answer: Duration::from_secs(1),
        },
    }
}

async fn open(place: &Place) -> Box<dyn Files> {
    hurried().open(place).await.unwrap().files
}

/// For much at once, on a disk that others keep busy.
async fn open_with_time(place: &Place) -> Box<dyn Files> {
    Carrier::default().open(place).await.unwrap().files
}

#[tokio::test(flavor = "multi_thread")]
async fn files_go_there_and_come_back_and_are_listed_and_deleted() {
    let scratch = Scratch::new();
    let endpoint = store(&scratch.path("store")).await;
    let files = open(&place(&endpoint)).await;
    assert_eq!(files.list("").await, Ok(Vec::new()));

    let small = scratch.file("small", b"one + one");
    files.put(&small, "databases/shop/1.dump").await.unwrap();
    files
        .put(&small, "databases/shop/a b+c.dump")
        .await
        .unwrap();
    files.put(&small, "top").await.unwrap();
    let empty = scratch.file("empty", b"");
    files
        .put(&empty, "databases/shop/deep/empty")
        .await
        .unwrap();

    // Only what is right in the folder, by its name there.
    assert_eq!(
        names(&*files, "databases/shop").await,
        [("1.dump".to_owned(), 9), ("a b+c.dump".to_owned(), 9)]
    );
    assert_eq!(names(&*files, "").await, [("top".to_owned(), 9)]);
    assert_eq!(names(&*files, "databases/shop/deep").await.len(), 1);

    let back = scratch.path("back");
    files.get("databases/shop/a b+c.dump", &back).await.unwrap();
    assert_eq!(std::fs::read(&back).unwrap(), b"one + one");
    files.get("databases/shop/deep/empty", &back).await.unwrap();
    assert_eq!(std::fs::read(&back).unwrap(), b"");

    // The same name again holds the newer file.
    let other = scratch.file("other", b"two");
    files.put(&other, "top").await.unwrap();
    files.get("top", &back).await.unwrap();
    assert_eq!(std::fs::read(&back).unwrap(), b"two");

    files.delete("top").await.unwrap();
    files.delete("top").await.unwrap();
    assert_eq!(names(&*files, "").await, []);
    assert_eq!(
        files.get("top", &back).await,
        Err("top: it answered 404 Not Found: The specified key does not exist".to_owned())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_large_file_goes_in_parts() {
    let scratch = Scratch::new();
    let endpoint = store(&scratch.path("store")).await;
    let files = open_with_time(&place(&endpoint)).await;
    let bytes: Vec<u8> = (0..17 * 1024 * 1024_u32)
        .map(|at| (at % 251) as u8)
        .collect();
    let large = scratch.file("large", &bytes);
    files.put(&large, "large").await.unwrap();
    assert_eq!(
        names(&*files, "").await,
        [("large".to_owned(), bytes.len() as u64)]
    );
    let back = scratch.path("back");
    files.get("large", &back).await.unwrap();
    assert!(std::fs::read(&back).unwrap() == bytes);
}

/// The uploads in parts the store in `root` keeps for somebody to finish.
fn unfinished(root: &std::path::Path) -> usize {
    let bucket = root.join("buckets").join("bucket-backups");
    let generations = std::fs::read_dir(bucket).unwrap().flatten();
    let uploads = generations.flat_map(|entry| {
        let uploads = std::fs::read_dir(entry.path().join("uploads"));
        uploads.into_iter().flatten().flatten()
    });
    // It has begun once it is written down what it will become.
    let begun = uploads.filter(|upload| upload.path().join("upload.json").exists());
    begun.count()
}

#[tokio::test(flavor = "multi_thread")]
async fn what_an_upload_that_was_cut_off_left_is_given_up() {
    let scratch = Scratch::new();
    let root = scratch.path("store");
    let endpoint = store(&root).await;
    let files: Arc<dyn Files> = Arc::from(open_with_time(&place(&endpoint)).await);
    let large = scratch.file("large", &vec![7; 40 * 1024 * 1024]);
    // Havn stops while it sends: nobody is left to give the upload up.
    for (nth, name) in ["dumps/1", "other/1"].into_iter().enumerate() {
        let (sender, large) = (Arc::clone(&files), large.clone());
        let sending = tokio::spawn(async move { sender.put(&large, name).await });
        while unfinished(&root) == nth {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        sending.abort();
        assert!(sending.await.unwrap_err().is_cancelled());
    }

    files.clear_unfinished("dumps/").await.unwrap();
    assert_eq!(unfinished(&root), 1, "only those asked for");
    files.clear_unfinished("other/").await.unwrap();
    assert_eq!(unfinished(&root), 0);
    files.put(&large, "dumps/1").await.unwrap();
    files.clear_unfinished("dumps/").await.unwrap();
    assert_eq!(
        names(&*files, "dumps").await,
        [("1".to_owned(), 40 * 1024 * 1024)]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_of_more_than_one_page_is_whole() {
    let scratch = Scratch::new();
    let endpoint = store(&scratch.path("store")).await;
    let files: Arc<dyn Files> = Arc::from(open_with_time(&place(&endpoint)).await);
    let one = scratch.file("one", b"1");
    let mut sending = tokio::task::JoinSet::new();
    // A few at a time: a thousand connections at once are refused.
    for sender in 0..20 {
        let (files, one) = (Arc::clone(&files), one.clone());
        sending.spawn(async move {
            for number in (sender..1_003).step_by(20) {
                files.put(&one, &format!("many/{number}")).await.unwrap();
            }
        });
    }
    sending.join_all().await;
    let found: std::collections::BTreeSet<_> = names(&*files, "many").await.into_iter().collect();
    assert_eq!(found.len(), 1_003);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_key_secret_or_bucket_is_said_in_words_and_once() {
    let scratch = Scratch::new();
    let endpoint = store(&scratch.path("store")).await;
    let with = |bucket: &str, key: &str, secret: &str| Place::S3 {
        endpoint: Some(endpoint.clone()),
        region: "us-east-1".to_owned(),
        bucket: bucket.to_owned(),
        prefix: String::new(),
        access_key: key.to_owned(),
        secret_key: Secret(secret.to_owned()),
    };
    let why = |place: Place| async move { open(&place).await.list("").await.unwrap_err() };
    let unknown = why(with("backups", "WHO", "the-secret")).await;
    assert_eq!(unknown, "it does not know the access key");
    let secret = why(with("backups", "KEY", "another")).await;
    assert_eq!(
        secret,
        "it refused the signature: the secret does not belong to the access key"
    );
    let bucket = why(with("other", "KEY", "the-secret")).await;
    assert_eq!(bucket, "there is no bucket called other there");
    assert!(!format!("{:?}", with("b", "KEY", "the-secret")).contains("the-secret"));
}

/// A server that answers each request with the next of `answers`, and the
/// last of them from then on. Counts the requests.
async fn canned(answers: Vec<&'static str>) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let _ = stream.read(&mut [0; 16_384]).await;
            let at = count.fetch_add(1, Ordering::SeqCst).min(answers.len() - 1);
            let _ = stream.write_all(answers[at].as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    (format!("http://{address}"), asked)
}

const BUSY: &str = "HTTP/1.1 503 Slow Down\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";

#[tokio::test(flavor = "multi_thread")]
async fn what_may_pass_is_tried_again_and_what_does_not_is_given_up() {
    let scratch = Scratch::new();
    let file = scratch.file("file", b"x");
    let fine = "HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
    let (endpoint, asked) = canned(vec![BUSY, "", fine]).await;
    open(&place(&endpoint)).await.put(&file, "f").await.unwrap();
    assert_eq!(asked.load(Ordering::SeqCst), 3);

    let (endpoint, asked) = canned(vec![BUSY]).await;
    let why = open(&place(&endpoint)).await.put(&file, "f").await;
    assert_eq!(why, Err("it answered 503 Service Unavailable".to_owned()));
    assert_eq!(asked.load(Ordering::SeqCst), 3);

    let refused = "HTTP/1.1 403 Forbidden\r\nconnection: close\r\n\r\n<Error><Code>AccessDenied</Code><Message>no.</Message></Error>";
    let (endpoint, asked) = canned(vec![refused]).await;
    let why = open(&place(&endpoint)).await.put(&file, "f").await;
    assert_eq!(
        why,
        Err("the access key may not do this in the bucket backups".to_owned())
    );
    assert_eq!(asked.load(Ordering::SeqCst), 1, "a refusal stays one");
}

#[tokio::test(flavor = "multi_thread")]
async fn nonsense_silence_and_half_a_file_are_failures() {
    let scratch = Scratch::new();
    let back = scratch.path("back");
    let nonsense =
        "HTTP/1.1 200 OK\r\ncontent-length: 13\r\nconnection: close\r\n\r\n<html>welcome";
    let (endpoint, _) = canned(vec![nonsense]).await;
    let listed = open(&place(&endpoint)).await.list("").await;
    assert!(listed.is_err(), "{listed:?}");

    let half = "HTTP/1.1 200 OK\r\ncontent-length: 99\r\nconnection: close\r\n\r\nhalf";
    let (endpoint, asked) = canned(vec![half]).await;
    let got = open(&place(&endpoint)).await.get("f", &back).await;
    assert_eq!(
        got,
        Err("f: the connection broke off while it answered".to_owned())
    );
    assert_eq!(asked.load(Ordering::SeqCst), 3);

    // Takes the connection and says nothing.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let why = open(&place(&endpoint)).await.list("").await.unwrap_err();
    assert_eq!(why, "it did not answer within 1 seconds");

    drop(listener);
    // Windows asks a closed port for two seconds before it says so.
    let mut carrier = hurried();
    carrier.patience.answer = Duration::from_secs(10);
    let opened = carrier.open(&place(&endpoint)).await.unwrap();
    let why = opened.files.list("").await.unwrap_err();
    assert!(why.starts_with("it cannot be connected to: "), "{why}");
    assert!(!why.contains("havn/one"), "{why}");
}
