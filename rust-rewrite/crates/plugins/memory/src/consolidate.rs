//! Duplicate consolidation: a cheap model reviews clusters of similar memories and returns a
//! small plan of merges and removals. Nothing is written until the whole plan for a batch has
//! been validated; the writes and their history snapshots commit in one transaction.
//!
//! Candidates come from embedding distance inside one target (one person's personal memory or
//! one group's memory), never across scopes. Imported legacy files keep their own section and
//! are left alone: consolidation only merges the five built-in shelves. Memories that were never used are not deleted here:
//! `last_used_at` informs people in the panel, it is not an eviction clock.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use icarus_plugin_api::{Call, JobLog, ModelRequest, Role};
use sea_orm::{
    ConnectionTrait, DatabaseBackend, Statement, TransactionTrait,
    entity::prelude::PgVector,
    sea_query::{ArrayType, Value},
};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::{Memory, TEXT_LIMIT, Target, target_sql, target_value};

/// Pairs closer than this cosine distance are worth a look by the consolidation model.
const CANDIDATE_DISTANCE: f64 = 0.25;
/// How many entries one completion may see, so one run stays cheap and bounded.
const MAX_BATCH_ENTRIES: usize = 60;
const MAX_BATCH_CHARS: usize = 24_000;
const SECTIONS: [&str; 5] = ["identity", "preferences", "people", "projects", "general"];

#[derive(Clone, Debug)]
struct Entry {
    id: Uuid,
    owner_id: Uuid,
    group_id: Option<Uuid>,
    scope: String,
    section: String,
    text: String,
    updated_at: DateTime<Utc>,
    group_name: Option<String>,
}

impl Entry {
    fn target(&self) -> Option<Target> {
        match self.scope.as_str() {
            "personal" => Some(Target::Personal(self.owner_id)),
            "group" => self.group_id.map(|id| Target::Group {
                id,
                name: self
                    .group_name
                    .clone()
                    .unwrap_or_else(|| "group".to_owned()),
            }),
            _ => None,
        }
    }

    fn target_label(&self) -> String {
        if self.scope == "group" {
            format!(
                "group “{}”",
                self.group_name.as_deref().unwrap_or("unknown group")
            )
        } else {
            "personal memory".to_owned()
        }
    }
}

#[derive(Clone, Debug)]
enum Change {
    Update { text: String, section: String },
    Remove,
}

#[derive(Deserialize)]
struct Plan {
    #[serde(default)]
    changes: Vec<Action>,
}

#[derive(Deserialize)]
struct Action {
    id: Uuid,
    action: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    section: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum SnapshotKey {
    Personal(Uuid, String),
    Group(Uuid, String),
}

pub async fn run(call: Call, log: JobLog) -> anyhow::Result<()> {
    let pair_rows = call
        .db
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select a.id as left_id, b.id as right_id
             from plugin_memory.memory_entry a
             join plugin_memory.memory_entry b
               on a.id < b.id
              and a.scope = b.scope
              and ((a.scope = 'personal' and a.owner_id = b.owner_id)
                or (a.scope = 'group' and a.group_id = b.group_id))
              and a.embedding is not null and b.embedding is not null
              and a.embedding_dim = b.embedding_dim
              and a.embedding_model = b.embedding_model
             where (a.embedding <=> b.embedding) < $1
               and a.section in ('identity', 'preferences', 'people', 'projects', 'general')
               and b.section in ('identity', 'preferences', 'people', 'projects', 'general')
             order by (a.embedding <=> b.embedding) asc
             limit 1000",
            [Value::Double(Some(CANDIDATE_DISTANCE))],
        ))
        .await?;

    let mut adjacency: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for row in pair_rows {
        let left: Uuid = row.try_get("", "left_id")?;
        let right: Uuid = row.try_get("", "right_id")?;
        adjacency.entry(left).or_default().push(right);
        adjacency.entry(right).or_default().push(left);
    }
    if adjacency.is_empty() {
        let summary = "No duplicate candidates.";
        log.line(summary);
        update_state(&call, summary).await?;
        return Ok(());
    }

    // Connected components of the similarity graph become the clusters shown to the model.
    let mut seen = HashSet::new();
    let mut components: Vec<Vec<Uuid>> = Vec::new();
    let mut ids: Vec<Uuid> = adjacency.keys().copied().collect();
    ids.sort();
    for start in ids {
        if !seen.insert(start) {
            continue;
        }
        let mut stack = vec![start];
        let mut component = Vec::new();
        while let Some(id) = stack.pop() {
            component.push(id);
            if let Some(neighbours) = adjacency.get(&id) {
                for neighbour in neighbours {
                    if seen.insert(*neighbour) {
                        stack.push(*neighbour);
                    }
                }
            }
        }
        component.sort();
        if component.len() > 1 {
            components.push(component);
        }
    }

    let all_ids: Vec<Value> = components
        .iter()
        .flatten()
        .map(|id| Value::Uuid(Some(*id)))
        .collect();
    let entry_rows = call
        .db
        .conn()
        .query_all_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "select m.id, m.owner_id, m.group_id, m.scope, m.section, m.text,
                    m.updated_at, g.name as group_name
             from plugin_memory.memory_entry m
             left join public.app_group g on g.id = m.group_id
             where m.id = any($1::uuid[])",
            [Value::Array(ArrayType::Uuid, Some(Box::new(all_ids)))],
        ))
        .await?;
    let mut entries: HashMap<Uuid, Entry> = HashMap::new();
    for row in entry_rows {
        let entry = Entry {
            id: row.try_get("", "id")?,
            owner_id: row.try_get("", "owner_id")?,
            group_id: row.try_get("", "group_id")?,
            scope: row.try_get("", "scope")?,
            section: row.try_get("", "section")?,
            text: row.try_get("", "text")?,
            updated_at: row.try_get("", "updated_at")?,
            group_name: row.try_get("", "group_name")?,
        };
        entries.insert(entry.id, entry);
    }

    let mut clusters: Vec<Vec<Entry>> = components
        .into_iter()
        .filter_map(|ids| {
            let cluster: Vec<Entry> = ids
                .into_iter()
                .filter_map(|id| entries.get(&id).cloned())
                .collect();
            (cluster.len() > 1).then_some(cluster)
        })
        .collect();
    clusters.sort_by_key(|cluster| cluster.iter().map(|entry| entry.id).min());

    let mut batches: Vec<Vec<Vec<Entry>>> = Vec::new();
    let mut current: Vec<Vec<Entry>> = Vec::new();
    let mut count = 0usize;
    let mut chars = 0usize;
    for cluster in clusters {
        let cluster_chars: usize = cluster.iter().map(|entry| entry.text.chars().count()).sum();
        if cluster.len() > MAX_BATCH_ENTRIES || cluster_chars > MAX_BATCH_CHARS {
            log.line(format!(
                "Skipped an oversized duplicate cluster ({} entries).",
                cluster.len()
            ));
            continue;
        }
        if !current.is_empty()
            && (count + cluster.len() > MAX_BATCH_ENTRIES
                || chars + cluster_chars > MAX_BATCH_CHARS)
        {
            batches.push(std::mem::take(&mut current));
            count = 0;
            chars = 0;
        }
        count += cluster.len();
        chars += cluster_chars;
        current.push(cluster);
    }
    if !current.is_empty() {
        batches.push(current);
    }

    let mut total_clusters = 0usize;
    let mut total_updated = 0usize;
    let mut total_removed = 0usize;
    for batch in batches {
        let (clusters, updated, removed) = consolidate_batch(&call, &batch, &log).await?;
        total_clusters += clusters;
        total_updated += updated;
        total_removed += removed;
    }
    let summary = if total_clusters == 0 {
        "No duplicate candidates.".to_owned()
    } else {
        format!(
            "Reviewed {total_clusters} cluster(s): {total_updated} updated, {total_removed} removed."
        )
    };
    log.line(&summary);
    update_state(&call, &summary).await?;
    Ok(())
}

async fn update_state(call: &Call, summary: &str) -> anyhow::Result<()> {
    call.db
        .conn()
        .execute_raw(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            "update plugin_memory.memory_consolidation_state
             set last_run_at = now(), last_summary = $1
             where id = 1",
            [summary.to_owned().into()],
        ))
        .await?;
    Ok(())
}

async fn consolidate_batch(
    call: &Call,
    clusters: &[Vec<Entry>],
    log: &JobLog,
) -> anyhow::Result<(usize, usize, usize)> {
    let prompt = build_prompt(clusters);
    let request = ModelRequest::new(prompt)
        .system("You clean a long-term memory store. Reply with one JSON object and nothing else.")
        .max_tokens(2000)
        .schema(plan_schema());
    let raw = call.model()?.complete(Role::Cheap, request).await?;
    let plan = match parse_plan(&raw) {
        Ok(plan) => plan,
        Err(reason) => {
            log.line(format!("Invalid plan, no changes applied: {reason}"));
            return Ok((clusters.len(), 0, 0));
        }
    };
    let changes = match validate_plan(&plan, clusters) {
        Ok(changes) => changes,
        Err(reason) => {
            log.line(format!("Invalid plan, no changes applied: {reason}"));
            return Ok((clusters.len(), 0, 0));
        }
    };
    if changes.is_empty() {
        log.line(format!(
            "Reviewed {} cluster(s): nothing to change.",
            clusters.len()
        ));
        return Ok((clusters.len(), 0, 0));
    }

    let entry_of: HashMap<Uuid, &Entry> = clusters
        .iter()
        .flatten()
        .map(|entry| (entry.id, entry))
        .collect();

    // Embedding calls happen before the transaction: a slow provider must not hold row locks.
    let update_ids: Vec<Uuid> = changes
        .iter()
        .filter_map(|(id, change)| matches!(change, Change::Update { .. }).then_some(*id))
        .collect();
    let update_texts: Vec<String> = update_ids
        .iter()
        .map(|id| match changes.get(id).unwrap() {
            Change::Update { text, .. } => text.clone(),
            Change::Remove => unreachable!(),
        })
        .collect();
    let vectors = if update_texts.is_empty() {
        Vec::new()
    } else {
        call.model()?.embed(&update_texts).await?
    };
    if vectors.len() != update_texts.len() {
        anyhow::bail!(
            "the embedding model returned {} vectors for {} texts",
            vectors.len(),
            update_texts.len()
        );
    }
    let embedding_model = call.model()?.embedding_model().await?;
    let mut update_vectors = HashMap::new();
    for (id, vector) in update_ids.into_iter().zip(vectors) {
        update_vectors.insert(id, vector);
    }

    let mut snapshots: HashMap<SnapshotKey, (Target, String)> = HashMap::new();
    for (id, change) in &changes {
        let Some(entry) = entry_of.get(id) else {
            continue;
        };
        let Some(target) = entry.target() else {
            continue;
        };
        let key = match &target {
            Target::Personal(user) => SnapshotKey::Personal(*user, entry.section.clone()),
            Target::Group { id, .. } => SnapshotKey::Group(*id, entry.section.clone()),
        };
        snapshots.insert(key, (target.clone(), entry.section.clone()));
        if let Change::Update { section, .. } = change
            && section != &entry.section
        {
            let key = match &target {
                Target::Personal(user) => SnapshotKey::Personal(*user, section.clone()),
                Target::Group { id, .. } => SnapshotKey::Group(*id, section.clone()),
            };
            snapshots.insert(key, (target, section.clone()));
        }
    }

    let txn = call.db.conn().begin().await?;
    let result = async {
        for (target, section) in snapshots.values() {
            let rows = txn
                .query_all_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Postgres,
                    format!(
                        "select text, owner_id from plugin_memory.memory_entry
                         where {} and section = $2 order by created_at asc",
                        target_sql(target, "memory_entry")
                    ),
                    [target_value(target), section.clone().into()],
                ))
                .await?;
            let texts: Vec<String> = rows
                .iter()
                .filter_map(|row| row.try_get::<String>("", "text").ok())
                .collect();
            if texts.is_empty() {
                continue;
            }
            let owner = match target {
                Target::Personal(user) => *user,
                Target::Group { .. } => {
                    let Some(row) = rows.first() else {
                        continue;
                    };
                    row.try_get::<Uuid>("", "owner_id")?
                }
            };
            Memory::write_version(&txn, target, section, "consolidate", texts, owner, None).await?;
        }
        for (id, change) in &changes {
            match change {
                Change::Update { text, section } => {
                    let vector = update_vectors
                        .get(id)
                        .cloned()
                        .ok_or_else(|| anyhow::anyhow!("missing embedding for {id}"))?;
                    let dim = vector.len() as i32;
                    txn.execute_raw(Statement::from_sql_and_values(
                        DatabaseBackend::Postgres,
                        "update plugin_memory.memory_entry
                         set text = $2, section = $3, embedding = $4, embedding_dim = $5,
                             embedding_model = $6, updated_at = now()
                         where id = $1",
                        [
                            Value::Uuid(Some(*id)),
                            text.clone().into(),
                            section.clone().into(),
                            Value::Vector(Some(PgVector::from(vector))),
                            Value::Int(Some(dim)),
                            embedding_model.clone().into(),
                        ],
                    ))
                    .await?;
                }
                Change::Remove => {}
            }
        }
        let removals: Vec<Uuid> = changes
            .iter()
            .filter_map(|(id, change)| matches!(change, Change::Remove).then_some(*id))
            .collect();
        for id in removals {
            txn.execute_raw(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "delete from plugin_memory.memory_entry where id = $1",
                [Value::Uuid(Some(id))],
            ))
            .await?;
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;
    match result {
        Ok(()) => txn.commit().await?,
        Err(error) => {
            let _ = txn.rollback().await;
            log.line(format!("Consolidation failed, no changes applied: {error}"));
            return Err(error);
        }
    }

    let updated = changes
        .values()
        .filter(|change| matches!(change, Change::Update { .. }))
        .count();
    let removed = changes
        .values()
        .filter(|change| matches!(change, Change::Remove))
        .count();
    log.line(format!(
        "Consolidated {} cluster(s): {updated} updated, {removed} removed.",
        clusters.len()
    ));
    Ok((clusters.len(), updated, removed))
}

fn build_prompt(clusters: &[Vec<Entry>]) -> String {
    let mut body = String::new();
    for (index, cluster) in clusters.iter().enumerate() {
        let first = &cluster[0];
        body.push_str(&format!(
            "Cluster {} ({}):\n",
            index + 1,
            first.target_label()
        ));
        for entry in cluster {
            body.push_str(&format!(
                "- id: {} | section: {} | updated: {} | text: {}\n",
                entry.id,
                entry.section,
                entry.updated_at.format("%Y-%m-%d"),
                entry.text
            ));
        }
        body.push('\n');
    }
    format!(
        "Below are clusters of similar memories from one target each. Return JSON:\n\
         {{\"changes\":[{{\"id\":\"...\",\"action\":\"update\",\"text\":\"...\",\"section\":\"identity|preferences|people|projects|general\"}},{{\"id\":\"...\",\"action\":\"remove\"}}]}}\n\n\
         Rules:\n\
         - Merge entries that state the same fact or resolve a contradiction. When entries conflict, the later updated date wins.\n\
         - Never lose a fact: when merging, keep every distinct fact from the cluster in the surviving text, in the person's language.\n\
         - Never invent facts or add anything not present in the entries.\n\
         - Keep one entry per fact. Remove an entry only when another cluster entry keeps its facts or it is a stale contradiction.\n\
         - Never remove every entry in a cluster; at least one entry must remain.\n\
         - Do not change scope or group. Update only text and shelf (section), or remove.\n\
         - Omit clusters that need no change. When nothing should change, return {{\"changes\":[]}}.\n\n\
         Entries:\n{body}"
    )
}

fn plan_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "properties": {
            "changes": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": {"type": "string"},
                        "action": {"type": "string", "enum": ["update", "remove"]},
                        "text": {"type": "string"},
                        "section": {"type": "string", "enum": SECTIONS}
                    },
                    "required": ["id", "action"]
                }
            }
        },
        "required": ["changes"]
    })
}

fn parse_plan(raw: &str) -> std::result::Result<Plan, String> {
    let start = raw
        .find('{')
        .ok_or_else(|| "the answer has no JSON object".to_owned())?;
    let end = raw
        .rfind('}')
        .ok_or_else(|| "the answer has no closing brace".to_owned())?;
    if end < start {
        return Err("the answer has no complete JSON object".to_owned());
    }
    serde_json::from_str::<Plan>(&raw[start..=end])
        .map_err(|error| format!("the answer is not a valid plan: {error}"))
}

fn validate_plan(
    plan: &Plan,
    clusters: &[Vec<Entry>],
) -> std::result::Result<HashMap<Uuid, Change>, String> {
    let entries: HashMap<Uuid, &Entry> = clusters
        .iter()
        .flatten()
        .map(|entry| (entry.id, entry))
        .collect();
    let mut changes: HashMap<Uuid, Change> = HashMap::new();
    for action in &plan.changes {
        if !entries.contains_key(&action.id) {
            return Err(format!("unknown memory id {}", action.id));
        }
        if changes.contains_key(&action.id) {
            return Err(format!("memory id {} is changed twice", action.id));
        }
        match action.action.as_str() {
            "update" => {
                let text = action
                    .text
                    .as_deref()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .ok_or_else(|| format!("update for {} has no text", action.id))?
                    .to_owned();
                if text.chars().count() > TEXT_LIMIT {
                    return Err(format!("update for {} is too long", action.id));
                }
                let current = entries[&action.id].section.clone();
                let section = if SECTIONS.contains(&current.as_str()) {
                    let chosen = action.section.clone().unwrap_or_else(|| current.clone());
                    if !SECTIONS.contains(&chosen.as_str()) {
                        return Err(format!("unknown section `{chosen}`"));
                    }
                    chosen
                } else {
                    // An imported file keeps its own name; the shelf enum only moves the
                    // five built-in shelves.
                    current
                };
                changes.insert(action.id, Change::Update { text, section });
            }
            "remove" => {
                changes.insert(action.id, Change::Remove);
            }
            other => return Err(format!("unknown action `{other}` for {}", action.id)),
        }
    }

    for cluster in clusters {
        let touched = cluster.iter().any(|entry| changes.contains_key(&entry.id));
        if !touched {
            continue;
        }
        let survivors: Vec<&Entry> = cluster
            .iter()
            .filter(|entry| !matches!(changes.get(&entry.id), Some(Change::Remove)))
            .collect();
        if survivors.is_empty() {
            return Err("a plan would remove every entry in a cluster".to_owned());
        }
        let mut seen = HashSet::new();
        for entry in survivors {
            let text = match changes.get(&entry.id) {
                Some(Change::Update { text, .. }) => text.as_str(),
                _ => entry.text.as_str(),
            };
            let normalized = text.trim().to_lowercase();
            if !seen.insert(normalized) {
                return Err("a plan would leave two identical texts in one cluster".to_owned());
            }
        }
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_plan_accepts_a_fenced_object() {
        let plan = parse_plan("```json\n{\"changes\":[]}\n```").unwrap();
        assert!(plan.changes.is_empty());
    }

    #[test]
    fn parse_plan_rejects_garbage() {
        assert!(parse_plan("I would merge them").is_err());
        assert!(parse_plan("{\"changes\":").is_err());
    }
}
