//! A provider's health: consecutive failures, quarantine and the "key is broken" flag.
//!
//! The rules are deliberately crude, because half the providers have no quota endpoint:
//! a refusal or a timeout is five minutes; credits are a day (or the provider's calendar reset);
//! fifty refusals in a row are a broken key and seven days for the administrator to look.

use chrono::{DateTime, TimeDelta, Utc};

use crate::{
    entity::provider,
    http::{Failure, Kind},
    providers::ProviderDef,
};

pub const ERROR_BAN: TimeDelta = TimeDelta::minutes(5);
pub const CREDIT_BAN: TimeDelta = TimeDelta::days(1);
pub const BROKEN_BAN: TimeDelta = TimeDelta::days(7);
pub const BROKEN_AFTER: i32 = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BanReason {
    Error,
    Credits,
    Broken,
}

impl BanReason {
    pub fn slug(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Credits => "credits",
            Self::Broken => "broken",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "error" => Some(Self::Error),
            "credits" => Some(Self::Credits),
            "broken" => Some(Self::Broken),
            _ => None,
        }
    }
}

/// The quarantine part of a provider row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub fails: i32,
    pub banned_until: Option<DateTime<Utc>>,
    pub ban_reason: Option<BanReason>,
    pub last_error: Option<String>,
    pub last_error_at: Option<DateTime<Utc>>,
    pub broken: bool,
    pub broken_at: Option<DateTime<Utc>>,
}

impl State {
    pub fn from_row(row: &provider::Model) -> Self {
        Self {
            fails: row.fails,
            banned_until: row.banned_until,
            ban_reason: row.ban_reason.as_deref().and_then(BanReason::parse),
            last_error: row.last_error.clone(),
            last_error_at: row.last_error_at,
            broken: row.broken,
            broken_at: row.broken_at,
        }
    }

    pub fn is_banned(&self, now: DateTime<Utc>) -> bool {
        self.banned_until.is_some_and(|until| until > now)
    }

    /// Record a refusal. The length depends on what the provider said, and on the provider itself
    /// when its quota resets by the calendar (`you-free`).
    pub fn failure(&mut self, failure: &Failure, now: DateTime<Utc>, provider: &ProviderDef) {
        self.fails += 1;
        self.last_error = Some(failure.summary());
        self.last_error_at = Some(now);

        if self.fails >= BROKEN_AFTER {
            self.broken = true;
            self.broken_at = Some(now);
            self.ban_reason = Some(BanReason::Broken);
            self.banned_until = Some(now + BROKEN_BAN);
            return;
        }

        let (reason, until) = match failure.kind {
            Kind::Credits => {
                let reset = provider
                    .credits_reset
                    .map(|reset| reset(now))
                    .unwrap_or(now + CREDIT_BAN);
                (BanReason::Credits, reset.max(now + TimeDelta::minutes(1)))
            }
            _ => (BanReason::Error, now + ERROR_BAN),
        };
        self.ban_reason = Some(reason);
        self.banned_until = Some(until);
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::providers::provider;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 7, 12, 0, 0).unwrap()
    }

    fn failure(kind: Kind) -> Failure {
        Failure::new(kind, "refused", None, "")
    }

    #[test]
    fn a_normal_refusal_is_five_minutes() {
        let mut state = State::default();
        state.failure(&failure(Kind::Http), now(), provider("brave").unwrap());
        assert_eq!(state.banned_until, Some(now() + ERROR_BAN));
        assert!(state.is_banned(now() + TimeDelta::minutes(1)));
        assert!(!state.is_banned(now() + TimeDelta::minutes(6)));
    }

    #[test]
    fn credits_are_a_day_or_the_providers_calendar() {
        let mut state = State::default();
        state.failure(&failure(Kind::Credits), now(), provider("brave").unwrap());
        assert_eq!(state.ban_reason, Some(BanReason::Credits));
        assert_eq!(state.banned_until, Some(now() + CREDIT_BAN));

        let mut free = State::default();
        free.failure(
            &failure(Kind::Credits),
            now(),
            provider("you-free").unwrap(),
        );
        let until = free.banned_until.unwrap();
        assert_eq!(until.date_naive(), (now() + CREDIT_BAN).date_naive());
        assert!(until > now());
    }

    #[test]
    fn fifty_failures_mark_the_key_broken() {
        let mut state = State::default();
        for _ in 0..BROKEN_AFTER {
            state.failure(&failure(Kind::Http), now(), provider("brave").unwrap());
        }
        assert!(state.broken);
        assert_eq!(state.ban_reason, Some(BanReason::Broken));
    }
}
