//! An app's release command, and the words for how its run went.
//!
//! It runs once, in a container of its own made from the new release,
//! before anything of a deploy goes live: typically a database migration.
//! The setting is `AppConfig::release_command`; a deploy runs the one that
//! was set when it began (`Deploy::release_command`), and
//! [`brings_code`](super::brings_code) says which deploys run it.
//!
//! The command itself is in the deploy's log and in none of the reasons a
//! deploy fails for: those are sent to wherever alerts go, and people put
//! passwords in commands.

/// How long it may run, the time to fetch the image included.
pub const LONGEST_SECS: i64 = 1_800;

/// Why its step is skipped when the app has none.
pub const NOT_SET: &str = "No release command is set";
/// What its step says, and the deploy's log, until it begins: the image may
/// have to be fetched first.
pub const PREPARING: &str = "Getting a container of the new release ready for the release command.";
/// Why it does not begin yet when what Havn does is not kept on disk.
pub const NOT_SAVED: &str = "Waiting: Havn cannot save its state to disk, and a restart could then run the release command twice. It begins once saving works again. The server log says what is wrong.";
/// Said when the deploy was called off as it began.
pub const BEGUN_AFTER_ALL: &str =
    "The release command had just begun when this deploy was called off, and was stopped.";
/// What the step that starts containers says when it failed before the
/// release command ran: there is nowhere to run them.
pub const NO_ROOM: &str = "Checked before the release command ran: there is no room";
/// Said whenever it may have done part of its work.
pub const CANNOT_UNDO: &str = "Havn cannot undo what it changed: check the database.";

/// What the exit code of a program that was killed is.
const KILLED: i64 = 137;

/// The line its output follows in the deploy's log.
pub fn begins(command: &str) -> String {
    format!("Running the release command: {command}")
}

/// Why the deploy fails when it exited with `code`.
pub fn exited(code: i64) -> String {
    let killed = if code == KILLED {
        ": it was killed for running out of memory, of which it gets as much as a replica of web"
    } else {
        ""
    };
    format!("The release command failed. It exited with {code}{killed}. {CANNOT_UNDO}")
}

/// Why the deploy fails when it went on past [`LONGEST_SECS`]. It may never
/// have `begun`.
pub fn too_long(begun: bool) -> String {
    let minutes = LONGEST_SECS / 60;
    if begun {
        format!(
            "The release command failed. It was stopped after {minutes} minutes, the longest it may run. {CANNOT_UNDO}"
        )
    } else {
        format!(
            "The release command did not start: its container was not ready within {minutes} minutes."
        )
    }
}
