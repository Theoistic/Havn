//! The Docker backend over a link to another server, whose engine is a
//! stand-in that speaks as much of Docker's API as these tests need. The
//! same against a real engine is in `havn-conformance`.

#![allow(clippy::unwrap_used)] // test code; clippy only exempts `#[test]` functions

use std::io;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream::BoxStream;
use futures_util::{StreamExt as _, TryStreamExt as _};
use havn_link::{Current, Ended, Io, Link, Targets, serve};
use havn_runtime_api::{
    BuildContext, BuildEvent, ContainerRuntime, ExecEvent, ExecSpec, ImageRef, LogOpts,
    RuntimeConfig, RuntimeError,
};
use havn_runtime_docker::{DockerRuntime, EngineSocket};
use havn_types::{ByteSize, ContainerId, ImageId};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, duplex};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};

/// How long the stand-in is quiet between two things it says. Longer than
/// the engine may take to begin an answer.
const QUIET: Duration = Duration::from_secs(600);

/// The stand-in answers under the newest version it knows, and only there.
const VERSION: &str = "/v1.44";

/// Which of the endless answers were let go of.
type Closed = mpsc::UnboundedSender<String>;

async fn engine(mut stream: impl Io, closed: Closed) {
    let mut request = Vec::new();
    let head = loop {
        if let Some(end) = request.windows(4).position(|end| end == b"\r\n\r\n") {
            break end + 4;
        }
        if stream.read_buf(&mut request).await.unwrap_or(0) == 0 {
            return;
        }
    };
    let text = String::from_utf8_lossy(&request[..head]).into_owned();
    let length = text
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    while request.len() < head + length {
        stream.read_buf(&mut request).await.unwrap();
    }
    let address = text.split(' ').nth(1).unwrap();
    let path = address.split('?').next().unwrap();
    let Some(path) = path.strip_prefix(VERSION) else {
        let known = path == "/version";
        let body = if known {
            r#"{"ApiVersion":"1.44"}"#
        } else {
            r#"{"message":"too new"}"#
        };
        return answer(&mut stream, if known { 200 } else { 400 }, body).await;
    };
    match path {
        "/info" => answer(&mut stream, 200, r#"{"Name":"elsewhere"}"#).await,
        "/containers/c1/json" => {
            let body = r#"{"Id":"c1","Name":"/web","Config":{"Image":"nginx:1"},"State":{"Status":"running"}}"#;
            answer(&mut stream, 200, body).await;
        }
        "/containers/c1/exec" => answer(&mut stream, 201, r#"{"Id":"e1"}"#).await,
        "/exec/e1/json" => {
            answer(
                &mut stream,
                200,
                r#"{"ID":"e1","Running":false,"ExitCode":7}"#,
            )
            .await;
        }
        "/exec/e1/start" => {
            assert!(text.to_ascii_lowercase().contains("upgrade: tcp"));
            let head = "HTTP/1.1 101 UPGRADED\r\nContent-Type: application/vnd.docker.multiplexed-stream\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n";
            stream.write_all(head.as_bytes()).await.unwrap();
            let mut typed = [0; 64];
            while let Ok(read @ 1..) = stream.read(&mut typed).await {
                stream.write_all(&output(&typed[..read])).await.unwrap();
                if typed[..read].ends_with(b"exit\n") {
                    return;
                }
            }
        }
        "/events" => {
            let said = b"{\"Type\":\"container\",\"Action\":\"start\",\"Actor\":{\"ID\":\"c1\"}}\n";
            endless(stream, path, said, &closed).await;
        }
        "/containers/c1/stats" => {
            endless(
                stream,
                path,
                b"{\"read\":\"2026-01-01T00:00:00Z\"}\n",
                &closed,
            )
            .await;
        }
        "/containers/c1/logs" => endless(stream, path, &output(b"a line\n"), &closed).await,
        "/containers/chatty/json" | "/containers/broken/json" => {
            let body = r#"{"Id":"c2","Name":"/web","Config":{"Image":"nginx:1"},"State":{"Status":"running"}}"#;
            answer(&mut stream, 200, body).await;
        }
        "/containers/chatty/logs" => {
            stream.write_all(UNTIL_CLOSED).await.unwrap();
            for _ in 0..LINES {
                stream.write_all(&output(&LINE)).await.unwrap();
            }
        }
        "/containers/broken/logs" => {
            // The beginning of a line of 4 GiB.
            let line = b"\x01\x00\x00\x00\xff\xff\xff\xff";
            pour(stream, line, &closed).await;
        }
        "/containers/pouring/json" => pour(stream, b"{\"Id\":\"", &closed).await,
        "/containers/dripping/json" => {
            stream.write_all(UNTIL_CLOSED).await.unwrap();
            while stream.write_all(b" ").await.is_ok() {
                sleep(Duration::from_secs(1)).await;
            }
        }
        "/containers/json" | "/images/json" => answer(&mut stream, 200, "[]").await,
        "/volumes" => {
            let data = r#""Name":"data","Driver":"local","Mountpoint":"/v/data","Labels":{},"Options":{},"Scope":"local""#;
            answer(&mut stream, 200, &format!(r#"{{"Volumes":[{{{data}}}]}}"#)).await;
        }
        "/system/df" => {
            assert!(address.ends_with("?type=volume&type=build-cache&verbose=true"));
            closed.send(path.to_owned()).unwrap();
            // There are many files on it.
            sleep(QUIET).await;
            let body = r#"{"Volumes":[{"Name":"data","UsageData":{"Size":2048,"RefCount":0}}],"BuildCache":null}"#;
            answer(&mut stream, 200, body).await;
        }
        "/images/large/json" => answer(&mut stream, 200, r#"{"Id":"sha256:1"}"#).await,
        "/images/large/get" => {
            // Every layer goes to the engine's own disk first.
            sleep(QUIET).await;
            answer(&mut stream, 200, "an archive").await;
        }
        "/images/load" => {
            // The last piece is followed by an empty one, unless the archive
            // broke off.
            let mut archive = request.split_off(head);
            while !archive.ends_with(b"\r\n0\r\n\r\n") {
                if stream.read_buf(&mut archive).await.unwrap_or(0) == 0 {
                    let _ = closed.send("broke off".to_owned());
                    return;
                }
            }
            answer(&mut stream, 200, "{\"stream\":\"Loaded image\"}\n").await;
            let _ = closed.send("taken in".to_owned());
        }
        "/grpc" | "/session" => {
            // BuildKit has a question ready, and never asks it.
            let head = "HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: h2c\r\n\r\n";
            stream.write_all(head.as_bytes()).await.unwrap();
            let mut said = [0; 256];
            while stream.read(&mut said).await.unwrap_or(0) > 0 {}
            if path == "/session" {
                let _ = closed.send(path.to_owned());
            }
        }
        "/build" => endless(stream, path, b"{\"stream\":\"a step\\n\"}\n", &closed).await,
        other => panic!("the stand-in does not know {other}"),
    }
}

/// What a container printed, as the engine frames it.
fn output(said: &[u8]) -> Vec<u8> {
    let length = u32::try_from(said.len()).unwrap().to_be_bytes();
    [&[1, 0, 0, 0], &length[..], said].concat()
}

async fn answer(stream: &mut impl Io, status: u16, body: &str) {
    let answer = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(answer.as_bytes()).await;
}

/// The head of an answer that ends with its connection.
const UNTIL_CLOSED: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: application/vnd.docker.multiplexed-stream\r\nConnection: close\r\n\r\n";

/// Together more than Havn takes at once.
const LINES: usize = 600;
const LINE: [u8; 16 * 1024] = [b'x'; 16 * 1024];

/// Begins with `said` and goes on as fast as somebody reads. Tells how much
/// that was.
async fn pour(mut stream: impl Io, said: &[u8], closed: &Closed) {
    stream.write_all(UNTIL_CLOSED).await.unwrap();
    stream.write_all(said).await.unwrap();
    let mut poured = 0;
    while stream.write_all(&[b'x'; 64 * 1024]).await.is_ok() {
        poured += 64;
    }
    let _ = closed.send(format!("{} MiB", poured / 1024));
}

/// Says the same now and then until nobody listens any more.
async fn endless(mut stream: impl Io, path: &str, said: &[u8], closed: &Closed) {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.docker.multiplexed-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
    stream.write_all(head.as_bytes()).await.unwrap();
    let chunk = [format!("{:x}\r\n", said.len()).as_bytes(), said, b"\r\n"].concat();
    let mut more = [0; 16];
    loop {
        tokio::select! {
            () = sleep(QUIET) => {
                if stream.write_all(&chunk).await.is_err() {
                    break;
                }
            }
            read = stream.read(&mut more) => {
                if read.unwrap_or(0) == 0 {
                    break;
                }
            }
        }
    }
    let _ = closed.send(path.to_owned());
}

/// Another server, whose engine is the stand-in.
struct Elsewhere {
    closed: Closed,
    runs: bool,
}

#[async_trait]
impl Targets for Elsewhere {
    async fn engine(&self) -> io::Result<Box<dyn Io>> {
        if !self.runs {
            return Err(io::Error::other("Docker does not run there"));
        }
        let (near, far) = duplex(64 * 1024);
        tokio::spawn(engine(far, self.closed.clone()));
        Ok(Box::new(near))
    }

    async fn host(&self) -> io::Result<Vec<u8>> {
        Ok(Vec::new())
    }
}

/// Another server, whose engine listens on a socket.
struct Listening(EngineSocket);

#[async_trait]
impl Targets for Listening {
    async fn engine(&self) -> io::Result<Box<dyn Io>> {
        Ok(Box::new(self.0.connect().await?))
    }

    async fn host(&self) -> io::Result<Vec<u8>> {
        Ok(Vec::new())
    }
}

/// Links another server to this one.
fn link_to(current: &Current, targets: impl Targets) -> JoinHandle<Ended> {
    let (havn, agent) = duplex(64 * 1024);
    let agent = tokio::spawn(serve(agent, Arc::new(targets)));
    current.replace(Link::new(havn));
    agent
}

/// The same with the stand-in, and what of its answers was let go of.
fn connect(current: &Current, runs: bool) -> (JoinHandle<Ended>, mpsc::UnboundedReceiver<String>) {
    let (closed, closes) = mpsc::unbounded_channel();
    (link_to(current, Elsewhere { closed, runs }), closes)
}

async fn over(current: &Current) -> havn_runtime_api::Result<DockerRuntime> {
    let current = current.clone();
    DockerRuntime::over(move || {
        let link = current.link();
        async move { link?.engine().await }
    })
    .await
}

fn build() -> BuildContext {
    BuildContext {
        files: futures_util::stream::empty().boxed(),
        dockerfile: "Dockerfile".to_owned(),
        tag: ImageRef::parse("registry.havn.internal/shop:abc").unwrap(),
    }
}

/// The build that nobody waits for any more is let go of, and with it the
/// connection that BuildKit has for its questions.
async fn build_let_go_of(closes: &mut mpsc::UnboundedReceiver<String>) {
    let mut both = Vec::new();
    for _ in 0..2 {
        both.extend(timeout(QUIET / 20, closes.recv()).await.unwrap());
    }
    both.sort();
    assert_eq!(both, ["/build", "/session"]);
}

/// Every stream that goes on for as long as somebody reads it, with what it
/// says left out.
async fn long_streams(
    runtime: &DockerRuntime,
) -> Vec<(&'static str, BoxStream<'static, Result<(), RuntimeError>>)> {
    let id = ContainerId::new("c1");
    let follow = LogOpts {
        follow: true,
        ..LogOpts::default()
    };
    vec![
        (
            "/events",
            runtime
                .events()
                .await
                .unwrap()
                .map(|item| item.map(|_| ()))
                .boxed(),
        ),
        (
            "/containers/c1/stats",
            runtime
                .stats(std::slice::from_ref(&id))
                .await
                .unwrap()
                .map(|item| item.map(|_| ()))
                .boxed(),
        ),
        (
            "/containers/c1/logs",
            runtime
                .logs(&id, follow)
                .await
                .unwrap()
                .map(|item| item.map(|line| assert_eq!(line.line, "a line")))
                .boxed(),
        ),
        (
            "/build",
            runtime
                .build(build())
                .await
                .unwrap()
                .map(|item| {
                    item.map(|event| assert_eq!(event, BuildEvent::Log("a step".to_owned())))
                })
                .boxed(),
        ),
    ]
}

#[tokio::test(start_paused = true)]
async fn long_streams_outlive_every_timeout_and_end_with_the_link() {
    let current = Current::default();
    let (agent, _closes) = connect(&current, true);
    let runtime = over(&current).await.unwrap();
    let since = Instant::now();
    let mut streams = long_streams(&runtime).await;
    for (name, stream) in &mut streams {
        for _ in 0..3 {
            let item = stream.next().await.unwrap();
            assert!(item.is_ok(), "{name}: {item:?}");
        }
    }
    assert!(since.elapsed() >= 3 * QUIET);

    agent.abort();
    for (name, mut stream) in streams {
        let ended = timeout(QUIET / 2, async {
            loop {
                match stream.next().await {
                    // It had arrived before.
                    Some(Ok(())) => {}
                    ended => break ended,
                }
            }
        })
        .await
        .unwrap();
        assert!(
            matches!(ended, Some(Err(RuntimeError::Unavailable(_)))),
            "{name}: {ended:?}"
        );
        assert!(stream.next().await.is_none(), "{name} goes on");
    }
}

#[tokio::test(start_paused = true)]
async fn an_image_that_the_engine_takes_long_to_gather_is_exported() {
    let current = Current::default();
    let (_agent, _closes) = connect(&current, true);
    let runtime = over(&current).await.unwrap();
    let image = ImageRef::parse("large").unwrap();
    let archive = runtime.export_image(&image).await.unwrap();
    let archive: Vec<Vec<u8>> = archive.try_collect().await.unwrap();
    assert_eq!(archive.concat(), b"an archive");
}

/// The engine goes through every file to find out how large a volume is.
#[tokio::test(start_paused = true)]
async fn nobody_waits_for_the_size_of_a_volume_and_it_is_rarely_asked_for() {
    let current = Current::default();
    let (_link, mut asked) = connect(&current, true);
    let runtime = over(&current).await.unwrap();
    let size = async || {
        let began = Instant::now();
        let usage = runtime.disk_usage().await.unwrap();
        assert!(began.elapsed() < Duration::from_secs(1));
        assert_eq!(usage.volumes.len(), 1);
        usage.volumes[0].size.map(ByteSize::bytes)
    };
    assert_eq!(size().await, None);
    asked.recv().await.unwrap();
    assert_eq!(size().await, None, "it is still being found out");
    sleep(QUIET + Duration::from_secs(1)).await;
    assert_eq!(size().await, Some(2_048));

    sleep(QUIET * 49).await;
    assert_eq!(size().await, Some(2_048));
    assert!(asked.try_recv().is_err(), "it was asked once so far");
    sleep(QUIET * 2).await;
    assert_eq!(
        size().await,
        Some(2_048),
        "the last one until there is another"
    );
    asked.recv().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn an_answer_nobody_reads_any_more_is_closed_at_the_engine() {
    let current = Current::default();
    let (_agent, mut closes) = connect(&current, true);
    let runtime = over(&current).await.unwrap();
    for (name, mut stream) in long_streams(&runtime).await {
        // Most begin only when they are first read.
        stream.next().await.unwrap().unwrap();
        drop(stream);
        if name == "/build" {
            build_let_go_of(&mut closes).await;
            continue;
        }
        let closed = timeout(QUIET / 2, closes.recv()).await.unwrap();
        assert_eq!(closed.as_deref(), Some(name));
    }
}

#[tokio::test(start_paused = true)]
async fn a_command_runs_and_is_typed_to() {
    let current = Current::default();
    let (agent, _closes) = connect(&current, true);
    let runtime = over(&current).await.unwrap();
    let id = ContainerId::new("c1");
    let command = || ExecSpec {
        command: vec!["sh".to_owned()],
        ..ExecSpec::default()
    };

    let mut session = runtime.exec(&id, command()).await.unwrap();
    for typed in ["ls\n", "exit\n"] {
        sleep(QUIET).await;
        session.input.write(typed.as_bytes()).await.unwrap();
        assert_eq!(
            session.output.next().await.unwrap().unwrap(),
            ExecEvent::Stdout(typed.as_bytes().to_vec())
        );
    }
    assert_eq!(
        session.output.next().await.unwrap().unwrap(),
        ExecEvent::Exited { code: 7 }
    );

    let mut session = runtime.exec(&id, command()).await.unwrap();
    session.input.write(b"ls\n").await.unwrap();
    session.output.next().await.unwrap().unwrap();
    agent.abort();
    let cut = session.output.next().await.unwrap();
    assert!(
        matches!(cut, Err(RuntimeError::Unavailable(_))),
        "a command that was cut off has not ended: {cut:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_engine_gone_wrong_takes_neither_memory_nor_for_ever() {
    let current = Current::default();
    let (_agent, mut closes) = connect(&current, true);
    let runtime = over(&current).await.unwrap();

    let since = Instant::now();
    let endless = runtime.inspect(&ContainerId::new("dripping")).await;
    let why = "the engine did not end its answer in time";
    assert!(
        matches!(&endless, Err(RuntimeError::Unavailable(said)) if said.ends_with(why)),
        "{endless:?}"
    );
    assert_eq!(since.elapsed().as_secs(), 120);

    let endless = runtime.inspect(&ContainerId::new("pouring")).await;
    let why = "the engine sent more at once than Havn takes";
    assert!(
        matches!(&endless, Err(RuntimeError::Unavailable(said)) if said.ends_with(why)),
        "{endless:?}"
    );
    assert_eq!(closes.recv().await.unwrap(), "32 MiB");

    let mut log = runtime
        .logs(&ContainerId::new("broken"), LogOpts::default())
        .await
        .unwrap();
    let endless = log.next().await.unwrap();
    assert!(
        matches!(endless, Err(RuntimeError::Unavailable(_))),
        "{endless:?}"
    );
    assert_eq!(closes.recv().await.unwrap(), "4 MiB");
}

#[tokio::test]
async fn a_long_log_is_read_to_its_end() {
    let current = Current::default();
    let (_agent, _closes) = connect(&current, true);
    let runtime = over(&current).await.unwrap();
    let log = runtime
        .logs(&ContainerId::new("chatty"), LogOpts::default())
        .await
        .unwrap();
    let lines: Vec<_> = log.map(|line| line.unwrap().line.len()).collect().await;
    assert_eq!(lines, [LINE.len(); LINES]);
}

#[tokio::test(start_paused = true)]
async fn the_same_runtime_goes_on_over_the_next_link() {
    let current = Current::default();
    let refused = over(&current).await.err().unwrap();
    assert!(
        refused
            .to_string()
            .ends_with("that server has not connected to Havn yet"),
        "{refused}"
    );

    let (agent, _closes) = connect(&current, true);
    let runtime = over(&current).await.unwrap();
    runtime.info().await.unwrap();

    agent.abort();
    let id = ContainerId::new("c1");
    let lost = runtime.inspect(&id).await.unwrap_err();
    assert!(matches!(lost, RuntimeError::Unavailable(_)), "{lost:?}");

    let (_agent, _closes) = connect(&current, true);
    assert_eq!(runtime.inspect(&id).await.unwrap().name, "web");

    let (_agent, _closes) = connect(&current, false);
    let lost = runtime.inspect(&id).await.unwrap_err();
    assert!(matches!(lost, RuntimeError::Unavailable(_)), "{lost:?}");
    assert!(lost.to_string().contains("Docker does not run there"));
}

/// The stand-in behind the kind of socket Docker has on this system: where
/// it is, as `DOCKER_HOST` says it.
#[cfg(windows)]
fn listen(closed: Closed) -> String {
    use tokio::net::windows::named_pipe::ServerOptions;

    let name = format!("//./pipe/havn-stand-in-{}", std::process::id());
    let mut waiting = ServerOptions::new().create(&name).unwrap();
    let address = format!("npipe://{name}");
    tokio::spawn(async move {
        loop {
            waiting.connect().await.unwrap();
            let next = ServerOptions::new().create(&name).unwrap();
            let pipe = std::mem::replace(&mut waiting, next);
            tokio::spawn(engine(pipe, closed.clone()));
        }
    });
    address
}

#[cfg(unix)]
fn listen(closed: Closed) -> String {
    let path = std::env::temp_dir().join(format!("havn-stand-in-{}.sock", std::process::id()));
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let address = format!("unix://{}", path.display());
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(engine(stream, closed.clone()));
        }
    });
    address
}

/// On Windows the socket is a named pipe, which cannot be told that only one
/// way has ended.
#[tokio::test]
async fn an_engine_behind_a_socket_is_reached_and_let_go_of() {
    let (closed, mut closes) = mpsc::unbounded_channel();
    let address = listen(closed);
    let socket = EngineSocket::find(&RuntimeConfig {
        endpoint: Some(address.clone()),
    });
    let current = Current::default();
    let _agent = link_to(&current, Listening(socket.unwrap()));
    let runtime = over(&current).await.unwrap();

    let command = ExecSpec {
        command: vec!["sh".to_owned()],
        ..ExecSpec::default()
    };
    let mut session = runtime
        .exec(&ContainerId::new("c1"), command)
        .await
        .unwrap();
    session.input.write(b"exit\n").await.unwrap();
    let said: Vec<_> = session.output.map(Result::unwrap).collect().await;
    assert_eq!(
        said,
        [
            ExecEvent::Stdout(b"exit\n".to_vec()),
            ExecEvent::Exited { code: 7 }
        ]
    );

    // A build that prints nothing for ten minutes is let go of at once.
    let output = runtime.build(build()).await.unwrap();
    sleep(Duration::from_millis(500)).await;
    assert!(closes.try_recv().is_err(), "the engine still works on it");
    drop(output);
    build_let_go_of(&mut closes).await;

    if let Some(path) = address.strip_prefix("unix://") {
        std::fs::remove_file(path).ok();
    }
}

/// An archive that holds an image with this configuration as `name`.
fn archive(name: &str, config: &str) -> (Vec<u8>, ImageId) {
    let digits: String = Sha256::digest(config)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let list = format!(r#"[{{"Config":"{digits}.json","RepoTags":["{name}"],"Layers":[]}}]"#);
    let mut tar = tar::Builder::new(Vec::new());
    for (file, says) in [
        (format!("{digits}.json"), config),
        ("manifest.json".to_owned(), &list),
    ] {
        let mut header = tar::Header::new_ustar();
        header.set_size(says.len() as u64);
        tar.append_data(&mut header, file, says.as_bytes()).unwrap();
    }
    let id = ImageId::new(format!("sha256:{digits}"));
    (tar.into_inner().unwrap(), id)
}

#[tokio::test]
async fn an_archive_that_is_refused_breaks_off_before_the_engine_has_it() {
    let current = Current::default();
    let (_agent, mut closes) = connect(&current, true);
    let runtime = over(&current).await.unwrap();
    let name = "registry.havn.internal/shop:abc";
    let image = ImageRef::parse(name).unwrap();
    let (whole, id) = archive(name, r#"{"config":{"Cmd":["serve"]}}"#);
    let known = [id];
    let take_in = |archive: Vec<u8>| {
        let pieces: Vec<_> = archive.chunks(600).map(<[u8]>::to_vec).collect();
        // One after the other, so that the engine has the first ones already.
        let pieces = futures_util::stream::iter(pieces).then(|piece| async {
            sleep(Duration::from_millis(5)).await;
            Ok(piece)
        });
        runtime.import_image(&image, &known, pieces.boxed())
    };
    assert_eq!(take_in(whole).await.unwrap(), known);
    assert_eq!(closes.recv().await.unwrap(), "taken in");

    let (other, _) = archive(name, r#"{"config":{"Cmd":["mine"]}}"#);
    let (named, _) = archive("postgres:17.2", r#"{"config":{"Cmd":["serve"]}}"#);
    for (wrong, says) in [
        (other, "not the image Havn knows"),
        (named, "postgres:17.2"),
    ] {
        let refused = take_in(wrong).await.unwrap_err().to_string();
        assert!(refused.contains(says), "{refused}");
        assert_eq!(closes.recv().await.unwrap(), "broke off");
    }
}
