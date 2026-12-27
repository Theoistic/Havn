//! Object storage: the S3 server on its own listener, and the engine's
//! hold on it.

use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context as _;
use havn_engine::{ObjectStore, Objects, StoreRefusal};
use havn_storage::{Access, Error, Object, Options, Storage, Usage};
use havn_types::Timestamp;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::cli::StorageArgs;
use crate::settings::Settings;

/// Where S3 clients connect unless told otherwise.
const DEFAULT_LISTEN: &str = "127.0.0.1:7090";
/// How often what given-up uploads left behind is cleared away.
const SWEEP_EVERY: Duration = Duration::from_secs(3_600);

/// The store, opened, and where it is to listen. `None` when object
/// storage is off.
pub struct Prepared {
    storage: Storage,
    listen: SocketAddr,
    endpoint: String,
}

impl Prepared {
    /// What the engine is given.
    pub fn objects(&self) -> Objects {
        Objects {
            store: std::sync::Arc::new(Engine(self.storage.clone())),
            endpoint: self.endpoint.clone(),
        }
    }

    /// The address S3 clients are told, and where the store listens.
    pub fn address(&self) -> (&str, SocketAddr) {
        (&self.endpoint, self.listen)
    }
}

/// Opens the store in the data directory if `args` or `settings` turn
/// object storage on. Reads every bucket's list of objects: before the
/// engine starts.
pub fn prepare(args: &StorageArgs, settings: &Settings) -> anyhow::Result<Option<Prepared>> {
    let listen = args.storage_listen.or(settings.storage_listen);
    if !args.on && listen.is_none() {
        tracing::info!(
            "object storage is off (--storage or storage_listen in havn.toml turns it on)"
        );
        return Ok(None);
    }
    let listen = match listen {
        Some(listen) => listen,
        None => DEFAULT_LISTEN.parse()?,
    };
    let endpoint = match args.storage_url.as_ref().or(settings.storage_url.as_ref()) {
        Some(url) => {
            anyhow::ensure!(
                crate::settings::storage_url_is_valid(url),
                "--storage-url {url} is not an address for S3 clients: give one such as https://s3.example.com"
            );
            url.trim_end_matches('/').to_owned()
        }
        None if listen.ip().is_loopback() || listen.ip().is_unspecified() => {
            format!("http://localhost:{}", listen.port())
        }
        None => format!("http://{listen}"),
    };
    let root = settings.data_dir.join(havn_engine::backup::OBJECTS_DIR);
    let storage = open(&root)?;
    Ok(Some(Prepared {
        storage,
        listen,
        endpoint,
    }))
}

fn open(root: &Path) -> anyhow::Result<Storage> {
    Storage::open(root, Options::default())
        .with_context(|| format!("cannot open the object store in {}", root.display()))
}

/// Starts serving S3 until `shutdown`. Returns the tasks to wait for.
pub async fn start(
    prepared: Option<Prepared>,
    shutdown: CancellationToken,
) -> anyhow::Result<Vec<JoinHandle<()>>> {
    let Some(prepared) = prepared else {
        return Ok(Vec::new());
    };
    let listener = TcpListener::bind(prepared.listen)
        .await
        .with_context(|| format!("object storage cannot listen on {}", prepared.listen))?;
    tracing::info!(
        "object storage serves S3 on {}; clients are told {}",
        prepared.listen,
        prepared.endpoint
    );
    let serving = {
        let (storage, shutdown) = (prepared.storage.clone(), shutdown.clone());
        tokio::spawn(async move {
            if let Err(error) = storage.serve(listener, shutdown.cancelled_owned()).await {
                tracing::error!(%error, "object storage stopped serving");
            }
        })
    };
    let sweeping = tokio::spawn(async move {
        let mut every = tokio::time::interval(SWEEP_EVERY);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = every.tick() => {
                    let storage = prepared.storage.clone();
                    let _ = tokio::task::spawn_blocking(move || storage.sweep()).await;
                }
            }
        }
    });
    Ok(vec![serving, sweeping])
}

/// The store as the engine sees it.
struct Engine(Storage);

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the object store")
    }
}

impl ObjectStore for Engine {
    fn create(&self, bucket: &str) -> Result<(), String> {
        self.0.create(bucket).map_err(|error| error.to_string())
    }

    fn empty(&self, bucket: &str) -> Result<u64, String> {
        self.0.empty(bucket).map_err(|error| error.to_string())
    }

    fn delete(&self, bucket: &str) -> Result<(), StoreRefusal> {
        self.0.delete(bucket).map_err(|error| match error {
            Error::NotEmpty => StoreRefusal::NotEmpty,
            other => StoreRefusal::Failed(other.to_string()),
        })
    }

    fn grant(&self, access: Access) {
        self.0.grant(access);
    }

    fn objects(&self, bucket: &str) -> Result<Vec<Object>, String> {
        self.0.objects(bucket).map_err(|error| error.to_string())
    }

    fn hold(&self, bucket: &str, key: &str, file: &Path) -> Result<Option<Object>, String> {
        let held = self.0.hold(bucket, key, file);
        held.map_err(|error| error.to_string())
    }

    fn expire(&self, bucket: &str, before: Timestamp) -> Result<u64, String> {
        let before = u64::try_from(before.as_millis()).unwrap_or(0);
        let expired = self.0.expire(bucket, before);
        expired.map_err(|error| error.to_string())
    }

    fn receiving(&self, bucket: &str) -> Result<PathBuf, String> {
        self.0.receiving(bucket).map_err(|error| error.to_string())
    }

    fn put_back(&self, bucket: &str, received: &Path, object: &Object) -> Result<(), String> {
        let put = self.0.put_back(bucket, received, object);
        put.map_err(|error| error.to_string())
    }

    fn usage(&self) -> std::collections::BTreeMap<String, Usage> {
        self.0.usage()
    }

    fn take_used(&self) -> std::collections::BTreeSet<String> {
        self.0.take_used()
    }
}
