//! When a job runs: a schedule as cron writes it, read, said in words, and
//! asked for its next time.

use havn_types::Timestamp;
use serde::{Deserialize, Serialize};

use crate::clock::{Clock, Zone};

/// One of the five parts of a schedule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Part {
    /// The values it allows, in order.
    values: Vec<u8>,
    /// Written as `*`: every value.
    any: bool,
    /// Written as `*/n`.
    step: Option<u8>,
}

impl Part {
    fn allows(&self, value: u32) -> bool {
        self.values
            .iter()
            .any(|allowed| u32::from(*allowed) == value)
    }

    fn only(&self) -> Option<u8> {
        match self.values.as_slice() {
            [one] if !self.any => Some(*one),
            _ => None,
        }
    }
}

/// When a job runs, in the five parts cron uses: minute, hour, day of the
/// month, month, day of the week.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    minute: Part,
    hour: Part,
    day: Part,
    month: Part,
    /// 0 is Sunday, as cron counts.
    weekday: Part,
}

const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

fn parse_part(text: &str, what: &str, low: u8, high: u8, names: &[&str]) -> Result<Part, String> {
    // Cron lets 7 stand for Sunday as well as 0: the day a week ends with.
    let is_week = names.len() == 7;
    let number = |item: &str| -> Result<u8, String> {
        if let Some(index) = names
            .iter()
            .position(|name| name[..3].eq_ignore_ascii_case(item))
        {
            // Month names count from 1, weekday names from 0.
            return Ok(index as u8 + if names.len() == 12 { 1 } else { 0 });
        }
        let value: u32 = item
            .parse()
            .map_err(|_| format!("\"{item}\" is not a number, in the {what}."))?;
        if value < u32::from(low) || value > u32::from(high) && !(is_week && value == 7) {
            return Err(format!(
                "The {what} goes from {low} to {high}; {item} is outside that."
            ));
        }
        Ok(value as u8)
    };

    let mut values = Vec::new();
    for item in text.split(',') {
        if item.is_empty() {
            return Err(format!("There is a stray comma in the {what}."));
        }
        let (span, step) = match item.split_once('/') {
            Some((span, step)) => {
                let step: u32 = step
                    .parse()
                    .map_err(|_| format!("\"{step}\" is not a number, in the {what}."))?;
                if step == 0 {
                    return Err(format!("A step of 0 never moves, in the {what}."));
                }
                (span, step.min(255) as u8)
            }
            None => (item, 1),
        };
        let (from, to) = match span.split_once('-') {
            _ if span == "*" => (low, high),
            Some((from, to)) => match (number(from)?, number(to)?) {
                (from @ 1..=6, 0) if is_week => (from, 7),
                (7, to @ 0..=6) if is_week => (0, to),
                (from, to) if from > to => {
                    return Err(format!(
                        "A range runs upwards; {span} does not, in the {what}. Write it in two: {from}-{high},{low}-{to}."
                    ));
                }
                range => range,
            },
            // `5/15` means "from 5, every 15".
            None if item.contains('/') => match number(span)? {
                7 if is_week => (0, high),
                from => (from, high),
            },
            None => {
                let only = number(span)?;
                (only, only)
            }
        };
        values.extend((from..=to).step_by(usize::from(step)));
    }
    if is_week {
        values.iter_mut().for_each(|day| *day %= 7);
    }
    values.sort_unstable();
    values.dedup();
    let star_step = text
        .strip_prefix("*/")
        .and_then(|step| step.parse::<u8>().ok());
    Ok(Part {
        any: text == "*" || star_step == Some(1),
        step: star_step.filter(|step| *step > 1),
        values,
    })
}

impl Schedule {
    /// Reads a schedule as cron writes it. The error says, in words a
    /// person can act on, which part is wrong and why.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let text = match text {
            "" => {
                return Err(
                    "Say when it runs, such as 0 3 * * * for every night at 03:00.".to_owned(),
                );
            }
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            "@yearly" | "@annually" => "0 0 1 1 *",
            "@reboot" => {
                return Err(
                    "@reboot has no meaning here: every run starts in a fresh container. Give a time instead.".to_owned(),
                );
            }
            other => other,
        };
        let parts: Vec<&str> = text.split_whitespace().collect();
        match parts.len() {
            5 => {}
            6 => {
                return Err(
                    "Six parts would mean seconds, and Havn schedules by the minute. Use five: minute, hour, day of month, month, day of week."
                        .to_owned(),
                );
            }
            count => {
                return Err(format!(
                    "A schedule has five parts: minute, hour, day of month, month, day of week. This has {count}."
                ));
            }
        }
        let schedule = Self {
            minute: parse_part(parts[0], "minute", 0, 59, &[])?,
            hour: parse_part(parts[1], "hour", 0, 23, &[])?,
            day: parse_part(parts[2], "day of the month", 1, 31, &[])?,
            month: parse_part(parts[3], "month", 1, 12, &MONTHS)?,
            weekday: parse_part(parts[4], "day of the week", 0, 6, &WEEKDAYS)?,
        };
        // 31 February, 30 February, 31 April and the like.
        if schedule.weekday.any && !schedule.day.any {
            let longest = schedule
                .month
                .values
                .iter()
                .map(|month| days_in(*month))
                .max()
                .unwrap_or(31);
            if schedule.day.values.iter().all(|day| *day > longest) {
                return Err(
                    "That day never comes: none of the months named is that long. Pick a day that exists.".to_owned(),
                );
            }
        }
        Ok(schedule)
    }

    fn day_matches(&self, day: u32, cron_weekday: u32) -> bool {
        let (by_date, by_weekday) = (self.day.allows(day), self.weekday.allows(cron_weekday));
        match (self.day.any, self.weekday.any) {
            (true, true) => true,
            (true, false) => by_weekday,
            (false, true) => by_date,
            // Cron's rule when both are given: either is enough.
            (false, false) => by_date || by_weekday,
        }
    }

    /// The first run after `after`, with the schedule read in `zone`.
    /// `None` if nothing comes within five years.
    ///
    /// The search walks real time and asks what the clock on the wall shows,
    /// so on the night the clocks go back a time that comes twice runs
    /// twice, and on the night they go forward a time that is skipped does
    /// not run.
    pub fn next_after(&self, after: Timestamp, zone: Zone) -> Option<Timestamp> {
        const MINUTE: i64 = 60_000;
        let clock = Clock {
            zone,
            twelve_hour: false,
        };
        let horizon = after.as_millis() + 5 * 366 * 86_400_000;
        let mut at = after.as_millis().div_euclid(MINUTE) * MINUTE + MINUTE;
        while at < horizon {
            let civil = clock.civil(Timestamp::from_millis(at));
            let cron_weekday = (civil.weekday + 1) % 7;
            if !self.month.allows(civil.month) || !self.day_matches(civil.day, cron_weekday) {
                // On to the next midnight on the wall clock. Where the clocks
                // change it comes up to two hours early, so the last two
                // hours of a day go by the hour.
                let hours = 22_u32.saturating_sub(civil.hour).max(1);
                at += i64::from(hours * 60 - civil.minute) * MINUTE;
            } else if !self.hour.allows(civil.hour) {
                at += i64::from(60 - civil.minute) * MINUTE;
            } else if !self.minute.allows(civil.minute) {
                at += MINUTE;
            } else {
                return Some(Timestamp::from_millis(at));
            }
        }
        None
    }

    /// The shortest wait between two runs in the coming days, in minutes.
    pub fn shortest_gap_minutes(&self, from: Timestamp, zone: Zone) -> Option<u64> {
        let mut shortest: Option<u64> = None;
        let mut last = self.next_after(from, zone)?;
        for _ in 0..12 {
            let next = self.next_after(last, zone)?;
            let gap = ((next.as_millis() - last.as_millis()) / 60_000) as u64;
            shortest = Some(shortest.map_or(gap, |known| known.min(gap)));
            last = next;
        }
        shortest
    }

    /// The schedule in words: `Every day at 03:00`.
    pub fn words(&self) -> String {
        let time = match (self.hour.only(), self.minute.only()) {
            (Some(hour), Some(minute)) => Some(format!("{hour:02}:{minute:02}")),
            _ => None,
        };
        let every_day = self.day.any && self.month.any && self.weekday.any;

        if every_day && self.hour.any {
            if self.minute.any {
                return "Every minute".to_owned();
            }
            if let Some(step) = self.minute.step {
                return format!("Every {step} minutes");
            }
            if let Some(minute) = self.minute.only() {
                return match minute {
                    0 => "Every hour, on the hour".to_owned(),
                    1 => "Every hour, at 1 minute past".to_owned(),
                    minute => format!("Every hour, at {minute} minutes past"),
                };
            }
        }
        if every_day
            && self.minute.only() == Some(0)
            && let Some(step) = self.hour.step
        {
            return format!("Every {step} hours, on the hour");
        }
        if let Some(time) = &time {
            if every_day {
                return format!("Every day at {time}");
            }
            if self.day.any && self.month.any {
                return format!("{} at {time}", every_weekday(&self.weekday.values));
            }
            if self.weekday.any && self.month.any {
                return format!("On day {} of every month at {time}", list(&self.day.values));
            }
        }

        // Anything else: say each part.
        let hours = &self.hour.values;
        let hours_in_a_row = hours.len() > 2 && hours.windows(2).all(|pair| pair[1] == pair[0] + 1);
        let mut said = Vec::new();
        said.push(match (&time, self.minute.only()) {
            (Some(time), _) => format!("At {time}"),
            (None, Some(minute)) if hours_in_a_row => format!(
                "Every hour from {:02}:{minute:02} to {:02}:{minute:02}",
                hours[0],
                hours[hours.len() - 1]
            ),
            _ => format!(
                "At minute {} of {}",
                list(&self.minute.values),
                if self.hour.any {
                    "every hour".to_owned()
                } else {
                    format!("hour {}", list(&self.hour.values))
                }
            ),
        });
        let weekdays = weekdays(&self.weekday.values);
        match (self.day.any, self.weekday.any) {
            (true, true) => {}
            (false, true) => said.push(format!("on day {} of the month", list(&self.day.values))),
            (true, false) => said.push(format!("on {weekdays}")),
            (false, false) => {
                said.push(format!(
                    "on day {} of the month and also on {weekdays}",
                    list(&self.day.values)
                ));
            }
        }
        if !self.month.any {
            said.push(format!(
                "in {}",
                names(&self.month.values, |month| MONTHS[usize::from(month) - 1])
            ));
        }
        said.join(", ")
    }
}

const fn days_in(month: u8) -> u8 {
    match month {
        2 => 29,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// `1, 2, 3` as `1 to 3`; `1, 15` as `1 and 15`.
fn list(values: &[u8]) -> String {
    let run = values.len() > 2 && values.windows(2).all(|pair| pair[1] == pair[0] + 1);
    match values {
        [] => String::new(),
        [one] => one.to_string(),
        [first, .., last] if run => format!("{first} to {last}"),
        [first, second] => format!("{first} and {second}"),
        many => many
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(", "),
    }
}

/// `Monday to Friday`, `Saturday and Sunday`, `Monday, Wednesday and Friday`.
fn names(values: &[u8], name: impl Fn(u8) -> &'static str) -> String {
    let run = values.len() > 2 && values.windows(2).all(|pair| pair[1] == pair[0] + 1);
    match values {
        [] => String::new(),
        [one] => name(*one).to_owned(),
        [first, .., last] if run => format!("{} to {}", name(*first), name(*last)),
        [first, second] => format!("{} and {}", name(*first), name(*second)),
        [rest @ .., last] => {
            let rest: Vec<&str> = rest.iter().map(|value| name(*value)).collect();
            format!("{} and {}", rest.join(", "), name(*last))
        }
    }
}

/// `Friday to Sunday`: cron counts the week from Sunday, people end it there.
fn weekdays(values: &[u8]) -> String {
    let mut days: Vec<u8> = values.to_vec();
    days.iter_mut()
        .filter(|day| **day == 0)
        .for_each(|day| *day = 7);
    days.sort_unstable();
    names(&days, |day| WEEKDAYS[usize::from(day) % 7])
}

/// The days a job runs on, to start a sentence: `Every Monday`.
fn every_weekday(values: &[u8]) -> String {
    let said = weekdays(values);
    if values.len() > 1 {
        said
    } else {
        format!("Every {said}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::utc;

    fn words(cron: &str) -> String {
        Schedule::parse(cron)
            .map(|schedule| schedule.words())
            .unwrap_or_else(|problem| format!("ERROR {problem}"))
    }

    fn next(cron: &str, after: Timestamp, zone: Zone) -> Option<Timestamp> {
        Schedule::parse(cron).ok()?.next_after(after, zone)
    }

    #[test]
    fn common_schedules_read_as_a_person_would_say_them() {
        assert_eq!(words("* * * * *"), "Every minute");
        assert_eq!(words("*/15 * * * *"), "Every 15 minutes");
        assert_eq!(words("0 * * * *"), "Every hour, on the hour");
        assert_eq!(words("20 * * * *"), "Every hour, at 20 minutes past");
        assert_eq!(words("0 */6 * * *"), "Every 6 hours, on the hour");
        assert_eq!(words("0 3 * * *"), "Every day at 03:00");
        assert_eq!(words("30 2 * * 1"), "Every Monday at 02:30");
        assert_eq!(words("0 8 * * 1-5"), "Monday to Friday at 08:00");
        assert_eq!(words("0 8 * * mon-fri"), "Monday to Friday at 08:00");
        assert_eq!(words("0 9 * * 6,0"), "Saturday and Sunday at 09:00");
        assert_eq!(words("0 9 * * 7"), "Every Sunday at 09:00");
        for weekend in ["5-7", "fri-sun", "5-0"] {
            assert_eq!(
                words(&format!("0 9 * * {weekend}")),
                "Friday to Sunday at 09:00"
            );
        }
        for week in ["1-7", "0-7", "mon-sun", "0-6"] {
            assert_eq!(
                words(&format!("0 9 * * {week}")),
                "Monday to Sunday at 09:00"
            );
        }
        assert_eq!(words("0 9 * * 7-1"), "Monday and Sunday at 09:00");
        assert_eq!(words("0 9 * * 7-7"), "Every Sunday at 09:00");
        assert_eq!(words("0 6 1 * *"), "On day 1 of every month at 06:00");
        assert_eq!(words("@daily"), "Every day at 00:00");
    }

    #[test]
    fn unusual_schedules_still_say_every_part() {
        assert_eq!(
            words("0 8-17 * * 1-5"),
            "Every hour from 08:00 to 17:00, on Monday to Friday"
        );
        assert_eq!(words("15,45 9 * * *"), "At minute 15 and 45 of hour 9");
        assert_eq!(
            words("0 0 1 jan,jul *"),
            "At 00:00, on day 1 of the month, in January and July"
        );
        assert_eq!(
            words("0 0 13 * 5"),
            "At 00:00, on day 13 of the month and also on Friday"
        );
        assert_eq!(
            words("0 7 * * 1,3,5"),
            "Monday, Wednesday and Friday at 07:00"
        );
    }

    #[test]
    fn each_mistake_names_the_part_and_the_reason() {
        let problem = |cron: &str| Schedule::parse(cron).unwrap_err();
        assert!(problem("").contains("Say when it runs"));
        assert!(problem("0 3 * *").contains("This has 4"));
        assert!(problem("0 0 3 * * *").contains("seconds"));
        assert!(problem("61 * * * *").contains("minute goes from 0 to 59; 61"));
        assert!(problem("0 24 * * *").contains("hour goes from 0 to 23"));
        assert!(problem("0 0 0 * *").contains("day of the month goes from 1 to 31"));
        assert!(problem("0 0 * 13 *").contains("month goes from 1 to 12"));
        assert!(problem("0 0 * * 8").contains("day of the week goes from 0 to 6"));
        assert!(problem("*/0 * * * *").contains("step of 0"));
        assert!(problem("0 17-8 * * *").contains("runs upwards"));
        assert!(problem("0 0 * * sat-tue").contains("Write it in two: 6-6,0-2."));
        assert!(Schedule::parse("0 0 * * 6-6,0-2").is_ok());
        assert!(problem("0 3 * * noon").contains("not a number"));
        assert!(problem("1,,2 * * * *").contains("stray comma"));
        assert!(problem("0 0 31 2 *").contains("never comes"));
        assert!(problem("0 0 31 4,6 *").contains("never comes"));
        assert!(problem("@reboot").contains("fresh container"));
        assert!(
            Schedule::parse("0 0 29 2 *").is_ok(),
            "29 February does come"
        );
        assert!(
            Schedule::parse("0 0 31 * *").is_ok(),
            "some months have a 31st"
        );
    }

    #[test]
    fn the_next_run_is_found_in_the_zone_the_job_names() {
        // Saturday 19 December 2026, 15:58 UTC.
        let now = utc(2026, 12, 19, 15, 58, 0);
        assert_eq!(
            next("0 3 * * *", now, Zone::Utc),
            Some(utc(2026, 12, 20, 3, 0, 0))
        );
        assert_eq!(
            next("*/15 * * * *", now, Zone::Utc),
            Some(utc(2026, 12, 19, 16, 0, 0))
        );
        assert_eq!(
            next("58 15 * * *", now, Zone::Utc),
            Some(utc(2026, 12, 20, 15, 58, 0)),
            "never the minute it is"
        );
        assert_eq!(
            next("0 8 * * 1", now, Zone::Utc),
            Some(utc(2026, 12, 21, 8, 0, 0))
        );
        assert_eq!(
            next("0 0 1 * *", now, Zone::Utc),
            Some(utc(2027, 1, 1, 0, 0, 0))
        );
        assert_eq!(
            next("0 0 29 2 *", now, Zone::Utc),
            Some(utc(2028, 2, 29, 0, 0, 0))
        );
        // In summer the Faroes are an hour ahead of UTC.
        let summer = utc(2026, 7, 1, 12, 0, 0);
        assert_eq!(
            next("0 3 * * *", summer, Zone::Faroe),
            Some(utc(2026, 7, 2, 2, 0, 0))
        );
        // Two hours east: 03:00 there is 01:00 UTC.
        assert_eq!(
            next("0 3 * * *", now, Zone::Browser(120)),
            Some(utc(2026, 12, 20, 1, 0, 0))
        );
    }

    #[test]
    fn day_of_month_and_day_of_week_together_mean_either() {
        let now = utc(2026, 12, 19, 15, 58, 0);
        // The 13th or a Friday: the next Friday is the 25th.
        assert_eq!(
            next("0 0 13 * 5", now, Zone::Utc),
            Some(utc(2026, 12, 25, 0, 0, 0))
        );
    }

    #[test]
    fn the_nights_the_clocks_change() {
        // Clocks go forward on 29 March 2026 at 01:00 UTC: 01:30 never shows.
        let before = utc(2026, 3, 28, 12, 0, 0);
        assert_eq!(
            next("30 1 * * *", before, Zone::Faroe),
            Some(utc(2026, 3, 30, 0, 30, 0)),
            "skipped on the 29th, back the night after"
        );
        // Clocks go back on 25 October 2026 at 01:00 UTC: 01:30 shows twice.
        let before = utc(2026, 10, 24, 12, 0, 0);
        let first = next("30 1 * * *", before, Zone::Faroe).unwrap();
        let second = next("30 1 * * *", first, Zone::Faroe).unwrap();
        assert_eq!(first, utc(2026, 10, 25, 0, 30, 0));
        assert_eq!(
            second,
            utc(2026, 10, 25, 1, 30, 0),
            "the same wall-clock time, an hour later"
        );
    }

    #[test]
    fn no_midnight_is_passed_over_wherever_the_clocks_change() {
        const HALF_HOUR: i64 = 30 * 60_000;
        let (from, until) = (utc(2027, 1, 1, 0, 0, 0), utc(2028, 1, 1, 0, 0, 0));
        for name in [
            "Atlantic/Faroe",
            // They go forward at midnight: that day begins at 01:00.
            "Africa/Cairo",
            "America/Havana",
            // By half an hour, and by two hours.
            "Australia/Lord_Howe",
            "Antarctica/Troll",
        ] {
            let zone = Zone::named(name).unwrap();
            let clock = Clock {
                zone,
                twelve_hour: false,
            };
            let midnights: Vec<(Timestamp, u32)> = (from.as_millis()..until.as_millis())
                .step_by(HALF_HOUR as usize)
                .skip(1)
                .map(Timestamp::from_millis)
                .map(|at| (at, clock.civil(at)))
                .filter(|(_, civil)| (civil.hour, civil.minute) == (0, 0))
                .map(|(at, civil)| (at, (civil.weekday + 1) % 7))
                .collect();
            for day in 0..7 {
                let cron = format!("0 0 * * {day}");
                let expected = midnights.iter().filter(|(_, weekday)| *weekday == day);
                let mut at = from;
                for (midnight, _) in expected {
                    at = next(&cron, at, zone).unwrap();
                    assert_eq!(at, *midnight, "{cron} in {name}");
                }
            }
        }
    }

    #[test]
    fn the_shortest_gap_is_measured_not_guessed() {
        let now = utc(2026, 12, 19, 15, 58, 0);
        let gap = |cron: &str| {
            Schedule::parse(cron)
                .unwrap()
                .shortest_gap_minutes(now, Zone::Utc)
        };
        assert_eq!(gap("*/5 * * * *"), Some(5));
        assert_eq!(gap("0 3 * * *"), Some(24 * 60));
        assert_eq!(gap("0,10 * * * *"), Some(10));
    }
}
