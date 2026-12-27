//! The people who can sign in, the invitations that are out, and what an
//! agent asked for that only a person may allow.

use crate::clock;
use crate::data::admin::{self, Cmd, Invitation, Request, RequestState};
use crate::data::cluster::ContainerState;
use crate::data::{Command, Outcome};
use crate::format;
use crate::kit::{
    Block, Button, Card, Cell, Chip, Dialog, Empty, Field, Form, Notice, Page, Row, Table, Text,
    Tone, facts, text,
};
use crate::route::{AdminTab, Route};
use crate::ui::{Cx, View};

/// A question that is open on the page, and what it is about.
#[derive(Clone, Debug, PartialEq)]
pub enum Asking {
    /// Remove this person.
    Remove(String),
    /// Let an agent do what it asked in this request.
    Approve(u32),
}

/// The invitation being written.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub email: String,
    /// What the server said was wrong, if it refused.
    pub refused: Option<String>,
    /// Send was pressed; from then on an empty address is called out.
    pub tried: bool,
}

/// An invitation link to pass on, as the answer to inviting brought it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub email: String,
    pub link: String,
    /// What the server said: whether it was sent by email, or why not.
    pub note: String,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub draft: Option<Draft>,
    pub asking: Option<Asking>,
    /// The link on screen. Havn keeps only a hash of it, so this is the one
    /// chance to copy it.
    pub link: Option<Link>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Invite,
    Email(String),
    Send,
    Cancel,
    Resend(String),
    Revoke(String),
    Ask(Asking),
    Yes,
    No,
    Deny(u32),
    /// The link on screen has been passed on.
    Passed,
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    let snapshot = cx.data;
    let data = &snapshot.admin;
    match msg {
        Msg::Invite => {
            state.draft = Some(Draft {
                email: String::new(),
                refused: None,
                tried: false,
            });
        }
        Msg::Email(email) => {
            if let Some(draft) = &mut state.draft {
                // Addresses are compared in lower case; a capital is not a mistake.
                // Nothing else is touched while typing: a space in the middle
                // must be seen and called out, not quietly dropped.
                draft.email = email.to_lowercase();
                draft.refused = None;
            }
        }
        Msg::Send => {
            if let Some(draft) = &mut state.draft {
                draft.tried = true;
                let email = draft.email.trim();
                if data.invite_problem(email, cx.now()).is_none() {
                    cx.send(Cmd::Invite {
                        email: email.to_owned(),
                    });
                }
            }
        }
        Msg::Cancel => state.draft = None,
        Msg::Resend(email) => cx.send(Cmd::ResendInvitation { email }),
        Msg::Revoke(email) => cx.send(Cmd::RevokeInvitation { email }),
        Msg::Ask(asking) => state.asking = Some(asking),
        Msg::No => state.asking = None,
        Msg::Yes => match state.asking.take() {
            Some(Asking::Remove(name)) => cx.send(Cmd::RemovePerson { name }),
            Some(Asking::Approve(id)) => cx.send(Cmd::ApproveRequest { id }),
            None => {}
        },
        Msg::Deny(id) => cx.send(Cmd::DenyRequest { id }),
        Msg::Passed => state.link = None,
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, _cx: &mut Cx) {
    match (command, outcome) {
        (Command::Admin(Cmd::Invite { email } | Cmd::ResendInvitation { email }), Ok(receipt)) => {
            if matches!(command, Command::Admin(Cmd::Invite { .. })) {
                state.draft = None;
            }
            if let Some(link) = &receipt.value {
                state.link = Some(Link {
                    email: email.clone(),
                    link: link.clone(),
                    note: receipt.note.clone().unwrap_or_default(),
                });
            }
        }
        // Someone else invited the same person between typing and sending.
        (Command::Admin(Cmd::Invite { .. }), Err(refusal)) => {
            if let Some(draft) = &mut state.draft {
                draft.refused = Some(refusal.message.clone());
            }
        }
        _ => {}
    }
}

pub fn view(state: &State, v: &View) -> Page {
    let data = &v.data.admin;
    let mut page = super::admin_page(AdminTab::People).summary(format!(
        "{} {} can sign in. Everyone here is an admin with full access.",
        data.people.len(),
        if data.people.len() == 1 {
            "person"
        } else {
            "people"
        }
    ));
    if state.draft.is_none() {
        page = page.action(Button::new("Invite a person", Msg::Invite).primary());
    }
    if !data.requests.is_empty() {
        page = page.with(requests(v));
    }
    if let Some(link) = &state.link {
        page = page.with(link_card(link));
    }
    if let Some(draft) = &state.draft {
        page = page.with(invite_form(draft, v));
    }
    page.with(people(v))
        .with(invitations(v))
        .dialog(dialog(state, v))
}

fn sending(v: &View, test: impl Fn(&Cmd) -> bool) -> bool {
    v.sending(|command| matches!(command, Command::Admin(command) if test(command)))
}

// ---- what waits for a person ----

fn requests(v: &View) -> Block {
    const RESOLVED_SHOWN: usize = 3;
    let data = &v.data.admin;
    let resolved = data
        .requests
        .iter()
        .filter(|request| request.state != RequestState::Waiting)
        .take(RESOLVED_SHOWN);

    Card::new("Waiting for a person")
        .aside(
            Text::new()
                .muted("An agent can never approve a request. A human admin must review it."),
        )
        .with(
            Table::new(["Who asks", "Wants to", "Its reason", "Asked", "State", ""])
                .rows(
                    data.waiting()
                        .chain(resolved)
                        .map(|request| request_row(request, v)),
                )
                .empty(Empty::new(
                    "Nothing waits for you",
                    text("No agent has asked for anything."),
                )),
        )
        .with_all(data.waiting().next().is_none().then(|| {
            Block::Para(
                Text::new()
                    .muted("Nothing waits right now. The last decisions stay here for reference."),
            )
        }))
        .into()
}

fn request_row(request: &Request, v: &View) -> Row {
    let target = if v.data.app(&request.target).is_some() {
        Text::new()
            .and(format!("{} ", request.wants))
            .link(request.target.clone(), Route::app(&request.target))
    } else {
        Text::new()
            .and(format!("{} ", request.wants))
            .mono(request.target.clone())
    };
    let (state, buttons): (Cell, Vec<Button>) = match &request.state {
        RequestState::Waiting => {
            let id = request.id;
            let busy = sending(
                v,
                |command| matches!(command, Cmd::DenyRequest { id: sent } | Cmd::ApproveRequest { id: sent } if *sent == id),
            );
            (
                Chip::new(Tone::Warn, "waiting").into(),
                vec![
                    // Denying changes nothing, so it is the one that stands out.
                    Button::send("Deny", Msg::Deny(id)).primary().busy_if(busy),
                    Button::new("Approve", Msg::Ask(Asking::Approve(id))).busy_if(busy),
                ],
            )
        }
        RequestState::Approved { by, at } => (
            Cell::Lines(vec![
                Text::new().toned(Tone::Good, "approved"),
                Text::new().muted(format!("by {by}, {}", v.at(*at))),
            ]),
            Vec::new(),
        ),
        RequestState::Denied { by, at } => (
            Cell::Lines(vec![
                Text::new().strong("denied"),
                Text::new().muted(format!("by {by}, {}", v.at(*at))),
            ]),
            Vec::new(),
        ),
        RequestState::Lapsed { why } => (
            Cell::Lines(vec![
                Text::new().strong("nothing left to decide"),
                Text::new().muted(why.clone()),
            ]),
            Vec::new(),
        ),
    };

    Row::new(format!("request {}", request.id))
        .cell(Text::new().link(request.agent.clone(), Route::Admin(AdminTab::Tokens)))
        .cell(target)
        .cell(request.reason.clone())
        .cell(v.ago(request.asked))
        .cell(state)
        .cell(buttons)
}

// ---- people ----

fn people(v: &View) -> Block {
    let data = &v.data.admin;
    let you = v.data.session.name.as_str();
    let rows = data.people.iter().map(|person| {
        let name = if person.name == you {
            Text::new().strong(person.name.clone()).muted(" (you)")
        } else {
            Text::new().strong(person.name.clone())
        };
        let problem = data.remove_problem(&person.name, you);

        Row::new(person.name.clone())
            .cell(Cell::Lines(vec![
                name,
                Text::new().muted(person.email.clone()),
            ]))
            .cell(if person.name == you {
                text("now")
            } else {
                text(v.ago(person.last_active))
            })
            .cell(
                Button::new("Remove", Msg::Ask(Asking::Remove(person.name.clone())))
                    .blocked_by(problem),
            )
    });

    Card::new("People")
        .with(
            Table::new(["Person", "Last active", ""])
                .rows(rows)
                .empty(Empty::new(
                    "Nobody can sign in",
                    text("Invite a person to let someone in."),
                )),
        )
        .into()
}

// ---- invitations ----

fn invite_form(draft: &Draft, v: &View) -> Block {
    let data = &v.data.admin;
    // Nothing is called out before the person has typed or tried.
    let problem = if draft.email.trim().is_empty() && !draft.tried {
        None
    } else {
        draft
            .refused
            .clone()
            .or_else(|| data.invite_problem(draft.email.trim(), v.now()))
    };
    let busy = sending(v, |command| matches!(command, Cmd::Invite { .. }));

    Card::new("Invite a person")
        .with(Form {
            fields: vec![
                Field::new("Email", draft.email.clone(), |typed| Msg::Email(typed).into())
                    .placeholder("name@example.com")
                    .error(problem),
            ],
            submit: Button::send("Send invitation", Msg::Send).primary().busy_if(busy),
            cancel: Some(Button::new("Cancel", Msg::Cancel).quiet()),
            note: Some(text(format!(
                "{} It works once, for {} days, and they set up a passkey with it. Whoever accepts it is an admin.",
                if v.data.alerts.mail.is_some() {
                    "They get a link by email, and you see it here once too."
                } else {
                    "You get a link to give them yourself, because no email server is set up."
                },
                admin::INVITATION_DAYS
            ))),
        })
        .into()
}

fn link_card(link: &Link) -> Block {
    Card::new(format!("The invitation link for {}", link.email))
        .tone(Tone::Warn)
        .with(Notice::new(
            Tone::Warn,
            Text::new()
                .toned(Tone::Warn, format!("{} ", link.note))
                .and("This is the only time the link is shown: Havn keeps no copy. Whoever opens it first can join, so pass it on privately. If it gets lost, send the invitation again for a new one."),
        ))
        .with(Block::Code(link.link.clone()))
        .with(vec![Button::new("I have passed it on", Msg::Passed).primary()])
        .into()
}

fn invitations(v: &View) -> Block {
    let now = v.now();
    let rows = v.data.admin.invitations.iter().map(|invitation: &Invitation| {
        let email = invitation.email.clone();
        let state = if invitation.expired(now) {
            Chip::new(Tone::Warn, format!("expired {}", v.ago(invitation.expires)))
        } else {
            let left = invitation.expires.duration_since(now).as_secs();
            Chip::new(Tone::Info, format!("works for {} more", clock::span(left.max(60))))
        };
        let busy = sending(v, |command| {
            matches!(command, Cmd::ResendInvitation { email: sent } | Cmd::RevokeInvitation { email: sent } if *sent == email)
        });
        Row::new(email.clone())
            .cell(Text::new().mono(email.clone()))
            .cell(format!("{} by {}", v.ago(invitation.sent), invitation.by))
            .cell(state)
            .cell(vec![
                Button::send("New link", Msg::Resend(email.clone())).busy_if(busy),
                Button::send("Revoke", Msg::Revoke(email)).busy_if(busy),
            ])
    });

    Card::new("Invitations")
        .aside(Text::new().muted("A new link replaces the old one, which stops working at once."))
        .with(
            Table::new(["Invited", "Sent", "State", ""])
                .rows(rows)
                .empty(Empty::new(
                    "Nobody is invited right now",
                    text("An invitation shows here until it is accepted or revoked."),
                )),
        )
        .into()
}

// ---- questions ----

fn dialog(state: &State, v: &View) -> Option<Dialog> {
    let data = &v.data.admin;
    let cancel = Button::new("Cancel", Msg::No);
    match state.asking.as_ref()? {
        Asking::Remove(name) => {
            data.person(name)?;
            // What made removing impossible meanwhile closes the question.
            if data.remove_problem(name, &v.data.session.name).is_some() {
                return None;
            }
            let mut body = vec![facts([
                (
                    "Ends now",
                    text(if v.data.capabilities.server {
                        "Their sessions."
                    } else {
                        "Their sessions, in the browser and in the CLI."
                    }),
                ),
                (
                    "Stops working",
                    text(
                        "Their passkeys. They can no longer get in unless someone invites them again.",
                    ),
                ),
                ("Keeps running", text("Deploys and jobs they started.")),
                (
                    "Stays",
                    text("Everything they did, in the audit log, under their name."),
                ),
            ])];
            let theirs: Vec<&str> = data
                .tokens
                .iter()
                .filter(|token| token.by == *name)
                .map(|token| token.name.as_str())
                .collect();
            if !theirs.is_empty() {
                body.push(
                    Notice::new(
                        Tone::Info,
                        Text::new()
                            .and(format!(
                                "Tokens {name} made for machines keep working: {}. Revoke them under ",
                                theirs.join(", ")
                            ))
                            .link("Tokens", Route::Admin(AdminTab::Tokens))
                            .and(" if they should stop too."),
                    )
                    .into(),
                );
            }
            Some(Dialog {
                title: format!("Remove {name}?"),
                body,
                confirm: Button::send(format!("Remove {name}"), Msg::Yes).danger(),
                cancel,
            })
        }
        Asking::Approve(id) => {
            let request = data.request(*id)?;
            // Decided by someone else meanwhile, or nothing left to decide.
            if request.state != RequestState::Waiting {
                return None;
            }
            if request.action != "delete_app" {
                return Some(Dialog {
                    title: format!(
                        "Let {} {} {}?",
                        request.agent, request.wants, request.target
                    ),
                    body: vec![facts([
                        (
                            "Carried out at once",
                            text(format!(
                                "{} {}, as {} asked.",
                                format::capitalised(&request.wants),
                                request.target,
                                request.agent
                            )),
                        ),
                        (
                            "On record",
                            text(
                                "The request, your approval and what it did, in the audit log under both names.",
                            ),
                        ),
                        ("The agent's reason", text(request.reason.clone())),
                    ])],
                    confirm: Button::send("Approve", Msg::Yes).danger(),
                    cancel,
                });
            }
            let running = v
                .data
                .cluster
                .of_app(&request.target)
                .filter(|container| container.state == ContainerState::Running)
                .count();
            let goes = if v.data.config.get(&request.target).volumes.is_empty() {
                "Its releases, variables, domains, jobs, logs and pushed code go."
            } else {
                "Its releases, variables, domains, jobs, logs and pushed code go, and so do its volumes with the files on them."
            };
            let gone = match (v.data.app(&request.target), running) {
                (None, _) => text(format!(
                    "{} no longer exists; approving does nothing.",
                    request.target
                )),
                (Some(_), 0) => text(format!("{goes} Nothing of it is running.")),
                (Some(_), n) => Text::new()
                    .toned(Tone::Bad, format!("{} is running. ", request.target))
                    .and(format!(
                        "Its {n} {}, and visitors get an error at once. {goes}",
                        if n == 1 {
                            "container stops"
                        } else {
                            "containers stop"
                        }
                    )),
            };
            Some(Dialog {
                title: format!(
                    "Let {} {} {}?",
                    request.agent, request.wants, request.target
                ),
                body: vec![facts([
                    ("Deleted at once", gone),
                    (
                        "Not touched",
                        text("Databases, their backups, backups of volumes, and every other app."),
                    ),
                    (
                        "On record",
                        text(
                            "The request, your approval and the deletion, in the audit log under both names.",
                        ),
                    ),
                    ("The agent's reason", text(request.reason.clone())),
                ])],
                confirm: Button::send(format!("Approve and delete {}", request.target), Msg::Yes)
                    .danger(),
                cancel,
            })
        }
    }
}
