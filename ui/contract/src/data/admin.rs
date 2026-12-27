//! People, invitations, tokens and sessions.
//!
//! There is one kind of person: an admin. Whoever can sign in can do
//! everything, so this area is about who gets in, not about what each may
//! do. People sign in with a passkey that Havn itself holds. Machines and
//! AI agents are not people: they act through tokens, and a token has a
//! scope and an end date.
//!
//! An invitation is a link that works once. The server hands it to the
//! admin who invited, in the command's receipt, to pass on; once an email
//! server is set up it is also sent to the invited address. An invitation to
//! somebody who is here already lets them make one more passkey. A new token's
//! secret comes back the same way as a link, once, and is never part of a
//! snapshot.
//!
//! The rules that decide whether something is allowed (`*_problem`) live
//! here so that the screens can say what is wrong before anything is sent
//! and the backend can refuse with the same words when it is sent anyway.

use std::time::Duration;

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

use super::apps::App;
use super::{
    Describe, Described, Outcome, Receipt, Refusal, Why,
    audit::{self, Via},
};

/// How long an invitation can be accepted.
pub const INVITATION_DAYS: u64 = 7;
/// A token nobody has used for this long is called out.
pub const UNUSED_DAYS: u64 = 90;
/// How many older audit entries one request brings.
pub const AUDIT_PAGE: u64 = 50;
/// The session lengths on offer, in hours.
pub const SESSION_HOURS: [u32; 3] = [8, 24, 168];

// ---- people ----

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Person {
    pub name: String,
    pub email: String,
    pub last_active: Timestamp,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Invitation {
    pub email: String,
    pub by: String,
    pub sent: Timestamp,
    pub expires: Timestamp,
}

impl Invitation {
    pub fn expired(&self, now: Timestamp) -> bool {
        now.as_millis() >= self.expires.as_millis()
    }
}

/// What became of sending an invitation's link to the invited address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mailed {
    /// There is no email server to send it through.
    NoServer,
    Sent,
    /// The reason, ending without a full stop.
    Failed(String),
    /// The server has the email and did not say whether it took it: how
    /// that came, ending without a full stop.
    Unsure(String),
}

impl Mailed {
    /// What the admin who invited `email` is told; `again` for a new link
    /// to an invitation there was.
    pub fn note(&self, email: &str, again: bool) -> String {
        let made = if again {
            format!("A new link for {email}.")
        } else {
            format!("Invited {email}.")
        };
        let sent = match self {
            Self::NoServer => {
                "No email server is set up, so give them the link yourself.".to_owned()
            }
            Self::Sent => "The link was sent to them by email.".to_owned(),
            Self::Failed(why) => {
                format!("The email with the link was not sent: {why}. Give them the link yourself.")
            }
            Self::Unsure(why) => format!(
                "It is not certain that the email with the link was sent: {why}. Ask them, or give them the link yourself."
            ),
        };
        let works = if again {
            "The old link no longer works.".to_owned()
        } else {
            format!("It works once, for {INVITATION_DAYS} days.")
        };
        format!("{made} {sent} {works}")
    }
}

/// What comes with a link for `name`, who is here already, to make another
/// passkey.
pub fn passkey_link_note(name: &str) -> String {
    format!(
        "Give this link to {name}, to make another passkey and sign in. It works once, for {INVITATION_DAYS} days. The passkeys that {name} already has are kept."
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RequestState {
    Waiting,
    Approved {
        by: String,
        at: Timestamp,
    },
    Denied {
        by: String,
        at: Timestamp,
    },
    /// Nothing is left to decide: what it was about is gone.
    Lapsed {
        why: String,
    },
}

/// Something an AI agent asked to do that only a person may allow.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    pub id: u32,
    /// The token the agent acts through.
    pub agent: String,
    /// How it asked. The audit log says the same of what is decided.
    #[serde(default = "from_an_agent")]
    pub via: Via,
    /// The command's name, as the audit log spells it.
    pub action: String,
    /// The same in words: `delete the app`.
    pub wants: String,
    pub target: String,
    /// What the agent gave as its reason.
    pub reason: String,
    pub asked: Timestamp,
    pub state: RequestState,
}

/// How a request arrived that an earlier Havn kept without saying so.
fn from_an_agent() -> Via {
    Via::Agent
}

// ---- tokens ----

/// Where AI agents reach Havn, after the address people open it at.
pub const AGENTS_AT: &str = "/mcp";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TokenKind {
    Ci,
    Service,
    Agent,
}

impl TokenKind {
    pub const ALL: [TokenKind; 3] = [Self::Ci, Self::Service, Self::Agent];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Ci => "CI",
            Self::Service => "Service",
            Self::Agent => "AI agent",
        }
    }

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Ci => "ci",
            Self::Service => "service",
            Self::Agent => "agent",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.slug() == slug)
    }
}

/// What a token may do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    /// Everything an admin can do, except what always waits for a person.
    Full,
    ReadOnly,
    /// Deploy to these apps and read them; nothing else.
    Deploy(Vec<String>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Token {
    pub name: String,
    pub kind: TokenKind,
    pub scope: Scope,
    pub by: String,
    pub created: Timestamp,
    /// `None` never expires.
    pub expires: Option<Timestamp>,
    pub last_used: Option<Timestamp>,
    /// What went wrong because of this token, if anything did.
    pub trouble: Option<String>,
}

impl Token {
    pub fn expired(&self, now: Timestamp) -> bool {
        self.expires
            .is_some_and(|at| now.as_millis() >= at.as_millis())
    }
}

// ---- sessions ----

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Sessions {
    /// How long a person stays signed in without doing anything.
    pub hours: u32,
    /// Who last signed everyone out, and when.
    pub everyone_out: Option<(String, Timestamp)>,
}

// ---- everything ----

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Data {
    pub people: Vec<Person>,
    pub invitations: Vec<Invitation>,
    /// Newest first.
    pub requests: Vec<Request>,
    pub tokens: Vec<Token>,
    pub sessions: Sessions,
    /// Audit entries the server holds that are older than the loaded ones.
    pub audit_older: u64,
}

impl Data {
    pub fn person(&self, name: &str) -> Option<&Person> {
        self.people.iter().find(|person| person.name == name)
    }

    pub fn token(&self, name: &str) -> Option<&Token> {
        self.tokens.iter().find(|token| token.name == name)
    }

    pub fn request(&self, id: u32) -> Option<&Request> {
        self.requests.iter().find(|request| request.id == id)
    }

    /// The requests that wait for a person, newest first.
    pub fn waiting(&self) -> impl Iterator<Item = &Request> {
        self.requests
            .iter()
            .filter(|request| request.state == RequestState::Waiting)
    }

    /// Why `name` cannot be removed by `you`, if they cannot. Someone must
    /// always be left who can sign in, and nobody removes themselves.
    pub fn remove_problem(&self, name: &str, you: &str) -> Option<String> {
        if self.people.len() <= 1 {
            return Some(format!(
                "{name} is the only person who can sign in. Invite someone else first."
            ));
        }
        (name == you).then(|| "You cannot remove yourself. Another admin can.".to_owned())
    }

    /// Has `you` remove `name`, with the invitation that lets them make
    /// another passkey: it would let them in again. Returns who that was.
    pub fn remove_person(&mut self, name: &str, you: &str) -> Result<Person, Refusal> {
        let Some(at) = self.people.iter().position(|person| person.name == name) else {
            return Refusal::err(Why::Missing, format!("{name} is not here any more."));
        };
        if let Some(problem) = self.remove_problem(name, you) {
            return Refusal::err(Why::Refused, problem);
        }
        let person = self.people.remove(at);
        self.invitations.retain(|kept| kept.email != person.email);
        Ok(person)
    }

    /// What is wrong with inviting `email`, if anything.
    pub fn invite_problem(&self, email: &str, now: Timestamp) -> Option<String> {
        if let Some(problem) = email_problem(email) {
            return Some(problem);
        }
        if let Some(name) = self.name_at(email) {
            return Some(format!("{name} already has the address {email}."));
        }
        if let Some(invitation) = self
            .invitations
            .iter()
            .find(|invitation| invitation.email == email)
        {
            return Some(if invitation.expired(now) {
                format!("An invitation to {email} expired. Make a new link for it.")
            } else {
                format!("{email} already has an invitation. Make a new link for it if it got lost.")
            });
        }
        None
    }

    /// Invites `email`. The link is the backend's to make, and [`Mailed`]
    /// says what to tell.
    pub fn invite(&mut self, email: &str, by: String, now: Timestamp) -> Result<(), Refusal> {
        if let Some(problem) = self.invite_problem(email, now) {
            let why = if email_problem(email).is_some() {
                Why::Invalid
            } else {
                Why::Conflict
            };
            return Refusal::err(why, problem);
        }
        self.add_invitation(email, by, now);
        Ok(())
    }

    /// Invites the person with the address `email`, who is here already, to
    /// make another passkey. Returns their name. An earlier link of theirs
    /// stops working.
    pub fn invite_again(
        &mut self,
        email: &str,
        by: String,
        now: Timestamp,
    ) -> Result<String, Refusal> {
        let Some(name) = self.name_at(email) else {
            return Refusal::err(
                Why::Missing,
                format!("Nobody here has the address {email}."),
            );
        };
        self.invitations.retain(|kept| kept.email != email);
        self.add_invitation(email, by, now);
        Ok(name)
    }

    /// The name of the person with the address `email`.
    pub fn name_at(&self, email: &str) -> Option<String> {
        let mut people = self.people.iter();
        let person = people.find(|person| person.email == email)?;
        Some(person.name.clone())
    }

    fn add_invitation(&mut self, email: &str, by: String, now: Timestamp) {
        let invitation = Invitation {
            email: email.to_owned(),
            by,
            sent: now,
            expires: invitation_end(now),
        };
        self.invitations.insert(0, invitation);
    }

    /// Lets the invitation to `email` count from now again, with a new link.
    pub fn resend_invitation(&mut self, email: &str, now: Timestamp) -> Result<(), Refusal> {
        let at = self.invitation_at(email)?;
        self.invitations[at].sent = now;
        self.invitations[at].expires = invitation_end(now);
        Ok(())
    }

    pub fn revoke_invitation(&mut self, email: &str) -> Outcome {
        let at = self.invitation_at(email)?;
        self.invitations.remove(at);
        Ok(Receipt::note(format!(
            "Revoked the invitation to {email}. Its link no longer works."
        )))
    }

    fn invitation_at(&self, email: &str) -> Result<usize, Refusal> {
        let mut invitations = self.invitations.iter();
        invitations
            .position(|invitation| invitation.email == email)
            .ok_or_else(|| {
                Refusal::new(
                    Why::Missing,
                    format!(
                        "There is no invitation to {email} any more. It was accepted or revoked meanwhile."
                    ),
                )
            })
    }

    /// The request `id`, if it still waits for a person to decide.
    pub fn undecided(&self, id: u32) -> Result<&Request, Refusal> {
        let Some(request) = self.request(id) else {
            return Refusal::err(Why::Missing, format!("There is no request {id}."));
        };
        match &request.state {
            RequestState::Waiting => Ok(request),
            RequestState::Approved { by, .. } => Refusal::err(
                Why::Conflict,
                format!("{by} already approved this request."),
            ),
            RequestState::Denied { by, .. } => {
                Refusal::err(Why::Conflict, format!("{by} already denied this request."))
            }
            RequestState::Lapsed { why } => {
                Refusal::err(Why::Missing, format!("Nothing is left to decide: {why}"))
            }
        }
    }

    pub fn set_request(&mut self, id: u32, state: RequestState) {
        if let Some(request) = self.requests.iter_mut().find(|request| request.id == id) {
            request.state = state;
        }
    }

    /// Refuses a new token under `name`, or one for apps that are not among
    /// `apps`.
    pub fn check_new_token(&self, name: &str, scope: &Scope, apps: &[App]) -> Result<(), Refusal> {
        if let Some(problem) = self.token_name_problem(name) {
            let taken = self.token(name).is_some();
            return Refusal::err(if taken { Why::Conflict } else { Why::Invalid }, problem);
        }
        let Scope::Deploy(chosen) = scope else {
            return Ok(());
        };
        if chosen.is_empty() {
            return Refusal::err(
                Why::Invalid,
                "Choose at least one app, or pick another scope.",
            );
        }
        let known = |name: &String| apps.iter().any(|app| app.name == *name);
        match chosen.iter().find(|name| !known(name)) {
            Some(gone) => Refusal::err(
                Why::Missing,
                format!("{gone} no longer exists. Take it out of the token's apps."),
            ),
            None => Ok(()),
        }
    }

    pub fn revoke_token(&mut self, name: &str) -> Outcome {
        if self.token(name).is_none() {
            return Refusal::err(
                Why::Missing,
                format!("There is no token called {name}. It was revoked already."),
            );
        }
        self.tokens.retain(|token| token.name != name);
        Ok(Receipt::note(format!(
            "Revoked {name}. Whatever uses it is refused from now on."
        )))
    }

    pub fn set_session_hours(&mut self, hours: u32) -> Outcome {
        if !SESSION_HOURS.contains(&hours) {
            return Refusal::err(
                Why::Invalid,
                format!("A session cannot last {hours} hours."),
            );
        }
        self.sessions.hours = hours;
        Ok(Receipt::silent())
    }

    /// What is wrong with `name` as the name of a new token, if anything.
    pub fn token_name_problem(&self, name: &str) -> Option<String> {
        if name.is_empty() {
            return Some("Give the token a name that says what uses it.".to_owned());
        }
        let fits = name.len() <= 40
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            && !name.starts_with('-')
            && !name.ends_with('-');
        if !fits {
            return Some(
                "Lower-case letters, digits and dashes, 40 at most, not starting or ending with a dash.".to_owned(),
            );
        }
        self.token(name)
            .map(|_| format!("There is already a token called {name}."))
    }
}

/// What is wrong with `name` as the name a new person goes by, if
/// anything. Names are how the audit log and every list tell people apart,
/// so two people cannot share one, whatever the case of the letters.
pub fn person_name_problem(name: &str, people: &[Person]) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        Some("Type your name as the others should see it.".to_owned())
    } else if name.chars().count() > 40 {
        Some("Keep the name to 40 characters.".to_owned())
    } else if people
        .iter()
        .any(|person| person.name.eq_ignore_ascii_case(name))
    {
        Some("Someone here already goes by that name. Add an initial to tell you apart.".to_owned())
    } else {
        None
    }
}

/// What is wrong with `email` as an email address, if anything. Expects it
/// trimmed and in lower case.
pub fn email_problem(email: &str) -> Option<String> {
    if email.is_empty() {
        return Some("Type the person's email address.".to_owned());
    }
    let mut parts = email.split('@');
    let (local, domain, more) = (parts.next(), parts.next(), parts.next());
    let fits = email.len() <= 254
        && !email.chars().any(char::is_whitespace)
        && more.is_none()
        && local.is_some_and(|local| !local.is_empty())
        && domain.is_some_and(|domain| {
            domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
                && !domain.contains("..")
        });
    (!fits).then(|| {
        let shown: String = email.chars().take(40).collect();
        format!("\"{shown}\" is not an email address.")
    })
}

/// When an invitation sent at `sent` stops working.
pub fn invitation_end(sent: Timestamp) -> Timestamp {
    sent.plus(Duration::from_secs(INVITATION_DAYS * 86_400))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Cmd {
    /// The link to pass on comes back once, as the receipt's value.
    Invite {
        email: String,
    },
    /// A new link, as the receipt's value; the old one stops working.
    ResendInvitation {
        email: String,
    },
    RevokeInvitation {
        email: String,
    },
    /// A link, as the receipt's value, with which the person who has this
    /// address makes one more passkey. For somebody whose passkeys do not
    /// work any more, such as after Havn's own name changed.
    LinkPerson {
        email: String,
    },
    RemovePerson {
        name: String,
    },
    /// Lets the agent do what it asked. Carries out the request at once.
    ApproveRequest {
        id: u32,
    },
    DenyRequest {
        id: u32,
    },
    /// The new token's secret comes back once, as the receipt's value.
    CreateToken {
        name: String,
        kind: TokenKind,
        scope: Scope,
        /// Days until it expires; `None` never does.
        days: Option<u32>,
    },
    RevokeToken {
        name: String,
    },
    SetSessionHours(u32),
    SignEveryoneOut,
    /// Brings the next [`AUDIT_PAGE`] older audit entries into the snapshot.
    LoadOlderAudit,
    /// The newest `entries` of the loaded entries that `filter` lets
    /// through, as a CSV file.
    ExportAudit {
        entries: usize,
        #[serde(default)]
        filter: audit::Filter,
    },
}

impl Describe for Cmd {
    fn describe(&self) -> Described {
        match self {
            Cmd::Invite { email, .. } => Described::new("invite_person", email),
            Cmd::ResendInvitation { email } => Described::new("resend_invitation", email),
            Cmd::RevokeInvitation { email } => Described::new("revoke_invitation", email),
            Cmd::LinkPerson { email } => Described::new("make_passkey_link", email),
            Cmd::RemovePerson { name } => Described::new("remove_person", name).destructive(),
            Cmd::ApproveRequest { id } => {
                Described::new("approve_request", format!("request {id}")).destructive()
            }
            Cmd::DenyRequest { id } => Described::new("deny_request", format!("request {id}")),
            Cmd::CreateToken { name, .. } => Described::new("create_token", name),
            Cmd::RevokeToken { name } => Described::new("revoke_token", name).destructive(),
            Cmd::SetSessionHours(hours) => {
                Described::new("set_session_length", format!("{hours} h"))
            }
            Cmd::SignEveryoneOut => Described::new("sign_everyone_out", "").destructive(),
            Cmd::LoadOlderAudit => Described::new("load_older_audit", "").reading(),
            Cmd::ExportAudit { entries, .. } => {
                Described::new("export_audit", format!("{entries} entries"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_needed_and_two_people_cannot_share_one() {
        let people = [Person {
            name: "Marin J.".to_owned(),
            email: "marin@example.com".to_owned(),
            last_active: Timestamp::from_millis(0),
        }];
        assert_eq!(person_name_problem("  Rannvá D. ", &people), None);
        assert!(person_name_problem("  ", &people).is_some());
        assert!(person_name_problem(&"x".repeat(41), &people).is_some());
        assert_eq!(
            person_name_problem("marin j.", &people).as_deref(),
            Some("Someone here already goes by that name. Add an initial to tell you apart.")
        );
    }

    #[test]
    fn email_addresses_are_checked_for_shape_only() {
        for good in ["a@b.fo", "rannva.d@example.com", "x+y@sub.example.co.uk"] {
            assert_eq!(email_problem(good), None, "{good}");
        }
        for bad in [
            "",
            "rannva",
            "@example.com",
            "a@b",
            "a@@b.fo",
            "a b@c.fo",
            "a@.fo",
            "a@b.",
            "a@b..fo",
        ] {
            assert!(email_problem(bad).is_some(), "{bad}");
        }
        let long = format!("{}@example.com", "x".repeat(300));
        let message = email_problem(&long).unwrap_or_default();
        assert!(
            message.len() < 100,
            "a long mistake is not repeated in full: {message}"
        );
    }
}
