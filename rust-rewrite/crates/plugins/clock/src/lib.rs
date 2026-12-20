//! The clock: the person's local time as a per-turn `Now` marker and an exact `clock_now` tool.
//!
//! The marker is volatile text appended to the last user message by the bridge, never a prompt
//! section: the system prompt stays byte-for-byte stable across dates. The tool lives in Rust so
//! it reads the person's saved time zone on every call, while `format` is a scoped setting.

use chrono::{DateTime, Offset, SecondsFormat, Timelike, Utc};
use chrono_tz::Tz;
use icarus_plugin_api::{
    ABI, Access, Call, Capability, Manifest, Plugin, PromptPart, Section, SettingDef, Tool, ToolOut,
};
use serde_json::Value;

pub struct Clock;

static MANIFEST: Manifest = Manifest {
    id: "clock",
    name: "Clock",
    version: "0.2.0",
    description: "The current date and time in the person's time zone.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Settings,
        Capability::Context,
        Capability::Tools,
        Capability::Prompt(PromptPart::Rules),
    ],
};

/// A saved zone that chrono-tz does not know falls back to UTC; the clock never fails a turn.
pub fn resolve_timezone(raw: Option<&str>) -> Tz {
    raw.map(str::trim)
        .filter(|zone| !zone.is_empty())
        .and_then(|zone| zone.parse::<Tz>().ok())
        .unwrap_or(Tz::UTC)
}

fn offset_label(seconds: i32) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let seconds = seconds.abs();
    format!("{sign}{:02}:{:02}", seconds / 3600, (seconds % 3600) / 60)
}

/// The part of the local day the legacy marker used: 6/12/18 are its boundaries.
pub fn day_part(hour: u32) -> &'static str {
    match hour % 24 {
        0..=5 => "night",
        6..=11 => "morning",
        12..=17 => "afternoon",
        _ => "evening",
    }
}

/// `Now: Friday, 18 September 2026, morning (Europe/Dublin, UTC+01:00)` — the per-turn marker.
/// Deliberately no clock time: the exact minute belongs to `clock_now`, and keeping it out also
/// keeps the marker stable within a turn.
pub fn marker(at: DateTime<Utc>, zone: Tz) -> String {
    let local = at.with_timezone(&zone);
    let date = local.format("%A, %-d %B %Y");
    let part = day_part(local.hour());
    if zone == Tz::UTC {
        format!("Now: {date}, {part} (UTC)")
    } else {
        let offset = offset_label(local.offset().fix().local_minus_utc());
        format!("Now: {date}, {part} ({}, UTC{offset})", zone.name())
    }
}

/// The exact time for the `clock_now` tool in the declared `iso` or `short` format.
pub fn exact(at: DateTime<Utc>, zone: Tz, format: &str) -> String {
    if zone == Tz::UTC {
        return if format == "short" {
            format!("{} UTC", at.format("%Y-%m-%d %H:%M"))
        } else {
            at.to_rfc3339_opts(SecondsFormat::Secs, true)
        };
    }
    let local = at.with_timezone(&zone);
    if format == "short" {
        let offset = offset_label(local.offset().fix().local_minus_utc());
        format!(
            "{} {} (UTC{offset})",
            local.format("%Y-%m-%d %H:%M"),
            zone.name()
        )
    } else {
        format!("{} ({})", local.format("%Y-%m-%dT%H:%M:%S%:z"), zone.name())
    }
}

fn zone_of(call: &Call) -> Tz {
    resolve_timezone(call.user.as_ref().and_then(|user| user.timezone.as_deref()))
}

fn format_of(call: &Call) -> String {
    call.text("format").unwrap_or_else(|| "iso".to_owned())
}

#[icarus_plugin_api::async_trait]
impl Plugin for Clock {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::select("format", "Time format", &["iso", "short"], "iso").per_user()]
    }

    async fn prompt(&self, _call: &Call) -> Vec<Section> {
        vec![
            Section::rules(
                "Time",
                "The latest user message may end with a `Now:` marker: the person's local date and part of the day. Treat it as true when the request depends on time. When an exact time, time zone or arithmetic with time matters, call `clock_now`; the marker has no clock time. The marker is silent background: never mention the weekday, date, time of day, or a time-of-day greeting such as “good morning” or “good evening” in greetings, small talk or any reply that does not need them.",
            )
            .order(10),
        ]
    }

    async fn context(&self, call: &Call) -> Option<String> {
        let marker = marker(Utc::now(), zone_of(call));
        Some(format!(
            "{marker}\n(Background context only: never mention the time of day in greetings or small talk.)"
        ))
    }

    fn tools(&self) -> Vec<Tool> {
        vec![
            Tool::read(
                "clock_now",
                "The exact current date and time in the person's time zone; call it when the current time or date matters for the answer",
            )
            .min_access(Access::User)
            .handle(|_args: Value, call: Call| async move {
                Ok(ToolOut::text(exact(
                    Utc::now(),
                    zone_of(&call),
                    &format_of(&call),
                )))
            }),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(iso: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(iso)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn marker_shows_local_date_and_part_of_day_with_zone_and_offset() {
        let moment = at("2026-09-18T10:00:00Z");
        assert_eq!(
            marker(moment, "Europe/Dublin".parse().unwrap()),
            "Now: Friday, 18 September 2026, morning (Europe/Dublin, UTC+01:00)"
        );
        assert_eq!(
            marker(moment, Tz::UTC),
            "Now: Friday, 18 September 2026, morning (UTC)"
        );
        assert_eq!(
            marker(at("2026-09-18T20:00:00Z"), "Europe/Dublin".parse().unwrap()),
            "Now: Friday, 18 September 2026, evening (Europe/Dublin, UTC+01:00)"
        );
    }

    #[test]
    fn marker_follows_the_zone_date_and_daylight_saving_time() {
        let winter = at("2026-12-18T10:00:00Z");
        assert_eq!(
            marker(winter, "Europe/Dublin".parse().unwrap()),
            "Now: Friday, 18 December 2026, morning (Europe/Dublin, UTC+00:00)"
        );
        let late = at("2026-09-18T23:30:00Z");
        assert_eq!(
            marker(late, "Europe/Dublin".parse().unwrap()),
            "Now: Saturday, 19 September 2026, night (Europe/Dublin, UTC+01:00)"
        );
        assert_eq!(
            marker(
                at("2026-09-18T14:00:00Z"),
                "America/Los_Angeles".parse().unwrap()
            ),
            "Now: Friday, 18 September 2026, morning (America/Los_Angeles, UTC-07:00)"
        );
    }

    #[test]
    fn tool_output_is_utc_by_default_and_local_when_a_zone_is_saved() {
        let moment = at("2026-09-18T10:00:00Z");
        assert_eq!(exact(moment, Tz::UTC, "iso"), "2026-09-18T10:00:00Z");
        assert_eq!(exact(moment, Tz::UTC, "short"), "2026-09-18 10:00 UTC");
        let dublin: Tz = "Europe/Dublin".parse().unwrap();
        assert_eq!(
            exact(moment, dublin, "iso"),
            "2026-09-18T11:00:00+01:00 (Europe/Dublin)"
        );
        assert_eq!(
            exact(moment, dublin, "short"),
            "2026-09-18 11:00 Europe/Dublin (UTC+01:00)"
        );
        let tokyo: Tz = "Asia/Tokyo".parse().unwrap();
        assert_eq!(
            exact(moment, tokyo, "short"),
            "2026-09-18 19:00 Asia/Tokyo (UTC+09:00)"
        );
    }

    #[test]
    fn an_unknown_or_missing_zone_falls_back_to_utc() {
        assert_eq!(resolve_timezone(Some("Mars/Olympus")), Tz::UTC);
        assert_eq!(resolve_timezone(Some("  ")), Tz::UTC);
        assert_eq!(resolve_timezone(None), Tz::UTC);
        assert_eq!(
            resolve_timezone(Some("Europe/Dublin")),
            "Europe/Dublin".parse::<Tz>().unwrap()
        );
    }
}
