//! Writing moments in time the way the person asked for them.
//!
//! The server speaks UTC. Screens show the time zone chosen on the account
//! page; logs, charts, schedules and the audit log all go through here, so
//! they cannot disagree. Named zones come from the IANA time zone database,
//! compiled in, so nothing here reads a file.

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

const DAY_MS: i64 = 86_400_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Zone {
    /// The Faroe Islands: UTC in winter, UTC+1 in summer. The same as
    /// `Named(Atlantic/Faroe)`; kept because settings were saved with it.
    #[default]
    Faroe,
    Utc,
    /// What the browser reports: minutes east of UTC, right now. Fine for
    /// reading times, wrong for anything that must follow summer time.
    Browser(i32),
    /// A zone of the IANA time zone database, such as `Europe/Copenhagen`,
    /// with its summer time and its history.
    Named(TzName),
}

impl Zone {
    /// The zone with this IANA name, if the database Havn carries knows it.
    /// Case does not matter: `europe/copenhagen` is `Europe/Copenhagen`.
    pub fn named(name: &str) -> Option<Zone> {
        TzName::find(name).map(Zone::Named)
    }

    pub fn label(self) -> String {
        match self {
            Zone::Faroe => FAROE.to_owned(),
            Zone::Utc => "UTC".to_owned(),
            Zone::Named(name) => name.as_str().to_owned(),
            Zone::Browser(minutes) => {
                let sign = if minutes < 0 { '-' } else { '+' };
                format!(
                    "this browser (UTC{sign}{:02}:{:02})",
                    minutes.abs() / 60,
                    minutes.abs() % 60
                )
            }
        }
    }

    /// Minutes east of UTC at `at`.
    pub fn offset_minutes(self, at: Timestamp) -> i32 {
        match self {
            Zone::Utc => 0,
            Zone::Browser(minutes) => minutes,
            Zone::Faroe => TzName(FAROE).offset_minutes(at),
            Zone::Named(name) => name.offset_minutes(at),
        }
    }
}

const FAROE: &str = "Atlantic/Faroe";

/// The name of a zone in the IANA time zone database that Havn carries,
/// such as `Europe/Copenhagen`. Only names the database knows can be made,
/// so every `TzName` has offsets.
///
/// The database is compiled in (through `jiff`), so reading a zone needs
/// no files and works the same in the browser and on the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TzName(&'static str);

impl TzName {
    /// The zone called `name`, written as the database writes it.
    pub fn find(name: &str) -> Option<TzName> {
        jiff_tzdb::get(name.trim()).map(|(canonical, _)| TzName(canonical))
    }

    pub fn as_str(self) -> &'static str {
        self.0
    }

    /// Minutes east of UTC at `at`.
    fn offset_minutes(self, at: Timestamp) -> i32 {
        let (Ok(zone), Ok(at)) = (
            jiff::tz::db().get(self.0),
            jiff::Timestamp::from_millisecond(at.as_millis()),
        ) else {
            // Neither can fail for a name the database gave and a moment
            // within ten thousand years; UTC is the honest fallback.
            return 0;
        };
        zone.to_offset(at).seconds() / 60
    }
}

impl std::fmt::Display for TzName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl Serialize for TzName {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0)
    }
}

impl<'de> Deserialize<'de> for TzName {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        TzName::find(&name).ok_or_else(|| {
            serde::de::Error::custom(format!("{name} is not a time zone Havn knows"))
        })
    }
}

/// A date and time of day, as written on a calendar and a clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// 0 is Monday.
    pub weekday: u32,
}

/// Days since 1970-01-01 to a calendar date (the algorithm by Howard Hinnant).
fn date_of(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A calendar date to days since 1970-01-01.
fn days_of(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month_index = i64::from(if month > 2 { month - 3 } else { month + 9 });
    let day_of_year = (153 * month_index + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn civil_utc(millis: i64) -> Civil {
    let days = millis.div_euclid(DAY_MS);
    let in_day = millis.rem_euclid(DAY_MS) / 1_000;
    let (year, month, day) = date_of(days);
    Civil {
        year,
        month,
        day,
        hour: (in_day / 3_600) as u32,
        minute: (in_day % 3_600 / 60) as u32,
        second: (in_day % 60) as u32,
        // 1970-01-01 was a Thursday.
        weekday: (days + 3).rem_euclid(7) as u32,
    }
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// How a person wants times written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clock {
    pub zone: Zone,
    pub twelve_hour: bool,
}

impl Clock {
    pub fn civil(&self, at: Timestamp) -> Civil {
        civil_utc(at.as_millis() + i64::from(self.zone.offset_minutes(at)) * 60_000)
    }

    fn hours_minutes(&self, civil: Civil, seconds: bool) -> String {
        let seconds = if seconds {
            format!(":{:02}", civil.second)
        } else {
            String::new()
        };
        if self.twelve_hour {
            let half = if civil.hour < 12 { "am" } else { "pm" };
            let hour = match civil.hour % 12 {
                0 => 12,
                hour => hour,
            };
            format!("{hour}:{:02}{seconds} {half}", civil.minute)
        } else {
            format!("{:02}:{:02}{seconds}", civil.hour, civil.minute)
        }
    }

    /// `15:58`
    pub fn time(&self, at: Timestamp) -> String {
        self.hours_minutes(self.civil(at), false)
    }

    /// `15:58:12`
    pub fn time_s(&self, at: Timestamp) -> String {
        self.hours_minutes(self.civil(at), true)
    }

    /// `19 Dec`
    pub fn date(&self, at: Timestamp) -> String {
        let civil = self.civil(at);
        format!("{} {}", civil.day, MONTHS[(civil.month - 1) as usize])
    }

    /// `Sat 19 Dec, 15:58`
    pub fn stamp(&self, at: Timestamp) -> String {
        let civil = self.civil(at);
        format!(
            "{} {}, {}",
            WEEKDAYS[civil.weekday as usize],
            self.date(at),
            self.hours_minutes(civil, false)
        )
    }

    /// The time alone for today, the date and time for any other day.
    pub fn short(&self, now: Timestamp, at: Timestamp) -> String {
        let (today, then) = (self.civil(now), self.civil(at));
        if (today.year, today.month, today.day) == (then.year, then.month, then.day) {
            self.time(at)
        } else {
            format!("{}, {}", self.date(at), self.time(at))
        }
    }
}

/// How long ago `then` was: `just now`, `8 min ago`, `3 h ago`, `2 d ago`.
/// A moment in the future (clocks disagree) reads as `just now`.
pub fn ago(now: Timestamp, then: Timestamp) -> String {
    match now.duration_since(then).as_secs() {
        s if s < 60 => "just now".to_owned(),
        s if s < 3_600 => format!("{} min ago", s / 60),
        s if s < 86_400 => format!("{} h ago", s / 3_600),
        s => format!("{} d ago", s / 86_400),
    }
}

/// A length of time: `45 s`, `8 min`, `3 h 20 min`, `2 d 4 h`.
pub fn span(seconds: u64) -> String {
    match seconds {
        s if s < 60 => format!("{s} s"),
        s if s < 3_600 => format!("{} min", s / 60),
        s if s < 86_400 && s % 3_600 < 60 => format!("{} h", s / 3_600),
        s if s < 86_400 => format!("{} h {} min", s / 3_600, s % 3_600 / 60),
        s if s % 86_400 < 3_600 => format!("{} d", s / 86_400),
        s => format!("{} d {} h", s / 86_400, s % 86_400 / 3_600),
    }
}

/// `2026-12-19T15:58:12Z`: a moment as programs write it, for a file or an
/// answer that no person's zone goes with.
pub fn iso(at: Timestamp) -> String {
    let civil = civil_utc(at.as_millis());
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        civil.year, civil.month, civil.day, civil.hour, civil.minute, civil.second
    )
}

/// The moment a calendar date and time name, read as UTC.
pub fn utc(year: i64, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> Timestamp {
    let seconds = i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second);
    Timestamp::from_millis(days_of(year, month, day) * DAY_MS + seconds * 1_000)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const FAROE: Clock = Clock {
        zone: Zone::Faroe,
        twelve_hour: false,
    };

    #[test]
    fn a_winter_afternoon_in_the_faroes_is_utc() {
        let at = utc(2026, 12, 19, 15, 58, 12);
        assert_eq!(FAROE.time(at), "15:58");
        assert_eq!(FAROE.time_s(at), "15:58:12");
        assert_eq!(FAROE.stamp(at), "Sat 19 Dec, 15:58");
    }

    #[test]
    fn a_moment_for_programs_is_utc_and_sorts_as_text() {
        assert_eq!(iso(utc(2026, 7, 1, 9, 5, 0)), "2026-07-01T09:05:00Z");
    }

    #[test]
    fn summer_time_starts_and_ends_at_one_utc_on_the_last_sunday() {
        // 2026: 29 March and 25 October.
        assert_eq!(FAROE.time(utc(2026, 3, 29, 0, 59, 0)), "00:59");
        assert_eq!(FAROE.time(utc(2026, 3, 29, 1, 0, 0)), "02:00");
        assert_eq!(FAROE.time(utc(2026, 10, 25, 0, 59, 0)), "01:59");
        assert_eq!(FAROE.time(utc(2026, 10, 25, 1, 0, 0)), "01:00");
    }

    #[test]
    fn named_zones_come_from_the_database_with_their_summer_time() {
        let copenhagen = Zone::named("europe/copenhagen").unwrap();
        assert_eq!(copenhagen.label(), "Europe/Copenhagen");
        let clock = Clock {
            zone: copenhagen,
            twelve_hour: false,
        };
        assert_eq!(clock.time(utc(2026, 12, 19, 15, 58, 0)), "16:58");
        assert_eq!(clock.time(utc(2026, 7, 1, 12, 0, 0)), "14:00");
        let new_york = Zone::named("America/New_York").unwrap();
        assert_eq!(new_york.offset_minutes(utc(2026, 1, 15, 12, 0, 0)), -300);
        // The United States change on the second Sunday of March.
        assert_eq!(new_york.offset_minutes(utc(2026, 3, 8, 6, 59, 0)), -300);
        assert_eq!(new_york.offset_minutes(utc(2026, 3, 8, 7, 0, 0)), -240);
        let kolkata = Zone::named("Asia/Kolkata").unwrap();
        assert_eq!(kolkata.offset_minutes(utc(2026, 7, 1, 0, 0, 0)), 330);
        for unknown in ["", "Mars/Olympus_Mons", "Europe", "UTC+2"] {
            assert_eq!(Zone::named(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn the_faroes_agree_with_their_named_zone() {
        let named = Zone::named("Atlantic/Faroe").unwrap();
        for at in [
            utc(2026, 3, 29, 0, 59, 0),
            utc(2026, 3, 29, 1, 0, 0),
            utc(2026, 10, 25, 0, 59, 0),
            utc(2026, 10, 25, 1, 0, 0),
            utc(2030, 6, 1, 0, 0, 0),
        ] {
            assert_eq!(Zone::Faroe.offset_minutes(at), named.offset_minutes(at));
        }
    }

    #[test]
    fn a_named_zone_crosses_the_wire_by_its_name() {
        let zone = Zone::named("Pacific/Auckland").unwrap();
        let json = serde_json::to_string(&zone).unwrap();
        assert_eq!(json, r#"{"Named":"Pacific/Auckland"}"#);
        assert_eq!(serde_json::from_str::<Zone>(&json).unwrap(), zone);
        assert!(serde_json::from_str::<Zone>(r#"{"Named":"Atlantis/Capital"}"#).is_err());
    }

    #[test]
    fn a_zone_can_move_the_date() {
        let late = utc(2026, 12, 31, 23, 30, 0);
        let east = Clock {
            zone: Zone::Browser(60),
            twelve_hour: false,
        };
        assert_eq!(east.stamp(late), "Fri 1 Jan, 00:30");
        let west = Clock {
            zone: Zone::Browser(-210),
            twelve_hour: true,
        };
        assert_eq!(west.stamp(late), "Thu 31 Dec, 8:00 pm");
        assert_eq!(Zone::Browser(-210).label(), "this browser (UTC-03:30)");
    }

    #[test]
    fn twelve_hour_clock_has_no_zero() {
        let clock = Clock {
            zone: Zone::Utc,
            twelve_hour: true,
        };
        assert_eq!(clock.time(utc(2026, 1, 1, 0, 5, 0)), "12:05 am");
        assert_eq!(clock.time(utc(2026, 1, 1, 12, 5, 0)), "12:05 pm");
    }

    #[test]
    fn leap_days_and_dates_before_1970() {
        assert_eq!(Clock::default().date(utc(2028, 2, 29, 12, 0, 0)), "29 Feb");
        assert_eq!(civil_utc(-1).year, 1969);
        assert_eq!(civil_utc(-1).second, 59);
        for (y, m, d) in [(1969, 12, 31), (2000, 2, 29), (2026, 12, 19), (2100, 3, 1)] {
            assert_eq!(date_of(days_of(y, m, d)), (y, m, d));
        }
    }

    #[test]
    fn short_drops_the_date_only_for_today() {
        let now = utc(2026, 12, 19, 15, 58, 0);
        assert_eq!(FAROE.short(now, utc(2026, 12, 19, 9, 0, 0)), "09:00");
        assert_eq!(
            FAROE.short(now, utc(2026, 12, 18, 9, 0, 0)),
            "18 Dec, 09:00"
        );
    }

    #[test]
    fn ago_and_span_pick_readable_units() {
        let now = utc(2026, 12, 19, 15, 58, 0);
        let before = |seconds| now.minus(Duration::from_secs(seconds));
        assert_eq!(ago(now, before(5)), "just now");
        assert_eq!(ago(now, before(8 * 60)), "8 min ago");
        assert_eq!(ago(now, before(3 * 3_600)), "3 h ago");
        assert_eq!(ago(now, before(2 * 86_400)), "2 d ago");
        assert_eq!(ago(now, now.plus(Duration::from_secs(60))), "just now");
        assert_eq!(span(45), "45 s");
        assert_eq!(span(8 * 60 + 5), "8 min");
        assert_eq!(span(3 * 3_600), "3 h");
        assert_eq!(span(3 * 3_600 + 20 * 60), "3 h 20 min");
        assert_eq!(span(2 * 86_400), "2 d");
        assert_eq!(span(2 * 86_400 + 4 * 3_600), "2 d 4 h");
    }
}
