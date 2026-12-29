//! Personas: the assistant's voice, assigned to nobody, to one person, to a group or to everyone.
//!
//! A persona is a row of the plugin's own schema, not a scoped setting: there can be several of
//! them, each with its own audience and its own author. The soul is still empty when no persona
//! applies (D7); the voice of a chat comes from the persona its owner picked, or from the
//! default the priority order chooses.

pub mod entity;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post, put},
};
use chrono::Utc;
use icarus_plugin_api::{
    ABI, Access, Call, Capability, GroupRef, Manifest, Migration, PageDef, Plugin, PromptPart,
    Result, RouteError, RouteHost, Section,
};
use sea_orm::{ActiveModelTrait, EntityTrait, QueryOrder, Set};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::entity::{chat_persona, persona};

pub struct Personas;

static MANIFEST: Manifest = Manifest {
    id: "personas",
    name: "Personalities",
    version: "0.2.0",
    description: "Chooses the assistant's voice: a persona for one person, a group or everyone.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Schema,
        Capability::Objects,
        Capability::Prompt(PromptPart::Soul),
        Capability::Prompt(PromptPart::Rules),
        Capability::Ui,
    ],
};

const CREATE_PERSONA: &str = "create table persona (
    id uuid primary key,
    owner_id uuid not null references app_user(id) on delete cascade,
    name text not null,
    instruction text not null,
    target_kind text not null,
    target_id uuid,
    created_at timestamptz not null default now()
)";

const INDEX_PERSONA_OWNER: &str = "create index persona_owner on persona (owner_id)";
const INDEX_PERSONA_TARGET: &str =
    "create index persona_target on persona (target_kind, target_id)";

const BUILTIN_PERSONA: &str = concat!(
    "alter table persona alter column owner_id drop not null; \
     alter table persona add column builtin boolean not null default false; \
     insert into persona (id, owner_id, name, instruction, target_kind, target_id, builtin) \
     values ('00000000-0000-4000-8000-000000000001', null, 'Icarus', $persona$",
    include_str!("icarus.md"),
    "$persona$, 'system', null, true) on conflict (id) do nothing"
);

const CREATE_CHAT_PERSONA: &str = "create table chat_persona (
    chat_id uuid primary key references chat(id) on delete cascade,
    persona_id uuid not null references persona(id) on delete cascade
)";

const DRAFT: &str = "draft";
const USER: &str = "user";
const GROUP: &str = "group";
const SYSTEM: &str = "system";

/// The fixed id of the bundled default persona seeded by migration.
pub const BUILTIN_ID: &str = "00000000-0000-4000-8000-000000000001";

/// Where a persona sits in the priority order: personal first, then a group's, then everyone's.
fn rank(row: &persona::Model, user: Uuid, groups: &[Uuid]) -> Option<u8> {
    match row.target_kind.as_str() {
        USER if row.target_id == Some(user) => Some(0),
        GROUP if row.target_id.is_some_and(|id| groups.contains(&id)) => Some(1),
        // An authored service-wide persona wins over the bundled character; the bundled one is
        // the fallback when nothing else applies (and the default on a fresh installation).
        SYSTEM if row.builtin => Some(3),
        SYSTEM => Some(2),
        _ => None,
    }
}

/// Whether this caller may see the persona at all: the author, the group's members, or everyone
/// for a system persona.
fn visible(row: &persona::Model, user: Uuid, groups: &[Uuid]) -> bool {
    if row.owner_id == Some(user) {
        return true;
    }
    match row.target_kind.as_str() {
        GROUP => row.target_id.is_some_and(|id| groups.contains(&id)),
        SYSTEM => true,
        _ => false,
    }
}

/// A persona a chat may speak with: visible and not a draft.
fn selectable(row: &persona::Model, user: Uuid, groups: &[Uuid]) -> bool {
    visible(row, user, groups) && rank(row, user, groups).is_some()
}

/// Who may edit a persona: its author, the group's members, or any administrator for a system one.
fn may_edit(row: &persona::Model, user: Uuid, groups: &[Uuid], access: Access) -> bool {
    if row.builtin {
        // The bundled base character is product content: an administrator may adjust its text,
        // but it cannot be deleted or moved away from the whole service.
        return access >= Access::Admin;
    }
    if row.owner_id == Some(user) {
        return true;
    }
    match row.target_kind.as_str() {
        GROUP => row.target_id.is_some_and(|id| groups.contains(&id)),
        SYSTEM => access >= Access::Admin,
        _ => false,
    }
}

fn group_ids(groups: &[GroupRef]) -> Vec<Uuid> {
    groups.iter().map(|group| group.id).collect()
}

async fn visible_personas(call: &Call) -> Result<(Vec<persona::Model>, Vec<GroupRef>)> {
    let user = call.user_id()?;
    let groups = call.objects.groups().await?;
    let ids = group_ids(&groups);
    let rows = persona::Entity::find()
        .order_by_asc(persona::Column::Name)
        .all(call.db.conn())
        .await?;
    Ok((
        rows.into_iter()
            .filter(|row| visible(row, user, &ids))
            .collect(),
        groups,
    ))
}

/// The personas a chat may choose from, in the order the picker shows them.
fn candidates<'a>(
    rows: &'a [persona::Model],
    user: Uuid,
    groups: &[Uuid],
) -> Vec<&'a persona::Model> {
    let mut list: Vec<&persona::Model> = rows
        .iter()
        .filter(|row| selectable(row, user, groups))
        .collect();
    list.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then(left.id.cmp(&right.id))
    });
    list
}

/// The default persona: personal first, then a group's, then the whole service's; ties by name.
fn default_candidate<'a>(
    rows: &'a [persona::Model],
    user: Uuid,
    groups: &[Uuid],
) -> Option<&'a persona::Model> {
    candidates(rows, user, groups)
        .into_iter()
        .min_by(|left, right| {
            rank(left, user, groups)
                .unwrap_or(u8::MAX)
                .cmp(&rank(right, user, groups).unwrap_or(u8::MAX))
                .then(left.name.to_lowercase().cmp(&right.name.to_lowercase()))
                .then(left.id.cmp(&right.id))
        })
}

/// The persona of a chat: the one it was bound to, or the default for its owner.
async fn resolve(call: &Call, chat: Option<Uuid>) -> Result<Option<persona::Model>> {
    if call.access < Access::User {
        return Ok(None);
    }
    let Some(caller) = call.user.as_ref() else {
        return Ok(None);
    };
    let (rows, groups) = visible_personas(call).await?;
    let ids = group_ids(&groups);
    if let Some(chat) = chat
        && let Some(binding) = chat_persona::Entity::find_by_id(chat)
            .one(call.db.conn())
            .await?
        && let Some(row) = rows.iter().find(|row| row.id == binding.persona_id)
        && selectable(row, caller.id, &ids)
    {
        return Ok(Some(row.clone()));
    }
    Ok(default_candidate(&rows, caller.id, &ids).cloned())
}

#[icarus_plugin_api::async_trait]
impl Plugin for Personas {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    fn migrations(&self) -> Vec<Migration> {
        vec![
            Migration::new("0001_create_persona", CREATE_PERSONA),
            Migration::new("0002_persona_owner_index", INDEX_PERSONA_OWNER),
            Migration::new("0003_persona_target_index", INDEX_PERSONA_TARGET),
            Migration::new("0004_create_chat_persona", CREATE_CHAT_PERSONA),
            Migration::new("0005_builtin_persona", BUILTIN_PERSONA),
        ]
    }

    fn pages(&self) -> Vec<PageDef> {
        vec![PageDef::user("personas")]
    }

    fn router(&self) -> Option<Router<RouteHost>> {
        Some(
            Router::new()
                .route("/overview", get(overview))
                .route("/picker", get(picker))
                .route("/personas", post(create))
                .route("/personas/{id}", put(update).delete(remove))
                .route("/chat/{id}", put(bind)),
        )
    }

    async fn prompt(&self, call: &Call) -> Vec<Section> {
        let Ok(Some(row)) = resolve(call, call.chat.as_ref().map(|chat| chat.id)).await else {
            // No persona applies: the soul stays empty, and that is a valid installation (D7).
            return Vec::new();
        };
        vec![
            Section::soul("Persona", row.instruction),
            Section::rules("Your name", format!("Your name is {}.", row.name)),
        ]
    }
}

// ---------------------------------------------------------------- the panel's data

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TargetView {
    kind: String,
    id: Option<Uuid>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PersonaView {
    id: Uuid,
    name: String,
    instruction: String,
    target: TargetView,
    can_edit: bool,
    can_delete: bool,
    is_owner: bool,
    builtin: bool,
}

#[derive(Serialize)]
struct GroupView {
    id: Uuid,
    name: String,
}

#[derive(Serialize)]
struct ChoiceView {
    id: Uuid,
    name: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PickerView {
    choices: Vec<ChoiceView>,
    active: Option<ChoiceView>,
}

fn choice(row: &persona::Model) -> ChoiceView {
    ChoiceView {
        id: row.id,
        name: row.name.clone(),
    }
}

fn view(call: &Call, user: Uuid, row: &persona::Model, groups: &[GroupRef]) -> PersonaView {
    let can_edit = may_edit(row, user, &group_ids(groups), call.access);
    PersonaView {
        id: row.id,
        name: row.name.clone(),
        instruction: row.instruction.clone(),
        target: TargetView {
            kind: row.target_kind.clone(),
            // The person a personal persona belongs to is its author, already in `isOwner`.
            id: (row.target_kind == GROUP)
                .then_some(row.target_id)
                .flatten(),
        },
        can_edit,
        can_delete: can_edit && !row.builtin,
        is_owner: row.owner_id == Some(user),
        builtin: row.builtin,
    }
}

// ---------------------------------------------------------------- routes

/// Everything the page shows: the personas this caller may see, their groups and their level.
async fn overview(
    State(env): State<RouteHost>,
    headers: HeaderMap,
) -> std::result::Result<Json<Value>, RouteError> {
    let call = env.call("personas", &headers).await?;
    call.require_page(Access::User)?;
    let user = call.user_id().map_err(RouteError::from)?;
    let (rows, groups) = visible_personas(&call).await.map_err(RouteError::from)?;
    let views: Vec<PersonaView> = rows
        .iter()
        .map(|row| view(&call, user, row, &groups))
        .collect();
    let groups: Vec<GroupView> = groups
        .iter()
        .map(|group| GroupView {
            id: group.id,
            name: group.name.clone(),
        })
        .collect();
    Ok(Json(json!({
        "personas": views,
        "groups": groups,
        "admin": call.access >= Access::Admin,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PickerQuery {
    #[serde(default)]
    chat_id: Option<Uuid>,
}

/// The chat picker: who a new chat may speak with, and who it speaks with now.
async fn picker(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    Query(query): Query<PickerQuery>,
) -> std::result::Result<Json<Value>, RouteError> {
    let call = env.call("personas", &headers).await?;
    call.require_page(Access::User)?;
    let user = call.user_id().map_err(RouteError::from)?;
    if let Some(chat) = query.chat_id
        && call
            .objects
            .chat(chat)
            .await
            .map_err(RouteError::from)?
            .is_none()
    {
        return Err(RouteError::not_found("there is no such chat"));
    }
    let (rows, groups) = visible_personas(&call).await.map_err(RouteError::from)?;
    let ids = group_ids(&groups);
    let choices: Vec<ChoiceView> = candidates(&rows, user, &ids)
        .into_iter()
        .map(choice)
        .collect();
    let active = resolve(&call, query.chat_id)
        .await
        .map_err(RouteError::from)?
        .map(|row| choice(&row));
    Ok(Json(json!(PickerView { choices, active })))
}

#[derive(Deserialize)]
struct TargetWrite {
    kind: String,
    #[serde(default)]
    id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersonaWrite {
    name: String,
    instruction: String,
    target: TargetWrite,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BindWrite {
    #[serde(default)]
    persona_id: Option<Uuid>,
}

fn bad(message: impl Into<String>) -> RouteError {
    RouteError::new(StatusCode::BAD_REQUEST, message)
}

/// The stored pair (audience kind, audience id) after checking the caller may choose it.
/// The stored pair a request names, before the checks: the same pair means an unchanged audience.
fn requested_target(input: &TargetWrite, owner: Uuid) -> (String, Option<Uuid>) {
    match input.kind.as_str() {
        USER => (USER.to_owned(), Some(owner)),
        GROUP => (GROUP.to_owned(), input.id),
        other => (other.to_owned(), None),
    }
}

async fn resolved_target(
    call: &Call,
    target: &TargetWrite,
    owner: Uuid,
) -> std::result::Result<(String, Option<Uuid>), RouteError> {
    match target.kind.as_str() {
        DRAFT => Ok((DRAFT.to_owned(), None)),
        USER => Ok((USER.to_owned(), Some(owner))),
        GROUP => {
            let id = target
                .id
                .ok_or_else(|| bad("a group persona needs a group"))?;
            let groups = call.objects.groups().await.map_err(RouteError::from)?;
            if !groups.iter().any(|group| group.id == id) {
                return Err(RouteError::forbidden("you are not a member of that group"));
            }
            Ok((GROUP.to_owned(), Some(id)))
        }
        SYSTEM => {
            if call.access < Access::Admin {
                return Err(RouteError::forbidden(
                    "only an administrator may assign a persona to the whole service",
                ));
            }
            Ok((SYSTEM.to_owned(), None))
        }
        other => Err(bad(format!("unknown audience `{other}`"))),
    }
}

fn clean(name: &str, instruction: &str) -> std::result::Result<(String, String), RouteError> {
    let name = name.trim();
    let instruction = instruction.trim();
    if name.is_empty() {
        return Err(bad("a persona needs a name"));
    }
    if instruction.is_empty() {
        return Err(bad("a persona needs an instruction"));
    }
    Ok((name.to_owned(), instruction.to_owned()))
}

async fn create(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    Json(input): Json<PersonaWrite>,
) -> std::result::Result<Json<Value>, RouteError> {
    let call = env.call("personas", &headers).await?;
    call.require_page(Access::User)?;
    let owner = call.user_id().map_err(RouteError::from)?;
    let (name, instruction) = clean(&input.name, &input.instruction)?;
    let (kind, id) = resolved_target(&call, &input.target, owner).await?;
    let row = persona::ActiveModel {
        id: Set(Uuid::new_v4()),
        owner_id: Set(Some(owner)),
        name: Set(name),
        instruction: Set(instruction),
        target_kind: Set(kind),
        target_id: Set(id),
        builtin: Set(false),
        created_at: Set(Utc::now()),
    }
    .insert(call.db.conn())
    .await
    .map_err(RouteError::from)?;
    Ok(Json(json!({ "id": row.id })))
}

async fn update(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(input): Json<PersonaWrite>,
) -> std::result::Result<Json<Value>, RouteError> {
    let call = env.call("personas", &headers).await?;
    call.require_page(Access::User)?;
    let user = call.user_id().map_err(RouteError::from)?;
    let row = persona::Entity::find_by_id(id)
        .one(call.db.conn())
        .await
        .map_err(RouteError::from)?
        .ok_or_else(|| RouteError::not_found("there is no such persona"))?;
    let groups = call.objects.groups().await.map_err(RouteError::from)?;
    if !may_edit(&row, user, &group_ids(&groups), call.access) {
        return Err(RouteError::forbidden(
            "only the author, the group's members or an administrator may edit this persona",
        ));
    }
    let (name, instruction) = clean(&input.name, &input.instruction)?;
    let current = (row.target_kind.clone(), row.target_id);
    if row.builtin && input.target.kind != SYSTEM {
        return Err(RouteError::forbidden(
            "the built-in persona always belongs to the whole service",
        ));
    }
    let target = if row.builtin
        || requested_target(&input.target, row.owner_id.unwrap_or(user)) == current
    {
        // Editing the text of an unchanged audience is an editor's right; only a change is the
        // author's alone. The check comes first so a new audience is never even resolved for
        // somebody who may not change it.
        current
    } else {
        if row.owner_id != Some(user) {
            return Err(RouteError::forbidden(
                "only the author may change who the persona is for",
            ));
        }
        resolved_target(&call, &input.target, row.owner_id.unwrap_or(user)).await?
    };
    let mut active: persona::ActiveModel = row.into();
    active.name = Set(name);
    active.instruction = Set(instruction);
    active.target_kind = Set(target.0);
    active.target_id = Set(target.1);
    let row = active
        .update(call.db.conn())
        .await
        .map_err(RouteError::from)?;
    Ok(Json(json!({ "id": row.id })))
}

async fn remove(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> std::result::Result<Json<Value>, RouteError> {
    let call = env.call("personas", &headers).await?;
    call.require_page(Access::User)?;
    let user = call.user_id().map_err(RouteError::from)?;
    let row = persona::Entity::find_by_id(id)
        .one(call.db.conn())
        .await
        .map_err(RouteError::from)?
        .ok_or_else(|| RouteError::not_found("there is no such persona"))?;
    if row.builtin {
        return Err(RouteError::forbidden(
            "the built-in Icarus persona cannot be deleted",
        ));
    }
    let groups = call.objects.groups().await.map_err(RouteError::from)?;
    if !may_edit(&row, user, &group_ids(&groups), call.access) {
        return Err(RouteError::forbidden(
            "only the author, the group's members or an administrator may delete this persona",
        ));
    }
    persona::Entity::delete_by_id(id)
        .exec(call.db.conn())
        .await
        .map_err(RouteError::from)?;
    Ok(Json(json!({ "ok": true })))
}

/// Choose the persona of a chat before its first message; `null` returns it to the default.
async fn bind(
    State(env): State<RouteHost>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(input): Json<BindWrite>,
) -> std::result::Result<Json<Value>, RouteError> {
    let call = env.call("personas", &headers).await?;
    call.require_page(Access::User)?;
    let user = call.user_id().map_err(RouteError::from)?;
    let chat = call
        .objects
        .chat(id)
        .await
        .map_err(RouteError::from)?
        .ok_or_else(|| RouteError::not_found("there is no such chat"))?;
    let Some(persona_id) = input.persona_id else {
        chat_persona::Entity::delete_by_id(chat.id)
            .exec(call.db.conn())
            .await
            .map_err(RouteError::from)?;
        return Ok(Json(json!({ "personaId": Value::Null })));
    };
    let row = persona::Entity::find_by_id(persona_id)
        .one(call.db.conn())
        .await
        .map_err(RouteError::from)?
        .ok_or_else(|| RouteError::not_found("there is no such persona"))?;
    let groups = call.objects.groups().await.map_err(RouteError::from)?;
    if !selectable(&row, user, &group_ids(&groups)) {
        return Err(RouteError::forbidden(
            "this persona is not available to you",
        ));
    }
    if let Some(existing) = chat_persona::Entity::find_by_id(chat.id)
        .one(call.db.conn())
        .await
        .map_err(RouteError::from)?
    {
        let mut active: chat_persona::ActiveModel = existing.into();
        active.persona_id = Set(persona_id);
        active
            .update(call.db.conn())
            .await
            .map_err(RouteError::from)?;
    } else {
        chat_persona::ActiveModel {
            chat_id: Set(chat.id),
            persona_id: Set(persona_id),
        }
        .insert(call.db.conn())
        .await
        .map_err(RouteError::from)?;
    }
    Ok(Json(json!({ "personaId": persona_id })))
}
