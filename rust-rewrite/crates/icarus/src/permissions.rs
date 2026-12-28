//! Object access: roles on one object and the subjects they are granted to.
//!
//! Every object (`chat`, `artifact`, a future plugin's panel object) has an owner grant and
//! optional grants to users, groups and every registered person. Public links are disabled for
//! now, so anonymous grants neither get created nor grant access. The highest role among all
//! matching grants is the caller's role.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use icarus_core::{AccessEntry, GeneralScope, ObjectAccess, ObjectRole, SubjectKind};
use sea_orm::{
    ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QuerySelect, Set,
    TransactionTrait, sea_query::OnConflict,
};
use uuid::Uuid;

use crate::entity::{app_group, app_user, group_member, object_access, panel_item};

pub const CHAT: &str = "chat";

/// A person-specific marker excluding them from every grant on the object.
const LEFT_ROLE: &str = "left";

/// Who is asking for an object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Viewer {
    Anonymous,
    User(Uuid),
}

#[derive(Debug)]
pub enum PermissionError {
    NotFound(&'static str),
    Forbidden(&'static str),
    BadRequest(String),
    Db(DbErr),
}

impl PermissionError {
    pub fn message(&self) -> String {
        match self {
            Self::NotFound(what) => format!("{what} not found"),
            Self::Forbidden(message) => (*message).to_owned(),
            Self::BadRequest(message) => message.clone(),
            Self::Db(error) => format!("database error: {error}"),
        }
    }
}

impl From<DbErr> for PermissionError {
    fn from(error: DbErr) -> Self {
        Self::Db(error)
    }
}

impl std::fmt::Display for PermissionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for PermissionError {}

fn applies(row: &object_access::Model, viewer: Viewer, groups: &[Uuid]) -> bool {
    match viewer {
        // Public links are off: an anonymous caller never gets an object role.
        Viewer::Anonymous => false,
        Viewer::User(id) => match row.subject_kind.as_str() {
            "user" => row.subject_id == id,
            "group" => groups.contains(&row.subject_id),
            "registered" | "anonymous" => true,
            _ => false,
        },
    }
}

async fn groups_of(db: &DatabaseConnection, viewer: Viewer) -> Result<Vec<Uuid>, DbErr> {
    let Viewer::User(id) = viewer else {
        return Ok(Vec::new());
    };
    Ok(group_member::Entity::find()
        .filter(group_member::Column::UserId.eq(id))
        .all(db)
        .await?
        .into_iter()
        .map(|row| row.group_id)
        .collect())
}

fn rank(map: &mut HashMap<Uuid, ObjectRole>, id: Uuid, role: ObjectRole) {
    map.entry(id)
        .and_modify(|current| {
            if role > *current {
                *current = role;
            }
        })
        .or_insert(role);
}

async fn rows_for(
    db: &DatabaseConnection,
    kind: &str,
    id: Uuid,
) -> Result<Vec<object_access::Model>, DbErr> {
    object_access::Entity::find()
        .filter(object_access::Column::ObjectKind.eq(kind))
        .filter(object_access::Column::ObjectId.eq(id))
        .all(db)
        .await
}

/// The caller's role on one object, if any.
pub async fn role_for(
    db: &DatabaseConnection,
    kind: &str,
    id: Uuid,
    viewer: Viewer,
) -> Result<Option<ObjectRole>, DbErr> {
    let groups = groups_of(db, viewer).await?;
    let rows = rows_for(db, kind, id).await?;
    if let Viewer::User(id) = viewer
        && rows.iter().any(|row| {
            row.subject_kind == SubjectKind::User.slug()
                && row.subject_id == id
                && row.role == LEFT_ROLE
        })
    {
        return Ok(None);
    }
    Ok(rows
        .iter()
        .filter(|row| applies(row, viewer, &groups))
        .filter_map(|row| ObjectRole::parse(&row.role))
        .max())
}

/// Roles on every object of one kind the caller may read.
pub async fn roles_for(
    db: &DatabaseConnection,
    kind: &str,
    viewer: Viewer,
) -> Result<HashMap<Uuid, ObjectRole>, DbErr> {
    let groups = groups_of(db, viewer).await?;
    let rows = object_access::Entity::find()
        .filter(object_access::Column::ObjectKind.eq(kind))
        .all(db)
        .await?;
    let left: HashSet<Uuid> = match viewer {
        Viewer::User(id) => rows
            .iter()
            .filter(|row| {
                row.subject_kind == SubjectKind::User.slug()
                    && row.subject_id == id
                    && row.role == LEFT_ROLE
            })
            .map(|row| row.object_id)
            .collect(),
        Viewer::Anonymous => HashSet::new(),
    };
    let mut roles = HashMap::new();
    for row in rows.iter().filter(|row| applies(row, viewer, &groups)) {
        if left.contains(&row.object_id) {
            continue;
        }
        if let Some(role) = ObjectRole::parse(&row.role) {
            rank(&mut roles, row.object_id, role);
        }
    }
    Ok(roles)
}

/// Every person who has any role on one object, plus its owner. The panel bulletin uses this
/// as the audience of an event: only people who may already read the object receive it.
pub async fn audience(
    db: &DatabaseConnection,
    kind: &str,
    id: Uuid,
    owner_id: Uuid,
) -> Result<HashSet<Uuid>, DbErr> {
    let mut users = HashSet::from([owner_id]);
    let rows = rows_for(db, kind, id).await?;
    let left: HashSet<Uuid> = rows
        .iter()
        .filter(|row| row.subject_kind == SubjectKind::User.slug() && row.role == LEFT_ROLE)
        .map(|row| row.subject_id)
        .collect();
    for row in rows {
        if ObjectRole::parse(&row.role).is_none() {
            continue;
        }
        match row.subject_kind.as_str() {
            "user" => {
                users.insert(row.subject_id);
            }
            "group" => {
                let members = group_member::Entity::find()
                    .filter(group_member::Column::GroupId.eq(row.subject_id))
                    .all(db)
                    .await?;
                users.extend(members.into_iter().map(|member| member.user_id));
            }
            "registered" => {
                let all = app_user::Entity::find().all(db).await?;
                users.extend(all.into_iter().map(|user| user.id));
            }
            _ => {}
        }
    }
    users.retain(|user| !left.contains(user));
    Ok(users)
}

/// Roles on every object of every kind the caller may read: the sidebar filters items with it.
pub async fn all_roles(
    db: &DatabaseConnection,
    viewer: Viewer,
) -> Result<HashMap<(String, Uuid), ObjectRole>, DbErr> {
    let groups = groups_of(db, viewer).await?;
    let rows = object_access::Entity::find().all(db).await?;
    let left: HashSet<(String, Uuid)> = match viewer {
        Viewer::User(id) => rows
            .iter()
            .filter(|row| {
                row.subject_kind == SubjectKind::User.slug()
                    && row.subject_id == id
                    && row.role == LEFT_ROLE
            })
            .map(|row| (row.object_kind.clone(), row.object_id))
            .collect(),
        Viewer::Anonymous => HashSet::new(),
    };
    let mut roles = HashMap::new();
    for row in rows.iter().filter(|row| applies(row, viewer, &groups)) {
        let key = (row.object_kind.clone(), row.object_id);
        if left.contains(&key) {
            continue;
        }
        if let Some(role) = ObjectRole::parse(&row.role) {
            let key = (row.object_kind.clone(), row.object_id);
            roles
                .entry(key)
                .and_modify(|current: &mut ObjectRole| {
                    if role > *current {
                        *current = role;
                    }
                })
                .or_insert(role);
        }
    }
    Ok(roles)
}

/// The object kind and id behind a panel row. Chats use the conversation id; a plugin object
/// uses its plugin id and the item id.
pub fn item_object(item: &panel_item::Model) -> (String, Uuid) {
    if item.kind == "chat" {
        (CHAT.to_owned(), item.chat_id.unwrap_or(item.id))
    } else {
        (
            item.plugin.clone().unwrap_or_else(|| item.kind.clone()),
            item.id,
        )
    }
}

/// The creator of a new object becomes its owner.
pub async fn own(
    db: &DatabaseConnection,
    kind: &str,
    id: Uuid,
    user_id: Uuid,
) -> Result<(), DbErr> {
    let existing_owner = object_access::Entity::find()
        .filter(object_access::Column::ObjectKind.eq(kind))
        .filter(object_access::Column::ObjectId.eq(id))
        .filter(object_access::Column::Role.eq(ObjectRole::Owner.slug()))
        .one(db)
        .await?;
    if let Some(owner) = existing_owner {
        if owner.subject_kind == SubjectKind::User.slug() && owner.subject_id == user_id {
            return Ok(());
        }
        return Err(DbErr::Custom("the object already has an owner".into()));
    }
    let now = Utc::now();
    object_access::Entity::insert(object_access::ActiveModel {
        object_kind: Set(kind.to_owned()),
        object_id: Set(id),
        subject_kind: Set(SubjectKind::User.slug().to_owned()),
        subject_id: Set(user_id),
        role: Set(ObjectRole::Owner.slug().to_owned()),
        created_at: Set(now),
        updated_at: Set(now),
    })
    .on_conflict(
        OnConflict::columns([
            object_access::Column::ObjectKind,
            object_access::Column::ObjectId,
            object_access::Column::SubjectKind,
            object_access::Column::SubjectId,
        ])
        .update_columns([
            object_access::Column::Role,
            object_access::Column::UpdatedAt,
        ])
        .to_owned(),
    )
    .exec_without_returning(db)
    .await?;
    Ok(())
}

async fn require_owner(
    db: &DatabaseConnection,
    kind: &str,
    id: Uuid,
    actor: Uuid,
) -> Result<(), PermissionError> {
    match role_for(db, kind, id, Viewer::User(actor)).await? {
        Some(role) if role.can_share() => Ok(()),
        _ => Err(PermissionError::Forbidden(
            "only the owner can manage access",
        )),
    }
}

fn concrete_subject_id(
    subject_kind: SubjectKind,
    subject_id: Option<Uuid>,
) -> Result<Uuid, PermissionError> {
    match subject_kind {
        SubjectKind::User | SubjectKind::Group => {
            subject_id.ok_or_else(|| PermissionError::BadRequest("a subject id is required".into()))
        }
        SubjectKind::Registered | SubjectKind::Anonymous => {
            if subject_id.is_some() {
                return Err(PermissionError::BadRequest(
                    "the general subjects have no id".into(),
                ));
            }
            Ok(Uuid::nil())
        }
    }
}

async fn validate_subject(
    db: &DatabaseConnection,
    subject_kind: SubjectKind,
    subject_id: Uuid,
) -> Result<(), PermissionError> {
    match subject_kind {
        SubjectKind::User => {
            if app_user::Entity::find_by_id(subject_id)
                .one(db)
                .await?
                .is_none()
            {
                return Err(PermissionError::NotFound("user"));
            }
        }
        SubjectKind::Group => {
            if app_group::Entity::find_by_id(subject_id)
                .one(db)
                .await?
                .is_none()
            {
                return Err(PermissionError::NotFound("group"));
            }
        }
        SubjectKind::Registered | SubjectKind::Anonymous => {}
    }
    Ok(())
}

async fn require_general_admin(
    db: &DatabaseConnection,
    kind: &str,
    actor: Uuid,
) -> Result<(), PermissionError> {
    if !matches!(kind, "skill" | "mcp_server") {
        return Ok(());
    }
    let is_admin = app_user::Entity::find_by_id(actor)
        .one(db)
        .await?
        .is_some_and(|user| user.role == "admin");
    if is_admin {
        Ok(())
    } else {
        Err(PermissionError::Forbidden(
            "only an administrator shares a skill or MCP server with everyone",
        ))
    }
}

/// Grant `role` to one subject. Ownership itself is not transferable through this call.
pub async fn grant(
    db: &DatabaseConnection,
    kind: &str,
    id: Uuid,
    subject_kind: SubjectKind,
    subject_id: Option<Uuid>,
    role: ObjectRole,
    actor: Uuid,
) -> Result<(), PermissionError> {
    require_owner(db, kind, id, actor).await?;
    if role == ObjectRole::Owner {
        return Err(PermissionError::BadRequest(
            "the owner role cannot be granted".into(),
        ));
    }
    if subject_kind == SubjectKind::Anonymous {
        return Err(PermissionError::BadRequest(
            "public links are disabled; share with people, groups or all registered people".into(),
        ));
    }
    if subject_kind == SubjectKind::Registered {
        require_general_admin(db, kind, actor).await?;
    }
    let subject_id = concrete_subject_id(subject_kind, subject_id)?;
    validate_subject(db, subject_kind, subject_id).await?;
    let existing = object_access::Entity::find()
        .filter(object_access::Column::ObjectKind.eq(kind))
        .filter(object_access::Column::ObjectId.eq(id))
        .filter(object_access::Column::SubjectKind.eq(subject_kind.slug()))
        .filter(object_access::Column::SubjectId.eq(subject_id))
        .one(db)
        .await?;
    if existing.is_some_and(|row| row.role == ObjectRole::Owner.slug()) {
        return Err(PermissionError::BadRequest(
            "the owner's access cannot be changed".into(),
        ));
    }
    let now = Utc::now();
    object_access::Entity::insert(object_access::ActiveModel {
        object_kind: Set(kind.to_owned()),
        object_id: Set(id),
        subject_kind: Set(subject_kind.slug().to_owned()),
        subject_id: Set(subject_id),
        role: Set(role.slug().to_owned()),
        created_at: Set(now),
        updated_at: Set(now),
    })
    .on_conflict(
        OnConflict::columns([
            object_access::Column::ObjectKind,
            object_access::Column::ObjectId,
            object_access::Column::SubjectKind,
            object_access::Column::SubjectId,
        ])
        .update_columns([
            object_access::Column::Role,
            object_access::Column::UpdatedAt,
        ])
        .to_owned(),
    )
    .exec_without_returning(db)
    .await?;
    Ok(())
}

/// Remove one subject's grant. The owner's own grant stays.
pub async fn revoke(
    db: &DatabaseConnection,
    kind: &str,
    id: Uuid,
    subject_kind: SubjectKind,
    subject_id: Option<Uuid>,
    actor: Uuid,
) -> Result<(), PermissionError> {
    require_owner(db, kind, id, actor).await?;
    let subject_id = concrete_subject_id(subject_kind, subject_id)?;
    let existing = object_access::Entity::find()
        .filter(object_access::Column::ObjectKind.eq(kind))
        .filter(object_access::Column::ObjectId.eq(id))
        .filter(object_access::Column::SubjectKind.eq(subject_kind.slug()))
        .filter(object_access::Column::SubjectId.eq(subject_id))
        .one(db)
        .await?;
    if existing.is_some_and(|row| row.role == ObjectRole::Owner.slug()) {
        return Err(PermissionError::BadRequest(
            "the owner cannot be removed".into(),
        ));
    }
    object_access::Entity::delete_many()
        .filter(object_access::Column::ObjectKind.eq(kind))
        .filter(object_access::Column::ObjectId.eq(id))
        .filter(object_access::Column::SubjectKind.eq(subject_kind.slug()))
        .filter(object_access::Column::SubjectId.eq(subject_id))
        .exec(db)
        .await?;
    Ok(())
}

/// Set who may open the object in general: restricted or every registered person. Public links
/// are disabled until static public pages exist.
pub async fn set_general(
    db: &DatabaseConnection,
    kind: &str,
    id: Uuid,
    scope: GeneralScope,
    role: ObjectRole,
    actor: Uuid,
) -> Result<(), PermissionError> {
    require_owner(db, kind, id, actor).await?;
    if role == ObjectRole::Owner {
        return Err(PermissionError::BadRequest(
            "the general access cannot be owner".into(),
        ));
    }
    if matches!(kind, "skill" | "mcp_server") && scope != GeneralScope::Restricted {
        require_general_admin(db, kind, actor).await?;
    }
    if scope == GeneralScope::Public {
        return Err(PermissionError::BadRequest(
            "public links are disabled; the widest general access is all registered people".into(),
        ));
    }
    let txn = db.begin().await?;
    object_access::Entity::delete_many()
        .filter(object_access::Column::ObjectKind.eq(kind))
        .filter(object_access::Column::ObjectId.eq(id))
        .filter(object_access::Column::SubjectKind.is_in(["registered", "anonymous"]))
        .exec(&txn)
        .await?;
    let subject_kind = match scope {
        GeneralScope::Restricted => None,
        GeneralScope::Members => Some(SubjectKind::Registered),
        GeneralScope::Public => Some(SubjectKind::Anonymous),
    };
    if let Some(subject_kind) = subject_kind {
        let now = Utc::now();
        object_access::Entity::insert(object_access::ActiveModel {
            object_kind: Set(kind.to_owned()),
            object_id: Set(id),
            subject_kind: Set(subject_kind.slug().to_owned()),
            subject_id: Set(Uuid::nil()),
            role: Set(role.slug().to_owned()),
            created_at: Set(now),
            updated_at: Set(now),
        })
        .exec_without_returning(&txn)
        .await?;
    }
    txn.commit().await?;
    Ok(())
}

/// Everything the sharing dialog shows: owner and explicit people/groups first, then the
/// general scope. Only the owner may read it.
pub async fn access_view(
    db: &DatabaseConnection,
    kind: &str,
    id: Uuid,
    actor: Uuid,
) -> Result<ObjectAccess, PermissionError> {
    require_owner(db, kind, id, actor).await?;
    let rows = rows_for(db, kind, id).await?;
    let users: HashMap<Uuid, app_user::Model> = app_user::Entity::find()
        .all(db)
        .await?
        .into_iter()
        .map(|user| (user.id, user))
        .collect();
    let groups: HashMap<Uuid, app_group::Model> = app_group::Entity::find()
        .all(db)
        .await?
        .into_iter()
        .map(|group| (group.id, group))
        .collect();

    let mut entries = Vec::new();
    let mut registered_role = None;
    for row in rows {
        let Some(role) = ObjectRole::parse(&row.role) else {
            continue;
        };
        match row.subject_kind.as_str() {
            "anonymous" => {}
            "registered" => {
                registered_role =
                    Some(registered_role.map_or(role, |current: ObjectRole| current.max(role)))
            }
            "user" => {
                let Some(user) = users.get(&row.subject_id) else {
                    continue;
                };
                entries.push(AccessEntry {
                    subject_kind: SubjectKind::User,
                    subject_id: Some(user.id.to_string()),
                    role,
                    name: user.display_name.clone(),
                    detail: Some(user.external_id.clone()),
                    is_self: user.id == actor,
                });
            }
            "group" => {
                let Some(group) = groups.get(&row.subject_id) else {
                    continue;
                };
                entries.push(AccessEntry {
                    subject_kind: SubjectKind::Group,
                    subject_id: Some(group.id.to_string()),
                    role,
                    name: group.name.clone(),
                    detail: None,
                    is_self: false,
                });
            }
            _ => {}
        }
    }
    entries.sort_by(|left, right| {
        right
            .role
            .cmp(&left.role)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    let (scope, general_role) = if let Some(role) = registered_role {
        (GeneralScope::Members, role)
    } else {
        (GeneralScope::Restricted, ObjectRole::Viewer)
    };
    Ok(ObjectAccess {
        entries,
        scope,
        general_role,
    })
}

/// Leave a shared object: exclude this person from every grant until it is shared with them
/// again. The owner cannot leave their own object.
pub async fn leave(
    db: &DatabaseConnection,
    kind: &str,
    id: Uuid,
    actor: Uuid,
) -> Result<(), PermissionError> {
    let txn = db.begin().await?;
    let rows = object_access::Entity::find()
        .filter(object_access::Column::ObjectKind.eq(kind))
        .filter(object_access::Column::ObjectId.eq(id))
        .lock_exclusive()
        .all(&txn)
        .await?;
    let is_owner = rows.iter().any(|row| {
        row.subject_kind == SubjectKind::User.slug()
            && row.subject_id == actor
            && row.role == ObjectRole::Owner.slug()
    });
    if is_owner {
        return Err(PermissionError::Forbidden(
            "the owner cannot leave their own object",
        ));
    }
    let groups: Vec<Uuid> = group_member::Entity::find()
        .filter(group_member::Column::UserId.eq(actor))
        .all(&txn)
        .await?
        .into_iter()
        .map(|row| row.group_id)
        .collect();
    let has_access = rows.iter().any(|row| {
        applies(row, Viewer::User(actor), &groups)
            && row.role != LEFT_ROLE
            && ObjectRole::parse(&row.role).is_some()
    });
    if !has_access {
        return Err(PermissionError::NotFound("object access"));
    }
    let now = Utc::now();
    object_access::Entity::insert(object_access::ActiveModel {
        object_kind: Set(kind.to_owned()),
        object_id: Set(id),
        subject_kind: Set(SubjectKind::User.slug().to_owned()),
        subject_id: Set(actor),
        role: Set(LEFT_ROLE.to_owned()),
        created_at: Set(now),
        updated_at: Set(now),
    })
    .on_conflict(
        OnConflict::columns([
            object_access::Column::ObjectKind,
            object_access::Column::ObjectId,
            object_access::Column::SubjectKind,
            object_access::Column::SubjectId,
        ])
        .update_columns([
            object_access::Column::Role,
            object_access::Column::UpdatedAt,
        ])
        .to_owned(),
    )
    .exec_without_returning(&txn)
    .await?;
    txn.commit().await?;
    Ok(())
}

/// Remove every grant of a deleted object.
pub async fn forget_object(db: &DatabaseConnection, kind: &str, id: Uuid) -> Result<(), DbErr> {
    object_access::Entity::delete_many()
        .filter(object_access::Column::ObjectKind.eq(kind))
        .filter(object_access::Column::ObjectId.eq(id))
        .exec(db)
        .await?;
    Ok(())
}

/// Remove a deleted group's grants.
pub async fn forget_group(db: &DatabaseConnection, group_id: Uuid) -> Result<(), DbErr> {
    object_access::Entity::delete_many()
        .filter(object_access::Column::SubjectKind.eq(SubjectKind::Group.slug()))
        .filter(object_access::Column::SubjectId.eq(group_id))
        .exec(db)
        .await?;
    Ok(())
}
