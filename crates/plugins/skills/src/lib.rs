//! Skills: classic Agent Skills (`SKILL.md` directories), shared through the engine's object
//! access model and switched on or off personally by each person who can use them.
//!
//! pi loads the catalog from the agent directory and reads the body on demand, so the plugin
//! writes each personally enabled skill as `skills/<name>/SKILL.md` plus its supporting files
//! for the session. The same files are served as static API assets for links from skills and
//! artifacts. Editing an existing skill happens in a workspace working copy: `fetch_skill`
//! copies it to `/workspace/skills/<id>/`, pi edits individual files, and `update_skill` reads
//! the directory back into the published skill.

mod draft;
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
use uuid::Uuid;

use crate::entity::skill::{self, Entity};

pub struct Skills;

static MANIFEST: Manifest = Manifest {
    id: "skills",
    name: "Skills",
    version: "0.5.0",
    description: "Agent skills: reusable SKILL.md instructions with attached files, edited through a workspace working copy and shared with people and groups.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Schema,
        Capability::Objects,
        Capability::Tools,
        Capability::Prompt(PromptPart::Context),
        Capability::Prompt(PromptPart::Rules),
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

const RULES: &str = "Skills are reusable Agent Skills: a `SKILL.md` with frontmatter (`name`, `description`) and instructions, plus optional attached text files such as scripts, styles or templates.
Only skills listed in the catalog are available in a conversation; if a skill is switched off or not listed, do not fetch, read or use it. Create a new skill only when the person explicitly asks you to save or create a reusable procedure as a skill. Never create or modify a skill on your own initiative; ordinary questions and requests do not change skills. To create a new skill, call `skill_writer` with its name, description, instructions and optional attached files.
To change an existing skill or one of its attached files, call `fetch_skill` first with the skill's name or id. It copies the published skill into `/workspace/skills/<skill id>/`: `SKILL.md` holds the frontmatter and instructions, and attached files sit next to it at their relative paths. Read the file with `read`, change only what is needed with `edit` (or create a new attached file with `write`; delete a file you want removed), then call `update_skill` with the skill id printed by `fetch_skill`. `update_skill` publishes the whole working copy directory, so deleting a file there removes that attachment and editing one file leaves the others as they are. Do not resend the whole body or every attachment through `skill_writer` when editing: fetch, edit the needed file, update. Always fetch before editing in this chat: a working copy from an earlier conversation may be stale. A `viewer` role is read-only, so do not try to update it. Keep `name` and `description` in the `SKILL.md` frontmatter as single-line values.";

#[derive(Debug, Deserialize, JsonSchema)]
struct FetchSkillArgs {
    /// The skill name from the catalog, or its id.
    skill: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct UpdateSkillArgs {
    /// The skill id printed by fetch_skill.
    skill_id: String,
}

async fn find_skill(call: &Call, raw: &str) -> Result<skills::Visible> {
    let raw = raw.trim();
    if raw.is_empty() {
        anyhow::bail!("a skill name or id is required");
    }
    let by_id = Uuid::parse_str(raw).ok();
    let rows = skills::visible(call).await?;
    let index = rows
        .iter()
        .position(|entry| entry.row.name == raw)
        .or_else(|| by_id.and_then(|id| rows.iter().position(|entry| entry.row.id == id)))
        .or_else(|| {
            rows.iter()
                .position(|entry| entry.row.name.eq_ignore_ascii_case(raw))
        })
        .ok_or_else(|| anyhow::anyhow!("there is no skill `{raw}` you can access"))?;
    Ok(rows
        .into_iter()
        .nth(index)
        .expect("the index came from rows"))
}

async fn find_skill_by_id(call: &Call, id: Uuid) -> Result<skills::Visible> {
    let rows = skills::visible(call).await?;
    rows.into_iter()
        .find(|entry| entry.row.id == id)
        .ok_or_else(|| anyhow::anyhow!("there is no skill `{id}` you can access"))
}

async fn fetch_skill(args: FetchSkillArgs, call: Call) -> Result<ToolOut> {
    if call.private {
        return Ok(ToolOut::error(
            "This is a private conversation: files and skill state are read-only, so nothing was changed.",
        ));
    }
    if call.access < Access::User || call.user.is_none() {
        return Ok(ToolOut::error("skills are not available to this caller"));
    }
    let entry = match find_skill(&call, &args.skill).await {
        Ok(entry) => entry,
        Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
    };
    if !entry.enabled {
        return Ok(ToolOut::error(format!(
            "the skill \"{}\" is switched off for you; enable it in the Skills panel before editing or using it",
            entry.row.name
        )));
    }
    let (row, version) = match skills::snapshot_for_draft(&call, entry.row.id).await {
        Ok(snapshot) => snapshot,
        Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
    };
    if let Err(error) = draft::materialize(&call, &row, version).await {
        return Ok(ToolOut::error(format!("{error:#}")));
    }
    let names: Vec<String> = match skills::files_map(&row.files) {
        Ok(files) => files.into_keys().collect(),
        Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
    };
    let notes = if names.is_empty() {
        "`SKILL.md` and no attached files".to_owned()
    } else {
        format!("`SKILL.md` and attached files: {}", names.join(", "))
    };
    let access = if entry.role.can_write() {
        ""
    } else {
        " You only have read access, so `update_skill` will refuse changes."
    };
    Ok(ToolOut::text(format!(
        "Fetched skill \"{}\" (id `{}`) into `{}/`: {notes}. Edit the files with `read`/`edit`/`write`, then call `update_skill` with skill_id `{}`.{access}",
        row.name,
        row.id,
        draft::directory(row.id),
        row.id,
    )))
}

async fn update_skill(args: UpdateSkillArgs, call: Call) -> Result<ToolOut> {
    if call.private {
        return Ok(ToolOut::error(
            "This is a private conversation: files and skill state are read-only, so nothing was changed.",
        ));
    }
    if call.access < Access::User || call.user.is_none() {
        return Ok(ToolOut::error("skills are not available to this caller"));
    }
    let id = match Uuid::parse_str(args.skill_id.trim()) {
        Ok(id) => id,
        Err(_) => {
            return Ok(ToolOut::error(format!(
                "`{}` is not a skill id; call `fetch_skill` first and use the id it prints",
                args.skill_id
            )));
        }
    };
    let entry = match find_skill_by_id(&call, id).await {
        Ok(entry) => entry,
        Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
    };
    if !entry.role.can_write() {
        return Ok(ToolOut::error(format!(
            "the skill \"{}\" is read-only for you; nothing was changed",
            entry.row.name
        )));
    }
    if !entry.enabled {
        return Ok(ToolOut::error(format!(
            "the skill \"{}\" is switched off for you; enable it in the Skills panel before editing",
            entry.row.name
        )));
    }
    let parsed = match draft::read(&call, id).await {
        Ok(draft) => draft,
        Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
    };
    let normalized = match skills::normalize(&skills::SkillWrite {
        name: parsed.name,
        trigger: parsed.description,
        text: parsed.body,
        files: Some(parsed.files),
    }) {
        Ok(normalized) => normalized,
        Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
    };
    let before = skills::Snapshot::of_row(&entry.row);
    let (row, version) =
        match skills::update_from_draft(&call, &entry.row, normalized, parsed.base_version).await {
            Ok(result) => result,
            Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
        };
    let after = skills::Snapshot::of_row(&row);
    let refresh_error = draft::materialize(&call, &row, version).await.err();
    let count = row.files.as_object().map_or(0, |files| files.len());
    let files_note = if count == 0 {
        "no attached files".to_owned()
    } else {
        format!("{count} attached file(s)")
    };
    let mut message = if before == after {
        format!(
            "The working copy of skill \"{}\" (id `{}`) matched the published skill; no new version was saved. It has {files_note}.",
            row.name, row.id
        )
    } else {
        format!(
            "Updated skill \"{}\" (id `{}`) with {files_note}. It becomes available to Icarus in the next conversation; the current one keeps its skill catalog.",
            row.name, row.id
        )
    };
    if let Some(error) = refresh_error {
        message.push_str(&format!(
            " The published skill is saved, but the working copy could not be refreshed: {error:#}; call `fetch_skill` before editing again."
        ));
    } else if before != after {
        message.push_str(&format!(
            " The working copy in `{}/` now matches the published skill.",
            draft::directory(row.id)
        ));
    }
    Ok(ToolOut::text(message))
}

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
                "Create a new classic Agent Skill (a SKILL.md with a name, a description of when to use it, instructions, and optional attached text files such as scripts or styles). Use it when the person asks to save a reusable procedure as a skill. To edit an existing skill or its attachments, use fetch_skill and update_skill instead of resending the whole skill.",
            )
            .min_access(Access::User)
            .schema(schema_of::<WriteArgs>())
            .handle(write_skill),
            Tool::write(
                "fetch_skill",
                "Copy a published skill's SKILL.md and attached files into /workspace/skills/<skill id>/ for editing with read, edit and write.",
            )
            .min_access(Access::User)
            .schema(schema_of::<FetchSkillArgs>())
            .handle(fetch_skill),
            Tool::write(
                "update_skill",
                "Publish the edited working copy under /workspace/skills/<skill id>/ back to the skill, replacing its instructions and attachment set with the files in that directory.",
            )
            .min_access(Access::User)
            .schema(schema_of::<UpdateSkillArgs>())
            .handle(update_skill),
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
        let mut sections = Vec::new();
        if !enabled.is_empty() {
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
            sections.push(Section::context("Skills", text).order(40));
        }
        if !call.private {
            sections.push(Section::rules("Skills", RULES));
        }
        sections
    }
}
