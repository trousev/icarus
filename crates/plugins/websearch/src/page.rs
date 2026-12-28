//! The WebSearch page's data: two rotations, their order, their keys and their health.
//!
//! The page is the administrator's: the rotation and the keys are installation-wide, so every
//! route here requires the `admin` level. The markup lives in the panel's plugin crate.

use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::HeaderMap,
    routing::{get, post, put},
};
use chrono::{TimeDelta, Utc};
use icarus_plugin_api::{Access, Call, RouteError, RouteHost};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    fetch, http,
    providers::{self, Priority, ProviderDef, SecretSpec, Task},
    router::{FETCH_ATTEMPT_TIMEOUT, SEARCH_ATTEMPT_TIMEOUT},
    search,
    state::State as Health,
    store,
};

#[derive(Serialize)]
struct Overview {
    tasks: Vec<TaskView>,
}

#[derive(Serialize)]
struct TaskView {
    id: &'static str,
    /// The sticky default; the page marks it (or the first available default) as selected.
    sticky: Option<String>,
    providers: Vec<RowView>,
    available: Vec<ChoiceView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RowView {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    priority: &'static str,
    fields: Vec<FieldView>,
    status: StatusView,
    usage: UsageView,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FieldView {
    name: &'static str,
    label: &'static str,
    hint: Option<String>,
    required: bool,
    masked: bool,
}

#[derive(Serialize)]
struct StatusView {
    kind: &'static str,
    until: Option<String>,
}

#[derive(Serialize)]
struct UsageView {
    ok: i32,
    fail: i32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ChoiceView {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    keyless: bool,
    fields: Vec<FieldDefView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FieldDefView {
    name: &'static str,
    label: &'static str,
    required: bool,
    masked: bool,
    hint: Option<String>,
}

fn field_view(spec: &SecretSpec, hints: &HashMap<String, String>) -> FieldView {
    FieldView {
        name: spec.name,
        label: spec.label,
        hint: hints
            .get(spec.name)
            .filter(|hint| !hint.is_empty())
            .cloned(),
        required: spec.required,
        masked: spec.masked,
    }
}

fn choice(def: &ProviderDef, hints: &HashMap<String, String>) -> ChoiceView {
    ChoiceView {
        id: def.id,
        name: def.name,
        description: def.description,
        keyless: def.keyless,
        fields: def
            .secrets
            .iter()
            .map(|spec| FieldDefView {
                name: spec.name,
                label: spec.label,
                required: spec.required,
                masked: spec.masked,
                hint: hints
                    .get(spec.name)
                    .filter(|hint| !hint.is_empty())
                    .cloned(),
            })
            .collect(),
    }
}

fn status(row: &crate::entity::provider::Model, now: chrono::DateTime<Utc>) -> StatusView {
    let state = Health::from_row(row);
    if state.broken {
        return StatusView {
            kind: "broken",
            until: state.banned_until.map(|until| until.to_rfc3339()),
        };
    }
    if state.is_banned(now) {
        return StatusView {
            kind: "quarantine",
            until: state.banned_until.map(|until| until.to_rfc3339()),
        };
    }
    StatusView {
        kind: "active",
        until: None,
    }
}

async fn admin(env: &RouteHost, headers: &HeaderMap) -> Result<Call, RouteError> {
    let call = env.call("websearch", headers).await?;
    call.require_page(Access::Admin)?;
    Ok(call)
}

fn parse_task(value: &str) -> Result<Task, RouteError> {
    Task::parse(value).ok_or_else(|| bad(format!("unknown task `{value}`")))
}

fn bad(message: impl Into<String>) -> RouteError {
    RouteError::new(axum::http::StatusCode::BAD_REQUEST, message)
}

fn conflict(message: impl Into<String>) -> RouteError {
    RouteError::new(axum::http::StatusCode::CONFLICT, message)
}

async fn overview(
    State(env): State<RouteHost>,
    headers: HeaderMap,
) -> Result<Json<Overview>, RouteError> {
    let call = admin(&env, &headers).await?;
    let now = Utc::now();
    let hints = call.secrets()?.hints().await?;
    let since = (now - TimeDelta::days(6)).date_naive();
    let mut counts: HashMap<(String, String), (i32, i32)> = HashMap::new();
    for row in store::usage_since(&call, since).await? {
        let entry = counts.entry((row.task, row.provider)).or_insert((0, 0));
        entry.0 += row.ok;
        entry.1 += row.fail;
    }

    let mut tasks = Vec::with_capacity(Task::ALL.len());
    for task in Task::ALL {
        let slots = store::slots(&call, task).await?;
        let sticky = store::sticky(&call, task).await?;
        let configured: HashSet<&str> = slots.iter().map(|slot| slot.def.id).collect();
        let providers = slots
            .iter()
            .map(|slot| {
                let usage = counts
                    .get(&(task.slug().to_owned(), slot.def.id.to_owned()))
                    .copied()
                    .unwrap_or((0, 0));
                RowView {
                    id: slot.def.id,
                    name: slot.def.name,
                    description: slot.def.description,
                    priority: slot.priority().slug(),
                    fields: slot
                        .def
                        .secrets
                        .iter()
                        .map(|spec| field_view(spec, &hints))
                        .collect(),
                    status: status(&slot.row, now),
                    usage: UsageView {
                        ok: usage.0,
                        fail: usage.1,
                    },
                }
            })
            .collect();
        let available = providers::for_task(task)
            .filter(|def| !configured.contains(def.id))
            .map(|def| choice(def, &hints))
            .collect();
        tasks.push(TaskView {
            id: task.slug(),
            sticky,
            providers,
            available,
        });
    }
    Ok(Json(Overview { tasks }))
}

#[derive(Deserialize)]
struct AddInput {
    task: String,
    provider: String,
    #[serde(default)]
    priority: Option<String>,
    #[serde(default)]
    values: HashMap<String, String>,
}

async fn store_secret(call: &Call, spec: &SecretSpec, value: &str) -> Result<bool, RouteError> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(false);
    }
    if value.chars().count() < spec.min_len {
        return Err(bad(format!("the {} looks too short", spec.label)));
    }
    call.secrets()?.put(spec.name, value).await?;
    Ok(true)
}

async fn add(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    Json(input): Json<AddInput>,
) -> Result<Json<Value>, RouteError> {
    let call = admin(&env, &headers).await?;
    let task = parse_task(&input.task)?;
    let Some(def) = providers::provider(&input.provider) else {
        return Err(bad(format!("there is no provider `{}`", input.provider)));
    };
    if !def.supports(task) {
        return Err(bad(format!("{} cannot serve {}", def.name, task.slug())));
    }
    if store::row(&call, task, def.id).await?.is_some() {
        return Err(conflict(format!(
            "{} is already in {}",
            def.name,
            task.slug()
        )));
    }

    let hints = call.secrets()?.hints().await?;
    let mut wrote = false;
    for spec in def.secrets {
        let written = match input.values.get(spec.name) {
            Some(value) => store_secret(&call, spec, value).await?,
            None => false,
        };
        wrote |= written;
        let present = hints.get(spec.name).is_some_and(|hint| !hint.is_empty());
        if spec.required && !written && !present {
            return Err(bad(format!("the {} is required", spec.label)));
        }
    }
    if wrote {
        store::clear_state(&call, def.id).await?;
    }

    let priority = input
        .priority
        .as_deref()
        .and_then(Priority::parse)
        .unwrap_or(Priority::Default);
    store::create(&call, task, def.id, priority).await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct UpdateInput {
    #[serde(default)]
    priority: Option<String>,
    #[serde(default)]
    values: HashMap<String, String>,
}

async fn update(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    Path((task, provider)): Path<(String, String)>,
    Json(input): Json<UpdateInput>,
) -> Result<Json<Value>, RouteError> {
    let call = admin(&env, &headers).await?;
    let task = parse_task(&task)?;
    if store::row(&call, task, &provider).await?.is_none() {
        return Err(RouteError::not_found("this provider is not in the task"));
    }
    let Some(def) = providers::provider(&provider) else {
        return Err(RouteError::not_found("this provider is not in the catalog"));
    };
    let hints = call.secrets()?.hints().await?;

    let mut wrote = false;
    for spec in def.secrets {
        let written = match input.values.get(spec.name) {
            Some(value) => store_secret(&call, spec, value).await?,
            None => false,
        };
        wrote |= written;
        let present = hints.get(spec.name).is_some_and(|hint| !hint.is_empty());
        if spec.required && !written && !present {
            return Err(bad(format!("the {} is required", spec.label)));
        }
    }
    if wrote {
        store::clear_state(&call, def.id).await?;
    }

    if let Some(priority) = input.priority.as_deref() {
        let priority = Priority::parse(priority)
            .ok_or_else(|| bad(format!("unknown priority `{priority}`")))?;
        store::set_priority(&call, task, def.id, priority).await?;
    }
    Ok(Json(json!({"ok": true})))
}

async fn remove(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    Path((task, provider)): Path<(String, String)>,
) -> Result<Json<Value>, RouteError> {
    let call = admin(&env, &headers).await?;
    let task = parse_task(&task)?;
    if !store::remove(&call, task, &provider).await? {
        return Err(RouteError::not_found("this provider is not in the task"));
    }
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct OrderInput {
    task: String,
    providers: Vec<String>,
}

async fn reorder(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    Json(input): Json<OrderInput>,
) -> Result<Json<Value>, RouteError> {
    let call = admin(&env, &headers).await?;
    let task = parse_task(&input.task)?;
    let slots = store::slots(&call, task).await?;
    let configured: HashSet<String> = slots.iter().map(|slot| slot.def.id.to_owned()).collect();
    let requested: HashSet<String> = input.providers.iter().cloned().collect();
    if configured != requested || input.providers.len() != configured.len() {
        return Err(bad(
            "the order must name every configured provider of the task exactly once",
        ));
    }
    store::set_order(&call, task, &input.providers).await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct CheckInput {
    #[serde(default)]
    values: HashMap<String, String>,
}

/// The key to test: the one typed in the form, or the saved one when the field is empty.
async fn check_values(
    call: &Call,
    def: &ProviderDef,
    typed: &HashMap<String, String>,
) -> Result<Vec<String>, RouteError> {
    let hints = call.secrets()?.hints().await?;
    let mut values = Vec::with_capacity(def.secrets.len());
    for spec in def.secrets {
        let typed = typed
            .get(spec.name)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty());
        let value = match typed {
            Some(value) => value.to_owned(),
            None if hints.get(spec.name).is_some_and(|hint| !hint.is_empty()) => {
                call.secrets()?.get(spec.name).await?.unwrap_or_default()
            }
            None => String::new(),
        };
        if spec.required && value.is_empty() {
            return Err(bad(format!("the {} is required", spec.label)));
        }
        values.push(value);
    }
    Ok(values)
}

fn primary(values: &[String]) -> &str {
    values.first().map(String::as_str).unwrap_or_default()
}

fn secondary(values: &[String]) -> &str {
    values.get(1).map(String::as_str).unwrap_or_default()
}

/// A real request with the key: the page says whether the service answers.
async fn check(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    Path((task, provider)): Path<(String, String)>,
    Json(input): Json<CheckInput>,
) -> Result<Json<Value>, RouteError> {
    let call = admin(&env, &headers).await?;
    let task = parse_task(&task)?;
    let Some(def) = providers::provider(&provider) else {
        return Err(RouteError::not_found("this provider is not in the catalog"));
    };
    if !def.supports(task) {
        return Err(bad(format!("{} cannot serve {}", def.name, task.slug())));
    }
    let values = check_values(&call, def, &input.values).await?;
    let started = Instant::now();

    let outcome = match task {
        Task::Search => search::run(
            def,
            primary(&values),
            "connectivity test",
            1,
            SEARCH_ATTEMPT_TIMEOUT,
        )
        .await
        .map(|results| (Some(results.len()), None)),
        Task::Fetch => fetch::run(
            def,
            primary(&values),
            secondary(&values),
            "https://example.com",
            FETCH_ATTEMPT_TIMEOUT,
        )
        .await
        .map(|result| (None, Some(result.text.chars().count()))),
    };
    let ms = started.elapsed().as_millis() as i64;

    match outcome {
        Ok((results, chars)) => {
            let _ = store::clear_state(&call, def.id).await;
            Ok(Json(json!({
                "ok": true,
                "ms": ms,
                "results": results,
                "chars": chars,
                "error": null,
            })))
        }
        Err(failure) => {
            // A page that did not come back is a property of the URL, not of the key.
            let shared = failure.kind == http::Kind::Credits
                || (failure.kind == http::Kind::Http && matches!(failure.status, Some(401 | 403)));
            if failure.kind != http::Kind::Page {
                for scope in Task::ALL {
                    if (scope != task && !shared) || !def.supports(scope) {
                        continue;
                    }
                    if let Some(row) = store::row(&call, scope, def.id).await? {
                        let mut state = Health::from_row(&row);
                        state.failure(&failure, Utc::now(), def);
                        let _ = store::save_state(&call, &row, &state).await;
                    }
                }
            }
            Ok(Json(json!({
                "ok": false,
                "ms": ms,
                "results": null,
                "chars": null,
                "error": failure.summary(),
            })))
        }
    }
}

pub fn router() -> Router<RouteHost> {
    Router::new()
        .route("/overview", get(overview))
        .route("/providers", post(add))
        .route("/providers/{task}/{provider}", put(update).delete(remove))
        .route("/providers/{task}/{provider}/check", post(check))
        .route("/order", put(reorder))
}
