//! Skills: classic Agent Skills (`SKILL.md` directories), personal, shared with a group or with
//! everyone, with the same access model as MCP.
//!
//! pi loads the catalog from the agent directory and reads the body on demand, so the plugin
//! writes each switched-on skill as `skills/<name>/SKILL.md` for the session. The switch and the
//! audience live in the plugin's table, like an MCP server's; the model creates one from the chat
//! through `skill_writer`.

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
    version: "0.2.0",
    description: "Agent skills: reusable SKILL.md instructions for one person, a group or everyone.",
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

#[derive(Debug, Deserialize, JsonSchema)]
struct WriteArgs {
    /// The Agent Skills name: lowercase Latin letters, digits and single hyphens (for example `pirate-mode`).
    name: String,
    /// When the model should open the skill: the situation or phrase that calls for it. One or two sentences.
    description: String,
    /// The markdown instructions: steps, constraints and the expected result.
    body: String,
    /// Replace the description and body when the caller already owns a skill with this name.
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
    let existing = Entity::find()
        .filter(skill::Column::Name.eq(&name))
        .one(call.db.conn())
        .await?;
    let row = match existing {
        Some(row) if args.overwrite && row.owner_id == user => {
            skills::update(
                &call,
                &row,
                skills::Normalized {
                    name: name.clone(),
                    description,
                    body,
                    target_kind: row.target_kind.clone(),
                    target_id: row.target_id,
                    enabled: true,
                },
            )
            .await?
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
            skills::insert(
                &call,
                skills::Normalized {
                    name: name.clone(),
                    description,
                    body,
                    target_kind: skills::USER.to_owned(),
                    target_id: Some(user),
                    enabled: true,
                },
            )
            .await?
        }
    };
    Ok(ToolOut::text(format!(
        "Saved the skill `{}` in the personal skills directory. It becomes available to Icarus in the next conversation; the current one keeps its skill catalog.",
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
                "Create a classic Agent Skill (a SKILL.md with a name, a description of when to use it, and instructions). Use it when the person asks to save a reusable procedure as a skill.",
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
        let Ok((rows, _)) = skills::visible_skills(call).await else {
            return Vec::new();
        };
        let enabled: Vec<_> = rows.into_iter().filter(|row| row.enabled).collect();
        if enabled.is_empty() {
            return Vec::new();
        }
        let mut text = String::from(
            "Available skills — reusable instructions for recurring tasks. When the person's request matches a skill's trigger, open its file with the read tool before answering, then follow the instructions in it:\n",
        );
        for row in enabled {
            text.push_str(&format!(
                "- `{}` — {} (read `/agent/skills/{}/SKILL.md`)\n",
                row.name, row.description, row.name
            ));
        }
        vec![Section::context("Skills", text).order(40)]
    }
}
