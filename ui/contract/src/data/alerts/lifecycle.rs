//! What becomes of an alert: raised, seen or muted by a person, and over
//! once its cause is gone. Who it is for, and what a person sets about the
//! rules. A real server and the simulation answer alike.

use std::time::Duration;

use havn_types::Timestamp;

use super::causes::{EVERYONE, Firing, how_it_ended};
use super::{Alert, Data, FLAP_SECS, MUTE_SECS, Rule, RuleKind, Status, Subject};
use crate::data::{Outcome, Receipt, Refusal, Snapshot, Why};

const RESOLVED_FIRST: &str =
    "It resolved by itself just before you got to it. There is nothing more to do.";

/// Who should hear of an alert.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Audience {
    /// In words: one name, or [`EVERYONE`].
    pub who: String,
    /// The names of the people.
    pub people: Vec<String>,
}

impl Snapshot {
    /// Who `alert` is for: whoever started the deploy it is about, or
    /// everyone. A token that deployed reads no messages, so then it is
    /// everyone too.
    pub fn audience(&self, alert: &Alert) -> Audience {
        let deploy = match &alert.subject {
            Subject::Deploy { app, id } => self.deploy(app, *id),
            _ => None,
        };
        let starter = deploy.and_then(|deploy| self.admin.person(&deploy.by));
        match starter {
            Some(person) => Audience {
                who: person.name.clone(),
                people: vec![person.name.clone()],
            },
            None => Audience {
                who: EVERYONE.to_owned(),
                people: self.admin.people.iter().map(|it| it.name.clone()).collect(),
            },
        }
    }

    /// Raises, updates and resolves alerts from everything that is wrong
    /// right now. Returns the new ones people should be told about.
    /// `last_id` is the newest number an alert was given.
    pub fn settle_alerts(&mut self, found: Vec<Firing>, last_id: &mut u32) -> Vec<u32> {
        let now = self.now;
        let ended: Vec<(u32, String)> = self
            .alerts
            .alerts
            .iter()
            .filter(|alert| !alert.is_over() && found.iter().all(|firing| firing.key != alert.key))
            .map(|alert| (alert.id, how_it_ended(self, alert)))
            .collect();
        let mut to_tell = Vec::new();
        for firing in found {
            let planned = self.is_planned(&firing.subject);
            let alerts = &mut self.alerts.alerts;
            // Newest first, so this is the latest alert with that key.
            let latest = alerts.iter_mut().find(|alert| alert.key == firing.key);
            if let Some(alert) = latest
                && !alert.is_over_for_good(now)
            {
                if alert.is_over() {
                    // Gone and back within ten minutes: the same alert, and
                    // nobody is told a second time.
                    alert.status = Status::Open;
                    alert.flapped += 1;
                }
                alert.title = firing.title;
                alert.text = firing.text;
                continue;
            }
            *last_id += 1;
            alerts.insert(
                0,
                Alert {
                    id: *last_id,
                    key: firing.key,
                    rule: firing.rule,
                    level: firing.rule.level(),
                    subject: firing.subject,
                    title: firing.title,
                    text: firing.text,
                    since: firing.since,
                    status: Status::Open,
                    told: Vec::new(),
                    flapped: 0,
                    planned,
                    escalated: false,
                },
            );
            if !planned {
                to_tell.push(*last_id);
            }
        }
        for (id, how) in ended {
            if let Some(alert) = self.alerts.get_mut(id) {
                alert.status = Status::Resolved { at: now, how };
            }
        }
        to_tell
    }

    /// Whether what an alert is about is covered by planned work right now.
    fn is_planned(&self, subject: &Subject) -> bool {
        let on = |server: &str| {
            self.alerts
                .planned
                .iter()
                .any(|plan| plan.server == server && plan.from <= self.now && self.now <= plan.to)
        };
        match subject {
            Subject::Server(name) => on(name),
            Subject::App(app) => {
                let mut containers = self.cluster.of_app(app).peekable();
                containers.peek().is_some() && containers.all(|container| on(&container.node))
            }
            Subject::Deploy { .. } | Subject::Nothing => false,
        }
    }
}

impl Alert {
    /// Over for so long that its cause coming back would be a new alert:
    /// only then are people told that it is over.
    pub fn is_over_for_good(&self, now: Timestamp) -> bool {
        matches!(self.status, Status::Resolved { at, .. }
            if now.as_millis() - at.as_millis() >= FLAP_SECS as i64 * 1_000)
    }

    /// Everyone a message about it reached: the channel, and who.
    pub fn reached(&self) -> Vec<(&str, &str)> {
        let mut reached = Vec::new();
        for told in self.told.iter().filter(|told| told.failure.is_empty()) {
            let entry = (told.how.as_str(), told.who.as_str());
            if !reached.contains(&entry) {
                reached.push(entry);
            }
        }
        reached
    }
}

impl Data {
    pub fn get_mut(&mut self, id: u32) -> Option<&mut Alert> {
        self.alerts.iter_mut().find(|alert| alert.id == id)
    }

    fn find(&mut self, id: u32) -> Result<&mut Alert, Refusal> {
        self.get_mut(id)
            .ok_or_else(|| Refusal::new(Why::Missing, "That alert is no longer there."))
    }

    /// `by` has seen it.
    pub fn acknowledge(&mut self, id: u32, by: String, at: Timestamp) -> Outcome {
        let alert = self.find(id)?;
        match &alert.status {
            Status::Resolved { .. } => Ok(Receipt::note(RESOLVED_FIRST)),
            Status::Acknowledged { by: earlier, .. } => Ok(Receipt::note(format!(
                "{earlier} had acknowledged it already."
            ))),
            Status::Open => {
                alert.status = Status::Acknowledged {
                    by,
                    at,
                    until: None,
                };
                Ok(Receipt::note(
                    "Acknowledged. It stays listed until its cause is gone, and nobody is told again before that.",
                ))
            }
        }
    }

    /// `by` has seen it and does not want to hear of it for a day.
    pub fn mute(&mut self, id: u32, by: String, at: Timestamp) -> Outcome {
        let alert = self.find(id)?;
        if alert.is_over() {
            return Ok(Receipt::note(RESOLVED_FIRST));
        }
        alert.status = Status::Acknowledged {
            by,
            at,
            until: Some(at.plus(Duration::from_secs(MUTE_SECS))),
        };
        Ok(Receipt::note(
            "Muted until this time tomorrow. It opens again then if its cause is still there.",
        ))
    }

    /// Takes back an acknowledgement or a mute.
    pub fn reopen(&mut self, id: u32) -> Outcome {
        let alert = self.find(id)?;
        match alert.status {
            Status::Acknowledged { .. } => {
                alert.status = Status::Open;
                Ok(Receipt::silent())
            }
            Status::Open => Refusal::err(Why::Conflict, "It is open already."),
            Status::Resolved { .. } => Refusal::err(
                Why::Conflict,
                "Its cause is gone, so it cannot be reopened. It opens by itself if the cause comes back.",
            ),
        }
    }

    fn rule_mut(&mut self, kind: RuleKind) -> Result<&mut Rule, Refusal> {
        self.rules
            .iter_mut()
            .find(|rule| rule.kind == kind)
            .ok_or_else(|| Refusal::new(Why::Missing, "That rule does not exist."))
    }

    pub fn set_threshold(&mut self, kind: RuleKind, value: u32) -> Outcome {
        let Some((what, _, least, most)) = kind.threshold() else {
            return Refusal::err(
                Why::Invalid,
                format!("\"{}\" has no number to change.", kind.label()),
            );
        };
        if value < least || value > most {
            return Refusal::err(
                Why::Invalid,
                format!("{what}: between {least} and {most}; {value} is outside that."),
            );
        }
        self.rule_mut(kind)?.threshold = value;
        Ok(Receipt::note(format!(
            "\"{}\" now fires when {}.",
            kind.label(),
            kind.fires_when(value)
        )))
    }

    pub fn set_rule(&mut self, kind: RuleKind, on: bool) -> Outcome {
        self.rule_mut(kind)?.on = on;
        Ok(Receipt::note(if on {
            format!("\"{}\" is on again.", kind.label())
        } else {
            format!(
                "\"{}\" is off: its alerts close, and it raises nothing until it is on again.",
                kind.label()
            )
        }))
    }
}
