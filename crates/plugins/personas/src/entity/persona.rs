//! A persona: a name, an instruction and the audience it is assigned to.
//!
//! The schema is the plugin's own; the foreign key into `public.app_user` is deliberate — a
//! persona disappears with the person who wrote it, and the engine never reads this table.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "persona", schema_name = "plugin_personas")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    /// The author, who alone may change the audience; `None` for the bundled built-in persona.
    pub owner_id: Option<Uuid>,
    pub name: String,
    pub instruction: String,
    /// `draft`, `user`, `group` or `system`.
    pub target_kind: String,
    /// The person or the group; `None` for a draft and for the whole service.
    pub target_id: Option<Uuid>,
    /// The bundled default Icarus persona: cannot be deleted and belongs to the whole service.
    pub builtin: bool,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
