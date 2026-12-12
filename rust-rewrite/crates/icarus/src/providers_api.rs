//! AI providers: the panel's provider screen. The key of a provider lives in the vault under
//! `ai_provider` / `<slug>`; this module never returns it, only its hint.

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use icarus_core::{ProviderRole, ProviderSummary};
use serde::Deserialize;

use crate::{
    access,
    api_error::ApiError,
    entity::ai_provider,
    http::AppState,
    keys::{Actor, Feature, Owner},
    providers, repo,
};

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

    let active = repo::active_provider(&state.db)
        .await
        .map_err(ApiError::db)?;
    let roles = repo::model_roles(&state.db).await.map_err(ApiError::db)?;
    let hints = state.keys.hints(Feature::AiProvider, Owner::System).await?;
    Ok((
        StatusCode::CREATED,
        Json(summary(&provider, &hints, active.as_ref(), &roles)),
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

    let active = repo::active_provider(&state.db)
        .await
        .map_err(ApiError::db)?;
    let roles = repo::model_roles(&state.db).await.map_err(ApiError::db)?;
    let hints = state.keys.hints(Feature::AiProvider, Owner::System).await?;
    Ok(Json(summary(&provider, &hints, active.as_ref(), &roles)))
}

pub async fn delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<StatusCode, ApiError> {
    access::admin(&state, &headers).await?;
    let provider = provider_or_404(&state, &slug).await?;

    state.keys.forget(Feature::AiProvider, &slug).await?;
    repo::delete_provider(&state.db, &slug)
        .await
        .map_err(ApiError::db)?;
    // A setting that names a deleted provider must not survive.
    let chosen = repo::setting_text(&state.db, repo::AI_PROVIDER_KEY)
        .await
        .map_err(ApiError::db)?;
    if chosen.as_deref() == Some(provider.slug.as_str()) {
        repo::clear_active_provider(&state.db)
            .await
            .map_err(ApiError::db)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Make pi use this provider.
/// The body of "this model is this role".
#[derive(Deserialize)]
pub struct RoleChoice {
    model: String,
}

/// `PUT /api/providers/{slug}/roles/{role}`: a role is a provider+model pair, so it is set on
/// the pair, not on the provider. Answers with the whole screen: the roles of every provider.
pub async fn set_role(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((slug, role)): Path<(String, String)>,
    Json(choice): Json<RoleChoice>,
) -> Result<Json<Vec<ProviderSummary>>, ApiError> {
    access::admin(&state, &headers).await?;
    let provider = provider_or_404(&state, &slug).await?;
    if role != repo::MAIN_ROLE && role != repo::CHEAP_ROLE {
        return Err(ApiError::bad_request(format!(
            "unknown role `{role}`: main or cheap"
        )));
    }
    let model = choice.model.trim().to_owned();
    if !provider.models().contains(&model) {
        return Err(ApiError::bad_request(
            "the provider does not offer this model",
        ));
    }
    repo::set_model_role(&state.db, &role, &provider.slug, &model)
        .await
        .map_err(ApiError::db)?;
    Ok(Json(view(&state).await?))
}

pub async fn activate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<Json<ProviderSummary>, ApiError> {
    access::admin(&state, &headers).await?;
    let provider = provider_or_404(&state, &slug).await?;
    if provider.models().is_empty() {
        return Err(ApiError::bad_request("the provider has no models to use"));
    }
    repo::activate_provider(&state.db, &provider)
        .await
        .map_err(ApiError::db)?;

    let active = repo::active_provider(&state.db)
        .await
        .map_err(ApiError::db)?;
    let roles = repo::model_roles(&state.db).await.map_err(ApiError::db)?;
    let hints = state.keys.hints(Feature::AiProvider, Owner::System).await?;
    Ok(Json(summary(&provider, &hints, active.as_ref(), &roles)))
}

async fn view(state: &AppState) -> Result<Vec<ProviderSummary>, ApiError> {
    let providers = repo::list_providers(&state.db)
        .await
        .map_err(ApiError::db)?;
    let active = repo::active_provider(&state.db)
        .await
        .map_err(ApiError::db)?;
    let roles = repo::model_roles(&state.db).await.map_err(ApiError::db)?;
    let hints = state.keys.hints(Feature::AiProvider, Owner::System).await?;
    Ok(providers
        .iter()
        .map(|provider| summary(provider, &hints, active.as_ref(), &roles))
        .collect())
}

fn summary(
    provider: &ai_provider::Model,
    hints: &HashMap<String, String>,
    active: Option<&repo::ActiveProvider>,
    roles: &[crate::entity::model_role::Model],
) -> ProviderSummary {
    let model = active
        .filter(|active| active.provider.slug == provider.slug)
        .map(|active| active.model.clone());
    ProviderSummary {
        slug: provider.slug.clone(),
        name: provider.name.clone(),
        kind: provider.kind.clone(),
        url: provider.base_url.clone(),
        models: provider.models(),
        key_hint: hints.get(&provider.slug).cloned(),
        active: model.is_some(),
        roles: roles
            .iter()
            .filter(|role| role.provider_slug == provider.slug)
            .map(|role| ProviderRole {
                role: role.role.clone(),
                model: role.model.clone(),
            })
            .collect(),
        model,
    }
}

async fn provider_or_404(state: &AppState, slug: &str) -> Result<ai_provider::Model, ApiError> {
    repo::find_provider(&state.db, slug)
        .await
        .map_err(ApiError::db)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("no provider {slug}")))
}
