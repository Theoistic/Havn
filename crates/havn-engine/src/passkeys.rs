//! Passkeys: proving who is at the keyboard (WebAuthn), with `webauthn-rs`.
//!
//! Every ceremony has two halves with the browser in between. The server
//! begins one and hands the browser its options; the browser asks the
//! authenticator (a fingerprint, a face, a security key) and sends back
//! what it signed; the server finishes the ceremony against what it kept
//! from the beginning. What is kept in between lives here, in memory, for
//! a few minutes: a restart in the middle only means pressing the button
//! again.
//!
//! - Signing in: the options list every passkey that works here, so the
//!   browser offers the person's own; the answer says which one signed, and
//!   so who it is. Failures count per address towards the lock-out.
//! - Enrolling: a signed-in person adds a passkey to their account, or
//!   someone with a setup or invitation link becomes a person with their
//!   first one, and is signed in with it. An invitation to somebody who is
//!   here already adds one to their account as well.
//!
//! Passkeys are bound to the host name of the address Havn is opened at
//! ([`crate::Config::public_origin`]). An IP address cannot carry them;
//! then every ceremony is refused, saying what to do instead. After that name
//! changed the ones there are do not work until it is changed back: [`start`]
//! logs what to do.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_contract::data::admin::{Person, email_problem, person_name_problem};
use havn_ui_contract::data::audit;
use havn_ui_contract::data::session::Joining;
use havn_ui_contract::data::system::{self, passkey_name_problem};
use havn_ui_contract::data::{Command, Describe, Outcome, Receipt, Refusal, Why};
use webauthn_rs::prelude::{
    PasskeyAuthentication, PasskeyRegistration, PublicKeyCredential, RegisterPublicKeyCredential,
    Url, Uuid, Webauthn, WebauthnBuilder,
};

use crate::access::Arrival;
use crate::engine::Engine;
use crate::identity::{
    self, ATTEMPTS, Account, Credential, LOCK_SECS, MOST_PASSKEYS, SETUP_SECS, hash, locked_until,
    secret, visitor,
};
use crate::world::{Actor, Through, World};

/// How long the browser has between the two halves of a ceremony.
const CEREMONY_SECS: u64 = 300;
/// The most ceremonies kept at once. Anyone can begin one, so there is a
/// limit; the oldest gives way.
const MOST_CEREMONIES: usize = 64;
/// The most sign-ins one address can have under way: whoever begins more
/// only ends their own.
const MOST_SIGN_INS: usize = 8;

/// The first half of a ceremony, for the browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Begun {
    /// Names the ceremony when the browser comes back with its answer.
    pub ceremony: String,
    /// The options for `navigator.credentials`, as JSON.
    pub options: String,
}

/// What someone wants a new passkey for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Enrolment {
    /// A signed-in person adds one to their account.
    Passkey { name: String },
    /// Someone follows a setup or invitation link.
    Join {
        link: String,
        name: String,
        email: Option<String>,
        passkey: String,
    },
}

/// How a ceremony ended: the answer, and the cookie of the session it
/// opened, if it opened one.
#[derive(Debug)]
pub struct Signed {
    pub outcome: Outcome,
    pub cookie: Option<String>,
}

impl Signed {
    fn refused(refusal: Refusal) -> Self {
        Self {
            outcome: Err(refusal),
            cookie: None,
        }
    }
}

/// What a person becomes by finishing an enrolment.
#[derive(Clone, Debug)]
enum Purpose {
    AddPasskey {
        person: String,
        name: String,
        /// The link they followed, where they are not signed in.
        link: Option<String>,
    },
    Setup {
        name: String,
        email: String,
        passkey: String,
    },
    Invitation {
        email: String,
        link: String,
        name: String,
        passkey: String,
    },
}

enum Ceremony {
    SignIn {
        state: PasskeyAuthentication,
        visitor: String,
        began: Timestamp,
    },
    Enrol {
        state: PasskeyRegistration,
        user: Uuid,
        purpose: Purpose,
        began: Timestamp,
    },
}

impl Ceremony {
    fn began(&self) -> Timestamp {
        match self {
            Self::SignIn { began, .. } | Self::Enrol { began, .. } => *began,
        }
    }
}

/// The relying party, and the ceremonies under way.
pub(crate) struct Passkeys {
    /// Why passkeys cannot work here, when they cannot.
    webauthn: Result<Webauthn, String>,
    /// The host name they are made for.
    host: String,
    ceremonies: Mutex<BTreeMap<String, Ceremony>>,
}

impl Passkeys {
    pub fn new(origin: &str, cluster: &str) -> Self {
        let webauthn = relying_party(origin, cluster);
        if let Err(why) = &webauthn {
            tracing::warn!("{why}");
        }
        Self {
            webauthn,
            host: host_of(origin).unwrap_or_default(),
            ceremonies: Mutex::default(),
        }
    }

    fn webauthn(&self) -> Result<&Webauthn, Refusal> {
        self.webauthn
            .as_ref()
            .map_err(|why| Refusal::new(Why::Refused, why.clone()))
    }

    fn keep(&self, ceremony: Ceremony, now: Timestamp) -> String {
        let mut all = self
            .ceremonies
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        all.retain(|_, kept| !stale(kept, now));
        if let Ceremony::SignIn { visitor, .. } = &ceremony {
            make_room(
                &mut all,
                MOST_SIGN_INS,
                |kept| matches!(kept, Ceremony::SignIn { visitor: other, .. } if other == visitor),
            );
        }
        make_room(&mut all, MOST_CEREMONIES, |_| true);
        let id = secret();
        all.insert(id.clone(), ceremony);
        id
    }

    fn take(&self, id: &str, now: Timestamp) -> Option<Ceremony> {
        self.ceremonies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id)
            .filter(|ceremony| !stale(ceremony, now))
    }
}

/// Lets the oldest of the ceremonies that `count` go until there is room
/// for one more among at most `most`.
fn make_room(all: &mut BTreeMap<String, Ceremony>, most: usize, count: impl Fn(&Ceremony) -> bool) {
    let mut counted: Vec<(Timestamp, String)> = all
        .iter()
        .filter(|(_, kept)| count(kept))
        .map(|(id, kept)| (kept.began(), id.clone()))
        .collect();
    counted.sort_unstable();
    let over = (counted.len() + 1).saturating_sub(most);
    for (_, id) in counted.into_iter().take(over) {
        all.remove(&id);
    }
}

fn stale(ceremony: &Ceremony, now: Timestamp) -> bool {
    now.duration_since(ceremony.began()) > Duration::from_secs(CEREMONY_SECS)
}

/// The relying party for `origin`, or why there can be none.
fn relying_party(origin: &str, cluster: &str) -> Result<Webauthn, String> {
    let url = Url::parse(origin).map_err(|_| {
        format!("Passkeys cannot work: Havn's public address \"{origin}\" is not an address.")
    })?;
    let Some(host) = url.domain() else {
        let port = url
            .port()
            .map(|port| format!(":{port}"))
            .unwrap_or_default();
        return Err(format!(
            "Passkeys need a host name, and Havn's public address {origin} is an IP address. Open Havn by a name, such as http://localhost{port}, and make that its public address."
        ));
    };
    let name = if cluster.is_empty() { "Havn" } else { cluster };
    WebauthnBuilder::new(host, &url)
        .and_then(|builder| builder.rp_name(name).build())
        .map_err(|error| format!("Passkeys cannot work at {origin}: {error}."))
}

/// The host name of `origin`, if it has one: an IP address is none.
fn host_of(origin: &str) -> Option<String> {
    let url = Url::parse(origin).ok()?;
    url.domain().map(str::to_owned)
}

fn credentials(world: &World) -> impl Iterator<Item = &Credential> {
    let accounts = world.identity.accounts.values();
    accounts.flat_map(|account| &account.passkeys)
}

/// The host names that passkeys were made for, if none was made for `host`:
/// then nobody can sign in there.
fn made_elsewhere(world: &World, host: &str) -> Option<String> {
    let made_for: BTreeSet<&str> = credentials(world).map(|kept| kept.host.as_str()).collect();
    if made_for.is_empty() || made_for.contains(host) {
        return None;
    }
    Some(Vec::from_iter(made_for).join(", "))
}

/// Says in the log when nobody can sign in, because the host name of Havn's
/// own address is another one than before.
pub(crate) fn start(world: &mut World) {
    let Some(host) = host_of(&world.setting.origin) else {
        return;
    };
    let accounts = world.identity.accounts.values_mut();
    let unknown = accounts
        .flat_map(|account| &mut account.passkeys)
        .filter(|kept| kept.host.is_empty());
    unknown.for_each(|kept| kept.host.clone_from(&host));
    if let Some(made_for) = made_elsewhere(world, &host) {
        tracing::warn!(
            "nobody can sign in at {host}: every passkey was made for {made_for}, and one works only at the name it was made for. Run {LINK_COMMAND} on this server with the token of the operator, for a link to make another, or change public_url back"
        );
    }
}

/// How the operator gets somebody in who has no passkey that works.
const LINK_COMMAND: &str = "`havn people:link EMAIL`";

/// Who the development sign-in signs in as.
pub const DEV_PERSON: &str = "Developer";

/// Makes the setup link while nobody can sign in, and returns it to be
/// printed. Only its hash is kept, so each start makes a new one and the
/// old one stops working.
pub(crate) fn setup_link(world: &mut World) -> Option<String> {
    if !world.data.admin.people.is_empty() {
        world.identity.setup = None;
        return None;
    }
    let link = secret();
    world.identity.setup = Some(identity::SetupLink {
        hash: hash(&link),
        expires: world.now().plus(Duration::from_secs(SETUP_SECS)),
    });
    Some(format!("{}/#link={link}", world.setting.origin))
}

/// What `link` offers, as the sign-in page should say it.
pub(crate) fn joining(world: &World, link: &str) -> Joining {
    let wanted = hash(link);
    let now = world.now();
    if let Some(setup) = &world.identity.setup
        && setup.hash == wanted
    {
        return if !world.data.admin.people.is_empty() {
            Joining::Spent(
                "Havn is set up already. Ask one of its admins to invite you.".to_owned(),
            )
        } else if now >= setup.expires {
            Joining::Spent(
                "This setup link worked for an hour after havn server printed it. Start havn server again for a new one."
                    .to_owned(),
            )
        } else {
            Joining::Setup
        };
    }
    let invitation = world
        .identity
        .links
        .iter()
        .find(|(_, kept)| **kept == wanted)
        .and_then(|(email, _)| {
            world
                .data
                .admin
                .invitations
                .iter()
                .find(|invitation| invitation.email == *email)
        });
    match invitation {
        Some(invitation) if invitation.expired(now) => Joining::Spent(format!(
            "This invitation expired on {}. Ask {} for a new link.",
            world.clock().date(invitation.expires),
            invitation.by
        )),
        Some(invitation) => Joining::Invitation {
            email: invitation.email.clone(),
            by: invitation.by.clone(),
            person: world.data.admin.name_at(&invitation.email),
        },
        None => Joining::Spent(
            "It was used already, revoked, or replaced by a newer link. Ask an admin for a new invitation."
                .to_owned(),
        ),
    }
}

/// The person `actor` is, for adding a passkey.
fn enrolling_person(world: &World, actor: Option<&Actor>) -> Result<String, Refusal> {
    actor
        .filter(|actor| matches!(actor.through, Through::Session(_) | Through::Trusted))
        .and_then(|actor| identity::person_of(world, actor))
        .ok_or_else(|| {
            Refusal::new(
                Why::Refused,
                "A passkey belongs to a person signed in in a browser. Sign in first.",
            )
        })
}

/// Someone not signed in, as the audit log records a failed attempt.
fn stranger(arrival: &Arrival) -> Actor {
    Actor {
        name: "someone not signed in".to_owned(),
        via: audit::Via::WebUi,
        address: arrival.address.clone(),
        through: Through::Trusted,
    }
}

fn person(name: &str, arrival: &Arrival) -> Actor {
    Actor {
        name: name.to_owned(),
        via: audit::Via::WebUi,
        address: arrival.address.clone(),
        through: Through::Trusted,
    }
}

impl Engine {
    /// Begins signing in from `address`: the options list every passkey
    /// that works here.
    pub fn begin_sign_in(&self, address: &str) -> Result<Begun, Refusal> {
        let webauthn = self.inner.passkeys.webauthn()?;
        let now = self.inner.clock.now();
        let world = self.world();
        if let Some(until) = locked_until(&world, address, now) {
            return Err(Refusal::new(
                Why::Refused,
                format!(
                    "Too many failed attempts. Nothing is tried until {}.",
                    world.clock().time(until)
                ),
            ));
        }
        let host = &self.inner.passkeys.host;
        if let Some(made_for) = made_elsewhere(&world, host) {
            return Err(Refusal::new(
                Why::Refused,
                format!(
                    "Nobody can sign in at {host} yet: every passkey was made for {made_for}, and one works only at the name it was made for. Whoever runs the server can make you a link to add one: {LINK_COMMAND}."
                ),
            ));
        }
        let keys: Vec<_> = credentials(&world)
            .filter(|kept| kept.host == *host)
            .map(|kept| kept.key.clone())
            .collect();
        if keys.is_empty() {
            return Err(Refusal::new(
                Why::Refused,
                "Nobody can sign in yet. Open the setup link that havn server printed when it started.",
            ));
        }
        let (options, state) = webauthn
            .start_passkey_authentication(&keys)
            .map_err(|error| {
                Refusal::new(
                    Why::Failed,
                    format!("Havn could not begin signing in: {error}."),
                )
            })?;
        drop(world);
        let options = serde_json::to_string(&options).map_err(|error| {
            Refusal::new(
                Why::Failed,
                format!("Havn could not begin signing in: {error}."),
            )
        })?;
        let ceremony = self.inner.passkeys.keep(
            Ceremony::SignIn {
                state,
                visitor: visitor(address),
                began: now,
            },
            now,
        );
        Ok(Begun { ceremony, options })
    }

    /// Finishes signing in with what the browser's authenticator signed.
    /// Success opens a session; every failure counts towards the lock-out
    /// of the address it came from.
    pub fn finish_sign_in(&self, ceremony: &str, credential: &str, arrival: &Arrival) -> Signed {
        let webauthn = match self.inner.passkeys.webauthn() {
            Ok(webauthn) => webauthn,
            Err(refusal) => return Signed::refused(refusal),
        };
        let now = self.inner.clock.now();
        let Some(Ceremony::SignIn { state, .. }) = self.inner.passkeys.take(ceremony, now) else {
            return Signed::refused(Refusal::new(
                Why::Refused,
                "Signing in took too long, or was finished already. Press the button again.",
            ));
        };
        let mut world = self.world();
        world.data.now = now;
        let attempt = Command::System(system::Cmd::Attempt);
        if let Some(until) = locked_until(&world, &arrival.address, now) {
            let refusal = Refusal::new(
                Why::Refused,
                format!(
                    "Too many failed attempts. Nothing is tried until {}.",
                    world.clock().time(until)
                ),
            );
            return self.signed(world, Signed::refused(refusal));
        }

        let answer: Option<PublicKeyCredential> = serde_json::from_str(credential).ok();
        let owner = answer.as_ref().and_then(|answer| {
            let id = answer.get_credential_id();
            world.identity.accounts.iter().find_map(|(name, account)| {
                account
                    .passkeys
                    .iter()
                    .position(|credential| credential.key.cred_id().as_slice() == id)
                    .map(|index| (name.clone(), index))
            })
        });
        let verified = match (&answer, &owner) {
            (Some(answer), Some(_)) => Some(webauthn.finish_passkey_authentication(answer, &state)),
            _ => None,
        };
        let (name, index, result) = match (owner, verified) {
            (Some((name, index)), Some(Ok(result))) => (name, index, result),
            (owner, _) => {
                let unknown = owner.is_none();
                let refusal = fail(&mut world, &arrival.address, unknown);
                let stranger = stranger(arrival);
                let outcome = world.refuse(&stranger, &attempt, refusal);
                return self.signed(
                    world,
                    Signed {
                        outcome,
                        cookie: None,
                    },
                );
            }
        };

        world.identity.attempts.remove(&visitor(&arrival.address));
        if let Some(credential) = world
            .identity
            .accounts
            .get_mut(&name)
            .and_then(|account| account.passkeys.get_mut(index))
        {
            credential.key.update_credential(&result);
            credential.last_used = Some(now);
        }
        let cookie = identity::open_session(&mut world, &name, &arrival.device, &arrival.address);
        let described = attempt.describe();
        identity::write(
            &mut world,
            &person(&name, arrival),
            described.action,
            &described.target,
            audit::Result::Succeeded,
            "",
        );
        self.signed(
            world,
            Signed {
                outcome: Ok(Receipt::silent()),
                cookie: Some(cookie),
            },
        )
    }

    /// Begins making a passkey: for the signed-in `actor`, or for someone
    /// following a link. What is wrong with the names is refused here,
    /// before the browser asks anyone for anything.
    pub fn begin_enrolment(
        &self,
        enrolment: Enrolment,
        actor: Option<&Actor>,
    ) -> Result<Begun, Refusal> {
        let webauthn = self.inner.passkeys.webauthn()?;
        let now = self.inner.clock.now();
        let mut world = self.world();
        world.data.now = now;
        let purpose = match enrolment {
            Enrolment::Passkey { name } => {
                let person = enrolling_person(&world, actor)?;
                Purpose::AddPasskey {
                    person,
                    name: name.trim().to_owned(),
                    link: None,
                }
            }
            Enrolment::Join {
                link,
                name,
                email,
                passkey,
            } => match joining(&world, &link) {
                Joining::Setup => Purpose::Setup {
                    name: name.trim().to_owned(),
                    email: email.unwrap_or_default().trim().to_lowercase(),
                    passkey: passkey.trim().to_owned(),
                },
                Joining::Invitation {
                    person: Some(person),
                    ..
                } => Purpose::AddPasskey {
                    person,
                    name: passkey.trim().to_owned(),
                    link: Some(link),
                },
                Joining::Invitation { email, .. } => Purpose::Invitation {
                    email,
                    link,
                    name: name.trim().to_owned(),
                    passkey: passkey.trim().to_owned(),
                },
                Joining::Spent(why) => return Err(Refusal::new(Why::Missing, why)),
            },
        };
        check(&world, &purpose)?;

        let (user, user_name, display) = match &purpose {
            Purpose::AddPasskey { person, .. } => {
                let account = world.identity.accounts.get(person);
                let email = world
                    .data
                    .admin
                    .person(person)
                    .map(|shown| shown.email.clone());
                (
                    account.map_or_else(Uuid::new_v4, |account| account.user),
                    email.unwrap_or_else(|| person.clone()),
                    person.clone(),
                )
            }
            Purpose::Setup { name, email, .. } | Purpose::Invitation { name, email, .. } => {
                (Uuid::new_v4(), email.clone(), name.clone())
            }
        };
        // No exclusion list: webauthn-rs 0.6.3 refuses an excluded
        // credential as "an algorithm that was not allowed", which would
        // tell the person the wrong thing. A passkey registered already is
        // refused by the check in `finish_enrolment`, across all accounts.
        let (options, state) = webauthn
            .start_passkey_registration(user, &user_name, &display, None)
            .map_err(|error| {
                Refusal::new(
                    Why::Failed,
                    format!("Havn could not begin making a passkey: {error}."),
                )
            })?;
        drop(world);
        let options = serde_json::to_string(&options).map_err(|error| {
            Refusal::new(
                Why::Failed,
                format!("Havn could not begin making a passkey: {error}."),
            )
        })?;
        let ceremony = self.inner.passkeys.keep(
            Ceremony::Enrol {
                state,
                user,
                purpose,
                began: now,
            },
            now,
        );
        Ok(Begun { ceremony, options })
    }

    /// Finishes making a passkey with what the browser's authenticator
    /// made, and does what it was for. Someone who followed a link is
    /// signed in with it.
    pub fn finish_enrolment(
        &self,
        ceremony: &str,
        credential: &str,
        actor: Option<&Actor>,
        arrival: &Arrival,
    ) -> Signed {
        let webauthn = match self.inner.passkeys.webauthn() {
            Ok(webauthn) => webauthn,
            Err(refusal) => return Signed::refused(refusal),
        };
        let now = self.inner.clock.now();
        let Some(Ceremony::Enrol {
            state,
            user,
            purpose,
            ..
        }) = self.inner.passkeys.take(ceremony, now)
        else {
            return Signed::refused(Refusal::new(
                Why::Refused,
                "Making the passkey took too long, or was finished already. Press the button again.",
            ));
        };
        let made = serde_json::from_str::<RegisterPublicKeyCredential>(credential)
            .map_err(|error| error.to_string())
            .and_then(|answer| {
                webauthn
                    .finish_passkey_registration(&answer, &state)
                    .map_err(|error| error.to_string())
            });
        let key = match made {
            Ok(key) => key,
            Err(error) => {
                return Signed::refused(Refusal::new(
                    Why::Failed,
                    format!(
                        "The browser's new passkey did not check out ({error}). Nothing was saved; try again."
                    ),
                ));
            }
        };

        let mut world = self.world();
        world.data.now = now;
        // Everything is checked again: the world may have moved on while
        // the browser was asking.
        if let Err(refusal) = check(&world, &purpose) {
            return self.signed(world, Signed::refused(refusal));
        }
        if credentials(&world).any(|kept| kept.key.cred_id() == key.cred_id()) {
            let refusal = Refusal::new(
                Why::Conflict,
                "That passkey is registered here already. Use another one, or sign in with it.",
            );
            return self.signed(world, Signed::refused(refusal));
        }
        world.identity.next_passkey += 1;
        let credential = |name: &str, id: u32| Credential {
            id,
            name: name.to_owned(),
            host: self.inner.passkeys.host.clone(),
            added: now,
            last_used: None,
            key,
        };
        let id = world.identity.next_passkey;

        let signed = match purpose {
            Purpose::AddPasskey { person, name, link } => {
                if let Some(account) = world.identity.accounts.get_mut(&person) {
                    account.passkeys.push(credential(&name, id));
                }
                // Whoever followed a link is signed in with it, as who it
                // was for: not as whoever that browser was signed in as.
                let shown = world.data.admin.person(&person);
                let email = shown.map(|shown| shown.email.clone());
                let by = link
                    .and(email)
                    .map(|email| use_up_invitation(&mut world, &email));
                let cookie = by.is_some().then(|| {
                    identity::open_session(&mut world, &person, &arrival.device, &arrival.address)
                });
                let actor = actor
                    .filter(|_| by.is_none())
                    .cloned()
                    .unwrap_or_else(|| self::person(&person, arrival));
                let command = Command::System(system::Cmd::AddPasskey { name: name.clone() });
                let described = command.describe();
                identity::write(
                    &mut world,
                    &actor,
                    described.action,
                    &described.target,
                    audit::Result::Succeeded,
                    &by.map_or_else(String::new, |by| format!("With a link that {by} made.")),
                );
                Signed {
                    outcome: Ok(Receipt::note(format!(
                        "Added {name}. You can sign in with it from now on."
                    ))),
                    cookie,
                }
            }
            Purpose::Setup {
                name,
                email,
                passkey,
            } => {
                world.identity.setup = None;
                let cookie = welcome(
                    &mut world,
                    &name,
                    &email,
                    user,
                    credential(&passkey, id),
                    arrival,
                );
                identity::write(
                    &mut world,
                    &person(&name, arrival),
                    "set_up_havn",
                    &email,
                    audit::Result::Succeeded,
                    "The first admin, through the setup link.",
                );
                let cluster = world.data.cluster.name.clone();
                Signed {
                    outcome: Ok(Receipt::note(format!(
                        "Welcome, {name}. You are the first admin of {cluster}. Invite the others from Admin, People."
                    ))),
                    cookie: Some(cookie),
                }
            }
            Purpose::Invitation {
                email,
                name,
                passkey,
                ..
            } => {
                let by = use_up_invitation(&mut world, &email);
                let cookie = welcome(
                    &mut world,
                    &name,
                    &email,
                    user,
                    credential(&passkey, id),
                    arrival,
                );
                identity::write(
                    &mut world,
                    &person(&name, arrival),
                    "accept_invitation",
                    &email,
                    audit::Result::Succeeded,
                    &format!("Invited by {by}."),
                );
                Signed {
                    outcome: Ok(Receipt::note(format!(
                        "Welcome, {name}. You are an admin now, and can sign in with your passkey."
                    ))),
                    cookie: Some(cookie),
                }
            }
        };
        self.signed(world, signed)
    }

    /// Development only: signs a browser in without a passkey, as the
    /// person [`DEV_PERSON`], who is added the first time. Answers the
    /// session's cookie, or `None` when this start has no development
    /// sign-in or `key` is not its key.
    pub fn dev_sign_in(&self, key: &str, arrival: &Arrival) -> Option<String> {
        let wanted = self.inner.config.dev_sign_in.as_deref()?;
        if hash(key) != hash(wanted) {
            return None;
        }
        let mut world = self.world();
        if !world.identity.accounts.contains_key(DEV_PERSON) {
            let now = world.now();
            world.data.admin.people.push(Person {
                name: DEV_PERSON.to_owned(),
                email: "developer@localhost".to_owned(),
                last_active: now,
            });
            let account = Account::new(Uuid::new_v4(), world.clock());
            world
                .identity
                .accounts
                .insert(DEV_PERSON.to_owned(), account);
        }
        let cookie =
            identity::open_session(&mut world, DEV_PERSON, &arrival.device, &arrival.address);
        let _ = self.keep(world);
        self.changed();
        Some(cookie)
    }

    /// Keeps the world after a ceremony and passes its end on.
    fn signed(&self, world: std::sync::MutexGuard<'_, World>, signed: Signed) -> Signed {
        let saved = self.keep(world);
        self.changed();
        match saved {
            Err(reason) if signed.outcome.is_ok() => Signed::refused(reason),
            _ => signed,
        }
    }
}

/// Takes away the invitation to `email` with its link, which works once.
/// Returns who sent it.
fn use_up_invitation(world: &mut World, email: &str) -> String {
    world.identity.links.remove(email);
    let invitations = &mut world.data.admin.invitations;
    let at = invitations.iter().position(|kept| kept.email == email);
    at.map(|at| invitations.remove(at).by).unwrap_or_default()
}

/// Adds the person someone becomes by following a link, with their first
/// passkey, and opens their session. Returns the cookie.
fn welcome(
    world: &mut World,
    name: &str,
    email: &str,
    user: Uuid,
    credential: Credential,
    arrival: &Arrival,
) -> String {
    let now = world.now();
    world.data.admin.people.push(Person {
        name: name.to_owned(),
        email: email.to_owned(),
        last_active: now,
    });
    let mut account = Account::new(user, world.clock());
    account.passkeys.push(credential);
    world.identity.accounts.insert(name.to_owned(), account);
    identity::open_session(world, name, &arrival.device, &arrival.address)
}

/// What is wrong with `purpose` in the world as it is, if anything.
fn check(world: &World, purpose: &Purpose) -> Result<(), Refusal> {
    let people = &world.data.admin.people;
    match purpose {
        Purpose::AddPasskey { person, name, link } => {
            let Some(account) = world.identity.accounts.get(person) else {
                return Err(Refusal::new(
                    Why::Missing,
                    format!("{person} is not here any more."),
                ));
            };
            let shown: Vec<system::Passkey> = account
                .passkeys
                .iter()
                .map(|credential| system::Passkey {
                    id: credential.id,
                    name: credential.name.clone(),
                    added: credential.added,
                    last_used: credential.last_used,
                })
                .collect();
            if let Some(problem) = passkey_name_problem(name, &shown) {
                return Err(Refusal::new(Why::Invalid, problem));
            }
            // With a link there may be more: whoever needs one cannot sign in
            // to remove any.
            if let Some(link) = link {
                return match joining(world, link) {
                    Joining::Spent(why) => Err(Refusal::new(Why::Missing, why)),
                    _ => Ok(()),
                };
            }
            if account.passkeys.len() >= MOST_PASSKEYS {
                return Err(Refusal::new(
                    Why::Refused,
                    format!(
                        "{MOST_PASSKEYS} passkeys is the most one person can have. Remove one first."
                    ),
                ));
            }
        }
        Purpose::Setup {
            name,
            email,
            passkey,
        } => {
            if !people.is_empty() {
                return Err(Refusal::new(
                    Why::Conflict,
                    "Havn is set up already. Ask one of its admins to invite you.",
                ));
            }
            let setup_works = world
                .identity
                .setup
                .as_ref()
                .is_some_and(|setup| world.now() < setup.expires);
            if !setup_works {
                return Err(Refusal::new(
                    Why::Missing,
                    "This setup link no longer works. Start havn server again for a new one.",
                ));
            }
            joiner_problems(people, name, Some(email), passkey)?;
        }
        Purpose::Invitation {
            email,
            link,
            name,
            passkey,
        } => {
            match joining(world, link) {
                Joining::Invitation { email: invited, .. } if invited == *email => {}
                Joining::Spent(why) => return Err(Refusal::new(Why::Missing, why)),
                _ => {
                    return Err(Refusal::new(
                        Why::Missing,
                        format!(
                            "There is no invitation to {email} any more. It was revoked meanwhile."
                        ),
                    ));
                }
            }
            if let Some(holder) = people.iter().find(|person| person.email == *email) {
                return Err(Refusal::new(
                    Why::Conflict,
                    format!("{} already has the address {email}.", holder.name),
                ));
            }
            joiner_problems(people, name, None, passkey)?;
        }
    }
    Ok(())
}

fn joiner_problems(
    people: &[Person],
    name: &str,
    email: Option<&str>,
    passkey: &str,
) -> Result<(), Refusal> {
    let problem = person_name_problem(name, people)
        .or_else(|| email.and_then(email_problem))
        .or_else(|| passkey_name_problem(passkey, &[]));
    match problem {
        Some(problem) if problem.starts_with("Someone here") => {
            Err(Refusal::new(Why::Conflict, problem))
        }
        Some(problem) => Err(Refusal::new(Why::Invalid, problem)),
        None => Ok(()),
    }
}

/// The server's clock was ahead: no address stays locked for longer than
/// from now.
pub fn clock_set_back(world: &mut World) {
    let latest = world.now().plus(Duration::from_secs(LOCK_SECS));
    for attempts in world.identity.attempts.values_mut() {
        attempts.locked_until = attempts.locked_until.min(Some(latest));
    }
}

/// Counts a failed attempt from `address` and says why it failed. The
/// fifth in a row locks the address for five minutes.
fn fail(world: &mut World, address: &str, unknown: bool) -> Refusal {
    let now = world.now();
    let what = if unknown {
        "Havn does not know this passkey"
    } else {
        "Havn could not verify that passkey"
    };
    let attempts = world.identity.attempts.entry(visitor(address)).or_default();
    attempts.failed += 1;
    attempts.last = Some(now);
    if attempts.failed >= ATTEMPTS {
        attempts.failed = 0;
        let until = now.plus(Duration::from_secs(LOCK_SECS));
        attempts.locked_until = Some(until);
        return Refusal::new(
            Why::Refused,
            format!(
                "{what}, and that was the fifth failed attempt. Nothing is tried until {}.",
                world.clock().time(until)
            ),
        );
    }
    Refusal::new(
        Why::Refused,
        if unknown {
            "Havn does not know this passkey. Use one you added on your account page, or ask another admin to invite you again."
        } else {
            "Havn could not verify that passkey. Try again, or use another one you added on your account page."
        },
    )
}
