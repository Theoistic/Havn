//! A release of Havn on a web server, for the tests of what reads one.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use havn_release::{
    LIST, PublicKey, Release, ReleaseKey, SIGNATURE, Scale, Source, program_file, system,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

pub const VERSION: &str = "99.0.0";
pub const PROGRAM: &[u8] = b"a new version of Havn";

/// What the web server answers for each path; anything else is not found.
pub type Files = BTreeMap<String, Vec<u8>>;

/// The path of the program for this system.
pub fn program() -> String {
    format!("havn/{}", program_file(VERSION, &system()))
}

/// The files of a signed release of [`PROGRAM`] for this system, whose list
/// `edit` may change before it is signed.
pub fn release(key: &ReleaseKey, edit: impl FnOnce(&mut Release)) -> Files {
    release_of(key, PROGRAM, edit)
}

pub fn release_of(key: &ReleaseKey, bytes: &[u8], edit: impl FnOnce(&mut Release)) -> Files {
    let mut scale = Scale::default();
    scale.add(bytes);
    let file = program_file(VERSION, &system());
    let mut release = Release {
        version: VERSION.to_owned(),
        note: "Faster deploys".to_owned(),
        programs: [(system(), scale.program(file))].into(),
    };
    edit(&mut release);
    let (list, signature) = release.sign(key).unwrap();
    Files::from([
        (format!("havn/{LIST}"), list),
        (format!("havn/{SIGNATURE}"), signature.into_bytes()),
        (program(), bytes.to_vec()),
    ])
}

/// Serves `files` on this machine for as long as the test runs: where to
/// look for them, trusting `key`. They are at `latest` too, which leads to
/// them as GitHub's `releases/latest/download` does.
pub async fn serve(key: PublicKey, files: Files) -> Source {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let feed = format!("http://{}/havn", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut asked = Vec::new();
            while !asked.ends_with(b"\r\n\r\n") {
                asked.push(stream.read_u8().await.unwrap());
            }
            let asked = String::from_utf8(asked).unwrap();
            let path = asked.split(' ').nth(1).unwrap().trim_start_matches('/');
            if let Some(file) = path.strip_prefix("latest/") {
                let head = format!(
                    "HTTP/1.1 302 Found\r\nlocation: /havn/{file}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                );
                stream.write_all(head.as_bytes()).await.unwrap();
                continue;
            }
            let (status, body) = match files.get(path) {
                Some(body) => ("200 OK", body.as_slice()),
                None => ("404 Not Found", b"".as_slice()),
            };
            // A file called `cut` breaks off in the middle.
            let length = body.len() + usize::from(path.ends_with("cut"));
            let head = format!(
                "HTTP/1.1 {status}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n"
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(body).await.unwrap();
        }
    });
    Source { key, feed }
}
