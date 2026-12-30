use std::sync::Arc;

use crate::api::dto::{ConfigChangeContent, ItemDTO, ItemPair};
use crate::persistence::shared::StoredItem;
use crate::persistence::traits::{
    ApolloPersistenceService, CommitPersistence, ItemPersistence, NamespacePersistence,
    ReleasePersistence,
};
use crate::service::commit_service::{CommitService, parse_upstream_change_sets};
use batata_common::datetime::{DateTimeExt, Utc};

/// Represents the `ItemService` entity.
pub struct ItemService {
    persistence: Arc<dyn ApolloPersistenceService>,
}

impl ItemService {
    /// Creates a new `ItemService`.
    pub fn new(persistence: Arc<dyn ApolloPersistenceService>) -> Self {
        Self { persistence }
    }

    /// Performs the `create` operation.
    pub async fn create(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
        dto: ItemDTO,
    ) -> Result<ItemDTO, anyhow::Error> {
        let namespace = self
            .persistence
            .get_by_app_cluster(app_id, cluster_name, namespace_name)
            .await?
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Namespace not found: {}/{}/{}",
                    app_id,
                    cluster_name,
                    namespace_name
                )
            })?;

        let existing = self.persistence.get_by_key(namespace.id, &dto.key).await?;

        if existing.is_some() {
            return Err(anyhow::anyhow!("Item already exists: {}", dto.key));
        }

        // Upstream `ItemService#createItem` assigns `lastLineNum + 1` when the
        // caller leaves lineNum at 0; line numbers are 1-based per namespace.
        let line_num = match dto.line_num.unwrap_or(0) {
            0 => {
                let siblings =
                    ItemPersistence::list_by_namespace(&self.persistence, namespace.id).await?;
                siblings.iter().map(|i| i.line_num).max().unwrap_or(0) + 1
            }
            n => n,
        };
        let now = Utc::now().timestamp_millis();
        let created_by = dto.data_change_created_by.clone().unwrap_or_default();
        // Upstream BaseDTO sets both audit users on persistence; OpenAPI DTOs
        // expose `dataChangeLastModifiedBy` to SDK callers.
        let modified_by = dto
            .data_change_last_modified_by
            .clone()
            .unwrap_or_else(|| created_by.clone());

        let stored = StoredItem {
            id: 0,
            namespace_id: namespace.id,
            key: dto.key.clone(),
            r#type: dto.r#type.unwrap_or(0),
            value: dto.value.clone(),
            comment: dto.comment,
            line_num,
            is_deleted: false,
            deleted_at: 0,
            data_change_created_by: created_by,
            data_change_created_time: now,
            data_change_last_modified_by: Some(modified_by.clone()),
            data_change_last_time: Some(now),
        };

        let created = ItemPersistence::create(&self.persistence, stored).await?;
        let dto: ItemDTO = created.into();
        let content = ConfigChangeContent {
            create_items: vec![dto.clone()],
            ..Default::default()
        };
        CommitService::record_change_sets(
            &self.persistence,
            app_id,
            cluster_name,
            namespace_name,
            &content,
            &modified_by,
        )
        .await?;
        Ok(dto)
    }

    /// Returns the requested value.
    pub async fn get_by_key(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
        key: &str,
    ) -> Result<Option<ItemDTO>, anyhow::Error> {
        let namespace = self
            .persistence
            .get_by_app_cluster(app_id, cluster_name, namespace_name)
            .await?;

        if namespace.is_none() {
            return Ok(None);
        }

        let stored = self
            .persistence
            .get_by_key(namespace.unwrap().id, key)
            .await?;
        Ok(stored.map(|s| s.into()))
    }

    /// Returns the requested value.
    pub async fn get_by_id(&self, item_id: i64) -> Result<Option<ItemDTO>, anyhow::Error> {
        let stored = <dyn ItemPersistence>::get_by_id(&self.persistence, item_id).await?;
        Ok(stored.map(|s| s.into()))
    }

    /// Performs the `list` operation.
    pub async fn list(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> Result<Vec<ItemDTO>, anyhow::Error> {
        let namespace = <dyn NamespacePersistence>::get_by_app_cluster(
            &self.persistence,
            app_id,
            cluster_name,
            namespace_name,
        )
        .await?;

        if namespace.is_none() {
            return Ok(vec![]);
        }

        let stored_list =
            <dyn ItemPersistence>::list_by_namespace(&self.persistence, namespace.unwrap().id)
                .await?;
        Ok(stored_list.into_iter().map(|s| s.into()).collect())
    }

    /// Performs the `update` operation.
    pub async fn update(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
        item_id: i64,
        dto: ItemDTO,
    ) -> Result<ItemDTO, anyhow::Error> {
        let stored = <dyn ItemPersistence>::get_by_id(&self.persistence, item_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Item not found: {}", item_id))?;

        let namespace = self
            .persistence
            .get_by_app_cluster(app_id, cluster_name, namespace_name)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Namespace not found"))?;

        if namespace.id != stored.namespace_id {
            return Err(anyhow::anyhow!("Namespace not match"));
        }

        let now = Utc::now().timestamp_millis();
        let modified_by = dto
            .data_change_last_modified_by
            .clone()
            .or_else(|| dto.data_change_created_by.clone().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| stored.data_change_created_by.clone());

        let old_item: ItemDTO = stored.clone().into();
        let updated_stored = StoredItem {
            id: stored.id,
            namespace_id: stored.namespace_id,
            key: stored.key,
            r#type: dto.r#type.unwrap_or(stored.r#type),
            value: if dto.value.is_empty() {
                stored.value
            } else {
                dto.value
            },
            comment: dto.comment.or(stored.comment),
            line_num: stored.line_num,
            is_deleted: stored.is_deleted,
            deleted_at: stored.deleted_at,
            data_change_created_by: stored.data_change_created_by,
            data_change_created_time: stored.data_change_created_time,
            data_change_last_modified_by: Some(modified_by.clone()),
            data_change_last_time: Some(now),
        };

        let updated = ItemPersistence::update(&self.persistence, updated_stored).await?;
        let dto: ItemDTO = updated.into();
        // Upstream `ConfigChangeContentBuilder.updateItem` records a pair only
        // when the value actually changed.
        let mut content = ConfigChangeContent::default();
        if old_item.value != dto.value {
            content.update_items.push(ItemPair {
                old_item,
                new_item: dto.clone(),
            });
        }
        CommitService::record_change_sets(
            &self.persistence,
            app_id,
            cluster_name,
            namespace_name,
            &content,
            &modified_by,
        )
        .await?;
        Ok(dto)
    }

    /// Updates an existing resource.
    pub async fn update_by_key(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
        key: &str,
        dto: ItemDTO,
    ) -> Result<ItemDTO, anyhow::Error> {
        let namespace = self
            .persistence
            .get_by_app_cluster(app_id, cluster_name, namespace_name)
            .await?
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Namespace not found: {}/{}/{}",
                    app_id,
                    cluster_name,
                    namespace_name
                )
            })?;

        let stored = self
            .persistence
            .get_by_key(namespace.id, key)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Item not found: {}", key))?;

        let now = Utc::now().timestamp_millis();
        let modified_by = dto
            .data_change_last_modified_by
            .clone()
            .or_else(|| dto.data_change_created_by.clone().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| stored.data_change_created_by.clone());

        let old_item: ItemDTO = stored.clone().into();
        let updated_stored = StoredItem {
            id: stored.id,
            namespace_id: stored.namespace_id,
            key: stored.key,
            r#type: dto.r#type.unwrap_or(stored.r#type),
            value: if dto.value.is_empty() {
                stored.value
            } else {
                dto.value
            },
            comment: dto.comment.or(stored.comment),
            line_num: stored.line_num,
            is_deleted: stored.is_deleted,
            deleted_at: stored.deleted_at,
            data_change_created_by: stored.data_change_created_by,
            data_change_created_time: stored.data_change_created_time,
            data_change_last_modified_by: Some(modified_by.clone()),
            data_change_last_time: Some(now),
        };

        let updated = ItemPersistence::update(&self.persistence, updated_stored).await?;
        let dto: ItemDTO = updated.into();
        // Upstream `ConfigChangeContentBuilder.updateItem` records a pair only
        // when the value actually changed.
        let mut content = ConfigChangeContent::default();
        if old_item.value != dto.value {
            content.update_items.push(ItemPair {
                old_item,
                new_item: dto.clone(),
            });
        }
        CommitService::record_change_sets(
            &self.persistence,
            app_id,
            cluster_name,
            namespace_name,
            &content,
            &modified_by,
        )
        .await?;
        Ok(dto)
    }

    /// Performs the `delete` operation.
    pub async fn delete(&self, item_id: i64, operator: &str) -> Result<(), anyhow::Error> {
        let stored = <dyn ItemPersistence>::get_by_id(&self.persistence, item_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Item not found: {}", item_id))?;
        let deleted: ItemDTO = stored.clone().into();
        let namespace = <dyn NamespacePersistence>::get(&self.persistence, stored.namespace_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Namespace not found: {}", stored.namespace_id))?;
        ItemPersistence::delete(&self.persistence, item_id).await?;
        let content = ConfigChangeContent {
            delete_items: vec![deleted],
            ..Default::default()
        };
        CommitService::record_change_sets(
            &self.persistence,
            &namespace.app_id,
            &namespace.cluster_name,
            &namespace.namespace_name,
            &content,
            operator,
        )
        .await?;
        Ok(())
    }

    /// Deletes the specified resource.
    pub async fn delete_by_key(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
        key: &str,
        operator: &str,
    ) -> Result<(), anyhow::Error> {
        let namespace = self
            .persistence
            .get_by_app_cluster(app_id, cluster_name, namespace_name)
            .await?
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Namespace not found: {}/{}/{}",
                    app_id,
                    cluster_name,
                    namespace_name
                )
            })?;

        let stored = self
            .persistence
            .get_by_key(namespace.id, key)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Item not found: {}", key))?;

        let deleted: ItemDTO = stored.clone().into();
        ItemPersistence::delete(&self.persistence, stored.id).await?;
        let content = ConfigChangeContent {
            delete_items: vec![deleted],
            ..Default::default()
        };
        CommitService::record_change_sets(
            &self.persistence,
            app_id,
            cluster_name,
            namespace_name,
            &content,
            operator,
        )
        .await?;
        Ok(())
    }

    /// List items that have been soft-deleted for the namespace.
    pub async fn list_deleted(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> Result<Vec<ItemDTO>, anyhow::Error> {
        let namespace = self
            .persistence
            .get_by_app_cluster(app_id, cluster_name, namespace_name)
            .await?;
        let namespace_id = match namespace {
            Some(n) => n.id,
            None => return Ok(vec![]),
        };
        let stored = self.persistence.list_deleted_items(namespace_id).await?;
        Ok(stored.into_iter().map(|s| s.into()).collect())
    }

    /// List the items deleted since the latest active release.
    ///
    /// Upstream semantics (`adminservice` `ItemController.findDeletedItems`,
    /// lines 207-231): resolve the latest active release for the namespace; when
    /// one exists only the commits created at or after that release are
    /// inspected, otherwise every commit is. The deleted items are then read out
    /// of each commit's `changeSets` payload, which upstream persists as a
    /// serialized `ConfigChangeContentBuilder`.
    ///
    /// Note this is NOT the set of currently soft-deleted items: an item that was
    /// deleted (and even re-created) since the last publish is still reported
    /// here, matching upstream behaviour.
    pub async fn list_deleted_since_last_release(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> Result<Vec<ItemDTO>, anyhow::Error> {
        let namespace = self
            .persistence
            .get_by_app_cluster(app_id, cluster_name, namespace_name)
            .await?;

        if namespace.is_none() {
            return Ok(vec![]);
        }

        // Upstream `releaseService.findLatestActiveRelease`: the newest
        // non-abandoned release for the namespace. `list_active` already returns
        // releases newest-id-first, so the first entry is the one we want.
        let latest_release = <dyn ReleasePersistence>::list_active(
            &self.persistence,
            app_id,
            cluster_name,
            namespace_name,
        )
        .await?
        .into_iter()
        .next();

        let commits = <dyn CommitPersistence>::list_by_namespace(
            &self.persistence,
            app_id,
            cluster_name,
            namespace_name,
        )
        .await?;

        let since = latest_release.map(|release| release.data_change_created_time);

        let mut deleted = Vec::new();

        // Upstream MySQL `apollo_commit.data_change_created_time` and
        // `apollo_release.data_change_last_modified_time` are second-precision
        // DATETIME columns, so a delete and a publish in the same second
        // compare as equal in `commitService.find(..., releaseTime, null)`.
        // Truncate batata's millisecond timestamps to that same granularity.
        let since_secs = since.map(|ts| ts / 1000);

        for commit in commits {
            if let Some(since_secs) = since_secs
                && commit.data_change_created_time / 1000 < since_secs
            {
                continue;
            }

            // A commit persisted in an older (or empty) format contributes no
            // deleted items rather than failing the whole request.
            let content = match parse_upstream_change_sets(&commit.change_sets) {
                Ok(content) => content,
                Err(_) => continue,
            };

            deleted.extend(content.delete_items);
        }

        Ok(deleted)
    }
}

impl From<StoredItem> for ItemDTO {
    fn from(stored: StoredItem) -> Self {
        Self {
            id: Some(stored.id),
            namespace_id: Some(stored.namespace_id),
            key: stored.key,
            value: stored.value,
            r#type: Some(stored.r#type),
            comment: stored.comment,
            line_num: Some(stored.line_num),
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
