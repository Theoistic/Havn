//! Who is signed in, and how they want things shown.

use serde::{Deserialize, Serialize};

use crate::clock::{Clock, Zone};

use super::{Describe, Described};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Session {
    /// Empty when nobody is signed in.
    pub name: String,
    pub initials: String,
    pub clock: Clock,
    /// What the link this page was opened with offers, as the server read
    /// it. Only ever set while nobody is signed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joining: Option<Joining>,
}

impl Session {
    pub fn signed_in(&self) -> bool {
        !self.name.is_empty()
    }
}

/// A link that lets someone in who has no passkey that works here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Joining {
    /// The link the first start of `havn server` printed: whoever follows
    /// it becomes the first admin.
    Setup,
    /// An invitation `by` sent to `email`.
    Invitation {
        email: String,
        by: String,
        /// Who has that address already: they stay who they are and make one
        /// more passkey.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        person: Option<String>,
    },
    /// The link does not let anyone in (any more), and why, in words.
    Spent(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Cmd {
    SignIn,
    SignOut,
    /// Asks whether the server is there. Sent by "Try now".
    Ping,
    SetZone(Zone),
    SetTwelveHour(bool),
    /// Follows the setup or invitation link this page was opened with:
    /// registers a first passkey called `passkey` and becomes a person
    /// called `name`. `email` is asked for only by the setup link; an
    /// invitation already names the address, and `name` counts for nothing in
    /// one to somebody who is here already. A session starts with it.
    Join {
        name: String,
        email: Option<String>,
        passkey: String,
    },
}

impl Describe for Cmd {
    fn describe(&self) -> Described {
        match self {
            Cmd::SignIn => Described::new("sign_in", ""),
            Cmd::SignOut => Described::new("sign_out", ""),
            Cmd::Ping => Described::new("ping", ""),
            Cmd::SetZone(zone) => Described::new("set_time_zone", zone.label()),
            Cmd::SetTwelveHour(on) => {
                Described::new("set_clock", if *on { "12-hour" } else { "24-hour" })
            }
            Cmd::Join { name, .. } => Described::new("accept_invitation", name),
        }
    }
}
