use std::sync::Arc;

use serde::Serialize;

use crate::api::dto::{CommitDTO, ConfigChangeContent, ItemDTO};
use crate::persistence::shared::StoredCommit;
use crate::persistence::traits::{ApolloPersistenceService, CommitPersistence};
use batata_common::datetime::{DateTimeExt, NaiveDateTimeExt, Utc};

/// Upstream Apollo persists `Commit.changeSets` via Gson with
/// `setDateFormat("yyyy-MM-dd HH:mm:ss")`. Gson serializes every `ItemDTO`
/// field, including `isDeleted`/`deletedAt` that Jackson hides on `/items`.
/// This mirror reproduces that stored JSON shape.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct GsonItem {
    namespace_id: Option<i64>,
    key: String,
    value: String,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    item_type: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line_num: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<i64>,
    is_deleted: bool,
    deleted_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data_change_created_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data_change_last_modified_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data_change_last_modified_time: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct GsonItemPair {
    old_item: GsonItem,
    new_item: GsonItem,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct GsonChangeContent {
    create_items: Vec<GsonItem>,
    update_items: Vec<GsonItemPair>,
    delete_items: Vec<GsonItem>,
}

fn to_gson_time(value: &str) -> Option<String> {
    if value.contains('T') {
        batata_common::datetime::parse_rfc3339(value)
            .ok()
            .map(|dt| dt.format_space())
    } else {
        batata_common::datetime::parse_naive_str(value)
            .ok()
            .map(|dt| dt.and_utc().format_space())
    }
}

fn from_gson_time(value: &str) -> Option<String> {
    if value.contains('T') {
        return Some(value.to_string());
    }
    batata_common::datetime::parse_naive_str(value)
        .ok()
        .map(|dt| dt.and_utc().format_apollo())
}

fn gson_item(item: &ItemDTO, deleted: bool, deleted_at: i64) -> GsonItem {
    GsonItem {
        namespace_id: item.namespace_id,
        key: item.key.clone(),
        value: item.value.clone(),
        item_type: item.r#type,
        comment: item.comment.clone(),
        line_num: item.line_num,
        id: item.id,
        is_deleted: deleted,
        deleted_at,
        data_change_created_by: item.data_change_created_by.clone(),
        data_change_created_time: item
            .data_change_created_time
            .as_deref()
            .and_then(to_gson_time),
        data_change_last_modified_by: item.data_change_last_modified_by.clone(),
        data_change_last_modified_time: item
            .data_change_last_time
            .as_deref()
            .and_then(to_gson_time),
    }
}

/// Serialize `ConfigChangeContent` in the upstream Gson-persisted shape.
pub fn serialize_upstream_change_sets(
    content: &ConfigChangeContent,
    now_ms: i64,
) -> Result<String, serde_json::Error> {
    let gson = GsonChangeContent {
        create_items: content
            .create_items
            .iter()
            .map(|item| gson_item(item, false, 0))
            .collect(),
        update_items: content
            .update_items
            .iter()
            .map(|pair| GsonItemPair {
                old_item: gson_item(&pair.old_item, false, 0),
                new_item: gson_item(&pair.new_item, false, 0),
            })
            .collect(),
        // Upstream soft-deletes the item before persisting the commit, so the
        // deleteItems snapshot carries `isDeleted=true` and the delete epoch.
        delete_items: content
            .delete_items
            .iter()
            .map(|item| gson_item(item, true, now_ms))
            .collect(),
    };
    serde_json::to_string(&gson)
}

fn normalize_item(item: &mut ItemDTO) {
    if let Some(time) = item
        .data_change_created_time
        .as_deref()
        .and_then(from_gson_time)
    {
        item.data_change_created_time = Some(time);
    }
    if let Some(time) = item
        .data_change_last_time
        .as_deref()
        .and_then(from_gson_time)
    {
        item.data_change_last_time = Some(time);
    }
}

/// Deserialize a stored Gson change-set string back to `ConfigChangeContent`,
/// restoring ISO-8601 timestamps for responses such as `/items/deleted`.
pub fn parse_upstream_change_sets(raw: &str) -> Result<ConfigChangeContent, serde_json::Error> {
    let mut content: ConfigChangeContent = serde_json::from_str(raw)?;
    for item in &mut content.create_items {
        normalize_item(item);
    }
    for pair in &mut content.update_items {
        normalize_item(&mut pair.old_item);
        normalize_item(&mut pair.new_item);
    }
    for item in &mut content.delete_items {
        normalize_item(item);
    }
    Ok(content)
}

/// Represents the `CommitService` entity.
pub struct CommitService {
    persistence: Arc<dyn ApolloPersistenceService>,
}

impl CommitService {
    /// Creates a new `CommitService`.
    pub fn new(persistence: Arc<dyn ApolloPersistenceService>) -> Self {
        Self { persistence }
    }

    /// Performs the `create` operation.
    pub async fn create(&self, dto: CommitDTO) -> Result<CommitDTO, anyhow::Error> {
        let now = Utc::now().timestamp_millis();
        let created_by = dto.data_change_created_by.clone().unwrap_or_default();

        let stored = StoredCommit {
            id: 0,
            change_sets: dto.change_sets.clone(),
            app_id: dto.app_id.clone(),
            cluster_name: dto.cluster_name.clone(),
            namespace_name: dto.namespace_name.clone(),
            comment: dto.comment.clone(),
            is_deleted: false,
            deleted_at: 0,
            data_change_created_by: created_by.clone(),
            data_change_created_time: now,
            data_change_last_modified_by: Some(created_by),
            data_change_last_time: Some(now),
        };

        let created = self.persistence.create(stored).await?;
        Ok(created.into())
    }

    /// Persist an upstream `ConfigChangeContentBuilder` commit row.
    ///
    /// Upstream `ItemController` writes a commit for every item create/update/
    /// delete; `/items/deleted` is then derived from these commit change sets.
    /// `CommitService.createCommit` sets both audit users to the operator.
    pub async fn record_change_sets(
        persistence: &Arc<dyn ApolloPersistenceService>,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
        content: &ConfigChangeContent,
        operator: &str,
    ) -> Result<(), anyhow::Error> {
        if !content.has_content() {
            return Ok(());
        }
        let now = Utc::now().timestamp_millis();
        let stored = StoredCommit {
            id: 0,
            change_sets: serialize_upstream_change_sets(content, now)?,
            app_id: app_id.to_string(),
            cluster_name: cluster_name.to_string(),
            namespace_name: namespace_name.to_string(),
            comment: None,
            is_deleted: false,
            deleted_at: 0,
            data_change_created_by: operator.to_string(),
            data_change_created_time: now,
            data_change_last_modified_by: Some(operator.to_string()),
            data_change_last_time: Some(now),
        };
        CommitPersistence::create(persistence, stored).await?;
        Ok(())
    }

    /// Performs the `get` operation.
    pub async fn get(&self, id: i64) -> Result<Option<CommitDTO>, anyhow::Error> {
        let stored = self.persistence.get_by_id(id).await?;
        Ok(stored.map(|s| s.into()))
    }

    /// Performs the `list` operation.
    pub async fn list(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> Result<Vec<CommitDTO>, anyhow::Error> {
        let stored_list = self
            .persistence
            .list_by_namespace(app_id, cluster_name, namespace_name)
            .await?;
        Ok(stored_list.into_iter().map(|s| s.into()).collect())
    }

    /// Performs the `delete` operation.
    pub async fn delete(&self, id: i64, _operator: &str) -> Result<(), anyhow::Error> {
        let stored = self
            .persistence
            .get_by_id(id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Commit not found: {}", id))?;

        let now = Utc::now().timestamp_millis();
        let updated_stored = StoredCommit {
            id: stored.id,
            change_sets: stored.change_sets,
            app_id: stored.app_id,
            cluster_name: stored.cluster_name,
            namespace_name: stored.namespace_name,
            comment: stored.comment,
            is_deleted: true,
            deleted_at: now,
            data_change_created_by: stored.data_change_created_by,
            data_change_created_time: stored.data_change_created_time,
            data_change_last_modified_by: Some(_operator.to_string()),
            data_change_last_time: Some(now),
        };

        <dyn CommitPersistence>::update(&self.persistence, updated_stored).await?;
        Ok(())
    }
}

impl From<StoredCommit> for CommitDTO {
    fn from(stored: StoredCommit) -> Self {
        Self {
            id: Some(stored.id),
            change_sets: stored.change_sets,
            app_id: stored.app_id,
            cluster_name: stored.cluster_name,
            namespace_name: stored.namespace_name,
            comment: stored.comment,
            data_change_created_by: Some(stored.data_change_created_by),
            data_change_last_modified_by: stored.data_change_last_modified_by,
            data_change_created_time: Some(format_timestamp(stored.data_change_created_time)),
            data_change_last_time: stored.data_change_last_time.map(format_timestamp),
        }
    }
}

fn format_timestamp(ts: i64) -> String {
    batata_common::datetime::from_millis(ts)
        .unwrap_or_else(batata_common::datetime::default_utc)
        .format_apollo()
}
