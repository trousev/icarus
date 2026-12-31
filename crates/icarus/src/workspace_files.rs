//! Workspace file tree and preview for the chat's right panel.
//!
//! Only the signed-in person's own workspace is visible: the same directory pi works in, with
//! symlinks skipped and every path resolved inside it. Listing is lazy, folder by folder; the
//! preview stops at 256 KiB and never renders active content (HTML/SVG/XML) as markup.

use std::path::{Path, PathBuf};

use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use icarus_core::{WorkspaceEntry, WorkspaceListing, WorkspacePreview};
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;

use crate::{access, api_error::ApiError, entity::app_user, http::AppState, local_files};

/// How many entries one folder returns; the rest is left for a later look.
const MAX_ENTRIES: usize = 500;
/// We stop scanning a huge folder after this many entries instead of sorting thousands.
const SCAN_LIMIT: usize = 2000;
/// The beginning of a text file shown in the preview; larger files are truncated.
const PREVIEW_BYTES: usize = 256 * 1024;
/// How many leading bytes decide whether a file looks binary.
const SNIFF_BYTES: usize = 8192;
/// Largest raster image the preview endpoint will read into memory.
const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
/// Service clutter that only gets in the way of the tree.
const SKIPPED: [&str; 3] = [".git", "node_modules", ".DS_Store"];

#[derive(Deserialize, Default)]
pub struct FilesQuery {
    #[serde(default)]
    path: String,
}

/// A relative workspace path without traversal: empty means the workspace root.
fn clean_relative(raw: &str) -> Option<String> {
    if raw.contains('\0') || raw.starts_with('/') {
        return None;
    }
    let mut parts = Vec::new();
    for part in raw.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return None;
        }
        parts.push(part);
    }
    Some(parts.join("/"))
}

/// Whether any component of a relative path is service clutter hidden by the tree.
fn hidden_path(relative: &str) -> bool {
    relative.split('/').any(|part| SKIPPED.contains(&part))
}

/// A single new name for a file or folder, without path separators or hidden service names.
fn clean_name(raw: &str) -> Option<String> {
    let name = raw.trim();
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.len() > 255
        || name.contains(['/', '\\', '\0'])
        || name.chars().any(char::is_control)
        || SKIPPED.contains(&name)
    {
        return None;
    }
    Some(name.to_owned())
}

async fn canonical_root(state: &AppState, user: &app_user::Model, create: bool) -> Option<PathBuf> {
    let base = state
        .config
        .data_dir
        .join("users")
        .join(user.id.to_string());
    let path = base.join("workspace");
    if create {
        tokio::fs::create_dir_all(&path).await.ok()?;
    }
    let canonical_base = tokio::fs::canonicalize(&base).await.ok()?;
    let root = tokio::fs::canonicalize(&path).await.ok()?;
    if root != canonical_base.join("workspace") {
        return None;
    }
    if !tokio::fs::metadata(&root).await.ok()?.is_dir() {
        return None;
    }
    Some(root)
}

async fn open_nofollow(path: &Path) -> std::io::Result<tokio::fs::File> {
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    options.open(path).await
}

/// Resolve `relative` inside the canonical root: no component may be a symlink, and the final
/// canonical path must still be inside the root. The empty path is the root itself.
async fn resolve_inside(root: &Path, relative: &str) -> Option<PathBuf> {
    if relative.is_empty() {
        return Some(root.to_path_buf());
    }
    let mut current = root.to_path_buf();
    for part in relative.split('/') {
        current.push(part);
        let meta = tokio::fs::symlink_metadata(&current).await.ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
    }
    let canonical = tokio::fs::canonicalize(&current).await.ok()?;
    if canonical.starts_with(root) {
        Some(canonical)
    } else {
        None
    }
}

fn sort_entries(entries: &mut [WorkspaceEntry]) {
    entries.sort_by(|left, right| {
        left.dir
            .cmp(&right.dir)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
            .then_with(|| left.name.cmp(&right.name))
    });
}

fn is_markdown_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|extension| matches!(extension.as_str(), "md" | "markdown" | "mdx"))
}

/// `GET /api/workspace/files?path=...`: one folder of the caller's workspace.
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<FilesQuery>,
) -> Result<Json<WorkspaceListing>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let relative =
        clean_relative(&query.path).ok_or_else(|| ApiError::bad_request("invalid folder path"))?;
    let root = canonical_root(&state, &user, true)
        .await
        .ok_or_else(|| ApiError::not_found("workspace not found"))?;
    let dir = resolve_inside(&root, &relative)
        .await
        .ok_or_else(|| ApiError::not_found("folder not found"))?;
    let metadata = tokio::fs::metadata(&dir)
        .await
        .map_err(|_| ApiError::not_found("folder not found"))?;
    if !metadata.is_dir() {
        return Err(ApiError::not_found("folder not found"));
    }

    let mut read_dir = tokio::fs::read_dir(&dir)
        .await
        .map_err(|_| ApiError::not_found("folder not found"))?;
    let mut entries = Vec::new();
    let mut truncated = false;
    while let Some(entry) = read_dir
        .next_entry()
        .await
        .map_err(|_| ApiError::bad_request("could not read the folder"))?
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if SKIPPED.iter().any(|skipped| *skipped == name) {
            continue;
        }
        let file_type = entry
            .file_type()
            .await
            .map_err(|_| ApiError::bad_request("could not read the folder"))?;
        if file_type.is_symlink() || (!file_type.is_file() && !file_type.is_dir()) {
            continue;
        }
        if entries.len() >= SCAN_LIMIT {
            break;
        }
        let file_path = entry.path();
        let size = if file_type.is_file() {
            entry.metadata().await.map(|meta| meta.len()).unwrap_or(0)
        } else {
            0
        };
        let mime = if file_type.is_file() {
            mime_guess::from_path(&file_path)
                .first_or_octet_stream()
                .to_string()
        } else {
            String::new()
        };
        let image = file_type.is_file() && local_files::is_raster_image_mime(&mime);
        let active = file_type.is_file() && local_files::is_active_path(&name, &mime);
        let nested = if relative.is_empty() {
            name.clone()
        } else {
            format!("{relative}/{name}")
        };
        let kind = if file_type.is_dir() {
            "dir"
        } else if image {
            "image"
        } else {
            "file"
        };
        entries.push(WorkspaceEntry {
            name,
            path: nested,
            dir: file_type.is_dir(),
            size,
            kind: kind.to_owned(),
            active,
        });
    }
    sort_entries(&mut entries);
    if entries.len() > MAX_ENTRIES {
        entries.truncate(MAX_ENTRIES);
        truncated = true;
    }
    Ok(Json(WorkspaceListing {
        path: relative,
        entries,
        truncated,
    }))
}

/// Read the beginning of a file and tell text from binary: a NUL or invalid UTF-8 in the head
/// means binary; an incomplete UTF-8 character at the end of a truncated preview is trimmed.
async fn read_preview_text(path: &Path) -> Result<(Option<String>, bool), ()> {
    let mut file = open_nofollow(path).await.map_err(|_| ())?;
    let mut buffer = vec![0u8; PREVIEW_BYTES + 1];
    let mut filled = 0usize;
    while filled < buffer.len() {
        let read = file.read(&mut buffer[filled..]).await.map_err(|_| ())?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    let truncated = filled > PREVIEW_BYTES;
    let bytes = &buffer[..filled.min(PREVIEW_BYTES)];
    let head = &bytes[..bytes.len().min(SNIFF_BYTES)];
    let head_valid = match std::str::from_utf8(head) {
        Ok(_) => true,
        Err(error) => error.error_len().is_none(),
    };
    if head.contains(&0) || !head_valid {
        return Ok((None, false));
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok((Some(text.to_owned()), truncated)),
        Err(error) if error.error_len().is_none() => {
            let text = std::str::from_utf8(&bytes[..error.valid_up_to()])
                .map_err(|_| ())?
                .to_owned();
            Ok((Some(text), truncated))
        }
        Err(_) => Ok((None, false)),
    }
}

/// `GET /api/workspace/file?path=...`: safe preview of one workspace file.
pub async fn preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<FilesQuery>,
) -> Result<Json<WorkspacePreview>, ApiError> {
    let user = access::member(&state, &headers).await?;
    let relative = clean_relative(&query.path)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| ApiError::bad_request("invalid file path"))?;
    if hidden_path(&relative) {
        return Err(ApiError::not_found("file not found"));
    }
    let root = canonical_root(&state, &user, false)
        .await
        .ok_or_else(|| ApiError::not_found("file not found"))?;
    let target = resolve_inside(&root, &relative)
        .await
        .ok_or_else(|| ApiError::not_found("file not found"))?;
    let metadata = tokio::fs::metadata(&target)
        .await
        .map_err(|_| ApiError::not_found("file not found"))?;
    if !metadata.is_file() {
        return Err(ApiError::not_found("file not found"));
    }
    let name = Path::new(&relative)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file")
        .to_owned();
    let mime = mime_guess::from_path(&target)
        .first_or_octet_stream()
        .to_string();
    let active = local_files::is_active_path(&name, &mime);
    if local_files::is_raster_image_mime(&mime) {
        let kind = if metadata.len() > MAX_IMAGE_BYTES {
            "large"
        } else {
            "image"
        };
        return Ok(Json(WorkspacePreview {
            name,
            path: relative,
            mime,
            size: metadata.len(),
            kind: kind.to_owned(),
            active: false,
            text: None,
            truncated: false,
        }));
    }
    let (text, truncated) = read_preview_text(&target)
        .await
        .map_err(|_| ApiError::not_found("file not found"))?;
    let kind = if text.is_none() {
        "binary"
    } else if is_markdown_name(&name) {
        "markdown"
    } else {
        "text"
    };
    Ok(Json(WorkspacePreview {
        name,
        path: relative,
        mime,
        size: metadata.len(),
        kind: kind.to_owned(),
        active,
        text,
        truncated,
    }))
}

#[derive(Deserialize)]
pub struct RenameRequest {
    name: String,
}

/// `PATCH /api/workspace/file?path=...`: rename a workspace file or folder in place.
pub async fn rename(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<FilesQuery>,
    Json(request): Json<RenameRequest>,
) -> Result<StatusCode, ApiError> {
    let user = access::member(&state, &headers).await?;
    let relative = clean_relative(&query.path)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| ApiError::bad_request("invalid file path"))?;
    if hidden_path(&relative) {
        return Err(ApiError::not_found("file not found"));
    }
    let name =
        clean_name(&request.name).ok_or_else(|| ApiError::bad_request("invalid file name"))?;
    let root = canonical_root(&state, &user, false)
        .await
        .ok_or_else(|| ApiError::not_found("file not found"))?;
    let source = resolve_inside(&root, &relative)
        .await
        .ok_or_else(|| ApiError::not_found("file not found"))?;
    let metadata = tokio::fs::symlink_metadata(&source)
        .await
        .map_err(|_| ApiError::not_found("file not found"))?;
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(ApiError::not_found("file not found"));
    }
    let current = source
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| ApiError::bad_request("invalid file path"))?;
    if current == name {
        return Ok(StatusCode::NO_CONTENT);
    }
    let parent = source
        .parent()
        .filter(|parent| parent.starts_with(&root))
        .ok_or_else(|| ApiError::bad_request("invalid file path"))?;
    let target = parent.join(&name);
    match tokio::fs::symlink_metadata(&target).await {
        Ok(_) => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "a file or folder with that name already exists",
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(ApiError::bad_request("could not rename the file")),
    }
    tokio::fs::rename(&source, &target)
        .await
        .map_err(|_| ApiError::bad_request("could not rename the file"))?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/workspace/file?path=...`: remove a workspace file or a folder with everything
/// inside it. Symlinks are never followed and the workspace root itself cannot be removed.
pub async fn remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<FilesQuery>,
) -> Result<StatusCode, ApiError> {
    let user = access::member(&state, &headers).await?;
    let relative = clean_relative(&query.path)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| ApiError::bad_request("invalid file path"))?;
    if hidden_path(&relative) {
        return Err(ApiError::not_found("file not found"));
    }
    let root = canonical_root(&state, &user, false)
        .await
        .ok_or_else(|| ApiError::not_found("file not found"))?;
    let target = resolve_inside(&root, &relative)
        .await
        .ok_or_else(|| ApiError::not_found("file not found"))?;
    let metadata = tokio::fs::symlink_metadata(&target)
        .await
        .map_err(|_| ApiError::not_found("file not found"))?;
    let removed = if metadata.is_dir() {
        tokio::fs::remove_dir_all(&target).await
    } else if metadata.is_file() {
        tokio::fs::remove_file(&target).await
    } else {
        return Err(ApiError::not_found("file not found"));
    };
    removed.map_err(|_| ApiError::bad_request("could not delete the file"))?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/workspace/download?path=...`: one workspace file as an attachment download.
pub async fn download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<FilesQuery>,
) -> Result<Response, ApiError> {
    let user = access::member(&state, &headers).await?;
    let relative = clean_relative(&query.path)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| ApiError::bad_request("invalid file path"))?;
    if hidden_path(&relative) {
        return Err(ApiError::not_found("file not found"));
    }
    let root = canonical_root(&state, &user, false)
        .await
        .ok_or_else(|| ApiError::not_found("file not found"))?;
    let target = resolve_inside(&root, &relative)
        .await
        .ok_or_else(|| ApiError::not_found("file not found"))?;
    let metadata = tokio::fs::metadata(&target)
        .await
        .map_err(|_| ApiError::not_found("file not found"))?;
    if !metadata.is_file() {
        return Err(ApiError::not_found("file not found"));
    }
    let name = Path::new(&relative)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let disposition = HeaderValue::from_str(&local_files::content_disposition(name))
        .unwrap_or_else(|_| HeaderValue::from_static("attachment"));
    let file = open_nofollow(&target)
        .await
        .map_err(|_| ApiError::not_found("file not found"))?;
    let body = axum::body::Body::from_stream(ReaderStream::new(file));
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            ),
            (header::CONTENT_DISPOSITION, disposition),
            (
                header::CONTENT_LENGTH,
                HeaderValue::from_str(&metadata.len().to_string())
                    .unwrap_or_else(|_| HeaderValue::from_static("0")),
            ),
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
        body,
    )
        .into_response())
}

/// `GET /api/workspace/image?path=...`: raster image from the caller's workspace, inline with
/// safe headers and a size cap. This does not go through the artifact-path resolver, so images
/// under `/workspace/artifacts/...` stay ordinary workspace files.
pub async fn image(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<FilesQuery>,
) -> Result<Response, ApiError> {
    let user = access::member(&state, &headers).await?;
    let relative = clean_relative(&query.path)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| ApiError::bad_request("invalid file path"))?;
    if hidden_path(&relative) {
        return Err(ApiError::not_found("image not found"));
    }
    let root = canonical_root(&state, &user, false)
        .await
        .ok_or_else(|| ApiError::not_found("image not found"))?;
    let target = resolve_inside(&root, &relative)
        .await
        .ok_or_else(|| ApiError::not_found("image not found"))?;
    let metadata = tokio::fs::metadata(&target)
        .await
        .map_err(|_| ApiError::not_found("image not found"))?;
    if !metadata.is_file() {
        return Err(ApiError::not_found("image not found"));
    }
    let mime = mime_guess::from_path(&target)
        .first_or_octet_stream()
        .to_string();
    if !local_files::is_raster_image_mime(&mime) {
        return Err(ApiError::not_found("image not found"));
    }
    if metadata.len() > MAX_IMAGE_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "image is too large to preview",
        ));
    }
    let mut file = open_nofollow(&target)
        .await
        .map_err(|_| ApiError::not_found("image not found"))?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.read_to_end(&mut bytes)
        .await
        .map_err(|_| ApiError::not_found("image not found"))?;
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "image is too large to preview",
        ));
    }
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_str(&mime)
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
        bytes,
    )
        .into_response())
}
