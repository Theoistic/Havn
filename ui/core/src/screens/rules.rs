//! Rules every deploy must pass, the registries images come from, and the
//! times when nothing is deployed.

use std::time::Duration;

use havn_types::Timestamp;

use crate::clock::Zone;
use crate::data::deploys::scan;
use crate::data::system::{self, Cmd, Freeze, Registry, RegistryField, RegistryState, Rule, When};
use crate::data::{Command, Outcome, Why};
use crate::format;
use crate::kit::{
    Block, Button, Card, Cell, Chip, Dialog, Empty, Field, FieldKind, Form, Notice, Page, Row,
    Switch, Table, Text, Tone, facts, text,
};
use crate::route::AdminTab;
use crate::ui::{Cx, View};

/// A question that is open, tied to the thing it is about.
#[derive(Clone, Debug, PartialEq)]
pub enum Asking {
    /// Remove the registry with this address.
    RemoveRegistry(String),
    RuleOff(Rule),
    /// Remove the freeze window with this id.
    RemoveFreeze(u32),
}

/// The form for a new registry.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RegistryDraft {
    pub address: String,
    pub user: String,
    pub token: String,
    /// When the token ends, as the date-and-time field writes it. Empty
    /// when the person does not know.
    pub expires: String,
    pub tried: bool,
    /// What the server said was wrong.
    pub refused: Option<String>,
}

/// The form for a registry's new token.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RotateDraft {
    pub address: String,
    pub token: String,
    pub expires: String,
    pub tried: bool,
}

const EXPIRES_PROBLEM: &str =
    "Give the day the token ends, such as 2027-03-31 at 00:00, or leave it empty.";

/// The moment a token ends, read in the installation's time: `Ok(None)`
/// when nothing was typed.
fn expiry(typed: &str, zone: Zone) -> Result<Option<Timestamp>, String> {
    if typed.trim().is_empty() {
        return Ok(None);
    }
    system::parse_moment(typed, zone)
        .map(Some)
        .ok_or_else(|| EXPIRES_PROBLEM.to_owned())
}

/// The form for a freeze window, new or being changed.
#[derive(Clone, Debug, PartialEq)]
pub struct FreezeDraft {
    /// The window being changed; `None` for a new one.
    pub id: Option<u32>,
    pub name: String,
    pub weekly: bool,
    pub from_day: String,
    pub from_hour: String,
    pub to_day: String,
    pub to_hour: String,
    /// For a one-off window, as the date-and-time field writes them.
    pub from: String,
    pub until: String,
    pub tried: bool,
    pub refused: Option<String>,
}

/// Which field of the freeze form a problem belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FreezeField {
    Start,
    End,
}

impl FreezeDraft {
    fn new(now: Timestamp, zone: Zone) -> Self {
        // Whole hours, tomorrow and the day after, for a one-off window.
        let hour = Timestamp::from_millis(now.as_millis() - now.as_millis().rem_euclid(3_600_000));
        Self {
            id: None,
            name: String::new(),
            weekly: true,
            from_day: "4".to_owned(),
            from_hour: "16".to_owned(),
            to_day: "0".to_owned(),
            to_hour: "7".to_owned(),
            from: system::format_moment(hour.plus(Duration::from_secs(86_400)), zone),
            until: system::format_moment(hour.plus(Duration::from_secs(2 * 86_400)), zone),
            tried: false,
            refused: None,
        }
    }

    fn of(freeze: &Freeze, now: Timestamp, zone: Zone) -> Self {
        let mut draft = Self {
            id: Some(freeze.id),
            name: freeze.name.clone(),
            ..Self::new(now, zone)
        };
        match &freeze.when {
            When::Weekly {
                from_day,
                from_hour,
                to_day,
                to_hour,
            } => {
                draft.weekly = true;
                draft.from_day = from_day.to_string();
                draft.from_hour = from_hour.to_string();
                draft.to_day = to_day.to_string();
                draft.to_hour = to_hour.to_string();
            }
            When::Once { from, until } => {
                draft.weekly = false;
                draft.from = system::format_moment(*from, zone);
                draft.until = system::format_moment(*until, zone);
            }
        }
        draft
    }

    /// The window the form describes, or what is wrong and where. Moments
    /// are read in the installation's time, `zone`.
    fn when(&self, now: Timestamp, zone: Zone) -> Result<When, (FreezeField, String)> {
        let when = if self.weekly {
            let number = |text: &str| text.parse::<u32>().unwrap_or(u32::MAX);
            When::Weekly {
                from_day: number(&self.from_day),
                from_hour: number(&self.from_hour),
                to_day: number(&self.to_day),
                to_hour: number(&self.to_hour),
            }
        } else {
            let moment = |text: &str, field| {
                system::parse_moment(text, zone).ok_or((
                    field,
                    "Give a date and a time, such as 24 December at 16:00.".to_owned(),
                ))
            };
            When::Once {
                from: moment(&self.from, FreezeField::Start)?,
                until: moment(&self.until, FreezeField::End)?,
            }
        };
        match when.problem(now) {
            Some(problem) => Err((FreezeField::End, problem)),
            None => Ok(when),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub asking: Option<Asking>,
    pub registry: Option<RegistryDraft>,
    pub rotate: Option<RotateDraft>,
    pub freeze: Option<FreezeDraft>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Ask(Asking),
    Yes,
    No,
    NewRegistry,
    RegistryAddress(String),
    RegistryUser(String),
    RegistryToken(String),
    RegistryExpires(String),
    AddRegistry,
    CancelRegistry,
    /// Open the form for a new token of this registry.
    Rotate(String),
    RotateToken(String),
    RotateExpires(String),
    SaveRotate,
    CancelRotate,
    RuleOn(Rule),
    NewFreeze,
    EditFreeze(u32),
    FreezeName(String),
    FreezeRepeats(String),
    FromDay(String),
    FromHour(String),
    ToDay(String),
    ToHour(String),
    From(String),
    Until(String),
    SaveFreeze,
    CancelFreeze,
}

pub fn update(state: &mut State, msg: Msg, cx: &mut Cx) {
    let system = &cx.data.system;
    let zone = system.installation.zone;
    match msg {
        Msg::Ask(asking) => state.asking = Some(asking),
        Msg::No => state.asking = None,
        Msg::Yes => match state.asking.take() {
            Some(Asking::RemoveRegistry(address)) => cx.send(Cmd::RemoveRegistry { address }),
            Some(Asking::RuleOff(rule)) => cx.send(Cmd::SetRule { rule, on: false }),
            Some(Asking::RemoveFreeze(id)) => cx.send(Cmd::RemoveFreeze { id }),
            None => {}
        },
        Msg::NewRegistry => {
            state.registry = Some(RegistryDraft::default());
            state.rotate = None;
        }
        Msg::RegistryAddress(address) => {
            if let Some(draft) = &mut state.registry {
                // Addresses are lower case; a typed capital is not an error.
                draft.address = address.trim().to_lowercase();
                draft.refused = None;
            }
        }
        Msg::RegistryUser(user) => {
            if let Some(draft) = &mut state.registry {
                draft.user = user.trim().to_owned();
                draft.refused = None;
            }
        }
        Msg::RegistryToken(token) => {
            if let Some(draft) = &mut state.registry {
                draft.token = token;
                draft.refused = None;
            }
        }
        Msg::RegistryExpires(expires) => {
            if let Some(draft) = &mut state.registry {
                draft.expires = expires;
                draft.refused = None;
            }
        }
        Msg::AddRegistry => {
            if let Some(draft) = &mut state.registry {
                draft.tried = true;
                let problem = system::registry_problem(
                    &draft.address,
                    &draft.user,
                    &draft.token,
                    &system.registries,
                );
                // Without an account there is no token to end.
                let expires = if draft.user.is_empty() {
                    Ok(None)
                } else {
                    expiry(&draft.expires, zone)
                };
                if let (None, Ok(expires)) = (problem, expires) {
                    cx.send(Cmd::AddRegistry {
                        address: draft.address.clone(),
                        user: draft.user.clone(),
                        token: draft.token.clone(),
                        expires,
                    });
                }
            }
        }
        Msg::CancelRegistry => state.registry = None,
        Msg::Rotate(address) => {
            state.rotate = Some(RotateDraft {
                address,
                ..RotateDraft::default()
            });
            state.registry = None;
        }
        Msg::RotateToken(token) => {
            if let Some(draft) = &mut state.rotate {
                draft.token = token;
            }
        }
        Msg::RotateExpires(expires) => {
            if let Some(draft) = &mut state.rotate {
                draft.expires = expires;
            }
        }
        Msg::SaveRotate => {
            if let Some(draft) = &mut state.rotate {
                draft.tried = true;
                if let (false, Ok(expires)) =
                    (draft.token.trim().is_empty(), expiry(&draft.expires, zone))
                {
                    cx.send(Cmd::RotateRegistry {
                        address: draft.address.clone(),
                        token: draft.token.clone(),
                        expires,
                    });
                }
            }
        }
        Msg::CancelRotate => state.rotate = None,
        Msg::RuleOn(rule) => cx.send(Cmd::SetRule { rule, on: true }),
        Msg::NewFreeze => state.freeze = Some(FreezeDraft::new(cx.now(), zone)),
        Msg::EditFreeze(id) => {
            if let Some(freeze) = system.freezes.iter().find(|freeze| freeze.id == id) {
                state.freeze = Some(FreezeDraft::of(freeze, cx.now(), zone));
            }
        }
        Msg::CancelFreeze => state.freeze = None,
        Msg::SaveFreeze => {
            let now = cx.now();
            if let Some(draft) = &mut state.freeze {
                draft.tried = true;
                let name_ok =
                    system::freeze_name_problem(&draft.name, draft.id, &system.freezes).is_none();
                if let (true, Ok(when)) = (name_ok, draft.when(now, zone)) {
                    cx.send(Cmd::SaveFreeze {
                        id: draft.id,
                        name: draft.name.trim().to_owned(),
                        when,
                    });
                }
            }
        }
        typed => {
            if let Some(draft) = &mut state.freeze {
                draft.refused = None;
                match typed {
                    Msg::FreezeName(name) => draft.name = name,
                    Msg::FreezeRepeats(repeats) => draft.weekly = repeats != "once",
                    Msg::FromDay(day) => draft.from_day = day,
                    Msg::FromHour(hour) => draft.from_hour = hour,
                    Msg::ToDay(day) => draft.to_day = day,
                    Msg::ToHour(hour) => draft.to_hour = hour,
                    Msg::From(moment) => draft.from = moment,
                    Msg::Until(moment) => draft.until = moment,
                    _ => {}
                }
            }
        }
    }
}

pub fn done(state: &mut State, command: &Command, outcome: &Outcome, _cx: &mut Cx) {
    match (command, outcome) {
        (Command::System(Cmd::AddRegistry { .. }), Ok(_)) => state.registry = None,
        (Command::System(Cmd::AddRegistry { .. }), Err(refusal)) => {
            if let Some(draft) = &mut state.registry {
                draft.refused = Some(refusal.message.clone());
            }
        }
        (Command::System(Cmd::RotateRegistry { .. }), Ok(_)) => state.rotate = None,
        // The registry was removed by someone else: nothing left to rotate.
        (Command::System(Cmd::RotateRegistry { .. }), Err(refusal))
            if refusal.why == Why::Missing =>
        {
            state.rotate = None
        }
        (Command::System(Cmd::SaveFreeze { .. }), Ok(_)) => state.freeze = None,
        (Command::System(Cmd::SaveFreeze { .. }), Err(refusal)) => {
            if refusal.why == Why::Missing {
                // The window being changed was removed meanwhile.
                state.freeze = None;
            } else if let Some(draft) = &mut state.freeze {
                draft.refused = Some(refusal.message.clone());
            }
        }
        _ => {}
    }
}

pub fn view(state: &State, v: &View) -> Page {
    let system = &v.data.system;
    let mut page = super::admin_page(AdminTab::Rules).summary(
        "What holds for every app: where images may come from, what is checked before a release goes live, and when nothing is deployed.",
    );
    if let Some(freeze) = system.frozen(v.now()) {
        let until = system
            .frozen_until(v.now())
            .map_or_else(String::new, |until| {
                format!(" until {}", v.clock().stamp(until))
            });
        page = page.notice(Notice::new(
            Tone::Info,
            Text::new()
                .toned(Tone::Info, format!("Deploys are frozen{until}: {}. ", freeze.name))
                .and("For new code a person can still choose \"Deploy anyway\", which is written to the audit log. Agents cannot."),
        ));
    }
    page.with(registries(state, v))
        .with(rules(v))
        .with(freezes(state, v))
        .dialog(dialog(state, v))
}

fn registries(state: &State, v: &View) -> Block {
    let system = &v.data.system;
    let mut card = Card::new("Image registries").aside(Text::new().muted(
        "Running containers never depend on a registry: servers keep the images they have.",
    ));
    if state.registry.is_none() {
        card = card.action(Button::new("Add a registry", Msg::NewRegistry));
    }

    for registry in &system.registries {
        if let Some(notice) = registry_notice(registry, v) {
            card = card.with(notice);
        }
    }
    card = card.with(
        Table::new([
            "Registry",
            "Account",
            "State",
            "Live apps pulled from it",
            "",
        ])
        .rows(
            system
                .registries
                .iter()
                .map(|registry| registry_row(registry, v)),
        )
        .empty(Empty::new(
            "No registries",
            if system.rule_on(Rule::AllowedRegistries) {
                "A rule below allows only images from the registries listed here, so none can be deployed until its registry is added. What Havn builds itself still can."
            } else {
                "Public images are pulled without one. Add a registry to pull private images."
            },
        )),
    );

    if let Some(draft) = &state.registry {
        card = card.with(registry_form(draft, v));
    }
    // The form for a new token, unless its registry went away meanwhile.
    if let Some(draft) = state
        .rotate
        .as_ref()
        .filter(|draft| system.registry(&draft.address).is_some())
    {
        card = card.with(rotate_form(draft, v));
    }
    card.into()
}

/// What does not work while `registry` is as it is, if anything.
fn registry_notice(registry: &Registry, v: &View) -> Option<Notice> {
    let address = &registry.address;
    let unaffected = "Containers that run are not affected.";
    let (tone, what, means) = match registry.state(v.now()) {
        RegistryState::Expired => (
            Tone::Bad,
            format!("The token for {address} has expired. "),
            format!(
                "Anything that needs to pull an image from it fails until the token is rotated: deploys, rollbacks, and starting a container on a server that does not have the image. {unaffected}"
            ),
        ),
        RegistryState::Unreachable => {
            let since = registry
                .unreachable_since
                .map_or_else(String::new, |since| format!(" since {}", v.at(since)));
            let why = registry
                .trouble
                .as_ref()
                .map_or_else(String::new, |trouble| format!(": {trouble}"));
            (
                Tone::Warn,
                format!("{address} cannot be reached{since}{why}. "),
                format!(
                    "Pulls from it fail until it answers again. Havn keeps trying. {unaffected}"
                ),
            )
        }
        _ => return None,
    };
    Some(Notice::new(tone, Text::new().toned(tone, what).and(means)))
}

/// A registry in the list, and what can be done with it.
fn registry_row(registry: &Registry, v: &View) -> Row {
    let apps = registry.used_by(&v.data.apps);
    let state_cell: Cell = match registry.state(v.now()) {
        RegistryState::Good => Chip::new(Tone::Good, "ok").into(),
        RegistryState::Anonymous => Cell::Lines(vec![
            Text::new().toned(Tone::Info, "no account"),
            match registry.pull_limit {
                Some((used, limit)) => {
                    Text::new().muted(format!("{used} of {limit} pulls used in these 6 hours"))
                }
                None => Text::new().muted("pulls are limited"),
            },
        ]),
        RegistryState::ExpiresSoon(days) => Chip::new(
            Tone::Warn,
            match days {
                0 => "token ends today".to_owned(),
                1 => "token ends tomorrow".to_owned(),
                days => format!("token ends in {days} days"),
            },
        )
        .into(),
        RegistryState::Expired => Chip::new(Tone::Bad, "token expired").into(),
        RegistryState::Unreachable => Chip::new(Tone::Warn, "cannot be reached").into(),
    };
    let name = if registry.built_in {
        Text::new()
            .mono(registry.address.clone())
            .muted("  Havn's own, for images it builds")
    } else {
        Text::new().mono(registry.address.clone())
    };
    Row::new(registry.address.clone())
        .cell(name)
        .cell(if registry.user.is_empty() {
            Text::new().muted("none")
        } else {
            text(registry.user.clone())
        })
        .cell(state_cell)
        .cell(if apps.is_empty() {
            Text::new().muted("nothing live")
        } else {
            text(apps.join(", "))
        })
        .cell(vec![
            Button::new("Rotate", Msg::Rotate(registry.address.clone()))
                .unless(
                    registry.built_in,
                    "Havn's own registry has no token to replace.",
                )
                .unless(
                    registry.user.is_empty(),
                    "It is used without an account, so there is no token to replace.",
                ),
            Button::new(
                "Remove",
                Msg::Ask(Asking::RemoveRegistry(registry.address.clone())),
            )
            .unless(
                registry.built_in,
                "Havn's own registry holds every image Havn builds. It cannot be removed.",
            ),
        ])
}

fn registry_form(draft: &RegistryDraft, v: &View) -> Form {
    let sending = v.sending(|command| matches!(command, Command::System(Cmd::AddRegistry { .. })));
    let problem = if draft.tried || !draft.address.is_empty() {
        let listed = &v.data.system.registries;
        system::registry_problem(&draft.address, &draft.user, &draft.token, listed)
    } else {
        None
    };
    // Before Add was pressed only the address is judged: the others
    // may simply not be filled in yet.
    let at = |field: RegistryField| {
        problem
            .as_ref()
            .filter(|(where_, _)| {
                *where_ == field && (draft.tried || field == RegistryField::Address)
            })
            .map(|(_, message)| message.clone())
    };
    let zone = v.data.system.installation.zone;
    let expires_problem = (draft.tried && !draft.user.is_empty())
        .then(|| expiry(&draft.expires, zone).err())
        .flatten();
    Form {
            fields: vec![
                Field::new("Address", draft.address.clone(), |typed| Msg::RegistryAddress(typed).into())
                    .placeholder("ghcr.io/acme")
                    .help("The host and, if images live under one, the path. No https://.")
                    .error(draft.refused.clone().or_else(|| at(RegistryField::Address))),
                Field::new("User", draft.user.clone(), |typed| Msg::RegistryUser(typed).into())
                    .placeholder("acme-bot")
                    .help("Leave empty to pull without an account, where the registry allows it.")
                    .error(at(RegistryField::User)),
                Field::new("Token", draft.token.clone(), |typed| Msg::RegistryToken(typed).into())
                    .kind(FieldKind::Secret)
                    .help("Stored locked with the encryption key, and never shown again.")
                    .error(at(RegistryField::Token)),
                Field::new("Token ends", draft.expires.clone(), |typed| Msg::RegistryExpires(typed).into())
                    .kind(FieldKind::DateTime)
                    .help(format!(
                        "Optional, in {} time. Havn warns {} days before. Registries rarely say, so Havn never guesses.",
                        zone.label(),
                        Registry::WARN_DAYS
                    ))
                    .error(expires_problem),
            ],
            submit: Button::send("Add registry", Msg::AddRegistry).primary().busy_if(sending),
            cancel: Some(Button::new("Cancel", Msg::CancelRegistry).quiet()),
            note: Some(text("Havn then signs in to check that it can reach the registry and that the token works. This list says so if it cannot.")),
        }
}

fn rotate_form(draft: &RotateDraft, v: &View) -> Form {
    let sending =
        v.sending(|command| matches!(command, Command::System(Cmd::RotateRegistry { .. })));
    let zone = v.data.system.installation.zone;
    Form {
        fields: vec![
            Field::new(
                format!("New token for {}", draft.address),
                draft.token.clone(),
                |typed| Msg::RotateToken(typed).into(),
            )
            .kind(FieldKind::Secret)
            .help("The token Havn holds now is forgotten at once.")
            .error(
                (draft.tried && draft.token.trim().is_empty())
                    .then(|| "Give the new token.".to_owned()),
            ),
            Field::new("New token ends", draft.expires.clone(), |typed| {
                Msg::RotateExpires(typed).into()
            })
            .kind(FieldKind::DateTime)
            .help(format!("Optional, in {} time.", zone.label()))
            .error(
                draft
                    .tried
                    .then(|| expiry(&draft.expires, zone).err())
                    .flatten(),
            ),
        ],
        submit: Button::send("Save token", Msg::SaveRotate)
            .primary()
            .busy_if(sending),
        cancel: Some(Button::new("Cancel", Msg::CancelRotate).quiet()),
        note: None,
    }
}

fn rules(v: &View) -> Block {
    let system = &v.data.system;
    let mut card = Card::new("Checked before every deploy").aside(
        Text::new()
            .muted("For people and agents alike. Switching a rule is written to the audit log."),
    );
    if system.rules_on.is_empty() {
        card = card.with(Notice::new(
            Tone::Bad,
            Text::new()
                .toned(Tone::Bad, "No rule is on. ")
                .and("Havn deploys whatever anyone, or any agent with a deploy token, sends."),
        ));
    }
    for rule in Rule::ALL {
        let on = system.rule_on(rule);
        let sending = v.sending(|command| matches!(command, Command::System(Cmd::SetRule { rule: r, .. }) if *r == rule));
        card = card.with(Switch {
            on,
            // Switching off asks first; switching on does not need to.
            button: if on {
                Button::new(rule.label(), Msg::Ask(Asking::RuleOff(rule))).busy_if(sending)
            } else {
                Button::send(rule.label(), Msg::RuleOn(rule)).busy_if(sending)
            },
            note: Some(if on {
                text(rule.checks())
            } else {
                let off = Text::new().toned(Tone::Warn, "Off. ").and(rule.off_means());
                // Said before it is switched on, and only while nothing is
                // scanned yet.
                if rule.scans_images() && !system.scans_images() {
                    off.and(format!(" {}", scan::COSTS))
                } else {
                    off
                }
            }),
        });
    }
    card.into()
}

fn freezes(state: &State, v: &View) -> Block {
    let system = &v.data.system;
    let now = v.now();
    let zone = system.installation.zone;
    let mut card = Card::new("Deploy freeze windows").aside(Text::new().muted(format!(
        "In {} time, whatever zone you look at this page in.",
        zone.label()
    )));
    if state.freeze.is_none() {
        card = card.action(Button::new("Add a window", Msg::NewFreeze));
    }
    let rows = system.freezes.iter().map(|freeze| {
        let overlapping: Vec<&str> = system
            .freezes
            .iter()
            .filter(|other| other.id != freeze.id && other.when.overlaps(&freeze.when, zone))
            .map(|other| other.name.as_str())
            .collect();
        let mut when = vec![text(freeze.when.describe(zone))];
        if !overlapping.is_empty() {
            when.push(Text::new().muted(format!(
                "Overlaps with {}: deploys are frozen whenever either applies.",
                overlapping.join(", ")
            )));
        }
        let over = matches!(&freeze.when, When::Once { until, .. } if *until <= now);
        Row::new(freeze.id.to_string())
            .cell(freeze.name.clone())
            .cell(Cell::Lines(when))
            .cell(match freeze.when.ends(now, zone) {
                Some(until) => Chip::new(
                    Tone::Info,
                    format!("frozen until {}", system.installation.clock().stamp(until)),
                ),
                None if over => Chip::new(Tone::Quiet, "over"),
                None => Chip::new(Tone::Quiet, "not now"),
            })
            .cell(vec![
                Button::new("Edit", Msg::EditFreeze(freeze.id)),
                Button::new("Remove", Msg::Ask(Asking::RemoveFreeze(freeze.id))),
            ])
    });
    card = card
        .with(Table::new(["Window", "When", "Now", ""]).rows(rows).empty(Empty::new(
            "No freeze windows",
            "Deploys are allowed at any time. A window says when they are not: over the weekend, or around a busy day.",
        )))
        .with(facts([
            (
                "During a window",
                "A deploy by git push, the CLI, the API or an agent is refused, with the time the window ends. For new code a person can choose \"Deploy anyway\"; that is written to the audit log with their name. Agents cannot. Changed variables, limits, commands and processes have no such choice: they wait until the window ends.",
            ),
            (
                "Never frozen",
                "Rolling back, scaling and restarting. A freeze must not stop anyone from fixing what is broken.",
            ),
        ]));

    if let Some(draft) = &state.freeze {
        card = card.with(freeze_form(draft, v));
    }
    card.into()
}

fn freeze_form(draft: &FreezeDraft, v: &View) -> Block {
    let system = &v.data.system;
    let sending = v.sending(|command| matches!(command, Command::System(Cmd::SaveFreeze { .. })));
    let name_problem = (draft.tried || !draft.name.is_empty())
        .then(|| system::freeze_name_problem(&draft.name, draft.id, &system.freezes))
        .flatten();
    let zone = system.installation.zone;
    let when = draft.when(v.now(), zone);
    let at = |field: FreezeField| match &when {
        Err((where_, problem)) if *where_ == field => Some(problem.clone()),
        _ => None,
    };
    let days = || (0..7u32).map(|day| (day.to_string(), system::day_name(day).to_owned()));
    let hours = || (0..24u32).map(|hour| (hour.to_string(), format!("{hour:02}:00")));

    let mut fields = vec![
        Field::new("Name", draft.name.clone(), |typed| {
            Msg::FreezeName(typed).into()
        })
        .placeholder("Christmas")
        .error(name_problem),
        Field::new(
            "Repeats",
            if draft.weekly { "weekly" } else { "once" },
            |typed| Msg::FreezeRepeats(typed).into(),
        )
        .select([("weekly", "Every week"), ("once", "Once")]),
    ];
    if draft.weekly {
        fields.extend([
            Field::new("Starts on", draft.from_day.clone(), |typed| {
                Msg::FromDay(typed).into()
            })
            .select(days()),
            Field::new("Starts at", draft.from_hour.clone(), |typed| {
                Msg::FromHour(typed).into()
            })
            .select(hours()),
            Field::new("Ends on", draft.to_day.clone(), |typed| {
                Msg::ToDay(typed).into()
            })
            .select(days()),
            Field::new("Ends at", draft.to_hour.clone(), |typed| {
                Msg::ToHour(typed).into()
            })
            .select(hours())
            .error(at(FreezeField::End)),
        ]);
    } else {
        fields.extend([
            Field::new("Starts", draft.from.clone(), |typed| {
                Msg::From(typed).into()
            })
            .kind(FieldKind::DateTime)
            .error(at(FreezeField::Start)),
            Field::new("Ends", draft.until.clone(), |typed| {
                Msg::Until(typed).into()
            })
            .kind(FieldKind::DateTime)
            .error(at(FreezeField::End)),
        ]);
    }

    // Overlapping is allowed, but worth knowing before saving.
    let overlapping: Vec<&str> = match &when {
        Ok(when) => system
            .freezes
            .iter()
            .filter(|other| Some(other.id) != draft.id && other.when.overlaps(when, zone))
            .map(|other| other.name.as_str())
            .collect(),
        Err(_) => Vec::new(),
    };
    let note = if let Some(refused) = &draft.refused {
        Some(Text::new().toned(Tone::Bad, refused.clone()))
    } else if !overlapping.is_empty() {
        Some(
            Text::new()
                .toned(
                    Tone::Warn,
                    format!("Overlaps with {}. ", overlapping.join(", ")),
                )
                .and("That is allowed: deploys are frozen whenever either applies."),
        )
    } else {
        when.as_ref()
            .ok()
            .map(|when| text(format!("{}.", when.describe(zone))))
    };

    Block::Form(Form {
        fields,
        submit: Button::send(
            if draft.id.is_some() {
                "Save changes"
            } else {
                "Add window"
            },
            Msg::SaveFreeze,
        )
        .primary()
        .busy_if(sending),
        cancel: Some(Button::new("Cancel", Msg::CancelFreeze).quiet()),
        note,
    })
}

fn dialog(state: &State, v: &View) -> Option<Dialog> {
    let system = &v.data.system;
    match state.asking.as_ref()? {
        Asking::RemoveRegistry(address) => {
            // Gone already, or never removable: there is nothing to ask.
            let registry = system
                .registry(address)
                .filter(|registry| !registry.built_in)?;
            let apps = registry.used_by(&v.data.apps);
            let mut rows = vec![
                (
                    "Forgotten",
                    text("The account and token Havn holds for it."),
                ),
                (
                    "Not touched",
                    text(
                        "Containers that run, and the images servers already have. Nothing stops.",
                    ),
                ),
                (
                    "Stops working",
                    if apps.is_empty() {
                        text("Deploying an image from it, until it is added again.")
                    } else {
                        Text::new()
                            .toned(Tone::Warn, format!("{} runs an image from it. ", apps.join(", ")))
                            .and("It keeps running, but cannot be started on another server, scaled up or rolled back until the registry is added again.")
                    },
                ),
            ];
            if system.rule_on(Rule::AllowedRegistries) {
                rows.push((
                    "The rule",
                    text(format!(
                        "\"{}\" is on, so images from it are then refused outright.",
                        Rule::AllowedRegistries.label()
                    )),
                ));
            }
            Some(Dialog {
                title: format!("Remove the registry {address}?"),
                body: vec![facts(rows)],
                confirm: Button::send(
                    if apps.is_empty() {
                        "Remove registry"
                    } else {
                        "Remove anyway"
                    },
                    Msg::Yes,
                )
                .danger(),
                cancel: Button::new("Keep it", Msg::No),
            })
        }
        Asking::RuleOff(rule) => {
            // Someone else switched it off meanwhile: nothing to ask.
            if !system.rule_on(*rule) {
                return None;
            }
            let mut body = vec![facts([
                ("While it is on", rule.checks()),
                ("Without it", rule.off_means()),
            ])];
            if system.rules_on.len() == 1 {
                body.push(Block::Note(Notice::new(
                    Tone::Bad,
                    "This is the last rule that is on. With none, Havn deploys whatever anyone, or any agent with a deploy token, sends.",
                )));
            }
            body.push(text("Switching it off is written to the audit log with your name. It can be switched on again at any time.").into());
            Some(Dialog {
                title: format!("Switch off \"{}\"?", rule.label()),
                body,
                confirm: Button::send("Switch off", Msg::Yes).danger(),
                cancel: Button::new("Leave it on", Msg::No),
            })
        }
        Asking::RemoveFreeze(id) => {
            let freeze = system.freezes.iter().find(|freeze| freeze.id == *id)?;
            let zone = system.installation.zone;
            let frozen = freeze.when.covers(v.now(), zone);
            let others = system
                .freezes
                .iter()
                .any(|other| other.id != *id && other.when.covers(v.now(), zone));
            Some(Dialog {
                title: format!("Remove the window {}?", freeze.name),
                body: vec![facts([
                    (
                        "Changes",
                        match (frozen, others) {
                            (true, false) => {
                                text("It applies right now, so deploys are allowed again at once.")
                            }
                            (true, true) => text(
                                "It applies right now, but another window does too, so deploys stay frozen.",
                            ),
                            (false, _) => text(format!(
                                "Deploys are no longer frozen {}.",
                                format::lower_first(&freeze.when.describe(zone))
                            )),
                        },
                    ),
                    (
                        "Not touched",
                        text("Deploys that already ran, and the other windows."),
                    ),
                ])],
                confirm: Button::send("Remove window", Msg::Yes).danger(),
                cancel: Button::new("Keep it", Msg::No),
            })
        }
    }
}
