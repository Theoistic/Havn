//! The carrier against an SFTP server in this process, over real SSH.

#![allow(clippy::unwrap_used)]

mod support;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use havn_engine::Remote as _;
use havn_engine::remote::{Files, Opened, Place, Secret};
use havn_remote::{Carrier, Patience};
use russh::keys::PrivateKey;
use russh::keys::ssh_key::LineEnding;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::server::{Auth, Msg, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Packet, SftpHandle, Status,
    StatusCode, Version,
};
use tokio::net::TcpListener;

use self::support::{Scratch, names};

/// The disk of the test's server. Every user arrives in `/home`.
#[derive(Default)]
struct Disk {
    folders: BTreeSet<String>,
    files: BTreeMap<String, Vec<u8>>,
    /// The server says it has the rename that replaces what is there.
    renames_over: bool,
    /// How many bytes fit in all. Writes past that fail.
    room: usize,
}

type Shared = Arc<Mutex<Disk>>;

fn disk(renames_over: bool) -> Shared {
    Arc::new(Mutex::new(Disk {
        folders: BTreeSet::from(["/home".to_owned(), "/srv".to_owned()]),
        renames_over,
        room: usize::MAX,
        ..Disk::default()
    }))
}

/// The key of a server or a person, the same every time.
fn key(seed: u8) -> PrivateKey {
    PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))
}

/// Starts a server on `disk` that shows `host_key`, and lets in `havn` with
/// a password or with the key of seed 9. Answers with its port.
async fn serve(disk: Shared, host_key: PrivateKey) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = Arc::new(russh::server::Config {
        auth_rejection_time: Duration::ZERO,
        keys: vec![host_key],
        ..russh::server::Config::default()
    });
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let person = Person {
                disk: Arc::clone(&disk),
                channels: HashMap::new(),
            };
            let config = Arc::clone(&config);
            tokio::spawn(async move {
                if let Ok(session) = russh::server::run_stream(config, stream, person).await {
                    let _ = session.await;
                }
            });
        }
    });
    port
}

struct Person {
    disk: Shared,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

fn accept(yes: bool) -> Auth {
    if yes { Auth::Accept } else { Auth::reject() }
}

impl russh::server::Handler for Person {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(accept(user == "havn" && password == "pass word"))
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        shown: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        let known = key(9);
        Ok(accept(
            user == "havn" && shown.public_key == known.public_key(),
        ))
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        assert_eq!(name, "sftp");
        session.channel_success(id)?;
        let channel = self.channels.remove(&id).unwrap();
        let sftp = Sftp {
            disk: Arc::clone(&self.disk),
            listed: BTreeSet::new(),
        };
        russh_sftp::server::run(channel.into_stream(), sftp).await;
        Ok(())
    }
}

/// One SFTP session. A handle is the path it is for.
struct Sftp {
    disk: Shared,
    listed: BTreeSet<String>,
}

fn whole(path: &str) -> String {
    match path {
        "." => "/home".to_owned(),
        _ if path.starts_with('/') => path.to_owned(),
        _ => format!("/home/{}", path.trim_start_matches("./")),
    }
}

fn above(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some(("", _)) | None => "/",
        Some((folder, _)) => folder,
    }
}

fn path_of(handle: &SftpHandle) -> String {
    String::from_utf8(handle.as_bytes().to_vec()).unwrap()
}

fn done(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: String::new(),
        language_tag: String::new(),
    }
}

impl Disk {
    fn attributes(&self, path: &str) -> Result<FileAttributes, StatusCode> {
        let mut attributes = FileAttributes::empty();
        if path == "/" || self.folders.contains(path) {
            attributes.set_dir(true);
        } else if let Some(bytes) = self.files.get(path) {
            attributes.set_regular(true);
            attributes.size = Some(bytes.len() as u64);
        } else {
            return Err(StatusCode::NoSuchFile);
        }
        Ok(attributes)
    }

    fn holds_folder(&self, path: &str) -> Result<(), StatusCode> {
        let there = path == "/" || self.folders.contains(path);
        there.then_some(()).ok_or(StatusCode::NoSuchFile)
    }
}

impl russh_sftp::server::Handler for Sftp {
    type Error = StatusCode;

    fn unimplemented(&self) -> StatusCode {
        StatusCode::OpUnsupported
    }

    async fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<Version, StatusCode> {
        let mut version = Version::new();
        if self.disk.lock().unwrap().renames_over {
            let rename = russh_sftp::extensions::POSIX_RENAME.to_owned();
            version.extensions.insert(rename, "1".to_owned());
        }
        Ok(version)
    }

    async fn open(
        &mut self,
        id: u32,
        name: String,
        flags: OpenFlags,
        _attributes: FileAttributes,
    ) -> Result<Handle, StatusCode> {
        let (path, mut disk) = (whole(&name), self.disk.lock().unwrap());
        if flags.contains(OpenFlags::CREATE) {
            disk.holds_folder(above(&path))?;
            disk.files.insert(path.clone(), Vec::new());
        }
        if disk.files.contains_key(&path) {
            Ok(Handle {
                id,
                handle: path.into(),
            })
        } else {
            Err(StatusCode::NoSuchFile)
        }
    }

    async fn close(&mut self, id: u32, _handle: SftpHandle) -> Result<Status, StatusCode> {
        Ok(done(id))
    }

    async fn read(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, StatusCode> {
        let disk = self.disk.lock().unwrap();
        let bytes = disk
            .files
            .get(&path_of(&handle))
            .ok_or(StatusCode::Failure)?;
        let from = usize::try_from(offset).unwrap();
        if from >= bytes.len() {
            return Err(StatusCode::Eof);
        }
        // Less than asked for, as servers may.
        let to = bytes.len().min(from + (len as usize).min(20_000));
        Ok(Data {
            id,
            data: bytes[from..to].to_vec(),
        })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, StatusCode> {
        let mut disk = self.disk.lock().unwrap();
        let end = usize::try_from(offset).unwrap() + data.len();
        if end > disk.room {
            return Err(StatusCode::Failure);
        }
        let bytes = disk
            .files
            .get_mut(&path_of(&handle))
            .ok_or(StatusCode::Failure)?;
        bytes.resize(bytes.len().max(end), 0);
        bytes[end - data.len()..end].copy_from_slice(&data);
        Ok(done(id))
    }

    async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Result<Attrs, StatusCode> {
        self.stat(id, path_of(&handle)).await
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
        let attrs = self.disk.lock().unwrap().attributes(&whole(&path))?;
        Ok(Attrs { id, attrs })
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, StatusCode> {
        let path = whole(&path);
        self.disk.lock().unwrap().holds_folder(&path)?;
        self.listed.remove(&path);
        Ok(Handle {
            id,
            handle: path.into(),
        })
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, StatusCode> {
        let folder = path_of(&handle);
        if !self.listed.insert(folder.clone()) {
            return Err(StatusCode::Eof);
        }
        let disk = self.disk.lock().unwrap();
        let mut files = vec![File::dummy("."), File::dummy("..")];
        for path in disk.files.keys().chain(&disk.folders) {
            if above(path) == folder {
                let name = path.rsplit_once('/').unwrap().1;
                files.push(File::new(name, disk.attributes(path)?));
            }
        }
        Ok(Name { id, files })
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: String,
        _attributes: FileAttributes,
    ) -> Result<Status, StatusCode> {
        let (path, mut disk) = (whole(&path), self.disk.lock().unwrap());
        if path.starts_with("/etc") {
            return Err(StatusCode::PermissionDenied);
        }
        disk.holds_folder(above(&path))?;
        if !disk.folders.insert(path) {
            return Err(StatusCode::Failure);
        }
        Ok(done(id))
    }

    async fn remove(&mut self, id: u32, path: String) -> Result<Status, StatusCode> {
        let removed = self.disk.lock().unwrap().files.remove(&whole(&path));
        removed.map(|_| done(id)).ok_or(StatusCode::NoSuchFile)
    }

    async fn rename(&mut self, id: u32, from: String, to: String) -> Result<Status, StatusCode> {
        let mut disk = self.disk.lock().unwrap();
        if disk.files.contains_key(&whole(&to)) {
            return Err(StatusCode::Failure);
        }
        let bytes = disk.files.remove(&whole(&from));
        let bytes = bytes.ok_or(StatusCode::NoSuchFile)?;
        disk.files.insert(whole(&to), bytes);
        Ok(done(id))
    }

    /// `posix-rename@openssh.com`, the only one there is.
    async fn extended(
        &mut self,
        id: u32,
        request: String,
        data: Vec<u8>,
    ) -> Result<Packet, StatusCode> {
        assert_eq!(request, russh_sftp::extensions::POSIX_RENAME);
        let length = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
        let (from, to) = data[4..].split_at(length);
        let text = |bytes: &[u8]| whole(std::str::from_utf8(bytes).unwrap());
        let mut disk = self.disk.lock().unwrap();
        let bytes = disk.files.remove(&text(from));
        let bytes = bytes.ok_or(StatusCode::NoSuchFile)?;
        disk.files.insert(text(&to[4..]), bytes);
        Ok(Packet::Status(done(id)))
    }
}

fn place(port: u16, folder: &str, secret: &str, host_key: Option<String>) -> Place {
    Place::Sftp {
        host: "127.0.0.1".to_owned(),
        port,
        folder: folder.to_owned(),
        user: "havn".to_owned(),
        secret: Secret(secret.to_owned()),
        host_key,
    }
}

async fn open(place: &Place) -> Result<Opened, String> {
    let carrier = Carrier {
        patience: Patience {
            tries: 2,
            first_wait: Duration::from_millis(5),
            answer: Duration::from_secs(5),
        },
    };
    carrier.open(place).await
}

/// What every folder does, wherever it is.
async fn carries(files: &dyn Files, scratch: &Scratch) {
    assert_eq!(files.list("").await, Ok(Vec::new()));
    let bytes: Vec<u8> = (0..900_000_u32).map(|at| (at % 253) as u8).collect();
    let file = scratch.file("file", &bytes);
    files.put(&file, "databases/shop/1.dump").await.unwrap();
    files.put(&file, "top").await.unwrap();
    assert_eq!(
        names(files, "databases/shop").await,
        [("1.dump".to_owned(), 900_000)]
    );
    // Folders are not files.
    assert_eq!(names(files, "").await, [("top".to_owned(), 900_000)]);

    let back = scratch.path("back");
    files.get("databases/shop/1.dump", &back).await.unwrap();
    assert!(std::fs::read(&back).unwrap() == bytes);

    // The same name again holds the newer file.
    let other = scratch.file("other", b"two");
    files.put(&other, "top").await.unwrap();
    files.get("top", &back).await.unwrap();
    assert_eq!(std::fs::read(&back).unwrap(), b"two");

    files.delete("top").await.unwrap();
    files.delete("top").await.unwrap();
    assert_eq!(names(files, "").await, []);
    let why = files.get("top", &back).await.unwrap_err();
    assert!(
        why.ends_with("/top cannot be read: it is not there"),
        "{why}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn files_go_there_and_come_back_with_a_password_or_a_key() {
    let scratch = Scratch::new();
    let shared = disk(true);
    let port = serve(Arc::clone(&shared), key(1)).await;
    let first = open(&place(port, "/srv/backups/havn", "pass word", None))
        .await
        .unwrap();
    carries(&*first.files, &scratch).await;
    assert!(shared.lock().unwrap().folders.contains("/srv/backups/havn"));
    let host_key = first.host_key.unwrap();
    assert!(host_key.starts_with("SHA256:"), "{host_key}");

    let mine = key(9).to_openssh(LineEnding::LF).unwrap().to_string();
    let second = open(&place(port, "havn", &mine, Some(host_key.clone())))
        .await
        .unwrap();
    assert_eq!(second.host_key, Some(host_key));
    carries(&*second.files, &scratch).await;
    assert!(shared.lock().unwrap().folders.contains("/home/havn"));
}

#[tokio::test(flavor = "multi_thread")]
async fn several_files_go_into_a_new_folder_at_once() {
    let scratch = Scratch::new();
    let port = serve(disk(true), key(1)).await;
    let there = place(port, "/srv/backups/havn", "pass word", None);
    let files = open(&there).await.unwrap().files;
    let file = scratch.file("file", b"some bytes");
    let put = |name: &'static str| files.put(&file, name);
    let folder = "buckets/media/objects";
    let sent = tokio::join!(
        put("buckets/media/objects/1"),
        put("buckets/media/objects/2"),
        put("buckets/media/objects/3"),
        put("buckets/media/copies/1"),
    );
    assert_eq!(sent, (Ok(()), Ok(()), Ok(()), Ok(())));
    assert_eq!(names(&*files, folder).await.len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_renames_over_nothing_and_the_users_own_folder_work_too() {
    let scratch = Scratch::new();
    let port = serve(disk(false), key(1)).await;
    let opened = open(&place(port, ".", "pass word", None)).await.unwrap();
    carries(&*opened.files, &scratch).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_shows_another_key_is_not_signed_in_to() {
    let port = serve(disk(true), key(1)).await;
    let known = open(&place(port, "/srv", "pass word", None)).await.unwrap();
    let elsewhere = serve(disk(true), key(2)).await;
    let why = open(&place(elsewhere, "/srv", "pass word", known.host_key))
        .await
        .err()
        .unwrap();
    assert!(
        why.contains("another host key than the first time"),
        "{why}"
    );
    assert!(why.contains("did not sign in"), "{why}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_a_missing_server_and_a_key_that_is_none_are_said_in_words() {
    let port = serve(disk(true), key(1)).await;
    let why = |secret: String| async move {
        let opened = open(&place(port, "/srv", &secret, None)).await;
        opened.err().unwrap()
    };
    assert_eq!(
        why("wrong".to_owned()).await,
        "it refused the password of the user havn"
    );
    let stranger = key(8).to_openssh(LineEnding::LF).unwrap().to_string();
    assert_eq!(
        why(stranger).await,
        "it refused the private key of the user havn"
    );
    let broken = "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n".to_owned();
    assert!(why(broken).await.contains("the private key cannot be read"));

    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let why = open(&place(port, "/srv", "x", None)).await.err().unwrap();
    assert!(why.starts_with("it cannot be connected to"), "{why}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_disk_or_a_forbidden_folder_leaves_nothing_behind() {
    let scratch = Scratch::new();
    let shared = disk(true);
    let port = serve(Arc::clone(&shared), key(1)).await;
    let file = scratch.file("file", &[7; 100_000]);
    let opened = open(&place(port, "/srv", "pass word", None)).await.unwrap();
    opened.files.put(&file, "f").await.unwrap();
    shared.lock().unwrap().room = 50_000;
    let why = opened.files.put(&file, "f").await.unwrap_err();
    assert!(why.starts_with("/srv/f cannot be written"), "{why}");
    // The one from before is still whole.
    assert_eq!(names(&*opened.files, "").await, [("f".to_owned(), 100_000)]);

    let etc = open(&place(port, "/etc/havn", "pass word", None))
        .await
        .unwrap();
    assert_eq!(
        etc.files.put(&file, "f").await,
        Err("the folder /etc/havn cannot be made: the server does not allow it".to_owned())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn what_an_upload_that_was_cut_off_left_is_deleted() {
    let shared = disk(true);
    let port = serve(Arc::clone(&shared), key(1)).await;
    let place = place(port, "/srv", "pass word", None);
    let files = open(&place).await.unwrap().files;
    {
        let mut disk = shared.lock().unwrap();
        disk.folders.insert("/srv/dumps".to_owned());
        for left in [
            "/srv/dumps/1.dump",
            "/srv/dumps/2.dump.partial",
            "/srv/havn-1.partial",
            "/srv/film.partial",
        ] {
            disk.files.insert(left.to_owned(), vec![7]);
        }
    }
    files.clear_unfinished("dumps/").await.unwrap();
    files.clear_unfinished("not-there-yet/").await.unwrap();
    assert_eq!(names(&*files, "dumps").await, [("1.dump".to_owned(), 1)]);
    // Somebody else's stays.
    files.clear_unfinished("havn-").await.unwrap();
    assert_eq!(names(&*files, "").await, [("film.partial".to_owned(), 1)]);
}
