//! Who pushes. A push may take an hour to arrive, and what may be done with
//! it is decided when it has: by then its token may be gone.

use havn_ui_contract::data::audit::Via;
use havn_ui_contract::data::{Command, Refusal, Why};
use serde::{Deserialize, Serialize};

use crate::access::{Admission, admit_token};
use crate::world::{Actor, Through, World};

/// Who began a push, as the state notes it until the push has arrived.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Pusher {
    name: String,
    via: Via,
    address: String,
    /// The hash of the token it came with. By its name alone a token made
    /// after that one was revoked would be taken for it. `None`: the token
    /// Havn was started with.
    token: Option<String>,
}

impl Pusher {
    /// `actor`, who was just let in.
    pub fn new(world: &World, actor: &Actor) -> Result<Self, Refusal> {
        let token = match actor.through {
            Through::Token => {
                let kept = world.identity.secrets.get(&actor.name);
                Some(kept.cloned().ok_or_else(|| revoked(&actor.name))?)
            }
            Through::Trusted | Through::Session(_) | Through::Bootstrap => None,
        };
        Ok(Self {
            name: actor.name.clone(),
            via: actor.via,
            address: actor.address.clone(),
            token,
        })
    }

    /// The one the audit log and the deploy name.
    pub fn actor(&self) -> Actor {
        Actor {
            name: self.name.clone(),
            via: self.via,
            address: self.address.clone(),
            through: match self.token {
                Some(_) => Through::Token,
                None => Through::Bootstrap,
            },
        }
    }

    /// Refuses `command`, a deploy of `app`, unless they may still send it.
    pub fn check(&self, world: &World, app: &str, command: &Command) -> Result<(), Refusal> {
        let Some(token) = &self.token else {
            return Ok(());
        };
        if world.identity.secrets.get(&self.name) != Some(token) {
            return Err(revoked(&self.name));
        }
        let known = world.data.admin.token(&self.name);
        if known.is_some_and(|token| token.expired(world.now())) {
            return Err(Refusal::new(
                Why::Refused,
                format!(
                    "The token {} expired before the push had arrived.",
                    self.name
                ),
            ));
        }
        let_in(admit_token(world, &self.name, command), app)
    }
}

fn revoked(token: &str) -> Refusal {
    Refusal::new(
        Why::Refused,
        format!("The token {token} was revoked before the push had arrived."),
    )
}

/// What `admission` to deploy `app` means for a push, which cannot wait for
/// a person.
pub(super) fn let_in(admission: Admission, app: &str) -> Result<(), Refusal> {
    match admission {
        Admission::Go => Ok(()),
        Admission::Deny(refusal) => Err(refusal),
        Admission::Hold => Err(Refusal::new(
            Why::Refused,
            format!("A person has to approve a deploy of {app} by this token, so it cannot push."),
        )),
    }
}
