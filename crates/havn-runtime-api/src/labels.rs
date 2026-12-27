//! Labels Havn puts on what it creates, so state can be rebuilt from the engine.

/// The app a container belongs to.
pub const APP: &str = "havn.app";
/// The app process a container runs.
pub const PROCESS: &str = "havn.process";
/// The release version a container was started from.
pub const RELEASE: &str = "havn.release";
/// A one-off container (a job run or a command): it runs its command once
/// and is never started again. The value ties it to its record.
pub const ONCE: &str = "havn.once";
/// The installation of Havn that made it, on volumes too. Several can share
/// one engine, and each leaves alone what has another's.
pub const INSTALLATION: &str = "havn.installation";
