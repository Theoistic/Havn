//! The UI as a state machine.
//!
//! [`Ui`] holds everything the UI remembers. Three things happen to it:
//!
//! - a person does something: [`Ui::dispatch`] takes the [`Action`] and
//!   returns the commands to send;
//! - the backend says something: [`Ui::apply`] takes the [`Event`];
//! - the screen is drawn: [`Ui::frame`] describes it.
//!
//! None of the three touches a browser, a clock or a network, which is why
//! the same code runs under Dioxus and under `cargo test`.

use std::sync::Arc;

use havn_types::Timestamp;

use crate::action::Action;
use crate::clock::Clock;
use crate::data::{Command, Event, Outcome, Snapshot};
use crate::kit::{Effect, Frame, Ready, Tone};
use crate::route::Route;
use crate::screens::Screens;
use crate::shell;

/// A command that was sent and not answered yet.
#[derive(Clone, Debug)]
pub struct Pending {
    pub id: u64,
    pub command: Command,
    pub since: Timestamp,
}

/// A command on its way to the backend.
#[derive(Clone, Debug, PartialEq)]
pub struct Outgoing {
    pub id: u64,
    pub command: Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Up,
    /// The server cannot be reached; `since` is the age of what is shown.
    Lost {
        since: Timestamp,
    },
    /// The server is another version than this page and is not understood.
    Outdated,
}

/// A message waiting to be read or to time out.
#[derive(Clone, Debug)]
pub struct Said {
    pub id: u64,
    pub tone: Tone,
    pub text: String,
    pub at: Timestamp,
}

#[derive(Clone, Debug)]
pub struct Ui {
    pub route: Route,
    /// Shared with whoever sent it: a copy of the whole state is slow, and
    /// nothing here changes it.
    pub data: Arc<Snapshot>,
    pub link: Link,
    /// The server wants a new sign-in before it takes anything else.
    pub session_ended: bool,
    pub pending: Vec<Pending>,
    pub said: Vec<Said>,
    pub screens: Screens,
    pub shell: shell::State,
    /// Minutes east of UTC where the browser is, as the rendering crate
    /// reports it. Offered on the account page as "this browser".
    pub browser_offset: i32,
    next_id: u64,
}

/// What a screen may do while it handles a message.
pub struct Cx<'a> {
    /// What the server last said. Read-only: screens change the world by
    /// sending commands, never by editing this.
    pub data: &'a Snapshot,
    effects: Effects,
}

#[derive(Default)]
struct Effects {
    commands: Vec<Command>,
    go: Option<Route>,
    said: Vec<(Tone, String)>,
}

impl<'a> Cx<'a> {
    fn new(data: &'a Snapshot) -> Self {
        Self {
            data,
            effects: Effects::default(),
        }
    }

    /// Asks the server for something. The answer arrives later, through
    /// the screen's `done`.
    pub fn send(&mut self, command: impl Into<Command>) {
        self.effects.commands.push(command.into());
    }

    /// Opens another place once this message is handled.
    pub fn go(&mut self, route: Route) {
        self.effects.go = Some(route);
    }

    /// Tells the person something in passing.
    pub fn say(&mut self, tone: Tone, text: impl Into<String>) {
        self.effects.said.push((tone, text.into()));
    }

    pub fn now(&self) -> Timestamp {
        self.data.now
    }
}

/// What a screen may look at while it describes itself.
pub struct View<'a> {
    pub data: &'a Snapshot,
    pub pending: &'a [Pending],
    pub browser_offset: i32,
    /// The server wants a new sign-in. The snapshot still names the person,
    /// so the page behind the question can be drawn; the sign-in page uses
    /// this to offer signing in rather than say "you are signed in".
    pub session_ended: bool,
}

impl View<'_> {
    pub fn now(&self) -> Timestamp {
        self.data.now
    }

    pub fn clock(&self) -> Clock {
        self.data.session.clock
    }

    /// `15:58` for today, `18 Dec, 09:00` for another day.
    pub fn at(&self, moment: Timestamp) -> String {
        self.clock().short(self.now(), moment)
    }

    /// `8 min ago`
    pub fn ago(&self, moment: Timestamp) -> String {
        crate::clock::ago(self.now(), moment)
    }

    /// Whether a command matching `test` was sent and is not answered yet.
    /// Use it to show a button as busy.
    pub fn sending(&self, test: impl Fn(&Command) -> bool) -> bool {
        self.pending.iter().any(|pending| test(&pending.command))
    }
}

impl Ui {
    /// How long a message that is not an error stays on screen.
    const SAID_FOR_MS: i64 = 6_000;
    /// The most messages kept; older ones give way.
    const SAID_MOST: usize = 4;

    pub fn new(data: impl Into<Arc<Snapshot>>, route: Route) -> Self {
        Self {
            screens: Screens::at(&route),
            route,
            data: data.into(),
            link: Link::Up,
            session_ended: false,
            pending: Vec::new(),
            said: Vec::new(),
            shell: shell::State::default(),
            browser_offset: 0,
            next_id: 1,
        }
    }

    /// Whether anything can be asked of the server right now.
    pub fn can_send(&self) -> bool {
        self.link == Link::Up && !self.session_ended
    }

    /// Whether `command` may go out now. Signing in and asking "are you
    /// there" are how the UI gets out of not being able to send, so they
    /// are let through.
    fn may_send(&self, command: &Command) -> bool {
        let signing_in = matches!(command, Command::System(crate::data::system::Cmd::Attempt));
        self.can_send()
            || matches!(command, Command::Session(_))
            || (signing_in && self.link == Link::Up)
    }

    /// Handles one thing a person did. Returns the commands to send.
    pub fn dispatch(&mut self, action: Action) -> Vec<Outgoing> {
        let mut cx = Cx::new(&self.data);
        match action {
            Action::Go(route) => cx.go(route),
            Action::Shell(msg) => shell::update(&mut self.shell, &mut self.said, msg, &mut cx),
            Action::Screen(msg) => self.screens.update(msg, &mut cx),
        }
        let effects = cx.effects;
        self.absorb(effects)
    }

    /// Handles one thing the backend said. Returns the commands to send,
    /// since a screen may follow an answer with another request.
    pub fn apply(&mut self, event: Event) -> Vec<Outgoing> {
        match event {
            Event::Snapshot(snapshot) => {
                self.data = snapshot;
                let now = self.data.now.as_millis();
                self.said.retain(|said| {
                    said.tone == Tone::Bad || now - said.at.as_millis() < Self::SAID_FOR_MS
                });
                Vec::new()
            }
            Event::Done { id, outcome } => self.answered(id, outcome),
            Event::LinkLost => {
                if self.link == Link::Up {
                    self.link = Link::Lost {
                        since: self.data.now,
                    };
                }
                Vec::new()
            }
            Event::LinkBack => {
                self.link = Link::Up;
                Vec::new()
            }
            Event::Outdated => {
                self.link = Link::Outdated;
                Vec::new()
            }
            Event::SessionEnded => {
                self.session_ended = true;
                Vec::new()
            }
            Event::SessionStarted => {
                self.session_ended = false;
                Vec::new()
            }
        }
    }

    fn answered(&mut self, id: u64, outcome: Outcome) -> Vec<Outgoing> {
        let Some(position) = self.pending.iter().position(|pending| pending.id == id) else {
            // An answer to something this UI did not ask, or asked twice.
            return Vec::new();
        };
        let pending = self.pending.remove(position);
        match &outcome {
            Ok(receipt) => {
                if let Some(note) = &receipt.note {
                    self.say(Tone::Good, note.clone());
                }
            }
            Err(refusal) => self.say(Tone::Bad, refusal.message.clone()),
        }
        let mut cx = Cx::new(&self.data);
        self.screens.done(&pending.command, &outcome, &mut cx);
        let effects = cx.effects;
        self.absorb(effects)
    }

    fn absorb(&mut self, effects: Effects) -> Vec<Outgoing> {
        for (tone, text) in effects.said {
            self.say(tone, text);
        }
        if let Some(route) = effects.go {
            self.open(route);
        }
        let mut out = Vec::new();
        for command in effects.commands {
            if !self.may_send(&command) {
                self.say(
                    Tone::Bad,
                    if self.session_ended {
                        "Not sent: your session ended. Sign in again first.".to_owned()
                    } else if self.link == Link::Outdated {
                        "Not sent: Havn was updated. Reload the page first.".to_owned()
                    } else {
                        "Not sent: there is no connection to Havn right now.".to_owned()
                    },
                );
                continue;
            }
            let id = self.next_id;
            self.next_id += 1;
            self.pending.push(Pending {
                id,
                command: command.clone(),
                since: self.data.now,
            });
            out.push(Outgoing { id, command });
        }
        out
    }

    /// Goes to `route`. Screens start fresh whenever the place changes, so
    /// a half-filled form or an open question never follows the person to
    /// another page or another app.
    fn open(&mut self, route: Route) {
        if route != self.route {
            self.screens = Screens::at(&route);
        }
        self.route = route;
        self.shell.search = None;
    }

    fn say(&mut self, tone: Tone, text: String) {
        // Saying the same thing twice in a row adds nothing.
        if self.said.last().is_some_and(|last| last.text == text) {
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.said.push(Said {
            id,
            tone,
            text,
            at: self.data.now,
        });
        let excess = self.said.len().saturating_sub(Self::SAID_MOST);
        self.said.drain(..excess);
    }

    /// Describes the whole window as it should look now.
    pub fn frame(&self) -> Frame {
        let view = View {
            data: &self.data,
            pending: &self.pending,
            browser_offset: self.browser_offset,
            session_ended: self.session_ended,
        };
        let signed_in = self.data.session.signed_in();
        // Nobody signed in: every address shows the sign-in page, and the
        // address is kept so signing in lands where the person was going.
        let route = if signed_in {
            self.route.clone()
        } else {
            Route::SignIn
        };
        let page = self.screens.view(&route, &view);
        let mut frame = shell::frame(self, &route, page, &view);

        // On the sign-in page an ended session is exactly what is being
        // dealt with: its controls work, and nothing is laid over it.
        let signing_in = route == Route::SignIn && self.link == Link::Up;
        if !self.can_send() && !signing_in {
            let reason = if self.session_ended {
                "Your session ended. Sign in again first."
            } else if self.link == Link::Outdated {
                "Havn was updated. Reload the page first."
            } else {
                "No connection to Havn. Nothing is sent until it is back."
            };
            frame.buttons_mut(&mut |button| {
                if button.effect == Effect::Sends && button.ready.is_yes() {
                    button.ready = Ready::No(reason.to_owned());
                }
            });
        }
        if self.session_ended && signed_in && !signing_in {
            frame.page.dialog = Some(shell::session_ended());
        }
        frame
    }
}
