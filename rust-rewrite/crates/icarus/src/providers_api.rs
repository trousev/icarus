//! AI providers: the panel's provider screen. The key of a provider lives in the vault under
//! `ai_provider` / `<slug>`; this module never returns it, only its hint.

use std::{collections::HashMap, time::Duration};

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use icarus_core::{Access, ModelRoleSummary, ProviderModel, ProviderSummary};
use icarus_plugin_api::Event;
use serde::Deserialize;

use crate::{
    access,
    api_error::ApiError,
    entity::{ai_provider, ai_provider_model},
    http::AppState,
    keys::{Actor, Feature, Module, Owner},
    providers::{self, CatalogModel, ModelKind},
    repo,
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

    let models = describe(kind, url, &models, key).await?;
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
    let models = described(&models);
    Ok((
        StatusCode::CREATED,
        Json(summary(&provider, &hints, &models)),
    ))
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
            let ids = providers::clean_models(&models);
            if ids.is_empty() {
                return Err(ApiError::bad_request("choose at least one model"));
            }
            let key = catalog_key(&state, &slug, request.key.as_deref()).await?;
            describe(&kind, &url, &ids, &key).await?
        }
        None => repo::provider_models(&state.db, &slug)
            .await
            .map_err(ApiError::db)?
            .iter()
            .map(CatalogModel::from)
            .collect(),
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
    let models = described(&models);
    Ok(Json(summary(&provider, &hints, &models)))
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

/// What a model has to be to serve a role: a chat role cannot take an embedding model and an
/// embedding role cannot take a chat one.
fn role_kind(role: &str) -> ModelKind {
    match role {
        repo::EMBEDDING_ROLE => ModelKind::Embedding,
        repo::TRANSCRIPTION_ROLE => ModelKind::Transcription,
        _ => ModelKind::Chat,
    }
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
    let offered = repo::provider_models(&state.db, &provider.slug)
        .await
        .map_err(ApiError::db)?;
    let Some(chosen) = offered.iter().find(|offered| offered.model_id == model) else {
        return Err(ApiError::bad_request(
            "the provider does not offer this model",
        ));
    };
    let required = role_kind(&role);
    if ModelKind::from(chosen.model_type.as_str()) != required {
        return Err(ApiError::bad_request(format!(
            "`{model}` is a {} model: the {role} role needs a {} model",
            chosen.model_type,
            required.as_str()
        )));
    }
    let before = repo::model_role(&state.db, &role)
        .await
        .map_err(ApiError::db)?;
    let changed = before
        .as_ref()
        .map(|current| (current.provider.slug.as_str(), current.model.as_str()))
        != Some((provider.slug.as_str(), model.as_str()));
    repo::set_model_role(&state.db, &role, &provider.slug, &model, &effort)
        .await
        .map_err(ApiError::db)?;
    if changed
        && let Err(error) = state
            .plugins
            .emit(
                &Event::ModelRoleChanged {
                    role: role.clone(),
                    provider: provider.slug.clone(),
                    model: model.clone(),
                },
                None,
                Access::Admin,
                None,
            )
            .await
    {
        tracing::error!(%error, "dispatching model_role.changed");
    }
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
            stored_key(&state, slug, &reason).await?
        }
        key => key.to_owned(),
    };

    let models = fetch_catalog(kind, url, &key).await?;
    Ok(Json(described(&models)))
}

/// The models of a provider as the row stores them. A provider pi knows itself needs no
/// description, only ids; the rest gets what its own catalog says about each model.
async fn describe(
    kind: &str,
    url: &str,
    ids: &[String],
    key: &str,
) -> Result<Vec<CatalogModel>, ApiError> {
    Ok(chosen(ids, &fetch_catalog(kind, url, key).await?))
}

/// The key a save sends to the provider's catalog. An empty key means "keep the stored one",
/// as everywhere in the panel.
async fn catalog_key(
    state: &AppState,
    slug: &str,
    typed: Option<&str>,
) -> Result<String, ApiError> {
    match typed.map(str::trim) {
        Some("") => Err(ApiError::bad_request(
            "the key is empty: omit it to keep the current one",
        )),
        Some(key) => Ok(key.to_owned()),
        None => {
            let reason = format!("save the models of {slug}");
            stored_key(state, slug, &reason).await
        }
    }
}

/// What the provider says about the chosen models: its own catalog entry, or the cautious
/// default for a model the catalog no longer lists.
fn chosen(ids: &[String], catalog: &[CatalogModel]) -> Vec<CatalogModel> {
    ids.iter()
        .map(|id| {
            catalog
                .iter()
                .find(|model| &model.id == id)
                .cloned()
                .unwrap_or_else(|| CatalogModel::text(id))
        })
        .collect()
}

/// The API view of freshly described models.
fn described(models: &[CatalogModel]) -> Vec<ProviderModel> {
    models
        .iter()
        .map(|model| ProviderModel {
            id: model.id.clone(),
            kind: model.kind.as_str().to_owned(),
            input: model.cost.as_ref().map(|cost| cost.input),
            output: model.cost.as_ref().map(|cost| cost.output),
        })
        .collect()
}

/// The API view of the models a provider row stores.
fn stored(models: &[ai_provider_model::Model]) -> Vec<ProviderModel> {
    models
        .iter()
        .map(|model| ProviderModel {
            id: model.model_id.clone(),
            kind: model.model_type.clone(),
            input: model.cost_input,
            output: model.cost_output,
        })
        .collect()
}

/// The capabilities of a provider pi does not know come from its own catalog: at boot every
/// such provider is asked once, so an upgrade or a new model on the provider's side does not
/// leave `models.json` describing yesterday's models.
pub fn spawn_refresh(state: AppState) {
    tokio::spawn(async move { refresh_catalogs(&state).await });
}

/// The refresh itself, awaitable: no test reaches the network by accident, boot is the caller.
pub async fn refresh_catalogs(state: &AppState) {
    let providers = match repo::list_providers(&state.db).await {
        Ok(providers) => providers,
        Err(error) => {
            tracing::warn!(error = %error, "refreshing the provider catalogs");
            return;
        }
    };
    for provider in providers {
        if providers::is_builtin(&provider.kind) {
            continue;
        }
        let current: Vec<CatalogModel> =
            match repo::provider_models(&state.db, &provider.slug).await {
                Ok(models) => models.iter().map(CatalogModel::from).collect(),
                Err(error) => {
                    tracing::warn!(provider = %provider.slug, error = %error, "reading the models");
                    continue;
                }
            };
        if current.is_empty() {
            continue;
        }
        let reason = format!("refresh the models of {}", provider.slug);
        let key = match stored_key(state, &provider.slug, &reason).await {
            Ok(key) => key,
            Err(error) => {
                tracing::warn!(
                    provider = %provider.slug,
                    error = error.message(),
                    "the stored key does not open the catalog"
                );
                continue;
            }
        };
        let catalog = match fetch_catalog(&provider.kind, &provider.base_url, &key).await {
            Ok(catalog) => catalog,
            Err(error) => {
                tracing::warn!(
                    provider = %provider.slug,
                    error = error.message(),
                    "the catalog did not answer"
                );
                continue;
            }
        };
        // A model the catalog no longer lists keeps what it had: the administrator chose it.
        let models: Vec<CatalogModel> = current
            .into_iter()
            .map(|model| {
                catalog
                    .iter()
                    .find(|entry| entry.id == model.id)
                    .cloned()
                    .unwrap_or(model)
            })
            .collect();
        let (name, kind, url) = (
            provider.name.clone(),
            provider.kind.clone(),
            provider.base_url.clone(),
        );
        if let Err(error) =
            repo::save_provider(&state.db, provider, &name, &kind, &url, &models).await
        {
            tracing::warn!(error = %error, "saving the refreshed catalog");
        }
    }
}

/// The provider's catalog with this key. Every failure is a message for the panel: a refused
/// key, a host that does not list its models, or no answer at all.
async fn fetch_catalog(kind: &str, url: &str, key: &str) -> Result<Vec<CatalogModel>, ApiError> {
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
    let models = providers::catalog(&body);
    if models.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "the provider listed no models",
        ));
    }
    Ok(models)
}

/// Why the request never reached the provider, without the URL the panel already shows: the
/// chain of causes is what tells a refused connection from a timeout.
fn transport_error(error: reqwest::Error) -> ApiError {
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
    ApiError::new(StatusCode::BAD_GATEWAY, message)
}

/// The provider's own words when it explains a refusal; its status otherwise.
fn provider_error(body: &str, status: StatusCode) -> ApiError {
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
    let message = match message {
        Some(message) => format!("the provider answered {status}: {message}"),
        None => format!("the provider answered {status}"),
    };
    ApiError::new(StatusCode::BAD_GATEWAY, message)
}

/// The key of a saved provider, for a request that has to reach the provider again.
async fn stored_key(state: &AppState, slug: &str, reason: &str) -> Result<String, ApiError> {
    let key = state
        .keys
        .read(
            Actor::Service,
            Feature::AiProvider,
            slug,
            Owner::System,
            Module::Pi,
            reason,
        )
        .await?;
    Ok(key.expose().to_owned())
}

async fn view(state: &AppState) -> Result<Vec<ProviderSummary>, ApiError> {
    let providers = repo::list_providers(&state.db)
        .await
        .map_err(ApiError::db)?;
    let models = repo::all_provider_models(&state.db)
        .await
        .map_err(ApiError::db)?;
    let hints = state.keys.hints(Feature::AiProvider, Owner::System).await?;
    Ok(providers
        .iter()
        .map(|provider| {
            let offered: Vec<ai_provider_model::Model> = models
                .iter()
                .filter(|model| model.provider_slug == provider.slug)
                .cloned()
                .collect();
            summary(provider, &hints, &stored(&offered))
        })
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

fn summary(
    provider: &ai_provider::Model,
    hints: &HashMap<String, String>,
    models: &[ProviderModel],
) -> ProviderSummary {
    ProviderSummary {
        slug: provider.slug.clone(),
        name: provider.name.clone(),
        kind: provider.kind.clone(),
        url: provider.base_url.clone(),
        models: models.to_vec(),
        key_hint: hints.get(&provider.slug).cloned(),
    }
}

async fn provider_or_404(state: &AppState, slug: &str) -> Result<ai_provider::Model, ApiError> {
    repo::find_provider(&state.db, slug)
        .await
        .map_err(ApiError::db)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no provider {slug}")))
}
