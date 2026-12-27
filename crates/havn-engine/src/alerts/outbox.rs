//! Messages that are to be sent, until it is known that they arrived.
//!
//! A [`Letter`] says which alert, through which channel and, for an email,
//! to whom. It is kept with the state from the moment there is something
//! to tell, so a restart loses none. What it says and who reads it is
//! decided only when it is handed out, from the alert as it is then: a
//! message that was held up by quiet hours or a server that was down never
//! says what is no longer so.
//!
//! One message at a time goes through each channel, so that a mail server
//! or a chat that takes only so many at once refuses none of them. The
//! channels do not wait for each other.
//!
//! A letter whose answer never came (Havn stopped while it was on its way)
//! goes out again, under the same id. One that was answered is gone or
//! waits for its next try before the state is let go, so nothing is sent
//! twice.

use std::time::Duration;

use havn_types::Timestamp;
use havn_ui_contract::clock::Clock;
use havn_ui_contract::data::alerts::channels::ChannelKind;
use havn_ui_contract::data::alerts::telling::{Addressee, Choice, Readers, WAITS_SECS};
use havn_ui_contract::data::alerts::{Alert, Told};
use havn_ui_contract::data::system::Notify;
use serde::{Deserialize, Serialize};

use super::channels;
use super::messages::{self, Message, Occasion, Sender};
use crate::notify::{Delivery, Errand, Parcel};
use crate::world::{World, bring_back};

/// How long to wait before each new try. After the last one the daily
/// repeat of an open alert follows soon.
const TRY_AGAIN_SECS: [u64; 5] = [60, 600, 3_600, 4 * 3_600, 12 * 3_600];
/// How many entries an alert keeps about who was told, the newest.
const TOLD_KEPT: usize = 200;
/// Why somebody gets an email about an alert, said at its end.
const WHY: &str = "You get this because you are an admin of this Havn. Choose what you are told about, and when, on your account page:";

/// One message that is to be sent.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Letter {
    id: u64,
    /// When there was something to tell.
    written: Timestamp,
    alert: u32,
    #[serde(flatten)]
    to: Addressee,
    occasion: Occasion,
    /// How often it failed since the channel last worked.
    tries: usize,
    /// Not before this.
    due: Timestamp,
    /// Who it was handed out for, while its answer has not come.
    #[serde(skip)]
    on_its_way: Option<OnItsWay>,
}

#[derive(Clone, Debug)]
struct OnItsWay {
    since: Timestamp,
    to: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Outbox {
    last_id: u64,
    letters: Vec<Letter>,
}

impl Letter {
    /// Its next try is now, and what failed before no longer counts.
    fn begin_anew(&mut self) {
        (self.tries, self.due) = (0, self.written);
    }
}

impl Outbox {
    pub(super) fn clock_set_back(&mut self, now: Timestamp) {
        let letters = &mut self.letters;
        bring_back(letters.iter_mut().map(|letter| &mut letter.written), now);
        // A wait that began in the time taken back is not waited for again.
        bring_back(letters.iter_mut().map(|letter| &mut letter.due), now);
    }

    /// Whether the answer to a message is still to come.
    pub(crate) fn waits_for_an_answer(&self) -> bool {
        let mut letters = self.letters.iter();
        letters.any(|letter| letter.on_its_way.is_some())
    }

    /// `channel` works again, or goes somewhere else: what waits for another
    /// try goes now.
    pub(super) fn hurry(&mut self, channel: ChannelKind) {
        let letters = self.letters.iter_mut();
        letters
            .filter(|letter| letter.to.channel == channel)
            .for_each(Letter::begin_anew);
    }

    /// There is something to tell. It takes the place of a letter about the
    /// same alert that still waits, so nobody gets two at once.
    fn write(&mut self, alert: u32, to: Addressee, occasion: Occasion, now: Timestamp) {
        let mut letters = self.letters.iter_mut();
        if let Some(letter) = letters.find(|letter| letter.alert == alert && letter.to == to) {
            (letter.occasion, letter.written) = (occasion, now);
            letter.begin_anew();
            return;
        }
        self.last_id += 1;
        self.letters.push(Letter {
            id: self.last_id,
            written: now,
            alert,
            to,
            occasion,
            tries: 0,
            due: now,
            on_its_way: None,
        });
    }
}

/// Writes what `occasion` has to tell about the alert `id`.
pub(super) fn tell(world: &mut World, id: u32, occasion: Occasion) {
    let now = world.now();
    let Some(alert) = find(world, id) else {
        return;
    };
    let addressees = world.data.addressees(alert, |person| choice(world, person));
    let outbox = &mut world.insight.alerts.outbox;
    for to in addressees {
        outbox.write(id, to, occasion, now);
    }
}

fn find(world: &World, id: u32) -> Option<&Alert> {
    world.data.alerts.alerts.iter().find(|alert| alert.id == id)
}

/// Hands out what is due, one letter for each channel that has none on its
/// way, and lets go of those there is no use in keeping.
pub(super) fn hand_out(world: &mut World) {
    let now = world.now();
    let mut letters = std::mem::take(&mut world.insight.alerts.outbox.letters);
    letters.retain(|letter| {
        letter.on_its_way.is_some()
            || (now.duration_since(letter.written) < Duration::from_secs(WAITS_SECS)
                && find(world, letter.alert).is_some())
    });
    // Whoever has waited longest is first, and a new letter goes before one
    // that failed a moment ago.
    letters.sort_by_key(|letter| (letter.due, letter.id));
    for kind in ChannelKind::ALL {
        let of_kind = |letter: &&mut Letter| letter.to.channel == kind;
        if letters
            .iter_mut()
            .filter(of_kind)
            .any(|it| it.on_its_way.is_some())
        {
            continue;
        }
        let due = letters
            .iter_mut()
            .filter(of_kind)
            .filter(|it| it.due <= now);
        let mut ready = due.filter_map(|letter| Some((readers(world, letter)?, letter)));
        if let Some((to, letter)) = ready.next() {
            let parcel = pack(world, letter, &to);
            letter.on_its_way = Some(OnItsWay { since: now, to });
            world.insight.deliveries.push(Delivery {
                errand: Errand::Letter(letter.id),
                channel: kind,
                target: world.insight.alerts.channels.target(kind),
                parcel,
            });
        }
    }
    world.insight.alerts.outbox.letters = letters;
}

/// Who a letter is for right now, if it can go.
fn readers(world: &World, letter: &Letter) -> Option<Vec<String>> {
    let alert = find(world, letter.alert)?;
    let choice = |person: &str| choice(world, person);
    match world.data.readers(alert, &letter.to, choice) {
        Readers::These(people) => Some(people),
        Readers::Nobody | Readers::Later => None,
    }
}

/// How `person` reads times, and what they want to be told.
fn preferences(world: &World, person: &str) -> (Clock, Notify) {
    let account = world.identity.accounts.get(person);
    account.map_or_else(
        || (world.clock(), Notify::default()),
        |account| (account.clock, account.notify.clone()),
    )
}

fn choice(world: &World, person: &str) -> Choice {
    let (clock, notify) = preferences(world, person);
    let hour = clock.civil(world.now()).hour;
    Choice { notify, hour }
}

/// The letter as its channel takes it, or why it cannot be sent.
fn pack(world: &World, letter: &Letter, to: &[String]) -> Result<Parcel, String> {
    let alert = find(world, letter.alert).ok_or("the alert is gone")?;
    let sender = sender(world);
    let occasion = if alert.is_over() {
        Occasion::Resolved
    } else {
        letter.occasion
    };
    // The same for every try, so a receiver can tell a message it has, and
    // another one once there is something else to say.
    let id = format!(
        "{}.{}.{}",
        letter.written.as_millis(),
        letter.id,
        occasion.name()
    );
    let about = |clock| Message::about(alert, occasion, sender, clock, world.now());
    if let Some(person) = &letter.to.person {
        let account = channels::mail_account(world).ok_or("there is no email server")??;
        let address = world.data.admin.person(person).map(|it| it.email.clone());
        let to = address.into_iter().collect();
        let why = format!("{WHY} {}/account", sender.origin);
        let (clock, _) = preferences(world, person);
        let mail = about(clock).mail(to, id, &why, sender);
        return Ok(Parcel::Mail { account, mail });
    }
    let channel = letter.to.channel;
    let url = channels::address(world, channel)?;
    let body = if channel.is_chat() {
        about(world.clock()).for_chat(channel, sender)
    } else {
        messages::for_program(alert, occasion, &to.join(", "), &id, sender)
    };
    Ok(Parcel::Post { url, body })
}

pub(super) fn sender(world: &World) -> Sender<'_> {
    Sender {
        installation: &world.data.cluster.name,
        origin: &world.setting.origin,
    }
}

/// Records how a letter went, for everyone it was for: `failure` is why it
/// did not arrive, or empty. One that failed goes out again later, or at
/// once when its channel `is_current` no more: it goes elsewhere now.
pub(super) fn take_in(world: &mut World, id: u64, failure: &str, is_current: bool) {
    let now = world.now();
    let outbox = &mut world.insight.alerts.outbox;
    let Some(at) = outbox.letters.iter().position(|letter| letter.id == id) else {
        return;
    };
    let letter = &mut outbox.letters[at];
    let Some(sent) = letter.on_its_way.take() else {
        return;
    };
    let (alert, how) = (letter.alert, letter.to.channel.label());
    let wait = TRY_AGAIN_SECS.get(letter.tries);
    if failure.is_empty() || (is_current && wait.is_none()) {
        outbox.letters.remove(at);
    } else if let Some(wait) = wait.filter(|_| is_current) {
        letter.tries += 1;
        letter.due = now.plus(Duration::from_secs(*wait));
    } else {
        letter.begin_anew();
    }
    if let Some(alert) = world.data.alerts.get_mut(alert) {
        alert.told.extend(sent.to.into_iter().map(|who| Told {
            at: sent.since,
            who,
            how: how.to_owned(),
            failure: failure.to_owned(),
        }));
        let old = alert.told.len().saturating_sub(TOLD_KEPT);
        alert.told.drain(..old);
    }
}
