use std::sync::Arc;

use crate::api::dto::ClusterDTO;
use crate::persistence::shared::{StoredCluster, StoredNamespace};
use crate::persistence::traits::{
    ApolloPersistenceService, AppNamespacePersistence, ClusterPersistence,
};
use batata_common::datetime::{DateTimeExt, Utc};

/// Represents the `ClusterService` entity.
pub struct ClusterService {
    persistence: Arc<dyn ApolloPersistenceService>,
}

impl ClusterService {
    /// Creates a new `ClusterService`.
    pub fn new(persistence: Arc<dyn ApolloPersistenceService>) -> Self {
        Self { persistence }
    }

    /// Performs the `create` operation.
    pub async fn create(&self, app_id: &str, dto: ClusterDTO) -> Result<ClusterDTO, anyhow::Error> {
        let existing = self.persistence.get(app_id, &dto.name).await?;

        if existing.is_some() {
            return Err(anyhow::anyhow!("Cluster already exists: {}", dto.name));
        }

        let now = Utc::now().timestamp_millis();
        let created_by = dto.data_change_created_by.clone().unwrap_or_default();

        let stored = StoredCluster {
            id: 0,
            name: dto.name.clone(),
            app_id: app_id.to_string(),
            parent_cluster_id: dto.parent_cluster_id.unwrap_or(0),
            is_deleted: false,
            deleted_at: 0,
            data_change_created_by: created_by.clone(),
            data_change_created_time: now,
            data_change_last_modified_by: dto
                .data_change_last_modified_by
                .or_else(|| Some(created_by.clone())),
            data_change_last_time: Some(now),
        };

        let created = self.persistence.create(stored).await?;
        // Upstream `ClusterController.create` (`autoCreatePrivateNamespace=true`)
        // calls `ClusterService.saveWithInstanceOfAppNamespaces`, which creates
        // one Namespace row per AppNamespace of the app in the new cluster.
        let app_namespaces = self
            .persistence
            .list_app_namespace_by_app(&created.app_id)
            .await?;
        for app_ns in app_namespaces {
            if crate::persistence::traits::NamespacePersistence::get_by_app_cluster(
                &self.persistence,
                &created.app_id,
                &created.name,
                &app_ns.name,
            )
            .await?
            .is_some()
            {
                continue;
            }
            crate::persistence::traits::NamespacePersistence::create(
                &self.persistence,
                StoredNamespace {
                    id: 0,
                    app_id: created.app_id.clone(),
                    cluster_name: created.name.clone(),
                    namespace_name: app_ns.name.clone(),
                    format: app_ns.format.clone(),
                    is_public: app_ns.is_public,
                    comment: Some(app_ns.comment.clone()),
                    is_deleted: false,
                    deleted_at: 0,
                    data_change_created_by: created_by.clone(),
                    data_change_created_time: now,
                    data_change_last_modified_by: Some(created_by.clone()),
                    data_change_last_time: Some(now),
                },
            )
            .await?;
        }
        Ok(self.stored_to_dto(&created))
    }

    /// Performs the `get` operation.
    pub async fn get(
        &self,
        app_id: &str,
        cluster_name: &str,
    ) -> Result<Option<ClusterDTO>, anyhow::Error> {
        let stored = self.persistence.get(app_id, cluster_name).await?;
        Ok(stored.map(|s| self.stored_to_dto(&s)))
    }

    /// Performs the `list` operation.
    pub async fn list(&self, app_id: &str) -> Result<Vec<ClusterDTO>, anyhow::Error> {
        let stored_list = self.persistence.list(app_id).await?;
        Ok(stored_list.iter().map(|s| self.stored_to_dto(s)).collect())
    }

    /// Performs the `update` operation.
    pub async fn update(
        &self,
        app_id: &str,
        cluster_name: &str,
        dto: ClusterDTO,
    ) -> Result<(), anyhow::Error> {
        let existing = self
            .persistence
            .get(app_id, cluster_name)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Cluster not found: {}", cluster_name))?;

        let now = Utc::now().timestamp_millis();
        let updated = StoredCluster {
            id: existing.id,
            name: existing.name,
            app_id: existing.app_id,
            parent_cluster_id: dto.parent_cluster_id.unwrap_or(existing.parent_cluster_id),
            is_deleted: existing.is_deleted,
            deleted_at: existing.deleted_at,
            data_change_created_by: existing.data_change_created_by,
            data_change_created_time: existing.data_change_created_time,
            data_change_last_modified_by: dto.data_change_last_modified_by,
            data_change_last_time: Some(now),
        };

        self.persistence.update(updated).await?;
        Ok(())
    }

    /// Performs the `delete` operation.
    pub async fn delete(
        &self,
        app_id: &str,
        cluster_name: &str,
        _operator: &str,
    ) -> Result<(), anyhow::Error> {
        self.persistence.delete(app_id, cluster_name).await?;
        Ok(())
    }

    fn stored_to_dto(&self, stored: &StoredCluster) -> ClusterDTO {
        ClusterDTO {
            name: stored.name.clone(),
            app_id: stored.app_id.clone(),
            parent_cluster_id: Some(stored.parent_cluster_id),
            comment: None,
            data_change_created_by: Some(stored.data_change_created_by.clone()),
            data_change_last_modified_by: stored.data_change_last_modified_by.clone(),
            data_change_created_time: Some(
                batata_common::datetime::from_millis(stored.data_change_created_time)
                    .map(|dt| dt.format_apollo())
                    .unwrap_or_default(),
            ),
            data_change_last_time: stored
                .data_change_last_time
                .and_then(|t| batata_common::datetime::from_millis(t).map(|dt| dt.format_apollo())),
        }
    }
}
