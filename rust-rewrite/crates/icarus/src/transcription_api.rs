//! Voice input: turn a browser recording into text with the installation's `transcription` role.
//!
//! The browser owns capture and keeps no audio; this endpoint only passes the bytes to the
//! configured provider and returns the transcript for the composer to show for review.

use axum::{
    Json,
    extract::{FromRequest, Multipart, Request, State},
    http::{HeaderMap, StatusCode, header},
};
use icarus_plugin_api::TranscriptionRequest;
use serde::Serialize;

use crate::{access, api_error::ApiError, http::AppState, keys::Module, model_client::ModelClient};

/// The largest recording accepted; the browser caps a clip at two minutes, far below this.
pub const MAX_AUDIO_BYTES: usize = 25 * 1024 * 1024;

#[derive(Serialize)]
pub struct TranscriptionResponse {
    text: String,
}

struct Audio {
    bytes: axum::body::Bytes,
    mime: String,
}

/// `POST /api/transcribe`: a multipart field `audio` or a raw audio body.
pub async fn transcribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    request: Request,
) -> Result<Json<TranscriptionResponse>, ApiError> {
    access::member(&state, &headers).await?;

    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    let audio = if content_type.starts_with("multipart/form-data") {
        read_multipart(request).await?
    } else {
        let mime = content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_owned();
        check_audio_mime(&mime)?;
        if let Some(length) = headers
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<usize>().ok())
            && length > MAX_AUDIO_BYTES
        {
            return Err(too_large());
        }
        let bytes = axum::body::to_bytes(request.into_body(), MAX_AUDIO_BYTES + 1)
            .await
            .map_err(|error| {
                let message = error.to_string();
                if too_large_message(&message) {
                    too_large()
                } else {
                    ApiError::bad_request(format!("reading the recording: {message}"))
                }
            })?;
        if bytes.len() > MAX_AUDIO_BYTES {
            return Err(too_large());
        }
        Audio { bytes, mime }
    };

    if audio.bytes.is_empty() {
        return Err(ApiError::bad_request("the recording is empty"));
    }

    let request = TranscriptionRequest::new(
        audio.bytes.to_vec(),
        audio.mime.clone(),
        filename_for(&audio.mime),
    );
    let client = ModelClient::new(state.db.clone(), state.keys.clone());
    let text = client
        .transcribe(
            Module::Chat,
            "transcribing voice input in the panel",
            &request,
        )
        .await
        .map_err(|error| {
            let message = error.to_string();
            if message.contains("`transcription` model role is not configured") {
                ApiError::new(
                    StatusCode::PRECONDITION_FAILED,
                    "the transcription model role is not configured: choose a model on the Providers screen",
                )
            } else {
                tracing::warn!(error = %message, "panel transcription failed");
                ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    format!("transcription failed: {message}"),
                )
            }
        })?;

    Ok(Json(TranscriptionResponse { text }))
}

async fn read_multipart(request: Request) -> Result<Audio, ApiError> {
    let mut multipart = Multipart::from_request(request, &())
        .await
        .map_err(|error| ApiError::bad_request(format!("multipart: {error}")))?;
    while let Some(field) = multipart.next_field().await.map_err(|error| {
        let message = error.to_string();
        if too_large_message(&message) {
            too_large()
        } else {
            ApiError::bad_request(format!("multipart: {message}"))
        }
    })? {
        if field.name() != Some("audio") {
            continue;
        }
        let mime = field
            .content_type()
            .map(str::to_owned)
            .unwrap_or_else(|| "application/octet-stream".to_owned());
        let mime = mime
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let bytes = field.bytes().await.map_err(|error| {
            let message = error.to_string();
            if too_large_message(&message) {
                too_large()
            } else {
                ApiError::bad_request(format!("reading the recording: {message}"))
            }
        })?;
        if bytes.len() > MAX_AUDIO_BYTES {
            return Err(too_large());
        }
        check_audio_mime(&mime)?;
        return Ok(Audio { bytes, mime });
    }
    Err(ApiError::bad_request("no audio came in"))
}

fn too_large() -> ApiError {
    ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "the recording is too long")
}

fn too_large_message(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("length limit")
        || message.contains("too large")
        || message.contains("body limit")
}

fn check_audio_mime(mime: &str) -> Result<(), ApiError> {
    if mime.starts_with("audio/") {
        Ok(())
    } else {
        Err(ApiError::bad_request("the recording must be an audio file"))
    }
}

/// A provider-facing filename with an extension that matches the recording type.
fn filename_for(mime: &str) -> String {
    let extension = match mime {
        "audio/webm" => "webm",
        "audio/ogg" => "ogg",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "m4a",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "audio/flac" => "flac",
        _ => "audio",
    };
    format!("voice.{extension}")
}
