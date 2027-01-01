//! The rows, their access rules and the panel's view of them.
//!
//! Sharing uses the engine's object access model: the creator is the owner, and the owner may
//! grant other people and groups read (`viewer`) or write (`editor`) access. Whether a skill is
//! switched on is a personal preference of each person who can see it; a missing preference row
//! means switched on.

use std::collections::{BTreeMap, HashMap};

use chrono::Utc;
use icarus_plugin_api::{Access, Call, ObjectRole, Result};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::entity::{
    skill::{self, Entity},
    skill_preference, skill_version,
};

/// The object kind skills use in the engine's shared access table.
pub const OBJECT_KIND: &str = "skill";

pub const NAME_LIMIT: usize = 64;
pub const DESCRIPTION_LIMIT: usize = 1024;
pub const FILE_LIMIT: usize = 32;
pub const FILE_PATH_LIMIT: usize = 200;
pub const FILE_BYTES_LIMIT: usize = 256 * 1024;
pub const FILES_BYTES_LIMIT: usize = 1024 * 1024;
/// Internal marker written into the workspace working copy with its base version.
pub const BASE_FILE: &str = ".icarus-skill-base";

/// One supporting file as the panel and the skill tool send it.
#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillFileInput {
    /// Relative path inside the skill directory, for example `scripts/helper.py`.
    pub path: String,
    /// UTF-8 text content of the file.
    pub content: String,
}

/// One skill the caller may see, with their role and personal switch.
pub struct Visible {
    pub row: skill::Model,
    pub role: ObjectRole,
    pub enabled: bool,
}

fn personal_enabled(preferences: &HashMap<Uuid, bool>, id: Uuid) -> bool {
    preferences.get(&id).copied().unwrap_or(true)
}

/// Every skill this person may see, with roles and personal switches.
pub async fn visible(call: &Call) -> Result<Vec<Visible>> {
    let user = call.user_id()?;
    let roles = call.objects.roles(OBJECT_KIND).await?;
    let preferences = skill_preference::Entity::find()
        .filter(skill_preference::Column::UserId.eq(user))
        .all(call.db.conn())
        .await?
        .into_iter()
        .map(|row| (row.skill_id, row.enabled))
        .collect::<HashMap<_, _>>();
    let rows = Entity::find()
        .order_by_asc(skill::Column::Name)
        .all(call.db.conn())
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let role = roles.get(&row.id).copied()?;
            let enabled = personal_enabled(&preferences, row.id);
            Some(Visible { row, role, enabled })
        })
        .collect())
}

pub async fn row_for(call: &Call, id: Uuid) -> Result<Visible> {
    visible(call)
        .await?
        .into_iter()
        .find(|entry| entry.row.id == id)
        .ok_or_else(|| anyhow::anyhow!("there is no such skill"))
}

pub fn validate_name(name: &str) -> Result<String> {
    let value = name.trim();
    if value.is_empty() {
        anyhow::bail!("a skill needs a name");
    }
    if value.chars().count() > NAME_LIMIT {
        anyhow::bail!("the name is longer than {NAME_LIMIT} characters");
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        anyhow::bail!("the name may contain only lowercase Latin letters, digits and hyphens");
    }
    if value.starts_with('-') || value.ends_with('-') || value.contains("--") {
        anyhow::bail!("the name must not start or end with a hyphen or contain two in a row");
    }
    Ok(value.to_owned())
}

pub fn validate_description(description: &str) -> Result<String> {
    let value = description.trim();
    if value.is_empty() {
        anyhow::bail!("without a trigger the model skips the skill: describe when to use it");
    }
    if value.chars().count() > DESCRIPTION_LIMIT {
        anyhow::bail!("the trigger is longer than {DESCRIPTION_LIMIT} characters");
    }
    Ok(value.to_owned())
}

pub fn validate_body(body: &str) -> Result<String> {
    let value = body.trim();
    if value.is_empty() {
        anyhow::bail!("a skill needs instructions");
    }
    Ok(value.to_owned())
}

/// A safe relative path inside one skill directory.
pub fn validate_file_path(raw: &str) -> Result<String> {
    let value = raw.trim();
    if value.is_empty() {
        anyhow::bail!("an attached file needs a path");
    }
    if value.len() > FILE_PATH_LIMIT {
        anyhow::bail!("the file path is longer than {FILE_PATH_LIMIT} characters");
    }
    if value.starts_with('/') || value.ends_with('/') {
        anyhow::bail!("a file path must be relative and must not end with a slash");
    }
    if value.contains('\\') || value.contains('\0') {
        anyhow::bail!("a file path may not contain backslashes or NUL");
    }
    for segment in value.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            anyhow::bail!("a file path may not be empty or contain `.` or `..` segments");
        }
        if segment.eq_ignore_ascii_case("SKILL.md") {
            anyhow::bail!("`SKILL.md` is reserved for the skill instructions");
        }
        if segment == BASE_FILE {
            anyhow::bail!("`{BASE_FILE}` is reserved for the working-copy marker");
        }
        if !segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            anyhow::bail!(
                "file paths may contain only Latin letters, digits, `.`, `-`, `_` and `/`"
            );
        }
    }
    Ok(value.to_owned())
}

/// Validate a complete attachment set before anything is written.
pub fn validate_files(files: &[SkillFileInput]) -> Result<Value> {
    if files.len() > FILE_LIMIT {
        anyhow::bail!("a skill may have at most {FILE_LIMIT} attached files");
    }
    let mut map = BTreeMap::new();
    let mut total = 0usize;
    for input in files {
        let path = validate_file_path(&input.path)?;
        if map.contains_key(&path) {
            anyhow::bail!("the file path `{path}` is listed twice");
        }
        let bytes = input.content.len();
        if bytes > FILE_BYTES_LIMIT {
            anyhow::bail!(
                "the file `{path}` is larger than {} KiB",
                FILE_BYTES_LIMIT / 1024
            );
        }
        total += bytes;
        if total > FILES_BYTES_LIMIT {
            anyhow::bail!(
                "attached files are larger than the {} KiB total limit",
                FILES_BYTES_LIMIT / 1024
            );
        }
        map.insert(path, input.content.clone());
    }
    for left in map.keys() {
        for right in map.keys() {
            if left != right && right.starts_with(&format!("{left}/")) {
                anyhow::bail!(
                    "the file `{left}` conflicts with the directory needed for `{right}`"
                );
            }
        }
    }
    let mut object = Map::new();
    for (path, content) in map {
        object.insert(path, Value::String(content));
    }
    Ok(Value::Object(object))
}

/// Re-validate files read from a stored row or a version snapshot.
pub fn validate_stored_files(files: &Value) -> Result<Value> {
    let map = files_map(files)?;
    let inputs: Vec<SkillFileInput> = map
        .into_iter()
        .map(|(path, content)| SkillFileInput { path, content })
        .collect();
    validate_files(&inputs)
}

/// The stored file map, sorted by path.
pub fn files_map(files: &Value) -> Result<BTreeMap<String, String>> {
    let object = files
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("the skill files are not a JSON object"))?;
    let mut map = BTreeMap::new();
    for (path, value) in object {
        let content = value
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("the skill file `{path}` is not text"))?;
        map.insert(path.clone(), content.to_owned());
    }
    Ok(map)
}

// ---------------------------------------------------------------- the panel's shapes

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SkillFileView {
    pub path: String,
    pub content: String,
}

pub fn files_view(files: &Value) -> Vec<SkillFileView> {
    let Some(object) = files.as_object() else {
        return Vec::new();
    };
    let mut entries: Vec<SkillFileView> = object
        .iter()
        .filter_map(|(path, value)| {
            value.as_str().map(|content| SkillFileView {
                path: path.clone(),
                content: content.to_owned(),
            })
        })
        .collect();
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    entries
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillView {
    pub id: Uuid,
    pub name: String,
    pub trigger: String,
    pub text: String,
    #[serde(default)]
    pub files: Vec<SkillFileView>,
    pub role: ObjectRole,
    pub enabled: bool,
    pub can_edit: bool,
    pub can_delete: bool,
    pub can_share: bool,
}

pub fn view(entry: &Visible) -> SkillView {
    SkillView {
        id: entry.row.id,
        name: entry.row.name.clone(),
        trigger: entry.row.description.clone(),
        text: entry.row.body.clone(),
        files: files_view(&entry.row.files),
        role: entry.role,
        enabled: entry.enabled,
        can_edit: entry.role.can_write(),
        can_delete: entry.role.can_write(),
        can_share: entry.role.can_share(),
    }
}

pub async fn views(call: &Call) -> Result<Vec<SkillView>> {
    Ok(visible(call).await?.iter().map(view).collect())
}

// ---------------------------------------------------------------- the form

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillWrite {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub trigger: String,
    #[serde(default)]
    pub text: String,
    /// Omitted keeps the current files on an update; an empty list clears them.
    #[serde(default)]
    pub files: Option<Vec<SkillFileInput>>,
}

/// The normalized row values, before validation against the stored one.
pub struct Normalized {
    pub name: String,
    pub description: String,
    pub body: String,
    /// `None` keeps the current files on an update (or uses none on a create).
    pub files: Option<Value>,
}

pub fn normalize(write: &SkillWrite) -> Result<Normalized> {
    Ok(Normalized {
        name: validate_name(&write.name)?,
        description: validate_description(&write.trigger)?,
        body: validate_body(&write.text)?,
        files: write.files.as_deref().map(validate_files).transpose()?,
    })
}

/// The error the database gives for a taken name is the page's one useful validation message.
pub fn unique_error(error: &sea_orm::DbErr) -> Option<String> {
    let text = error.to_string();
    text.contains("skill_name")
        .then(|| "a skill with this name already exists".to_owned())
}

/// The content a version snapshot restores.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub name: String,
    pub description: String,
    pub body: String,
    pub files: Value,
}

impl Snapshot {
    pub fn of_row(row: &skill::Model) -> Self {
        Self {
            name: row.name.clone(),
            description: row.description.clone(),
            body: row.body.clone(),
            files: row.files.clone(),
        }
    }

    pub fn of_normalized(normalized: &Normalized, files: Value) -> Self {
        Self {
            name: normalized.name.clone(),
            description: normalized.description.clone(),
            body: normalized.body.clone(),
            files,
        }
    }

    pub fn of_version(row: &skill_version::Model) -> Self {
        Self {
            name: row.name.clone(),
            description: row.description.clone(),
            body: row.body.clone(),
            files: row.files.clone(),
        }
    }
}

/// Append a snapshot of the row after a change. The highest version is the current one.
pub async fn record_version<C: ConnectionTrait>(
    conn: &C,
    skill_id: Uuid,
    kind: &str,
    snapshot: &Snapshot,
    author_id: Option<Uuid>,
) -> Result<skill_version::Model> {
    let version = skill_version::Entity::find()
        .filter(skill_version::Column::SkillId.eq(skill_id))
        .order_by_desc(skill_version::Column::Version)
        .one(conn)
        .await?
        .map_or(1, |row| row.version + 1);
    Ok(skill_version::ActiveModel {
        id: Set(Uuid::new_v4()),
        skill_id: Set(skill_id),
        version: Set(version),
        kind: Set(kind.to_owned()),
        name: Set(snapshot.name.clone()),
        description: Set(snapshot.description.clone()),
        body: Set(snapshot.body.clone()),
        files: Set(snapshot.files.clone()),
        author_id: Set(author_id),
        ..Default::default()
    }
    .insert(conn)
    .await?)
}

pub async fn insert(call: &Call, normalized: Normalized) -> Result<skill::Model> {
    let now = Utc::now();
    let user = call.user_id()?;
    let id = Uuid::new_v4();
    let files = normalized
        .files
        .clone()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let txn = call.db.conn().begin().await?;
    let row = skill::ActiveModel {
        id: Set(id),
        owner_id: Set(user),
        name: Set(normalized.name.clone()),
        description: Set(normalized.description.clone()),
        body: Set(normalized.body.clone()),
        files: Set(files.clone()),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(&txn)
    .await
    .map_err(|error| {
        anyhow::anyhow!(
            "{}",
            unique_error(&error).unwrap_or_else(|| error.to_string())
        )
    })?;
    record_version(
        &txn,
        row.id,
        "create",
        &Snapshot::of_normalized(&normalized, files),
        Some(user),
    )
    .await?;
    txn.commit().await?;
    if let Err(error) = call.objects.own(OBJECT_KIND, row.id).await {
        let _ = Entity::delete_by_id(row.id).exec(call.db.conn()).await;
        return Err(error);
    }
    Ok(row)
}

/// The highest stored version number, or zero when a legacy row has no versions.
pub async fn latest_version<C: ConnectionTrait>(conn: &C, skill_id: Uuid) -> Result<i64> {
    let row = skill_version::Entity::find()
        .filter(skill_version::Column::SkillId.eq(skill_id))
        .order_by_desc(skill_version::Column::Version)
        .one(conn)
        .await?;
    Ok(row.map_or(0, |version| i64::from(version.version)))
}

/// One skill row and its current version read under the same row lock, so a workspace copy can
/// be written with matching content and base-version marker.
pub async fn snapshot_for_draft(call: &Call, id: Uuid) -> Result<(skill::Model, i64)> {
    let txn = call.db.conn().begin().await?;
    let row = Entity::find_by_id(id)
        .lock_exclusive()
        .one(&txn)
        .await?
        .ok_or_else(|| anyhow::anyhow!("there is no such skill"))?;
    let version = latest_version(&txn, id).await?;
    txn.commit().await?;
    Ok((row, version))
}

pub async fn update(
    call: &Call,
    row: &skill::Model,
    normalized: Normalized,
) -> Result<skill::Model> {
    Ok(update_with_base(call, row, normalized, None).await?.0)
}

/// Update a skill from a workspace draft, refusing when another change landed since it was
/// fetched. The version check shares the row lock with the write, so it is atomic. Returns the
/// updated row and the version that row corresponds to.
pub async fn update_from_draft(
    call: &Call,
    row: &skill::Model,
    normalized: Normalized,
    base_version: i64,
) -> Result<(skill::Model, i64)> {
    update_with_base(call, row, normalized, Some(base_version)).await
}

async fn update_with_base(
    call: &Call,
    row: &skill::Model,
    normalized: Normalized,
    base_version: Option<i64>,
) -> Result<(skill::Model, i64)> {
    let txn = call.db.conn().begin().await?;
    let current = Entity::find_by_id(row.id)
        .lock_exclusive()
        .one(&txn)
        .await?
        .ok_or_else(|| anyhow::anyhow!("there is no such skill"))?;
    let latest = latest_version(&txn, current.id).await?;
    if let Some(base) = base_version
        && latest != base
    {
        anyhow::bail!(
            "the skill changed since this working copy was fetched (working copy version {base}, current version {latest}); call `fetch_skill` again and redo the edits"
        );
    }
    let files = match normalized.files.clone() {
        Some(files) => files,
        None => current.files.clone(),
    };
    let before = Snapshot::of_row(&current);
    let after = Snapshot::of_normalized(&normalized, files.clone());
    if before == after {
        txn.commit().await?;
        return Ok((current, latest));
    }
    let mut active: skill::ActiveModel = current.into();
    active.name = Set(normalized.name.clone());
    active.description = Set(normalized.description.clone());
    active.body = Set(normalized.body.clone());
    active.files = Set(files);
    active.updated_at = Set(Utc::now());
    let row = active.update(&txn).await.map_err(|error| {
        anyhow::anyhow!(
            "{}",
            unique_error(&error).unwrap_or_else(|| error.to_string())
        )
    })?;
    let version = record_version(&txn, row.id, "update", &after, Some(call.user_id()?)).await?;
    let version = i64::from(version.version);
    txn.commit().await?;
    Ok((row, version))
}

/// Store this person's personal switch. It never touches the sharing grants.
pub async fn set_enabled(call: &Call, skill_id: Uuid, enabled: bool) -> Result<bool> {
    let user = call.user_id()?;
    let existing = skill_preference::Entity::find()
        .filter(skill_preference::Column::SkillId.eq(skill_id))
        .filter(skill_preference::Column::UserId.eq(user))
        .one(call.db.conn())
        .await?;
    match existing {
        Some(row) => {
            let mut active: skill_preference::ActiveModel = row.into();
            active.enabled = Set(enabled);
            active.update(call.db.conn()).await?;
        }
        None => {
            skill_preference::ActiveModel {
                skill_id: Set(skill_id),
                user_id: Set(user),
                enabled: Set(enabled),
            }
            .insert(call.db.conn())
            .await?;
        }
    }
    Ok(enabled)
}

/// Replace the content with a stored version. The current state stays in history, and the
/// restore itself is recorded as a new version.
pub async fn restore(
    call: &Call,
    row: &skill::Model,
    version: &skill_version::Model,
) -> Result<skill::Model> {
    let user = call.user_id()?;
    let name = validate_name(&version.name)?;
    let description = validate_description(&version.description)?;
    let body = validate_body(&version.body)?;
    let files = validate_stored_files(&version.files)?;
    let snapshot = Snapshot {
        name: name.clone(),
        description: description.clone(),
        body: body.clone(),
        files: files.clone(),
    };
    let txn = call.db.conn().begin().await?;
    let current = Entity::find_by_id(row.id)
        .lock_exclusive()
        .one(&txn)
        .await?
        .ok_or_else(|| anyhow::anyhow!("there is no such skill"))?;
    let mut active: skill::ActiveModel = current.into();
    active.name = Set(name);
    active.description = Set(description);
    active.body = Set(body);
    active.files = Set(files);
    active.updated_at = Set(Utc::now());
    let row = active.update(&txn).await.map_err(|error| {
        anyhow::anyhow!(
            "{}",
            unique_error(&error).unwrap_or_else(|| error.to_string())
        )
    })?;
    record_version(&txn, row.id, "restore", &snapshot, Some(user)).await?;
    txn.commit().await?;
    Ok(row)
}

pub async fn remove(call: &Call, id: Uuid) -> Result<()> {
    Entity::delete_by_id(id).exec(call.db.conn()).await?;
    call.objects.forget(OBJECT_KIND, id).await?;
    Ok(())
}

// ---------------------------------------------------------------- the pi skill file

/// `SKILL.md` for one row, with a frontmatter pi parses: JSON strings are valid YAML double
/// quoted scalars, so a colon or quote in the trigger reaches the model unchanged.
pub fn skill_markdown(row: &skill::Model) -> String {
    let name = serde_json::to_string(&row.name).unwrap_or_else(|_| format!("\"{}\"", row.name));
    let description = serde_json::to_string(&row.description)
        .unwrap_or_else(|_| format!("\"{}\"", row.description));
    format!(
        "---\nname: {name}\ndescription: {description}\n---\n\n{}\n",
        row.body.trim()
    )
}

/// The skills this person may use and has personally switched on, as
/// `skills/<name>/SKILL.md` files and their attachments in the agent directory pi reads.
pub async fn session_files(call: &Call) -> Result<Vec<icarus_plugin_api::SessionFile>> {
    if call.access < Access::User || call.user.is_none() {
        return Ok(Vec::new());
    }
    let rows = visible(call).await?;
    let mut files = Vec::new();
    for entry in rows.into_iter().filter(|entry| entry.enabled) {
        let name = &entry.row.name;
        files.push(icarus_plugin_api::SessionFile::new(
            format!("skills/{name}/SKILL.md"),
            skill_markdown(&entry.row),
        ));
        for (path, content) in files_map(&entry.row.files)? {
            let path = validate_file_path(&path)?;
            files.push(icarus_plugin_api::SessionFile::new(
                format!("skills/{name}/{path}"),
                content,
            ));
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(path: &str, content: &str) -> SkillFileInput {
        SkillFileInput {
            path: path.to_owned(),
            content: content.to_owned(),
        }
    }

    #[test]
    fn file_paths_are_safe_relative_paths() {
        for good in ["scripts/helper.py", "styles/card.css", "a/b-c_d.js"] {
            assert_eq!(validate_file_path(good).unwrap(), good);
        }
        for bad in [
            "",
            "/etc/passwd",
            "scripts/",
            "a//b",
            "a/./b",
            "a/../b",
            "a\\b",
            "SKILL.md",
            "nested/skill.md",
            "a b.js",
        ] {
            assert!(validate_file_path(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn file_sets_reject_duplicates_and_prefix_collisions() {
        assert!(validate_files(&[input("scripts/a.py", "one")]).is_ok());
        assert!(validate_files(&[input("a", "one"), input("a", "two")]).is_err());
        assert!(validate_files(&[input("a", "one"), input("a/b", "two")]).is_err());
        assert!(validate_files(&[input("a/b", "one"), input("a", "two")]).is_err());
    }

    #[test]
    fn file_limits_apply() {
        let many: Vec<_> = (0..=FILE_LIMIT)
            .map(|index| input(&format!("f{index}.txt"), "x"))
            .collect();
        assert!(validate_files(&many).is_err());
        assert!(validate_files(&[input("big.txt", &"x".repeat(FILE_BYTES_LIMIT + 1))]).is_err());
    }
}
