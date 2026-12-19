//! Impersonation: an administrator views the panel as another person without changing the session.
//!
//! The SSO proxy (or `panel.devUser`) names the real person. While the impersonation cookie is
//! set — and only if that real person is an administrator — the middleware rewrites the identity
//! header, so every handler below sees the target. There is no second session: the real identity
//! stays in the SSO header of this request, and the cookie only names the target.
//!
//! The target's level applies while impersonating, including for a guest: that is how the panel
//! shows exactly what the person would see. Stopping needs no identity — it only clears the
//! cookie — so an administrator can leave even from a guest.

use axum::{
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use uuid::Uuid;

use crate::{
    access::{self, Access},
    api_error::ApiError,
    chat_api::current_user,
    http::AppState,
    repo,
};

/// The cookie that names the person being impersonated.
pub const COOKIE: &str = "icarus_impersonate";

/// What the middleware learned about the request. Present on every request; `impersonating` is
/// set only while an administrator views the panel as somebody else.
#[derive(Clone, Debug, Default)]
pub struct Session {
    pub impersonating: Option<Impersonating>,
}

/// The target of the current impersonation.
#[derive(Clone, Debug)]
pub struct Impersonating {
    pub id: Uuid,
    pub login: String,
    pub display_name: String,
}

pub async fn middleware(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let impersonating = resolve(&state, &mut request).await;
    request.extensions_mut().insert(Session { impersonating });
    next.run(request).await
}

async fn resolve(state: &AppState, request: &mut Request) -> Option<Impersonating> {
    // The panel API and the OpenAI-compatible entry both act as the signed-in person; the start
    // and stop endpoints always see the real person.
    let path = request.uri().path();
    if !(path.starts_with("/api/") || path.starts_with("/v1/"))
        || path.starts_with("/api/impersonation")
    {
        return None;
    }
    let target_id =
        cookie(request.headers(), COOKIE).and_then(|value| Uuid::parse_str(&value).ok())?;
    let real = current_user(state, request.headers()).await.ok()?;
    if access::level(&real) != Access::Admin {
        return None;
    }
    let target = repo::find_user(&state.db, target_id).await.ok()??;
    let name = HeaderName::from_bytes(state.config.panel_user_header.as_bytes()).ok()?;
    let value = HeaderValue::from_str(&target.external_id).ok()?;
    request.headers_mut().insert(name, value.clone());
    request
        .headers_mut()
        .insert(HeaderName::from_static(access::API_USER_HEADER), value);
    Some(Impersonating {
        id: target.id,
        login: target.external_id.clone(),
        display_name: target.display_name,
    })
}

/// Start impersonating: an administrator-only call that sets the cookie.
pub async fn start(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    access::admin(&state, &headers).await?;
    repo::find_user(&state.db, id)
        .await
        .map_err(ApiError::db)?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "user not found"))?;
    Ok((
        StatusCode::NO_CONTENT,
        [(
            header::SET_COOKIE,
            format!("{COOKIE}={id}; Path=/; HttpOnly; SameSite=Lax"),
        )],
    )
        .into_response())
}

/// Stop impersonating. Anybody may clear their own cookie: the panel offers this from the guest
/// screen too, where the target has no rights at all.
pub async fn stop() -> Response {
    (
        StatusCode::NO_CONTENT,
        [(
            header::SET_COOKIE,
            format!("{COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"),
        )],
    )
        .into_response()
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key.trim() == name).then(|| value.trim().to_owned())
    })
}
