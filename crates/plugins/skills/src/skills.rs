//! The rows, their access rules and the panel's view of them.
//!
//! Sharing uses the engine's object access model: the creator is the owner, and the owner may
//! grant other people and groups read (`viewer`) or write (`editor`) access. Whether a skill is
//! switched on is a personal preference of each person who can see it; a missing preference row
//! means switched on.

use std::collections::HashMap;

use chrono::Utc;
use icarus_plugin_api::{Access, Call, ObjectRole, Result};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::entity::{
    skill::{self, Entity},
    skill_preference, skill_version,
};

/// The object kind skills use in the engine's shared access table.
pub const OBJECT_KIND: &str = "skill";

pub const NAME_LIMIT: usize = 64;
pub const DESCRIPTION_LIMIT: usize = 1024;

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

// ---------------------------------------------------------------- the panel's shapes

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillView {
    pub id: Uuid,
    pub name: String,
    pub trigger: String,
    pub text: String,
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
}

/// The normalized row values, before validation against the stored one.
pub struct Normalized {
    pub name: String,
    pub description: String,
    pub body: String,
}

pub fn normalize(write: &SkillWrite) -> Result<Normalized> {
    Ok(Normalized {
        name: validate_name(&write.name)?,
        description: validate_description(&write.trigger)?,
        body: validate_body(&write.text)?,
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
}

impl Snapshot {
    pub fn of_row(row: &skill::Model) -> Self {
        Self {
            name: row.name.clone(),
            description: row.description.clone(),
            body: row.body.clone(),
        }
    }

    pub fn of_normalized(normalized: &Normalized) -> Self {
        Self {
            name: normalized.name.clone(),
            description: normalized.description.clone(),
            body: normalized.body.clone(),
        }
    }

    pub fn of_version(row: &skill_version::Model) -> Self {
        Self {
            name: row.name.clone(),
            description: row.description.clone(),
            body: row.body.clone(),
        }
    }
}

/// Append a snapshot of the row after a change. The highest version is the current one.
pub async fn record_version(
    call: &Call,
    skill_id: Uuid,
    kind: &str,
    snapshot: &Snapshot,
    author_id: Option<Uuid>,
) -> Result<skill_version::Model> {
    let version = skill_version::Entity::find()
        .filter(skill_version::Column::SkillId.eq(skill_id))
        .order_by_desc(skill_version::Column::Version)
        .one(call.db.conn())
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
        author_id: Set(author_id),
        ..Default::default()
    }
    .insert(call.db.conn())
    .await?)
}

pub async fn insert(call: &Call, normalized: Normalized) -> Result<skill::Model> {
    let now = Utc::now();
    let user = call.user_id()?;
    let row = skill::ActiveModel {
        id: Set(Uuid::new_v4()),
        owner_id: Set(user),
        name: Set(normalized.name),
        description: Set(normalized.description),
        body: Set(normalized.body),
        created_at: Set(now),
        updated_at: Set(now),
    };
    let row = row.insert(call.db.conn()).await.map_err(|error| {
        anyhow::anyhow!(
            "{}",
            unique_error(&error).unwrap_or_else(|| error.to_string())
        )
    })?;
    call.objects.own(OBJECT_KIND, row.id).await?;
    record_version(call, row.id, "create", &Snapshot::of_row(&row), Some(user)).await?;
    Ok(row)
}

pub async fn update(
    call: &Call,
    row: &skill::Model,
    normalized: Normalized,
) -> Result<skill::Model> {
    let before = Snapshot::of_row(row);
    let after = Snapshot::of_normalized(&normalized);
    if before == after {
        return Ok(row.clone());
    }
    let mut active: skill::ActiveModel = row.clone().into();
    active.name = Set(normalized.name);
    active.description = Set(normalized.description);
    active.body = Set(normalized.body);
    active.updated_at = Set(Utc::now());
    let row = active.update(call.db.conn()).await.map_err(|error| {
        anyhow::anyhow!(
            "{}",
            unique_error(&error).unwrap_or_else(|| error.to_string())
        )
    })?;
    record_version(
        call,
        row.id,
        "update",
        &Snapshot::of_row(&row),
        Some(call.user_id()?),
    )
    .await?;
    Ok(row)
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
    let mut active: skill::ActiveModel = row.clone().into();
    active.name = Set(name);
    active.description = Set(description);
    active.body = Set(body);
    active.updated_at = Set(Utc::now());
    let row = active.update(call.db.conn()).await.map_err(|error| {
        anyhow::anyhow!(
            "{}",
            unique_error(&error).unwrap_or_else(|| error.to_string())
        )
    })?;
    record_version(call, row.id, "restore", &Snapshot::of_row(&row), Some(user)).await?;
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
    let description = row
        .description
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let name = serde_json::to_string(&row.name).unwrap_or_else(|_| format!("\"{}\"", row.name));
    let description =
        serde_json::to_string(&description).unwrap_or_else(|_| format!("\"{}\"", description));
    format!(
        "---\nname: {name}\ndescription: {description}\n---\n\n{}\n",
        row.body.trim()
    )
}

/// The skills this person may use and has personally switched on, as
/// `skills/<name>/SKILL.md` files in the agent directory pi reads.
pub async fn session_files(call: &Call) -> Result<Vec<icarus_plugin_api::SessionFile>> {
    if call.access < Access::User || call.user.is_none() {
        return Ok(Vec::new());
    }
    let rows = visible(call).await?;
    Ok(rows
        .into_iter()
        .filter(|entry| entry.enabled)
        .map(|entry| {
            icarus_plugin_api::SessionFile::new(
                format!("skills/{}/SKILL.md", entry.row.name),
                skill_markdown(&entry.row),
            )
        })
        .collect())
}
