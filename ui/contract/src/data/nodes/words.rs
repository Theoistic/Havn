//! What is said and written down when a server joins, is emptied, given up on
//! or taken out.

use super::Back;
use crate::data::Receipt;

/// What makes a Linux server join, in the folder of the unpacked archive.
/// `handed` is that of [`super::JoinToken`].
///
/// The token goes in through a pipe. As an argument every user of that server
/// could read it.
pub fn join_linux(handed: &str) -> String {
    let (address, token) = two(handed);
    format!("echo {token} | sudo ./install.sh --join {address}")
}

/// The same for Windows, as administrator: there is no service for its agent,
/// which runs as long as its window is open.
pub fn join_windows(handed: &str) -> String {
    let (address, token) = two(handed);
    format!("echo {token} | .\\havn.exe join {address}\n.\\havn.exe agent")
}

fn two(handed: &str) -> (&str, &str) {
    handed.split_once(' ').unwrap_or((handed, ""))
}

fn containers(count: usize) -> String {
    match count {
        1 => "1 container".to_owned(),
        count => format!("{count} containers"),
    }
}

/// What is said of `count` runs of jobs and one-off commands that were under
/// way on a server nobody waits for any longer.
pub fn lost(count: usize) -> String {
    match count {
        1 => "1 run or command there counts as lost: how it ended is not known.".to_owned(),
        count => {
            format!("{count} runs and commands there count as lost: how they ended is not known.")
        }
    }
}

/// The answer to emptying `node`.
pub fn emptying(node: &str) -> Receipt {
    Receipt::note(format!(
        "Moving containers off {node}, a few at a time. Each stops once its replacement has started on another server."
    ))
}

/// The answer to removing `node`, which reports and has something on it.
pub fn leaving(node: &str) -> Receipt {
    Receipt::note(format!(
        "Moving containers off {node}, a few at a time. It is removed once that is done and nothing under way needs it."
    ))
}

/// The answer to removing `node` at once, which `ran` containers.
pub fn removed(node: &str, ran: usize) -> Receipt {
    Receipt::note(match ran {
        0 => format!("Removed {node}."),
        ran => format!(
            "Removed {node}. What it ran, {}, is started on the other servers where there is room.",
            containers(ran)
        ),
    })
}

/// The answer to giving up on `node`: `gone` containers are started elsewhere,
/// `stay` fit nowhere, and `ended` runs and commands are not waited for.
pub fn gave_up(node: &str, gone: usize, stay: usize, ended: usize) -> Receipt {
    let mut said = Vec::new();
    if gone > 0 {
        let gone = containers(gone);
        said.push(format!("Starting {gone} of {node} on other servers."));
    }
    match stay {
        0 => {}
        1 => said.push("1 fits nowhere and stays unknown.".to_owned()),
        stay => said.push(format!("{stay} fit nowhere and stay unknown.")),
    }
    if ended > 0 {
        said.push(lost(ended));
    }
    Receipt::note(said.join(" "))
}

/// Written down when `by` gave up on a silent server.
pub fn given_up(by: &str, gone: usize, ended: usize) -> String {
    let mut line = match gone {
        0 => format!("{by} gave up on it."),
        gone => format!("{by} had {} of it started elsewhere.", containers(gone)),
    };
    if ended > 0 {
        line = format!("{line} {}", lost(ended));
    }
    line
}

/// How many containers a server that is back still had although they were
/// given up, by what becomes of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CameBack {
    /// Replicas again, because there were too few without them.
    pub stay: usize,
    /// They serve until the others do without them.
    pub for_now: usize,
    /// Nothing wants them any more, so they are removed.
    pub unwanted: usize,
}

impl CameBack {
    /// Counts one more.
    pub fn count(&mut self, back: Back) {
        *match back {
            Back::ToStay => &mut self.stay,
            Back::ForNow => &mut self.for_now,
            Back::Unwanted => &mut self.unwanted,
        } += 1;
    }

    /// Written down when the server is back, if there is something to say.
    pub fn line(self) -> Option<String> {
        let mut said = Vec::new();
        match self.for_now {
            0 => {}
            1 => said.push("1 container it still ran serves again. It stops once its app has all its replicas without it.".to_owned()),
            count => said.push(format!("{count} containers it still ran serve again. A few at a time they stop, each once its app has all its replicas without it.")),
        }
        match self.stay {
            0 => {}
            1 => said.push(
                "1 container it still ran is a replica again: its app had too few.".to_owned(),
            ),
            count => said.push(format!(
                "{count} containers it still ran are replicas again: their apps had too few."
            )),
        }
        match self.unwanted {
            0 => {}
            1 => said
                .push("1 container it still had is removed: nothing wants it any more.".to_owned()),
            count => said.push(format!(
                "{count} containers it still had are removed: nothing wants them any more."
            )),
        }
        (!said.is_empty()).then(|| format!("Reported again. {}", said.join(" ")))
    }
}

/// Why a container that was back for now stays.
pub const NO_ROOM_ELSEWHERE: &str = "no server has room for its replacement";

/// Written down when `container`, which was back for now, stays after all.
pub fn stays(container: &str, why: &str) -> String {
    format!("{container} stays here: {why}.")
}

/// Written down when a server joined under the name of one that was taken out,
/// and Havn looked for what stayed on its disks: what it `found`, and what is
/// `lost`.
pub(super) fn data_here(found: &[String], lost: &[String]) -> Option<String> {
    let mut said = Vec::new();
    if !found.is_empty() {
        said.push(format!("Found on its disks: {}.", found.join(", ")));
    }
    if !lost.is_empty() {
        said.push(format!(
            "Not on its disks: {}. Nothing was made in place of that.",
            lost.join(", ")
        ));
    }
    (!said.is_empty()).then(|| said.join(" "))
}

/// Said of a database or a volume that is deleted after its server `node` was
/// taken out.
pub fn data_stays(node: &str) -> String {
    format!("Its data stays on the disks of {node}, which was removed.")
}

/// Written down when a server that was to be removed after emptying it is not.
pub const NOT_REMOVED: &str = "Not removed: more is left here than was said when it was asked for. Look at what is left and why, then remove it again.";
