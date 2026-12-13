//! The router: whom to call, whom to trust and whom to send to quarantine.
//!
//! The page's priorities are the whole policy:
//!  - `high` — while it is not banned it answers, whatever the current provider is;
//!  - `default` — sticky: the current one is kept until it is banned;
//!  - `low` — a fallback only, used when no high or default provider is available.
//!
//! Inside a priority the dragged order decides. Failures are recorded immediately, so a parallel
//! search does not go to the provider that just refused.

use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use icarus_plugin_api::Call;

use crate::{
    fetch::{self, FetchResult},
    http::Failure,
    providers::{self, Priority, Task},
    search::{self, SearchResult},
    state::State,
    store::{self, Slot},
};

pub const SEARCH_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(8);
pub const SEARCH_DEADLINE: Duration = Duration::from_secs(20);
pub const FETCH_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(15);
pub const FETCH_DEADLINE: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tried {
    pub provider: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteFailure {
    pub message: String,
    /// The nearest moment someone leaves quarantine, for "everything is banned".
    pub retry_at: Option<DateTime<Utc>>,
}

impl RouteFailure {
    fn plain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retry_at: None,
        }
    }
}

/// The candidate order for one attempt: high first, then the sticky default, the other defaults,
/// and low last. Banned providers are left out.
fn attempt_order(slots: &[Slot], sticky: Option<&str>, now: DateTime<Utc>) -> Vec<usize> {
    let available = |index: usize| !slots[index].banned(now);
    let mut order = Vec::with_capacity(slots.len());

    for (index, slot) in slots.iter().enumerate() {
        if slot.priority() == Priority::High && available(index) {
            order.push(index);
        }
    }
    if let Some(sticky) = sticky
        && let Some(index) = slots
            .iter()
            .position(|slot| slot.priority() == Priority::Default && slot.def.id == sticky)
        && available(index)
        && !order.contains(&index)
    {
        order.push(index);
    }
    for (index, slot) in slots.iter().enumerate() {
        if slot.priority() == Priority::Default && available(index) && !order.contains(&index) {
            order.push(index);
        }
    }
    for (index, slot) in slots.iter().enumerate() {
        if slot.priority() == Priority::Low && available(index) {
            order.push(index);
        }
    }
    order
}

fn soonest_unban(slots: &[Slot], now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    slots
        .iter()
        .filter_map(|slot| slot.state().banned_until)
        .filter(|until| *until > now)
        .min()
}

fn failure_message(task: Task, tried: &[Tried], retry_at: Option<DateTime<Utc>>) -> String {
    let what = match task {
        Task::Search => "search",
        Task::Fetch => "page reading",
    };
    if tried.is_empty() {
        let when = retry_at
            .map(|at| {
                format!(
                    "the next one returns at {}",
                    at.format("%Y-%m-%d %H:%M UTC")
                )
            })
            .unwrap_or_else(|| "no provider is available".to_owned());
        return format!("every {what} provider is in quarantine: {when}");
    }
    let mut message = format!("no {what} provider answered:");
    for item in tried {
        message.push_str(&format!("\n- {}: {}", item.provider, item.reason));
    }
    message
}

fn no_providers(task: Task) -> RouteFailure {
    let what = match task {
        Task::Search => "web search",
        Task::Fetch => "page reading",
    };
    RouteFailure::plain(format!(
        "{what} is not configured: an administrator adds providers on the WebSearch page"
    ))
}

fn no_keys(task: Task) -> RouteFailure {
    let what = match task {
        Task::Search => "search",
        Task::Fetch => "page reading",
    };
    RouteFailure::plain(format!(
        "no {what} provider is ready: an administrator stores a key on the WebSearch page"
    ))
}

async fn secret(call: &Call, name: &str) -> anyhow::Result<Option<String>> {
    Ok(call
        .secrets()?
        .get(name)
        .await?
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty()))
}

/// The values a configured provider needs, in the order its catalog entry declares them.
async fn secret_values(call: &Call, slot: &Slot) -> anyhow::Result<Vec<String>> {
    let mut values = Vec::with_capacity(slot.def.secrets.len());
    for spec in slot.def.secrets {
        values.push(secret(call, spec.name).await?.unwrap_or_default());
    }
    Ok(values)
}

fn primary(values: &[String]) -> &str {
    values.first().map(String::as_str).unwrap_or_default()
}

fn secondary(values: &[String]) -> &str {
    values.get(1).map(String::as_str).unwrap_or_default()
}

pub async fn search(
    call: &Call,
    query: &str,
    limit: u8,
) -> anyhow::Result<Result<Vec<SearchResult>, RouteFailure>> {
    let task = Task::Search;
    let hints = call.secrets()?.hints().await?;
    let all = store::slots(call, task).await?;
    if all.is_empty() {
        return Ok(Err(no_providers(task)));
    }
    if !all.iter().any(|slot| slot.def.ready(&hints)) {
        return Ok(Err(no_keys(task)));
    }

    let started = Instant::now();
    let mut tried = Vec::new();
    let mut attempted: HashSet<&'static str> = HashSet::new();
    let sticky = store::sticky(call, task).await?;

    loop {
        let remaining = SEARCH_DEADLINE.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            tried.push(Tried {
                provider: "all".to_owned(),
                reason: "the search deadline passed".to_owned(),
            });
            break;
        }

        let slots = store::slots(call, task).await?;
        let ready: Vec<Slot> = slots
            .into_iter()
            .filter(|slot| slot.def.ready(&hints))
            .collect();
        if ready.is_empty() {
            return Ok(Err(no_keys(task)));
        }
        let order = attempt_order(&ready, sticky.as_deref(), Utc::now());
        let Some(index) = order
            .into_iter()
            .find(|index| !attempted.contains(ready[*index].def.id))
        else {
            break;
        };
        let slot = ready[index].clone();
        attempted.insert(slot.def.id);

        let values = secret_values(call, &slot).await?;
        let key = primary(&values);
        if !slot.def.keyless && key.is_empty() {
            tried.push(Tried {
                provider: slot.def.id.to_owned(),
                reason: "the key is not set".to_owned(),
            });
            continue;
        }

        let timeout = SEARCH_ATTEMPT_TIMEOUT.min(remaining);
        match search::run(slot.def, key, query, limit, timeout).await {
            Ok(results) => {
                let before = State::from_row(&slot.row);
                if before != State::default() {
                    store::save_state(call, &slot.row, &State::default()).await?;
                }
                // Counters are statistics, not a reason to deny a person the results.
                let _ = store::record_usage(call, task, slot.def.id, true, Utc::now()).await;
                if slot.priority() == Priority::Default {
                    store::set_sticky(call, task, slot.def.id).await?;
                }
                return Ok(Ok(results));
            }
            Err(failure) => {
                let _ = store::record_usage(call, task, slot.def.id, false, Utc::now()).await;
                let mut state = State::from_row(&slot.row);
                state.failure(&failure, Utc::now(), slot.def);
                store::save_state(call, &slot.row, &state).await?;
                tried.push(Tried {
                    provider: slot.def.id.to_owned(),
                    reason: failure.summary(),
                });
            }
        }
    }

    let slots = store::slots(call, task).await?;
    let retry_at = soonest_unban(&slots, Utc::now());
    Ok(Err(RouteFailure {
        message: failure_message(task, &tried, retry_at),
        retry_at,
    }))
}

/// A refusal that hits the whole account, not a single page: credits or a dead key. The same
/// provider waits in the search rotation too, otherwise search would hit the same wall.
async fn share_with_search(call: &Call, provider: &str, failure: &Failure) -> anyhow::Result<()> {
    let Some(def) = providers::provider(provider) else {
        return Ok(());
    };
    if !def.supports(Task::Search) {
        return Ok(());
    }
    let Some(row) = store::row(call, Task::Search, provider).await? else {
        return Ok(());
    };
    let mut state = State::from_row(&row);
    state.failure(failure, Utc::now(), def);
    store::save_state(call, &row, &state).await?;
    Ok(())
}

fn shared_with_search(failure: &Failure) -> bool {
    failure.kind == crate::http::Kind::Credits
        || (failure.kind == crate::http::Kind::Http && matches!(failure.status, Some(401 | 403)))
}

pub async fn fetch(call: &Call, url: &str) -> anyhow::Result<Result<FetchResult, RouteFailure>> {
    let task = Task::Fetch;
    let hints = call.secrets()?.hints().await?;
    let all = store::slots(call, task).await?;
    if all.is_empty() {
        return Ok(Err(no_providers(task)));
    }
    if !all.iter().any(|slot| slot.def.ready(&hints)) {
        return Ok(Err(no_keys(task)));
    }

    let started = Instant::now();
    let mut tried = Vec::new();
    let mut attempted: HashSet<&'static str> = HashSet::new();
    let sticky = store::sticky(call, task).await?;

    loop {
        let remaining = FETCH_DEADLINE.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            tried.push(Tried {
                provider: "all".to_owned(),
                reason: "the page-reading deadline passed".to_owned(),
            });
            break;
        }

        let slots = store::slots(call, task).await?;
        let ready: Vec<Slot> = slots
            .into_iter()
            .filter(|slot| slot.def.ready(&hints))
            .collect();
        if ready.is_empty() {
            return Ok(Err(no_keys(task)));
        }
        let order = attempt_order(&ready, sticky.as_deref(), Utc::now());
        let Some(index) = order
            .into_iter()
            .find(|index| !attempted.contains(ready[*index].def.id))
        else {
            break;
        };
        let slot = ready[index].clone();
        attempted.insert(slot.def.id);

        let values = secret_values(call, &slot).await?;
        let timeout = FETCH_ATTEMPT_TIMEOUT.min(remaining);
        match fetch::run(slot.def, primary(&values), secondary(&values), url, timeout).await {
            Ok(result) => {
                let before = State::from_row(&slot.row);
                if before != State::default() {
                    store::save_state(call, &slot.row, &State::default()).await?;
                }
                // Counters are statistics, not a reason to deny a person the results.
                let _ = store::record_usage(call, task, slot.def.id, true, Utc::now()).await;
                if slot.priority() == Priority::Default {
                    store::set_sticky(call, task, slot.def.id).await?;
                }
                return Ok(Ok(result));
            }
            Err(failure) => {
                let _ = store::record_usage(call, task, slot.def.id, false, Utc::now()).await;
                // A page that did not come back is a property of the URL, not of the key.
                if failure.kind != crate::http::Kind::Page {
                    let mut state = State::from_row(&slot.row);
                    state.failure(&failure, Utc::now(), slot.def);
                    store::save_state(call, &slot.row, &state).await?;
                    if shared_with_search(&failure) {
                        share_with_search(call, slot.def.id, &failure).await?;
                    }
                }
                tried.push(Tried {
                    provider: slot.def.id.to_owned(),
                    reason: failure.summary(),
                });
            }
        }
    }

    let slots = store::slots(call, task).await?;
    let retry_at = soonest_unban(&slots, Utc::now());
    Ok(Err(RouteFailure {
        message: failure_message(task, &tried, retry_at),
        retry_at,
    }))
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, TimeDelta, TimeZone, Utc};

    use super::*;
    use crate::{
        entity::provider,
        providers::provider,
        state::{BanReason, State},
    };

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 7, 12, 0, 0).unwrap()
    }

    fn slot(id: &str, priority: Priority, position: i32, state: State) -> Slot {
        let def = provider(id).unwrap();
        let row = provider::Model {
            task: "search".to_owned(),
            provider: id.to_owned(),
            position,
            priority: priority.slug().to_owned(),
            fails: state.fails,
            banned_until: state.banned_until,
            ban_reason: state.ban_reason.map(|reason| reason.slug().to_owned()),
            last_error: state.last_error,
            last_error_at: state.last_error_at,
            broken: state.broken,
            broken_at: state.broken_at,
        };
        Slot { row, def }
    }

    fn ids(slots: &[Slot], order: &[usize]) -> Vec<&'static str> {
        order.iter().map(|index| slots[*index].def.id).collect()
    }

    #[test]
    fn high_goes_first_even_when_another_default_is_sticky() {
        let slots = vec![
            slot("brave", Priority::High, 0, State::default()),
            slot("tavily", Priority::Default, 1, State::default()),
            slot("linkup", Priority::Low, 2, State::default()),
        ];
        assert_eq!(
            ids(&slots, &attempt_order(&slots, Some("tavily"), now())),
            vec!["brave", "tavily", "linkup"]
        );
    }

    #[test]
    fn the_sticky_default_keeps_its_place_among_defaults() {
        let slots = vec![
            slot("brave", Priority::High, 0, State::default()),
            slot("exa", Priority::Default, 1, State::default()),
            slot("tavily", Priority::Default, 2, State::default()),
        ];
        assert_eq!(
            ids(&slots, &attempt_order(&slots, Some("tavily"), now())),
            vec!["brave", "tavily", "exa"]
        );
    }

    #[test]
    fn low_is_only_a_fallback() {
        let slots = vec![
            slot("exa", Priority::Default, 0, State::default()),
            slot("linkup", Priority::Low, 1, State::default()),
        ];
        assert_eq!(
            ids(&slots, &attempt_order(&slots, None, now())),
            vec!["exa", "linkup"]
        );
        assert_eq!(
            ids(&slots, &attempt_order(&slots, Some("linkup"), now())),
            vec!["exa", "linkup"]
        );
    }

    #[test]
    fn a_banned_provider_is_left_out() {
        let banned = State {
            fails: 1,
            banned_until: Some(now() + TimeDelta::minutes(5)),
            ban_reason: Some(BanReason::Error),
            ..State::default()
        };
        let slots = vec![
            slot("brave", Priority::High, 0, banned),
            slot("linkup", Priority::Low, 1, State::default()),
        ];
        assert_eq!(
            ids(&slots, &attempt_order(&slots, Some("brave"), now())),
            vec!["linkup"]
        );
    }

    #[test]
    fn the_sticky_provider_does_not_have_to_be_first_on_the_page() {
        let slots = vec![
            slot("exa", Priority::Default, 0, State::default()),
            slot("brave", Priority::Default, 1, State::default()),
        ];
        assert_eq!(
            ids(&slots, &attempt_order(&slots, Some("brave"), now())),
            vec!["brave", "exa"]
        );
    }
}
