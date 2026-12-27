//! `havn server`: builds the control plane from its parts and runs it.
//!
//! Read this file to see how Havn fits together. Every dependency is
//! created here and handed to the code that needs it.

use std::fs::File;
use std::future::Future;
use std::io::IsTerminal as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use anyhow::Context as _;
use havn_api::AppState;
use havn_engine::{Config, Engine, Names, OwnAddress, ProxyPorts, Settle, SystemClock, host};
use havn_runtime_api::RuntimeConfig;
use havn_ui_contract::data::alerts::channels::web_address_problem;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::{Layer as _, SubscriberExt as _};
use tracing_subscriber::util::SubscriberInitExt as _;

use crate::cli::ServerArgs;
use crate::git::{GitRemotes, GitRepositories};
use crate::probe::HttpProbe;
use crate::senders::Senders;
use crate::servers::Servers;
use crate::settings::Settings;
use crate::update::Start;
use crate::{local, proxy, runtimes, service, settings, storage, update, usage};

/// Runs Havn until someone asks it to stop, or a new version of it is to take
/// over.
pub async fn run(args: ServerArgs, start: &Start) -> anyhow::Result<()> {
    log_to_stderr();
    let asked = asked_to_stop(start).context("the system does not say when Havn is to stop")?;
    let open = tokio::select! {
        open = open(args, start) => open?,
        () = asked.cancelled() => {
            service::tell(service::STOPPING);
            return Ok(());
        }
    };
    serve(open, asked, start).await
}

/// Everything Havn serves, open.
struct Open {
    /// The data directory is this Havn's for as long as this is held.
    claimed: File,
    engine: Engine,
    listener: TcpListener,
    ticking: JoinHandle<()>,
    measuring: [JoinHandle<()>; 2],
    links: Servers,
    proxy: proxy::Running,
    storing: Vec<JoinHandle<()>>,
    /// Ends all of them.
    shutdown: CancellationToken,
}

async fn open(args: ServerArgs, start: &Start) -> anyhow::Result<Open> {
    // The installation's settings: a wrong one stops the start before
    // anything else happens.
    let settings = local::settings(&args.installation)?;
    let claimed = local::claim(&settings.data_dir)?;

    // The container engine on this host.
    let registry = runtimes::registry();
    let config = RuntimeConfig {
        endpoint: args.engine.clone(),
    };
    let runtime = registry
        .connect(&args.runtime, &config)
        .await
        .with_context(|| {
            format!(
                "cannot start the `{}` runtime (available: {})",
                args.runtime,
                registry.names().join(", ")
            )
        })?;
    let engine_info = runtime
        .info()
        .await
        .context("the container engine did not answer")?;
    tracing::info!(
        engine = %engine_info.engine,
        version = %engine_info.engine_version,
        capabilities = ?runtime.caps().names(),
        "connected to the container engine"
    );

    // The installation's state, in the data directory.
    let known = Names::read(&settings.data_dir);
    let node_name = args.node_name.clone();
    let node_name = node_name.unwrap_or_else(|| name_by_default(known.server.as_deref()));
    let mut config = Config::new(node_name.clone());
    let cluster_name = settings.cluster_name.clone();
    config.cluster_name = cluster_name.unwrap_or_else(|| name_by_default(known.cluster.as_deref()));
    config.installation = settings.installation.clone();
    config.data_dir = Some(settings.data_dir.clone());
    config.public_origin = public_origin(&args, &settings)?;
    let token = bootstrap_token(&args)?;
    config.bootstrap_token = Some(token.clone());
    config.settle = Settle::Background;
    if let Some(problem) = args.alert_webhook.as_deref().and_then(web_address_problem) {
        anyhow::bail!("the alert webhook cannot be used. {problem}");
    }
    config.insight.webhook = args.alert_webhook.clone();
    config.notifier = Some(Arc::new(Senders));
    config.web_probe = Some(Arc::new(crate::probe::Readiness::new()?));
    config.probe = Some(Arc::new(HttpProbe::new()?));
    if let Some(repositories) = GitRepositories::open(&settings.data_dir).await? {
        config.git = Some(Arc::new(GitRemotes::new(&settings.data_dir)?));
        config.repositories = Some(Arc::new(repositories));
    }
    config.remote = Some(Arc::new(havn_remote::Carrier::default()));
    if args.dev {
        tracing::warn!("development mode: containers get one second to stop; not for production");
        config.stop_grace = std::time::Duration::from_secs(1);
    }
    let dev_key = if args.no_passkey {
        anyhow::ensure!(
            args.listen.ip().is_loopback(),
            "--no-passkey lets anyone who can reach Havn in; it only works when listening on this machine alone (127.0.0.1)"
        );
        Some(havn_engine::secret())
    } else {
        None
    };
    config.dev_sign_in = dev_key.clone();
    config.proxy = args.proxy.enabled;
    config.proxy_ports = ProxyPorts {
        http: args.proxy.proxy_http.port(),
        https: args.proxy.proxy_https.port(),
    };
    config.dev_upstream = args.proxy.dev_upstream;
    // The proxy is made before the engine, which is given its ACME
    // challenges to answer; it starts listening once the engine runs.
    let proxy = proxy::prepare(&args.proxy);
    let directory = acme_directory(&args, &settings)?;
    config.tls = crate::tls::tls(proxy.as_ref(), &args.proxy, &directory)?;
    if proxy.is_some() {
        tracing::info!(%directory, "certificates for domains are asked from this ACME directory");
    }
    // The object store reads what every bucket holds before the engine
    // starts; it starts listening once the engine runs.
    let objects = storage::prepare(&args.storage, &settings)?;
    config.objects = objects.as_ref().map(storage::Prepared::objects);
    if config.proxy {
        let objects = objects.as_ref().map(storage::Prepared::address);
        config.own_addresses = own_addresses(&config.public_origin, args.listen, objects);
    }
    config.updates = update::updates(&settings, start)?;
    let engine = Engine::start(runtime.clone(), Arc::new(SystemClock), config)
        .await
        .with_context(|| format!("cannot load the state in {}", settings.data_dir.display()))?;
    tracing::info!(
        data = %settings.data_dir.display(),
        zone = %settings.installation.zone.label(),
        "state loaded; copy the encryption key off this server with `havn key:export`"
    );
    start.noted();

    let setup_link = engine.setup_link();
    let origin = engine.public_origin().to_owned();

    let shutdown = CancellationToken::new();
    // Time passes for the engine: a tick every second.
    let ticking = tokio::spawn(engine.clone().run(shutdown.clone().cancelled_owned()));
    // What the containers here use.
    let measuring = usage::measure(&engine, &node_name, &runtime, &shutdown);
    // The servers that joined are reached over the connections their agents
    // make to the API.
    let links = Servers::new(engine.clone(), args.runtime.clone(), shutdown.clone());
    // The reverse proxy in front of the apps, if it is on.
    let proxy = proxy::start(proxy, &args.proxy, &engine, shutdown.clone()).await?;
    // Object storage, if it is on.
    let storing = storage::start(objects, shutdown.clone()).await?;

    let listener = TcpListener::bind(args.listen)
        .await
        .with_context(|| format!("cannot listen on {}", args.listen))?;
    tracing::info!("serving on http://{}", args.listen);
    match setup_link {
        Some(link) => {
            eprintln!(
                "Nobody can sign in yet. To become the first admin, open this link within an hour:"
            );
            eprintln!("  {link}");
            eprintln!("  (it works once; starting havn server again makes a new one)");
        }
        None => eprintln!("Open Havn at {origin}"),
    }
    if let Some(key) = &dev_key {
        eprintln!("Development: this address signs you in without a passkey, for this run:");
        eprintln!("  {origin}{}?key={key}", havn_api::DEV_SIGN_IN);
    }

    Ok(Open {
        claimed,
        engine,
        listener,
        ticking,
        measuring,
        links,
        proxy,
        storing,
        shutdown,
    })
}

/// Serves until `asked`, or until a new version of Havn is in place, and lets
/// everything finish.
async fn serve(open: Open, asked: CancellationToken, start: &Start) -> anyhow::Result<()> {
    let Open {
        claimed: _claimed,
        engine,
        listener,
        ticking,
        measuring,
        links,
        proxy,
        storing,
        shutdown,
    } = open;
    tokio::spawn({
        let (shutdown, engine) = (shutdown.clone(), engine.clone());
        async move {
            tokio::select! {
                () = asked.cancelled() => {}
                () = engine.replaced() => {
                    tracing::info!("a new version of Havn is in place: stopping, so that it is started");
                }
            }
            service::tell(service::STOPPING);
            shutdown.cancel();
        }
    });
    engine.ready();
    start.ready();
    service::tell(service::READY);

    let state = AppState {
        engine,
        ui: embedded_ui(),
        links: Some(Arc::new(links)),
    };
    let serving = havn_api::serve(listener, state, shutdown.clone().cancelled_owned());
    let ended = serve_and_tick(serving, ticking).await;
    shutdown.cancel();
    for task in measuring {
        task.await.context("measuring containers failed")?;
    }
    proxy.stopped().await;
    for task in storing {
        if let Err(error) = task.await {
            tracing::error!(%error, "an object storage task failed");
        }
    }
    ended
}

/// What Havn has to say goes to stderr: a terminal, or the log of the
/// service manager, which gets no colours.
pub fn log_to_stderr() {
    // The S3 library reports every request it refuses as an error, and
    // anyone can send those.
    let wanted = Targets::new()
        .with_default(LevelFilter::INFO)
        .with_target("s3s", LevelFilter::OFF);
    let lines = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal());
    tracing_subscriber::registry()
        .with(lines.with_filter(wanted))
        .init();
}

/// Cancelled once someone asks Havn to stop, which may be before everything is
/// open.
fn asked_to_stop(start: &Start) -> std::io::Result<CancellationToken> {
    let (stop_asked, start) = (stop_asked()?, start.clone());
    let asked = CancellationToken::new();
    tokio::spawn({
        let asked = asked.clone();
        async move {
            stop_asked.await;
            tracing::info!("shutting down");
            start.stop_asked();
            asked.cancel();
        }
    });
    Ok(asked)
}

/// Completes when someone asks Havn to stop: with Ctrl+C, or with the SIGTERM
/// that a service manager and `docker stop` send. Heard from this call on.
pub fn stop_asked() -> std::io::Result<impl Future<Output = ()>> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut pressed = signal(SignalKind::interrupt())?;
        let mut terminate = signal(SignalKind::terminate())?;
        Ok(async move {
            tokio::select! {
                _ = pressed.recv() => {}
                _ = terminate.recv() => {}
            }
        })
    }
    #[cfg(windows)]
    {
        let mut pressed = tokio::signal::windows::ctrl_c()?;
        Ok(async move {
            pressed.recv().await;
        })
    }
}

/// Waits until the API and the engine's ticks have both ended, as they do
/// when Havn is asked to stop. A tick that panics ends the wait at once with
/// an error: the API would go on answering with a state that never moves
/// again. Havn stops instead, and its service manager starts it from the
/// last state it saved.
async fn serve_and_tick(
    serving: impl Future<Output = std::io::Result<()>>,
    ticking: JoinHandle<()>,
) -> anyhow::Result<()> {
    tokio::try_join!(
        async { serving.await.context("the API stopped serving") },
        async { ticking.await.context("the engine stopped working") },
    )?;
    Ok(())
}

/// The ACME directory: the command line's, else the settings'.
fn acme_directory(args: &ServerArgs, settings: &Settings) -> anyhow::Result<String> {
    match &args.proxy.acme_directory {
        Some(directory) => {
            anyhow::ensure!(
                settings::is_web_address(directory),
                "--acme-directory {directory} is not the address of an ACME directory: give one such as {}",
                havn_proxy::certs::acme::LETS_ENCRYPT_STAGING
            );
            Ok(directory.clone())
        }
        None => Ok(settings.acme_directory.clone()),
    }
}

/// Where people open Havn: as given on the command line or in the
/// settings, or else this machine by name on the port listened on. A
/// passkey needs a host name, so a loopback or unspecified address becomes
/// `localhost`.
fn public_origin(args: &ServerArgs, settings: &Settings) -> anyhow::Result<String> {
    if let Some(url) = &args.public_url {
        anyhow::ensure!(
            settings::is_web_address(url),
            "--public-url (or HAVN_PUBLIC_URL) \"{url}\" is not an address to open Havn at: give one such as https://havn.example.com"
        );
    }
    if let Some(url) = args.public_url.as_ref().or(settings.public_url.as_ref()) {
        return Ok(url.trim_end_matches('/').to_owned());
    }
    let ip = args.listen.ip();
    Ok(if ip.is_loopback() || ip.is_unspecified() {
        format!("http://localhost:{}", args.listen.port())
    } else {
        format!("http://{}", args.listen)
    })
}

/// Havn's own addresses that the proxy serves, with certificates: where
/// people open Havn, listening on `listen`, and that of object storage.
/// Only an https address with a name can have one.
fn own_addresses(
    origin: &str,
    listen: SocketAddr,
    objects: Option<(&str, SocketAddr)>,
) -> Vec<OwnAddress> {
    std::iter::once((origin, listen))
        .chain(objects)
        .filter_map(|(url, listen)| {
            let host = settings::https_name(url)?;
            let ip = match listen.ip() {
                ip if !ip.is_unspecified() => ip,
                IpAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
                IpAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
            };
            Some(OwnAddress {
                host,
                upstream: SocketAddr::new(ip, listen.port()),
            })
        })
        .collect()
}

/// The fewest characters of an operator's token. Whoever guesses it may do
/// everything.
const SHORTEST_TOKEN: usize = 16;

/// The operator's token for the CLI and the API, or a fresh random one
/// that is printed once. An empty one is none: no request can show it.
fn bootstrap_token(args: &ServerArgs) -> anyhow::Result<String> {
    let given = args.bootstrap_token.as_ref();
    if let Some(token) = given.filter(|token| !token.is_empty()) {
        anyhow::ensure!(
            token.chars().count() >= SHORTEST_TOKEN,
            "HAVN_BOOTSTRAP_TOKEN (or --bootstrap-token) is too short to be a secret, and whoever guesses it may do everything: give at least {SHORTEST_TOKEN} characters that nobody can guess, or leave it out, and Havn makes one at each start"
        );
        return Ok(token.clone());
    }
    let token = format!("havn_{}", havn_engine::secret());
    eprintln!(
        "Token for the CLI and the API, for this run (set HAVN_BOOTSTRAP_TOKEN to choose your own):"
    );
    eprintln!("  {token}");
    Ok(token)
}

/// What Havn calls its server, and itself, when nothing says how this server
/// is called.
const NAMELESS: &str = "local";

/// What Havn calls its server, or itself, when nobody says: what this server
/// is called. One that is `known` as `local`, from when the system was not
/// asked, stays that: its containers, databases and volumes are on record
/// under that name, and people know it by it.
fn name_by_default(known: Option<&str>) -> String {
    let named = |variable| std::env::var(variable).ok().filter(|name| !name.is_empty());
    let named = ["HOSTNAME", "COMPUTERNAME"].into_iter().find_map(named);
    let by_system = || (known != Some(NAMELESS)).then(host::name).flatten();
    named
        .or_else(by_system)
        .unwrap_or_else(|| NAMELESS.to_owned())
}

#[cfg(feature = "embed-ui")]
fn embedded_ui() -> Option<Arc<dyn havn_api::UiAssets>> {
    Some(Arc::new(crate::ui::EmbeddedUi))
}

#[cfg(not(feature = "embed-ui"))]
fn embedded_ui() -> Option<Arc<dyn havn_api::UiAssets>> {
    None
}

#[cfg(test)]
mod tests {
    use std::future::{pending, ready};
    use std::time::Duration;

    use clap::Parser as _;

    use super::*;
    use crate::cli::{Cli, Command};

    fn args(given: &[&str]) -> ServerArgs {
        match Cli::try_parse_from([&["havn", "server"], given].concat()) {
            Ok(Cli {
                command: Command::Server(args),
                ..
            }) => *args,
            _ => panic!("{given:?} does not start a server"),
        }
    }

    #[test]
    fn an_address_on_the_command_line_is_checked_as_one_in_the_settings_is() {
        let settings = Settings::parse("").unwrap();
        let origin = |url: &str| public_origin(&args(&["--public-url", url]), &settings);
        assert_eq!(
            origin("https://havn.example.com/").unwrap(),
            "https://havn.example.com"
        );
        for wrong in ["havn.example.com", "https://", ""] {
            let refused = origin(wrong).unwrap_err().to_string();
            assert!(refused.contains("--public-url"), "{refused}");
        }
    }

    #[test]
    fn an_operators_token_is_long_or_made_up() {
        let token = |given: &str| bootstrap_token(&args(&["--bootstrap-token", given]));
        let own = "a-token-of-my-own";
        assert_eq!(token(own).unwrap(), own);
        assert!(token("").unwrap().starts_with("havn_"));
        let refused = token("letmein").unwrap_err().to_string();
        assert!(refused.contains("at least 16 characters"), "{refused}");
    }

    #[test]
    fn the_proxy_serves_havn_itself_only_at_an_https_name() {
        let own = |origin: &str, listen: &str, objects| {
            own_addresses(origin, listen.parse().expect("an address"), objects)
                .into_iter()
                .map(|own| format!("{} at {}", own.host, own.upstream))
                .collect::<Vec<_>>()
        };
        let objects = Some((
            "https://s3.example.com",
            SocketAddr::from(([0, 0, 0, 0], 7090)),
        ));
        assert_eq!(
            own("https://Havn.example.com", "127.0.0.1:7080", objects),
            [
                "havn.example.com at 127.0.0.1:7080",
                "s3.example.com at 127.0.0.1:7090"
            ]
        );
        for elsewhere in [
            "http://havn.example.com",
            "https://203.0.113.10",
            "https://localhost:7080",
            "http://localhost:7080",
        ] {
            assert!(
                own(elsewhere, "0.0.0.0:7080", None).is_empty(),
                "{elsewhere}"
            );
        }
    }

    #[tokio::test]
    async fn a_tick_that_panics_ends_the_server_with_an_error() {
        let ticking = tokio::spawn(async { panic!("a bug in a tick") });
        let ended =
            tokio::time::timeout(Duration::from_secs(10), serve_and_tick(pending(), ticking))
                .await
                .expect("the API alone does not keep the server up");
        let error = format!("{:#}", ended.unwrap_err());
        assert!(error.contains("the engine stopped working"), "{error}");
    }

    #[tokio::test]
    async fn an_asked_for_stop_ends_without_an_error() {
        let ticking = tokio::spawn(ready(()));
        serve_and_tick(ready(Ok(())), ticking).await.unwrap();
    }
}
