//! `havn join` and `havn agent`: what runs on a server beside the one Havn
//! runs on.
//!
//! The agent connects to Havn and keeps that connection open, so this server
//! needs no port that anyone can reach. Over it Havn speaks to the container
//! engine here and to what its apps publish on this server's own address, and
//! asks how the server is doing. The agent decides nothing and keeps nothing
//! but what it proves who it is with: while Havn is away, everything here
//! goes on as it is.

mod address;
mod dial;
mod identity;

use std::io::{self, BufRead as _, IsTerminal as _};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use async_trait::async_trait;
use havn_api_types::JoinRequest;
use havn_engine::{Host, HostSource as _, Lookout, host};
use havn_link::{Io, Targets, stay_linked};
use havn_runtime_api::RuntimeConfig;

use self::address::Address;
use self::dial::Dialler;
use self::identity::Identity;
use crate::cli::{AgentArgs, JoinArgs};
use crate::runtimes::EngineHere;
use crate::{local, server, service};

/// How long `havn join` waits for Havn.
const JOINING: Duration = Duration::from_secs(30);

/// Makes this server one of the Havn at the address given.
pub async fn join(args: JoinArgs) -> anyhow::Result<()> {
    let address = Address::parse(&args.address)?;
    let name = args
        .name
        .or_else(host::name)
        .context("this server does not say what it is called: give it a name with --name")?;
    let folder = &args.folder.data_dir;
    // Before the token is used up: it works once.
    Identity::check_folder(folder)?;
    let token = match args.token {
        Some(token) => token,
        None => ask_token()?,
    };
    let request = JoinRequest {
        token: token.trim().to_owned(),
        name: name.clone(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        windows: cfg!(windows),
    };
    let dialler = Dialler::new(&address)?;
    let credential = tokio::time::timeout(JOINING, dialler.join(&request))
        .await
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
        .with_context(|| format!("this server did not join the Havn at {address}"))?;
    let identity = Identity {
        address: address.to_string(),
        name: name.clone(),
        credential,
    };
    identity.write(folder).with_context(|| {
        format!(
            "Havn knows this server as {name} now, but what its agent signs in with could not be kept in {}. Remove {name} on Havn's page Servers, and join again with a new token",
            folder.display()
        )
    })?;
    println!("This server is {name} now, one of the servers of the Havn at {address}.");
    println!(
        "Its agent connects it. If it does not run yet, start it with: havn agent --data-dir {}",
        folder.display()
    );
    Ok(())
}

/// The join token from the standard input: what is piped in, or what the
/// person at the terminal types.
fn ask_token() -> anyhow::Result<String> {
    let mut input = io::stdin().lock();
    if input.is_terminal() {
        eprint!("The join token, from Havn's page Servers: ");
    }
    let mut token = String::new();
    input
        .read_line(&mut token)
        .context("the join token cannot be read")?;
    anyhow::ensure!(
        !token.trim().is_empty(),
        "no join token was given. Havn's page Servers gives the whole command, with one in it"
    );
    Ok(token)
}

/// Runs the agent until someone asks it to stop.
pub async fn run(args: AgentArgs) -> anyhow::Result<()> {
    server::log_to_stderr();
    let stop_asked = server::stop_asked().context("the system does not say when to stop")?;
    let folder = args.folder.data_dir;
    let identity = Identity::read(&folder)?;
    let _claimed = local::claim(&folder)?;
    let config = RuntimeConfig {
        endpoint: args.engine,
    };
    let targets = Arc::new(ThisServer {
        engine: EngineHere::find(&args.runtime, &config)
            .with_context(|| format!("cannot use the `{}` runtime", args.runtime))?,
        lookout: Lookout::new(&Host::system()),
    });
    tracing::info!(
        name = identity.name,
        havn = identity.address,
        "the agent of this server"
    );
    service::tell(service::READY);
    tokio::select! {
        () = stay_linked(|| dial(&folder), targets) => {}
        () = stop_asked => tracing::info!("shutting down"),
    }
    service::tell(service::STOPPING);
    Ok(())
}

/// Connects to Havn. What this server proves who it is with is read each
/// time, since `havn join` may have been run again.
async fn dial(folder: &Path) -> io::Result<impl Io + use<>> {
    let identity = Identity::read(folder).map_err(said)?;
    let address = Address::parse(&identity.address).map_err(said)?;
    let dialler = Dialler::new(&address).map_err(said)?;
    dialler.link(&identity.credential).await
}

fn said(error: anyhow::Error) -> io::Error {
    io::Error::other(format!("{error:#}"))
}

/// Where the streams that Havn opens lead to here.
struct ThisServer {
    engine: EngineHere,
    lookout: Lookout,
}

#[async_trait]
impl Targets for ThisServer {
    async fn engine(&self) -> io::Result<Box<dyn Io>> {
        self.engine.connect().await
    }

    async fn host(&self) -> io::Result<Vec<u8>> {
        serde_json::to_vec(&self.lookout.report().await).map_err(io::Error::other)
    }
}
