//! AI providers: the panel's provider screen. The key of a provider lives in the vault under
//! `ai_provider` / `<slug>`; this module never returns it, only its hint.

use std::{collections::HashMap, time::Duration};

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use icarus_core::{ModelRoleSummary, ProviderModel, ProviderSummary};
use serde::Deserialize;

use crate::{
    access,
    api_error::ApiError,
    entity::ai_provider,
    http::AppState,
    keys::{Actor, Feature, Module, Owner},
    providers, repo,
};

/// How long the service waits for a model list before it gives up on the provider.
const MODELS_TIMEOUT: Duration = Duration::from_secs(15);

/// The body of "add a provider".
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewProvider {
    kind: String,
    name: String,
    url: String,
    key: String,
    models: Vec<String>,
}

/// The body of "edit a provider": absent fields stay as they are.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderChanges {
    kind: Option<String>,
    name: Option<String>,
    url: Option<String>,
    key: Option<String>,
    models: Option<Vec<String>>,
}

/// Which provider to ask for its models: a key that is being typed, or the stored one of `slug`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelQuery {
    kind: String,
    url: String,
    #[serde(default)]
    key: String,
    slug: Option<String>,
}

pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<ProviderSummary>>, ApiError> {
    access::admin(&state, &headers).await?;
    Ok(Json(view(&state).await?))
}

pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<NewProvider>,
) -> Result<(StatusCode, Json<ProviderSummary>), ApiError> {
    let admin = access::admin(&state, &headers).await?;
    let kind = request.kind.trim();
    if !providers::is_known(kind) {
        return Err(ApiError::bad_request(format!(
            "unknown provider kind: {kind}"
        )));
    }
    let url = request.url.trim();
    if !providers::valid_url(url) {
        return Err(ApiError::bad_request(
            "the API URL must be absolute, like https://api.example.com/v1",
        ));
    }
    let name = providers::clean_name(&request.name)
        .ok_or_else(|| ApiError::bad_request("the provider needs a name"))?;
    let models = providers::clean_models(&request.models);
    if models.is_empty() {
        return Err(ApiError::bad_request("choose at least one model"));
    }
    let key = request.key.trim();
    if key.is_empty() {
        return Err(ApiError::bad_request("the provider needs a key"));
    }
    let slug =
        providers::slug(url).ok_or_else(|| ApiError::bad_request("the API URL has no host"))?;
    if repo::find_provider(&state.db, &slug)
        .await
        .map_err(ApiError::db)?
        .is_some()
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "a provider with this API URL already exists",
        ));
    }

    let provider = repo::create_provider(&state.db, &slug, &name, kind, url, &models)
        .await
        .map_err(ApiError::db)?;
    if let Err(error) = state
        .keys
        .put(
            Actor::Person(&admin),
            Feature::AiProvider,
            &slug,
            Owner::System,
            key,
        )
        .await
    {
        // A row without a key would sit in the panel as a broken provider.
        let _ = repo::delete_provider(&state.db, &slug).await;
        return Err(error.into());
    }

    let hints = state.keys.hints(Feature::AiProvider, Owner::System).await?;
    Ok((StatusCode::CREATED, Json(summary(&provider, &hints))))
}

pub async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Json(request): Json<ProviderChanges>,
) -> Result<Json<ProviderSummary>, ApiError> {
    let admin = access::admin(&state, &headers).await?;
    let provider = provider_or_404(&state, &slug).await?;

    let kind = match request.kind {
        Some(kind) => {
            let kind = kind.trim();
            if !providers::is_known(kind) {
                return Err(ApiError::bad_request(format!(
                    "unknown provider kind: {kind}"
                )));
            }
            kind.to_owned()
        }
        None => provider.kind.clone(),
    };
    let name = match request.name {
        Some(name) => providers::clean_name(&name)
            .ok_or_else(|| ApiError::bad_request("the provider needs a name"))?,
        None => provider.name.clone(),
    };
    // The slug stays: it is the address everything already uses.
    let url = match request.url {
        Some(url) => {
            let url = url.trim();
            if !providers::valid_url(url) {
                return Err(ApiError::bad_request(
                    "the API URL must be absolute, like https://api.example.com/v1",
                ));
            }
            url.to_owned()
        }
        None => provider.base_url.clone(),
    };
    let models = match request.models {
        Some(models) => {
            let models = providers::clean_models(&models);
            if models.is_empty() {
                return Err(ApiError::bad_request("choose at least one model"));
            }
            models
        }
        None => provider.models(),
    };

    let provider = repo::save_provider(&state.db, provider, &name, &kind, &url, &models)
        .await
        .map_err(ApiError::db)?;

    if let Some(key) = request.key {
        let key = key.trim();
        if key.is_empty() {
            return Err(ApiError::bad_request(
                "the key is empty: omit it to keep the current one",
            ));
        }
        state
            .keys
            .put(
                Actor::Person(&admin),
                Feature::AiProvider,
                &slug,
                Owner::System,
                key,
            )
            .await?;
    }

    let hints = state.keys.hints(Feature::AiProvider, Owner::System).await?;
    Ok(Json(summary(&provider, &hints)))
}

pub async fn delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<StatusCode, ApiError> {
    access::admin(&state, &headers).await?;
    provider_or_404(&state, &slug).await?;

    state.keys.forget(Feature::AiProvider, &slug).await?;
    // The roles of a deleted provider go with it: the foreign key cascades.
    repo::delete_provider(&state.db, &slug)
        .await
        .map_err(ApiError::db)?;
    Ok(StatusCode::NO_CONTENT)
}

/// The body of "this provider and model serve this role".
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleChoice {
    provider_slug: String,
    model: String,
    effort: String,
}

/// The roles the installation configures, in the order the panel shows them.
const ROLES: [&str; 4] = [
    repo::MAIN_ROLE,
    repo::CHEAP_ROLE,
    repo::EMBEDDING_ROLE,
    repo::TRANSCRIPTION_ROLE,
];

/// `GET /api/providers/roles`: the installation's model roles, configured or not.
pub async fn roles(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<ModelRoleSummary>>, ApiError> {
    access::admin(&state, &headers).await?;
    Ok(Json(role_view(&state).await?))
}

/// `PUT /api/providers/roles/{role}`: a role names a provider, one of its models and the
/// thinking effort. An empty provider and model clear the role.
pub async fn set_role(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(role): Path<String>,
    Json(choice): Json<RoleChoice>,
) -> Result<Json<Vec<ModelRoleSummary>>, ApiError> {
    access::admin(&state, &headers).await?;
    if !ROLES.contains(&role.as_str()) {
        return Err(ApiError::bad_request(format!(
            "unknown role `{role}`: main, cheap, embedding or transcription"
        )));
    }
    let provider_slug = choice.provider_slug.trim().to_owned();
    let model = choice.model.trim().to_owned();
    let effort = choice.effort.trim().to_owned();
    if provider_slug.is_empty() || model.is_empty() {
        repo::clear_model_role(&state.db, &role)
            .await
            .map_err(ApiError::db)?;
        return Ok(Json(role_view(&state).await?));
    }
    if !providers::is_effort(&effort) {
        return Err(ApiError::bad_request(format!(
            "unknown thinking effort `{effort}`"
        )));
    }
    let provider = provider_or_404(&state, &provider_slug).await?;
    if !provider.models().contains(&model) {
        return Err(ApiError::bad_request(
            "the provider does not offer this model",
        ));
    }
    repo::set_model_role(&state.db, &role, &provider.slug, &model, &effort)
        .await
        .map_err(ApiError::db)?;
    Ok(Json(role_view(&state).await?))
}

/// The models a provider offers: the panel asks before a provider is saved, so that the list it
/// shows is the provider's own and not a catalog baked into the panel.
pub async fn models(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<ModelQuery>,
) -> Result<Json<Vec<ProviderModel>>, ApiError> {
    access::admin(&state, &headers).await?;
    let kind = request.kind.trim();
    if !providers::is_known(kind) {
        return Err(ApiError::bad_request(format!(
            "unknown provider kind: {kind}"
        )));
    }
    let url = request.url.trim();
    if !providers::valid_url(url) {
        return Err(ApiError::bad_request(
            "the API URL must be absolute, like https://api.example.com/v1",
        ));
    }
    // A key that is being typed wins; otherwise the stored one of the provider being edited.
    let key = match request.key.trim() {
        "" => {
            let slug = request
                .slug
                .as_deref()
                .ok_or_else(|| ApiError::bad_request("paste the key to load the models"))?;
            let reason = format!("list the models of {slug}");
            state
                .keys
                .read(
                    Actor::Service,
                    Feature::AiProvider,
                    slug,
                    Owner::System,
                    Module::Pi,
                    &reason,
                )
                .await?
                .expose()
                .to_owned()
        }
        key => key.to_owned(),
    };

    let models = fetch_models(kind, url, &key)
        .await
        .map_err(|message| ApiError::new(StatusCode::BAD_GATEWAY, message))?;
    Ok(Json(models))
}

/// Ask the provider for its model list with this key. Every failure is a message for the panel:
/// a refused key, a host that does not list its models, or no answer at all.
async fn fetch_models(kind: &str, url: &str, key: &str) -> Result<Vec<ProviderModel>, String> {
    let request = providers::key_headers(kind, key)
        .into_iter()
        .fold(
            reqwest::Client::new().get(providers::models_url(kind, url)),
            |request, (name, value)| request.header(name, value),
        )
        .timeout(MODELS_TIMEOUT);
    let response = request.send().await.map_err(transport_error)?;

    let status = response.status();
    let body = response.text().await.map_err(transport_error)?;
    if !status.is_success() {
        return Err(provider_error(&body, status));
    }
    let models = providers::models(&body);
    if models.is_empty() {
        return Err("the provider listed no models".to_owned());
    }
    Ok(models)
}

/// Why the request never reached the provider, without the URL the panel already shows: the
/// chain of causes is what tells a refused connection from a timeout.
fn transport_error(error: reqwest::Error) -> String {
    let mut causes = Vec::new();
    let mut cause = std::error::Error::source(&error);
    while let Some(source) = cause {
        causes.push(source.to_string());
        cause = source.source();
    }
    let mut message = format!("the provider did not answer: {}", error.without_url());
    for cause in causes {
        message.push_str(&format!(": {cause}"));
    }
    message
}

/// The provider's own words when it explains a refusal; its status otherwise.
fn provider_error(body: &str, status: StatusCode) -> String {
    let message = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .or_else(|| value.get("message"))
                .or_else(|| value.get("error"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        });
    match message {
        Some(message) => format!("the provider answered {status}: {message}"),
        None => format!("the provider answered {status}"),
    }
}

async fn view(state: &AppState) -> Result<Vec<ProviderSummary>, ApiError> {
    let providers = repo::list_providers(&state.db)
        .await
        .map_err(ApiError::db)?;
    let hints = state.keys.hints(Feature::AiProvider, Owner::System).await?;
    Ok(providers
        .iter()
        .map(|provider| summary(provider, &hints))
        .collect())
}

/// The roles the installation knows, configured or not.
async fn role_view(state: &AppState) -> Result<Vec<ModelRoleSummary>, ApiError> {
    let mut view = Vec::with_capacity(ROLES.len());
    for role in ROLES {
        let chosen = repo::model_role(&state.db, role)
            .await
            .map_err(ApiError::db)?;
        view.push(ModelRoleSummary {
            role: role.to_owned(),
            provider_slug: chosen.as_ref().map(|chosen| chosen.provider.slug.clone()),
            model: chosen.as_ref().map(|chosen| chosen.model.clone()),
            effort: chosen
                .map(|chosen| chosen.effort)
                .unwrap_or_else(|| "off".to_owned()),
        });
    }
    Ok(view)
}

fn summary(provider: &ai_provider::Model, hints: &HashMap<String, String>) -> ProviderSummary {
    ProviderSummary {
        slug: provider.slug.clone(),
        name: provider.name.clone(),
        kind: provider.kind.clone(),
        url: provider.base_url.clone(),
        models: provider.models(),
        key_hint: hints.get(&provider.slug).cloned(),
    }
}

async fn provider_or_404(state: &AppState, slug: &str) -> Result<ai_provider::Model, ApiError> {
    repo::find_provider(&state.db, slug)
        .await
        .map_err(ApiError::db)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no provider {slug}")))
}
