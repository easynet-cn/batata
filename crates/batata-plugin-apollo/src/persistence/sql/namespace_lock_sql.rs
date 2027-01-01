use async_trait::async_trait;
use batata_common::datetime::{DateTimeExt, NaiveDateTimeExt};
use sea_orm::{ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};

use crate::entity::{apollo_namespace, apollo_namespace_lock};
use crate::persistence::shared::StoredNamespaceLock;
use crate::persistence::traits::NamespaceLockPersistence;

/// Represents the `NamespaceLockSqlPersistence` entity.
pub struct NamespaceLockSqlPersistence {
    db: DatabaseConnection,
}

impl NamespaceLockSqlPersistence {
    /// Creates a new `NamespaceLockSqlPersistence`.
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }

    /// Resolves the upstream `NamespaceLock.NamespaceId` from the namespace's
    /// `(app_id, cluster_name, namespace_name)` identity.
    async fn resolve_namespace_id(
        db: &DatabaseConnection,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> anyhow::Result<Option<i64>> {
        Ok(apollo_namespace::Entity::find()
            .filter(apollo_namespace::Column::AppId.eq(app_id))
            .filter(apollo_namespace::Column::ClusterName.eq(cluster_name))
            .filter(apollo_namespace::Column::NamespaceName.eq(namespace_name))
            .filter(apollo_namespace::Column::IsDeleted.eq(false))
            .one(db)
            .await?
            .map(|m| m.id))
    }
}

impl From<StoredNamespaceLock> for apollo_namespace_lock::ActiveModel {
    fn from(lock: StoredNamespaceLock) -> Self {
        Self {
            id: if lock.id == 0 {
                sea_orm::ActiveValue::NotSet
            } else {
                Set(lock.id)
            },
            namespace_id: Set(0),
            is_deleted: Set(false),
            deleted_at: Set(0),
            data_change_created_by: Set(lock.locked_by),
            data_change_created_time: Set(batata_common::datetime::from_millis(lock.locked_at)
                .unwrap_or_else(batata_common::datetime::default_utc)
                .naive_utc()),
            data_change_last_modified_by: Set(lock.data_change_last_modified_by),
            data_change_last_time: Set(lock
                .data_change_last_time
                .and_then(|t| batata_common::datetime::from_millis(t).map(|dt| dt.naive_utc()))),
        }
    }
}

impl From<apollo_namespace_lock::Model> for StoredNamespaceLock {
    fn from(model: apollo_namespace_lock::Model) -> Self {
        let created_time = model.data_change_created_time.and_utc().timestamp_millis();
        Self {
            id: model.id,
            app_id: String::new(),
            cluster_name: String::new(),
            namespace_name: String::new(),
            locked_by: model.data_change_created_by.clone(),
            locked_at: created_time,
            data_change_created_by: model.data_change_created_by,
            data_change_created_time: created_time,
            data_change_last_modified_by: model.data_change_last_modified_by,
            data_change_last_time: model
                .data_change_last_time
                .map(|t| t.and_utc().timestamp_millis()),
        }
    }
}

#[async_trait]
impl NamespaceLockPersistence for NamespaceLockSqlPersistence {
    async fn lock(&self, lock: StoredNamespaceLock) -> anyhow::Result<StoredNamespaceLock> {
        let namespace_id = Self::resolve_namespace_id(
            &self.db,
            &lock.app_id,
            &lock.cluster_name,
            &lock.namespace_name,
        )
        .await?
        .unwrap_or(0);
        let existing = apollo_namespace_lock::Entity::find()
            .filter(apollo_namespace_lock::Column::NamespaceId.eq(namespace_id))
            .filter(apollo_namespace_lock::Column::IsDeleted.eq(false))
            .one(&self.db)
            .await?;
        if existing.is_some() {
            return Err(anyhow::anyhow!("Namespace is already locked"));
        }

        let mut active_model: apollo_namespace_lock::ActiveModel = lock.clone().into();
        active_model.namespace_id = Set(namespace_id);
        let result = apollo_namespace_lock::Entity::insert(active_model)
            .exec(&self.db)
            .await?;
        let model = apollo_namespace_lock::Entity::find_by_id(result.last_insert_id)
            .one(&self.db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Failed to fetch created namespace lock"))?;
        let mut stored: StoredNamespaceLock = model.into();
        stored.app_id = lock.app_id;
        stored.cluster_name = lock.cluster_name;
        stored.namespace_name = lock.namespace_name;
        Ok(stored)
    }

    async fn unlock(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> anyhow::Result<()> {
        let Some(namespace_id) =
            Self::resolve_namespace_id(&self.db, app_id, cluster_name, namespace_name).await?
        else {
            return Ok(());
        };
        apollo_namespace_lock::Entity::update_many()
            .filter(apollo_namespace_lock::Column::NamespaceId.eq(namespace_id))
            .filter(apollo_namespace_lock::Column::IsDeleted.eq(false))
            .col_expr(
                apollo_namespace_lock::Column::IsDeleted,
                sea_orm::sea_query::Expr::value(true),
            )
            .col_expr(
                apollo_namespace_lock::Column::DeletedAt,
                sea_orm::sea_query::Expr::value(
                    batata_common::datetime::Utc::now().timestamp_millis(),
                ),
            )
            .col_expr(
                apollo_namespace_lock::Column::DataChangeLastTime,
                sea_orm::sea_query::Expr::current_timestamp(),
            )
            .exec(&self.db)
            .await?;
        Ok(())
    }

    async fn get(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> anyhow::Result<Option<StoredNamespaceLock>> {
        let Some(namespace_id) =
            Self::resolve_namespace_id(&self.db, app_id, cluster_name, namespace_name).await?
        else {
            return Ok(None);
        };
        let result = apollo_namespace_lock::Entity::find()
            .filter(apollo_namespace_lock::Column::NamespaceId.eq(namespace_id))
            .filter(apollo_namespace_lock::Column::IsDeleted.eq(false))
            .one(&self.db)
            .await?;
        Ok(result.map(|m| {
            let mut stored: StoredNamespaceLock = m.into();
            stored.app_id = app_id.to_string();
            stored.cluster_name = cluster_name.to_string();
            stored.namespace_name = namespace_name.to_string();
            stored
        }))
    }

    async fn is_locked(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> anyhow::Result<bool> {
        Ok(self
            .get(app_id, cluster_name, namespace_name)
            .await?
            .is_some())
    }
}
