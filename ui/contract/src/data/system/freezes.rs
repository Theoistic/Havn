//! The windows in which nothing is deployed.

use std::time::Duration;

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

use super::Data;
use crate::clock::{self, Clock, Zone};
use crate::data::{Outcome, Receipt, Refusal, Why};

const DAY_NAMES: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// When a freeze window applies, in the installation's time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum When {
    /// Every week. Days count from 0, Monday. May run over the week's end,
    /// as Friday 16:00 to Monday 07:00 does.
    Weekly {
        from_day: u32,
        from_hour: u32,
        to_day: u32,
        to_hour: u32,
    },
    Once {
        from: Timestamp,
        until: Timestamp,
    },
}

const WEEK_MINUTES: i64 = 7 * 24 * 60;

fn minute_of_week(at: Timestamp, zone: Zone) -> i64 {
    let civil = Clock {
        zone,
        twelve_hour: false,
    }
    .civil(at);
    i64::from(civil.weekday) * 1_440 + i64::from(civil.hour) * 60 + i64::from(civil.minute)
}

impl When {
    fn weekly_bounds(&self) -> Option<(i64, i64)> {
        match self {
            When::Weekly {
                from_day,
                from_hour,
                to_day,
                to_hour,
            } => Some((
                i64::from(*from_day) * 1_440 + i64::from(*from_hour) * 60,
                i64::from(*to_day) * 1_440 + i64::from(*to_hour) * 60,
            )),
            When::Once { .. } => None,
        }
    }

    /// Whether deploys are frozen at `at`, weekly windows read in `zone`.
    pub fn covers(&self, at: Timestamp, zone: Zone) -> bool {
        match self {
            When::Once { from, until } => *from <= at && at < *until,
            When::Weekly { .. } => {
                let Some((start, end)) = self.weekly_bounds() else {
                    return false;
                };
                let minute = minute_of_week(at, zone);
                if start < end {
                    start <= minute && minute < end
                } else {
                    minute >= start || minute < end
                }
            }
        }
    }

    /// When the window that covers `at` ends.
    pub fn ends(&self, at: Timestamp, zone: Zone) -> Option<Timestamp> {
        if !self.covers(at, zone) {
            return None;
        }
        match self {
            When::Once { until, .. } => Some(*until),
            When::Weekly { .. } => {
                let (_, end) = self.weekly_bounds()?;
                let minutes = (end - minute_of_week(at, zone)).rem_euclid(WEEK_MINUTES);
                // Whole minutes from the start of the current one.
                let into_minute = at.as_millis().rem_euclid(60_000);
                Some(Timestamp::from_millis(
                    at.as_millis() - into_minute + minutes * 60_000,
                ))
            }
        }
    }

    /// What is wrong with the window, if anything.
    pub fn problem(&self, now: Timestamp) -> Option<String> {
        match self {
            When::Weekly {
                from_day,
                from_hour,
                to_day,
                to_hour,
            } => {
                if *from_day > 6 || *to_day > 6 || *from_hour > 23 || *to_hour > 23 {
                    Some(
                        "Pick a day of the week and an hour from 00 to 23 for both ends."
                            .to_owned(),
                    )
                } else if (from_day, from_hour) == (to_day, to_hour) {
                    Some("It starts and ends at the same moment, which would freeze never or always. Pick two different moments.".to_owned())
                } else {
                    None
                }
            }
            When::Once { from, until } => {
                if until <= from {
                    Some("It ends before it starts. Swap the two, or change one.".to_owned())
                } else if *until <= now {
                    Some("It is already over, so it would never apply.".to_owned())
                } else {
                    None
                }
            }
        }
    }

    /// Whether there is a moment both windows freeze.
    pub fn overlaps(&self, other: &When, zone: Zone) -> bool {
        match (self, other) {
            (When::Once { from, until }, When::Once { from: a, until: b }) => from < b && a < until,
            (When::Weekly { .. }, When::Weekly { .. }) => {
                // A week has few enough hours to try them all. Monday
                // 5 January 2026 starts a whole week in the installation's time.
                let monday = clock::utc(2026, 1, 5, 0, 0, 0);
                (0..7 * 24).any(|hour| {
                    let at = monday.plus(Duration::from_secs(hour * 3_600 + 60));
                    self.covers(at, zone) && other.covers(at, zone)
                })
            }
            (When::Once { from, until }, weekly) | (weekly, When::Once { from, until }) => {
                // Weekly windows begin and end on the hour, so an hour at a
                // time from the start, and the last minute, meets every
                // overlap. After a fortnight a weekly window has been met or
                // never will be.
                let hours = (until.duration_since(*from).as_secs() / 3_600).min(14 * 24);
                let last_minute = until.minus(Duration::from_secs(60));
                (0..=hours)
                    .map(|hour| from.plus(Duration::from_secs(hour * 3_600)))
                    .chain([last_minute])
                    .any(|at| *from <= at && at < *until && weekly.covers(at, zone))
            }
        }
    }

    /// `Every week, Friday 16:00 to Monday 07:00`, in the installation's
    /// time, `zone`.
    pub fn describe(&self, zone: Zone) -> String {
        let clock = Clock {
            zone,
            twelve_hour: false,
        };
        match self {
            When::Weekly {
                from_day,
                from_hour,
                to_day,
                to_hour,
            } => format!(
                "Every week, {} {from_hour:02}:00 to {} {to_hour:02}:00",
                day_name(*from_day),
                day_name(*to_day)
            ),
            When::Once { from, until } => {
                format!("Once, {} to {}", clock.stamp(*from), clock.stamp(*until))
            }
        }
    }

    /// The window as the audit log records it: weekly in the
    /// installation's time as typed, once in UTC, saying so.
    pub(super) fn audit_line(&self) -> String {
        match self {
            When::Weekly { .. } => self.describe(Zone::Utc),
            When::Once { .. } => format!("{} UTC", self.describe(Zone::Utc)),
        }
    }
}

pub fn day_name(day: u32) -> &'static str {
    DAY_NAMES.get(day as usize).copied().unwrap_or("?")
}

/// Reads `2026-12-24T16:00`, as a date-and-time field gives it, as a moment
/// in the installation's time, `zone`.
pub fn parse_moment(text: &str, zone: Zone) -> Option<Timestamp> {
    let (date, time) = text.trim().split_once('T')?;
    let mut date = date.split('-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (date.next()??, date.next()??, date.next()??);
    let mut time = time.split(':').map(|part| part.parse::<u32>().ok());
    let (hour, minute) = (time.next()??, time.next()??);
    let (month, day) = (u32::try_from(month).ok()?, u32::try_from(day).ok()?);
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
    {
        return None;
    }
    let as_utc = clock::utc(year, month, day, hour, minute, 0);
    // A day that does not exist, such as 31 February, comes back as another.
    let back = Clock {
        zone: Zone::Utc,
        twelve_hour: false,
    }
    .civil(as_utc);
    if (back.month, back.day) != (month, day) {
        return None;
    }
    // The offset that applies an offset's width before the moment read as
    // UTC is the one in force at the wall time, except in the hour a clock
    // change skips or repeats.
    let guess = i64::from(zone.offset_minutes(as_utc));
    let moment = Timestamp::from_millis(as_utc.as_millis() - guess * 60_000);
    let offset = i64::from(zone.offset_minutes(moment));
    Some(Timestamp::from_millis(as_utc.as_millis() - offset * 60_000))
}

/// The inverse of [`parse_moment`]: what a date-and-time field shows.
pub fn format_moment(at: Timestamp, zone: Zone) -> String {
    let civil = Clock {
        zone,
        twelve_hour: false,
    }
    .civil(at);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}",
        civil.year, civil.month, civil.day, civil.hour, civil.minute
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Freeze {
    pub id: u32,
    pub name: String,
    pub when: When,
}

/// What is wrong with the name of a freeze window, if anything. `own` is
/// the window being edited, whose name may stay.
pub fn freeze_name_problem(name: &str, own: Option<u32>, existing: &[Freeze]) -> Option<String> {
    if name.trim().is_empty() {
        Some("Give it a name people will recognise, such as Weekend.".to_owned())
    } else if name.chars().count() > 40 {
        Some("Keep the name to 40 characters.".to_owned())
    } else if existing
        .iter()
        .any(|freeze| Some(freeze.id) != own && freeze.name.eq_ignore_ascii_case(name.trim()))
    {
        Some(format!("There is already a window called {}.", name.trim()))
    } else {
        None
    }
}

impl Data {
    /// The freeze window that applies at `at`, if deploys are frozen then.
    /// The deploy screens ask this before they offer "Deploy anyway".
    pub fn frozen(&self, at: Timestamp) -> Option<&Freeze> {
        let zone = self.installation.zone;
        self.freezes
            .iter()
            .find(|freeze| freeze.when.covers(at, zone))
    }

    /// When the freeze that applies at `at` ends, with every overlapping
    /// window taken into account.
    pub fn frozen_until(&self, at: Timestamp) -> Option<Timestamp> {
        let zone = self.installation.zone;
        let mut until = self.frozen(at)?.when.ends(at, zone)?;
        // A window that is still on when another ends carries the freeze
        // on. Windows that together cover the whole week never end; a
        // fortnight's worth of them is enough to say so.
        for _ in 0..16 {
            let Some(later) = self
                .freezes
                .iter()
                .filter_map(|freeze| freeze.when.ends(until, zone))
                .max()
            else {
                break;
            };
            until = later;
        }
        Some(until)
    }

    /// Refuses to save a window that cannot be: under a name or at times
    /// that do not work, or in the place of one that is gone.
    pub fn check_freeze(
        &self,
        id: Option<u32>,
        name: &str,
        when: &When,
        now: Timestamp,
    ) -> Result<(), Refusal> {
        if id.is_some_and(|id| !self.freezes.iter().any(|freeze| freeze.id == id)) {
            return Refusal::err(
                Why::Missing,
                "That window was removed while you were changing it. Add it again if it is still wanted.",
            );
        }
        let problem = freeze_name_problem(name, id, &self.freezes).or_else(|| when.problem(now));
        match problem {
            Some(problem) => Refusal::err(Why::Invalid, problem),
            None => Ok(()),
        }
    }

    /// Adds `freeze`, or puts it in the place of the one with its id.
    pub fn put_freeze(&mut self, freeze: Freeze, now: Timestamp) -> Receipt {
        let name = &freeze.name;
        let note = match freeze.when.ends(now, self.installation.zone) {
            Some(until) => format!(
                "Saved {name}. It applies now: deploys are frozen until {}.",
                self.installation.clock().stamp(until)
            ),
            None => format!("Saved {name}."),
        };
        match self.freezes.iter_mut().find(|known| known.id == freeze.id) {
            Some(known) => *known = freeze,
            None => self.freezes.push(freeze),
        }
        Receipt::note(note)
    }

    pub fn remove_freeze(&mut self, id: u32, now: Timestamp) -> Outcome {
        let Some(position) = self.freezes.iter().position(|freeze| freeze.id == id) else {
            return Refusal::err(
                Why::Missing,
                "That window is already gone. Someone else may have removed it.",
            );
        };
        let Freeze { name, when, .. } = self.freezes.remove(position);
        let was_frozen = when.covers(now, self.installation.zone);
        Ok(Receipt::note(match (was_frozen, self.frozen(now)) {
            (true, None) => format!("Removed {name}. Deploys are allowed again from now."),
            (true, Some(other)) => format!(
                "Removed {name}. Deploys stay frozen: {} applies too.",
                other.name
            ),
            (false, _) => format!("Removed {name}."),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::super::Installation;
    use super::*;

    const SATURDAY: fn() -> Timestamp = || clock::utc(2026, 12, 19, 15, 58, 0);
    const WEEKEND: When = When::Weekly {
        from_day: 4,
        from_hour: 16,
        to_day: 0,
        to_hour: 7,
    };

    #[test]
    fn a_weekly_window_may_run_over_the_end_of_the_week() {
        assert!(WEEKEND.covers(SATURDAY(), Zone::Faroe));
        assert!(
            WEEKEND.covers(clock::utc(2026, 12, 18, 16, 0, 0), Zone::Faroe),
            "Friday 16:00 is in"
        );
        assert!(!WEEKEND.covers(clock::utc(2026, 12, 18, 15, 59, 0), Zone::Faroe));
        assert!(WEEKEND.covers(clock::utc(2026, 12, 21, 6, 59, 0), Zone::Faroe));
        assert!(
            !WEEKEND.covers(clock::utc(2026, 12, 21, 7, 0, 0), Zone::Faroe),
            "Monday 07:00 is out"
        );
        assert_eq!(
            WEEKEND.ends(SATURDAY(), Zone::Faroe),
            Some(clock::utc(2026, 12, 21, 7, 0, 0))
        );
        assert_eq!(
            WEEKEND.ends(clock::utc(2026, 12, 21, 7, 0, 0), Zone::Faroe),
            None
        );
        assert_eq!(
            WEEKEND.describe(Zone::Faroe),
            "Every week, Friday 16:00 to Monday 07:00"
        );
        assert_eq!(WEEKEND.problem(SATURDAY()), None);
    }

    #[test]
    fn weekly_windows_follow_summer_time() {
        // In July the Faroes are an hour ahead of UTC.
        assert!(
            WEEKEND.covers(clock::utc(2026, 7, 3, 15, 0, 0), Zone::Faroe),
            "Friday 16:00 local"
        );
        assert!(!WEEKEND.covers(clock::utc(2026, 7, 3, 14, 59, 0), Zone::Faroe));
    }

    #[test]
    fn windows_that_cannot_work_are_called_out() {
        let same = When::Weekly {
            from_day: 2,
            from_hour: 9,
            to_day: 2,
            to_hour: 9,
        };
        assert!(
            same.problem(SATURDAY())
                .is_some_and(|p| p.contains("same moment"))
        );
        let backwards = When::Once {
            from: clock::utc(2026, 12, 24, 16, 0, 0),
            until: clock::utc(2026, 12, 23, 16, 0, 0),
        };
        assert!(
            backwards
                .problem(SATURDAY())
                .is_some_and(|p| p.contains("ends before it starts"))
        );
        let over = When::Once {
            from: clock::utc(2026, 12, 1, 0, 0, 0),
            until: clock::utc(2026, 12, 2, 0, 0, 0),
        };
        assert!(
            over.problem(SATURDAY())
                .is_some_and(|p| p.contains("already over"))
        );
        let out_of_range = When::Weekly {
            from_day: 9,
            from_hour: 30,
            to_day: 0,
            to_hour: 0,
        };
        assert!(out_of_range.problem(SATURDAY()).is_some());
    }

    #[test]
    fn overlaps_are_found_between_every_kind_of_window() {
        let christmas = When::Once {
            from: clock::utc(2026, 12, 23, 16, 0, 0),
            until: clock::utc(2027, 1, 2, 7, 0, 0),
        };
        let wednesday = When::Once {
            from: clock::utc(2026, 12, 23, 8, 0, 0),
            until: clock::utc(2026, 12, 23, 12, 0, 0),
        };
        let tuesday = When::Weekly {
            from_day: 1,
            from_hour: 8,
            to_day: 1,
            to_hour: 12,
        };
        let friday_evening = When::Weekly {
            from_day: 4,
            from_hour: 18,
            to_day: 4,
            to_hour: 20,
        };
        assert!(
            WEEKEND.overlaps(&christmas, Zone::Faroe) && christmas.overlaps(&WEEKEND, Zone::Faroe)
        );
        assert!(!WEEKEND.overlaps(&wednesday, Zone::Faroe));
        assert!(
            !christmas.overlaps(&wednesday, Zone::Faroe),
            "they touch on the same day but not at the same time"
        );
        assert!(!WEEKEND.overlaps(&tuesday, Zone::Faroe));
        assert!(WEEKEND.overlaps(&friday_evening, Zone::Faroe));
        assert!(
            christmas.overlaps(&tuesday, Zone::Faroe),
            "ten days hold a Tuesday"
        );
    }

    #[test]
    fn moments_are_read_in_the_installations_time_and_written_back() {
        let copenhagen = Zone::named("Europe/Copenhagen").unwrap();
        assert_eq!(
            parse_moment("2026-12-24T16:00", copenhagen),
            Some(clock::utc(2026, 12, 24, 15, 0, 0)),
            "16:00 in Copenhagen in winter is 15:00 UTC"
        );
        assert_eq!(
            parse_moment("2026-07-01T16:00", copenhagen),
            Some(clock::utc(2026, 7, 1, 14, 0, 0))
        );
        let winter = parse_moment("2026-12-24T16:00", Zone::Faroe).unwrap();
        assert_eq!(winter, clock::utc(2026, 12, 24, 16, 0, 0));
        let summer = parse_moment("2026-07-01T16:00", Zone::Faroe).unwrap();
        assert_eq!(
            summer,
            clock::utc(2026, 7, 1, 15, 0, 0),
            "16:00 in the Faroes in July is 15:00 UTC"
        );
        assert_eq!(format_moment(summer, Zone::Faroe), "2026-07-01T16:00");
        for bad in [
            "",
            "tomorrow",
            "2026-02-31T10:00",
            "2026-13-01T10:00",
            "2026-12-24T24:00",
            "2026-12-24",
            "billing",
            "1066-01-01T00:00",
        ] {
            assert_eq!(parse_moment(bad, Zone::Faroe), None, "{bad}");
        }
    }

    #[test]
    fn a_freeze_lasts_until_the_last_overlapping_window_ends() {
        let mut data = Data {
            installation: Installation {
                zone: Zone::Faroe,
                ..Installation::default()
            },
            ..Data::default()
        };
        data.freezes.push(Freeze {
            id: 1,
            name: "Weekend".to_owned(),
            when: WEEKEND,
        });
        assert_eq!(
            data.frozen_until(SATURDAY()),
            Some(clock::utc(2026, 12, 21, 7, 0, 0))
        );
        data.freezes.push(Freeze {
            id: 2,
            name: "Monday morning".to_owned(),
            when: When::Weekly {
                from_day: 0,
                from_hour: 6,
                to_day: 0,
                to_hour: 12,
            },
        });
        assert_eq!(
            data.frozen_until(SATURDAY()),
            Some(clock::utc(2026, 12, 21, 12, 0, 0))
        );
        assert_eq!(data.frozen_until(clock::utc(2026, 12, 22, 9, 0, 0)), None);
    }
}
