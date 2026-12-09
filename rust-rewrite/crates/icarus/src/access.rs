//! Access levels: who may do what in the panel.
//!
//! A guest sees only the refusal screen. A user works with their own chats and may read the list
//! of people and groups. An administrator manages people, groups and access levels.

use axum::http::HeaderMap;

use crate::{api_error::ApiError, chat_api::current_user, entity::app_user, http::AppState};

/// Access levels, least privileged first: comparing two levels is the check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    Guest,
    User,
    Admin,
}

impl Access {
    pub fn parse(role: &str) -> Option<Self> {
        match role {
            "guest" => Some(Self::Guest),
            "user" => Some(Self::User),
            "admin" => Some(Self::Admin),
            _ => None,
        }
    }

    pub fn role(self) -> &'static str {
        match self {
            Self::Guest => "guest",
            Self::User => "user",
            Self::Admin => "admin",
        }
    }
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
