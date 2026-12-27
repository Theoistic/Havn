//! What the service manager that started Havn is told: systemd's
//! notification protocol (`sd_notify`), which is one datagram to the socket
//! named in `NOTIFY_SOCKET`. Without that variable nobody asked.

use std::ffi::OsString;

/// The variable that systemd sets for a service of `Type=notify`.
pub const SOCKET: &str = "NOTIFY_SOCKET";

/// Everything Havn serves is open: the start is over.
pub const READY: &str = "READY=1";
/// Havn was asked to stop, and is doing so.
pub const STOPPING: &str = "STOPPING=1";

fn socket() -> Option<OsString> {
    std::env::var_os(SOCKET).filter(|socket| !socket.is_empty())
}

/// Whether whatever started Havn waits to be told that it is ready. It then
/// also starts Havn again when it stops, as `packaging/havn.service` says.
pub fn is_told() -> bool {
    cfg!(unix) && socket().is_some()
}

/// Tells the service manager `state`, if there is one.
pub fn tell(state: &str) {
    #[cfg(unix)]
    if let Some(socket) = socket()
        && let Err(error) = send(&socket, state)
    {
        tracing::warn!(%error, state, "could not tell the service manager");
    }
    #[cfg(not(unix))]
    let _ = state;
}

#[cfg(unix)]
fn send(socket: &std::ffi::OsStr, state: &str) -> std::io::Result<()> {
    use std::os::unix::net::UnixDatagram;

    let from = UnixDatagram::unbound()?;
    // `@` stands for a name of the kernel's own, which is no file.
    #[cfg(target_os = "linux")]
    {
        use std::os::linux::net::SocketAddrExt as _;
        use std::os::unix::ffi::OsStrExt as _;
        if let Some(name) = socket.as_bytes().strip_prefix(b"@") {
            let to = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
            return from.send_to_addr(state.as_bytes(), &to).map(drop);
        }
    }
    from.send_to(state.as_bytes(), socket).map(drop)
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::os::unix::net::UnixDatagram;

    use super::*;

    #[test]
    fn the_service_manager_reads_what_it_is_told() {
        let path = std::env::temp_dir().join(format!("havn-notify-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let manager = UnixDatagram::bind(&path).unwrap();
        send(path.as_os_str(), READY).unwrap();
        let mut told = [0; 64];
        let length = manager.recv(&mut told).unwrap();
        assert_eq!(&told[..length], b"READY=1");
        std::fs::remove_file(&path).unwrap();
        assert!(send(path.as_os_str(), READY).is_err(), "nobody listens");
    }
}
