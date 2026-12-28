//! Wall-clock schedules for scheduled artifacts: parsing, next-run calculation and time zones.

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use icarus_core::TaskSchedule;
use icarus_plugin_api::JsonSchema;
use serde::{Deserialize, Serialize};

/// The LLM-friendly shape of a repeat rule: the model names the kind and the fields it needs.
#[derive(Clone, Debug, Deserialize, JsonSchema, Serialize)]
pub struct ScheduleSpec {
    /// `once`, `daily`, `weekly` or `cron`.
    pub kind: String,
    /// Local time `HH:MM` for `once`, `daily` and `weekly`.
    #[serde(default)]
    pub time: Option<String>,
    /// Local date `YYYY-MM-DD` for `once`.
    #[serde(default)]
    pub date: Option<String>,
    /// Weekdays 0-6 (Sunday is 0) for `weekly`.
    #[serde(default)]
    pub weekdays: Vec<u8>,
    /// Five-field cron expression (`minute hour day month weekday`) for `cron`; macros such as
    /// `@daily` and `@weekly` are accepted too.
    #[serde(default)]
    pub expr: Option<String>,
}

impl ScheduleSpec {
    pub fn into_schedule(self) -> Result<TaskSchedule, String> {
        let raw = match self.kind.trim().to_lowercase().as_str() {
            "once" => TaskSchedule::Once {
                date: self.date.unwrap_or_default(),
                time: self.time.unwrap_or_default(),
            },
            "daily" => TaskSchedule::Daily {
                time: self.time.unwrap_or_default(),
            },
            "weekly" => TaskSchedule::Weekly {
                time: self.time.unwrap_or_default(),
                weekdays: self.weekdays,
            },
            "cron" => TaskSchedule::Cron {
                expr: self.expr.unwrap_or_default(),
            },
            other => return Err(format!("unknown schedule kind `{other}`")),
        };
        normalize_schedule(&raw)
    }
}

const CRON_MACROS: &[(&str, &str)] = &[
    ("@hourly", "0 * * * *"),
    ("@daily", "0 0 * * *"),
    ("@midnight", "0 0 * * *"),
    ("@weekly", "0 0 * * 0"),
    ("@monthly", "0 0 1 * *"),
    ("@yearly", "0 0 1 1 *"),
    ("@annually", "0 0 1 1 *"),
];

const MONTH_NAMES: &[&str] = &[
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];
const WEEKDAY_NAMES: &[&str] = &[
    "sunday",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CronKind {
    Minute,
    Hour,
    DayOfMonth,
    Month,
    DayOfWeek,
}

impl CronKind {
    fn bounds(self) -> (u32, u32) {
        match self {
            Self::Minute => (0, 59),
            Self::Hour => (0, 23),
            Self::DayOfMonth => (1, 31),
            Self::Month => (1, 12),
            Self::DayOfWeek => (0, 7),
        }
    }

    fn names(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Month => Some(MONTH_NAMES),
            Self::DayOfWeek => Some(WEEKDAY_NAMES),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronFields {
    pub minutes: Vec<u32>,
    pub hours: Vec<u32>,
    pub days_of_month: Vec<u32>,
    pub months: Vec<u32>,
    pub days_of_week: Vec<u32>,
    pub day_of_month_set: bool,
    pub day_of_week_set: bool,
}

fn cron_atom(token: &str, kind: CronKind) -> Option<u32> {
    let lower = token.trim().to_lowercase();
    if lower.is_empty() {
        return None;
    }
    if let Some(names) = kind.names()
        && lower.chars().all(|c| c.is_ascii_alphabetic())
        && let Some(index) = names
            .iter()
            .position(|name| lower == *name || (lower.len() == 3 && name.starts_with(&lower)))
    {
        return Some(if kind == CronKind::Month {
            index as u32 + 1
        } else {
            index as u32
        });
    }
    if !lower.chars().all(|c| c.is_ascii_digit()) || lower.len() > 2 {
        return None;
    }
    lower.parse().ok()
}

fn parse_cron_piece(piece: &str, kind: CronKind) -> Option<Vec<u32>> {
    let (min, max) = kind.bounds();
    let mut split = piece.split('/');
    let range_raw = split.next()?.trim();
    let step_raw = split.next().map(str::trim);
    if split.next().is_some() {
        return None;
    }
    let step = match step_raw {
        Some(raw) => {
            if raw.is_empty() || !raw.chars().all(|c| c.is_ascii_digit()) || raw.len() > 2 {
                return None;
            }
            let value: u32 = raw.parse().ok()?;
            if value == 0 {
                return None;
            }
            value
        }
        None => 1,
    };
    let (from, to) = if range_raw == "*" {
        (min, max)
    } else if let Some((left, right)) = range_raw.split_once('-') {
        (cron_atom(left, kind)?, cron_atom(right, kind)?)
    } else {
        let start = cron_atom(range_raw, kind)?;
        if step_raw.is_some() {
            (start, max)
        } else {
            (start, start)
        }
    };
    if from < min || from > max || to < min || to > max || from > to {
        return None;
    }
    let mut values = Vec::new();
    let mut value = from;
    while value <= to {
        values.push(if kind == CronKind::DayOfWeek && value == 7 {
            0
        } else {
            value
        });
        value += step;
    }
    Some(values)
}

fn parse_cron_field(field: &str, kind: CronKind) -> Option<Vec<u32>> {
    let mut values = Vec::new();
    for piece in field.split(',') {
        for value in parse_cron_piece(piece.trim(), kind)? {
            if !values.contains(&value) {
                values.push(value);
            }
        }
    }
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    Some(values)
}

/// Parse a five-field cron expression, plus the usual macros. `None` means the expression is
/// malformed; a valid but never-firing expression (February 31) is caught by [`next_run_after`].
pub fn parse_cron(expr: &str) -> Option<CronFields> {
    let source = expr.trim().to_lowercase();
    let source = source.split_whitespace().collect::<Vec<_>>().join(" ");
    if source.is_empty() {
        return None;
    }
    let expanded = CRON_MACROS
        .iter()
        .find(|(name, _)| *name == source)
        .map(|(_, value)| (*value).to_owned())
        .unwrap_or(source);
    let fields: Vec<&str> = expanded.split(' ').collect();
    if fields.len() != 5 {
        return None;
    }
    let minutes = parse_cron_field(fields[0], CronKind::Minute)?;
    let hours = parse_cron_field(fields[1], CronKind::Hour)?;
    let days_of_month = parse_cron_field(fields[2], CronKind::DayOfMonth)?;
    let months = parse_cron_field(fields[3], CronKind::Month)?;
    let days_of_week = parse_cron_field(fields[4], CronKind::DayOfWeek)?;
    Some(CronFields {
        minutes,
        hours,
        days_of_month,
        months,
        days_of_week,
        day_of_month_set: !fields[2].starts_with('*'),
        day_of_week_set: !fields[4].starts_with('*'),
    })
}

fn parse_time(value: &str) -> Option<(u32, u32)> {
    let value = value.trim();
    let bytes = value.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return None;
    }
    if !bytes[..2].iter().all(u8::is_ascii_digit) || !bytes[3..].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let hour = value[..2].parse::<u32>().ok()?;
    let minute = value[3..].parse::<u32>().ok()?;
    (hour < 24 && minute < 60).then_some((hour, minute))
}

fn parse_date(value: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d").ok()
}

/// Check and normalize a rule into the shape stored in the database and sent to the panel.
pub fn normalize_schedule(schedule: &TaskSchedule) -> Result<TaskSchedule, String> {
    match schedule {
        TaskSchedule::Once { date, time } => {
            let date = parse_date(date)
                .ok_or_else(|| "date must be a real day in YYYY-MM-DD".to_owned())?;
            let (hour, minute) =
                parse_time(time).ok_or_else(|| "time must be in 24-hour HH:MM".to_owned())?;
            Ok(TaskSchedule::Once {
                date: date.format("%Y-%m-%d").to_string(),
                time: format!("{hour:02}:{minute:02}"),
            })
        }
        TaskSchedule::Daily { time } => {
            let (hour, minute) =
                parse_time(time).ok_or_else(|| "time must be in 24-hour HH:MM".to_owned())?;
            Ok(TaskSchedule::Daily {
                time: format!("{hour:02}:{minute:02}"),
            })
        }
        TaskSchedule::Weekly { time, weekdays } => {
            let (hour, minute) =
                parse_time(time).ok_or_else(|| "time must be in 24-hour HH:MM".to_owned())?;
            let mut days: Vec<u8> = weekdays.iter().copied().filter(|day| *day <= 6).collect();
            days.sort_unstable();
            days.dedup();
            if days.is_empty() {
                return Err("choose at least one weekday".to_owned());
            }
            Ok(TaskSchedule::Weekly {
                time: format!("{hour:02}:{minute:02}"),
                weekdays: days,
            })
        }
        TaskSchedule::Cron { expr } => {
            let source = expr.trim().to_lowercase();
            let normalized = source.split_whitespace().collect::<Vec<_>>().join(" ");
            if parse_cron(&normalized).is_none() {
                return Err(
                    "the cron expression needs five fields: minute hour day month weekday"
                        .to_owned(),
                );
            }
            Ok(TaskSchedule::Cron { expr: normalized })
        }
    }
}

/// A valid IANA time zone, or the installation's `TZ`, or UTC.
pub fn timezone(name: &str) -> Result<Tz, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("choose a time zone".to_owned());
    }
    name.parse::<Tz>()
        .map_err(|_| format!("unknown time zone `{name}`"))
}

pub fn environment_timezone() -> Tz {
    std::env::var("TZ")
        .ok()
        .and_then(|name| name.trim().parse::<Tz>().ok())
        .unwrap_or(chrono_tz::UTC)
}

fn wall_to_utc(tz: Tz, date: NaiveDate, hour: u32, minute: u32) -> DateTime<Utc> {
    let Some(time) = NaiveTime::from_hms_opt(hour, minute, 0) else {
        return Utc::now();
    };
    let mut naive: NaiveDateTime = date.and_time(time);
    for _ in 0..12 {
        match tz.from_local_datetime(&naive) {
            chrono::LocalResult::Single(local) => return local.with_timezone(&Utc),
            chrono::LocalResult::Ambiguous(first, second) => {
                return first.min(second).with_timezone(&Utc);
            }
            chrono::LocalResult::None => {
                // The wall clock fell into a DST gap: move to the next valid local minute.
                naive += Duration::minutes(15);
            }
        }
    }
    naive.and_utc()
}

fn cron_day_matches(fields: &CronFields, date: NaiveDate) -> bool {
    if !fields.months.contains(&date.month()) {
        return false;
    }
    let by_month_day = fields.days_of_month.contains(&date.day());
    let by_weekday = fields
        .days_of_week
        .contains(&date.weekday().num_days_from_sunday());
    if fields.day_of_month_set && fields.day_of_week_set {
        by_month_day || by_weekday
    } else if fields.day_of_month_set {
        by_month_day
    } else if fields.day_of_week_set {
        by_weekday
    } else {
        true
    }
}

/// The next run strictly after `after`, in the task's zone. `None` means no future run exists.
pub fn next_run_after(
    schedule: &TaskSchedule,
    after: DateTime<Utc>,
    tz: Tz,
) -> Option<DateTime<Utc>> {
    let after_ms = after.timestamp_millis();
    if let TaskSchedule::Cron { expr } = schedule {
        let fields = parse_cron(expr)?;
        let local_today = after.with_timezone(&tz).date_naive();
        for shift in 0..=(366 * 8 + 1) {
            let date = local_today + Duration::days(shift);
            if !cron_day_matches(&fields, date) {
                continue;
            }
            for hour in &fields.hours {
                for minute in &fields.minutes {
                    let instant = wall_to_utc(tz, date, *hour, *minute);
                    if instant.timestamp_millis() > after_ms {
                        return Some(instant);
                    }
                }
            }
        }
        return None;
    }
    let (hour, minute) = match schedule {
        TaskSchedule::Once { time, .. }
        | TaskSchedule::Daily { time }
        | TaskSchedule::Weekly { time, .. } => {
            let (hour, minute) = parse_time(time)?;
            (hour, minute)
        }
        TaskSchedule::Cron { .. } => unreachable!(),
    };
    if let TaskSchedule::Once { date, .. } = schedule {
        let date = parse_date(date)?;
        let instant = wall_to_utc(tz, date, hour, minute);
        return (instant.timestamp_millis() > after_ms).then_some(instant);
    }
    let local_today = after.with_timezone(&tz).date_naive();
    let weekdays = match schedule {
        TaskSchedule::Weekly { weekdays, .. } => Some(weekdays.as_slice()),
        _ => None,
    };
    let horizon = if weekdays.is_some() { 14 } else { 2 };
    for shift in 0..=horizon {
        let date = local_today + Duration::days(shift);
        if let Some(days) = weekdays
            && !days.contains(&(date.weekday().num_days_from_sunday() as u8))
        {
            continue;
        }
        let instant = wall_to_utc(tz, date, hour, minute);
        if instant.timestamp_millis() > after_ms {
            return Some(instant);
        }
    }
    None
}

/// Validate a rule and compute its first run after `now`.
pub fn first_run(
    schedule: &TaskSchedule,
    now: DateTime<Utc>,
    timezone_name: &str,
) -> Result<(TaskSchedule, Tz, DateTime<Utc>), String> {
    let normalized = normalize_schedule(schedule)?;
    let tz = timezone(timezone_name)?;
    let next = next_run_after(&normalized, now, tz)
        .ok_or_else(|| "this schedule has no upcoming run".to_owned())?;
    Ok((normalized, tz, next))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono_tz::Europe::{Berlin, Dublin};

    fn utc(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn daily_keeps_the_wall_clock_across_spring_and_autumn() {
        let spring = next_run_after(
            &TaskSchedule::Daily {
                time: "08:00".to_owned(),
            },
            utc("2026-03-28T09:00:00Z"),
            Dublin,
        )
        .unwrap();
        assert_eq!(spring.to_rfc3339(), "2026-03-29T07:00:00+00:00");

        let autumn = next_run_after(
            &TaskSchedule::Daily {
                time: "08:00".to_owned(),
            },
            utc("2026-10-24T07:00:00Z"),
            Dublin,
        )
        .unwrap();
        assert_eq!(autumn.to_rfc3339(), "2026-10-25T08:00:00+00:00");
    }

    #[test]
    fn berlin_dst_days_have_23_and_25_hours() {
        let spring = next_run_after(
            &TaskSchedule::Daily {
                time: "03:30".to_owned(),
            },
            utc("2026-03-27T03:00:00Z"),
            Berlin,
        )
        .unwrap();
        let autumn = next_run_after(
            &TaskSchedule::Daily {
                time: "03:30".to_owned(),
            },
            utc("2026-10-23T02:00:00Z"),
            Berlin,
        )
        .unwrap();
        let spring_next = next_run_after(
            &TaskSchedule::Daily {
                time: "03:30".to_owned(),
            },
            spring,
            Berlin,
        )
        .unwrap();
        let autumn_next = next_run_after(
            &TaskSchedule::Daily {
                time: "03:30".to_owned(),
            },
            autumn,
            Berlin,
        )
        .unwrap();
        assert_eq!((spring_next - spring).num_hours(), 23);
        assert_eq!((autumn_next - autumn).num_hours(), 25);
    }

    #[test]
    fn weekly_and_once_rules_respect_the_calendar() {
        let weekly = next_run_after(
            &TaskSchedule::Weekly {
                time: "09:00".to_owned(),
                weekdays: vec![1],
            },
            utc("2026-03-27T12:00:00Z"),
            Dublin,
        )
        .unwrap();
        assert_eq!(weekly.to_rfc3339(), "2026-03-30T08:00:00+00:00");

        assert!(
            next_run_after(
                &TaskSchedule::Once {
                    date: "2020-01-01".to_owned(),
                    time: "09:00".to_owned(),
                },
                utc("2026-11-08T23:00:00Z"),
                Dublin,
            )
            .is_none()
        );
        let once = next_run_after(
            &TaskSchedule::Once {
                date: "2028-02-29".to_owned(),
                time: "10:00".to_owned(),
            },
            utc("2028-01-01T00:00:00Z"),
            Dublin,
        )
        .unwrap();
        assert_eq!(once.to_rfc3339(), "2028-02-29T10:00:00+00:00");
    }

    #[test]
    fn cron_rules_parse_and_find_the_next_run() {
        let cron = TaskSchedule::Cron {
            expr: "0 8,11,14,17,20 * * *".to_owned(),
        };
        let next = next_run_after(&cron, utc("2026-11-08T12:00:00Z"), Dublin).unwrap();
        assert_eq!(next.to_rfc3339(), "2026-11-08T14:00:00+00:00");

        let steps = TaskSchedule::Cron {
            expr: "*/15 * * * *".to_owned(),
        };
        let next = next_run_after(&steps, utc("2026-11-08T12:07:00Z"), Dublin).unwrap();
        assert_eq!(next.to_rfc3339(), "2026-11-08T12:15:00+00:00");

        let hourly = TaskSchedule::Cron {
            expr: "@hourly".to_owned(),
        };
        let next = next_run_after(&hourly, utc("2026-11-08T12:10:00Z"), Dublin).unwrap();
        assert_eq!(next.to_rfc3339(), "2026-11-08T13:00:00+00:00");

        let leap = TaskSchedule::Cron {
            expr: "0 9 29 2 *".to_owned(),
        };
        let next = next_run_after(&leap, utc("2026-11-08T12:00:00Z"), Dublin).unwrap();
        assert_eq!(next.to_rfc3339(), "2028-02-29T09:00:00+00:00");

        let never = TaskSchedule::Cron {
            expr: "0 0 31 2 *".to_owned(),
        };
        assert!(next_run_after(&never, utc("2026-11-08T12:00:00Z"), Dublin).is_none());
    }

    #[test]
    fn garbage_is_refused_instead_of_becoming_a_someday_task() {
        assert!(
            normalize_schedule(&TaskSchedule::Daily {
                time: "8:00".to_owned()
            })
            .is_err()
        );
        assert!(
            normalize_schedule(&TaskSchedule::Daily {
                time: "25:00".to_owned()
            })
            .is_err()
        );
        assert!(
            normalize_schedule(&TaskSchedule::Once {
                date: "2026-02-31".to_owned(),
                time: "10:00".to_owned()
            })
            .is_err()
        );
        assert!(
            normalize_schedule(&TaskSchedule::Weekly {
                time: "09:00".to_owned(),
                weekdays: vec![]
            })
            .is_err()
        );
        assert!(parse_cron("0 8 * *").is_none());
        assert!(parse_cron("60 8 * * *").is_none());
        assert!(parse_cron("every five minutes").is_none());
        assert_eq!(
            normalize_schedule(&TaskSchedule::Cron {
                expr: " 0  8,12  * * * ".to_owned()
            })
            .unwrap(),
            TaskSchedule::Cron {
                expr: "0 8,12 * * *".to_owned()
            }
        );
    }

    #[test]
    fn a_missing_run_for_a_once_rule_is_reported() {
        let error = first_run(
            &TaskSchedule::Once {
                date: "2020-01-01".to_owned(),
                time: "09:00".to_owned(),
            },
            Utc::now(),
            "UTC",
        )
        .unwrap_err();
        assert!(error.contains("no upcoming run"), "{error}");
    }
}
