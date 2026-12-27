//! Files in a bucket of S3-compatible storage.

mod answers;

use std::error::Error as _;
use std::path::Path;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use bytes::Bytes;
use havn_engine::remote::{Files, Place, Secret, Stored, utc_stamp};
use havn_types::Timestamp;
use reqwest::{Method, Response, StatusCode, Url, header};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::time::timeout;

use self::answers::{Page, Refused, Started, Unfinished, read};
use crate::retry::{Patience, Trouble};
use crate::sign::{Request, Signer, encoded_path, encoded_query, hash};

/// A file up to this size goes in one request; a larger one in parts this
/// large, or larger where that would be more of them than S3 takes.
const PART: u64 = 16 * 1024 * 1024;
const MOST_PARTS: u64 = 10_000;
/// Slower than this many bytes a second, a connection counts as stuck.
const SLOWEST: u64 = 32 * 1024;

/// A bucket, and the folder in it that is Havn's.
pub struct Bucket {
    client: reqwest::Client,
    /// Without a path.
    server: Url,
    /// The bucket, where it is not in the server's name: `/backups`.
    root: String,
    bucket: String,
    prefix: String,
    region: String,
    access_key: String,
    secret_key: Secret,
    patience: Patience,
}

/// One request, which may be made several times.
struct Ask<'a> {
    method: Method,
    /// Encoded already.
    path: String,
    query: &'a [(&'a str, &'a str)],
    body: Bytes,
    hash: String,
}

impl Bucket {
    /// Asks nothing yet: the first request shows whether it is let in.
    pub fn new(place: &Place, patience: Patience) -> Result<Self, String> {
        let Place::S3 {
            endpoint,
            region,
            bucket,
            prefix,
            access_key,
            secret_key,
        } = place
        else {
            return Err("it is not S3 storage".to_owned());
        };
        let (server, root) = address(endpoint.as_deref(), region, bucket);
        let client = reqwest::Client::builder()
            .connect_timeout(patience.answer)
            // A signature is good for one address only.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| format!("no connection can be made: {error}"))?;
        Ok(Self {
            client,
            server: Url::parse(&server).map_err(|error| format!("{server}: {error}"))?,
            root,
            bucket: bucket.clone(),
            prefix: prefix.clone(),
            region: region.clone(),
            access_key: access_key.clone(),
            secret_key: secret_key.clone(),
            patience,
        })
    }

    /// `name` as the whole bucket knows it.
    fn key(&self, name: &str) -> String {
        if self.prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{}/{name}", self.prefix)
        }
    }

    fn ask<'a>(&self, method: Method, name: &str) -> Ask<'a> {
        self.ask_of_key(method, &self.key(name))
    }

    fn ask_of_key<'a>(&self, method: Method, key: &str) -> Ask<'a> {
        Ask {
            method,
            path: encoded_path(&format!("{}/{key}", self.root)),
            query: &[],
            body: Bytes::new(),
            hash: hash(b""),
        }
    }

    /// Asks the bucket itself.
    async fn read_of_bucket(&self, query: &[(&str, &str)]) -> Result<Bytes, String> {
        self.read(Ask {
            query,
            ..self.ask_of_key(Method::GET, "")
        })
        .await
    }

    /// Deletes what `ask` names. That it is gone already is as good.
    async fn delete_it(&self, ask: Ask<'_>) -> Result<(), String> {
        let deleted = self.patience.retry(|| async {
            match self.once(&ask).await {
                Err(trouble) if trouble.why.starts_with("it answered 404") => Ok(()),
                other => other.map(drop),
            }
        });
        deleted.await
    }

    async fn send(&self, ask: Ask<'_>) -> Result<Response, String> {
        self.patience.retry(|| self.once(&ask)).await
    }

    /// The same, for an answer that is read whole.
    async fn read(&self, ask: Ask<'_>) -> Result<Bytes, String> {
        let whole = || async {
            let answer = self.once(&ask).await?;
            let body = timeout(self.patience.answer, answer.bytes()).await;
            body.map_err(|_| self.silent())?.map_err(broken_off)
        };
        self.patience.retry(whole).await
    }

    async fn once(&self, ask: &Ask<'_>) -> Result<Response, Trouble> {
        let at = utc_stamp(Timestamp::from_system_time(SystemTime::now()));
        let query = encoded_query(ask.query);
        let mut url = self.server.clone();
        url.set_path(&ask.path);
        url.set_query(
            Some(&query)
                .filter(|query| !query.is_empty())
                .map(String::as_str),
        );
        let name = url.host_str().unwrap_or_default();
        let host = match url.port() {
            Some(port) => format!("{name}:{port}"),
            None => name.to_owned(),
        };
        let signer = Signer {
            access_key: &self.access_key,
            secret_key: &self.secret_key.0,
            region: &self.region,
            service: "s3",
        };
        let authorization = signer.authorization(&Request {
            method: ask.method.as_str(),
            host: &host,
            path: &ask.path,
            query: &query,
            body: &ask.hash,
            at: &at,
        });
        let request = self
            .client
            .request(ask.method.clone(), url)
            .header("x-amz-date", at)
            .header("x-amz-content-sha256", &ask.hash)
            .header(header::AUTHORIZATION, authorization)
            .body(ask.body.clone());
        let sending = Duration::from_secs(ask.body.len() as u64 / SLOWEST);
        let answer = timeout(self.patience.answer + sending, request.send())
            .await
            .map_err(|_| self.silent())?
            .map_err(unreachable)?;
        if answer.status().is_success() {
            Ok(answer)
        } else {
            Err(self.refused(answer).await)
        }
    }

    fn silent(&self) -> Trouble {
        let seconds = self.patience.answer.as_secs();
        Trouble::passing(format!("it did not answer within {seconds} seconds"))
    }

    /// What is wrong, when storage answers anything but yes.
    async fn refused(&self, answer: Response) -> Trouble {
        let status = answer.status();
        let body = timeout(self.patience.answer, answer.bytes()).await;
        let said = body
            .ok()
            .and_then(Result::ok)
            .and_then(|body| Refused::in_body(&body))
            .unwrap_or_default();
        let why = said.words(&self.bucket).unwrap_or_else(|| {
            let message = said.message.trim_end_matches('.');
            if message.is_empty() {
                format!("it answered {status}")
            } else {
                format!("it answered {status}: {message}")
            }
        });
        let passing = status.is_server_error()
            || status == StatusCode::TOO_MANY_REQUESTS
            || status == StatusCode::REQUEST_TIMEOUT;
        Trouble { why, passing }
    }

    async fn put_in_parts(&self, file: &Path, name: &str, size: u64) -> Result<(), String> {
        let started = self
            .read(Ask {
                query: &[("uploads", "")],
                ..self.ask(Method::POST, name)
            })
            .await?;
        let upload = read::<Started>(&started)
            .ok_or("it did not say how to send a file in parts")?
            .upload_id;
        let sent = self.send_parts(file, name, size, &upload).await;
        if sent.is_err() {
            // Storage keeps, and may charge for, the parts of an upload
            // that is neither finished nor given up.
            let _ = self.give_up(&self.key(name), &upload).await;
        }
        sent
    }

    async fn give_up(&self, key: &str, upload: &str) -> Result<(), String> {
        self.delete_it(Ask {
            query: &[("uploadId", upload)],
            ..self.ask_of_key(Method::DELETE, key)
        })
        .await
    }

    async fn send_parts(
        &self,
        file: &Path,
        name: &str,
        size: u64,
        upload: &str,
    ) -> Result<(), String> {
        let length = PART.max(size.div_ceil(MOST_PARTS));
        let mut from = tokio::fs::File::open(file).await.map_err(cannot_read)?;
        let mut all = String::from("<CompleteMultipartUpload>");
        for number in 1..=size.div_ceil(length) {
            let mut part = Vec::new();
            (&mut from)
                .take(length)
                .read_to_end(&mut part)
                .await
                .map_err(cannot_read)?;
            let number = number.to_string();
            let answer = self
                .send(Ask {
                    query: &[("partNumber", &number), ("uploadId", upload)],
                    hash: hash(&part),
                    body: part.into(),
                    ..self.ask(Method::PUT, name)
                })
                .await?;
            let etag = answer
                .headers()
                .get(header::ETAG)
                .and_then(|etag| etag.to_str().ok())
                .ok_or("it did not confirm a part of the file")?;
            all.push_str(&format!(
                "<Part><PartNumber>{number}</PartNumber><ETag>{etag}</ETag></Part>"
            ));
        }
        all.push_str("</CompleteMultipartUpload>");
        let finished = self
            .read(Ask {
                query: &[("uploadId", upload)],
                hash: hash(all.as_bytes()),
                body: all.into(),
                ..self.ask(Method::POST, name)
            })
            .await
            .and_then(|body| match Refused::in_body(&body) {
                Some(said) => Err(format!("it answered: {}", said.message)),
                None => Ok(()),
            });
        match finished {
            // An upload whose "done" was lost on the way is not known any
            // more when it is asked again.
            Err(why) if self.size_of(name).await != Some(size) => Err(why),
            _ => Ok(()),
        }
    }

    async fn size_of(&self, name: &str) -> Option<u64> {
        let answer = self.send(self.ask(Method::HEAD, name)).await.ok()?;
        let length = answer.headers().get(header::CONTENT_LENGTH)?;
        length.to_str().ok()?.parse().ok()
    }

    /// Writes what `answer` brings to `file`, whole.
    async fn save(&self, mut answer: Response, file: &Path) -> Result<(), Trouble> {
        let cannot_write = |error: std::io::Error| {
            Trouble::lasting(format!("{} cannot be written: {error}", file.display()))
        };
        let expected = answer.content_length();
        let mut to = tokio::fs::File::create(file).await.map_err(cannot_write)?;
        let mut written = 0;
        while let Some(piece) = timeout(self.patience.answer, answer.chunk())
            .await
            .map_err(|_| self.silent())?
            .map_err(broken_off)?
        {
            to.write_all(&piece).await.map_err(cannot_write)?;
            written += piece.len() as u64;
        }
        to.flush().await.map_err(cannot_write)?;
        if expected.is_some_and(|expected| expected != written) {
            return Err(Trouble::passing("it sent only a part of the file"));
        }
        Ok(())
    }
}

#[async_trait]
impl Files for Bucket {
    async fn put(&self, file: &Path, name: &str) -> Result<(), String> {
        let size = tokio::fs::metadata(file).await.map_err(cannot_read)?.len();
        if size > PART {
            return self.put_in_parts(file, name, size).await;
        }
        let body = tokio::fs::read(file).await.map_err(cannot_read)?;
        let ask = Ask {
            hash: hash(&body),
            body: body.into(),
            ..self.ask(Method::PUT, name)
        };
        self.send(ask).await.map(drop)
    }

    async fn get(&self, name: &str, file: &Path) -> Result<(), String> {
        let ask = self.ask(Method::GET, name);
        let whole = || async {
            let answer = self.once(&ask).await?;
            self.save(answer, file).await
        };
        let got = self.patience.retry(whole).await;
        got.map_err(|why| format!("{name}: {why}"))
    }

    async fn list(&self, folder: &str) -> Result<Vec<Stored>, String> {
        let mut within = self.key(folder);
        if !within.is_empty() && !within.ends_with('/') {
            within.push('/');
        }
        let mut found = Vec::new();
        let mut from = None::<String>;
        loop {
            let mut query = vec![
                ("list-type", "2"),
                ("delimiter", "/"),
                ("prefix", within.as_str()),
            ];
            if let Some(from) = &from {
                query.push(("continuation-token", from));
            }
            let body = self.read_of_bucket(&query).await?;
            let page: Page = read(&body).ok_or("its list of files cannot be read")?;
            found.extend(page.contents.into_iter().filter_map(|object| {
                let name = object.key.strip_prefix(&within)?;
                (!name.is_empty()).then(|| Stored {
                    name: name.to_owned(),
                    size: object.size,
                    modified: object.modified(),
                })
            }));
            from = page.next_continuation_token;
            if !page.is_truncated || from.is_none() {
                return Ok(found);
            }
        }
    }

    async fn delete(&self, name: &str) -> Result<(), String> {
        self.delete_it(self.ask(Method::DELETE, name)).await
    }

    /// A file in one request is there whole or not at all. What stays are
    /// the parts of an upload that was neither finished nor given up.
    async fn clear_unfinished(&self, start: &str) -> Result<(), String> {
        let start = self.key(start);
        let (mut key, mut id) = (String::new(), String::new());
        loop {
            let mut query = vec![
                ("uploads", ""),
                ("delimiter", "/"),
                ("prefix", start.as_str()),
            ];
            if !key.is_empty() {
                query.extend([("key-marker", key.as_str()), ("upload-id-marker", &id)]);
            }
            let body = self.read_of_bucket(&query).await?;
            let page: Unfinished = read(&body).ok_or("its list of uploads cannot be read")?;
            for upload in &page.uploads {
                self.give_up(&upload.key, &upload.upload_id).await?;
            }
            if !page.is_truncated || page.next_key_marker.is_empty() {
                return Ok(());
            }
            (key, id) = (page.next_key_marker, page.next_upload_id_marker);
        }
    }
}

/// Where `bucket` answers, and what stands in front of every path there.
/// It is part of the server's name at Amazon, and wherever the endpoint
/// given begins with it; elsewhere it is the first part of the path, which
/// all other storage takes.
fn address(endpoint: Option<&str>, region: &str, bucket: &str) -> (String, String) {
    let in_the_path = format!("/{bucket}");
    match endpoint {
        // Amazon's certificate does not cover a name with more dots.
        None if bucket.contains('.') => (format!("https://s3.{region}.amazonaws.com"), in_the_path),
        None => (
            format!("https://{bucket}.s3.{region}.amazonaws.com"),
            String::new(),
        ),
        Some(endpoint) => {
            let host = endpoint
                .split_once("://")
                .map_or(endpoint, |(_, host)| host);
            let named = host.starts_with(&format!("{bucket}."));
            let root = if named { String::new() } else { in_the_path };
            (endpoint.to_owned(), root)
        }
    }
}

fn cannot_read(error: std::io::Error) -> String {
    format!("the file to send cannot be read: {error}")
}

/// No answer came. The library's own text has the whole address in it, so
/// only what is underneath is said.
fn unreachable(error: reqwest::Error) -> Trouble {
    let mut cause = error.source();
    while let Some(deeper) = cause.and_then(|cause| cause.source()) {
        cause = Some(deeper);
    }
    let what = if error.is_connect() {
        "it cannot be connected to"
    } else {
        "the connection broke off before it answered"
    };
    Trouble::passing(match cause {
        Some(cause) => format!("{what}: {cause}"),
        None => what.to_owned(),
    })
}

fn broken_off(_: reqwest::Error) -> Trouble {
    Trouble::passing("the connection broke off while it answered")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bucket_is_in_the_name_or_in_the_path() {
        let at = |endpoint, bucket| {
            let (server, root) = address(endpoint, "eu-north-1", bucket);
            format!("{server}{root}")
        };
        assert_eq!(at(None, "b"), "https://b.s3.eu-north-1.amazonaws.com");
        assert_eq!(at(None, "a.b"), "https://s3.eu-north-1.amazonaws.com/a.b");
        let minio = Some("http://10.0.0.5:9000");
        assert_eq!(at(minio, "b"), "http://10.0.0.5:9000/b");
        let named = Some("https://b.nbg1.example.com");
        assert_eq!(at(named, "b"), "https://b.nbg1.example.com");
        assert_eq!(at(named, "c"), "https://b.nbg1.example.com/c");
    }
}
