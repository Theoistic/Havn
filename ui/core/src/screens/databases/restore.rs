//! Putting a database back to what it held: the moment that is asked for,
//! and the card that asks.

use havn_types::Timestamp;

use super::{Asking, Msg, State};
use crate::clock::{self, Clock};
use crate::data::databases::{Backup, Cmd, Database};
use crate::data::{Command, Snapshot};
use crate::format;
use crate::kit::{
    Block, Button, Card, Choice, Empty, Field, FieldKind, Notice, Text, Tone, facts, text,
};
use crate::ui::View;

/// What a database is put back to.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Goal {
    pub(super) to: Timestamp,
    /// The backup, where one is chosen and not a moment.
    backup: Option<u32>,
}

impl From<&Backup> for Goal {
    fn from(backup: &Backup) -> Self {
        Self {
            to: backup.at,
            backup: Some(backup.id),
        }
    }
}

impl Goal {
    pub(super) fn restore(self, name: String, over_live: bool) -> Cmd {
        Cmd::Restore {
            name,
            to: self.to,
            backup: self.backup,
            over_live,
        }
    }

    /// The backup of `database` that a restore starts from.
    fn base(self, database: &Database) -> Option<&Backup> {
        match self.backup {
            Some(id) => database.backups.iter().find(|backup| backup.id == id),
            None => database.base_for(self.to),
        }
    }
}

/// `2026-12-19T15:40` in the person's time zone, to the minute.
pub(super) fn moment_text(clock: Clock, at: Timestamp) -> String {
    let civil = clock.civil(at);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}",
        civil.year, civil.month, civil.day, civil.hour, civil.minute
    )
}

/// The moment a typed date and time names, read in the person's time zone.
fn parse_moment(typed: &str, clock: Clock) -> Result<Timestamp, String> {
    let wrong =
        || "Write it as 2026-12-19T15:40: year, month, day, then hour and minute.".to_owned();
    let typed = typed.trim();
    let (date, time) = typed.split_once(['T', ' ']).ok_or_else(wrong)?;
    let date: Vec<i64> = date
        .split('-')
        .map(|part| part.parse().map_err(|_| wrong()))
        .collect::<Result<_, _>>()?;
    let time: Vec<u32> = time
        .split(':')
        .map(|part| part.parse().map_err(|_| wrong()))
        .collect::<Result<_, _>>()?;
    let (&[year, month, day], &[hour, minute, ..]) = (date.as_slice(), time.as_slice()) else {
        return Err(wrong());
    };
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
    {
        return Err("There is no such date or time.".to_owned());
    }
    let as_utc = clock::utc(year, month as u32, day as u32, hour, minute, 0);
    let offset = i64::from(clock.zone.offset_minutes(as_utc)) * 60_000;
    let at = Timestamp::from_millis(as_utc.as_millis() - offset);
    // The 31st of a month with 30 days rolls over: that is not what was meant.
    if moment_text(clock, at) != format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}") {
        return Err("There is no such date or time.".to_owned());
    }
    Ok(at)
}

/// What to restore `database` to, or why what is chosen or typed will not do.
pub(super) fn goal(state: &State, database: &Database, data: &Snapshot) -> Result<Goal, String> {
    if data.capabilities.server {
        return database
            .backups
            .iter()
            .find(|b| {
                b.state.is_done()
                    && state
                        .selected_backup
                        .as_ref()
                        .is_some_and(|(name, id)| name == &database.name && *id == b.id)
            })
            .map(Goal::from)
            .ok_or_else(|| "Choose a completed backup.".to_owned());
    }
    let clock = data.session.clock;
    if state.moment.trim().is_empty() {
        return Err("Pick a moment first.".to_owned());
    }
    let at = parse_moment(&state.moment, clock)?;
    let Some(oldest) = database.oldest_restorable() else {
        return Err(format!(
            "{} has no finished backup to restore from.",
            database.name
        ));
    };
    if at < oldest {
        Err(format!(
            "That is before the oldest backup. The earliest moment is {}.",
            clock.stamp(oldest)
        ))
    } else if at > data.now {
        Err("That moment has not happened yet.".to_owned())
    } else {
        Ok(Goal {
            to: at,
            backup: None,
        })
    }
}

/// What becomes of the apps while a restore replaces the live data.
pub(super) fn meanwhile(apps: &[String], v: &View) -> String {
    let names = apps.join(" and ");
    let (one, many) = if v.data.capabilities.server {
        ("is stopped", "are stopped")
    } else {
        ("shows the maintenance page", "show the maintenance page")
    };
    match apps.len() {
        0 => "No app uses it, so nobody notices.".to_owned(),
        1 => format!("{names} {one} until it is done."),
        _ => format!("{names} {many} until it is done."),
    }
}

pub(super) fn restore(
    state: &State,
    database: &Database,
    block: &Option<String>,
    v: &View,
) -> Block {
    let Some(oldest) = database.oldest_restorable() else {
        return Card::new("Restore")
            .with(Empty::new(
                "Nothing to restore from",
                if v.data.databases.target.is_none() {
                    text("No backup target is set up, so no backup was ever taken. Set one on the databases page.")
                } else {
                    text("No backup has finished yet. The first one is taken when the database is created, and then every night.")
                },
            ))
            .into();
    };
    let goal = goal(state, database, v.data);
    let mut card = if v.data.capabilities.server {
        pick_backup(state, database, v)
    } else {
        pick_moment(state, database, oldest, goal.clone().err(), v)
    };
    if let Ok(goal) = &goal
        && let Some(base) = goal.base(database)
    {
        card = starts_from(card, database, base, v);
    }
    let card = card.with(
        Choice::new("Restore")
            .option(
                "As a copy beside it",
                !state.over_live,
                Msg::OverLive(false),
            )
            .option("Over the live data", state.over_live, Msg::OverLive(true)),
    );
    if state.over_live {
        over_live(card, database, &goal, block, v)
    } else {
        beside(card, database, &goal, v)
    }
    .into()
}

/// One of the finished backups, where there is no change log.
fn pick_backup(state: &State, database: &Database, v: &View) -> Card {
    let name = &database.name;
    let mut choices = Choice::new("Completed backups");
    for backup in database.backups.iter().filter(|b| b.state.is_done()) {
        let tested = match backup.tested {
            Some(true) => "test passed",
            Some(false) => "test failed",
            None => "untested",
        };
        choices = choices.option(
            format!(
                "#{} · {} · {} · {tested}",
                backup.id,
                v.clock().stamp(backup.at),
                format::bytes(backup.size)
            ),
            state
                .selected_backup
                .as_ref()
                .is_some_and(|(db, id)| db == name && *id == backup.id),
            Msg::SelectBackup(name.clone(), backup.id),
        );
    }
    Card::new("Restore from backup")
        .with(choices)
        .with(Text::new().muted("Changes made after the selected backup are excluded."))
}

/// Any moment back to `oldest`. `problem` is what is wrong with the one
/// that is typed.
fn pick_moment(
    state: &State,
    database: &Database,
    oldest: Timestamp,
    problem: Option<String>,
    v: &View,
) -> Card {
    let name = &database.name;
    // An empty field is not called out: nothing was typed yet.
    let problem = problem.filter(|_| !state.moment.trim().is_empty());
    Card::new("Restore to a moment")
        .aside(Text::new().muted(if database.kind.point_in_time() {
            format!("Any moment from {} until now", v.clock().stamp(oldest))
        } else {
            format!("The nightly snapshots since {}", v.clock().stamp(oldest))
        }))
        .with(
            Field::new("Moment", state.moment.clone(), |typed| {
                Msg::Moment(typed).into()
            })
            .kind(FieldKind::DateTime)
            .placeholder("2026-12-19T15:40")
            .help(format!("In {}. Or pick one below.", v.clock().zone.label()))
            .error(problem),
        )
        .with(vec![
            Button::new("5 minutes ago", Msg::Back { seconds: 300 }),
            Button::new("An hour ago", Msg::Back { seconds: 3_600 }),
            Button::new("This time yesterday", Msg::Back { seconds: 86_400 }),
            Button::new(
                "As far back as it goes",
                Msg::Earliest { name: name.clone() },
            ),
        ])
}

/// Adds the backup a restore starts from, and what is known against it.
fn starts_from(card: Card, database: &Database, base: &Backup, v: &View) -> Card {
    let starts = format!("the backup of {}", v.clock().stamp(base.at));
    let card = card.with(facts([(
        "Starts from",
        if v.data.capabilities.server {
            text(starts)
        } else if database.kind.point_in_time() {
            text(format!("{starts}, then every change up to the moment."))
        } else {
            text(format!(
                "{starts}. Redis keeps no changes in between, so that snapshot is what you get."
            ))
        },
    )]));
    let card = match &base.version {
        Some(version) => card.with(facts([(
            "Taken on",
            text(format!(
                "{version}. A copy runs that version again; over the live data it is loaded into {}.",
                database.version
            )),
        )])),
        None => card,
    };
    if base.tested != Some(false) {
        return card;
    }
    let next = database
        .backups
        .iter()
        .filter(|backup| backup.state.is_done() && backup.at > base.at)
        .map(|backup| backup.at)
        .min();
    card.with(Notice::new(
        Tone::Bad,
        Text::new()
            .toned(Tone::Bad, "That backup failed its restore test. ")
            .and(match next {
                _ if v.data.capabilities.server => {
                    "A restore from it will most likely break off. Choose another one if you can.".to_owned()
                }
                Some(next) => format!(
                    "A restore from it will most likely break off. Pick a moment before {} or after {}.",
                    v.clock().stamp(base.at),
                    v.clock().stamp(next)
                ),
                None => "A restore from it will most likely break off.".to_owned(),
            }),
    ))
}

fn over_live(
    card: Card,
    database: &Database,
    goal: &Result<Goal, String>,
    block: &Option<String>,
    v: &View,
) -> Card {
    let name = &database.name;
    let apps = v.data.still_there(&database.apps);
    card.with(facts([
        (
            "Replaced",
            Text::new()
                .toned(Tone::Warn, format!("Everything in {name}. "))
                .and("What was written since is gone from it."),
        ),
        (
            "First",
            text("A safety backup of what is there now, so this can be taken back."),
        ),
        ("Meanwhile", text(meanwhile(&apps, v))),
    ]))
    .with(vec![
        Button::new(
            "Restore over the live data",
            Msg::Ask {
                name: name.clone(),
                what: Asking::RestoreOver(goal.clone().unwrap_or_default()),
            },
        )
        .danger()
        .blocked_by(block.clone())
        .blocked_by(goal.clone().err()),
    ])
}

fn beside(card: Card, database: &Database, goal: &Result<Goal, String>, v: &View) -> Card {
    let name = &database.name;
    let busy = database.free_to_restore(v.data, false).err();
    let sending = v.sending(
        |command| matches!(command, Command::Databases(Cmd::Restore { name: n, .. }) if n == name),
    );
    card.with(facts([
        ("Made", text(format!("A new database beside {name}, holding what it held then."))),
        ("Untouched", text(format!("{name} itself, and the apps using it."))),
        ("Then", text("Look at the copy, take what you need, or point the app at it. Delete it when done.")),
    ]))
    .with(vec![
        Button::send("Restore as a copy", Msg::RestoreCopy { name: name.clone() })
            .primary()
            .busy_if(sending)
            .blocked_by(busy.map(|refusal| refusal.message))
            .blocked_by(goal.clone().err()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::Zone;

    const FAROE: Clock = Clock {
        zone: Zone::Faroe,
        twelve_hour: false,
    };

    #[test]
    fn a_typed_moment_is_read_in_the_persons_zone_and_comes_back_the_same() {
        let winter = parse_moment("2026-12-19T15:40", FAROE).unwrap_or_default();
        assert_eq!(winter, clock::utc(2026, 12, 19, 15, 40, 0));
        assert_eq!(moment_text(FAROE, winter), "2026-12-19T15:40");
        // Summer time in the Faroes is an hour ahead of UTC.
        let summer = parse_moment("2026-07-01 12:00", FAROE).unwrap_or_default();
        assert_eq!(summer, clock::utc(2026, 7, 1, 11, 0, 0));
    }

    #[test]
    fn nonsense_and_dates_that_do_not_exist_are_refused_in_words() {
        for typed in [
            "",
            "billing",
            "2026-12-19",
            "2026-13-01T10:00",
            "2026-02-31T10:00",
            "2026-12-19T25:00",
            "x-y-zTa:b",
        ] {
            assert!(parse_moment(typed, FAROE).is_err(), "{typed}");
        }
    }
}
