//! The object store over real HTTP, spoken to the way S3 clients do: each
//! request signed with AWS Signature Version 4, in the header or in a
//! presigned address.

#![allow(clippy::unwrap_used)]

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use havn_storage::{Access, BucketRule, KeyRule, Options, Storage};
use http_body_util::{BodyExt as _, Full};
use hyper::{Method, Request, StatusCode};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use s3s::crypto::{Checksum as _, Sha256};

/// A folder of its own for one test, removed when the test ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("havn-storage-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A key as a client holds it.
#[derive(Clone)]
struct Key {
    id: &'static str,
    secret: &'static str,
}

const WRITER: Key = Key {
    id: "HAVNWRITER",
    secret: "writer-secret-0123456789",
};
const READER: Key = Key {
    id: "HAVNREADER",
    secret: "reader-secret-0123456789",
};
const OTHER: Key = Key {
    id: "HAVNOTHER",
    secret: "other-secret-0123456789",
};

fn access(public: bool, limit: Option<u64>) -> Access {
    let key = |key: &Key, bucket: &str, read_only| KeyRule {
        id: key.id.to_owned(),
        secret: key.secret.to_owned(),
        bucket: Some(bucket.to_owned()),
        read_only,
    };
    Access {
        buckets: vec![
            BucketRule {
                name: "media".to_owned(),
                limit,
                public,
            },
            BucketRule {
                name: "exports".to_owned(),
                limit: None,
                public: false,
            },
        ],
        keys: vec![
            key(&WRITER, "media", false),
            key(&READER, "media", true),
            key(&OTHER, "exports", false),
        ],
    }
}

/// A running store and a client for it.
struct Server {
    storage: Storage,
    address: std::net::SocketAddr,
    client: Client<HttpConnector, Full<Bytes>>,
    stop: tokio::sync::oneshot::Sender<()>,
    serving: tokio::task::JoinHandle<()>,
}

impl Server {
    async fn start(root: &std::path::Path) -> Self {
        let storage = Storage::open(root, Options { min_part_size: 4 }).unwrap();
        // Makes both buckets.
        storage.grant(access(false, None));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let serving = tokio::spawn({
            let storage = storage.clone();
            async move {
                storage
                    .serve(listener, async {
                        let _ = stopped.await;
                    })
                    .await
                    .unwrap();
            }
        });
        Self {
            storage,
            address,
            client: Client::builder(TokioExecutor::new()).build_http(),
            stop,
            serving,
        }
    }

    async fn stop(self) {
        let _ = self.stop.send(());
        self.serving.await.unwrap();
    }

    /// Sends a request signed with `key` (or none), and returns the status
    /// and body.
    async fn send(
        &self,
        key: Option<&Key>,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: &[u8],
        headers: &[(&str, &str)],
    ) -> (StatusCode, hyper::HeaderMap, Bytes) {
        let host = self.address.to_string();
        let mut builder = Request::builder().method(method.clone()).uri(format!(
            "http://{host}{}{}",
            encode_path(path),
            query_string(query)
        ));
        let mut signed: Vec<(String, String)> = headers
            .iter()
            .map(|(name, value)| (name.to_lowercase(), (*value).to_owned()))
            .collect();
        if let Some(key) = key {
            let payload = hex(&Sha256::checksum(body));
            let stamp = Stamp::now();
            signed.push(("host".to_owned(), host.clone()));
            signed.push(("x-amz-content-sha256".to_owned(), payload.clone()));
            signed.push(("x-amz-date".to_owned(), stamp.long.clone()));
            let authorization =
                authorization(key, &stamp, method.as_str(), path, query, &signed, &payload);
            builder = builder.header("authorization", authorization);
        }
        for (name, value) in &signed {
            if name != "host" {
                builder = builder.header(name.as_str(), value.as_str());
            }
        }
        let response = self
            .client
            .request(
                builder
                    .body(Full::new(Bytes::copy_from_slice(body)))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, headers, bytes)
    }

    async fn put(&self, key: &Key, bucket: &str, object: &str, body: &[u8]) -> StatusCode {
        self.send(
            Some(key),
            Method::PUT,
            &format!("/{bucket}/{object}"),
            &[],
            body,
            &[],
        )
        .await
        .0
    }

    /// What a HEAD of `object` answers in `names`; `-` where it has none.
    async fn shown(&self, object: &str, names: &[&str]) -> Vec<String> {
        let path = format!("/media/{object}");
        let (status, headers, _) = self
            .send(Some(&WRITER), Method::HEAD, &path, &[], b"", &[])
            .await;
        assert_eq!(status, StatusCode::OK, "{object}");
        let value = |name: &&str| {
            headers
                .get(*name)
                .map_or("-", |value| value.to_str().unwrap())
        };
        names.iter().map(value).map(str::to_owned).collect()
    }

    async fn get(&self, key: Option<&Key>, bucket: &str, object: &str) -> (StatusCode, Bytes) {
        let (status, _, body) = self
            .send(
                key,
                Method::GET,
                &format!("/{bucket}/{object}"),
                &[],
                b"",
                &[],
            )
            .await;
        (status, body)
    }

    async fn list(&self, key: &Key, bucket: &str, query: &[(&str, &str)]) -> (StatusCode, String) {
        let mut query = query.to_vec();
        query.push(("list-type", "2"));
        let (status, _, body) = self
            .send(
                Some(key),
                Method::GET,
                &format!("/{bucket}"),
                &query,
                b"",
                &[],
            )
            .await;
        (status, String::from_utf8(body.to_vec()).unwrap())
    }
}

#[tokio::test]
async fn objects_go_in_and_come_out_as_they_went_in() {
    let scratch = Scratch::new();
    let server = Server::start(&scratch.0).await;

    let picture: Vec<u8> = (0..70_000u32).map(|n| (n % 251) as u8).collect();
    assert_eq!(
        server
            .put(&WRITER, "media", "photos/cat.jpg", &picture)
            .await,
        StatusCode::OK
    );
    assert_eq!(
        server
            .put(&WRITER, "media", "photos/dog.jpg", b"woof")
            .await,
        StatusCode::OK
    );
    assert_eq!(
        server.put(&WRITER, "media", "notes.txt", b"hello").await,
        StatusCode::OK
    );

    let (status, body) = server.get(Some(&WRITER), "media", "photos/cat.jpg").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body.as_ref(),
        picture.as_slice(),
        "the bytes come back as they went in"
    );

    let (status, _, part) = server
        .send(
            Some(&WRITER),
            Method::GET,
            "/media/photos/cat.jpg",
            &[],
            b"",
            &[("range", "bytes=100-199")],
        )
        .await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.as_ref(), &picture[100..200]);

    let (status, listing) = server
        .list(&WRITER, "media", &[("prefix", "photos/")])
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        listing.contains("<Key>photos/cat.jpg</Key>")
            && listing.contains("<Key>photos/dog.jpg</Key>")
    );
    assert!(!listing.contains("notes.txt"));
    let (_, folders) = server.list(&WRITER, "media", &[("delimiter", "/")]).await;
    assert!(
        folders.contains("<Prefix>photos/</Prefix>") && folders.contains("<Key>notes.txt</Key>")
    );

    let usage = server.storage.usage()["media"];
    assert_eq!(
        (usage.objects, usage.bytes),
        (3, picture.len() as u64 + 4 + 5)
    );

    let (status, _, _) = server
        .send(
            Some(&WRITER),
            Method::DELETE,
            "/media/photos/dog.jpg",
            &[],
            b"",
            &[],
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        server.get(Some(&WRITER), "media", "photos/dog.jpg").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(server.storage.usage()["media"].objects, 2);

    // What was stored is read back by the next start.
    server.stop().await;
    let again = Server::start(&scratch.0).await;
    assert_eq!(again.storage.usage()["media"].objects, 2);
    assert_eq!(
        again
            .get(Some(&WRITER), "media", "notes.txt")
            .await
            .1
            .as_ref(),
        b"hello"
    );
    again.stop().await;
}

/// The headers of an upload that are given back, and one that is Havn's to
/// keep by another name.
const KEPT: [(&str, &str); 6] = [
    ("cache-control", "public, max-age=3600"),
    ("content-disposition", "attachment; filename=\"a.css\""),
    ("content-encoding", "gzip"),
    ("content-language", "fo"),
    ("expires", "Wed, 21 Oct 2026 07:28:00 GMT"),
    ("x-amz-meta-color", "blue"),
];

#[tokio::test]
async fn the_headers_of_an_upload_are_given_back() {
    let scratch = Scratch::new();
    let server = Server::start(&scratch.0).await;
    let names = KEPT.map(|(name, _)| name);
    let sent = KEPT.map(|(_, value)| value.to_owned());
    let put = async |path: &str, headers: &[(&str, &str)]| {
        server
            .send(Some(&WRITER), Method::PUT, path, &[], b"hello", headers)
            .await
    };
    assert_eq!(put("/media/a.css", &KEPT).await.0, StatusCode::OK);
    assert_eq!(server.shown("a.css", &names).await, sent);
    let (_, got, _) = server
        .send(Some(&WRITER), Method::GET, "/media/a.css", &[], b"", &[])
        .await;
    assert_eq!(names.map(|name| got[name].to_str().unwrap()), sent);
    let other = [("response-cache-control", "no-store")];
    let (_, got, _) = server
        .send(Some(&WRITER), Method::GET, "/media/a.css", &other, b"", &[])
        .await;
    assert_eq!(got["cache-control"], "no-store", "as this one address asks");

    // A copy has them too, unless it is told others.
    let from = ("x-amz-copy-source", "/media/a.css");
    let (status, _, _) = put("/media/copy.css", &[from, ("cache-control", "no-cache")]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(server.shown("copy.css", &names).await, sent);
    let replace = [
        from,
        ("x-amz-metadata-directive", "REPLACE"),
        ("cache-control", "no-cache"),
    ];
    assert_eq!(put("/media/other.css", &replace).await.0, StatusCode::OK);
    let shown = server.shown("other.css", &names).await;
    assert_eq!(shown, ["no-cache", "-", "-", "-", "-", "-"]);

    // How a client sent it says nothing about the object.
    for (sent, kept) in [("aws-chunked", "-"), ("aws-chunked,br", "br")] {
        put("/media/chunked", &[("content-encoding", sent)]).await;
        assert_eq!(server.shown("chunked", &["content-encoding"]).await, [kept]);
    }

    let much = "x".repeat(8 * 1024 + 1);
    let (status, _, said) = put("/media/much", &[("cache-control", &much)]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let said = String::from_utf8(said.to_vec()).unwrap();
    assert!(said.contains("MetadataTooLarge"), "{said}");
    assert_eq!(
        server.get(Some(&WRITER), "media", "much").await.0,
        StatusCode::NOT_FOUND
    );
    server.stop().await;
    let server = Server::start(&scratch.0).await;
    assert_eq!(server.shown("a.css", &names).await, sent);
    server.stop().await;
}

#[tokio::test]
async fn what_havn_does_not_do_for_an_object_is_refused_and_not_passed_over() {
    let scratch = Scratch::new();
    let server = Server::start(&scratch.0).await;
    let put = async |object: &str, query: &[(&str, &str)], headers: &[(&str, &str)]| {
        let path = format!("/media/{object}");
        let sent = server.send(Some(&WRITER), Method::PUT, &path, query, b"x", headers);
        let (status, _, said) = sent.await;
        (status, String::from_utf8(said.to_vec()).unwrap())
    };
    let public = ("x-amz-acl", "public-read");
    for refused in [
        public,
        ("x-amz-grant-read", "uri=\"everyone\""),
        ("x-amz-storage-class", "GLACIER"),
        ("x-amz-server-side-encryption", "aws:kms"),
        ("x-amz-server-side-encryption-customer-algorithm", "AES256"),
        ("x-amz-tagging", "team=web"),
        ("x-amz-object-lock-mode", "COMPLIANCE"),
    ] {
        let copy = ("x-amz-copy-source", "/media/there");
        for (query, headers) in [
            (&[][..], &[refused][..]),
            // Where a presigned address has it.
            (&[refused], &[]),
            (&[], &[copy, refused]),
        ] {
            let (status, said) = put("refused", query, headers).await;
            assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{refused:?}: {said}");
            assert!(said.contains(refused.0), "{said}");
        }
        let (status, _, _) = server
            .send(
                Some(&WRITER),
                Method::POST,
                "/media/refused",
                &[("uploads", "")],
                b"",
                &[refused],
            )
            .await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{refused:?}");
    }
    assert_eq!(
        server.get(Some(&WRITER), "media", "refused").await.0,
        StatusCode::NOT_FOUND
    );

    let harmless = [
        ("x-amz-acl", "private"),
        ("x-amz-storage-class", "STANDARD"),
        ("x-amz-server-side-encryption", "AES256"),
    ];
    let (status, said) = put("there", &[], &harmless).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    // What it asks for is so already.
    server.storage.grant(access(true, None));
    assert_eq!(put("there", &[], &[public]).await.0, StatusCode::OK);
    server.stop().await;
}

#[tokio::test]
async fn keys_open_only_what_they_are_for() {
    let scratch = Scratch::new();
    let server = Server::start(&scratch.0).await;
    assert_eq!(
        server.put(&WRITER, "media", "a.txt", b"a").await,
        StatusCode::OK
    );

    let wrong = Key {
        id: WRITER.id,
        secret: "not-the-secret",
    };
    assert_eq!(
        server.get(Some(&wrong), "media", "a.txt").await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server.get(None, "media", "a.txt").await.0,
        StatusCode::FORBIDDEN,
        "no key, private bucket"
    );
    assert_eq!(
        server.get(Some(&OTHER), "media", "a.txt").await.0,
        StatusCode::FORBIDDEN,
        "a key for another bucket"
    );

    assert_eq!(
        server.get(Some(&READER), "media", "a.txt").await.0,
        StatusCode::OK
    );
    assert_eq!(
        server.put(&READER, "media", "b.txt", b"b").await,
        StatusCode::FORBIDDEN,
        "a read-only key cannot write"
    );
    let (status, _, _) = server
        .send(Some(&READER), Method::DELETE, "/media/a.txt", &[], b"", &[])
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, _) = server
        .send(Some(&WRITER), Method::PUT, "/newbucket", &[], b"", &[])
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "buckets are made in Havn, not over S3"
    );
    // rclone asks for the bucket to be made before it uploads.
    for (key, expected) in [
        (&WRITER, "BucketAlreadyOwnedByYou"),
        (&READER, "AccessDenied"),
        (&OTHER, "AccessDenied"),
    ] {
        let sent = server.send(Some(key), Method::PUT, "/media", &[], b"", &[]);
        let said = String::from_utf8(sent.await.2.to_vec()).unwrap();
        assert!(said.contains(expected), "{said}");
    }

    let (_, _, buckets) = server
        .send(Some(&WRITER), Method::GET, "/", &[], b"", &[])
        .await;
    let buckets = String::from_utf8(buckets.to_vec()).unwrap();
    assert!(buckets.contains("<Name>media</Name>") && !buckets.contains("exports"));
    // A signature that checks out counts as use, whatever was refused.
    assert_eq!(
        server.storage.take_used(),
        [OTHER.id, READER.id, WRITER.id].map(str::to_owned).into()
    );

    // Revoked: refused from the next request on.
    let mut revoked = access(false, None);
    revoked.keys.retain(|key| key.id != WRITER.id);
    server.storage.grant(revoked);
    assert_eq!(
        server.get(Some(&WRITER), "media", "a.txt").await.0,
        StatusCode::FORBIDDEN
    );
    server.stop().await;
}

#[tokio::test]
async fn keys_that_look_like_paths_stay_inside_the_bucket() {
    let scratch = Scratch::new();
    let root = scratch.0.join("storage");
    let server = Server::start(&root).await;
    let long = "k/".repeat(500);
    let tricky = [
        "../../x",
        "/etc/passwd",
        "..\\..\\y",
        "a/../../z",
        "con",
        "trailing.",
        "ü/日本.txt",
        long.as_str(),
    ];
    for key in tricky {
        assert_eq!(
            server.put(&WRITER, "media", key, key.as_bytes()).await,
            StatusCode::OK,
            "{key}"
        );
        assert_eq!(
            server.get(Some(&WRITER), "media", key).await.1.as_ref(),
            key.as_bytes(),
            "{key}"
        );
    }
    let too_long = "k".repeat(1025);
    assert_eq!(
        server.put(&WRITER, "media", &too_long, b"x").await,
        StatusCode::BAD_REQUEST
    );

    // Nothing was written outside the store's own folder, and inside it
    // only the bucket folders exist.
    let beside: Vec<_> = std::fs::read_dir(&scratch.0)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    assert_eq!(beside, ["storage"]);
    let inside: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    assert_eq!(inside, ["buckets"]);
    assert_eq!(server.storage.usage()["media"].objects, tricky.len() as u64);
    server.stop().await;
}

#[tokio::test]
async fn a_multipart_upload_comes_back_whole() {
    let scratch = Scratch::new();
    let server = Server::start(&scratch.0).await;
    let path = "/media/big.bin";
    let (status, _, started) = server
        .send(
            Some(&WRITER),
            Method::POST,
            path,
            &[("uploads", "")],
            b"",
            &KEPT,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let started = String::from_utf8(started.to_vec()).unwrap();
    let id = between(&started, "<UploadId>", "</UploadId>");

    let parts: [&[u8]; 3] = [b"first part ", b"second part ", b"end"];
    let mut etags = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        let number = (index + 1).to_string();
        let (status, headers, _) = server
            .send(
                Some(&WRITER),
                Method::PUT,
                path,
                &[("partNumber", &number), ("uploadId", &id)],
                part,
                &[],
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        etags.push(headers["etag"].to_str().unwrap().to_owned());
    }
    let (_, _, listed) = server
        .send(
            Some(&WRITER),
            Method::GET,
            path,
            &[("uploadId", &id)],
            b"",
            &[],
        )
        .await;
    assert_eq!(
        String::from_utf8(listed.to_vec())
            .unwrap()
            .matches("<Part>")
            .count(),
        3
    );

    let chosen: String = etags
        .iter()
        .enumerate()
        .map(|(index, etag)| {
            format!(
                "<Part><PartNumber>{}</PartNumber><ETag>{etag}</ETag></Part>",
                index + 1
            )
        })
        .collect();
    let finish = format!("<CompleteMultipartUpload>{chosen}</CompleteMultipartUpload>");
    let (status, _, done) = server
        .send(
            Some(&WRITER),
            Method::POST,
            path,
            &[("uploadId", &id)],
            finish.as_bytes(),
            &[],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&done));
    assert!(
        String::from_utf8(done.to_vec()).unwrap().contains("-3"),
        "a multipart ETag names its parts"
    );

    let (_, whole) = server.get(Some(&WRITER), "media", "big.bin").await;
    assert_eq!(whole.as_ref(), parts.concat().as_slice());
    assert_eq!(
        server.shown("big.bin", &KEPT.map(|(name, _)| name)).await,
        KEPT.map(|(_, value)| value)
    );

    // An upload that is given up leaves nothing.
    let (_, _, started) = server
        .send(
            Some(&WRITER),
            Method::POST,
            "/media/gone.bin",
            &[("uploads", "")],
            b"",
            &[],
        )
        .await;
    let id = between(
        std::str::from_utf8(&started).unwrap(),
        "<UploadId>",
        "</UploadId>",
    );
    let (status, _, _) = server
        .send(
            Some(&WRITER),
            Method::DELETE,
            "/media/gone.bin",
            &[("uploadId", &id)],
            b"",
            &[],
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(server.storage.usage()["media"].objects, 1);
    server.stop().await;
}

#[tokio::test]
async fn uploads_that_were_left_are_listed_until_they_are_given_up() {
    let scratch = Scratch::new();
    let server = Server::start(&scratch.0).await;
    for key in ["a/1.bin", "a/2.bin", "a/b/3.bin", "c.bin"] {
        let path = format!("/media/{key}");
        let begun = [("uploads", "")];
        let (status, _, _) = server
            .send(Some(&WRITER), Method::POST, &path, &begun, b"", &[])
            .await;
        assert_eq!(status, StatusCode::OK);
    }
    let list = async |query: &[(&str, &str)]| {
        let (status, listed) = server.list(&WRITER, "media", query).await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        listed
    };
    let keys = |listed: &str| -> Vec<String> {
        let keys = listed.split("<Key>").skip(1);
        keys.map(|rest| rest.split_once('<').unwrap().0.to_owned())
            .collect()
    };

    let all = list(&[("uploads", "")]).await;
    assert_eq!(keys(&all), ["a/1.bin", "a/2.bin", "a/b/3.bin", "c.bin"]);
    let folder = [("delimiter", "/"), ("prefix", "a/"), ("uploads", "")];
    let folder = list(&folder).await;
    assert_eq!(keys(&folder), ["a/1.bin", "a/2.bin"]);
    assert!(folder.contains("<Prefix>a/b/</Prefix>"), "{folder}");

    // A page at a time, each from where the one before ended.
    let mut found = Vec::new();
    let mut from = (String::new(), String::new());
    loop {
        let page = list(&[
            ("key-marker", &from.0),
            ("max-uploads", "3"),
            ("upload-id-marker", &from.1),
            ("uploads", ""),
        ])
        .await;
        found.extend(keys(&page));
        if !page.contains("<IsTruncated>true</IsTruncated>") {
            break;
        }
        from = (
            between(&page, "<NextKeyMarker>", "</NextKeyMarker>"),
            between(&page, "<NextUploadIdMarker>", "</NextUploadIdMarker>"),
        );
    }
    assert_eq!(found, keys(&all));

    let id = between(&all, "<UploadId>", "</UploadId>");
    let given_up = [("uploadId", id.as_str())];
    let path = "/media/a/1.bin";
    let (status, _, _) = server
        .send(Some(&WRITER), Method::DELETE, path, &given_up, b"", &[])
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let left = list(&[("uploads", "")]).await;
    assert_eq!(keys(&left), ["a/2.bin", "a/b/3.bin", "c.bin"]);
    server.stop().await;
}

#[tokio::test]
async fn limits_public_buckets_presigned_addresses_and_emptying() {
    let scratch = Scratch::new();
    let server = Server::start(&scratch.0).await;
    server.storage.grant(access(true, Some(10)));
    assert_eq!(
        server.put(&WRITER, "media", "small", b"12345678").await,
        StatusCode::OK
    );
    assert_eq!(
        server.put(&WRITER, "media", "more", b"12345").await,
        StatusCode::BAD_REQUEST,
        "past the limit"
    );
    assert_eq!(
        server.put(&WRITER, "media", "small", b"1234567890").await,
        StatusCode::OK,
        "replacing counts what it replaces"
    );

    // Public: anyone reads an object, nobody lists or writes without a key.
    assert_eq!(
        server.get(None, "media", "small").await.1.as_ref(),
        b"1234567890"
    );
    let (status, _, _) = server
        .send(None, Method::GET, "/media", &[("list-type", "2")], b"", &[])
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = server
        .send(None, Method::PUT, "/media/anon", &[], b"x", &[])
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A presigned address works without a header, and not once changed.
    let address = presign(&WRITER, &server.address.to_string(), "/media/small", 300);
    let fetch = |address: String| {
        let client = server.client.clone();
        async move {
            let request = Request::get(address).body(Full::new(Bytes::new())).unwrap();
            let response = client.request(request).await.unwrap();
            (
                response.status(),
                response.into_body().collect().await.unwrap().to_bytes(),
            )
        }
    };
    let (status, body) = fetch(address.clone()).await;
    assert_eq!(
        (status, body.as_ref()),
        (StatusCode::OK, b"1234567890".as_ref())
    );
    assert_eq!(
        fetch(address.replace("small", "smalk")).await.0,
        StatusCode::FORBIDDEN
    );

    // Emptying is at once; deleting needs it empty.
    assert!(matches!(
        server.storage.delete("media"),
        Err(havn_storage::Error::NotEmpty)
    ));
    assert_eq!(server.storage.empty("media").unwrap(), 1);
    assert_eq!(server.storage.usage()["media"].objects, 0);
    assert_eq!(
        server.get(Some(&WRITER), "media", "small").await.0,
        StatusCode::NOT_FOUND
    );
    server.storage.delete("media").unwrap();
    assert!(!server.storage.usage().contains_key("media"));
    server.stop().await;
}

#[tokio::test]
async fn a_bucket_is_deleted_while_something_in_it_is_still_open() {
    let scratch = Scratch::new();
    let server = Server::start(&scratch.0).await;
    let folder = scratch.0.join("buckets/bucket-media");
    server.put(&WRITER, "media", "old", b"old").await;
    server.storage.empty("media").unwrap();
    // Such as an upload coming in: Windows neither moves nor removes the
    // folders above an open file.
    let generation = std::fs::read_to_string(folder.join("generation")).unwrap();
    let upload = folder.join(generation).join("tmp/upload");
    let open = std::fs::File::create(&upload).unwrap();
    server.storage.delete("media").unwrap();
    assert!(!server.storage.usage().contains_key("media"));
    assert_eq!(
        server.get(Some(&WRITER), "media", "old").await.0,
        StatusCode::NOT_FOUND
    );

    // The name is free again at once, for a bucket that starts empty.
    server.storage.create("media").unwrap();
    assert_eq!(server.storage.usage()["media"].objects, 0);
    assert_eq!(
        server.put(&WRITER, "media", "new", b"new").await,
        StatusCode::OK
    );
    server.storage.sweep();
    assert_eq!(
        server.get(Some(&WRITER), "media", "new").await.1.as_ref(),
        b"new"
    );
    drop(open);

    // Deleted for good: a start does not bring it back, and its folder goes.
    server.storage.empty("media").unwrap();
    server.storage.delete("media").unwrap();
    server.stop().await;
    let again = Storage::open(&scratch.0, Options::default()).unwrap();
    assert!(!again.usage().contains_key("media"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while folder.exists() {
        assert!(std::time::Instant::now() < deadline, "the folder stays");
        again.sweep();
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_bucket_with_a_damaged_marker_says_so_and_the_others_are_served() {
    let scratch = Scratch::new();
    let server = Server::start(&scratch.0).await;
    server.put(&WRITER, "media", "a.txt", b"hello").await;
    server.stop().await;
    let marker = scratch.0.join("buckets/bucket-media/generation");
    let generation = std::fs::read(&marker).unwrap();
    std::fs::write(&marker, "").unwrap();

    let server = Server::start(&scratch.0).await;
    let (status, said) = server.list(&WRITER, "media", &[]).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(said.contains("could not read this bucket"), "{said}");
    assert_eq!(
        server.put(&WRITER, "media", "b.txt", b"new").await,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(
        server.put(&OTHER, "exports", "b.txt", b"new").await,
        StatusCode::OK
    );
    server.stop().await;

    std::fs::write(&marker, generation).unwrap();
    let server = Server::start(&scratch.0).await;
    assert_eq!(
        server.get(Some(&WRITER), "media", "a.txt").await.1.as_ref(),
        b"hello"
    );
    server.stop().await;
}

#[tokio::test]
async fn a_write_on_a_condition_is_refused_when_the_object_is_not_as_asked() {
    let scratch = Scratch::new();
    let server = Server::start(&scratch.0).await;
    let write = async |body: &[u8], headers: &[(&str, &str)]| {
        let (status, headers, _) = server
            .send(
                Some(&WRITER),
                Method::PUT,
                "/media/lock",
                &[],
                body,
                headers,
            )
            .await;
        let etag = headers.get("etag");
        (status, etag.map(|etag| etag.to_str().unwrap().to_owned()))
    };

    // Two clients take the same lock: the second is told it is taken.
    let only_new = [("if-none-match", "*")];
    let (status, first) = write(b"first", &only_new).await;
    assert_eq!(status, StatusCode::OK);
    let first = first.unwrap();
    assert_eq!(
        write(b"second", &only_new).await.0,
        StatusCode::PRECONDITION_FAILED
    );
    let copy = [("x-amz-copy-source", "/media/lock"), only_new[0]];
    assert_eq!(write(b"", &copy).await.0, StatusCode::PRECONDITION_FAILED);
    assert_eq!(
        server.get(Some(&WRITER), "media", "lock").await.1.as_ref(),
        b"first"
    );

    // Replacing what was read: only while it is still that.
    let as_read = [("if-match", first.as_str())];
    assert_eq!(write(b"changed", &as_read).await.0, StatusCode::OK);
    assert_eq!(
        write(b"lost update", &as_read).await.0,
        StatusCode::PRECONDITION_FAILED
    );
    assert_eq!(
        server.get(Some(&WRITER), "media", "lock").await.1.as_ref(),
        b"changed"
    );
    let (status, _, _) = server
        .send(
            Some(&WRITER),
            Method::PUT,
            "/media/missing",
            &[],
            b"x",
            &as_read,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Nothing of a refused upload is left lying.
    let bucket = scratch.0.join("buckets/bucket-media");
    let generation = std::fs::read_to_string(bucket.join("generation")).unwrap();
    let received = std::fs::read_dir(bucket.join(generation).join("tmp")).unwrap();
    assert_eq!(received.count(), 0);
    server.stop().await;
}

#[tokio::test]
async fn completing_a_multipart_upload_on_a_condition_keeps_the_parts_when_refused() {
    let scratch = Scratch::new();
    let server = Server::start(&scratch.0).await;
    let path = "/media/big.bin";
    let (_, _, started) = server
        .send(
            Some(&WRITER),
            Method::POST,
            path,
            &[("uploads", "")],
            b"",
            &[],
        )
        .await;
    let started = std::str::from_utf8(&started).unwrap();
    let id = between(started, "<UploadId>", "</UploadId>");
    let (_, headers, _) = server
        .send(
            Some(&WRITER),
            Method::PUT,
            path,
            &[("partNumber", "1"), ("uploadId", &id)],
            b"from parts",
            &[],
        )
        .await;
    let etag = headers["etag"].to_str().unwrap();
    let finish = format!(
        "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>{etag}</ETag></Part></CompleteMultipartUpload>"
    );
    let complete = async |headers: &[(&str, &str)]| {
        server
            .send(
                Some(&WRITER),
                Method::POST,
                path,
                &[("uploadId", &id)],
                finish.as_bytes(),
                headers,
            )
            .await
            .0
    };

    // Someone else was first.
    server.put(&WRITER, "media", "big.bin", b"first").await;
    assert_eq!(
        complete(&[("if-none-match", "*")]).await,
        StatusCode::PRECONDITION_FAILED
    );
    assert_eq!(
        server
            .get(Some(&WRITER), "media", "big.bin")
            .await
            .1
            .as_ref(),
        b"first"
    );
    assert_eq!(complete(&[]).await, StatusCode::OK);
    assert_eq!(
        server
            .get(Some(&WRITER), "media", "big.bin")
            .await
            .1
            .as_ref(),
        b"from parts"
    );
    server.stop().await;
}

// ---- a client's side of Signature Version 4 ----

const REGION: &str = "us-east-1";

struct Stamp {
    /// `20261220T101500Z`
    long: String,
    /// `20261220`
    day: String,
}

impl Stamp {
    fn now() -> Self {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let (days, rest) = (seconds / 86_400, seconds % 86_400);
        // Days since 1970 to a civil date (Howard Hinnant's algorithm).
        let z = days as i64 + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + i64::from(month <= 2);
        let day = format!("{year:04}{month:02}{day:02}");
        let long = format!(
            "{day}T{:02}{:02}{:02}Z",
            rest / 3_600,
            rest % 3_600 / 60,
            rest % 60
        );
        Self { long, day }
    }

    fn scope(&self) -> String {
        format!("{}/{REGION}/s3/aws4_request", self.day)
    }
}

fn authorization(
    key: &Key,
    stamp: &Stamp,
    method: &str,
    path: &str,
    query: &[(&str, &str)],
    headers: &[(String, String)],
    payload: &str,
) -> String {
    let mut headers = headers.to_vec();
    headers.sort();
    let names: Vec<&str> = headers.iter().map(|(name, _)| name.as_str()).collect();
    let canonical_headers: String = headers
        .iter()
        .map(|(name, value)| format!("{name}:{}\n", value.trim()))
        .collect();
    let request = format!(
        "{method}\n{}\n{}\n{canonical_headers}\n{}\n{payload}",
        encode_path(path),
        canonical_query(query),
        names.join(";")
    );
    format!(
        "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
        key.id,
        stamp.scope(),
        names.join(";"),
        signature(key, stamp, &request)
    )
}

/// A GET address for `path` that works for `seconds` without a header.
fn presign(key: &Key, host: &str, path: &str, seconds: u32) -> String {
    let stamp = Stamp::now();
    let credential = format!("{}/{}", key.id, stamp.scope());
    let expires = seconds.to_string();
    let query = [
        ("X-Amz-Algorithm", "AWS4-HMAC-SHA256"),
        ("X-Amz-Credential", credential.as_str()),
        ("X-Amz-Date", stamp.long.as_str()),
        ("X-Amz-Expires", expires.as_str()),
        ("X-Amz-SignedHeaders", "host"),
    ];
    let request = format!(
        "GET\n{}\n{}\nhost:{host}\n\nhost\nUNSIGNED-PAYLOAD",
        encode_path(path),
        canonical_query(&query)
    );
    format!(
        "http://{host}{}?{}&X-Amz-Signature={}",
        encode_path(path),
        canonical_query(&query),
        signature(key, &stamp, &request)
    )
}

fn signature(key: &Key, stamp: &Stamp, request: &str) -> String {
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        stamp.long,
        stamp.scope(),
        hex(&Sha256::checksum(request.as_bytes()))
    );
    let mut signing = hmac(
        format!("AWS4{}", key.secret).as_bytes(),
        stamp.day.as_bytes(),
    );
    for part in [REGION, "s3", "aws4_request"] {
        signing = hmac(&signing, part.as_bytes());
    }
    hex(&hmac(&signing, to_sign.as_bytes()))
}

fn hmac(key: &[u8], message: &[u8]) -> Vec<u8> {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::checksum(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let inner: Vec<u8> = block
        .iter()
        .map(|byte| byte ^ 0x36)
        .chain(message.iter().copied())
        .collect();
    let outer: Vec<u8> = block
        .iter()
        .map(|byte| byte ^ 0x5c)
        .chain(Sha256::checksum(&inner))
        .collect();
    Sha256::checksum(&outer).to_vec()
}

fn canonical_query(query: &[(&str, &str)]) -> String {
    let mut pairs: Vec<(String, String)> = query
        .iter()
        .map(|(name, value)| (encode(name, true), encode(value, true)))
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn query_string(query: &[(&str, &str)]) -> String {
    if query.is_empty() {
        String::new()
    } else {
        format!("?{}", canonical_query(query))
    }
}

fn encode_path(path: &str) -> String {
    encode(path, false)
}

/// Percent-encodes everything but the unreserved characters, and `/`
/// unless `slash` says to.
fn encode(text: &str, slash: bool) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            b'/' if !slash => "/".to_owned(),
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn between(text: &str, start: &str, end: &str) -> String {
    let from = text.find(start).unwrap() + start.len();
    let to = text[from..].find(end).unwrap() + from;
    text[from..to].to_owned()
}
