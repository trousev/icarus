//! Plugin routes: a page's data comes from `/api/plugins/<id>/…`, written by the same person as
//! the page.

use std::sync::Arc;

use async_trait::async_trait;
use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};

use crate::{Call, ChatRef, PromptReport};

/// The state of a plugin's router: the host, as a plugin may use it. A handler asks for its own
/// [`Call`] and the host answers with the caller, their settings and the declared doors.
pub type RouteHost = Arc<dyn RouteEnv>;

#[async_trait]
pub trait RouteEnv: Send + Sync {
    /// The caller's `Call` for this plugin. A guest is refused here, once, for every route.
    async fn call(&self, plugin: &'static str, headers: &HeaderMap) -> Result<Call, RouteError>;

    /// The same, for a route that may answer an anonymous visitor too: no identity gives a call
    /// with `user: None` and `Access::Guest`, which can only read objects shared with anonymous.
    async fn call_optional(
        &self,
        plugin: &'static str,
        headers: &HeaderMap,
    ) -> Result<Call, RouteError>;

    /// A call as a known person without a panel request: for example an OAuth callback that
    /// arrives from a phone browser where the state already names and authenticates the person.
    async fn call_as(&self, plugin: &'static str, user_id: uuid::Uuid) -> Result<Call, RouteError>;

    /// One setting at one scope, for a page that shows what a group resolves to.
    async fn setting_at(
        &self,
        plugin: &'static str,
        key: &str,
        scope: crate::ScopeKind,
        scope_id: Option<uuid::Uuid>,
    ) -> Result<serde_json::Value, RouteError>;

    /// The assembled prompt report for inspection. Requires the calling plugin to declare
    /// `PromptInspect`; never mutates the database or workspace. An unknown or forbidden chat is
    /// the same `chat not found` refusal.
    async fn prompt_report(
        &self,
        call: &Call,
        chat_id: Option<uuid::Uuid>,
    ) -> Result<PromptReport, RouteError>;

    /// The selected chat's metadata for the same inspection, after the same permission check as
    /// [`RouteEnv::prompt_report`]. Returns `None` when no chat was selected.
    async fn prompt_chat(
        &self,
        call: &Call,
        chat_id: Option<uuid::Uuid>,
    ) -> Result<Option<ChatRef>, RouteError>;
}

/// What a plugin route answers with when it refuses: an HTTP status and one message.
#[derive(Debug)]
pub struct RouteError {
    pub status: StatusCode,
    pub message: String,
}

impl RouteError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }
}

impl From<anyhow::Error> for RouteError {
    fn from(error: anyhow::Error) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}"))
    }
}

impl From<sea_orm::DbErr> for RouteError {
    fn from(error: sea_orm::DbErr) -> Self {
        Self::from(anyhow::Error::from(error))
    }
}

impl IntoResponse for RouteError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({ "error": self.message })),
        )
            .into_response()
    }
}

impl Call {
    /// The panel's habit: everything a plugin page does needs a person.
    pub fn require_page(&self, access: icarus_core::Access) -> Result<&Self, RouteError> {
        if self.access >= access {
            Ok(self)
        } else {
            Err(RouteError::forbidden(format!(
                "this needs the access level `{}`",
                access.role()
            )))
        }
    }
}
