//! Skills: classic Agent Skills (`SKILL.md` directories), shared through the engine's object
//! access model and switched on or off personally by each person who can use them.
//!
//! pi loads the catalog from the agent directory and reads the body on demand, so the plugin
//! writes each personally enabled skill as `skills/<name>/SKILL.md` plus its supporting files
//! for the session. The same files are served as static API assets for links from skills and
//! artifacts.

pub mod entity;
pub mod routes;
pub mod skills;

use axum::Router;
use icarus_plugin_api::{
    ABI, Access, Call, Capability, JsonSchema, Manifest, Migration, PageDef, Plugin, PromptPart,
    Result, RouteHost, Section, SessionFile, Tool, ToolOut, schema_of,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde::Deserialize;

use crate::entity::skill::{self, Entity};

pub struct Skills;

static MANIFEST: Manifest = Manifest {
    id: "skills",
    name: "Skills",
    version: "0.4.0",
    description: "Agent skills: reusable SKILL.md instructions with attached files, shared with people and groups.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Schema,
        Capability::Objects,
        Capability::Tools,
        Capability::Prompt(PromptPart::Context),
        Capability::Ui,
        Capability::Session,
    ],
};

const CREATE_SKILL: &str = "create table skill (
    id uuid primary key,
    owner_id uuid not null references app_user(id) on delete cascade,
    name text not null,
    description text not null default '',
    body text not null default '',
    target_kind text not null default 'user',
    target_id uuid,
    enabled boolean not null default true,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now()
)";

const INDEX_SKILL_NAME: &str = "create unique index skill_name on skill (lower(name))";
const INDEX_SKILL_TARGET: &str = "create index skill_target on skill (target_kind, target_id)";

const SKILL_HISTORY: &str = "create table skill_version (
    id uuid primary key,
    skill_id uuid not null references skill(id) on delete cascade,
    version integer not null,
    kind text not null,
    name text not null,
    description text not null default '',
    body text not null default '',
    target_kind text not null,
    target_id uuid,
    enabled boolean not null,
    author_id uuid references app_user(id) on delete set null,
    created_at timestamptz not null default now(),
    unique (skill_id, version)
);
create index skill_version_skill on skill_version (skill_id, version desc);
insert into skill_version
    (id, skill_id, version, kind, name, description, body, target_kind, target_id, enabled,
     author_id, created_at)
select gen_random_uuid(), id, 1, 'create', name, description, body, target_kind, target_id,
       enabled, owner_id, updated_at
from skill";

const SKILL_FILES: &str = "alter table skill add column files jsonb not null default '{}'::jsonb;
alter table skill_version add column files jsonb not null default '{}'::jsonb";

const SKILL_PERSONAL_ACCESS: &str = "create table skill_preference (
    skill_id uuid not null references skill(id) on delete cascade,
    user_id uuid not null references app_user(id) on delete cascade,
    enabled boolean not null default true,
    primary key (skill_id, user_id)
);
insert into skill_preference (skill_id, user_id, enabled)
select s.id, u.id, false
from skill s
join app_user u on (
    s.owner_id = u.id
    or s.target_kind = 'system'
    or (s.target_kind = 'user' and s.target_id = u.id)
    or (s.target_kind = 'group' and exists (
        select 1 from public.group_member gm
        where gm.group_id = s.target_id and gm.user_id = u.id
    ))
)
where s.enabled = false;
alter table skill drop column target_kind, drop column target_id, drop column enabled;
alter table skill_version drop column target_kind, drop column target_id, drop column enabled";

#[derive(Debug, Deserialize, JsonSchema)]
struct WriteArgs {
    /// The Agent Skills name: lowercase Latin letters, digits and single hyphens (for example `pirate-mode`).
    name: String,
    /// When the model should open the skill: the situation or phrase that calls for it. One or two sentences.
    description: String,
    /// The markdown instructions: steps, constraints and the expected result.
    body: String,
    /// Supporting text files to store with the skill, for example `scripts/helper.py`.
    /// Omit to keep existing attachments when overwriting; pass an empty list to clear them.
    #[serde(default)]
    files: Option<Vec<skills::SkillFileInput>>,
    /// Replace the description, body and files when the caller already owns a skill with this name.
    #[serde(default)]
    overwrite: bool,
}

async fn write_skill(args: WriteArgs, call: Call) -> Result<ToolOut> {
    if call.private {
        return Ok(ToolOut::error(
            "This is a private conversation: files and memory are read-only, so no skill was created.",
        ));
    }
    if call.access < Access::User || call.user.is_none() {
        return Ok(ToolOut::error("skills are not available to this caller"));
    }
    let user = call.user_id()?;
    let name = match skills::validate_name(&args.name) {
        Ok(name) => name,
        Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
    };
    let description = match skills::validate_description(&args.description) {
        Ok(description) => description,
        Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
    };
    let body = match skills::validate_body(&args.body) {
        Ok(body) => body,
        Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
    };
    let files = match &args.files {
        Some(files) => match skills::validate_files(files) {
            Ok(files) => Some(files),
            Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
        },
        None => None,
    };
    let existing = Entity::find()
        .filter(skill::Column::Name.eq(&name))
        .one(call.db.conn())
        .await?;
    let (row, file_note) = match existing {
        Some(row) if args.overwrite && row.owner_id == user => {
            let had_files = row.files.as_object().is_some_and(|files| !files.is_empty());
            let replacing_files = files.is_some();
            let row = skills::update(
                &call,
                &row,
                skills::Normalized {
                    name: name.clone(),
                    description,
                    body,
                    files,
                },
            )
            .await?;
            let count = row.files.as_object().map_or(0, |map| map.len());
            let note = match (replacing_files, count) {
                (true, 0) if had_files => " and cleared its attached files".to_owned(),
                (true, 0) => String::new(),
                (true, count) => format!(" with {count} attached file(s)"),
                (false, 0) => String::new(),
                (false, _) => " and kept its attached files".to_owned(),
            };
            (row, note)
        }
        Some(row) if row.owner_id != user => {
            return Ok(ToolOut::error(format!(
                "the skill `{name}` already exists and belongs to someone else"
            )));
        }
        Some(_) => {
            return Ok(ToolOut::error(format!(
                "the skill `{name}` already exists: pass `overwrite: true` to rewrite it"
            )));
        }
        None => {
            let files = files.unwrap_or_else(|| serde_json::json!({}));
            let row = skills::insert(
                &call,
                skills::Normalized {
                    name: name.clone(),
                    description,
                    body,
                    files: Some(files),
                },
            )
            .await?;
            let count = row.files.as_object().map_or(0, |map| map.len());
            let note = if count == 0 {
                String::new()
            } else {
                format!(" with {count} attached file(s)")
            };
            (row, note)
        }
    };
    Ok(ToolOut::text(format!(
        "Saved the skill `{}`{file_note} in the personal skills directory. It becomes available to Icarus in the next conversation; the current one keeps its skill catalog.",
        row.name
    )))
}

#[icarus_plugin_api::async_trait]
impl Plugin for Skills {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![
            Migration::new("0001_create_skill", CREATE_SKILL),
            Migration::new("0002_skill_name_index", INDEX_SKILL_NAME),
            Migration::new("0003_skill_target_index", INDEX_SKILL_TARGET),
            Migration::new("0004_skill_history", SKILL_HISTORY),
            Migration::new("0005_skill_personal_access", SKILL_PERSONAL_ACCESS),
            Migration::new("0006_skill_files", SKILL_FILES),
        ]
    }

    fn pages(&self) -> Vec<PageDef> {
        vec![PageDef::user("skills")]
    }

    fn router(&self) -> Option<Router<RouteHost>> {
        Some(routes::router())
    }

    fn tools(&self) -> Vec<Tool> {
        vec![
            Tool::write(
                "skill_writer",
                "Create a classic Agent Skill (a SKILL.md with a name, a description of when to use it, instructions, and optional attached text files such as scripts or styles). Use it when the person asks to save a reusable procedure as a skill.",
            )
            .min_access(Access::User)
            .schema(schema_of::<WriteArgs>())
            .handle(write_skill),
        ]
    }

    async fn session_files(&self, call: &Call) -> Result<Vec<SessionFile>> {
        skills::session_files(call).await
    }

    async fn prompt(&self, call: &Call) -> Vec<Section> {
        if call.access < Access::User || call.user.is_none() {
            return Vec::new();
        }
        let Ok(rows) = skills::visible(call).await else {
            return Vec::new();
        };
        let enabled: Vec<_> = rows.into_iter().filter(|entry| entry.enabled).collect();
        if enabled.is_empty() {
            return Vec::new();
        }
        let mut text = String::from(
            "Available skills — reusable instructions for recurring tasks. When the person's request matches a skill's trigger, open its file with the read tool before answering, then follow the instructions in it. Supporting files live next to SKILL.md under `/agent/skills/<name>/`, and the API serves each one at `/api/plugins/skills/data/skills/` followed by the skill name, `/files/`, and the file's relative path:\n",
        );
        for entry in enabled {
            let has_files = entry
                .row
                .files
                .as_object()
                .is_some_and(|files| !files.is_empty());
            let files_note = if has_files {
                "; it has attached files"
            } else {
                ""
            };
            text.push_str(&format!(
                "- `{}` — {} (read `/agent/skills/{}/SKILL.md`{files_note})\n",
                entry.row.name, entry.row.description, entry.row.name
            ));
        }
        vec![Section::context("Skills", text).order(40)]
    }
}
