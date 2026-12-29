//! The plugin's rows: the rotation of each task, the sticky provider and the counters.
//!
//! Configuration lives in the database, not in a file: the page and the router read the same row,
//! so what the administrator drags is exactly what the agent calls.

use chrono::{DateTime, NaiveDate, Utc};
use icarus_plugin_api::Call;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set, TransactionTrait,
    sea_query::{Expr, ExprTrait, OnConflict},
};

use crate::{
    entity::{provider, router, usage},
    providers::{self, Priority, ProviderDef, Task},
    state::State,
};

/// A configured provider: its row and the catalog entry the code can call.
#[derive(Clone)]
pub struct Slot {
    pub row: provider::Model,
    pub def: &'static ProviderDef,
}

impl Slot {
    pub fn priority(&self) -> Priority {
        Priority::parse(&self.row.priority).unwrap_or(Priority::Default)
    }

    pub fn state(&self) -> State {
        State::from_row(&self.row)
    }

    pub fn banned(&self, now: DateTime<Utc>) -> bool {
        State::from_row(&self.row).is_banned(now)
    }
}

/// The rows of one task, in display order: by priority rank, then by the dragged position.
pub async fn slots(call: &Call, task: Task) -> anyhow::Result<Vec<Slot>> {
    let rows = provider::Entity::find()
        .filter(provider::Column::Task.eq(task.slug()))
        .order_by_asc(provider::Column::Position)
        .all(call.db.conn())
        .await?;
    let mut slots: Vec<Slot> = rows
        .into_iter()
        .filter_map(|row| {
            let def = providers::provider(&row.provider)?;
            def.supports(task).then_some(Slot { row, def })
        })
        .collect();
    slots.sort_by(|left, right| {
        right
            .priority()
            .rank()
            .cmp(&left.priority().rank())
            .then(left.row.position.cmp(&right.row.position))
    });
    Ok(slots)
}

pub async fn row(
    call: &Call,
    task: Task,
    provider: &str,
) -> anyhow::Result<Option<provider::Model>> {
    Ok(
        provider::Entity::find_by_id((task.slug().to_owned(), provider.to_owned()))
            .one(call.db.conn())
            .await?,
    )
}

pub async fn next_position(call: &Call, task: Task) -> anyhow::Result<i32> {
    let last = provider::Entity::find()
        .filter(provider::Column::Task.eq(task.slug()))
        .order_by_desc(provider::Column::Position)
        .one(call.db.conn())
        .await?;
    Ok(last.map(|row| row.position + 1).unwrap_or(0))
}

pub async fn create(
    call: &Call,
    task: Task,
    provider_id: &str,
    priority: Priority,
) -> anyhow::Result<()> {
    provider::ActiveModel {
        task: Set(task.slug().to_owned()),
        provider: Set(provider_id.to_owned()),
        position: Set(next_position(call, task).await?),
        priority: Set(priority.slug().to_owned()),
        ..Default::default()
    }
    .insert(call.db.conn())
    .await?;
    Ok(())
}

pub async fn set_priority(
    call: &Call,
    task: Task,
    provider_id: &str,
    priority: Priority,
) -> anyhow::Result<()> {
    provider::Entity::update_many()
        .col_expr(provider::Column::Priority, Expr::value(priority.slug()))
        .filter(provider::Column::Task.eq(task.slug()))
        .filter(provider::Column::Provider.eq(provider_id))
        .exec(call.db.conn())
        .await?;
    Ok(())
}

/// Write the whole displayed order at once: the page drags rows inside one priority group, and
/// the position is meaningful only against that group.
pub async fn set_order(call: &Call, task: Task, ids: &[String]) -> anyhow::Result<()> {
    let txn = call.db.conn().begin().await?;
    for (position, id) in ids.iter().enumerate() {
        provider::Entity::update_many()
            .col_expr(provider::Column::Position, Expr::value(position as i32))
            .filter(provider::Column::Task.eq(task.slug()))
            .filter(provider::Column::Provider.eq(id.as_str()))
            .exec(&txn)
            .await?;
    }
    txn.commit().await?;
    Ok(())
}

pub async fn remove(call: &Call, task: Task, provider_id: &str) -> anyhow::Result<bool> {
    let deleted = provider::Entity::delete_many()
        .filter(provider::Column::Task.eq(task.slug()))
        .filter(provider::Column::Provider.eq(provider_id))
        .exec(call.db.conn())
        .await?
        .rows_affected;
    router::Entity::delete_many()
        .filter(router::Column::Task.eq(task.slug()))
        .filter(router::Column::Provider.eq(provider_id))
        .exec(call.db.conn())
        .await?;
    Ok(deleted > 0)
}

pub async fn save_state(call: &Call, row: &provider::Model, state: &State) -> anyhow::Result<()> {
    let mut active: provider::ActiveModel = row.clone().into();
    active.fails = Set(state.fails);
    active.banned_until = Set(state.banned_until);
    active.ban_reason = Set(state.ban_reason.map(|reason| reason.slug().to_owned()));
    active.last_error = Set(state.last_error.clone());
    active.last_error_at = Set(state.last_error_at);
    active.broken = Set(state.broken);
    active.broken_at = Set(state.broken_at);
    active.update(call.db.conn()).await?;
    Ok(())
}

/// A changed key is a new chance: the old quarantine, the broken flag and the counter go, in
/// every task that shares the key.
pub async fn clear_state(call: &Call, provider: &str) -> anyhow::Result<()> {
    for task in Task::ALL {
        if let Some(row) = row(call, task, provider).await? {
            save_state(call, &row, &State::default()).await?;
        }
    }
    Ok(())
}

pub async fn sticky(call: &Call, task: Task) -> anyhow::Result<Option<String>> {
    Ok(router::Entity::find_by_id(task.slug().to_owned())
        .one(call.db.conn())
        .await?
        .map(|row| row.provider))
}

pub async fn set_sticky(call: &Call, task: Task, provider_id: &str) -> anyhow::Result<()> {
    router::Entity::insert(router::ActiveModel {
        task: Set(task.slug().to_owned()),
        provider: Set(provider_id.to_owned()),
    })
    .on_conflict(
        OnConflict::column(router::Column::Task)
            .update_column(router::Column::Provider)
            .to_owned(),
    )
    .exec_without_returning(call.db.conn())
    .await?;
    Ok(())
}

/// One attempt: a success or a failure of a specific provider in a specific task.
pub async fn record_usage(
    call: &Call,
    task: Task,
    provider_id: &str,
    ok: bool,
    now: DateTime<Utc>,
) -> anyhow::Result<()> {
    let (new_ok, new_fail) = if ok { (1, 0) } else { (0, 1) };
    let increment = if ok {
        (
            usage::Column::Ok,
            Expr::col((usage::Entity, usage::Column::Ok)).add(1),
        )
    } else {
        (
            usage::Column::Fail,
            Expr::col((usage::Entity, usage::Column::Fail)).add(1),
        )
    };
    usage::Entity::insert(usage::ActiveModel {
        day: Set(now.date_naive()),
        task: Set(task.slug().to_owned()),
        provider: Set(provider_id.to_owned()),
        ok: Set(new_ok),
        fail: Set(new_fail),
    })
    .on_conflict(
        OnConflict::columns([
            usage::Column::Day,
            usage::Column::Task,
            usage::Column::Provider,
        ])
        .values([increment])
        .to_owned(),
    )
    .exec_without_returning(call.db.conn())
    .await?;
    Ok(())
}

pub async fn usage_since(call: &Call, since: NaiveDate) -> anyhow::Result<Vec<usage::Model>> {
    Ok(usage::Entity::find()
        .filter(usage::Column::Day.gte(since))
        .all(call.db.conn())
        .await?)
}
