//! The sign-in page: what every address shows while nobody is signed in.
//!
//! Signing in has two steps. First the person proves who they are with a
//! passkey; that can be refused. Only then is a session asked for. The
//! address the person came to is kept, so they land there.
//!
//! The same page takes in someone who has no passkey yet, when it was
//! opened with a setup or invitation link (the server says which, in
//! `session.joining`): they choose a name, register a first passkey, and
//! are signed in with it.

use havn_types::Timestamp;

use crate::clock;
use crate::data::admin::{email_problem, person_name_problem};
use crate::data::session::Joining;
use crate::data::system::{Cmd, passkey_name_problem};
use crate::data::{Command, Outcome, session};
use crate::kit::{Button, Card, Empty, Field, Form, Notice, Page, Text, Tone, text};
use crate::route::Route;
use crate::ui::{Cx, View};

/// What someone who follows a setup or invitation link types.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    pub name: String,
    pub email: String,
    pub passkey: String,
    /// The button was pressed; from then on what is missing is called out.
    pub tried: bool,
    /// What the server said was wrong, if it refused.
    pub refused: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub draft: Draft,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    SignIn,
    Name(String),
    Email(String),
    Passkey(String),
    Join,
}

/// Whether the link asks for an email address: only the setup link does,
/// an invitation already names one.
fn asks_email(joining: Option<&Joining>) -> bool {
    matches!(joining, Some(Joining::Setup))
}

/// Who the link is for, if they are here already: they have a name, and only
/// make one more passkey.
fn known_person(joining: Option<&Joining>) -> Option<&String> {
    match joining {
        Some(Joining::Invitation { person, .. }) => person.as_ref(),
        _ => None,
    }
}

/// The first thing wrong with what was typed, by field: name, email,
/// passkey.
fn problems(draft: &Draft, joining: Option<&Joining>) -> [Option<String>; 3] {
    let email = if asks_email(joining) {
        email_problem(draft.email.trim())
    } else {
        None
    };
    let name = if known_person(joining).is_none() {
        person_name_problem(&draft.name, &[])
    } else {
        None
    };
    [name, email, passkey_name_problem(&draft.passkey, &[])]
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    let draft = &mut state.draft;
    match msg {
        Msg::SignIn => cx.send(Cmd::Attempt),
        Msg::Name(name) => {
            draft.name = name;
            draft.refused = None;
        }
        Msg::Email(email) => {
            // Addresses are compared in lower case; a capital is not a mistake.
            draft.email = email.to_lowercase();
            draft.refused = None;
        }
        Msg::Passkey(passkey) => {
            draft.passkey = passkey;
            draft.refused = None;
        }
        Msg::Join => {
            draft.tried = true;
            let joining = cx.data.session.joining.as_ref();
            if problems(draft, joining).iter().all(Option::is_none) {
                let name = known_person(joining).map_or(draft.name.trim(), String::as_str);
                cx.send(session::Cmd::Join {
                    name: name.to_owned(),
                    email: asks_email(joining).then(|| draft.email.trim().to_owned()),
                    passkey: draft.passkey.trim().to_owned(),
                });
            }
        }
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, cx: &mut Cx) {
    match (command, outcome) {
        // Proven: now the session. A refusal is told to the person as it is.
        (Command::System(Cmd::Attempt), Ok(_)) => cx.send(session::Cmd::SignIn),
        // A first passkey proves who they are as well.
        (Command::Session(session::Cmd::Join { .. }), Ok(_)) => {
            state.draft = Draft::default();
            cx.send(session::Cmd::SignIn);
        }
        (Command::Session(session::Cmd::Join { .. }), Err(refusal)) => {
            state.draft.refused = Some(refusal.message.clone());
        }
        _ => {}
    }
}

/// How long until `until`, for a wait that is usually minutes.
fn wait(now: Timestamp, until: Timestamp) -> String {
    clock::span(until.duration_since(now).as_secs().max(1))
}

pub fn view(state: &State, v: &View) -> Page {
    let data = v.data;
    let page = Page::new("Sign in to Havn");

    if data.session.signed_in() && !v.session_ended {
        // Someone opened the address of this page while signed in.
        return page.with(
            Empty::new(
                format!("You are signed in as {}", data.session.name),
                "There is nothing to do here. To sign in as someone else, sign out first on your account page.",
            )
            .action(Button::go("Go to the fleet", Route::Fleet).primary()),
        );
    }

    match &data.session.joining {
        Some(joining @ (Joining::Setup | Joining::Invitation { .. })) => join(state, joining, v),
        Some(Joining::Spent(why)) => sign_in(v).notice(Notice::new(
            Tone::Bad,
            Text::new()
                .toned(Tone::Bad, "This link does not let anyone in. ")
                .and(why.clone()),
        )),
        None => sign_in(v),
    }
}

fn sign_in(v: &View) -> Page {
    let data = v.data;
    let system = &data.system;
    let trying = v.sending(|command| {
        matches!(
            command,
            Command::System(Cmd::Attempt) | Command::Session(session::Cmd::SignIn)
        )
    });
    let locked = system.locked_until.filter(|until| *until > v.now());

    let mut page = Page::new("Sign in to Havn").summary(if data.cluster.name.is_empty() {
        "Use your passkey to continue.".to_owned()
    } else {
        format!("Continue to {} with your passkey.", data.cluster.name)
    });

    if let Some(until) = locked {
        page = page.notice(Notice::new(
            Tone::Bad,
            Text::new()
                .toned(Tone::Bad, "Too many failed attempts. ")
                .and(format!(
                    "Nothing is tried until {}, in {}. This is what keeps someone from guessing their way in; it ends by itself, and nobody is locked out for good.",
                    v.clock().time(until),
                    wait(v.now(), until)
                )),
        ));
    }
    let button = Button::send("Sign in with a passkey", Msg::SignIn)
        .primary()
        .busy_if(trying)
        .blocked_by(locked.map(|until| {
            format!(
                "Too many failed attempts. Try again at {}.",
                v.clock().time(until)
            )
        }));

    page.with(vec![button])
        .with(Text::new().muted("Use your fingerprint, face or security key."))
        .with(
            Text::new()
                .strong("Lost every passkey? ")
                .and("Ask another admin to remove your account and invite you again, or whoever runs the server for a link to make a new one."),
        )
}

/// The form for someone who follows a setup or invitation link.
fn join(state: &State, joining: &Joining, v: &View) -> Page {
    let draft = &state.draft;
    let cluster = &v.data.cluster.name;
    let busy = v.sending(|command| {
        matches!(
            command,
            Command::Session(session::Cmd::Join { .. } | session::Cmd::SignIn)
        )
    });
    // Nothing is called out before the person has typed or tried.
    let shown = |typed: &str, problem: Option<String>| {
        (draft.tried || !typed.trim().is_empty())
            .then_some(problem)
            .flatten()
    };
    let [name_problem, email_problem, passkey_problem] = problems(draft, Some(joining));

    let (title, summary, submit) = match joining {
        Joining::Invitation {
            by,
            person: Some(person),
            ..
        } => (
            format!("Make a new passkey for {cluster}"),
            format!(
                "{by} made this link for {person}. The passkey you make here is one more: those you have stay on your account page until you remove them."
            ),
            "Make my passkey and sign in",
        ),
        Joining::Invitation { email, by, .. } => (
            format!("Join {cluster}"),
            format!(
                "{by} invited {email}. Whoever accepts is an admin of {cluster}: they can do everything. Choose your name and make a passkey to sign in with."
            ),
            "Make my passkey and join",
        ),
        _ => (
            format!("Set up {cluster}"),
            "Nobody can sign in yet. You are about to become the first admin: choose your name and make the passkey you sign in with.".to_owned(),
            "Make my passkey",
        ),
    };

    let mut fields = Vec::new();
    if known_person(Some(joining)).is_none() {
        fields.push(
            Field::new("Your name", draft.name.clone(), |typed| {
                Msg::Name(typed).into()
            })
            .placeholder("Tóra S.")
            .help("How the others and the audit log see you.")
            .error(shown(&draft.name, name_problem)),
        );
    }
    if asks_email(Some(joining)) {
        fields.push(
            Field::new("Your email", draft.email.clone(), |typed| {
                Msg::Email(typed).into()
            })
            .placeholder("name@example.com")
            .help("So the others can tell who you are. Alerts go there once an email server is set up.")
            .error(shown(&draft.email, email_problem)),
        );
    }
    fields.push(
        Field::new("Name of the passkey", draft.passkey.clone(), |typed| {
            Msg::Passkey(typed).into()
        })
        .placeholder("Laptop")
        .help("Name it after the device it is on, so you recognise it on your account page.")
        .error(shown(&draft.passkey, passkey_problem)),
    );

    let mut page = Page::new(title).summary(summary);
    if let Some(refused) = &draft.refused {
        page = page.notice(Notice::new(Tone::Bad, refused.clone()));
    }
    page.with(Card::new("Your account").with(Form {
        fields,
        submit: Button::send(submit, Msg::Join).primary().busy_if(busy),
        cancel: None,
        note: Some(text(
            "Your browser then asks for your fingerprint, your face or a security key. That passkey is how you sign in from now on; you can add more on your account page. The link works once.",
        )),
    }))
}
