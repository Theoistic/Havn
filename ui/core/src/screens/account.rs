//! Your own account: how times are shown, how you sign in, where you are
//! signed in, and what you are told about.

use crate::clock::{self, Clock, Zone};
use crate::data::alerts::channels::ChannelKind;
use crate::data::system::{self, Cmd};
use crate::data::{Command, Outcome, session};
use crate::format;
use crate::kit::{
    Block, Button, Card, Chip, Choice, ChoiceOption, Dialog, Empty, Field, Form, Notice, Page, Row,
    Switch, Table, Text, Tone, facts, text,
};
use crate::route::{AttentionTab, Route};
use crate::ui::{Cx, View};

/// A question that is open, tied to the thing it is about.
#[derive(Clone, Debug, PartialEq)]
pub enum Asking {
    RemovePasskey(u32),
    /// Sign out the session with this id.
    SignOutLogin(u32),
    SignOutOthers,
    SignOutCli,
}

/// The form for a new passkey.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PasskeyDraft {
    pub name: String,
    pub tried: bool,
    pub refused: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub asking: Option<Asking>,
    pub passkey: Option<PasskeyDraft>,
    /// Quiet hours as chosen in the lists and not saved yet: from, to.
    pub quiet: Option<(String, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Zone(Zone),
    TwelveHour(bool),
    NewPasskey,
    PasskeyName(String),
    AddPasskey,
    CancelPasskey,
    Ask(Asking),
    Yes,
    No,
    Notify { email: bool, chat: bool },
    Quiet(bool),
    QuietFrom(String),
    QuietTo(String),
    SaveQuiet,
    SignOut,
}

fn hour(text: &str) -> Option<u32> {
    text.parse().ok().filter(|hour| *hour < 24)
}

/// The quiet hours on screen: what is being chosen, else what is saved.
fn quiet_shown(state: &State, notify: &system::Notify) -> (String, String) {
    state
        .quiet
        .clone()
        .unwrap_or_else(|| (notify.quiet_from.to_string(), notify.quiet_to.to_string()))
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    let notify = cx.data.system.notify.clone();
    match msg {
        // Pressing what is already chosen asks the server for nothing.
        Msg::Zone(zone) => {
            if zone != cx.data.session.clock.zone {
                cx.send(session::Cmd::SetZone(zone));
            }
        }
        Msg::TwelveHour(on) => {
            if on != cx.data.session.clock.twelve_hour {
                cx.send(session::Cmd::SetTwelveHour(on));
            }
        }
        Msg::NewPasskey => state.passkey = Some(PasskeyDraft::default()),
        Msg::PasskeyName(name) => {
            if let Some(draft) = &mut state.passkey {
                draft.name = name;
                draft.refused = None;
            }
        }
        Msg::AddPasskey => {
            if let Some(draft) = &mut state.passkey {
                draft.tried = true;
                if system::passkey_name_problem(&draft.name, &cx.data.system.passkeys).is_none() {
                    cx.send(Cmd::AddPasskey {
                        name: draft.name.trim().to_owned(),
                    });
                }
            }
        }
        Msg::CancelPasskey => state.passkey = None,
        Msg::Ask(asking) => state.asking = Some(asking),
        Msg::No => state.asking = None,
        Msg::Yes => match state.asking.take() {
            Some(Asking::RemovePasskey(id)) => cx.send(Cmd::RemovePasskey { id }),
            Some(Asking::SignOutLogin(id)) => cx.send(Cmd::SignOutLogin { id }),
            Some(Asking::SignOutOthers) => cx.send(Cmd::SignOutOthers),
            Some(Asking::SignOutCli) => cx.send(Cmd::SignOutCli),
            None => {}
        },
        Msg::Notify { email, chat } => cx.send(Cmd::SetNotify { email, chat }),
        Msg::Quiet(on) => {
            // Switching on uses the hours on screen, if they make sense.
            let (from, to) = quiet_shown(state, &notify);
            match (hour(&from), hour(&to)) {
                (Some(from), Some(to)) if !on || from != to => {
                    cx.send(Cmd::SetQuietHours { on, from, to })
                }
                _ => cx.send(Cmd::SetQuietHours {
                    on,
                    from: notify.quiet_from,
                    to: notify.quiet_to,
                }),
            }
        }
        Msg::QuietFrom(from) => {
            let (_, to) = quiet_shown(state, &notify);
            state.quiet = Some((from, to));
        }
        Msg::QuietTo(to) => {
            let (from, _) = quiet_shown(state, &notify);
            state.quiet = Some((from, to));
        }
        Msg::SaveQuiet => {
            let (from, to) = quiet_shown(state, &notify);
            if let (Some(from), Some(to)) = (hour(&from), hour(&to))
                && from != to
            {
                cx.send(Cmd::SetQuietHours {
                    on: notify.quiet,
                    from,
                    to,
                });
            }
        }
        Msg::SignOut => cx.send(session::Cmd::SignOut),
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, _cx: &mut Cx) {
    match (command, outcome) {
        (Command::System(Cmd::AddPasskey { .. }), Ok(_)) => state.passkey = None,
        (Command::System(Cmd::AddPasskey { .. }), Err(refusal)) => {
            if let Some(draft) = &mut state.passkey {
                draft.refused = Some(refusal.message.clone());
            }
        }
        (Command::System(Cmd::SetQuietHours { .. }), Ok(_)) => state.quiet = None,
        _ => {}
    }
}

pub fn view(state: &State, v: &View) -> Page {
    let session = &v.data.session;
    if !session.signed_in() {
        // Only reachable by address while signed out, where the sign-in
        // page is shown instead; say so rather than show an empty account.
        return Page::new("Your account").with(
            Empty::new(
                "Nobody is signed in",
                "Sign in to see and change your account.",
            )
            .action(Button::go("Go to sign in", Route::SignIn)),
        );
    }
    Page::new("Your account")
        .summary(format!(
            "{}. What is set here follows you to every browser you sign in from.",
            session.name
        ))
        .with(Block::Columns {
            wide: vec![time(v), passkeys(state, v), logins(v)],
            side: vec![told(state, v), cli(v), sign_out(v)],
        })
        .dialog(dialog(state, v))
}

fn time(v: &View) -> Block {
    let clock = v.clock();
    let now = v.now();
    let browser = Zone::Browser(v.browser_offset);
    let setting_zone =
        v.sending(|command| matches!(command, Command::Session(session::Cmd::SetZone(_))));
    let setting_clock =
        v.sending(|command| matches!(command, Command::Session(session::Cmd::SetTwelveHour(_))));
    let option = |label: String, on: bool, msg: Msg, busy: bool| ChoiceOption {
        on,
        button: Button::send(label, msg).busy_if(busy),
    };

    // The installation's zone, UTC, the browser's, and the one chosen
    // before if it is none of those.
    let installation = v.data.system.installation.zone;
    let mut named = vec![installation];
    for zone in [Zone::Utc, clock.zone] {
        if !named.contains(&zone) && !matches!(zone, Zone::Browser(_)) {
            named.push(zone);
        }
    }
    let mut options: Vec<ChoiceOption> = named
        .into_iter()
        .map(|zone| {
            option(
                zone.label(),
                clock.zone == zone,
                Msg::Zone(zone),
                setting_zone,
            )
        })
        .collect();
    options.push(option(
        format::capitalised(&browser.label()),
        matches!(clock.zone, Zone::Browser(_)),
        Msg::Zone(browser),
        setting_zone,
    ));
    let zones = Choice {
        label: "Time zone".to_owned(),
        options,
    };
    let hours = Choice {
        label: "Clock".to_owned(),
        options: vec![
            option(
                "24-hour".to_owned(),
                !clock.twelve_hour,
                Msg::TwelveHour(false),
                setting_clock,
            ),
            option(
                "12-hour".to_owned(),
                clock.twelve_hour,
                Msg::TwelveHour(true),
                setting_clock,
            ),
        ],
    };

    let utc = Clock {
        zone: Zone::Utc,
        twelve_hour: clock.twelve_hour,
    };
    let summer = clock::utc(2026, 7, 1, 12, 0, 0);
    let mut card = Card::new("How times are shown").with(zones);
    // "This browser" is remembered as a fixed distance from UTC. When the
    // browser moves, or its summer time begins, the two drift apart.
    if let Zone::Browser(chosen) = clock.zone
        && chosen != v.browser_offset
    {
        card = card.with(
            Notice::new(
                Tone::Warn,
                format!(
                    "Times are shown for {}, as this browser was when you chose it. The browser is now at {}.",
                    Zone::Browser(chosen).label().replace("this browser (", "").replace(')', ""),
                    browser.label().replace("this browser (", "").replace(')', "")
                ),
            )
            .action(Button::send("Use the browser's time now", Msg::Zone(browser)).busy_if(setting_zone)),
        );
    }
    card.with(hours)
        .with(facts([
            ("Right now", format!("{} in {}", clock.stamp(now), clock.zone.label())),
            ("The same moment in UTC", utc.stamp(now)),
            (
                "A summer noon",
                format!("1 July at {} UTC reads as {} here", utc.time(summer), clock.time(summer)),
            ),
        ]))
        .with(text(
            "Logs, charts, schedules and the audit log all follow this choice. The API and the CLI always use UTC, so a script means the same wherever it runs. Freeze windows and job schedules run in the installation's own time, whoever looks at them.",
        ))
        .into()
}

fn passkeys(state: &State, v: &View) -> Block {
    let passkeys = &v.data.system.passkeys;
    let only = passkeys.len() == 1;
    let rows = passkeys.iter().map(|passkey| {
        Row::new(passkey.id.to_string())
            .cell(passkey.name.clone())
            .cell(v.at(passkey.added))
            .cell(match passkey.last_used {
                Some(used) => text(v.ago(used)),
                None => Text::new().muted("never"),
            })
            .cell(
                Button::new("Remove", Msg::Ask(Asking::RemovePasskey(passkey.id))).unless(
                    only,
                    "This is your only passkey. Add another first, or you could not sign in at all.",
                ),
            )
    });
    let mut card = Card::new("Your passkeys")
        .aside(Text::new().muted("A fingerprint, a face or a security key. Nothing to type, nothing to leak."))
        .with(Table::new(["Passkey", "Added", "Last used", ""]).rows(rows).empty(Empty::new(
            "No passkeys",
            "You have no passkey, so you cannot sign in again once this session ends. Add one now.",
        )));
    match &state.passkey {
        None => card = card.action(Button::new("Add a passkey", Msg::NewPasskey)),
        Some(draft) => {
            let sending =
                v.sending(|command| matches!(command, Command::System(Cmd::AddPasskey { .. })));
            let problem = if draft.name.is_empty() && !draft.tried {
                None
            } else {
                draft
                    .refused
                    .clone()
                    .or_else(|| system::passkey_name_problem(&draft.name, passkeys))
            };
            card = card.with(Form {
                fields: vec![
                    Field::new("Name", draft.name.clone(), |typed| Msg::PasskeyName(typed).into())
                        .placeholder("Work laptop")
                        .help("So you can tell them apart later. Your browser asks for the fingerprint, face or key next.")
                        .error(problem),
                ],
                submit: Button::send("Add passkey", Msg::AddPasskey).primary().busy_if(sending),
                cancel: Some(Button::new("Cancel", Msg::CancelPasskey).quiet()),
                note: None,
            });
        }
    }
    card.into()
}

fn logins(v: &View) -> Block {
    let logins = &v.data.system.logins;
    let others = logins.iter().filter(|login| !login.current).count();
    let rows = logins.iter().map(|login| {
        let action: crate::kit::Cell = if login.current {
            Chip::new(Tone::Good, "this browser").into()
        } else {
            Button::new("Sign out", Msg::Ask(Asking::SignOutLogin(login.id))).into()
        };
        Row::new(login.id.to_string())
            .cell(login.device.clone())
            .cell(Text::new().mono(login.address.clone()))
            .cell(v.at(login.started))
            .cell(if login.current {
                text("now")
            } else {
                text(v.ago(login.last_active))
            })
            .cell(action)
    });
    Card::new("Where you are signed in")
        .action(
            Button::new("Sign out everywhere else", Msg::Ask(Asking::SignOutOthers))
                .unless(others == 0, "You are signed in nowhere else."),
        )
        .with(
            Table::new(["Device", "Address", "Signed in", "Last active", ""])
                .rows(rows)
                .empty(Empty::new(
                    "No sessions",
                    "You are not signed in anywhere, which cannot be: you are reading this.",
                )),
        )
        .into()
}

/// Where email for this person goes, or why none does.
fn email_note(v: &View) -> Text {
    let alerts = &v.data.alerts;
    let you = v.data.admin.person(&v.data.session.name);
    match alerts.channel(ChannelKind::Email) {
        Some(channel) if channel.is_set_up() && channel.on => text(match you {
            Some(you) => format!("To {}.", you.email),
            None => "To your own address.".to_owned(),
        }),
        Some(channel) if channel.is_set_up() => {
            Text::new().toned(Tone::Warn, "Email is switched off for everyone right now.")
        }
        _ => Text::new().toned(
            Tone::Warn,
            "No email server is set up yet, so nothing is sent.",
        ),
    }
}

/// The chats alerts are posted in, or that there is none.
fn chat_note(v: &View) -> Text {
    let channels = v.data.alerts.channels.iter();
    let chats: Vec<&str> = channels
        .filter(|channel| channel.on && channel.is_set_up())
        .filter(|channel| channel.kind().is_some_and(ChannelKind::is_chat))
        .map(|channel| channel.name.as_str())
        .collect();
    if chats.is_empty() {
        return Text::new().toned(
            Tone::Warn,
            "No chat is set up and on, so nothing is posted.",
        );
    }
    text(format!(
        "One message for all, in {}. It is left out only when nobody it is for wants it.",
        chats.join(" and ")
    ))
}

fn told(state: &State, v: &View) -> Block {
    let notify = &v.data.system.notify;
    let setting = v.sending(|command| matches!(command, Command::System(Cmd::SetNotify { .. })));
    let saving = v.sending(|command| matches!(command, Command::System(Cmd::SetQuietHours { .. })));
    let (from, to) = quiet_shown(state, notify);
    let hours = || (0..24u32).map(|hour| (hour.to_string(), format!("{hour:02}:00")));
    let same = from == to;
    let changed = state.quiet.is_some();

    // On a server nobody can be on call: Havn makes no phone calls there.
    let phoned = !v.data.alerts.on_call.is_empty();

    let mut card = Card::new("What you are told")
        .action(Button::go(
            "Where alerts go",
            Route::Attention(AttentionTab::Settings),
        ))
        .with(facts([(
            "About",
            text(if phoned {
                "Every alert, as every admin is. A failed deploy is only for whoever started it. A critical alert nobody acknowledges is phoned through to whoever is on call."
            } else {
                "Every alert, as every admin is. A failed deploy is only for whoever started it."
            }),
        )]));
    card = card
        .with(Switch {
            on: notify.email,
            button: Button::send(
                "Email",
                Msg::Notify {
                    email: !notify.email,
                    chat: notify.chat,
                },
            )
            .busy_if(setting),
            note: Some(email_note(v)),
        })
        .with(Switch {
            on: notify.chat,
            button: Button::send(
                "Chat message",
                Msg::Notify {
                    email: notify.email,
                    chat: !notify.chat,
                },
            )
            .busy_if(setting),
            note: Some(chat_note(v)),
        });
    if !notify.email && !notify.chat {
        card = card.with(Notice::new(
            Tone::Warn,
            if phoned {
                "With both off you are told nothing, except by a phone call for a critical alert while you are on call."
            } else {
                "With both off you are told nothing. Alerts are on the Attention page all the same."
            },
        ));
    }
    card.with(Switch {
        on: notify.quiet,
        button: Button::send("Quiet hours", Msg::Quiet(!notify.quiet)).busy_if(saving),
        note: Some(text(format!(
            "{} in your own time zone. {}",
            if notify.quiet {
                format!("Nothing between {:02}:00 and {:02}:00,", notify.quiet_from, notify.quiet_to)
            } else {
                "Off: you are told at any hour,".to_owned()
            },
            if phoned {
                "A critical alert while you are on call ignores them."
            } else {
                "What happens meanwhile is told afterwards."
            }
        ))),
    })
    .with(Form {
        fields: vec![
            Field::new("Quiet from", from, |typed| Msg::QuietFrom(typed).into()).select(hours()),
            Field::new("Quiet until", to, |typed| Msg::QuietTo(typed).into())
                .select(hours())
                .error(same.then(|| {
                    "Starting and ending at the same hour would be never or always. Pick two different hours.".to_owned()
                })),
        ],
        submit: Button::send("Save quiet hours", Msg::SaveQuiet)
            .busy_if(saving)
            .unless(same, "Pick two different hours first.")
            .unless(!changed, "These are the hours that are saved."),
        cancel: None,
        note: None,
    })
    .into()
}

fn cli(v: &View) -> Block {
    let mut card = Card::new("Command line");
    card = match &v.data.system.cli {
        Some(login) => card
            .with(facts([(
                "Signed in on",
                Text::new().mono(login.machine.clone()).and(format!(
                    " since {}, last used {}",
                    v.at(login.since),
                    v.ago(login.last_used)
                )),
            )]))
            .with(vec![Button::new(
                "Sign the CLI out",
                Msg::Ask(Asking::SignOutCli),
            )]),
        // A server knows the CLI by its token only.
        None if v.data.capabilities.server => card,
        None => card.with(text("The CLI is not signed in on any machine.")),
    };
    card.with(Block::Code("havn apps:list".to_owned()))
        .with(text("Set HAVN_URL and HAVN_TOKEN in your terminal before running the CLI. Use a token with the permissions you need."))
        .into()
}

fn sign_out(v: &View) -> Block {
    let leaving = v.sending(|command| matches!(command, Command::Session(session::Cmd::SignOut)));
    Card::new("Sign out")
        .with(text(
            "Ends the session in this browser only. Nothing that runs is affected, and your other sessions stay.",
        ))
        .with(vec![Button::send("Sign out of Havn", Msg::SignOut).busy_if(leaving)])
        .into()
}

fn dialog(state: &State, v: &View) -> Option<Dialog> {
    let system = &v.data.system;
    let cancel = Button::new("Cancel", Msg::No);
    match state.asking.as_ref()? {
        Asking::RemovePasskey(id) => {
            // Gone already, or the last one left: nothing to ask.
            let passkey = system.passkeys.iter().find(|passkey| passkey.id == *id)?;
            if system.passkeys.len() == 1 {
                return None;
            }
            Some(Dialog {
                title: format!("Remove the passkey {}?", passkey.name),
                body: vec![facts([
                    (
                        "Stops working",
                        "Signing in with it, at once and for good. It cannot be brought back; add it again as a new one.",
                    ),
                    (
                        "Kept",
                        "Your other passkeys, and every session that is signed in now.",
                    ),
                ])],
                confirm: Button::send("Remove passkey", Msg::Yes).danger(),
                cancel,
            })
        }
        Asking::SignOutLogin(id) => {
            let login = system
                .logins
                .iter()
                .find(|login| login.id == *id && !login.current)?;
            Some(Dialog {
                title: format!("Sign out {}?", login.device),
                body: vec![
                    text(format!(
                        "It was last active {}. It has to sign in again; anything typed there and not sent is lost. Nothing that runs is affected.",
                        v.ago(login.last_active)
                    ))
                    .into(),
                ],
                confirm: Button::send("Sign it out", Msg::Yes).danger(),
                cancel,
            })
        }
        Asking::SignOutOthers => {
            let others: Vec<&str> = system
                .logins
                .iter()
                .filter(|login| !login.current)
                .map(|login| login.device.as_str())
                .collect();
            if others.is_empty() {
                return None;
            }
            Some(Dialog {
                title: "Sign out everywhere else?".to_owned(),
                body: vec![facts([
                    (
                        "Signed out",
                        format!(
                            "{}. Each has to sign in again; anything typed there and not sent is lost.",
                            others.join(", ")
                        ),
                    ),
                    (
                        "Kept",
                        if v.data.capabilities.server {
                            "This browser and your passkeys.".to_owned()
                        } else {
                            "This browser, your passkeys, and the CLI's own login.".to_owned()
                        },
                    ),
                ])],
                confirm: Button::send("Sign the others out", Msg::Yes).danger(),
                cancel,
            })
        }
        Asking::SignOutCli => {
            let login = system.cli.as_ref()?;
            Some(Dialog {
                title: format!("Sign the CLI out on {}?", login.machine),
                body: vec![
                    text("Its token stops working at once. Scripts on that machine that use your login fail until you configure a new token. Tokens made for machines, under Admin, are not affected.")
                        .into(),
                ],
                confirm: Button::send("Sign the CLI out", Msg::Yes).danger(),
                cancel,
            })
        }
    }
}
