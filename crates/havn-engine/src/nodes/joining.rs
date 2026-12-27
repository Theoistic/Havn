//! Servers that join.
//!
//! A person makes a token, which lets one server in, once, within a day.
//! `havn join` on that server shows it and gets a credential of the server's
//! own, which its agent shows each time it connects from then on. Of both
//! only the hash is kept. A server whose record is gone has a credential that
//! opens nothing.

use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_contract::data::audit::{self, Via};
use havn_ui_contract::data::cluster::Os;
use havn_ui_contract::data::nodes::JoinToken;
use havn_ui_contract::data::system::{AgentAge, agent_age};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};
use serde::{Deserialize, Serialize};

use super::{Keep, note};
use crate::cluster;
use crate::engine::Engine;
use crate::identity::{self, hash, secret};
use crate::servers::Peer;
use crate::world::{Actor, Through, World, bring_back};

/// How long a join token lets a server in.
const TOKEN_LASTS: Duration = Duration::from_secs(24 * 3_600);
/// The most characters a server's name has, as in a host name.
const LONGEST_NAME: usize = 63;
/// Who a server that joins is in the audit log.
const JOINER: &str = "Join token";
const UNKNOWN_TOKEN: &str = "This join token does not work: it was used already, a newer one took its place, or it was not copied whole. Make a new one on the page Servers.";

/// What Havn keeps of a server that joined, also while it is silent.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Joined {
    /// The hash of the credential its agent shows.
    credential: String,
    pub at: Timestamp,
    /// The version of its agent when it last came.
    pub version: String,
    /// It has the name of a server that was taken out, and Havn has not looked
    /// yet for what stayed on that one's disks ([`super::left_here`]).
    #[serde(default)]
    pub(super) is_new_here: bool,
    /// Whether it runs Windows containers. Until its container engine says
    /// more, this is all there is to say of its system.
    pub windows: bool,
}

impl Joined {
    pub(crate) fn os(&self) -> Os {
        if self.windows {
            Os::Windows {
                version: "Windows".to_owned(),
                build: String::new(),
            }
        } else {
            Os::Linux {
                distro: "Linux".to_owned(),
                kernel: String::new(),
            }
        }
    }
}

/// The token that lets the next server in.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Invitation {
    /// Its hash.
    token: String,
    expires: Timestamp,
}

/// What a server that wants to join says.
#[derive(Clone, Debug)]
pub struct Joining {
    pub token: String,
    /// The name it wants to be known by.
    pub name: String,
    pub version: String,
    pub windows: bool,
}

/// Makes the token for the next server. An earlier one that was not used
/// stops working.
pub(super) fn new_token(world: &mut World) -> Outcome {
    let token = secret();
    let expires = world.now().plus(TOKEN_LASTS);
    let earlier = world.servers.invitation.replace(Invitation {
        token: hash(&token),
        expires,
    });
    let join = JoinToken {
        token,
        expires,
        address: world.setting.origin.clone(),
    };
    let handed = join.handed();
    world.nodes.join = Some(join);
    let mut note = "New join token made. It lets one server in, once, within a day.".to_owned();
    if earlier.is_some_and(|earlier| earlier.expires > world.now()) {
        note.push_str(" The one before it no longer works.");
    }
    if !world.setting.origin.starts_with("https://") {
        note.push_str(
            " No other server reaches Havn yet: it needs an https address, which is public_url in its settings.",
        );
    }
    Ok(Receipt::handing(note, handed))
}

fn refuse<T>(why: Why, message: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal::new(why, message))
}

/// Whether an agent of `version` is refused.
pub(crate) fn is_too_old(version: &str) -> bool {
    agent_age(version, env!("CARGO_PKG_VERSION")) == AgentAge::TooOld
}

fn check_version(version: &str) -> Result<(), Refusal> {
    if !is_too_old(version) {
        return Ok(());
    }
    let own = env!("CARGO_PKG_VERSION");
    refuse(
        Why::Refused,
        format!(
            "Havn on this server is version {version} and the Havn it connects to is {own}, which is too far apart. Install {own} here with the installer; what runs here goes on meanwhile."
        ),
    )
}

fn check_name(world: &World, name: &str) -> Result<(), Refusal> {
    let is_fine = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    let begins = name.starts_with(|c: char| c.is_ascii_alphanumeric());
    if !begins || name.len() > LONGEST_NAME || !name.chars().all(is_fine) {
        return refuse(
            Why::Invalid,
            format!(
                "A server cannot be called \"{name}\": a name has letters, digits, dots, dashes and underscores, begins with a letter or a digit, and has at most {LONGEST_NAME} characters. Choose one with --name."
            ),
        );
    }
    let is_taken = |other: &String| other.eq_ignore_ascii_case(name);
    if is_taken(&world.setting.node) || world.servers.joined.keys().any(is_taken) {
        return refuse(
            Why::Conflict,
            format!(
                "There is a server called {name} already. Choose another name with --name, or remove that server first if this one takes its place. The token still works."
            ),
        );
    }
    Ok(())
}

/// What letting a server in takes the place of, to be put back if that
/// cannot be saved.
struct Before {
    invitation: Option<Invitation>,
    in_clear: Option<JoinToken>,
    /// Its name was that of a server that was taken out.
    was_removed: bool,
}

/// Lets a server in, and answers its credential.
fn join(world: &mut World, joining: Joining) -> Result<(String, Before), Refusal> {
    let now = world.now();
    let shown = hash(joining.token.trim());
    let Some(invitation) = world.servers.invitation_with(&shown) else {
        return refuse(Why::Refused, UNKNOWN_TOKEN);
    };
    if invitation.expires <= now {
        return refuse(
            Why::Refused,
            "This join token has expired: one works for a day. Make a new one on the page Servers.",
        );
    }
    check_version(&joining.version)?;
    check_name(world, &joining.name)?;
    let credential = secret();
    let was_removed = world.servers.removed.remove(&joining.name);
    // What was known of another server by that name says nothing of this one.
    world.nodes.about.remove(&joining.name);
    world.servers.joined.insert(
        joining.name.clone(),
        Joined {
            credential: hash(&credential),
            at: now,
            version: joining.version,
            is_new_here: was_removed,
            windows: joining.windows,
        },
    );
    let before = Before {
        invitation: world.servers.invitation.take(),
        in_clear: world.nodes.join.take(),
        was_removed,
    };
    cluster::list_servers(world);
    super::list_details(world);
    note(world, &joining.name, "Joined.");
    Ok((credential, before))
}

/// The server `name` did not join after all.
fn undo(world: &mut World, name: &str, before: Before) {
    world.servers.joined.remove(name);
    if before.was_removed {
        world.servers.removed.insert(name.to_owned());
    }
    // One made in between stays the one that works.
    if world.servers.invitation.is_none() {
        world.servers.invitation = before.invitation;
        world.nodes.join = before.in_clear;
    }
    cluster::list_servers(world);
    super::list_details(world);
}

/// The server's clock was ahead: a token works no longer than one made now,
/// and no server joined later than now.
pub(super) fn clock_set_back(world: &mut World) {
    let now = world.now();
    let joined = world.servers.joined.values_mut();
    bring_back(joined.map(|server| &mut server.at), now);
    let invitation = world.servers.invitation.iter_mut();
    let shown = world.nodes.join.iter_mut().map(|join| &mut join.expires);
    let expires = invitation.map(|invitation| &mut invitation.expires);
    bring_back(expires.chain(shown), now.plus(TOKEN_LASTS));
}

impl Keep {
    /// The servers that joined, as their agents prove who they are.
    pub(crate) fn peers(&self) -> Vec<Peer> {
        let joined = self.joined.iter();
        joined
            .map(|(name, server)| Peer::new(name, &server.credential))
            .collect()
    }

    /// Whether another server has, or had, the name `name`: what is on record
    /// of it is that server's.
    pub(crate) fn knows(&self, name: &str) -> bool {
        self.joined.contains_key(name) || self.removed.contains(name)
    }

    /// The invitation that has a token with the hash `shown`.
    fn invitation_with(&self, shown: &str) -> Option<&Invitation> {
        let invitation = self.invitation.as_ref();
        invitation.filter(|invitation| invitation.token == shown)
    }
}

impl Engine {
    /// Lets the server at `address` in if it shows a join token, and answers
    /// the credential its agent connects with from then on.
    pub fn join(&self, joining: Joining, address: &str) -> Result<String, Refusal> {
        // Anyone can send a wrong token, so it is not written down each time.
        let shown = hash(joining.token.trim());
        if self.world().servers.invitation_with(&shown).is_none() {
            tracing::info!(
                address,
                "a server tried to join with a token that does not work"
            );
            return refuse(Why::Refused, UNKNOWN_TOKEN);
        }
        let name = joining.name.clone();
        let actor = Actor {
            name: JOINER.to_owned(),
            via: Via::Cli,
            address: address.to_owned(),
            through: Through::Token,
        };
        let (answer, saved) = self.change(|world| join(world, joining));
        let answer = match (answer, saved) {
            (Ok((credential, _)), Ok(())) => Ok(credential),
            // What is not on disk is forgotten by a restart, and the server
            // would have a credential nobody knows.
            (Ok((_, before)), Err(_)) => {
                let _ = self.change(|world| undo(world, &name, before));
                refuse(
                    Why::Failed,
                    "Havn could not save that this server joined, so it did not. See Havn's own log for why, then run the same command again.",
                )
            }
            (Err(refusal), _) => Err(refusal),
        };
        let result = match &answer {
            Ok(_) => audit::Result::Succeeded,
            Err(refusal) if refusal.why == Why::Failed => {
                audit::Result::Failed(refusal.message.clone())
            }
            Err(refusal) => audit::Result::Denied(refusal.message.clone()),
        };
        let _ = self.change(|world| {
            identity::write(world, &actor, "join_server", &name, result, "");
        });
        answer
    }

    /// The server whose agent, of `version`, shows `credential`, or why it
    /// may not connect. `None` when no server has that credential.
    pub fn recognise(&self, credential: &str, version: &str) -> Option<Result<Peer, Refusal>> {
        let shown = hash(credential);
        let (peer, is_news) = {
            let world = self.world();
            let mut joined = world.servers.joined.iter();
            let (name, known) = joined.find(|(_, server)| server.credential == shown)?;
            (Peer::new(name, &shown), known.version != version)
        };
        if is_news {
            // For the page only: it is said again each time it comes.
            let _ = self.change(|world| {
                let mut joined = world.servers.joined.values_mut();
                if let Some(server) = joined.find(|server| server.credential == shown) {
                    version.clone_into(&mut server.version);
                }
            });
        }
        Some(match check_version(version) {
            Ok(()) => Ok(peer),
            Err(refusal) => {
                let own = env!("CARGO_PKG_VERSION");
                let why = format!(
                    "its Havn is {version}, too far apart from {own} here; install {own} there with the installer"
                );
                self.inner.servers.stays_away(&peer, &why);
                Err(refusal)
            }
        })
    }
}
