//! Local files referenced by an assistant answer: safe resolution and HTTP serving.
//!
//! The model links files as container paths (`/workspace/chart.png`,
//! `/workspace/artifacts/<id>/index.html`, `/sessions/uploads/<id>`). The resolver maps only the
//! allowed roots — the person's workspace, chat attachments they may read, and plugin-owned
//! artifact bundles after the artifact ACL — and never exposes the host filesystem. The panel
//! and Telegram share this one resolver so both channels agree on what is accessible.

use std::path::Path;

use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse, Response},
};
use icarus_plugin_host::Host;
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    access,
    api_error::ApiError,
    chat_api,
    config::Config,
    entity::app_user,
    http::AppState,
    permissions::{self, Viewer},
    plugin_engine, repo,
};

/// A resolved local file, already checked against the caller's access.
#[derive(Clone, Debug)]
pub struct LocalFile {
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

impl LocalFile {
    pub fn is_raster_image(&self) -> bool {
        is_raster_image_mime(&self.mime)
    }

    pub fn is_active(&self) -> bool {
        is_active_path(&self.name, &self.mime)
    }
}

/// Whether a file is active content (HTML/SVG/XML) that must never be rendered inline.
pub fn is_active_path(name: &str, mime: &str) -> bool {
    let mime = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    matches!(
        mime.as_str(),
        "text/html" | "application/xhtml+xml" | "image/svg+xml" | "application/xml" | "text/xml"
    ) || is_active_name(name)
}

pub fn is_raster_image_mime(mime: &str) -> bool {
    matches!(
        mime.split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/avif" | "image/bmp"
    )
}

fn is_active_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|extension| {
            matches!(extension.as_str(), "html" | "htm" | "xhtml" | "svg" | "xml")
        })
}

/// The allowed target forms after normalization.
enum Target {
    Workspace(String),
    Artifact(String),
    Attachment(Uuid),
}

fn parse_target(raw: &str) -> Option<Target> {
    let raw = raw.trim();
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    let raw = raw.strip_prefix("file://").unwrap_or(raw);
    let decoded = percent_decode(raw);
    let path = decoded.trim();
    if path.is_empty() || path.contains('\0') {
        return None;
    }
    if let Some(rest) = path.strip_prefix("/sessions/uploads/") {
        return attachment_target(rest);
    }
    if let Some(rest) = path.strip_prefix("sessions/uploads/") {
        return attachment_target(rest);
    }
    let workspace = path
        .strip_prefix("/workspace/")
        .or_else(|| path.strip_prefix("workspace/"))
        .or_else(|| path.strip_prefix("/workspaces/").map(old_workspace))
        .or_else(|| path.strip_prefix("workspaces/").map(old_workspace));
    if let Some(rest) = workspace {
        let clean = clean_relative(rest)?;
        if let Some(rest) = clean.strip_prefix("artifacts/") {
            let clean = clean_relative(rest)?;
            return Some(Target::Artifact(format!("artifacts/{clean}")));
        }
        return Some(Target::Workspace(clean));
    }
    if let Some(rest) = path
        .strip_prefix("/artifacts/")
        .or_else(|| path.strip_prefix("artifacts/"))
    {
        let clean = clean_relative(rest)?;
        return Some(Target::Artifact(format!("artifacts/{clean}")));
    }
    // An unknown absolute path is never a workspace file. A bare relative path is only a
    // workspace path when the caller passed it to the endpoint directly.
    if path.starts_with('/') {
        return None;
    }
    Some(Target::Workspace(clean_relative(path)?))
}

/// Old multi-workspace path: `/workspaces/<slug>/<relative>` maps to the one remaining
/// workspace's `<relative>`. A single segment is treated as the relative path itself.
fn old_workspace(rest: &str) -> &str {
    match rest.split_once('/') {
        Some((_slug, tail)) if !tail.is_empty() => tail,
        _ => rest,
    }
}

fn attachment_target(rest: &str) -> Option<Target> {
    let rest = rest.trim_matches('/');
    if rest.is_empty() || rest.contains('/') {
        return None;
    }
    let id = Uuid::parse_str(rest).ok()?;
    Some(Target::Attachment(id))
}

fn clean_relative(raw: &str) -> Option<String> {
    let mut parts = Vec::new();
    for part in raw.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.contains('\0') || part.contains('\\') {
            return None;
        }
        parts.push(part);
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = hex(bytes[index + 1]);
            let low = hex(bytes[index + 2]);
            if let (Some(high), Some(low)) = (high, low) {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Why a local file could not be resolved for sending or serving.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileResolveError {
    NotFound,
    TooLarge,
}

/// Resolve a local file for one signed-in person. `None` means missing, forbidden, or not one
/// of the allowed roots — callers answer the same way for all three.
pub async fn resolve_for_user(
    state: &AppState,
    user: &app_user::Model,
    raw: &str,
) -> Option<LocalFile> {
    resolve_for_user_limited(
        state.db.clone(),
        &state.config,
        Some(&state.plugins),
        user,
        raw,
        u64::MAX,
    )
    .await
    .ok()
}

/// Resolve a local file with an explicit byte limit, distinguishing rejection reasons for
/// delivery while sharing the same access rules as the panel. The file is checked against the
/// limit before its bytes are read where the storage allows it.
pub async fn resolve_for_user_limited(
    db: DatabaseConnection,
    config: &Config,
    plugins: Option<&Host>,
    user: &app_user::Model,
    raw: &str,
    max_bytes: u64,
) -> Result<LocalFile, FileResolveError> {
    let target = parse_target(raw).ok_or(FileResolveError::NotFound)?;
    match target {
        Target::Workspace(relative) => {
            let root = config
                .data_dir
                .join("users")
                .join(user.id.to_string())
                .join("workspace");
            let root = tokio::fs::canonicalize(&root)
                .await
                .map_err(|_| FileResolveError::NotFound)?;
            let target = root.join(&relative);
            let canonical = tokio::fs::canonicalize(&target)
                .await
                .map_err(|_| FileResolveError::NotFound)?;
            if !canonical.starts_with(&root) || !canonical.is_file() {
                return Err(FileResolveError::NotFound);
            }
            let metadata = tokio::fs::metadata(&canonical)
                .await
                .map_err(|_| FileResolveError::NotFound)?;
            if metadata.len() > max_bytes {
                return Err(FileResolveError::TooLarge);
            }
            let bytes = tokio::fs::read(&canonical)
                .await
                .map_err(|_| FileResolveError::NotFound)?;
            if bytes.len() as u64 > max_bytes {
                return Err(FileResolveError::TooLarge);
            }
            let name = canonical
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("file")
                .to_owned();
            let mime = mime_guess::from_path(&canonical)
                .first_or_octet_stream()
                .to_string();
            Ok(LocalFile { name, mime, bytes })
        }
        Target::Attachment(id) => {
            let attachment = repo::find_attachment(&db, id)
                .await
                .ok()
                .flatten()
                .ok_or(FileResolveError::NotFound)?;
            let _role = permissions::role_for(
                &db,
                permissions::CHAT,
                attachment.chat_id,
                Viewer::User(user.id),
            )
            .await
            .ok()
            .flatten()
            .ok_or(FileResolveError::NotFound)?;
            let path = chat_api::attachment_path_for(config, attachment.chat_id, attachment.id);
            let metadata = tokio::fs::metadata(&path)
                .await
                .map_err(|_| FileResolveError::NotFound)?;
            if metadata.len() > max_bytes {
                return Err(FileResolveError::TooLarge);
            }
            let bytes = tokio::fs::read(&path)
                .await
                .map_err(|_| FileResolveError::NotFound)?;
            if bytes.len() as u64 > max_bytes {
                return Err(FileResolveError::TooLarge);
            }
            Ok(LocalFile {
                name: attachment.name,
                mime: attachment.mime,
                bytes,
            })
        }
        Target::Artifact(relative) => {
            let plugins = plugins.ok_or(FileResolveError::NotFound)?;
            let caller = plugin_engine::caller(user);
            let file = plugins
                .resolve_local_file(Some(caller), access::level(user), &relative)
                .await
                .ok()
                .flatten()
                .ok_or(FileResolveError::NotFound)?;
            if file.bytes.len() as u64 > max_bytes {
                return Err(FileResolveError::TooLarge);
            }
            Ok(LocalFile {
                name: file.name,
                mime: file.mime,
                bytes: file.bytes,
            })
        }
    }
}

#[derive(Deserialize)]
pub struct FileQuery {
    #[serde(default)]
    path: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileInfo {
    pub name: String,
    pub size: usize,
    pub mime: String,
    /// `image` for raster images the panel may preview, `file` for everything else.
    pub kind: &'static str,
    /// Active content (HTML/SVG/XML) is always presented as a download with a warning.
    pub active: bool,
}

impl FileInfo {
    fn of(file: &LocalFile) -> Self {
        Self {
            name: file.name.clone(),
            size: file.bytes.len(),
            mime: file.mime.clone(),
            kind: if file.is_raster_image() {
                "image"
            } else {
                "file"
            },
            active: file.is_active(),
        }
    }
}

/// `GET /api/chat/image?path=...`: raster images inline; active content and other files are
/// never served through this endpoint.
pub async fn image(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<FileQuery>,
) -> Result<Response, ApiError> {
    let user = access::member(&state, &headers).await?;
    let file = resolve_for_user(&state, &user, &query.path)
        .await
        .filter(LocalFile::is_raster_image)
        .ok_or_else(|| ApiError::not_found("image not found or unavailable"))?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_str(&file.mime)
                    .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
            ),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static("inline"),
            ),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=300"),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("default-src 'none'; sandbox"),
            ),
        ],
        file.bytes,
    )
        .into_response())
}

/// `GET /api/chat/file?path=...`: any resolved file as an attachment download.
pub async fn file(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<FileQuery>,
) -> Result<Response, ApiError> {
    let user = access::member(&state, &headers).await?;
    let file = resolve_for_user(&state, &user, &query.path)
        .await
        .ok_or_else(|| ApiError::not_found("file not found or unavailable"))?;
    let disposition = HeaderValue::from_str(&content_disposition(&file.name))
        .unwrap_or_else(|_| HeaderValue::from_static("attachment"));
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (header::CONTENT_DISPOSITION, disposition),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=60"),
            ),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
            (
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("default-src 'none'; sandbox"),
            ),
        ],
        file.bytes,
    )
        .into_response())
}

/// `GET /api/chat/file/meta?path=...`: name, size, kind and active flag for the panel's chips.
pub async fn meta(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<FileQuery>,
) -> Result<Json<FileInfo>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let file = resolve_for_user(&state, &user, &query.path)
        .await
        .ok_or_else(|| ApiError::not_found("file not found or unavailable"))?;
    Ok(Json(FileInfo::of(&file)))
}

/// Safe download filename: an ASCII fallback plus RFC 5987 UTF-8 encoding for the real name.
pub(crate) fn content_disposition(name: &str) -> String {
    let base = name.rsplit('/').next().unwrap_or(name).trim();
    let base = if base.is_empty() || base == "." || base == ".." {
        "file"
    } else {
        base
    };
    let fallback: String = base
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || " ._-()".contains(ch) {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let fallback = fallback.trim();
    let fallback = if fallback.is_empty() {
        "file"
    } else {
        fallback
    };
    let encoded = percent_encode(base.as_bytes());
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

fn percent_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for byte in bytes {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_forms_map_to_the_one_workspace() {
        assert!(
            matches!(parse_target("/workspace/chart.png"), Some(Target::Workspace(p)) if p == "chart.png")
        );
        assert!(
            matches!(parse_target("workspace/a/b.css"), Some(Target::Workspace(p)) if p == "a/b.css")
        );
        assert!(
            matches!(parse_target("/workspaces/talk/chart.png"), Some(Target::Workspace(p)) if p == "chart.png")
        );
        assert!(
            matches!(parse_target("file:///workspace/a%20b.txt"), Some(Target::Workspace(p)) if p == "a b.txt")
        );
        assert!(matches!(
            parse_target("/workspace/artifacts/abc/index.html"),
            Some(Target::Artifact(_))
        ));
        let id = Uuid::new_v4();
        assert!(matches!(
            parse_target(&format!("/sessions/uploads/{id}")),
            Some(Target::Attachment(_))
        ));
    }

    #[test]
    fn traversal_and_foreign_paths_are_rejected() {
        assert!(parse_target("/workspace/../secret").is_none());
        assert!(parse_target("/workspace/%2e%2e/secret").is_none());
        assert!(parse_target("/etc/passwd").is_none());
        assert!(parse_target("/workspace/a\\..\\b").is_none());
        assert!(parse_target("").is_none());
    }

    #[test]
    fn active_content_and_raster_images_are_classified() {
        assert!(is_raster_image_mime("image/png"));
        assert!(!is_raster_image_mime("image/svg+xml"));
        assert!(
            LocalFile {
                name: "a.svg".into(),
                mime: "image/svg+xml".into(),
                bytes: vec![]
            }
            .is_active()
        );
        assert!(
            LocalFile {
                name: "a.html".into(),
                mime: "text/plain".into(),
                bytes: vec![]
            }
            .is_active()
        );
        assert!(
            !LocalFile {
                name: "a.txt".into(),
                mime: "text/plain".into(),
                bytes: vec![]
            }
            .is_active()
        );
    }

    #[test]
    fn download_header_escapes_names() {
        let header = content_disposition("café \"final\".pdf");
        assert!(header.starts_with("attachment; filename=\""));
        assert!(header.contains("filename*=UTF-8''"));
        assert!(HeaderValue::from_str(&header).is_ok());
    }
}
