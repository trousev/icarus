//! Workspace working copies for editing a skill with pi's built-in file tools.
//!
//! `fetch_skill` copies the published `SKILL.md` and its attachments into
//! `/workspace/skills/<skill id>/`; the model changes individual files with `read`, `edit` and
//! `write`, and `update_skill` reads the whole directory back into the published skill. The
//! working copy also carries a hidden base-version marker so a stale copy cannot silently
//! overwrite a newer version.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::Context;
use icarus_plugin_api::{Call, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

use crate::{
    entity::skill,
    skills::{
        BASE_FILE, FILE_BYTES_LIMIT, FILE_LIMIT, SkillFileInput, files_map, skill_markdown,
        validate_file_path, validate_stored_files,
    },
};

const DIRECTORY: &str = "skills";

/// The model-facing path of one skill's working copy.
pub fn directory(id: Uuid) -> String {
    format!("/workspace/{DIRECTORY}/{id}")
}

async fn host_root(call: &Call, create: bool) -> Result<PathBuf> {
    let workspace = call
        .workspace
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("this call has no chat workspace"))?;
    if create {
        tokio::fs::create_dir_all(workspace).await?;
    }
    let workspace = match tokio::fs::canonicalize(workspace).await {
        Ok(path) => path,
        Err(error) if !create && error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(workspace.join(DIRECTORY));
        }
        Err(error) => return Err(error.into()),
    };
    let root = workspace.join(DIRECTORY);
    match tokio::fs::symlink_metadata(&root).await {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                anyhow::bail!("`/workspace/{DIRECTORY}` must be a regular directory");
            }
            let canonical = tokio::fs::canonicalize(&root).await?;
            if !canonical.starts_with(&workspace) {
                anyhow::bail!("`/workspace/{DIRECTORY}` escapes the workspace");
            }
            Ok(canonical)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if create {
                tokio::fs::create_dir_all(&root).await?;
                let canonical = tokio::fs::canonicalize(&root).await?;
                if !canonical.starts_with(&workspace) {
                    anyhow::bail!("`/workspace/{DIRECTORY}` escapes the workspace");
                }
                Ok(canonical)
            } else {
                Ok(root)
            }
        }
        Err(error) => Err(error.into()),
    }
}

async fn host_directory(call: &Call, id: Uuid, create: bool) -> Result<PathBuf> {
    Ok(host_root(call, create).await?.join(id.to_string()))
}

async fn canonical_inside(root: &Path, path: &Path, shown: &str) -> Result<PathBuf> {
    let canonical = tokio::fs::canonicalize(path)
        .await
        .with_context(|| format!("resolving `{shown}`"))?;
    if !canonical.starts_with(root) {
        anyhow::bail!("`{shown}` escapes the skill working copy");
    }
    Ok(canonical)
}

async fn read_text_nofollow(path: &Path, shown: &str) -> Result<String> {
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    let mut file = options
        .open(path)
        .await
        .with_context(|| format!("reading `{shown}`"))?;
    let mut text = String::new();
    file.read_to_string(&mut text)
        .await
        .with_context(|| format!("reading `{shown}`; skill files must be UTF-8 text"))?;
    Ok(text)
}

async fn write_new_file(path: &Path, content: &[u8], shown: &str) -> Result<()> {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    let mut file = options
        .open(path)
        .await
        .with_context(|| format!("writing `{shown}`"))?;
    file.write_all(content)
        .await
        .with_context(|| format!("writing `{shown}`"))?;
    file.flush()
        .await
        .with_context(|| format!("writing `{shown}`"))?;
    Ok(())
}

async fn write_stage(
    stage: &Path,
    stage_canonical: &Path,
    row: &skill::Model,
    files: &BTreeMap<String, String>,
    version: i64,
) -> Result<()> {
    write_new_file(
        &stage.join("SKILL.md"),
        skill_markdown(row).as_bytes(),
        "SKILL.md",
    )
    .await?;
    write_new_file(
        &stage.join(BASE_FILE),
        format!("{version}\n").as_bytes(),
        BASE_FILE,
    )
    .await?;
    for (path, content) in files {
        let target = stage.join(path);
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent).await?;
            canonical_inside(stage_canonical, parent, path).await?;
        }
        write_new_file(&target, content.as_bytes(), path).await?;
    }
    Ok(())
}

/// Replace `/workspace/skills/<id>/` with the published skill and its base version marker.
/// Everything is validated and staged in a sibling directory before the old copy is swapped out.
pub async fn materialize(call: &Call, row: &skill::Model, version: i64) -> Result<()> {
    let validated = validate_stored_files(&row.files)?;
    let files = files_map(&validated)?;
    let root = host_root(call, true).await?;
    let target = root.join(row.id.to_string());
    let stage = root.join(format!(".{}.tmp-{}", row.id, Uuid::new_v4()));
    tokio::fs::create_dir(&stage)
        .await
        .with_context(|| format!("creating the working copy for `{}`", row.name))?;
    let stage_canonical = match tokio::fs::canonicalize(&stage).await {
        Ok(path) => path,
        Err(error) => {
            let _ = tokio::fs::remove_dir_all(&stage).await;
            return Err(error.into());
        }
    };
    if !stage_canonical.starts_with(&root) {
        let _ = tokio::fs::remove_dir_all(&stage).await;
        anyhow::bail!("the working copy staging directory escapes `/workspace/{DIRECTORY}`");
    }
    if let Err(error) = write_stage(&stage, &stage_canonical, row, &files, version).await {
        let _ = tokio::fs::remove_dir_all(&stage).await;
        return Err(error);
    }

    let backup = root.join(format!(".{}.old-{}", row.id, Uuid::new_v4()));
    let existed = match tokio::fs::symlink_metadata(&target).await {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            let _ = tokio::fs::remove_dir_all(&stage).await;
            return Err(error.into());
        }
    };
    if existed && let Err(error) = tokio::fs::rename(&target, &backup).await {
        let _ = tokio::fs::remove_dir_all(&stage).await;
        return Err(error.into());
    }
    if let Err(error) = tokio::fs::rename(&stage, &target).await {
        if existed {
            let _ = tokio::fs::rename(&backup, &target).await;
        }
        let _ = tokio::fs::remove_dir_all(&stage).await;
        return Err(error.into());
    }
    if existed {
        match tokio::fs::symlink_metadata(&backup).await {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
                let _ = tokio::fs::remove_dir_all(&backup).await;
            }
            Ok(_) => {
                let _ = tokio::fs::remove_file(&backup).await;
            }
            Err(_) => {}
        }
    }
    Ok(())
}

/// The parsed contents of one working copy directory.
pub struct Draft {
    pub base_version: i64,
    pub name: String,
    pub description: String,
    pub body: String,
    pub files: Vec<SkillFileInput>,
}

/// Read `SKILL.md`, the base-version marker and every attachment from `/workspace/skills/<id>/`.
pub async fn read(call: &Call, id: Uuid) -> Result<Draft> {
    let dir = host_directory(call, id, false).await?;
    let shown = directory(id);
    let root = host_root(call, false).await?;
    let root_canonical = match tokio::fs::canonicalize(&root).await {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            anyhow::bail!("the working copy `{shown}/` does not exist; call `fetch_skill` first")
        }
        Err(error) => return Err(error.into()),
    };
    let metadata = match tokio::fs::symlink_metadata(&dir).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            anyhow::bail!("the working copy `{shown}/` does not exist; call `fetch_skill` first")
        }
        Err(error) => return Err(error.into()),
    };
    if metadata.file_type().is_symlink() {
        anyhow::bail!("the working copy `{shown}/` may not be a symlink");
    }
    if !metadata.is_dir() {
        anyhow::bail!("`{shown}` is not a directory");
    }
    let dir = canonical_inside(&root_canonical, &dir, &format!("{shown}/")).await?;

    let markdown_path = dir.join("SKILL.md");
    let markdown_metadata = match tokio::fs::symlink_metadata(&markdown_path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            anyhow::bail!("the working copy `{shown}/` has no `SKILL.md`; call `fetch_skill` first")
        }
        Err(error) => return Err(error.into()),
    };
    if markdown_metadata.file_type().is_symlink() || !markdown_metadata.is_file() {
        anyhow::bail!("`{shown}/SKILL.md` must be a regular file");
    }
    let markdown_canonical = canonical_inside(
        &root_canonical,
        &markdown_path,
        &format!("{shown}/SKILL.md"),
    )
    .await?;
    if !markdown_canonical.starts_with(&dir) {
        anyhow::bail!("`{shown}/SKILL.md` escapes the skill working copy");
    }
    let markdown = read_text_nofollow(&markdown_canonical, &format!("{shown}/SKILL.md")).await?;
    let (name, description, body) = parse_skill_markdown(&markdown)?;

    let base_path = dir.join(BASE_FILE);
    let base_metadata = match tokio::fs::symlink_metadata(&base_path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            anyhow::bail!(
                "the working copy `{shown}/` has no version marker; call `fetch_skill` first"
            )
        }
        Err(error) => return Err(error.into()),
    };
    if base_metadata.file_type().is_symlink() || !base_metadata.is_file() {
        anyhow::bail!("`{shown}/{BASE_FILE}` must be a regular file");
    }
    let base_canonical =
        canonical_inside(&root_canonical, &base_path, &format!("{shown}/{BASE_FILE}")).await?;
    if !base_canonical.starts_with(&dir) {
        anyhow::bail!("`{shown}/{BASE_FILE}` escapes the skill working copy");
    }
    let base_version = read_text_nofollow(&base_canonical, &format!("{shown}/{BASE_FILE}"))
        .await?
        .trim()
        .parse::<i64>()
        .map_err(|_| {
            anyhow::anyhow!(
                "the working copy `{shown}/` has an invalid version marker; call `fetch_skill` first"
            )
        })?;

    let mut files = Vec::new();
    collect_files(&dir, &root_canonical, "", &mut files).await?;
    Ok(Draft {
        base_version,
        name,
        description,
        body,
        files,
    })
}

fn collect_files<'a>(
    dir: &'a Path,
    root: &'a Path,
    relative: &'a str,
    files: &'a mut Vec<SkillFileInput>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        let canonical_dir = canonical_inside(
            root,
            dir,
            if relative.is_empty() {
                "the skill working copy"
            } else {
                relative
            },
        )
        .await?;
        let mut entries = tokio::fs::read_dir(&canonical_dir).await.with_context(|| {
            format!(
                "reading the skill working copy directory `{}`",
                canonical_dir.display()
            )
        })?;
        let mut names = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name().into_string().map_err(|_| {
                anyhow::anyhow!("the skill working copy contains a non-UTF-8 file name")
            })?;
            names.push(name);
        }
        names.sort();
        for name in names {
            let path = if relative.is_empty() {
                name.clone()
            } else {
                format!("{relative}/{name}")
            };
            if relative.is_empty() && (path == "SKILL.md" || path == BASE_FILE) {
                continue;
            }
            validate_file_path(&path)?;
            let host = canonical_dir.join(&name);
            let metadata = tokio::fs::symlink_metadata(&host).await?;
            if metadata.file_type().is_symlink() {
                anyhow::bail!("the skill working copy may not contain symlinks: `{path}`");
            }
            if metadata.is_dir() {
                let child = canonical_inside(root, &host, &path).await?;
                if !child.starts_with(&canonical_dir) {
                    anyhow::bail!("`{path}` escapes the skill working copy");
                }
                collect_files(&child, root, &path, files).await?;
            } else if metadata.is_file() {
                let canonical = canonical_inside(root, &host, &path).await?;
                if !canonical.starts_with(&canonical_dir) {
                    anyhow::bail!("`{path}` escapes the skill working copy");
                }
                if metadata.len() > FILE_BYTES_LIMIT as u64 {
                    anyhow::bail!(
                        "the file `{path}` is larger than {} KiB",
                        FILE_BYTES_LIMIT / 1024
                    );
                }
                if files.len() >= FILE_LIMIT {
                    anyhow::bail!("a skill may have at most {FILE_LIMIT} attached files");
                }
                let content = read_text_nofollow(&canonical, &path).await?;
                files.push(SkillFileInput {
                    path: path.clone(),
                    content,
                });
            } else {
                anyhow::bail!("the skill working copy contains an unsupported entry: `{path}`");
            }
        }
        Ok(())
    })
}

/// Parse the generated `SKILL.md` format: YAML frontmatter with `name` and `description`, then
/// the markdown instructions. Quoted values use JSON/YAML double-quoted or YAML single-quoted
/// scalars; plain values are taken literally.
pub fn parse_skill_markdown(markdown: &str) -> Result<(String, String, String)> {
    let markdown = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);
    let mut lines = Vec::new();
    let mut consumed = 0usize;
    let mut opened = false;
    let mut closed = false;
    for line in markdown.split_inclusive('\n') {
        let trimmed = line.trim_end_matches('\n').trim_end_matches('\r');
        if !opened {
            if trimmed.trim() != "---" {
                anyhow::bail!("`SKILL.md` must start with YAML frontmatter between `---` lines");
            }
            opened = true;
        } else if trimmed.trim() == "---" {
            consumed += line.len();
            closed = true;
            break;
        } else {
            lines.push(trimmed.to_owned());
        }
        consumed += line.len();
    }
    if !opened || !closed {
        anyhow::bail!("`SKILL.md` frontmatter is missing its closing `---` line");
    }
    let body = markdown[consumed..].trim().to_owned();
    let mut name = None;
    let mut description = None;
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((key, raw)) = line.split_once(':') else {
            anyhow::bail!(
                "`SKILL.md` frontmatter line `{line}` must be `name: ...` or `description: ...`"
            );
        };
        let value = parse_scalar(raw.trim()).with_context(|| {
            format!(
                "reading the `{}` line of the `SKILL.md` frontmatter",
                key.trim()
            )
        })?;
        match key.trim() {
            "name" => name = Some(value),
            "description" => description = Some(value),
            _ => {}
        }
    }
    let name = name
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("`SKILL.md` frontmatter needs a `name: ...` line"))?;
    let description = description
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("`SKILL.md` frontmatter needs a `description: ...` line"))?;
    Ok((name, description, body))
}

fn parse_scalar(raw: &str) -> Result<String> {
    if raw.is_empty() {
        return Ok(String::new());
    }
    if raw.starts_with('"') {
        return serde_json::from_str::<String>(raw)
            .map_err(|error| anyhow::anyhow!("invalid double-quoted value: {error}"));
    }
    if let Some(inner) = raw.strip_prefix('\'') {
        let mut value = String::new();
        let mut chars = inner.char_indices().peekable();
        while let Some((index, ch)) = chars.next() {
            if ch == '\'' {
                if matches!(chars.peek(), Some((_, '\''))) {
                    value.push('\'');
                    chars.next();
                } else {
                    let rest = &inner[index + ch.len_utf8()..];
                    if !rest.is_empty() {
                        anyhow::bail!("unexpected text after the single-quoted value");
                    }
                    return Ok(value);
                }
            } else {
                value.push(ch);
            }
        }
        anyhow::bail!("unterminated single-quoted value");
    }
    if raw.starts_with('|') || raw.starts_with('>') {
        anyhow::bail!("multi-line frontmatter values are not supported; keep it on one line");
    }
    Ok(raw.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontmatter_round_trips_generated_markdown() {
        let row = skill::Model {
            id: Uuid::new_v4(),
            owner_id: Uuid::new_v4(),
            name: "recipe-card".to_owned(),
            description: "Use when asked for a \"recipe\": cards, menus\nand lists.".to_owned(),
            body: "Read the attached library.\n\nThen answer.".to_owned(),
            files: serde_json::json!({}),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        let markdown = skill_markdown(&row);
        let (name, description, body) = parse_skill_markdown(&markdown).unwrap();
        assert_eq!(name, row.name);
        assert_eq!(description, row.description);
        assert_eq!(body, row.body);
    }

    #[test]
    fn frontmatter_accepts_plain_single_quoted_and_unknown_fields() {
        let markdown = "---\nname: html-widget\nlicense: MIT\ndescription: 'Use when the person asks for a widget: it''s simple.'\n---\n\nBody stays.\n";
        let (name, description, body) = parse_skill_markdown(markdown).unwrap();
        assert_eq!(name, "html-widget");
        assert_eq!(
            description,
            "Use when the person asks for a widget: it's simple."
        );
        assert_eq!(body, "Body stays.");
    }

    #[test]
    fn frontmatter_accepts_bom_and_crlf() {
        let markdown = "\u{feff}---\r\nname: crlf-skill\r\ndescription: Use with CRLF.\r\n---\r\n\r\nBody line.\r\n";
        let (name, description, body) = parse_skill_markdown(markdown).unwrap();
        assert_eq!(name, "crlf-skill");
        assert_eq!(description, "Use with CRLF.");
        assert_eq!(body, "Body line.");
    }

    #[test]
    fn frontmatter_reports_missing_or_broken_fields() {
        for (markdown, expected) in [
            ("no frontmatter", "must start with YAML frontmatter"),
            ("---\nname: x\n", "missing its closing"),
            ("---\ndescription: x\n---\nbody", "needs a `name"),
            ("---\nname: x\n---\nbody", "needs a `description"),
            ("---\nname: \"x\n---\nbody", "invalid double-quoted"),
            (
                "---\nname: x\ndescription: |\n  multi\n---\nbody",
                "multi-line",
            ),
            (
                "---\nname: x\ndescription: 'a' garbage'\n---\nbody",
                "unexpected text",
            ),
            (
                "---\nname: x\ndescription: 'open\n---\nbody",
                "unterminated",
            ),
        ] {
            let error = format!("{:#}", parse_skill_markdown(markdown).unwrap_err());
            assert!(error.contains(expected), "{markdown:?}: {error}");
        }
    }
}
