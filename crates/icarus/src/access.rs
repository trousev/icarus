//! Access levels: who may do what in the panel.
//!
//! A guest sees only the refusal screen. A user works with their own chats and may read the list
//! of people and groups. An administrator manages people, groups and access levels.

use axum::http::{HeaderMap, StatusCode};

use crate::{
    api_error::ApiError, chat_api::current_user, config::Config, entity::app_user, http::AppState,
    repo,
};

/// The levels themselves live in the contract: a plugin's `Call` carries the same values.
pub use icarus_core::Access;

/// The SSO proxy names the signed-in person. Without the header — `panel.devUser` from config.yaml,
/// and only for a local run: in production there must be no direct access to the port.
pub async fn person(
    db: &sea_orm::DatabaseConnection,
    config: &Config,
    headers: &HeaderMap,
) -> Result<app_user::Model, ApiError> {
    person_optional(db, config, headers).await?.ok_or_else(|| {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            format!(
                "the SSO proxy passed no {} header; for a local run set panel.devUser",
                config.panel_user_header
            ),
        )
    })
}

/// The OpenAI-compatible entry names its caller with this header when the panel identity header
/// is absent. Impersonation rewrites both headers to the target.
pub const API_USER_HEADER: &str = "x-icarus-user-id";

/// The signed-in person, or `None` when the request carries no identity at all. Plugins use
/// this for routes that also refuse anonymous callers themselves while public links are off.
pub async fn person_optional(
    db: &sea_orm::DatabaseConnection,
    config: &Config,
    headers: &HeaderMap,
) -> Result<Option<app_user::Model>, ApiError> {
    let external_id =
        header_value(headers, &config.panel_user_header).or_else(|| config.panel_dev_user.clone());
    person_for_external(db, config, external_id).await
}

/// The `/v1` caller: the panel identity header first, then `x-icarus-user-id`, then
/// `panel.devUser`. The anonymous fallback stays in the OpenAI entry itself.
pub async fn api_person_optional(
    db: &sea_orm::DatabaseConnection,
    config: &Config,
    headers: &HeaderMap,
) -> Result<Option<app_user::Model>, ApiError> {
    let external_id = header_value(headers, &config.panel_user_header)
        .or_else(|| header_value(headers, API_USER_HEADER))
        .or_else(|| config.panel_dev_user.clone());
    person_for_external(db, config, external_id).await
}

fn header_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

async fn person_for_external(
    db: &sea_orm::DatabaseConnection,
    config: &Config,
    external_id: Option<String>,
) -> Result<Option<app_user::Model>, ApiError> {
    let Some(external_id) = external_id else {
        return Ok(None);
    };
    let user = repo::find_or_create_user(db, &external_id, &external_id)
        .await
        .map_err(ApiError::db)?;
    // The development config pins the local profile's level: it is not a real person to promote.
    if config.panel_dev_user.as_deref() == Some(user.external_id.as_str())
        && let Some(role) = &config.panel_dev_role
        && user.role != *role
    {
        return repo::set_user_role(db, user.id, role)
            .await
            .map_err(ApiError::db)
            .map(Some);
    }
    Ok(Some(user))
}

/// A person's level. An unknown role is the least privileged: the check fails closed.
pub fn level(user: &app_user::Model) -> Access {
    Access::parse(&user.role).unwrap_or(Access::Guest)
}

/// The signed-in person, if they may use the panel at all. A guest gets 403.
pub async fn member(state: &AppState, headers: &HeaderMap) -> Result<app_user::Model, ApiError> {
    let user = current_user(state, headers).await?;
    if level(&user) >= Access::User {
        Ok(user)
    } else {
        Err(ApiError::forbidden(
            "no access yet: an administrator has to grant it",
        ))
    }
}

/// The signed-in person, if they are an administrator.
pub async fn admin(state: &AppState, headers: &HeaderMap) -> Result<app_user::Model, ApiError> {
    let user = current_user(state, headers).await?;
    if level(&user) == Access::Admin {
        Ok(user)
    } else {
        Err(ApiError::forbidden("only an administrator can do this"))
    }
}

#[cfg(test)]
mod tests {
    use super::Access;

    #[test]
    fn levels_order_from_guest_to_admin() {
        assert!(Access::Guest < Access::User);
        assert!(Access::User < Access::Admin);
    }

    #[test]
    fn an_unknown_role_is_a_guest() {
        assert_eq!(Access::parse("guest"), Some(Access::Guest));
        assert_eq!(Access::parse("user"), Some(Access::User));
        assert_eq!(Access::parse("admin"), Some(Access::Admin));
        assert_eq!(Access::parse("owner"), None);
        assert_eq!(Access::Admin.role(), "admin");
    }
}
