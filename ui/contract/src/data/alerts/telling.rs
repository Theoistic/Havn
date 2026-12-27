//! Who is told of an alert, through which channel, and whether now or
//! later. A real server and the simulation decide alike. What each keeps
//! for itself is what still waits, and what became of it.

use serde::{Deserialize, Serialize};

use super::channels::ChannelKind;
use super::{Alert, Level, Status};
use crate::data::Snapshot;
use crate::data::system::Notify;

/// Seconds a message waits at most for quiet hours to end, for a channel
/// that is off, or for an alert that someone took on. The daily repeat
/// tells of one that is still open by then.
pub const WAITS_SECS: u64 = 86_400;

/// Whom one message goes to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Addressee {
    pub channel: ChannelKind,
    /// Whose email it is. Everything else is one message for all.
    pub person: Option<String>,
}

/// What a person chose, and the hour of the day where they are.
#[derive(Clone, Debug)]
pub struct Choice {
    pub notify: Notify,
    pub hour: u32,
}

/// Who a message is for right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Readers {
    /// Nobody it could be for wants it there.
    Nobody,
    /// Not now: someone took the alert on, or it may not be over yet, or
    /// the channel is off, or whoever wants it has quiet hours.
    Later,
    These(Vec<String>),
}

impl Snapshot {
    /// Whom there is something to tell about `alert`: through every channel
    /// that is on, whoever wants it there by `choice`. That an alert is
    /// over is told only where, and to whom, it was told before.
    pub fn addressees(&self, alert: &Alert, choice: impl Fn(&str) -> Choice) -> Vec<Addressee> {
        let people = self.audience(alert).people;
        let kinds = self.alerts.channels.iter().filter_map(|it| it.kind());
        kinds
            .flat_map(|channel| {
                let to = |person| Addressee { channel, person };
                if channel == ChannelKind::Email {
                    people.iter().map(|it| to(Some(it.clone()))).collect()
                } else {
                    vec![to(None)]
                }
            })
            .filter(|to| {
                if alert.is_over() {
                    to.was_reached(alert)
                } else {
                    self.is_on(to.channel) && self.readers(alert, to, &choice) != Readers::Nobody
                }
            })
            .collect()
    }

    /// Who a message about `alert` to `to` is for right now.
    pub fn readers(
        &self,
        alert: &Alert,
        to: &Addressee,
        choice: impl Fn(&str) -> Choice,
    ) -> Readers {
        let audience = self.audience(alert);
        // A program has no quiet hours. Nor does a chat while nobody has
        // joined: Havn is used with a token then, and nobody chose anything.
        let for_all = to.channel == ChannelKind::Webhook
            || (to.channel.is_chat() && audience.people.is_empty());
        let wanting: Vec<(String, Choice)> = audience
            .people
            .into_iter()
            .filter(|person| to.person.as_ref().is_none_or(|only| only == person))
            .map(|person| {
                let choice = choice(&person);
                (person, choice)
            })
            .filter(|(_, choice)| choice.notify.wants(to.channel))
            .collect();
        if !for_all && wanting.is_empty() {
            return Readers::Nobody;
        }
        let to_be_told = match alert.status {
            Status::Open => true,
            Status::Acknowledged { .. } => false,
            // It may come back, and then it was never over.
            Status::Resolved { .. } => alert.is_over_for_good(self.now),
        };
        if !to_be_told || !self.is_on(to.channel) {
            return Readers::Later;
        }
        if for_all {
            return Readers::These(vec![audience.who]);
        }
        let awake: Vec<String> = wanting
            .into_iter()
            .filter(|(person, choice)| {
                let on_call = alert.level == Level::Critical && *person == self.alerts.on_call;
                on_call || !choice.notify.is_quiet(choice.hour)
            })
            .map(|(person, _)| person)
            .collect();
        if awake.is_empty() {
            Readers::Later
        } else {
            Readers::These(awake)
        }
    }

    fn is_on(&self, kind: ChannelKind) -> bool {
        let channel = self.alerts.channel(kind);
        channel.is_some_and(|channel| channel.on && channel.is_set_up())
    }
}

impl Addressee {
    /// Whether a message about `alert` arrived there, for anybody in a chat
    /// and for this person by email.
    fn was_reached(&self, alert: &Alert) -> bool {
        alert.reached().into_iter().any(|(how, who)| {
            how == self.channel.label() && self.person.as_ref().is_none_or(|person| person == who)
        })
    }
}

#[cfg(test)]
mod tests {
    use havn_types::Timestamp;

    use super::*;
    use crate::clock::utc;
    use crate::data::admin::Person;
    use crate::data::alerts::{RuleKind, Subject, Told};

    fn now() -> Timestamp {
        utc(2026, 12, 19, 15, 58, 0)
    }

    /// Two admins, and email, Slack and the webhook, all on.
    fn data() -> Snapshot {
        let mut data = Snapshot::empty(now());
        data.admin.people = ["Tóra S.", "Marin J."]
            .map(|name| Person {
                name: name.to_owned(),
                email: format!("{}@example.com", &name[..1]),
                last_active: now(),
            })
            .to_vec();
        data.alerts.list_channels();
        for channel in &mut data.alerts.channels[..3] {
            (channel.on, channel.target) = (true, "somewhere".to_owned());
        }
        data
    }

    fn alert(status: Status) -> Alert {
        Alert {
            id: 1,
            key: "app-down:shop".to_owned(),
            rule: RuleKind::AppDown,
            level: Level::Critical,
            subject: Subject::App("shop".to_owned()),
            title: String::new(),
            text: String::new(),
            since: now(),
            status,
            told: Vec::new(),
            flapped: 0,
            planned: false,
            escalated: false,
        }
    }

    fn to(channel: ChannelKind, person: Option<&str>) -> Addressee {
        let person = person.map(str::to_owned);
        Addressee { channel, person }
    }

    /// It is the middle of the night for Tóra, and Marin reads no chats.
    fn choice(person: &str) -> Choice {
        let tora = person == "Tóra S.";
        let notify = Notify {
            chat: tora,
            quiet: tora,
            ..Notify::default()
        };
        Choice { notify, hour: 3 }
    }

    fn these(people: &[&str]) -> Readers {
        Readers::These(people.iter().map(|it| (*it).to_owned()).collect())
    }

    #[test]
    fn choices_and_quiet_hours_decide_who_reads_what_and_when() {
        let mut data = data();
        let open = alert(Status::Open);
        let email = |person| to(ChannelKind::Email, Some(person));
        let (slack, webhook) = (to(ChannelKind::Slack, None), to(ChannelKind::Webhook, None));
        let everything = [email("Tóra S."), email("Marin J."), slack, webhook];
        assert_eq!(data.addressees(&open, choice), everything);
        let readers = |data: &Snapshot| {
            everything
                .each_ref()
                .map(|to| data.readers(&open, to, choice))
        };
        let program = these(&["Every admin"]);
        let marin = these(&["Marin J."]);
        assert_eq!(
            readers(&data),
            [
                Readers::Later,
                marin.clone(),
                Readers::Later,
                program.clone()
            ]
        );
        // Whoever is on call is told of what is critical at any hour.
        data.alerts.on_call = "Tóra S.".to_owned();
        let tora = these(&["Tóra S."]);
        assert_eq!(readers(&data), [tora.clone(), marin, tora, program]);

        let nobody = |_: &str| Choice {
            notify: Notify {
                email: false,
                chat: false,
                ..Notify::default()
            },
            hour: 12,
        };
        let told = data.addressees(&open, nobody);
        assert_eq!(told, [to(ChannelKind::Webhook, None)]);
        data.admin.people.clear();
        let told = data.addressees(&open, nobody);
        assert_eq!(told.len(), 2, "a chat is told for nobody in particular");
        assert_eq!(
            data.readers(&open, &told[0], nobody),
            these(&["Every admin"])
        );
    }

    #[test]
    fn what_may_pass_only_holds_a_message_back() {
        let mut data = data();
        let marin = to(ChannelKind::Email, Some("Marin J."));
        let awake = these(&["Marin J."]);
        let taken_on = alert(Status::Acknowledged {
            by: "Tóra S.".to_owned(),
            at: now(),
            until: None,
        });
        assert_eq!(data.readers(&taken_on, &marin, choice), Readers::Later);
        let over = alert(Status::Resolved {
            at: now(),
            how: String::new(),
        });
        assert_eq!(data.readers(&over, &marin, choice), Readers::Later);
        data.now = utc(2026, 12, 19, 16, 8, 0);
        assert_eq!(data.readers(&over, &marin, choice), awake);

        let open = alert(Status::Open);
        data.alerts.channels[0].on = false;
        assert_eq!(data.readers(&open, &marin, choice), Readers::Later);
        assert!(!data.addressees(&open, choice).contains(&marin));
        data.alerts.channels[0].on = true;
        assert_eq!(data.readers(&open, &marin, choice), awake);
    }

    #[test]
    fn that_it_is_over_is_for_those_who_were_told() {
        let mut data = data();
        let mut over = alert(Status::Resolved {
            at: now(),
            how: String::new(),
        });
        let told = |who: &str, how: ChannelKind, failure: &str| Told {
            at: now(),
            who: who.to_owned(),
            how: how.label().to_owned(),
            failure: failure.to_owned(),
        };
        over.told = vec![
            told("Tóra S.", ChannelKind::Email, "it did not answer"),
            told("Marin J.", ChannelKind::Email, ""),
            told("Tóra S.", ChannelKind::Slack, ""),
        ];
        // Off for the moment: it is told once the channel is on again.
        data.alerts.channels[1].on = false;
        assert_eq!(
            data.addressees(&over, choice),
            [
                to(ChannelKind::Email, Some("Marin J.")),
                to(ChannelKind::Slack, None)
            ]
        );
    }
}
