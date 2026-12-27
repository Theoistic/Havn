//! The UI's [`Backend`] over HTTP: the web UI talking to a Havn server.
//!
//! The UI's backend is synchronous: [`Backend::submit`] hands over a
//! command, [`Backend::advance`] returns what has happened since. Over HTTP
//! both become requests that finish later, so this crate keeps an inbox:
//! each request runs as a task of its own and leaves its answer there, and
//! `advance` empties it.
//!
//! - A command is a `POST`; its answer becomes [`Event::Done`]. A refusal is
//!   an answer like any other. No answer at all (the connection dropped)
//!   becomes a [`Why::Failed`] refusal and [`Event::LinkLost`], because the
//!   command may or may not have been carried out.
//! - The state arrives by long poll (`havn-api` explains why): a request
//!   that the server answers when the state changes, asked again at once.
//!   Each answer becomes [`Event::Snapshot`]. A poll that fails means the
//!   server cannot be reached; the next one that works brings
//!   [`Event::LinkBack`]. An answer that arrives and cannot be read means
//!   the server is another version of Havn than the page:
//!   [`Event::Outdated`].
//! - A session that ends while the page is open (it ran out, someone
//!   signed everyone out) becomes [`Event::SessionEnded`], whether a
//!   command was refused for it or the state stopped naming the person.
//!   The page keeps the last state it had, so what was typed stays behind
//!   the question. Signing in again brings [`Event::SessionStarted`].
//!
//! # Passkeys
//!
//! Three commands need the browser's authenticator: signing in
//! (`Attempt`, and `SignIn` after a session ended), adding a passkey, and
//! following a setup or invitation link (`Join`). For those this backend
//! runs the ceremony: it asks the server for options, hands them to the
//! [`Platform`] (in the browser, `navigator.credentials`), and sends the
//! authenticator's answer back. The UI sees a command and its answer, as
//! for any other; it never learns there was a browser API in between.
//!
//! The setup or invitation link a page was opened with comes from the
//! address (the rendering crate takes it out of the fragment) and is sent
//! along with each request for the state, so the sign-in page can say what
//! it offers, until it has been used.
//!
//! # Files
//!
//! A command that makes a file (a log export, a backup's download) is
//! answered with the address it waits at. This backend hands that to the
//! [`Platform`] at once, because it works for a short while only; the UI
//! sees the answer's note.
//!
//! Nothing here knows a UI framework: tasks, timers, the authenticator and
//! saving a file come from a [`Platform`].

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;

use havn_api_types::{Enrol, Finish};
use havn_client::{ClientError, HavnClient};
use havn_ui_contract::data::{
    Backend, Command, Download, Event, Outcome, Receipt, Refusal, Why, session, system,
};

/// A task or a timer, as the platform runs it.
pub type Task = Pin<Box<dyn Future<Output = ()>>>;

/// What the authenticator answered, as JSON for the server, or why there
/// is no answer.
pub type PasskeyTask = Pin<Box<dyn Future<Output = Result<String, PasskeyError>>>>;

/// Why the browser came back from a passkey prompt without a passkey.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasskeyError {
    /// The person closed the prompt, or it timed out.
    Cancelled,
    /// This browser, or this address, cannot use passkeys.
    Unsupported,
    /// Something else went wrong, in the browser's words.
    Failed(String),
}

impl PasskeyError {
    fn refusal(&self) -> Refusal {
        match self {
            Self::Cancelled => Refusal::new(
                Why::Refused,
                "The passkey prompt closed before a passkey was used. Nothing was tried.",
            ),
            Self::Unsupported => Refusal::new(
                Why::Refused,
                "This browser cannot use passkeys at this address. Use a current browser, and open Havn by its name (such as localhost), not by an IP address.",
            ),
            Self::Failed(why) => Refusal::new(
                Why::Failed,
                format!("The browser could not use a passkey: {why}"),
            ),
        }
    }
}

/// Where tasks run, how to wait, how to reach an authenticator, and how to
/// save a file.
pub trait Platform {
    /// Runs `task` to its end, alongside everything else.
    fn spawn(&self, task: Task);
    /// A task that ends after `millis`.
    fn sleep(&self, millis: u32) -> Task;

    /// Makes a new passkey with `options` (JSON, as the server wrote them)
    /// and returns what the authenticator answered, as JSON.
    fn create_passkey(&self, _options: String) -> PasskeyTask {
        Box::pin(std::future::ready(Err(PasskeyError::Unsupported)))
    }

    /// Signs the server's challenge in `options` with a passkey.
    fn use_passkey(&self, _options: String) -> PasskeyTask {
        Box::pin(std::future::ready(Err(PasskeyError::Unsupported)))
    }

    /// Fetches `file` and saves it, without leaving the page.
    fn download(&self, _file: &Download) {}
}

/// The browser's event loop and timers. It has no authenticator: the
/// rendering crate brings a platform that has one.
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy, Debug, Default)]
pub struct Browser;

#[cfg(target_arch = "wasm32")]
impl Platform for Browser {
    fn spawn(&self, task: Task) {
        wasm_bindgen_futures::spawn_local(task);
    }

    fn sleep(&self, millis: u32) -> Task {
        Box::pin(gloo_timers::future::TimeoutFuture::new(millis))
    }
}

/// How long to wait before polling again after the server could not be
/// reached.
const RETRY_MS: u32 = 2_000;

const ENDED: &str = "Your session ended before this was carried out. Sign in and do it again.";

/// How the last request for something went.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Reach {
    #[default]
    Up,
    Lost,
    /// The answer was not one this page can read.
    Outdated,
}

/// What has happened and not been handed to the UI yet.
#[derive(Default)]
struct Inbox {
    events: Vec<Event>,
    reach: Reach,
    /// The session ended, and no sign-in has followed.
    session_ended: bool,
    /// The last state handed on named a person.
    signed_in: bool,
    /// The person asked to sign out, so a state without them is expected.
    signing_out: bool,
    /// The setup or invitation link the page was opened with, until used.
    link: Option<String>,
}

impl Inbox {
    /// Notes how the server was reached, and tells the UI when it changes.
    fn note(&mut self, reach: Reach) {
        if self.reach != reach {
            self.reach = reach;
            self.events.push(match reach {
                Reach::Up => Event::LinkBack,
                Reach::Lost => Event::LinkLost,
                Reach::Outdated => Event::Outdated,
            });
        }
    }

    fn session_ended(&mut self) {
        if !self.session_ended {
            self.session_ended = true;
            self.events.push(Event::SessionEnded);
        }
    }
}

pub struct HttpBackend {
    client: HavnClient,
    inbox: Rc<RefCell<Inbox>>,
    platform: Rc<dyn Platform>,
}

impl HttpBackend {
    /// Talks to the server at `origin` (such as `http://localhost:7080`)
    /// and starts following its state. `link` is the setup or invitation
    /// link the page was opened with, if it was.
    pub fn connect(origin: &str, link: Option<String>, platform: impl Platform + 'static) -> Self {
        let backend = Self {
            client: HavnClient::new(origin),
            inbox: Rc::new(RefCell::new(Inbox {
                link,
                ..Inbox::default()
            })),
            platform: Rc::new(platform),
        };
        backend.platform.spawn(Box::pin(follow(
            backend.client.clone(),
            backend.inbox.clone(),
            backend.platform.clone(),
        )));
        backend
    }

    /// Whether [`Backend::advance`] has anything to return.
    pub fn has_news(&self) -> bool {
        !self.inbox.borrow().events.is_empty()
    }
}

/// Asks for the state again and again, each time for the next change.
async fn follow(client: HavnClient, inbox: Rc<RefCell<Inbox>>, platform: Rc<dyn Platform>) {
    let mut cursor = None;
    loop {
        let link = inbox.borrow().link.clone();
        let asking = match link {
            Some(link) => client.clone().with_link(link),
            None => client.clone(),
        };
        match asking.events(cursor).await {
            Ok(state) => {
                cursor = Some(state.cursor);
                let mut inbox = inbox.borrow_mut();
                inbox.note(Reach::Up);
                let named = state.snapshot.session.signed_in();
                if !named && (inbox.signed_in || inbox.session_ended) && !inbox.signing_out {
                    // The session ended while the page was open. The page
                    // keeps what it had, with the question over it.
                    inbox.session_ended();
                    continue;
                }
                inbox.signed_in = named;
                inbox.events.push(Event::Snapshot(Arc::new(state.snapshot)));
            }
            Err(error) => {
                inbox.borrow_mut().note(match error {
                    ClientError::Unreadable(_) => Reach::Outdated,
                    _ => Reach::Lost,
                });
                platform.sleep(RETRY_MS).await;
            }
        }
    }
}

/// Signs in with a passkey: options, the authenticator, the answer.
async fn sign_in(client: &HavnClient, platform: &dyn Platform) -> Result<Outcome, ClientError> {
    let begun = match client.sign_in_options().await? {
        Ok(begun) => begun,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let credential = match platform.use_passkey(begun.options).await {
        Ok(credential) => credential,
        Err(error) => return Ok(Err(error.refusal())),
    };
    client
        .sign_in(&Finish {
            ceremony: begun.ceremony,
            credential,
        })
        .await
}

/// Makes a passkey for `enrol`: options, the authenticator, the answer.
async fn enrol(
    client: &HavnClient,
    platform: &dyn Platform,
    enrol: &Enrol,
) -> Result<Outcome, ClientError> {
    let begun = match client.enrol_options(enrol).await? {
        Ok(begun) => begun,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let credential = match platform.create_passkey(begun.options).await {
        Ok(credential) => credential,
        Err(error) => return Ok(Err(error.refusal())),
    };
    client
        .enrol(&Finish {
            ceremony: begun.ceremony,
            credential,
        })
        .await
}

/// Has the browser save the file an answer carries, if it carries one.
fn save_file(platform: &dyn Platform, answer: &Result<Outcome, ClientError>) {
    if let Ok(Ok(Receipt {
        file: Some(file), ..
    })) = answer
    {
        platform.download(file);
    }
}

/// What one command takes, over HTTP.
enum Errand {
    Plain(Command),
    SignIn,
    /// Signing in again after the session ended: the passkey, then the
    /// session.
    SignInAgain,
    Enrol(Enrol),
}

impl Backend for HttpBackend {
    fn submit(&mut self, id: u64, command: Command) {
        let errand = {
            let mut inbox = self.inbox.borrow_mut();
            match &command {
                Command::System(system::Cmd::Attempt) => Errand::SignIn,
                Command::Session(session::Cmd::SignIn) if inbox.session_ended => {
                    Errand::SignInAgain
                }
                Command::System(system::Cmd::AddPasskey { name }) => {
                    Errand::Enrol(Enrol::Passkey { name: name.clone() })
                }
                Command::Session(session::Cmd::Join {
                    name,
                    email,
                    passkey,
                }) => {
                    let Some(link) = inbox.link.clone() else {
                        inbox.events.push(Event::Done {
                            id,
                            outcome: Err(Refusal::new(
                                Why::Missing,
                                "This page was not opened with a setup or invitation link.",
                            )),
                        });
                        return;
                    };
                    Errand::Enrol(Enrol::Join {
                        link,
                        name: name.clone(),
                        email: email.clone(),
                        passkey: passkey.clone(),
                    })
                }
                Command::Session(session::Cmd::SignOut) => {
                    inbox.signing_out = true;
                    Errand::Plain(command.clone())
                }
                _ => Errand::Plain(command.clone()),
            }
        };
        let client = self.client.clone();
        let inbox = self.inbox.clone();
        let platform = self.platform.clone();
        self.platform.spawn(Box::pin(async move {
            let answer = match &errand {
                Errand::Plain(command) => client.command(id, command).await,
                Errand::SignIn => sign_in(&client, &*platform).await,
                Errand::SignInAgain => match sign_in(&client, &*platform).await {
                    Ok(Ok(_)) => client.command(id, &command).await,
                    other => other,
                },
                Errand::Enrol(what) => enrol(&client, &*platform, what).await,
            };
            save_file(&*platform, &answer);
            let mut inbox = inbox.borrow_mut();
            let outcome = match answer {
                Ok(outcome) => {
                    inbox.note(Reach::Up);
                    settle(&mut inbox, &command, &outcome);
                    outcome
                }
                Err(error) => refused(&mut inbox, &error),
            };
            inbox.events.push(Event::Done { id, outcome });
        }));
    }

    fn advance(&mut self, _millis: u64) -> Vec<Event> {
        // Real time passes by itself; what it brought is in the inbox.
        std::mem::take(&mut self.inbox.borrow_mut().events)
    }
}

/// What an answer changes in what this backend expects next.
fn settle(inbox: &mut Inbox, command: &Command, outcome: &Outcome) {
    match (command, outcome) {
        (Command::Session(session::Cmd::SignOut), _) => {
            inbox.signing_out = false;
            if outcome.is_ok() {
                inbox.signed_in = false;
            }
        }
        (Command::Session(session::Cmd::SignIn), Ok(_)) => {
            if inbox.session_ended {
                inbox.session_ended = false;
                inbox.events.push(Event::SessionStarted);
            }
        }
        // The link has let them in: it works once, and is not sent again.
        (Command::Session(session::Cmd::Join { .. }), Ok(_)) => inbox.link = None,
        _ => {}
    }
}

/// The answer for a command the server did not answer.
fn refused(inbox: &mut Inbox, error: &ClientError) -> Outcome {
    Err(match error {
        error if error.is_unauthorized() => {
            inbox.session_ended();
            Refusal::new(Why::Refused, ENDED)
        }
        ClientError::Api { error, .. } => Refusal::new(Why::Failed, error.message.clone()),
        ClientError::Unreadable(_) => {
            inbox.note(Reach::Outdated);
            Refusal::new(
                Why::Failed,
                "Havn was updated. Reload the page, and check whether it was done before trying again.",
            )
        }
        ClientError::Transport(_) => {
            inbox.note(Reach::Lost);
            Refusal::new(
                Why::Failed,
                "The connection to Havn dropped before an answer came. Check whether it was done before trying again.",
            )
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_prompt_tries_nothing_and_says_so() {
        let refusal = PasskeyError::Cancelled.refusal();
        assert_eq!(refusal.why, Why::Refused);
        assert!(refusal.message.contains("Nothing was tried"));
        assert_eq!(PasskeyError::Failed("x".into()).refusal().why, Why::Failed);
    }

    /// Runs nothing: what a server would say is put in the inbox by hand.
    struct Idle;

    impl Platform for Idle {
        fn spawn(&self, _task: Task) {}

        fn sleep(&self, _millis: u32) -> Task {
            Box::pin(std::future::ready(()))
        }
    }

    /// Notes the addresses it is given.
    #[derive(Default)]
    struct Saves(RefCell<Vec<String>>);

    impl Platform for Saves {
        fn spawn(&self, _task: Task) {}

        fn sleep(&self, _millis: u32) -> Task {
            Box::pin(std::future::ready(()))
        }

        fn download(&self, file: &Download) {
            self.0.borrow_mut().push(file.address.clone());
        }
    }

    #[test]
    fn only_an_answer_with_a_file_has_one_saved() {
        let platform = Saves::default();
        save_file(&platform, &Ok(Ok(Receipt::note("shop.log is ready."))));
        save_file(&platform, &Ok(Err(Refusal::new(Why::Invalid, "no"))));
        assert!(platform.0.borrow().is_empty());
        let file = Download {
            address: "/api/ui/v1/files/secret".into(),
            name: "shop.log".into(),
        };
        save_file(&platform, &Ok(Ok(Receipt::file("Ready.", file))));
        assert_eq!(*platform.0.borrow(), ["/api/ui/v1/files/secret"]);
    }

    #[test]
    fn there_is_news_only_until_it_is_handed_over() {
        let mut backend = HttpBackend::connect("http://localhost:7080", None, Idle);
        assert!(!backend.has_news());
        backend.inbox.borrow_mut().note(Reach::Lost);
        assert!(backend.has_news(), "a lost connection is news too");
        assert!(matches!(backend.advance(250)[..], [Event::LinkLost]));
        assert!(!backend.has_news());
    }

    #[test]
    fn an_answer_that_cannot_be_read_says_to_reload_and_not_that_the_link_dropped() {
        let mut inbox = Inbox::default();
        let unreadable = serde_json::from_str::<u8>("{}").unwrap_err();
        let refusal = refused(&mut inbox, &unreadable.into()).unwrap_err();
        assert_eq!(refusal.why, Why::Failed);
        assert!(
            refusal
                .message
                .starts_with("Havn was updated. Reload the page"),
            "{}",
            refusal.message
        );
        inbox.note(Reach::Outdated);
        assert!(
            matches!(inbox.events[..], [Event::Outdated]),
            "said once: {:?}",
            inbox.events
        );
        inbox.note(Reach::Up);
        assert!(matches!(inbox.events[1..], [Event::LinkBack]));
    }

    #[test]
    fn signing_in_again_ends_the_ended_session_and_says_so_once() {
        let mut inbox = Inbox {
            session_ended: true,
            ..Inbox::default()
        };
        settle(
            &mut inbox,
            &Command::Session(session::Cmd::SignIn),
            &Ok(Receipt::silent()),
        );
        assert!(!inbox.session_ended);
        assert!(matches!(inbox.events.as_slice(), [Event::SessionStarted]));
        inbox.session_ended();
        inbox.session_ended();
        assert_eq!(
            inbox
                .events
                .iter()
                .filter(|event| matches!(event, Event::SessionEnded))
                .count(),
            1
        );
    }

    #[test]
    fn a_followed_link_is_not_sent_again() {
        let mut inbox = Inbox {
            link: Some("secret".into()),
            ..Inbox::default()
        };
        let join = Command::Session(session::Cmd::Join {
            name: "Rannvá D.".into(),
            email: None,
            passkey: "Laptop".into(),
        });
        settle(&mut inbox, &join, &Err(Refusal::new(Why::Invalid, "no")));
        assert!(inbox.link.is_some(), "a refusal keeps it for another try");
        settle(&mut inbox, &join, &Ok(Receipt::silent()));
        assert!(inbox.link.is_none());
    }
}
