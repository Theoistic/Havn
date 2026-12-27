//! Alerts: raised from what the installation looks like, closed by
//! themselves when it no longer looks that way.
//!
//! Every second the rules are asked what is wrong right now, over the
//! engine's real state: containers as the runtime reports them, restarts as
//! they happen, deploys as they end, the server's heartbeat (the runtime
//! answering), and its disk when something reports one. Anything wrong that
//! has no alert gets one, and people are told; an alert whose cause is gone
//! is resolved. Acknowledging and muting change who is bothered, never
//! whether the alert exists.
//!
//! The rules, what becomes of an alert and what a person can do with one are
//! shared with the simulation: [`causes`], and the methods of
//! [`havn_ui_contract::data::alerts::Data`]. Here is what only a real server
//! has: what it counts for the rules, and telling people.
//!
//! What differs from the simulation, because it is real:
//!
//! - telling people: what is to be sent waits in the [`outbox`] in the
//!   words of [`messages`], and an attempt is recorded only once it has
//!   been made, with why it failed if it did. The secrets of the
//!   [`channels`] are kept beside the snapshot, never in it. Whom there is
//!   something to tell, and when, is decided by the shared
//!   [`havn_ui_contract::data::alerts::telling`];
//! - a test message takes a moment, so its result arrives after the answer;
//! - nobody can be put on call yet, so nothing is escalated;
//! - "Disk filling" fires only once a disk size is reported and a day of
//!   its use is known.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use havn_types::{ByteSize, Timestamp};
use havn_ui_contract::data::alerts::causes;
use havn_ui_contract::data::alerts::channels::ChannelKind;
use havn_ui_contract::data::alerts::{Cmd, Rule, RuleKind, Status};
use havn_ui_contract::data::{Outcome, Receipt, Refusal, Why};
use serde::{Deserialize, Serialize};

use crate::identity;
use crate::notify::{Delivered, Delivery, Errand, Failure, Parcel};
use crate::world::{World, bring_back};

pub(crate) mod channels;
pub(crate) mod messages;
mod outbox;
mod scrub;

use self::messages::{Message, Occasion};

const DAY_SECS: i64 = 86_400;
/// How much is kept of what a receiver answered when it refused a message.
const FAILURE_LENGTH: usize = 300;
/// How many resolved alerts are kept, the newest first.
const RESOLVED_KEPT: usize = 200;
/// How often a disk's use is written down, and how long it is kept.
const DISK_EVERY_SECS: i64 = 3_600;
const DISK_KEPT: usize = 7 * 24;
/// A fill rate needs at least this much history.
const DISK_RATE_AFTER_SECS: i64 = DAY_SECS;

/// The bookkeeping behind the rules.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Book {
    next_id: u32,
    /// Since when each app has had nothing running.
    down_since: BTreeMap<String, Timestamp>,
    /// Each server's disk use over the last days: when, and bytes used.
    disk: BTreeMap<String, VecDeque<(Timestamp, u64)>>,
    /// When people were last to be told of each alert. How that went is
    /// known only once the receiver has answered, and is on the alert then.
    sent: BTreeMap<u32, Timestamp>,
    /// The alerts of which people are to be told that they are over.
    awaiting_end: BTreeSet<u32>,
    pub(crate) outbox: outbox::Outbox,
    pub(crate) channels: channels::Keep,
}

/// The server's clock was ahead: nothing is wrong, and nobody was told, since
/// a time that is still to come.
pub fn clock_set_back(world: &mut World) {
    let now = world.now();
    let book = &mut world.insight.alerts;
    let alerts = &mut world.data.alerts.alerts;
    bring_back(book.down_since.values_mut(), now);
    bring_back(book.sent.values_mut(), now);
    book.outbox.clock_set_back(now);
    bring_back(alerts.iter_mut().map(|alert| &mut alert.since), now);
    for samples in book.disk.values_mut() {
        samples.retain(|(at, _)| *at <= now);
    }
    for alert in alerts {
        // A mute lasts as long as the person chose.
        if let Status::Acknowledged { at, until, .. } = &mut alert.status
            && *at > now
        {
            *until = until.map(|until| now.plus(until.duration_since(*at)));
            *at = now;
        }
    }
}

pub fn tick(world: &mut World) {
    set_up_rules(world);
    channels::list(world);
    causes::note_down(&world.data, &mut world.insight.alerts.down_since);
    note_disks(world);
    settle(world);
    follow_up(world);
    forget(world);
    outbox::hand_out(world);
}

/// Adds each rule that is missing, switched on: all of them on a fresh
/// installation, the new ones after an update of Havn. The others stay as
/// a person set them.
fn set_up_rules(world: &mut World) {
    let alerts = &mut world.data.alerts;
    for kind in RuleKind::ALL {
        if alerts.rule(kind).is_none() {
            alerts.rules.push(Rule::standard(kind));
        }
    }
}

/// How a message went, just in from whoever sent it. What it says of the
/// channel counts only while that still goes where the message went.
pub(crate) fn take_in(world: &mut World, done: &Delivered) {
    let now = world.now();
    let book = &mut world.insight.alerts;
    let failure = done.failure.as_ref().map_or_else(String::new, |failure| {
        messages::one_line(failure.why(), FAILURE_LENGTH)
    });
    let is_current = book.channels.target(done.channel) == done.target;
    if let Ok(channel) = world.data.alerts.channel_mut(done.channel.label())
        && is_current
        && channel.is_set_up()
    {
        let failed_before = !channel.failing.is_empty();
        match done.failure {
            // It answers, and refused this one reader.
            None | Some(Failure::Reader(_)) => channel.failing.clear(),
            Some(Failure::Channel(_) | Failure::Unsure(_)) => {
                channel.failing.clone_from(&failure);
            }
        }
        if done.errand == Errand::Test {
            channel.was_tested(now, failure.clone());
        }
        if failed_before && channel.failing.is_empty() {
            book.outbox.hurry(done.channel);
        }
    }
    if let Errand::Letter(id) = done.errand {
        outbox::take_in(world, id, &failure, is_current);
    }
}

/// Writes down each reported disk's use once an hour, and with the server's
/// details how fast it fills: the page and the alert both go by that.
fn note_disks(world: &mut World) {
    let now = world.now();
    let nodes = &world.data.cluster.nodes;
    // Nothing to go by while nothing reports a disk.
    let reported = |name: &str| {
        nodes
            .iter()
            .any(|node| node.name == name && node.disk.bytes() > 0)
    };
    let disks = &mut world.insight.alerts.disk;
    disks.retain(|name, _| reported(name));
    for node in nodes.iter().filter(|node| reported(&node.name)) {
        let samples = disks.entry(node.name.clone()).or_default();
        let due = samples
            .back()
            .is_none_or(|(at, _)| now.as_millis() - at.as_millis() >= DISK_EVERY_SECS * 1_000);
        if due {
            samples.push_back((now, node.disk_used.bytes()));
            while samples.len() > DISK_KEPT {
                samples.pop_front();
            }
        }
    }
    for detail in &mut world.data.nodes.details {
        detail.fills_per_day = disks.get(&detail.node).map_or(ByteSize(0), fill_rate);
    }
}

/// How fast a disk fills, per day, over the samples kept: zero until a day
/// of it is known, and when it does not grow.
fn fill_rate(samples: &VecDeque<(Timestamp, u64)>) -> ByteSize {
    let (Some((first_at, first)), Some((last_at, last))) = (samples.front(), samples.back()) else {
        return ByteSize(0);
    };
    let secs = (last_at.as_millis() - first_at.as_millis()) / 1_000;
    if secs < DISK_RATE_AFTER_SECS {
        return ByteSize(0);
    }
    let grown = last.saturating_sub(*first) as f64;
    ByteSize((grown * DAY_SECS as f64 / secs as f64) as u64)
}

/// Raises, updates and resolves alerts from what is wrong right now.
fn settle(world: &mut World) {
    let book = &mut world.insight.alerts;
    let restarted = world.insight.restarts.lately(world.data.now);
    let found = causes::firing(&world.data, &book.down_since, &restarted);
    for id in world.data.settle_alerts(found, &mut book.next_id) {
        tell(world, id, Occasion::Raised);
    }
}

/// Who is told again, and who is told that it is over.
fn follow_up(world: &mut World) {
    let now = world.now();
    let book = &world.insight.alerts;
    let mut again = Vec::new();
    for alert in &mut world.data.alerts.alerts {
        match alert.status {
            // A mute that is over, with the cause still there.
            Status::Acknowledged {
                until: Some(until), ..
            } if until <= now => {
                alert.status = Status::Open;
                again.push((alert.id, Occasion::MuteEnded));
            }
            Status::Open if !alert.planned => {
                // An alert that stays open is repeated once a day, not more,
                // counted from when it was sent: the answer takes a while.
                let sent = book.sent.get(&alert.id).copied();
                let last = sent.or(alert.told.last().map(|told| told.at));
                if last.is_some_and(|last| (now.as_millis() - last.as_millis()) / 1_000 >= DAY_SECS)
                {
                    again.push((alert.id, Occasion::StillOpen));
                }
            }
            Status::Resolved { .. }
                if book.awaiting_end.contains(&alert.id) && alert.is_over_for_good(now) =>
            {
                again.push((alert.id, Occasion::Resolved));
            }
            _ => {}
        }
    }
    for (id, occasion) in again {
        tell(world, id, occasion);
    }
}

/// Tells people about the alert `id`, and remembers that they were.
fn tell(world: &mut World, id: u32, occasion: Occasion) {
    let now = world.now();
    let book = &mut world.insight.alerts;
    book.sent.insert(id, now);
    if occasion == Occasion::Resolved {
        book.awaiting_end.remove(&id);
    } else {
        book.awaiting_end.insert(id);
    }
    outbox::tell(world, id, occasion);
}

/// Lets go of alerts that resolved long ago: every one kept goes into each
/// snapshot and each save.
fn forget(world: &mut World) {
    let alerts = &mut world.data.alerts.alerts;
    let mut resolved = 0;
    alerts.retain(|alert| {
        if !alert.is_over() {
            return true;
        }
        resolved += 1;
        resolved <= RESOLVED_KEPT
    });
    let kept = |id: &u32| alerts.iter().any(|alert| alert.id == *id);
    let book = &mut world.insight.alerts;
    book.sent.retain(|id, _| kept(id));
    book.awaiting_end.retain(kept);
}

// ---- commands ----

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
        Cmd::TestChannel { name } => test_channel(world, &name, &by),
        Cmd::SetUpEmail { server, password } => channels::set_up_email(world, server, &password),
        Cmd::SetAddress { name, address } => channels::set_address(world, &name, &address),
        Cmd::RemoveChannel { name } => channels::remove(world, &name),
    }
}

/// Sends a test message: by email to whoever asks, or to every admin when a
/// token does. How that went shows beside the channel once the receiver has
/// answered.
fn test_channel(world: &mut World, name: &str, by: &str) -> Outcome {
    let channel = world.data.alerts.channel_mut(name)?.clone();
    let Some(kind) = channel.kind().filter(|_| channel.is_set_up()) else {
        return Err(channel.nowhere_to_test());
    };
    let sender = outbox::sender(world);
    let message = Message::test(by, sender);
    let (target, parcel) = if kind == ChannelKind::Email {
        let you = identity::person_of(world, &world.actor);
        let people = world.data.admin.people.iter();
        let to: Vec<String> = people
            .filter(|person| you.as_ref().is_none_or(|you| *you == person.name))
            .map(|person| person.email.clone())
            .collect();
        if to.is_empty() {
            return Refusal::err(
                Why::Refused,
                "Nobody has joined this Havn yet, so there is no address to send a test to.",
            );
        }
        let id = format!("{}.test", world.now().as_millis());
        let why = format!("{by} asked for this test.");
        let target = to.join(", ");
        let mail = message.mail(to, id, &why, sender);
        let account = channels::mail_account(world)
            .unwrap_or_else(|| Err("there is no email server".to_owned()));
        (
            target,
            account.map(|account| Parcel::Mail { account, mail }),
        )
    } else {
        let body = if kind.is_chat() {
            message.for_chat(kind, sender)
        } else {
            messages::test_for_program(by, sender)
        };
        let url = channels::address(world, kind);
        (channel.target, url.map(|url| Parcel::Post { url, body }))
    };
    world.insight.deliveries.push(Delivery {
        errand: Errand::Test,
        channel: kind,
        target: world.insight.alerts.channels.target(kind),
        parcel,
    });
    Ok(Receipt::note(format!(
        "Sending a test message to {target} through {name}. Whether it arrived shows beside the channel in a moment."
    )))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use havn_runtime_api::RuntimeInfo;
    use havn_ui_contract::data::admin::Person;
    use havn_ui_contract::data::alerts::channels::{MailServer, Security};
    use havn_ui_contract::data::alerts::{Alert, Channel};
    use havn_ui_contract::data::cluster::NodeState;

    use super::*;
    use crate::cluster::observed;
    use crate::observe::{Listed, Listing, Observation, Reading};

    const START: Timestamp = Timestamp::from_millis(1_797_695_880_000);

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_millis(START.as_millis() + secs * 1_000)
    }

    /// A world with a webhook, whose one server is silent since [`START`].
    fn silent_world() -> World {
        let mut world = World::new(START);
        world.setting.node = "local".to_owned();
        world.setting.insight.webhook = Some("https://hooks.example.com/x".to_owned());
        let said = Reading {
            host: Some(RuntimeInfo {
                engine: "mock".to_owned(),
                engine_version: "1".to_owned(),
                os: "linux".to_owned(),
                arch: "x86_64".to_owned(),
                cpus: 4,
                memory: ByteSize::gib(8),
            }),
            listing: Listing::Said(Listed::default()),
            ..Reading::default()
        };
        world.tick(Observation {
            now: START,
            ..observed("local", said)
        });
        world.data.cluster.nodes[0].state = NodeState::NotReporting { since: START };
        world
    }

    /// The rules look at `secs` after the start. Returns what is to be sent.
    fn look(world: &mut World, secs: i64) -> Vec<Delivery> {
        world.data.now = at(secs);
        tick(world);
        world.insight.take_deliveries()
    }

    /// The receiver answers: everything arrived, or failed for `failure`.
    fn answer(world: &mut World, sent: Vec<Delivery>, failure: Option<&str>) {
        for delivery in sent {
            let failure = failure.map(|why| Failure::Channel(why.to_owned()));
            answer_one(world, &delivery, failure);
        }
    }

    fn answer_one(world: &mut World, delivery: &Delivery, failure: Option<Failure>) {
        let done = Delivered {
            errand: delivery.errand,
            channel: delivery.channel,
            target: delivery.target,
            failure,
        };
        take_in(world, &done);
    }

    /// `count` admins called A, B and so on, told by email alone.
    fn people(world: &mut World, count: u8) {
        world.setting.insight.webhook = None;
        world.data.admin.people = (b'A'..b'A' + count)
            .map(|name| Person {
                name: char::from(name).to_string(),
                email: format!("{}@example.com", char::from(name)),
                last_active: START,
            })
            .collect();
        channels::list(world);
        set_up_email(world, "smtp.example.com");
    }

    /// Email through `host`, which asks for no login: this world has no key
    /// to lock a password with.
    fn set_up_email(world: &mut World, host: &str) {
        let server = MailServer {
            host: host.to_owned(),
            port: 25,
            security: Security::Unencrypted,
            user: String::new(),
            from: "havn@example.com".to_owned(),
        };
        channels::set_up_email(world, server, "").unwrap();
    }

    fn channel(world: &World, kind: ChannelKind) -> Channel {
        world.data.alerts.channel(kind).cloned().unwrap()
    }

    /// Whose mailbox an email is for.
    fn reader(delivery: &Delivery) -> &str {
        let Ok(Parcel::Mail { mail, .. }) = &delivery.parcel else {
            panic!("not an email: {delivery:?}")
        };
        &mail.to[0]
    }

    /// How often anybody was reached about each alert.
    fn arrived(world: &World) -> Vec<usize> {
        let alerts = world.data.alerts.alerts.iter();
        alerts.map(|alert| alert.reached().len()).collect()
    }

    /// What a delivery to the webhook says.
    fn event(delivery: &Delivery) -> (String, String) {
        let Ok(Parcel::Post { body, .. }) = &delivery.parcel else {
            panic!("not for the webhook: {delivery:?}")
        };
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        let text = |field: &str| body[field].as_str().unwrap().to_owned();
        (text("event"), text("id"))
    }

    /// Havn stops here and starts again from what it had saved.
    fn restart(world: &mut World) {
        let kept = serde_json::to_string(&world.insight.kept()).unwrap();
        world.insight = serde_json::from_str(&kept).unwrap();
    }

    #[test]
    fn the_daily_repeat_goes_out_once_however_slow_the_receiver() {
        let mut world = silent_world();
        let raised = look(&mut world, 60);
        assert_eq!(raised.len(), 1);
        answer(&mut world, raised, None);
        assert!(look(&mut world, 61).is_empty());

        let repeat = look(&mut world, 60 + DAY_SECS);
        assert_eq!(repeat.len(), 1);
        assert_eq!(event(&repeat[0]).0, "still_open");
        for second in 61..70 {
            assert!(
                look(&mut world, second + DAY_SECS).is_empty(),
                "it is on its way"
            );
        }
        answer(&mut world, repeat, None);
        assert!(look(&mut world, 70 + DAY_SECS).is_empty());
        assert_eq!(world.data.alerts.alerts[0].told.len(), 2);
    }

    #[test]
    fn a_restart_sends_again_only_what_was_never_answered() {
        let mut world = silent_world();
        let lost = look(&mut world, 60);
        // Havn stops before the receiver answers, so nobody may have heard.
        restart(&mut world);
        let again = look(&mut world, 61);
        assert_eq!(event(&again[0]), event(&lost[0]), "the same message");
        answer(&mut world, again, None);
        restart(&mut world);
        assert!(look(&mut world, 62).is_empty(), "it arrived");
        assert_eq!(world.data.alerts.alerts[0].told.len(), 1);
    }

    #[test]
    fn what_failed_is_tried_again_ever_later_and_at_once_when_the_channel_works() {
        let mut world = silent_world();
        let first = look(&mut world, 60);
        answer(&mut world, first, Some("down"));
        assert!(look(&mut world, 119).is_empty());
        let second = look(&mut world, 120);
        assert_eq!(second.len(), 1);
        answer(&mut world, second, Some("down"));
        restart(&mut world);
        assert!(look(&mut world, 719).is_empty(), "ten minutes this time");

        // A test arrives, so the channel works again.
        test_channel(&mut world, "Webhook", "admin").unwrap();
        let test = world.insight.take_deliveries();
        answer(&mut world, test, None);
        let third = look(&mut world, 719);
        assert_eq!(event(&third[0]).0, "raised");
        answer(&mut world, third, None);
        let told = &world.data.alerts.alerts[0].told;
        let failures: Vec<&str> = told.iter().map(|told| told.failure.as_str()).collect();
        assert_eq!(
            failures,
            ["down", "down", ""],
            "every attempt is written down"
        );
    }

    #[test]
    fn a_message_that_never_arrives_is_given_up_until_the_daily_repeat() {
        let mut world = silent_world();
        let mut tries = 0;
        for minute in 1..=24 * 60 {
            let sent = look(&mut world, minute * 60);
            tries += sent.len();
            answer(&mut world, sent, Some("down"));
        }
        assert_eq!(tries, 6);
        let repeat = look(&mut world, 60 + DAY_SECS);
        assert_eq!(event(&repeat[0]).0, "still_open");
    }

    #[test]
    fn whoever_was_told_is_told_that_it_is_over_ten_minutes_after() {
        let mut world = silent_world();
        let raised = look(&mut world, 60);
        answer(&mut world, raised, None);
        let node = |world: &mut World, state| world.data.cluster.nodes[0].state = state;
        node(&mut world, NodeState::Ready);
        assert!(look(&mut world, 100).is_empty());
        // Gone again and back: nobody hears of any of it.
        node(&mut world, NodeState::NotReporting { since: START });
        assert!(look(&mut world, 200).is_empty());
        node(&mut world, NodeState::Ready);
        assert!(look(&mut world, 300).is_empty());
        restart(&mut world);
        assert!(look(&mut world, 899).is_empty());
        let over = look(&mut world, 900);
        assert_eq!(event(&over[0]).0, "resolved");
        answer(&mut world, over, None);
        assert!(look(&mut world, 5_000).is_empty());
    }

    #[test]
    fn a_message_held_up_until_the_alert_is_over_says_that_it_is_over() {
        let mut world = silent_world();
        let first = look(&mut world, 60);
        let (_, id) = event(&first[0]);
        answer(&mut world, first, Some("down"));
        world.data.cluster.nodes[0].state = NodeState::Ready;
        assert!(look(&mut world, 125).is_empty(), "it may come back");
        let late = look(&mut world, 725);
        assert_eq!(late.len(), 1);
        assert_eq!(event(&late[0]).0, "resolved");
        assert_ne!(event(&late[0]).1, id, "it is another message");
        answer(&mut world, late, None);
        assert!(look(&mut world, 5_000).is_empty(), "once");
    }

    #[test]
    fn what_can_change_back_holds_a_message_and_does_not_drop_it() {
        let mut world = silent_world();
        let first = look(&mut world, 60);
        answer(&mut world, first, Some("down"));
        let id = world.data.alerts.alerts[0].id;
        let by = "Marin J.".to_owned();
        world.data.alerts.acknowledge(id, by, at(70)).unwrap();
        assert!(look(&mut world, 200).is_empty(), "someone took it on");
        world.data.alerts.reopen(id).unwrap();
        world.data.alerts.set_channel("Webhook", false).unwrap();
        assert!(look(&mut world, 201).is_empty(), "the channel is off");
        restart(&mut world);
        world.data.alerts.set_channel("Webhook", true).unwrap();
        let late = look(&mut world, 202);
        assert_eq!(event(&late[0]).0, "raised");
        answer(&mut world, late, None);

        // It is not held for ever: the daily repeat makes up for it.
        let mut world = silent_world();
        let first = look(&mut world, 60);
        answer(&mut world, first, Some("down"));
        world.data.alerts.set_channel("Webhook", false).unwrap();
        assert!(look(&mut world, 60 + DAY_SECS).is_empty());
        world.data.alerts.set_channel("Webhook", true).unwrap();
        assert!(look(&mut world, 61 + DAY_SECS).is_empty());
        let repeat = look(&mut world, 60 + 2 * DAY_SECS);
        assert_eq!(event(&repeat[0]).0, "still_open");
    }

    #[test]
    fn a_burst_goes_out_one_at_a_time_and_all_of_it_arrives() {
        let mut world = silent_world();
        people(&mut world, 5);
        // Five alerts in the same second, for five people.
        let raise = |world: &mut World| {
            look(world, 60);
            world.insight.alerts.outbox = outbox::Outbox::default();
            for id in 1..5 {
                let mut another = world.data.alerts.alerts[0].clone();
                (another.id, another.key) = (100 + id, format!("another:{id}"));
                world.data.alerts.alerts.push(another);
            }
            // Only what is told is of interest here, not the rules.
            let ids: Vec<u32> = world.data.alerts.alerts.iter().map(|it| it.id).collect();
            for id in ids {
                outbox::tell(world, id, Occasion::Raised);
            }
        };
        let hand_out = |world: &mut World, secs: i64| {
            world.data.now = at(secs);
            outbox::hand_out(world);
            world.insight.take_deliveries()
        };
        raise(&mut world);
        for second in 0..25 {
            let sent = hand_out(&mut world, 60 + second);
            assert_eq!(sent.len(), 1);
            assert!(
                hand_out(&mut world, 60 + second).is_empty(),
                "one at a time"
            );
            answer(&mut world, sent, None);
        }
        assert_eq!(arrived(&world), [5; 5]);
        assert!(hand_out(&mut world, 90).is_empty());

        // A server that takes one a minute, and refuses the rest.
        let mut world = silent_world();
        people(&mut world, 5);
        raise(&mut world);
        let mut taken_at = 0;
        for second in 60..3_600 {
            for sent in hand_out(&mut world, second) {
                let takes = second - taken_at >= 60;
                if takes {
                    taken_at = second;
                }
                let failure = Failure::Channel("451 slow down".to_owned());
                answer_one(&mut world, &sent, (!takes).then_some(failure));
            }
        }
        assert_eq!(arrived(&world), [5; 5]);
    }

    #[test]
    fn channels_do_not_wait_for_each_other() {
        let mut world = silent_world();
        people(&mut world, 2);
        world.setting.insight.webhook = Some("https://hooks.example.com/x".to_owned());
        let first = look(&mut world, 60);
        let through: Vec<ChannelKind> = first.iter().map(|it| it.channel).collect();
        assert_eq!(through, [ChannelKind::Email, ChannelKind::Webhook]);
        // The webhook has its message, and email is still busy.
        answer_one(&mut world, &first[1], None);
        assert!(look(&mut world, 61).is_empty());
        answer_one(&mut world, &first[0], None);
        let second = look(&mut world, 62);
        assert_eq!(second.len(), 1);
        assert_eq!(reader(&second[0]), "B@example.com");
    }

    #[test]
    fn one_reader_who_is_refused_says_nothing_about_the_channel() {
        for refused in ["A@example.com", "B@example.com"] {
            let mut world = silent_world();
            people(&mut world, 2);
            for second in 60..62 {
                for sent in look(&mut world, second) {
                    let failure = Failure::Reader(format!("550 no such user {refused}"));
                    let failure = (reader(&sent) == refused).then_some(failure);
                    answer_one(&mut world, &sent, failure);
                }
            }
            let channel = channel(&world, ChannelKind::Email);
            assert!(channel.failing.is_empty(), "{}", channel.failing);
            assert!(world.data.alerts.reaches_someone());
            let told = &world.data.alerts.alerts[0].told;
            assert_eq!(told.len(), 2);
            for told in told {
                assert_eq!(told.failure.is_empty(), !refused.starts_with(&told.who));
            }
        }
    }

    #[test]
    fn a_late_answer_says_nothing_about_a_new_target() {
        let mut world = silent_world();
        people(&mut world, 1);
        let letter = look(&mut world, 60);
        test_channel(&mut world, "Email", "admin").unwrap();
        let test = world.insight.take_deliveries();
        set_up_email(&mut world, "smtp.example.net");
        answer(&mut world, test, None);
        let untouched = |world: &World| {
            let channel = channel(world, ChannelKind::Email);
            channel.tested.is_none() && channel.failing.is_empty()
        };
        assert!(untouched(&world), "nothing was sent there yet");
        // The alert did not reach anyone, and has a server to try now.
        answer(&mut world, letter, Some("it could not be reached"));
        assert!(untouched(&world));
        assert_eq!(world.data.alerts.alerts[0].told.len(), 1);
        let again = look(&mut world, 61);
        let Ok(Parcel::Mail { account, .. }) = &again[0].parcel else {
            panic!("{again:?}")
        };
        assert_eq!(account.server.host, "smtp.example.net");
        answer(&mut world, again, Some("down"));
        assert!(!untouched(&world), "this one was for it");
    }

    #[test]
    fn what_a_receiver_answered_is_kept_as_one_short_line() {
        let mut world = silent_world();
        let sent = look(&mut world, 60);
        let long = format!("550 no\r\n\u{1b}[2J{}", "x".repeat(900));
        answer(&mut world, sent, Some(&long));
        let failing = channel(&world, ChannelKind::Webhook).failing;
        assert!(failing.starts_with("550 no [2Jxxx"), "{failing}");
        assert_eq!(failing.chars().count(), FAILURE_LENGTH + 1);
    }

    #[test]
    fn once_someone_took_an_alert_on_nobody_else_is_told() {
        let mut world = silent_world();
        let first = look(&mut world, 60);
        answer(&mut world, first, Some("down"));
        let id = world.data.alerts.alerts[0].id;
        world
            .data
            .alerts
            .acknowledge(id, "Marin J.".to_owned(), at(70))
            .unwrap();
        assert!(look(&mut world, 120).is_empty());
        assert!(look(&mut world, 60 + DAY_SECS).is_empty());
    }

    #[test]
    fn a_webhook_given_at_the_start_wins_over_a_stored_one_which_stays() {
        let mut world = silent_world();
        look(&mut world, 0);
        let webhook = |world: &World| channel(world, ChannelKind::Webhook);
        assert!(webhook(&world).at_start);
        let refusal = channels::set_address(&mut world, "Webhook", "https://a.example.com/x");
        assert!(refusal.unwrap_err().message.contains("--alert-webhook"));

        // Started without it, Havn has no webhook until one is set up.
        world.setting.insight.webhook = None;
        look(&mut world, 1);
        assert!(!webhook(&world).is_set_up());
        let refusal = channels::set_address(&mut world, "Webhook", "https://a.example.com/x");
        assert!(refusal.unwrap_err().message.contains("no key loaded"));
        assert!(!webhook(&world).is_set_up(), "nothing was changed");
    }

    #[test]
    fn open_alerts_are_kept_and_only_the_newest_resolved_ones() {
        let mut world = silent_world();
        look(&mut world, 60);
        let open = world.data.alerts.alerts[0].clone();
        for id in 100..=100 + RESOLVED_KEPT as u32 {
            world.data.alerts.alerts.insert(
                0,
                Alert {
                    id,
                    key: format!("app-down:app-{id}"),
                    status: Status::Resolved {
                        at: at(60),
                        how: String::new(),
                    },
                    ..open.clone()
                },
            );
            world.insight.alerts.sent.insert(id, at(60));
        }
        look(&mut world, 61);
        let kept: Vec<u32> = world.data.alerts.alerts.iter().map(|a| a.id).collect();
        assert_eq!(kept.len(), RESOLVED_KEPT + 1);
        assert!(kept.contains(&open.id), "an open alert is never dropped");
        assert!(!kept.contains(&100), "the oldest resolved one is");
        assert_eq!(world.insight.alerts.sent.len(), kept.len());
    }

    #[test]
    fn an_update_of_havn_brings_its_new_rules_and_leaves_the_others_alone() {
        let mut world = silent_world();
        let rules = &mut world.data.alerts.rules;
        rules.retain(|rule| (rule.kind as usize) < RuleKind::JobFailed as usize);
        rules[0].on = false;
        rules[1].threshold = 300;
        let before = rules.clone();
        look(&mut world, 60);
        let rules = &world.data.alerts.rules;
        assert_eq!(rules[..before.len()], before);
        let added: Vec<_> = rules[before.len()..]
            .iter()
            .map(|rule| (rule.kind, rule.on, rule.threshold))
            .collect();
        assert_eq!(
            added,
            [
                (RuleKind::JobFailed, true, 0),
                (RuleKind::BackupFailing, true, 0),
                (RuleKind::CertificateEnding, true, 14),
            ]
        );
    }

    #[test]
    fn the_fill_rate_waits_for_a_day_and_never_goes_below_zero() {
        let hour = 3_600;
        let mut samples = VecDeque::from([(at(0), 1_000), (at(23 * hour), 47_000)]);
        assert_eq!(fill_rate(&samples), ByteSize(0));
        samples.push_back((at(48 * hour), 49_000));
        assert_eq!(fill_rate(&samples), ByteSize(24_000));
        samples.push_back((at(49 * hour), 500));
        assert_eq!(fill_rate(&samples), ByteSize(0));
    }
}
