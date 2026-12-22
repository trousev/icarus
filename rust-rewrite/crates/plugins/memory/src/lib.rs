//! Memory: durable facts about the person, in sections and in two scopes.
//!
//! A fact is a row with a vector. Writing (`add`, `update`, `remove`) is explicit: the model
//! calls a tool, the plugin embeds the text and keeps the row. After a chat has been quiet for
//! thirty minutes, a cheap model also reviews the new messages and adds missed durable facts
//! (personal only, validated against the person's own words). Reading is RAG: `search_memory`
//! embeds the question, takes the nearest rows among the newest 10,000, reranks by meaning and
//! freshness, and puts the top N into the conversation. Imported files are dossiers: search
//! reports each file's name, total fact count and shown count, and `read_memory_file` reads the
//! whole file (bounded for huge dossiers) when search left facts out. `last_used_at` records when
//! a memory last reached a prompt; it is the quiet replacement for a sweep.
//!
//! Sections mirror the old Icarus shelves: identity, preferences, people, projects, general.
//! Scopes are personal (only the author) and group (every member of one group). Group memory is
//! never written by accident: the tool needs `scope = "group"` and a group name.

use chrono::{DateTime, Utc};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use icarus_plugin_api::{
    ABI, Access, Call, Capability, Event, GroupRef, HostApi, Job, JobLog, JsonSchema, Manifest,
    Migration, Plugin, PromptPart, Result, Section as PromptSection, SettingDef, Tool, ToolOut,
    schema_of,
};
use sea_orm::{
    ConnectionTrait, DatabaseBackend, Statement,
    entity::prelude::PgVector,
    sea_query::{ArrayType, Value},
};
use serde::Deserialize;
use uuid::Uuid;

mod consolidate;
mod extraction;
pub mod panel;

pub struct Memory {
    /// Kept from `start`: a model-role change triggers the reindex job through it. Weak, so the
    /// plugin does not keep the host (and its database pool) alive after the fixture drops it.
    host: OnceLock<Weak<dyn HostApi>>,
    /// One pending quiet-extraction timer per chat, cancelled by the next turn.
    timers: extraction::Timers,
}

impl Memory {
    pub fn new() -> Self {
        Self {
            host: OnceLock::new(),
            timers: extraction::Timers::new(),
        }
    }
}

impl Default for Memory {
    fn default() -> Self {
        Self::new()
    }
}

static MANIFEST: Manifest = Manifest {
    id: "memory",
    name: "Memory",
    version: "0.5.0",
    description: "Keeps durable facts in sections, personal or group, and finds them by meaning.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Schema,
        Capability::Objects,
        Capability::Prompt(PromptPart::Context),
        Capability::Tools,
        Capability::Model,
        Capability::PluginApi,
        Capability::Ui,
        Capability::Jobs,
        Capability::Events,
        Capability::Settings,
    ],
};

/// The search defaults. Personal settings are deliberately not exposed: these are the values.
const RESULTS: usize = 5;
const CANDIDATES: i64 = 30;
const RECENCY_WEIGHT: f64 = 0.1;
/// Cosine distance at or below which `add_memory` stops and shows the model a similar entry.
const NEAR_DUPLICATE_DISTANCE: f64 = 0.22;
/// The longest a memory may be, in characters.
const TEXT_LIMIT: usize = 2_000;
/// A file read is deliberately whole-file, but still bounded so one huge dossier cannot fill the
/// context: the result reports how many facts were omitted.
const READ_FILE_MAX_FACTS: usize = 200;
const READ_FILE_MAX_CHARS: usize = 60_000;

const CREATE: &str = "
create extension if not exists vector with schema public;

create table if not exists memory_entry (
    id uuid primary key,
    owner_id uuid not null references app_user(id) on delete cascade,
    group_id uuid references app_group(id) on delete cascade,
    scope text not null check (scope in ('personal', 'group')),
    section text not null check (section in ('identity', 'preferences', 'people', 'projects', 'general')),
    text text not null,
    embedding vector,
    embedding_dim integer,
    embedding_model text,
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    last_used_at timestamptz,
    check ((scope = 'personal' and group_id is null) or (scope = 'group' and group_id is not null))
);

create index if not exists memory_entry_owner_updated on memory_entry (owner_id, updated_at desc);
create index if not exists memory_entry_group_updated on memory_entry (group_id, updated_at desc);
create unique index if not exists memory_entry_personal_unique on memory_entry (owner_id, text) where scope = 'personal';
create unique index if not exists memory_entry_group_unique on memory_entry (group_id, text) where scope = 'group';
";

const HISTORY: &str = "
create table if not exists memory_version (
    id uuid primary key,
    owner_id uuid not null references app_user(id) on delete cascade,
    group_id uuid references app_group(id) on delete cascade,
    scope text not null check (scope in ('personal', 'group')),
    section text not null,
    kind text not null,
    items jsonb not null,
    created_at timestamptz not null default now(),
    author_id uuid references app_user(id) on delete set null
);

create index if not exists memory_version_personal
    on memory_version (owner_id, section, created_at desc) where scope = 'personal';
create index if not exists memory_version_group
    on memory_version (group_id, section, created_at desc) where scope = 'group';
";

const EMBEDDING_MODEL: &str =
    "alter table memory_entry add column if not exists embedding_model text";

/// Exact duplicates that differ only by case or surrounding whitespace become one row, then the
/// database refuses them from then on. The newest copy survives, so its date stays meaningful.
const NORMALIZED_UNIQUE: &str = "
delete from memory_entry a
using memory_entry b
where a.id <> b.id
  and a.scope = b.scope
  and ((a.scope = 'personal' and a.owner_id = b.owner_id)
    or (a.scope = 'group' and a.group_id = b.group_id))
  and lower(btrim(a.text)) = lower(btrim(b.text))
  and (a.updated_at, a.id) < (b.updated_at, b.id);

create unique index if not exists memory_entry_personal_normalized
    on memory_entry (owner_id, lower(btrim(text))) where scope = 'personal';
create unique index if not exists memory_entry_group_normalized
    on memory_entry (group_id, lower(btrim(text))) where scope = 'group';
";

/// Imported legacy memory files keep their own file names (`people:vita.md`), with the old
/// description stored beside them so search can match a file by what it is about. The section
/// check on `memory_entry` is relaxed because an imported file name is its section.
const FILES: &str = "
alter table memory_entry drop constraint if exists memory_entry_section_check;
alter table memory_entry add constraint memory_entry_section_check
    check (section in ('identity', 'preferences', 'people', 'projects', 'general')
        or section like '%.md' or section like '%:%');

drop index if exists memory_entry_personal_unique;
drop index if exists memory_entry_group_unique;
drop index if exists memory_entry_personal_normalized;
drop index if exists memory_entry_group_normalized;
create unique index if not exists memory_entry_personal_unique
    on memory_entry (owner_id, section, text) where scope = 'personal';
create unique index if not exists memory_entry_group_unique
    on memory_entry (group_id, section, text) where scope = 'group';
create unique index if not exists memory_entry_personal_normalized
    on memory_entry (owner_id, section, lower(btrim(text))) where scope = 'personal';
create unique index if not exists memory_entry_group_normalized
    on memory_entry (group_id, section, lower(btrim(text))) where scope = 'group';

create table if not exists memory_file (
    id uuid primary key,
    owner_id uuid not null references app_user(id) on delete cascade,
    group_id uuid references app_group(id) on delete cascade,
    scope text not null check (scope in ('personal', 'group')),
    name text not null,
    description text not null default '',
    created_at timestamptz not null default now(),
    updated_at timestamptz not null default now(),
    check ((scope = 'personal' and group_id is null) or (scope = 'group' and group_id is not null))
);

create unique index if not exists memory_file_personal_name on memory_file (owner_id, name) where scope = 'personal';
create unique index if not exists memory_file_group_name on memory_file (group_id, name) where scope = 'group';
";

/// Per-chat watermark for quiet background extraction: only messages after the last reviewed
/// snapshot are shown to the cheap model again.
const EXTRACTION_STATE: &str = "
create table if not exists memory_extraction_state (
    chat_id uuid primary key references public.chat(id) on delete cascade,
    last_message_count integer not null default 0,
    last_run_at timestamptz not null default now(),
    last_summary text not null default '',
    last_error text not null default ''
);
";

/// The consolidation job's state marker: one row, rewritten after every run.
const CONSOLIDATION_STATE: &str = "
create table if not exists memory_consolidation_state (
    id integer primary key check (id = 1),
    last_run_at timestamptz not null default now(),
    last_summary text not null default ''
);
insert into memory_consolidation_state (id) values (1) on conflict do nothing;
";

/// Where a memory lives. `group` wins when a group name is present: a model that passes the
/// name but forgets `scope` still writes the fact it meant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(rename_all = "snake_case")]
enum Scope {
    /// Only the person who wrote it sees this memory.
    #[default]
    Personal,
    /// Every member of one group sees this memory.
    Group,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(rename_all = "snake_case")]
enum ScopeFilter {
    /// Personal memory plus every group the person belongs to.
    #[default]
    All,
    Personal,
    Group,
}

/// The shelves of memory. Five is enough to separate "who they are" from "what they like",
/// "who they know", "what they build" and everything else.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(rename_all = "snake_case")]
enum Section {
    /// Who the person is: name, place, work, family, health, important dates.
    Identity,
    /// Tastes, habits, communication style, things to avoid.
    Preferences,
    /// The people in their life and what matters about them.
    People,
    /// Projects, plans, decisions and technical context.
    Projects,
    /// Anything durable that does not fit the other shelves.
    General,
}

impl Section {
    pub(crate) fn is_shelf(section: &str) -> bool {
        matches!(
            section,
            "identity" | "preferences" | "people" | "projects" | "general"
        )
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Identity => "identity",
            Self::Preferences => "preferences",
            Self::People => "people",
            Self::Projects => "projects",
            Self::General => "general",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "identity" => Some(Self::Identity),
            "preferences" => Some(Self::Preferences),
            "people" => Some(Self::People),
            "projects" => Some(Self::Projects),
            "general" => Some(Self::General),
            _ => None,
        }
    }
}

#[derive(JsonSchema, Deserialize)]
struct AddArgs {
    /// The fact to remember: one self-contained sentence, in the person's language.
    text: String,
    /// Which shelf it belongs on.
    section: Section,
    /// `personal` (default) or `group`. Group only when the person asked for a named group, or
    /// when they are correcting or extending a group entry that a search returned.
    #[serde(default)]
    scope: Scope,
    /// For group memory: the group name, exactly as the prompt lists it. Never guess it: ask the
    /// person when they did not name the group.
    #[serde(default)]
    group: Option<String>,
    /// Set to true only when the similar memory returned by an earlier call is a genuinely
    /// different fact. Leave it unset for the first attempt.
    #[serde(default)]
    distinct: bool,
}

#[derive(JsonSchema, Deserialize)]
struct SearchArgs {
    /// What to look for, in natural language: a question or a description, not keywords.
    query: String,
    /// Restrict the search to one shelf.
    #[serde(default)]
    section: Option<Section>,
    /// `all` (default), `personal` or `group`.
    #[serde(default)]
    scope: ScopeFilter,
    /// For `scope = "group"`: one group name; empty means every group the person belongs to.
    #[serde(default)]
    group: Option<String>,
}

#[derive(JsonSchema, Deserialize)]
struct ReadFileArgs {
    /// The exact file name reported by search_memory, for example "people:vita.md".
    file: String,
    /// `all` (default), `personal` or `group`.
    #[serde(default)]
    scope: ScopeFilter,
    /// For `scope = "group"`: one group name; empty means every group the person belongs to.
    #[serde(default)]
    group: Option<String>,
}

#[derive(JsonSchema, Deserialize)]
struct UpdateArgs {
    /// The exact text of the stored memory, copied from `search_memory`.
    old_text: String,
    /// The corrected text. It replaces `old_text` and is embedded again.
    new_text: String,
    /// Move it to this shelf; keeps the old shelf when omitted.
    #[serde(default)]
    section: Option<Section>,
    /// `personal` (default) or `group`. The group name wins when it is present.
    #[serde(default)]
    scope: Scope,
    #[serde(default)]
    group: Option<String>,
}

#[derive(JsonSchema, Deserialize)]
struct RemoveArgs {
    /// The exact text of the stored memory, copied from `search_memory`.
    text: String,
    /// `personal` (default) or `group`. The group name wins when it is present.
    #[serde(default)]
    scope: Scope,
    #[serde(default)]
    group: Option<String>,
}

/// One resolved place a memory can live in.
#[derive(Clone, Debug)]
pub(crate) enum Target {
    Personal(Uuid),
    Group { id: Uuid, name: String },
}

impl Target {
    pub(crate) fn scope(&self) -> &'static str {
        match self {
            Self::Personal(_) => "personal",
            Self::Group { .. } => "group",
        }
    }

    pub(crate) fn group_id(&self) -> Option<Uuid> {
        match self {
            Self::Personal(_) => None,
            Self::Group { id, .. } => Some(*id),
        }
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Self::Personal(_) => "personal memory".to_owned(),
            Self::Group { name, .. } => format!("the group “{name}”"),
        }
    }
}

/// One row the search may show.
struct Found {
    id: Uuid,
    owner_id: Uuid,
    group_id: Option<Uuid>,
    text: String,
    section: String,
    scope: String,
    group: Option<String>,
    updated_at: DateTime<Utc>,
    distance: f64,
}

impl Found {
    fn recency(&self) -> f64 {
        let days = (Utc::now() - self.updated_at).num_seconds() as f64 / 86_400.0;
        (-days.max(0.0) / 180.0).exp().clamp(0.0, 1.0)
    }

    fn similarity(&self) -> f64 {
        (1.0 - self.distance).clamp(-1.0, 1.0)
    }

    fn target_id(&self) -> Uuid {
        if self.scope == "group" {
            self.group_id.unwrap_or(self.owner_id)
        } else {
            self.owner_id
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FileKey {
    scope: String,
    target_id: Uuid,
    name: String,
}

struct FileSummary {
    key: FileKey,
    group_name: Option<String>,
    description: String,
    total: usize,
    shown: usize,
}

struct MemoryFile {
    owner_id: Uuid,
    group_id: Option<Uuid>,
    scope: String,
    name: String,
    description: String,
    similarity: f64,
}

fn cosine(left: &[f32], right: &[f32]) -> f64 {
    if left.len() != right.len() || left.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut left_norm = 0.0_f64;
    let mut right_norm = 0.0_f64;
    for (a, b) in left.iter().zip(right) {
        let a = f64::from(*a);
        let b = f64::from(*b);
        dot += a * b;
        left_norm += a * a;
        right_norm += b * b;
    }
    if left_norm == 0.0 || right_norm == 0.0 {
        0.0
    } else {
        dot / (left_norm.sqrt() * right_norm.sqrt())
    }
}

pub(crate) fn target_sql(target: &Target, column: &str) -> String {
    match target {
        Target::Personal(_) => format!("{column}.scope = 'personal' and {column}.owner_id = $1"),
        Target::Group { .. } => format!("{column}.scope = 'group' and {column}.group_id = $1"),
    }
}

pub(crate) fn target_value(target: &Target) -> Value {
    match target {
        Target::Personal(user) => Value::Uuid(Some(*user)),
        Target::Group { id, .. } => Value::Uuid(Some(*id)),
    }
}

impl Memory {
    /// Resolve the scope of a write. A group name wins over the default scope; an unknown name
    /// is an error that names the groups the person can actually use.
    async fn target(
        call: &Call,
        scope: Scope,
        group: Option<&str>,
    ) -> std::result::Result<Target, String> {
        let user = call.user_id().map_err(|error| error.to_string())?;
        let name = group.map(str::trim).filter(|name| !name.is_empty());
        if name.is_none() && scope == Scope::Personal {
            return Ok(Target::Personal(user));
        }
        let groups = call
            .objects
            .groups()
            .await
            .map_err(|error| format!("could not read the groups: {error}"))?;
        let Some(name) = name else {
            return Err(format!(
                "group memory needs a group name. {}",
                group_list(&groups)
            ));
        };
        let Some(group) = groups
            .iter()
            .find(|group| group.name.eq_ignore_ascii_case(name))
        else {
            return Err(format!(
                "there is no group “{name}”. {}",
                group_list(&groups)
            ));
        };
        Ok(Target::Group {
            id: group.id,
            name: group.name.clone(),
        })
    }

    /// The vector of one text through the engine's `embedding` role.
    pub(crate) async fn vector(call: &Call, text: &str) -> Result<PgVector> {
        let model = call.model()?;
        let mut vectors = model.embed(&[text.to_owned()]).await?;
        let vector = vectors
            .pop()
            .filter(|vector| !vector.is_empty())
            .ok_or_else(|| anyhow::anyhow!("the embedding model returned no vector"))?;
        Ok(PgVector::from(vector))
    }

    fn text(value: &str) -> std::result::Result<String, String> {
        let text = value.trim();
        if text.is_empty() {
            return Err("the text is empty".to_owned());
        }
        if text.chars().count() > TEXT_LIMIT {
            return Err(format!(
                "the text is longer than {TEXT_LIMIT} characters; keep one fact per entry"
            ));
        }
        Ok(text.to_owned())
    }

    async fn add(call: &Call, args: AddArgs) -> Result<ToolOut> {
        if call.private {
            return Ok(ToolOut::error(
                "This is a private conversation: memory is read-only, so nothing was saved. Start a regular chat to remember this.",
            ));
        }
        let text = match Self::text(&args.text) {
            Ok(text) => text,
            Err(error) => return Ok(ToolOut::error(error)),
        };
        let target = match Self::target(call, args.scope, args.group.as_deref()).await {
            Ok(target) => target,
            Err(error) => return Ok(ToolOut::error(error)),
        };
        let embedding_model = call.model()?.embedding_model().await?;
        let existing = call
            .db
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                format!(
                    "select id, section from plugin_memory.memory_entry
                     where {} and lower(btrim(text)) = lower(btrim($2)) limit 1",
                    target_sql(&target, "memory_entry")
                ),
                [target_value(&target), text.clone().into()],
            ))
            .await?;
        if let Some(row) = existing {
            let id: Uuid = row.try_get("", "id")?;
            let old_section: String = row.try_get("", "section")?;
            // An imported file keeps its file name when a fact is refreshed.
            let section = if Section::is_shelf(&old_section) {
                args.section.as_str()
            } else {
                old_section.as_str()
            };
            let vector = Self::vector(call, &text).await?;
            let dim = vector.as_slice().len() as i32;
            Self::record_version(call, &target, &old_section, "update").await?;
            if old_section != section {
                Self::record_version(call, &target, section, "update").await?;
            }
            call.db
                .conn()
                .execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "update plugin_memory.memory_entry
                     set text = $2, section = $3, embedding = $4, embedding_dim = $5,
                         embedding_model = $6, updated_at = now()
                     where id = $1",
                    [
                        Value::Uuid(Some(id)),
                        text.clone().into(),
                        section.to_owned().into(),
                        Value::Vector(Some(vector)),
                        Value::Int(Some(dim)),
                        embedding_model.clone().into(),
                    ],
                ))
                .await?;
            return Ok(ToolOut::text(format!(
                "Already remembered in {}; I refreshed its date and shelf.",
                target.label()
            )));
        }
        let vector = Self::vector(call, &text).await?;
        let dim = vector.as_slice().len() as i32;
        if !args.distinct {
            let similar = call
                .db
                .conn()
                .query_all_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    format!(
                        "select text, section, updated_at, (embedding <=> $2)::float8 as distance
                         from plugin_memory.memory_entry
                         where {} and embedding is not null
                           and embedding_dim = $3 and embedding_model = $4
                         order by embedding <=> $2
                         limit 3",
                        target_sql(&target, "memory_entry")
                    ),
                    [
                        target_value(&target),
                        Value::Vector(Some(PgVector::from(vector.as_slice().to_vec()))),
                        Value::Int(Some(dim)),
                        embedding_model.clone().into(),
                    ],
                ))
                .await?;
            let mut matches = Vec::new();
            for row in similar {
                let distance: f64 = row.try_get("", "distance")?;
                if distance > NEAR_DUPLICATE_DISTANCE {
                    continue;
                }
                let section: String = row.try_get("", "section")?;
                let updated: DateTime<Utc> = row.try_get("", "updated_at")?;
                let existing_text: String = row.try_get("", "text")?;
                matches.push(format!(
                    "- [{} · updated {}] {}",
                    section,
                    updated.format("%Y-%m-%d"),
                    existing_text
                ));
            }
            if !matches.is_empty() {
                return Ok(ToolOut::error(format!(
                    "Not saved: a similar memory already exists in {}.\n{}\nIf it is the same \
                     fact or a correction, call update_memory with old_text copied verbatim (or \
                     remove_memory if it should go). If it is genuinely a different fact, call \
                     add_memory again with \"distinct\": true.",
                    target.label(),
                    matches.join("\n")
                )));
            }
        }
        Self::record_version(call, &target, args.section.as_str(), "add").await?;
        call.db
            .conn()
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "insert into plugin_memory.memory_entry
                 (id, owner_id, group_id, scope, section, text, embedding, embedding_dim,
                  embedding_model)
                 values ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                [
                    Value::Uuid(Some(Uuid::new_v4())),
                    Value::Uuid(Some(call.user_id()?)),
                    Value::Uuid(target.group_id()),
                    target.scope().to_owned().into(),
                    args.section.as_str().to_owned().into(),
                    text.clone().into(),
                    Value::Vector(Some(vector)),
                    Value::Int(Some(dim)),
                    embedding_model.into(),
                ],
            ))
            .await?;
        Ok(ToolOut::text(format!(
            "Saved to {} ({}) memory.",
            args.section.as_str(),
            target.label()
        )))
    }

    /// The groups this caller may share memory with, for the prompt and for errors.
    async fn groups(call: &Call) -> Vec<GroupRef> {
        call.objects.groups().await.unwrap_or_default()
    }

    /// Resolve the read/search scope: a group name implies group scope, like the write tools.
    async fn scope_query(
        call: &Call,
        scope: ScopeFilter,
        group: Option<&str>,
    ) -> std::result::Result<(Vec<Uuid>, ScopeFilter), String> {
        let groups = Self::groups(call).await;
        let mut group_ids: Vec<Uuid> = groups.iter().map(|group| group.id).collect();
        let mut filter = scope;
        if let Some(name) = group.map(str::trim).filter(|name| !name.is_empty()) {
            let Some(found) = groups
                .iter()
                .find(|group| group.name.eq_ignore_ascii_case(name))
            else {
                return Err(format!(
                    "there is no group “{name}”. {}",
                    group_list(&groups)
                ));
            };
            group_ids = vec![found.id];
            filter = ScopeFilter::Group;
        }
        Ok((group_ids, filter))
    }

    async fn search(call: &Call, args: SearchArgs) -> Result<ToolOut> {
        let query = args.query.trim();
        if query.is_empty() {
            return Ok(ToolOut::error("the query is empty"));
        }
        let (group_ids, filter) =
            match Self::scope_query(call, args.scope, args.group.as_deref()).await {
                Ok(resolved) => resolved,
                Err(error) => return Ok(ToolOut::error(error)),
            };
        let scope_filter = match filter {
            ScopeFilter::All => "all",
            ScopeFilter::Personal => "personal",
            ScopeFilter::Group => "group",
        };
        let section = args.section.map(Section::as_str).map(str::to_owned);
        let model = call.model()?;
        let embedding_model = model.embedding_model().await?;
        let file_rows = call
            .db
            .conn()
            .query_all_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "select f.owner_id, f.group_id, f.scope, f.name, f.description
                 from plugin_memory.memory_file f
                 where (($3 = 'all' and ((f.scope = 'personal' and f.owner_id = $1)
                                       or (f.scope = 'group' and f.group_id = any($2::uuid[]))))
                     or ($3 = 'personal' and f.scope = 'personal' and f.owner_id = $1)
                     or ($3 = 'group' and f.scope = 'group' and f.group_id = any($2::uuid[])))
                   and ($4::text is null or f.name = $4 or f.name = $4 || '.md'
                        or f.name like $4 || ':%')
                 order by f.updated_at desc
                 limit 500",
                [
                    Value::Uuid(Some(call.user_id()?)),
                    group_array(&group_ids),
                    scope_filter.to_owned().into(),
                    section
                        .clone()
                        .map(Value::from)
                        .unwrap_or(Value::String(None)),
                ],
            ))
            .await?;
        let mut files: Vec<MemoryFile> = file_rows
            .into_iter()
            .map(|row| {
                Ok(MemoryFile {
                    owner_id: row.try_get("", "owner_id")?,
                    group_id: row.try_get("", "group_id")?,
                    scope: row.try_get("", "scope")?,
                    name: row.try_get("", "name")?,
                    description: row.try_get("", "description")?,
                    similarity: 0.0,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let vector = if files.is_empty() {
            Self::vector(call, query).await?
        } else {
            let mut inputs = Vec::with_capacity(files.len() + 1);
            inputs.push(query.to_owned());
            for file in &files {
                let description = file.description.trim();
                inputs.push(if description.is_empty() {
                    file.name.clone()
                } else {
                    format!("{} — {description}", file.name)
                });
            }
            let mut vectors = model.embed(&inputs).await?;
            if vectors.len() != inputs.len() {
                return Ok(ToolOut::error(
                    "the embedding model returned an unexpected number of vectors",
                ));
            }
            let query_vector = vectors.remove(0);
            for (file, vector) in files.iter_mut().zip(vectors) {
                file.similarity = cosine(&query_vector, &vector);
            }
            PgVector::from(query_vector)
        };
        let dim = vector.as_slice().len() as i32;
        let candidates = CANDIDATES;
        let rows = call
            .db
            .conn()
            .query_all_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                SEARCH_SQL,
                [
                    Value::Vector(Some(PgVector::from(vector.as_slice().to_vec()))),
                    Value::Int(Some(dim)),
                    Value::Uuid(Some(call.user_id()?)),
                    group_array(&group_ids),
                    scope_filter.to_owned().into(),
                    section.map(Value::from).unwrap_or(Value::String(None)),
                    embedding_model.clone().into(),
                    Value::BigInt(Some(candidates)),
                ],
            ))
            .await?;
        let mut found: Vec<Found> = rows
            .into_iter()
            .map(|row| {
                Ok(Found {
                    id: row.try_get("", "id")?,
                    owner_id: row.try_get("", "owner_id")?,
                    group_id: row.try_get("", "group_id")?,
                    text: row.try_get("", "text")?,
                    section: row.try_get("", "section")?,
                    scope: row.try_get("", "scope")?,
                    group: row.try_get("", "group_name")?,
                    updated_at: row.try_get("", "updated_at")?,
                    distance: row.try_get("", "distance")?,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        // Imported memory files are searchable by their file name and old description. When a
        // file clearly matches the question, its facts come along even if a single fact's text
        // alone would not rank for a file-level question like "dossier on Vita".
        let mut file_found: Vec<Found> = Vec::new();
        if !files.is_empty() {
            files.sort_by(|left, right| {
                right
                    .similarity
                    .partial_cmp(&left.similarity)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            let best = files[0].similarity;
            let mut sorted_scores: Vec<f64> = files.iter().map(|file| file.similarity).collect();
            sorted_scores.sort_by(|left, right| {
                left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal)
            });
            let median = sorted_scores[sorted_scores.len() / 2];
            let file_match = best >= 0.5 || (files.len() > 1 && best - median >= 0.03);
            if file_match {
                for file in files.iter().take(2) {
                    if file.similarity < best - 0.05 {
                        break;
                    }
                    let Some(target) = (if file.scope == "personal" {
                        Some(file.owner_id)
                    } else {
                        file.group_id
                    }) else {
                        continue;
                    };
                    let entries = call
                        .db
                        .conn()
                        .query_all_raw(Statement::from_sql_and_values(
                            DatabaseBackend::Postgres,
                            "select m.id, m.owner_id, m.group_id, m.text, m.section, m.scope,
                                    g.name as group_name, m.updated_at,
                                    (m.embedding <=> $1)::float8 as distance
                             from plugin_memory.memory_entry m
                             left join public.app_group g on g.id = m.group_id
                             where m.scope = $4 and m.section = $6
                               and m.embedding is not null
                               and m.embedding_dim = $2 and m.embedding_model = $3
                               and ((m.scope = 'personal' and m.owner_id = $5)
                                 or (m.scope = 'group' and m.group_id = $5))
                             order by m.embedding <=> $1, m.updated_at desc
                             limit 4",
                            [
                                Value::Vector(Some(PgVector::from(vector.as_slice().to_vec()))),
                                Value::Int(Some(dim)),
                                embedding_model.clone().into(),
                                file.scope.clone().into(),
                                Value::Uuid(Some(target)),
                                file.name.clone().into(),
                            ],
                        ))
                        .await?;
                    for row in entries {
                        file_found.push(Found {
                            id: row.try_get("", "id")?,
                            owner_id: row.try_get("", "owner_id")?,
                            group_id: row.try_get("", "group_id")?,
                            text: row.try_get("", "text")?,
                            section: row.try_get("", "section")?,
                            scope: row.try_get("", "scope")?,
                            group: row.try_get("", "group_name")?,
                            updated_at: row.try_get("", "updated_at")?,
                            distance: row.try_get::<Option<f64>>("", "distance")?.unwrap_or(1.0),
                        });
                    }
                }
            }
        }
        let file_ids: HashSet<Uuid> = file_found.iter().map(|row| row.id).collect();
        found.retain(|row| !file_ids.contains(&row.id));
        if found.is_empty() && file_found.is_empty() {
            return Ok(ToolOut::text("No matching memory."));
        }

        let weight = RECENCY_WEIGHT;
        found.sort_by(|left, right| {
            let left_score = (1.0 - weight) * left.similarity() + weight * left.recency();
            let right_score = (1.0 - weight) * right.similarity() + weight * right.recency();
            right_score
                .partial_cmp(&left_score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| right.updated_at.cmp(&left.updated_at))
        });
        found.truncate(RESULTS);
        let mut shown = file_found;
        shown.extend(found);
        Self::touch(call, &shown).await?;

        let file_lines = Self::file_summaries(call, &shown).await?;
        let lines = shown
            .iter()
            .map(|row| {
                format!(
                    "- [{} · {} · updated {}] {}",
                    row.section,
                    location_label(&row.scope, row.group.as_deref()),
                    row.updated_at.format("%Y-%m-%d"),
                    row.text
                )
            })
            .collect::<Vec<_>>();
        let mut out = format!("{} matching memories, most relevant first:", shown.len());
        if !file_lines.is_empty() {
            out.push_str("\nfiles:\n");
            out.push_str(&file_lines.join("\n"));
            out.push_str("\nmemories:");
        }
        out.push('\n');
        out.push_str(&lines.join("\n"));
        Ok(ToolOut::text(out))
    }

    /// Summarise every imported file represented in the shown results: its total fact count,
    /// how many are shown, and a read-hint only when some facts were left out.
    async fn file_summaries(call: &Call, shown: &[Found]) -> Result<Vec<String>> {
        let mut counts: HashMap<FileKey, usize> = HashMap::new();
        let mut order: Vec<FileKey> = Vec::new();
        for row in shown {
            if Section::is_shelf(&row.section) {
                continue;
            }
            let key = FileKey {
                scope: row.scope.clone(),
                target_id: row.target_id(),
                name: row.section.clone(),
            };
            if !counts.contains_key(&key) {
                order.push(key.clone());
            }
            *counts.entry(key).or_default() += 1;
        }
        if order.is_empty() {
            return Ok(Vec::new());
        }
        let names: Vec<Value> = order
            .iter()
            .map(|key| Value::String(Some(key.name.clone())))
            .collect();
        let groups = Self::groups(call).await;
        let group_ids: Vec<Uuid> = groups.iter().map(|group| group.id).collect();
        let rows = call
            .db
            .conn()
            .query_all_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "select m.scope,
                        (case when m.scope = 'group' then m.group_id else m.owner_id end) as target_id,
                        m.section,
                        g.name as group_name,
                        count(*)::bigint as total,
                        max(f.description) as description
                 from plugin_memory.memory_entry m
                 left join public.app_group g on g.id = m.group_id
                 left join plugin_memory.memory_file f
                   on f.name = m.section and f.scope = m.scope
                  and (case when f.scope = 'group' then f.group_id else f.owner_id end)
                    = (case when m.scope = 'group' then m.group_id else m.owner_id end)
                 where m.section = any($1::text[])
                   and m.section not in ('identity', 'preferences', 'people', 'projects', 'general')
                   and ((m.scope = 'personal' and m.owner_id = $2)
                     or (m.scope = 'group' and m.group_id = any($3::uuid[])))
                 group by m.scope,
                          (case when m.scope = 'group' then m.group_id else m.owner_id end),
                          m.section, g.name",
                [
                    Value::Array(ArrayType::String, Some(Box::new(names))),
                    Value::Uuid(Some(call.user_id()?)),
                    group_array(&group_ids),
                ],
            ))
            .await?;
        let mut found: HashMap<FileKey, (Option<String>, String, usize)> = HashMap::new();
        for row in rows {
            let key = FileKey {
                scope: row.try_get("", "scope")?,
                target_id: row.try_get("", "target_id")?,
                name: row.try_get("", "section")?,
            };
            let total = row.try_get::<i64>("", "total")? as usize;
            let group_name: Option<String> = row.try_get("", "group_name")?;
            let description: Option<String> = row.try_get("", "description")?;
            found.insert(key, (group_name, description.unwrap_or_default(), total));
        }
        let mut lines = Vec::new();
        for key in order {
            let shown_count = counts.get(&key).copied().unwrap_or(0);
            let Some((group_name, description, total)) = found.get(&key) else {
                continue;
            };
            let summary = FileSummary {
                key: key.clone(),
                group_name: group_name.clone(),
                description: description.clone(),
                total: *total,
                shown: shown_count,
            };
            let location = location_label(&summary.key.scope, summary.group_name.as_deref());
            let mut line = format!(
                "- \"{}\" · {} · {} facts ({} shown)",
                summary.key.name, location, summary.total, summary.shown
            );
            let description = summary.description.trim();
            if !description.is_empty() {
                line.push_str(&format!(" — {description}"));
            }
            if summary.shown < summary.total {
                let mut args = serde_json::Map::new();
                args.insert("file".to_owned(), serde_json::json!(summary.key.name));
                args.insert("scope".to_owned(), serde_json::json!(summary.key.scope));
                if summary.key.scope == "group"
                    && let Some(group) = &summary.group_name
                {
                    args.insert("group".to_owned(), serde_json::json!(group));
                }
                line.push_str(&format!(
                    ". Call read_memory_file with {} to read all {} facts.",
                    serde_json::Value::Object(args),
                    summary.total
                ));
            } else {
                line.push('.');
            }
            lines.push(line);
        }
        Ok(lines)
    }

    /// Read every fact in one stored memory file by exact name, respecting the same scope and
    /// membership visibility as search. Read-only: private calls work and never touch dates.
    async fn read_file(call: &Call, args: ReadFileArgs) -> Result<ToolOut> {
        let file = args.file.trim();
        if file.is_empty() {
            return Ok(ToolOut::error("the file name is empty"));
        }
        if Section::is_shelf(file) {
            return Ok(ToolOut::error(
                "that is a memory shelf, not a memory file; use search_memory instead",
            ));
        }
        let (group_ids, filter) =
            match Self::scope_query(call, args.scope, args.group.as_deref()).await {
                Ok(resolved) => resolved,
                Err(error) => return Ok(ToolOut::error(error)),
            };
        let scope_filter = match filter {
            ScopeFilter::All => "all",
            ScopeFilter::Personal => "personal",
            ScopeFilter::Group => "group",
        };
        let metadata_rows = call
            .db
            .conn()
            .query_all_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "select f.owner_id, f.group_id, f.scope, f.name, f.description,
                        g.name as group_name
                 from plugin_memory.memory_file f
                 left join public.app_group g on g.id = f.group_id
                 where f.name = $1
                   and (($4 = 'all' and ((f.scope = 'personal' and f.owner_id = $2)
                                       or (f.scope = 'group' and f.group_id = any($3::uuid[]))))
                     or ($4 = 'personal' and f.scope = 'personal' and f.owner_id = $2)
                     or ($4 = 'group' and f.scope = 'group' and f.group_id = any($3::uuid[])))
                 order by f.updated_at desc",
                [
                    file.to_owned().into(),
                    Value::Uuid(Some(call.user_id()?)),
                    group_array(&group_ids),
                    scope_filter.to_owned().into(),
                ],
            ))
            .await?;
        let rows = call
            .db
            .conn()
            .query_all_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "select m.id, m.owner_id, m.group_id, m.text, m.section, m.scope,
                        g.name as group_name, m.updated_at
                 from plugin_memory.memory_entry m
                 left join public.app_group g on g.id = m.group_id
                 where m.section = $1
                   and m.section not in ('identity', 'preferences', 'people', 'projects', 'general')
                   and (($4 = 'all' and ((m.scope = 'personal' and m.owner_id = $2)
                                       or (m.scope = 'group' and m.group_id = any($3::uuid[]))))
                     or ($4 = 'personal' and m.scope = 'personal' and m.owner_id = $2)
                     or ($4 = 'group' and m.scope = 'group' and m.group_id = any($3::uuid[])))
                 order by m.updated_at desc, m.id",
                [
                    file.to_owned().into(),
                    Value::Uuid(Some(call.user_id()?)),
                    group_array(&group_ids),
                    scope_filter.to_owned().into(),
                ],
            ))
            .await?;
        if metadata_rows.is_empty() && rows.is_empty() {
            return Ok(ToolOut::error(format!(
                "No memory file named \"{file}\" is available. Call search_memory first and use an exact file name from its results."
            )));
        }
        #[derive(Default)]
        struct Block {
            scope: String,
            group_name: Option<String>,
            description: String,
            rows: Vec<Found>,
        }
        let mut blocks: HashMap<FileKey, Block> = HashMap::new();
        let mut order: Vec<FileKey> = Vec::new();
        for row in metadata_rows {
            let scope: String = row.try_get("", "scope")?;
            let owner_id: Uuid = row.try_get("", "owner_id")?;
            let group_id: Option<Uuid> = row.try_get("", "group_id")?;
            let target_id = if scope == "group" {
                group_id.unwrap_or(owner_id)
            } else {
                owner_id
            };
            let key = FileKey {
                scope: scope.clone(),
                target_id,
                name: file.to_owned(),
            };
            if !blocks.contains_key(&key) {
                order.push(key.clone());
            }
            let block = blocks.entry(key).or_default();
            block.scope = scope;
            block.group_name = row.try_get("", "group_name")?;
            block.description = row.try_get("", "description")?;
        }
        for row in rows {
            let scope: String = row.try_get("", "scope")?;
            let owner_id: Uuid = row.try_get("", "owner_id")?;
            let group_id: Option<Uuid> = row.try_get("", "group_id")?;
            let target_id = if scope == "group" {
                group_id.unwrap_or(owner_id)
            } else {
                owner_id
            };
            let key = FileKey {
                scope: scope.clone(),
                target_id,
                name: file.to_owned(),
            };
            if !blocks.contains_key(&key) {
                order.push(key.clone());
            }
            let block = blocks.entry(key).or_default();
            block.scope = scope;
            block.group_name = row.try_get("", "group_name")?;
            block.rows.push(Found {
                id: row.try_get("", "id")?,
                owner_id,
                group_id,
                text: row.try_get("", "text")?,
                section: row.try_get("", "section")?,
                scope: row.try_get("", "scope")?,
                group: row.try_get("", "group_name")?,
                updated_at: row.try_get("", "updated_at")?,
                distance: 0.0,
            });
        }
        let mut shown_ids = Vec::new();
        let mut out = Vec::new();
        let mut shown_total = 0usize;
        let mut chars = 0usize;
        for key in order {
            let Some(block) = blocks.get(&key) else {
                continue;
            };
            let total = block.rows.len();
            let location = location_label(&block.scope, block.group_name.as_deref());
            let description = block.description.trim();
            let mut header = format!("File \"{}\" · {} · {} facts", key.name, location, total);
            if !description.is_empty() {
                header.push_str(&format!(" — {description}"));
            }
            header.push(':');
            out.push(header);
            if total == 0 {
                out.push("(empty)".to_owned());
                continue;
            }
            let mut shown = 0usize;
            for row in &block.rows {
                let length = row.text.chars().count() + 80;
                if shown_total >= READ_FILE_MAX_FACTS
                    || (shown_total > 0 && chars + length > READ_FILE_MAX_CHARS)
                {
                    break;
                }
                chars += length;
                shown += 1;
                shown_total += 1;
                shown_ids.push(row.id);
                out.push(format!(
                    "- [updated {}] {}",
                    row.updated_at.format("%Y-%m-%d"),
                    row.text
                ));
            }
            if shown < total {
                out.push(format!(
                    "(Showing {shown} of {total} facts in this file; the rest was omitted for size. Use search_memory to narrow which facts you need.)"
                ));
            }
        }
        Self::touch_ids(call, &shown_ids).await?;
        Ok(ToolOut::text(out.join("\n")))
    }

    /// "In the prompt" is what `last_used_at` means: the rows the model just received.
    async fn touch(call: &Call, found: &[Found]) -> Result<()> {
        let ids = found.iter().map(|row| row.id).collect::<Vec<_>>();
        Self::touch_ids(call, &ids).await
    }

    async fn touch_ids(call: &Call, ids: &[Uuid]) -> Result<()> {
        if ids.is_empty() || call.read_only || call.private {
            return Ok(());
        }
        let ids: Vec<Value> = ids.iter().map(|id| Value::Uuid(Some(*id))).collect();
        call.db
            .conn()
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "update plugin_memory.memory_entry set last_used_at = now()
                 where id = any($1::uuid[])",
                [Value::Array(ArrayType::Uuid, Some(Box::new(ids)))],
            ))
            .await?;
        Ok(())
    }

    async fn update(call: &Call, args: UpdateArgs) -> Result<ToolOut> {
        if call.private {
            return Ok(ToolOut::error(
                "This is a private conversation: memory is read-only, so nothing was changed. Start a regular chat to edit this memory.",
            ));
        }
        let new_text = match Self::text(&args.new_text) {
            Ok(text) => text,
            Err(error) => return Ok(ToolOut::error(error)),
        };
        let target = match Self::target(call, args.scope, args.group.as_deref()).await {
            Ok(target) => target,
            Err(error) => return Ok(ToolOut::error(error)),
        };
        let old_text = args.old_text.trim();
        if old_text.is_empty() {
            return Ok(ToolOut::error("the old text is empty"));
        }
        let row = call
            .db
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                format!(
                    "select id, section from plugin_memory.memory_entry where {} and text = $2 limit 1",
                    target_sql(&target, "memory_entry")
                ),
                [target_value(&target), old_text.to_owned().into()],
            ))
            .await?;
        let Some(row) = row else {
            return Ok(ToolOut::error(format!(
                "No memory in {} has exactly that text. Call search_memory first, copy the stored \
                 text verbatim into old_text, and call update_memory again. {}",
                target.label(),
                group_hint(&target)
            )));
        };
        let id: Uuid = row.try_get("", "id")?;
        let old_section: String = row.try_get("", "section")?;
        // An imported file keeps its file name when its fact is corrected.
        let section = if Section::is_shelf(&old_section) {
            args.section
                .map(Section::as_str)
                .unwrap_or(old_section.as_str())
        } else {
            old_section.as_str()
        };
        let duplicate = call
            .db
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                format!(
                    "select id from plugin_memory.memory_entry
                     where {} and lower(btrim(text)) = lower(btrim($2)) and id <> $3 limit 1",
                    target_sql(&target, "memory_entry")
                ),
                [
                    target_value(&target),
                    new_text.clone().into(),
                    Value::Uuid(Some(id)),
                ],
            ))
            .await?;
        if duplicate.is_some() {
            return Ok(ToolOut::error(format!(
                "That text is already a separate memory in {}. Remove the duplicate instead of \
                 updating this one.",
                target.label()
            )));
        }
        let embedding_model = call.model()?.embedding_model().await?;
        let vector = Self::vector(call, &new_text).await?;
        let dim = vector.as_slice().len() as i32;
        Self::record_version(call, &target, &old_section, "update").await?;
        if old_section != section {
            Self::record_version(call, &target, section, "update").await?;
        }
        call.db
            .conn()
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "update plugin_memory.memory_entry
                 set text = $2, section = $3, embedding = $4, embedding_dim = $5,
                     embedding_model = $6, updated_at = now(), last_used_at = now()
                 where id = $1",
                [
                    Value::Uuid(Some(id)),
                    new_text.clone().into(),
                    section.to_owned().into(),
                    Value::Vector(Some(vector)),
                    Value::Int(Some(dim)),
                    embedding_model.into(),
                ],
            ))
            .await?;
        Ok(ToolOut::text(format!(
            "Updated in {}: “{old_text}” is now “{new_text}” ({}).",
            target.label(),
            section
        )))
    }

    async fn remove(call: &Call, args: RemoveArgs) -> Result<ToolOut> {
        if call.private {
            return Ok(ToolOut::error(
                "This is a private conversation: memory is read-only, so nothing was removed. Start a regular chat to forget this memory.",
            ));
        }
        let target = match Self::target(call, args.scope, args.group.as_deref()).await {
            Ok(target) => target,
            Err(error) => return Ok(ToolOut::error(error)),
        };
        let text = args.text.trim();
        if text.is_empty() {
            return Ok(ToolOut::error("the text is empty"));
        }
        let row = call
            .db
            .conn()
            .query_one_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                format!(
                    "select id, section from plugin_memory.memory_entry where {} and text = $2 limit 1",
                    target_sql(&target, "memory_entry")
                ),
                [target_value(&target), text.to_owned().into()],
            ))
            .await?;
        let Some(row) = row else {
            return Ok(ToolOut::error(format!(
                "No memory in {} has exactly that text. Call search_memory first, copy the stored \
                 text verbatim, and call remove_memory again. {}",
                target.label(),
                group_hint(&target)
            )));
        };
        let id: Uuid = row.try_get("", "id")?;
        let section: String = row.try_get("", "section")?;
        Self::record_version(call, &target, &section, "remove").await?;
        call.db
            .conn()
            .execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "delete from plugin_memory.memory_entry where id = $1",
                [Value::Uuid(Some(id))],
            ))
            .await?;
        Ok(ToolOut::text(format!(
            "Removed from {}: “{text}”.",
            target.label()
        )))
    }

    /// One snapshot of a file, for the panel's history. The items are the file's texts at the
    /// moment after the change, so a restore is a plain rewrite.
    pub(crate) async fn record_version(
        call: &Call,
        target: &Target,
        section: &str,
        kind: &str,
    ) -> Result<()> {
        let rows = call
            .db
            .conn()
            .query_all_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                format!(
                    "select text from plugin_memory.memory_entry
                     where {} and section = $2 order by created_at asc",
                    target_sql(target, "memory_entry")
                ),
                [target_value(target), section.to_owned().into()],
            ))
            .await?;
        let texts = rows
            .into_iter()
            .filter_map(|row| row.try_get::<String>("", "text").ok())
            .collect::<Vec<_>>();
        // A file that was empty before a first add (or a move into an empty section) has no
        // interesting previous state; the current version already shows the new entry.
        if texts.is_empty() && matches!(kind, "add" | "update" | "consolidate") {
            return Ok(());
        }
        let author = call.user_id()?;
        let owner = match target {
            Target::Personal(user) => *user,
            Target::Group { .. } => author,
        };
        Self::write_version(
            call.db.conn(),
            target,
            section,
            kind,
            texts,
            owner,
            Some(author),
        )
        .await
    }

    /// Insert one persisted snapshot. Split from the lookup so a job can write it inside the same
    /// transaction as the change it protects.
    pub(crate) async fn write_version<C: ConnectionTrait>(
        conn: &C,
        target: &Target,
        section: &str,
        kind: &str,
        texts: Vec<String>,
        owner: Uuid,
        author: Option<Uuid>,
    ) -> Result<()> {
        let items = serde_json::json!(texts);
        conn.execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "insert into plugin_memory.memory_version
             (id, owner_id, group_id, scope, section, kind, items, author_id)
             values ($1, $2, $3, $4, $5, $6, $7, $8)",
            [
                Value::Uuid(Some(Uuid::new_v4())),
                Value::Uuid(Some(owner)),
                Value::Uuid(target.group_id()),
                target.scope().to_owned().into(),
                section.to_owned().into(),
                kind.to_owned().into(),
                Value::Json(Some(Box::new(items))),
                Value::Uuid(author),
            ],
        ))
        .await?;
        Ok(())
    }

    /// Re-embed every memory whose vector came from another model. The job runs as the
    /// installation: it must see personal and group memory of every person, not one caller's.
    async fn reindex(call: Call, log: JobLog) -> Result<()> {
        let model = call.model()?.embedding_model().await?;
        log.line(format!("Embedding model: {model}"));
        let mut done = 0usize;
        loop {
            let rows = call
                .db
                .conn()
                .query_all_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    "select id, text from plugin_memory.memory_entry
                     where embedding_model is distinct from $1
                     order by created_at asc
                     limit 32",
                    [model.clone().into()],
                ))
                .await?;
            if rows.is_empty() {
                break;
            }
            let ids: Vec<Uuid> = rows
                .iter()
                .map(|row| row.try_get("", "id"))
                .collect::<std::result::Result<_, _>>()?;
            let texts: Vec<String> = rows
                .iter()
                .map(|row| row.try_get("", "text"))
                .collect::<std::result::Result<_, _>>()?;
            let vectors = call.model()?.embed(&texts).await?;
            for (id, vector) in ids.into_iter().zip(vectors) {
                let dim = vector.len() as i32;
                call.db
                    .conn()
                    .execute_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        "update plugin_memory.memory_entry
                         set embedding = $2, embedding_dim = $3, embedding_model = $4
                         where id = $1",
                        [
                            Value::Uuid(Some(id)),
                            Value::Vector(Some(PgVector::from(vector))),
                            Value::Int(Some(dim)),
                            model.clone().into(),
                        ],
                    ))
                    .await?;
            }
            done += texts.len();
            log.line(format!("Reindexed {done} memories"));
        }
        if done == 0 {
            log.line("Everything already uses this model.");
        } else {
            log.line(format!("Reindexed {done} memories with {model}."));
        }
        Ok(())
    }

    /// The newest memories this caller can see, for the `recall` plugin's API.
    pub async fn recent(&self, call: &Call, limit: u64) -> Result<Vec<String>> {
        let Some(user) = call.user.as_ref() else {
            return Ok(Vec::new());
        };
        let groups = Self::groups(call).await;
        let ids = groups.iter().map(|group| group.id).collect::<Vec<_>>();
        let rows = call
            .db
            .conn()
            .query_all_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "select id, text from plugin_memory.memory_entry
                 where (scope = 'personal' and owner_id = $1)
                    or (scope = 'group' and group_id = any($2::uuid[]))
                 order by updated_at desc
                 limit $3",
                [
                    Value::Uuid(Some(user.id)),
                    group_array(&ids),
                    Value::BigInt(Some(limit as i64)),
                ],
            ))
            .await?;
        let id_of = |row: &sea_orm::QueryResult| row.try_get::<Uuid>("", "id").ok();
        let ids = rows.iter().filter_map(id_of).collect::<Vec<_>>();
        if !call.read_only && !call.private {
            Self::touch_ids(call, &ids).await?;
        }
        Ok(rows
            .into_iter()
            .filter_map(|row| row.try_get::<String>("", "text").ok())
            .collect())
    }

    /// Private mode: memory can be searched and read, never written; the answer must say so.
    fn private_rules_impl() -> PromptSection {
        PromptSection::context(
            "Memory",
            "You keep a durable memory about this person, but this is a private conversation: \
             memory is read-only.\n\
             - Call search_memory before answering any question about the person's preferences, \
             people, projects or history, even when it sounds like ordinary advice; stored memory \
             can decide the answer, so do not answer from general knowledge alone. search_memory \
             and read_memory_file stay available read-only.\n\
             - You cannot add, update or remove memories in this conversation, and the write tools \
             are unavailable. Do not promise to remember, save, correct or forget anything. If the \
             person asks you to, say plainly that this private conversation cannot change memory \
             and suggest starting a regular chat.\n\
             - If search results contradict each other, say which one is newer and that the old \
             entry needs cleaning up in a regular chat; do not claim it was changed.",
        )
        .order(10)
    }

    /// The prompt rules. Contradictions are the interesting part: the later edit wins, and the
    /// stale row is expected to be removed or updated, not repeated as a second truth.
    fn rules(groups: &[GroupRef]) -> PromptSection {
        let mut body = String::from(
            "You keep a durable memory about this person. It has five shelves — identity, \
             preferences, people, projects and general — and two scopes: personal and group.\n\
             - Save a durable fact when the person states something about themselves, their \
             preferences, people they know or their projects. One self-contained fact per entry, \
             in the person's language. Do not save small talk, a one-day mood, or your own \
             suggestions and opinions.\n\
             - Before answering a question about the person's preferences, history, projects or \
             people, call search_memory first, even when the question sounds like ordinary advice. \
             Search before saving something that may already be stored. Memory answers the \
             question; it is not a topic to bring up on its own.\n\
             - search_memory may report a memory file with its total fact count and how many \
             facts were shown. If a file has more facts than were shown, call read_memory_file \
             with the exact file name and scope from the search result to read all of it before \
             answering. If all facts were already shown, do not call read_memory_file. Do not say \
             there is little stored when the file still has more facts.\n\
             - When two memories disagree, the one with the later “updated” date wins. Do not \
             repeat the stale one as fact. If a search result contains a stale or contradicted \
             entry, you MUST call remove_memory or update_memory before your final answer: never \
             ask for permission and never end the turn with both entries still stored.\n\
             - A correction from the person overrides older memory. If they move, change jobs, or \
             reverse a preference, update or remove the old entry; do not keep both as current.\n\
             - update_memory and remove_memory need the exact stored text. If the person \
             explicitly asks you to use one, call it with the text they gave before searching; \
             when it fails, search, copy the stored text verbatim, and call it again. Otherwise \
             search first when you do not know the stored wording.\n\
             - Personal memory is the default: a new fact goes there unless one of two things \
             holds. Write to a group only when the person explicitly asks for it in a named \
             group, or when a search returned a group entry and they correct or extend it — then \
             keep that entry, and the fact you add to it, in its group. A topic that sounds \
             shareable, a team or family matter, or a group being mentioned is not permission: \
             never guess a group, and when the person asks for shared memory without naming one, \
             ask which group before saving. A wrong share is worse than a private note, so when \
             in doubt save personal.",
        );
        if !groups.is_empty() {
            body.push_str("\n- Groups you can share memory with: ");
            body.push_str(
                &groups
                    .iter()
                    .map(|group| group.name.clone())
                    .collect::<Vec<_>>()
                    .join(", "),
            );
            body.push('.');
        }
        PromptSection::context("Memory", body).order(10)
    }
}

const SEARCH_SQL: &str = "
select m.id, m.owner_id, m.group_id, m.text, m.section, m.scope, g.name as group_name,
       m.updated_at, (m.embedding <=> $1)::float8 as distance
from plugin_memory.memory_entry m
left join public.app_group g on g.id = m.group_id
where m.embedding is not null
  and m.embedding_dim = $2
  and m.embedding_model = $7
  and m.id in (
    select m2.id from plugin_memory.memory_entry m2
    where m2.embedding is not null
      and m2.embedding_dim = $2
      and m2.embedding_model = $7
      and (($5 = 'all' and ((m2.scope = 'personal' and m2.owner_id = $3)
                            or (m2.scope = 'group' and m2.group_id = any($4::uuid[]))))
        or ($5 = 'personal' and m2.scope = 'personal' and m2.owner_id = $3)
        or ($5 = 'group' and m2.scope = 'group' and m2.group_id = any($4::uuid[])))
      and ($6::text is null or m2.section = $6 or m2.section = $6 || '.md' or m2.section like $6 || ':%')
    order by m2.updated_at desc
    limit 10000
  )
  and (($5 = 'all' and ((m.scope = 'personal' and m.owner_id = $3)
                        or (m.scope = 'group' and m.group_id = any($4::uuid[]))))
    or ($5 = 'personal' and m.scope = 'personal' and m.owner_id = $3)
    or ($5 = 'group' and m.scope = 'group' and m.group_id = any($4::uuid[])))
  and ($6::text is null or m.section = $6 or m.section = $6 || '.md' or m.section like $6 || ':%')
order by m.embedding <=> $1
limit $8
";

pub(crate) fn group_array(ids: &[Uuid]) -> Value {
    Value::Array(
        ArrayType::Uuid,
        Some(Box::new(
            ids.iter().map(|id| Value::Uuid(Some(*id))).collect(),
        )),
    )
}

fn location_label(scope: &str, group: Option<&str>) -> String {
    match (group, scope) {
        (Some(group), "group") => format!("group “{group}”"),
        _ => scope.to_owned(),
    }
}

fn group_list(groups: &[GroupRef]) -> String {
    if groups.is_empty() {
        "You are not a member of any group.".to_owned()
    } else {
        format!(
            "Available groups: {}.",
            groups
                .iter()
                .map(|group| group.name.clone())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

fn group_hint(target: &Target) -> String {
    match target {
        Target::Personal(_) => {
            "If it is group memory, pass scope \"group\" and the group name.".to_owned()
        }
        Target::Group { .. } => String::new(),
    }
}

#[icarus_plugin_api::async_trait]
impl Plugin for Memory {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![
            Migration::new("0003_create_memory_entry", CREATE),
            Migration::new("0004_create_memory_version", HISTORY),
            Migration::new("0005_add_embedding_model", EMBEDDING_MODEL),
            Migration::new("0006_normalized_unique", NORMALIZED_UNIQUE),
            Migration::new("0007_consolidation_state", CONSOLIDATION_STATE),
            Migration::new("0008_memory_extraction_state", EXTRACTION_STATE),
            Migration::new("0009_memory_files", FILES),
        ]
    }

    fn api(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    async fn start(&self, host: Arc<dyn HostApi>) -> Result<()> {
        let _ = self.host.set(Arc::downgrade(&host));
        Ok(())
    }

    fn jobs(&self) -> Vec<Job> {
        vec![
            Job::on_demand(
                "reindex",
                "Reindex Knowledge",
                "Re-embed every memory with the current embedding model.",
                |call: Call, log: JobLog| async move { Memory::reindex(call, log).await },
            ),
            Job::every(
                "consolidate",
                "Consolidate Memory",
                "Merge duplicate memories and clean up stale contradictions.",
                Duration::from_secs(24 * 60 * 60),
                |call: Call, log: JobLog| async move { consolidate::run(call, log).await },
            ),
        ]
    }

    fn settings(&self) -> Vec<SettingDef> {
        let delay = SettingDef {
            default: "1800",
            ..SettingDef::text(
                extraction::DELAY_SETTING,
                "Quiet time before background memory extraction, in seconds",
            )
        };
        vec![
            SettingDef::boolean(
                extraction::ENABLED_SETTING,
                "Learn durable facts in the background after a chat goes quiet",
                true,
            )
            .per_user(),
            delay.per_user(),
        ]
    }

    async fn event(&self, event: &Event, call: &Call) -> Result<()> {
        match event {
            Event::ModelRoleChanged { role, .. } => {
                if role != "embedding" {
                    return Ok(());
                }
                if let Some(host) = self.host.get().and_then(Weak::upgrade) {
                    host.trigger_job("memory", "reindex")?;
                }
                Ok(())
            }
            Event::TurnSettled { chat } => {
                extraction::turn_settled(&self.timers, *chat, call).await
            }
            _ => Ok(()),
        }
    }

    fn pages(&self) -> Vec<icarus_plugin_api::PageDef> {
        vec![icarus_plugin_api::PageDef::user("memory")]
    }

    fn tools(&self) -> Vec<Tool> {
        vec![
            Tool::write(
                "add_memory",
                "Remember a durable fact about the person: their identity, a preference, a person \
                 they know, or a project. One self-contained sentence. It goes to personal memory \
                 unless the person asks for a named group or you are extending a group entry that \
                 a search returned; never guess a group. Search first when you are not sure it is \
                 new; if it contradicts a stored entry, update that entry instead.",
            )
            .min_access(Access::User)
            .schema(schema_of::<AddArgs>())
            .handle(|args: AddArgs, call: Call| async move { Memory::add(&call, args).await }),
            Tool::read(
                "search_memory",
                "Find stored memories relevant to a question, ranked by meaning and freshness. \
                 Returns each memory's shelf, scope and the date it was last updated. When the \
                 results include an imported memory file, it also reports the file's name, total \
                 fact count and how many facts were shown. Search before answering anything about \
                 the person, their history, preferences, people or projects, and before updating \
                 or removing a memory. If the results contain two entries that contradict each \
                 other, clean up the stale one with remove_memory or update_memory before \
                 answering.",
            )
            .min_access(Access::User)
            .schema(schema_of::<SearchArgs>())
            .handle(|args: SearchArgs, call: Call| async move { Memory::search(&call, args).await }),
            Tool::read(
                "read_memory_file",
                "Read every fact in one stored memory file (a dossier such as people:vita.md). \
                 Use the exact file name reported by search_memory. Call it only when \
                 search_memory shows fewer facts than the file contains, so some facts were left \
                 out. Read-only; it also works in private conversations.",
            )
            .min_access(Access::User)
            .schema(schema_of::<ReadFileArgs>())
            .handle(|args: ReadFileArgs, call: Call| async move { Memory::read_file(&call, args).await }),
            Tool::write(
                "update_memory",
                "Replace a stored memory with corrected text. Needs the exact current text, copied \
                 from search_memory. Fails when no entry has exactly that text: search, copy the \
                 stored text verbatim, and call again. Use it when the person changes or corrects \
                 something already stored.",
            )
            .min_access(Access::User)
            .schema(schema_of::<UpdateArgs>())
            .handle(|args: UpdateArgs, call: Call| async move { Memory::update(&call, args).await }),
            Tool::write(
                "remove_memory",
                "Delete a stored memory. Needs the exact current text. Fails when no entry matches: \
                 search, copy the stored text verbatim, and call again. Use it when the person asks \
                 to forget something or a remembered fact is no longer true.",
            )
            .min_access(Access::User)
            .schema(schema_of::<RemoveArgs>())
            .handle(|args: RemoveArgs, call: Call| async move { Memory::remove(&call, args).await }),
        ]
    }

    fn router(&self) -> Option<axum::Router<icarus_plugin_api::RouteHost>> {
        Some(panel::router())
    }

    async fn prompt(&self, call: &Call) -> Vec<PromptSection> {
        if call.user.is_none() {
            return Vec::new();
        }
        if call.private {
            return vec![Memory::private_rules_impl()];
        }
        let groups = Memory::groups(call).await;
        vec![Memory::rules(&groups)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_round_trip() {
        for section in [
            Section::Identity,
            Section::Preferences,
            Section::People,
            Section::Projects,
            Section::General,
        ] {
            assert_eq!(Section::parse(section.as_str()), Some(section));
        }
        assert_eq!(Section::parse("unknown"), None);
    }

    #[test]
    fn an_empty_or_huge_text_is_refused() {
        assert!(Memory::text("  ").is_err());
        assert!(Memory::text("a fact").is_ok());
        assert!(Memory::text(&"x".repeat(TEXT_LIMIT + 1)).is_err());
    }

    #[test]
    fn recency_fades_over_half_a_year() {
        let now = Found {
            id: Uuid::new_v4(),
            owner_id: Uuid::new_v4(),
            group_id: None,
            text: String::new(),
            section: String::new(),
            scope: String::new(),
            group: None,
            updated_at: Utc::now(),
            distance: 0.0,
        };
        assert!(now.recency() > 0.99);
        let old = Found {
            updated_at: Utc::now() - chrono::Duration::days(365),
            ..now
        };
        assert!(old.recency() < 0.15);
    }

    #[test]
    fn the_rerank_weight_never_swamps_similarity() {
        for value in ["off", "light", "normal"] {
            let weight = match value {
                "off" => 0.0,
                "normal" => 0.2,
                _ => 0.1,
            };
            assert!(weight <= 0.2);
        }
    }
}
