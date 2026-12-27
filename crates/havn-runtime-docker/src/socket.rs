//! The engine of this machine as a bare connection, for something else to
//! speak Docker's API over: what [`crate::DockerRuntime::over`] needs at the
//! other end.

use std::io;

use bollard::context::resolve_host;
use havn_runtime_api::{Result, RuntimeConfig, RuntimeError};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;

/// Where Docker's own installers put the engine.
#[cfg(unix)]
const DEFAULT: &str = "unix:///var/run/docker.sock";
#[cfg(windows)]
const DEFAULT: &str = "npipe:////./pipe/docker_engine";

/// Where this machine's engine listens.
#[derive(Clone, Debug)]
pub struct EngineSocket(Place);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    #[cfg(unix)]
    Unix(String),
    #[cfg(windows)]
    Pipe(String),
    Tcp(String),
}

trait Connection: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Connection for T {}

impl EngineSocket {
    /// Finds the engine as [`crate::DockerRuntime::connect`] does, and does
    /// not try it.
    pub fn find(config: &RuntimeConfig) -> Result<Self> {
        let address = match &config.endpoint {
            Some(endpoint) => endpoint.clone(),
            None => resolve_host(DEFAULT).map_err(crate::unavailable)?,
        };
        match place(&address) {
            Some(place) => Ok(Self(place)),
            None => Err(RuntimeError::Unavailable(format!(
                "Havn cannot connect to a container engine at {address}"
            ))),
        }
    }

    /// A new connection to it.
    pub async fn connect(&self) -> io::Result<impl AsyncRead + AsyncWrite + Send + Unpin + use<>> {
        let connection: Box<dyn Connection> = match &self.0 {
            #[cfg(unix)]
            Place::Unix(path) => Box::new(tokio::net::UnixStream::connect(path).await?),
            #[cfg(windows)]
            Place::Pipe(path) => Box::new(open_pipe(path).await?),
            Place::Tcp(address) => Box::new(TcpStream::connect(address).await?),
        };
        Ok(connection)
    }
}

fn place(address: &str) -> Option<Place> {
    let (scheme, rest) = address.split_once("://")?;
    match scheme {
        #[cfg(unix)]
        "unix" => Some(Place::Unix(rest.to_owned())),
        #[cfg(windows)]
        "npipe" => Some(Place::Pipe(rest.to_owned())),
        "tcp" | "http" => Some(Place::Tcp(rest.trim_end_matches('/').to_owned())),
        _ => None,
    }
}

/// Opens a named pipe, waiting for its server to be ready for one more.
/// Whoever asks says how long that may take.
#[cfg(windows)]
async fn open_pipe(path: &str) -> io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    const ERROR_PIPE_BUSY: i32 = 231;
    loop {
        match tokio::net::windows::named_pipe::ClientOptions::new().open(path) {
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            opened => return opened,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_engine_is_found_where_docker_says_it_is() {
        #[cfg(unix)]
        assert_eq!(
            place("unix:///var/run/docker.sock"),
            Some(Place::Unix("/var/run/docker.sock".to_owned()))
        );
        #[cfg(windows)]
        assert_eq!(
            place("npipe:////./pipe/docker_engine"),
            Some(Place::Pipe("//./pipe/docker_engine".to_owned()))
        );
        assert_eq!(
            place("tcp://127.0.0.1:2375/"),
            Some(Place::Tcp("127.0.0.1:2375".to_owned()))
        );
        for unknown in ["ssh://admin@elsewhere", "https://elsewhere", "/a/path"] {
            let config = RuntimeConfig {
                endpoint: Some(unknown.to_owned()),
            };
            let refused = EngineSocket::find(&config).expect_err("it is refused");
            assert!(refused.to_string().contains(unknown), "{refused}");
        }
    }
}
