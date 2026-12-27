//! Alerts: raised from what the world looks like, closed by themselves
//! when it no longer looks that way.
//!
//! What is wrong, what becomes of an alert, and who is told of it when, is
//! decided by the same rules as in a real server ([`causes`],
//! `settle_alerts` and [`havn_ui_core::data::alerts::telling`]). Here is
//! what arrives, and what the simulation begins with.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use havn_types::{ByteSize, Timestamp};
use havn_ui_core::clock;
use havn_ui_core::data::alerts::causes;
use havn_ui_core::data::alerts::channels::{ChannelKind, MailServer, Security};
use havn_ui_core::data::alerts::telling::{Addressee, Choice, Readers, WAITS_SECS};
use havn_ui_core::data::alerts::{
    Alert, Cmd, ESCALATE_SECS, Level, Planned, Rule, RuleKind, Status, Subject, Told,
};
use havn_ui_core::data::system::Notify;
use havn_ui_core::data::{Outcome, Receipt, Refusal, Why};

use crate::{World, analytics};

const DAY_SECS: i64 = 86_400;

/// The bookkeeping behind the rules.
#[derive(Clone, Debug, Default)]
pub struct Keep {
    last_id: u32,
    /// Since when each app has had nothing running.
    down_since: BTreeMap<String, Timestamp>,
    /// Alerts people were told of, until they are told that they are over.
    awaiting_end: BTreeSet<u32>,
    /// Messages that wait for somebody they are for.
    waiting: Vec<Letter>,
}

/// One message about an alert that is to be sent.
#[derive(Clone, Debug)]
struct Letter {
    alert: u32,
    to: Addressee,
    written: Timestamp,
}

fn standard_rules() -> Vec<Rule> {
    RuleKind::ALL.into_iter().map(Rule::standard).collect()
}

/// What a person chose to be told about. The simulation knows only yours;
/// everyone else is told everything.
fn choice(world: &World, person: &str) -> Choice {
    Choice {
        notify: if person == world.data.session.name {
            world.data.system.notify.clone()
        } else {
            Notify::default()
        },
        hour: world.data.session.clock.civil(world.now()).hour,
    }
}

/// Tells of an alert, now or when somebody it is for may be disturbed.
fn tell(world: &mut World, id: u32) {
    let written = world.now();
    let Some(alert) = find(world, id) else {
        return;
    };
    let addressees = world.data.addressees(alert, |person| choice(world, person));
    let waiting = &mut world.alerts.waiting;
    waiting.retain(|letter| letter.alert != id || !addressees.contains(&letter.to));
    waiting.extend(addressees.into_iter().map(|to| Letter {
        alert: id,
        to,
        written,
    }));
    world.alerts.awaiting_end.insert(id);
    send(world);
}

fn find(world: &World, id: u32) -> Option<&Alert> {
    world.data.alerts.alerts.iter().find(|alert| alert.id == id)
}

/// Sends every message somebody may read now. A channel that fails is
/// recorded as such, so the page can say who was not reached.
fn send(world: &mut World) {
    let at = world.now();
    for letter in std::mem::take(&mut world.alerts.waiting) {
        let Some(alert) = find(world, letter.alert) else {
            continue;
        };
        let choice = |person: &str| choice(world, person);
        let Readers::These(who) = world.data.readers(alert, &letter.to, choice) else {
            if at.duration_since(letter.written).as_secs() < WAITS_SECS {
                world.alerts.waiting.push(letter);
            }
            continue;
        };
        let channel = world.data.alerts.channel(letter.to.channel);
        let failure = channel.map_or_else(String::new, |channel| channel.failing.clone());
        if let Some(alert) = world.data.alerts.get_mut(letter.alert) {
            alert.told.extend(who.into_iter().map(|who| Told {
                at,
                who,
                how: letter.to.channel.label().to_owned(),
                failure: failure.clone(),
            }));
        }
    }
}

/// Raises, updates and resolves alerts from what is wrong right now.
fn settle(world: &mut World) {
    let restarted = analytics::restarted(world);
    let found = causes::firing(&world.data, &world.alerts.down_since, &restarted);
    for id in world.data.settle_alerts(found, &mut world.alerts.last_id) {
        tell(world, id);
    }
}

/// Who is bothered again, and who is bothered more.
fn follow_up(world: &mut World) {
    let now = world.now();
    let on_call = world.data.alerts.on_call.clone();
    let mut again = Vec::new();
    for alert in &mut world.data.alerts.alerts {
        match alert.status {
            // A mute that is over, with the cause still there.
            Status::Acknowledged {
                until: Some(until), ..
            } if until <= now => {
                alert.status = Status::Open;
                again.push(alert.id);
            }
            Status::Open if !alert.planned => {
                let waited = (now.as_millis() - alert.since.as_millis()) / 1_000;
                if alert.level == Level::Critical
                    && !alert.escalated
                    && !on_call.is_empty()
                    && waited >= ESCALATE_SECS as i64
                {
                    alert.escalated = true;
                    alert.told.push(Told {
                        at: now,
                        who: on_call.clone(),
                        how: "Phone call".to_owned(),
                        failure: String::new(),
                    });
                }
                // An alert that stays open is repeated once a day, not more.
                let last = alert.told.last().map_or(alert.since, |told| told.at);
                if !alert.told.is_empty()
                    && (now.as_millis() - last.as_millis()) / 1_000 >= DAY_SECS
                {
                    again.push(alert.id);
                }
            }
            _ => {}
        }
    }
    send(world);
    let alerts = &world.data.alerts.alerts;
    let over: Vec<u32> = alerts
        .iter()
        .filter(|alert| alert.is_over_for_good(now))
        .map(|alert| alert.id)
        .collect();
    for id in over {
        if world.alerts.awaiting_end.contains(&id) {
            tell(world, id);
            world.alerts.awaiting_end.remove(&id);
        }
    }
    for id in again {
        tell(world, id);
    }
}

pub fn tick(world: &mut World) {
    if world.data.alerts.rules.is_empty() {
        // A fresh installation: the rules are there from the start, and
        // no channel is set up yet.
        world.data.alerts.rules = standard_rules();
        world.data.alerts.list_channels();
    }
    causes::note_down(&world.data, &mut world.alerts.down_since);
    settle(world);
    follow_up(world);
}

/// The channels the simulation begins with: all but two chats.
fn set_up_channels(world: &mut World) {
    let alerts = &mut world.data.alerts;
    alerts.list_channels();
    let server = MailServer {
        host: "smtp.example.com".to_owned(),
        port: Security::StartTls.usual_port(),
        security: Security::StartTls,
        user: "havn".to_owned(),
        from: "havn@example.com".to_owned(),
    };
    // Each is new and listed, so neither can be refused.
    let _ = alerts.set_up_mail(server);
    for kind in [ChannelKind::Slack, ChannelKind::Webhook] {
        let _ = alerts.set_address(kind, kind.example());
    }
}

pub fn seed(world: &mut World) {
    let now = world.now();
    set_up_channels(world);
    let alerts = &mut world.data.alerts;
    alerts.rules = standard_rules();
    alerts.on_call = "Jógvan H.".to_owned();
    // Next Saturday, 02:00 to 04:00: the Windows server takes its updates.
    let next = now.plus(Duration::from_secs(7 * 86_400 - (13 * 3_600 + 58 * 60)));
    alerts.planned = vec![Planned {
        server: "win-1".to_owned(),
        from: next,
        to: next.plus(Duration::from_secs(2 * 3_600)),
        what: "Windows updates and a reboot".to_owned(),
    }];

    settle(world);
    // What settle just raised did not begin this second.
    let day = Duration::from_secs(86_400);
    for alert in &mut world.data.alerts.alerts {
        match alert.rule {
            RuleKind::DiskFilling => alert.since = now.minus(day),
            // It has 12 days left, and people are told from 14 on.
            RuleKind::CertificateEnding => alert.since = now.minus(day * 2),
            RuleKind::AgentBehind => {
                alert.since = now.minus(day * 10);
                alert.status = Status::Acknowledged {
                    by: "Tóra S.".to_owned(),
                    at: now.minus(day),
                    until: None,
                };
            }
            _ => {}
        }
        for told in &mut alert.told {
            told.at = alert.since;
        }
    }

    // And one from last week that came and went by itself.
    let began = clock::utc(2026, 12, 9, 11, 31, 0);
    let ended = clock::utc(2026, 12, 9, 11, 45, 0);
    let you = world.data.session.name.clone();
    world.alerts.last_id += 1;
    world.data.alerts.alerts.push(Alert {
        id: world.alerts.last_id,
        key: "server-silent:win-1".to_owned(),
        rule: RuleKind::ServerSilent,
        level: RuleKind::ServerSilent.level(),
        subject: Subject::Server("win-1".to_owned()),
        title: "win-1 is not reporting".to_owned(),
        text: "Nothing was heard from its agent for 14 minutes: the host had rebooted for updates outside its planned window. intranet runs only there, so nothing was known about it meanwhile.".to_owned(),
        since: began,
        status: Status::Resolved {
            at: ended,
            how: "It is reporting again.".to_owned(),
        },
        told: vec![Told {
            at: began.plus(Duration::from_secs(60)),
            who: you,
            how: ChannelKind::Email.label().to_owned(),
            failure: String::new(),
        }],
        flapped: 0,
        planned: false,
        escalated: false,
    });
}

pub fn exec(world: &mut World, command: Cmd) -> Outcome {
    let now = world.now();
    let by = world.actor.name.clone();
    let alerts = &mut world.data.alerts;
    match command {
        Cmd::Acknowledge { id } => alerts.acknowledge(id, by, now),
        Cmd::Mute { id } => alerts.mute(id, by, now),
        Cmd::Reopen { id } => alerts.reopen(id),
        Cmd::SetThreshold { rule, value } => alerts.set_threshold(rule, value),
        Cmd::SetRule { rule, on } => alerts.set_rule(rule, on),
        Cmd::SetChannel { name, on } => alerts.set_channel(&name, on),
        Cmd::TestChannel { name } => test(world, &name, &by),
        // The secrets are dropped here: nothing is really sent.
        Cmd::SetUpEmail { server, password } => {
            alerts.check_mail_server(&server, &password)?;
            alerts.set_up_mail(server)
        }
        Cmd::SetAddress { name, address } => {
            let kind = alerts.check_address(&name, &address)?;
            alerts.set_address(kind, &address)
        }
        Cmd::RemoveChannel { name } => {
            let kind = alerts.check_channel_removal(&name)?;
            alerts.remove_channel(kind)
        }
    }
}

/// Sends a test through the channel called `name`, by email to `by` alone.
fn test(world: &mut World, name: &str, by: &str) -> Outcome {
    let now = world.now();
    let address = world.data.admin.person(by).map(|by| by.email.clone());
    let channel = world.data.alerts.channel_mut(name)?;
    if !channel.is_set_up() {
        return Err(channel.nowhere_to_test());
    }
    let arrives = channel.failing.is_empty();
    channel.was_tested(now, channel.failing.clone());
    let to = address
        .filter(|_| channel.kind() == Some(ChannelKind::Email))
        .unwrap_or_else(|| channel.target.clone());
    if arrives {
        Ok(Receipt::note(format!(
            "A test message was sent to {to} through {name}."
        )))
    } else {
        Refusal::err(
            Why::Failed,
            format!(
                "The test did not arrive through {name}: {}.",
                channel.failing
            ),
        )
    }
}

/// Makes a channel fail for `reason`, or work again when that is empty.
fn fail(world: &mut World, kind: ChannelKind, reason: &str) {
    if let Ok(channel) = world.data.alerts.channel_mut(kind.label()) {
        channel.failing = reason.to_owned();
    }
}

/// Things that can be made to go wrong with alerts on request.
pub fn scenarios() -> crate::Switches {
    vec![
        ("The Slack channel starts failing", |world| {
            fail(world, ChannelKind::Slack, "Slack answered 404 Not Found");
        }),
        ("The Slack channel works again", |world| {
            fail(world, ChannelKind::Slack, "");
        }),
        ("The email server stops answering", |world| {
            fail(
                world,
                ChannelKind::Email,
                "smtp.example.com did not answer within 10 seconds",
            );
        }),
        ("The email server answers again", |world| {
            fail(world, ChannelKind::Email, "");
        }),
        ("Planned work on tor-2 for an hour", |world| {
            let now = world.now();
            world.data.alerts.planned.push(Planned {
                server: "tor-2".to_owned(),
                from: now,
                to: now.plus(Duration::from_secs(3_600)),
                what: "A kernel update and a reboot".to_owned(),
            });
        }),
        ("win-1's disk fills fast", |world| {
            for detail in &mut world.data.nodes.details {
                if detail.node == "win-1" {
                    detail.fills_per_day = ByteSize(31 << 30);
                }
            }
        }),
    ]
}
