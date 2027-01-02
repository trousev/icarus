//! The live browser viewer: an SSE stream of Moli screencast JPEG frames for the signed-in
//! owner of a chat, read-only. The panel polls `/api/browser/status` and opens one EventSource.

use std::{convert::Infallible, time::Duration};

use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
    response::sse::{Event, KeepAlive, Sse},
};
use futures_util::{
    StreamExt,
    stream::{self, Stream},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{access, api_error::ApiError, browser::BrowserFrame, http::AppState, repo};

#[derive(Deserialize)]
pub struct ChatQuery {
    chat: Uuid,
}

#[derive(Serialize)]
pub struct BrowserStatus {
    pub active: bool,
}

async fn verify_owner(
    state: &AppState,
    headers: &HeaderMap,
    chat_id: Uuid,
) -> Result<(), ApiError> {
    let user = access::member(state, headers).await?;
    let chat = repo::find_chat(&state.db, chat_id)
        .await
        .map_err(ApiError::db)?
        .ok_or_else(|| ApiError::not_found("browser not found"))?;
    if chat.private || chat.owner_id != user.id {
        return Err(ApiError::not_found("browser not found"));
    }
    Ok(())
}

pub async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ChatQuery>,
) -> Result<Json<BrowserStatus>, ApiError> {
    verify_owner(&state, &headers, query.chat).await?;
    Ok(Json(BrowserStatus {
        active: state.browser.live(query.chat),
    }))
}

pub async fn live(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ChatQuery>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    verify_owner(&state, &headers, query.chat).await?;
    let (last, receiver) = state
        .browser
        .subscribe(query.chat)
        .ok_or_else(|| ApiError::not_found("browser not found"))?;
    let initial: Vec<Result<Event, Infallible>> = last
        .map(|BrowserFrame { jpeg }| Ok(Event::default().data(jpeg)))
        .into_iter()
        .collect();
    let rest = stream::unfold(receiver, |mut receiver| async move {
        loop {
            match receiver.recv().await {
                Ok(BrowserFrame { jpeg }) => {
                    return Some((Ok(Event::default().data(jpeg)), receiver));
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    let stream = stream::iter(initial).chain(rest);
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}
