//! The rows, their access rules and the panel's view of them.
//!
//! A skill has one audience (`user`, `group` or `system`) and one switch, exactly like an MCP
//! server. The switch is global: turning a shared skill on turns it on for everyone it is shared
//! with. The panel shows a switched-off skill as an `off` audience with the previous audience in
//! `resume`, so selecting "off" in the editor and selecting it on the card are the same row state.

use chrono::Utc;
use icarus_plugin_api::{Access, Call, GroupRef, Result};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::entity::{
    skill::{self, Entity},
    skill_version,
};

pub const USER: &str = "user";
pub const GROUP: &str = "group";
pub const SYSTEM: &str = "system";
pub const OFF: &str = "off";

pub const NAME_LIMIT: usize = 64;
pub const DESCRIPTION_LIMIT: usize = 1024;

/// Whether the row is shown to this person at all.
pub fn visible(row: &skill::Model, user: Uuid, groups: &[Uuid]) -> bool {
    if row.owner_id == user {
        return true;
    }
    match row.target_kind.as_str() {
        USER => row.target_id == Some(user),
        GROUP => row.target_id.is_some_and(|id| groups.contains(&id)),
        SYSTEM => true,
        _ => false,
    }
}

/// Who may rewrite the row: its author, the group's members, administrators for a global skill.
pub fn may_edit(row: &skill::Model, user: Uuid, groups: &[Uuid], access: Access) -> bool {
    if row.owner_id == user {
        return true;
    }
    match row.target_kind.as_str() {
        GROUP => row.target_id.is_some_and(|id| groups.contains(&id)),
        SYSTEM => access >= Access::Admin,
        _ => false,
    }
}

/// Which audiences this person may choose at all.
fn may_target(kind: &str, id: Option<Uuid>, user: Uuid, groups: &[Uuid], access: Access) -> bool {
    match kind {
        USER => id == Some(user) || id.is_none(),
        GROUP => id.is_some_and(|id| groups.contains(&id)),
        SYSTEM => access >= Access::Admin,
        _ => false,
    }
}

fn group_ids(groups: &[GroupRef]) -> Vec<Uuid> {
    groups.iter().map(|group| group.id).collect()
}

/// Every skill this person may see, and the groups used for the decision.
pub async fn visible_skills(call: &Call) -> Result<(Vec<skill::Model>, Vec<GroupRef>)> {
    let user = call.user_id()?;
    let groups = call.objects.groups().await?;
    let ids = group_ids(&groups);
    let rows = Entity::find()
        .order_by_asc(skill::Column::Name)
        .all(call.db.conn())
        .await?;
    Ok((
        rows.into_iter()
            .filter(|row| visible(row, user, &ids))
            .collect(),
        groups,
    ))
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
pub struct AccessView {
    #[serde(rename = "type")]
    pub kind: String,
    pub id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume: Option<ResumeView>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ResumeView {
    #[serde(rename = "type")]
    pub kind: String,
    pub id: Option<Uuid>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillView {
    pub id: Uuid,
    pub name: String,
    pub trigger: String,
    pub text: String,
    pub access: AccessView,
    pub enabled: bool,
    pub can_edit: bool,
    pub can_delete: bool,
}

fn audience_view(kind: &str, id: Option<Uuid>, owner: Uuid) -> (String, Option<Uuid>) {
    match kind {
        USER => (USER.to_owned(), Some(id.unwrap_or(owner))),
        GROUP => (GROUP.to_owned(), id),
        SYSTEM => (SYSTEM.to_owned(), None),
        _ => (kind.to_owned(), id),
    }
}

pub fn access_view(
    target_kind: &str,
    target_id: Option<Uuid>,
    owner: Uuid,
    enabled: bool,
) -> AccessView {
    let (kind, id) = audience_view(target_kind, target_id, owner);
    if enabled {
        AccessView {
            kind,
            id,
            resume: None,
        }
    } else {
        AccessView {
            kind: OFF.to_owned(),
            id: None,
            resume: Some(ResumeView { kind, id }),
        }
    }
}

pub fn view(row: &skill::Model, user: Uuid, groups: &[Uuid], access: Access) -> SkillView {
    let editable = may_edit(row, user, groups, access);
    let access = access_view(&row.target_kind, row.target_id, row.owner_id, row.enabled);
    SkillView {
        id: row.id,
        name: row.name.clone(),
        trigger: row.description.clone(),
        text: row.body.clone(),
        access,
        enabled: row.enabled,
        can_edit: editable,
        can_delete: editable,
    }
}

pub async fn views(call: &Call) -> Result<Vec<SkillView>> {
    let user = call.user_id()?;
    let (rows, groups) = visible_skills(call).await?;
    let ids = group_ids(&groups);
    Ok(rows
        .iter()
        .map(|row| view(row, user, &ids, call.access))
        .collect())
}

// ---------------------------------------------------------------- the form

#[derive(Clone, Debug, Deserialize)]
pub struct AccessWrite {
    #[serde(rename = "type", alias = "kind", default = "default_user")]
    pub kind: String,
    #[serde(default)]
    pub id: Option<Uuid>,
    #[serde(default)]
    pub resume: Option<ResumeWrite>,
}

fn default_user() -> String {
    USER.to_owned()
}

#[derive(Clone, Debug, Deserialize)]
pub struct ResumeWrite {
    #[serde(rename = "type", alias = "kind")]
    pub kind: String,
    #[serde(default)]
    pub id: Option<Uuid>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillWrite {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub trigger: String,
    #[serde(default)]
    pub text: String,
    pub access: AccessWrite,
}

/// The normalized row values, before validation against the stored one.
pub struct Normalized {
    pub name: String,
    pub description: String,
    pub body: String,
    pub target_kind: String,
    pub target_id: Option<Uuid>,
    pub enabled: bool,
}

pub fn normalize(
    call: &Call,
    write: &SkillWrite,
    groups: &[GroupRef],
    existing: Option<&skill::Model>,
) -> Result<Normalized> {
    let user = call.user_id()?;
    let name = validate_name(&write.name)?;
    let description = validate_description(&write.trigger)?;
    let body = validate_body(&write.text)?;
    let kind = write.access.kind.trim();
    let (target_kind, target_id, enabled) = if kind == OFF {
        // Switching off keeps the audience it had, either from the browser's remembered one or
        // from the row itself; a brand-new off skill is still personal underneath.
        let fallback = existing.map(|row| (row.target_kind.clone(), row.target_id));
        let (resume_kind, resume_id) = match &write.access.resume {
            Some(resume) => (resume.kind.trim().to_owned(), resume.id),
            None => fallback.unwrap_or_else(|| (USER.to_owned(), Some(user))),
        };
        let kind = match resume_kind.as_str() {
            "" | USER => USER.to_owned(),
            GROUP => GROUP.to_owned(),
            SYSTEM => SYSTEM.to_owned(),
            other => anyhow::bail!("unknown access level `{other}`"),
        };
        let target_id = match kind.as_str() {
            USER => Some(user),
            GROUP => resume_id,
            _ => None,
        };
        let group_ids: Vec<Uuid> = groups.iter().map(|group| group.id).collect();
        if !may_target(&kind, target_id, user, &group_ids, call.access) {
            anyhow::bail!("this person cannot share a skill with that audience");
        }
        (kind, target_id, false)
    } else {
        let kind = match kind {
            "" | USER => USER,
            GROUP => GROUP,
            SYSTEM => SYSTEM,
            other => anyhow::bail!("unknown access level `{other}`"),
        };
        let target_id = match kind {
            USER => Some(user),
            GROUP => Some(
                write
                    .access
                    .id
                    .ok_or_else(|| anyhow::anyhow!("choose a group"))?,
            ),
            _ => None,
        };
        let group_ids: Vec<Uuid> = groups.iter().map(|group| group.id).collect();
        if !may_target(kind, target_id, user, &group_ids, call.access) {
            anyhow::bail!("this person cannot share a skill with that audience");
        }
        (kind.to_owned(), target_id, true)
    };
    Ok(Normalized {
        name,
        description,
        body,
        target_kind,
        target_id,
        enabled,
    })
}

/// The error the database gives for a taken name is the page's one useful validation message.
pub fn unique_error(error: &sea_orm::DbErr) -> Option<String> {
    let text = error.to_string();
    text.contains("skill_name")
        .then(|| "a skill with this name already exists".to_owned())
}

/// The content and audience a version snapshot restores.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub name: String,
    pub description: String,
    pub body: String,
    pub target_kind: String,
    pub target_id: Option<Uuid>,
    pub enabled: bool,
}

impl Snapshot {
    pub fn of_row(row: &skill::Model) -> Self {
        Self {
            name: row.name.clone(),
            description: row.description.clone(),
            body: row.body.clone(),
            target_kind: row.target_kind.clone(),
            target_id: row.target_id,
            enabled: row.enabled,
        }
    }

    pub fn of_normalized(normalized: &Normalized) -> Self {
        Self {
            name: normalized.name.clone(),
            description: normalized.description.clone(),
            body: normalized.body.clone(),
            target_kind: normalized.target_kind.clone(),
            target_id: normalized.target_id,
            enabled: normalized.enabled,
        }
    }

    pub fn of_version(row: &skill_version::Model) -> Self {
        Self {
            name: row.name.clone(),
            description: row.description.clone(),
            body: row.body.clone(),
            target_kind: row.target_kind.clone(),
            target_id: row.target_id,
            enabled: row.enabled,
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
        target_kind: Set(snapshot.target_kind.clone()),
        target_id: Set(snapshot.target_id),
        enabled: Set(snapshot.enabled),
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
        target_kind: Set(normalized.target_kind),
        target_id: Set(normalized.target_id),
        enabled: Set(normalized.enabled),
        created_at: Set(now),
        updated_at: Set(now),
    };
    let row = row.insert(call.db.conn()).await.map_err(|error| {
        anyhow::anyhow!(
            "{}",
            unique_error(&error).unwrap_or_else(|| error.to_string())
        )
    })?;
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
    active.target_kind = Set(normalized.target_kind);
    active.target_id = Set(normalized.target_id);
    active.enabled = Set(normalized.enabled);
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

pub async fn set_enabled(call: &Call, row: &skill::Model, enabled: bool) -> Result<skill::Model> {
    if row.enabled == enabled {
        return Ok(row.clone());
    }
    let mut active: skill::ActiveModel = row.clone().into();
    active.enabled = Set(enabled);
    active.updated_at = Set(Utc::now());
    let row = active.update(call.db.conn()).await?;
    record_version(
        call,
        row.id,
        if enabled { "enable" } else { "disable" },
        &Snapshot::of_row(&row),
        Some(call.user_id()?),
    )
    .await?;
    Ok(row)
}

/// Replace the row with a stored version. The current state stays in history, and the restore
/// itself is recorded as a new version.
pub async fn restore(
    call: &Call,
    row: &skill::Model,
    version: &skill_version::Model,
    groups: &[GroupRef],
) -> Result<skill::Model> {
    let user = call.user_id()?;
    let name = validate_name(&version.name)?;
    let description = validate_description(&version.description)?;
    let body = validate_body(&version.body)?;
    let kind = match version.target_kind.as_str() {
        USER => USER,
        GROUP => GROUP,
        SYSTEM => SYSTEM,
        other => anyhow::bail!("unknown access level `{other}`"),
    };
    let target_id = match kind {
        USER => Some(row.owner_id),
        GROUP => Some(
            version
                .target_id
                .ok_or_else(|| anyhow::anyhow!("choose a group"))?,
        ),
        _ => None,
    };
    let group_ids = group_ids(groups);
    if !may_target(kind, target_id, user, &group_ids, call.access) {
        anyhow::bail!("this person cannot share a skill with that audience");
    }
    if user != row.owner_id && !may_edit(row, user, &group_ids, call.access) {
        anyhow::bail!("this skill is not yours to restore");
    }
    let mut active: skill::ActiveModel = row.clone().into();
    active.name = Set(name);
    active.description = Set(description);
    active.body = Set(body);
    active.target_kind = Set(kind.to_owned());
    active.target_id = Set(target_id);
    active.enabled = Set(version.enabled);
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

/// The skills this person may use and that are switched on, as `skills/<name>/SKILL.md` files in
/// the agent directory pi reads.
pub async fn session_files(call: &Call) -> Result<Vec<icarus_plugin_api::SessionFile>> {
    if call.access < Access::User || call.user.is_none() {
        return Ok(Vec::new());
    }
    let (rows, _) = visible_skills(call).await?;
    Ok(rows
        .into_iter()
        .filter(|row| row.enabled)
        .map(|row| {
            icarus_plugin_api::SessionFile::new(
                format!("skills/{}/SKILL.md", row.name),
                skill_markdown(&row),
            )
        })
        .collect())
}
