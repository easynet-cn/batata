use std::sync::Arc;

use crate::api::dto::AccessKeyDTO;
use crate::persistence::shared::StoredAccessKey;
use crate::persistence::traits::{AccessKeyPersistence, ApolloPersistenceService};
use batata_common::datetime::{DateTimeExt, Utc};

/// Represents the `AccessKeyService` entity.
pub struct AccessKeyService {
    persistence: Arc<dyn ApolloPersistenceService>,
}

impl AccessKeyService {
    /// Creates a new `AccessKeyService`.
    pub fn new(persistence: Arc<dyn ApolloPersistenceService>) -> Self {
        Self { persistence }
    }

    /// Performs the `create` operation.
    pub async fn create(
        &self,
        app_id: &str,
        operator: &str,
    ) -> Result<AccessKeyDTO, anyhow::Error> {
        let secret = Self::generate_secret();
        let now = Utc::now().timestamp_millis();

        let stored = StoredAccessKey {
            id: 0,
            app_id: app_id.to_string(),
            secret,
            mode: 0,
            is_enabled: true,
            is_deleted: false,
            deleted_at: 0,
            data_change_created_by: operator.to_string(),
            data_change_created_time: now,
            // Upstream sets `dataChangeLastModifiedBy` to the creator on
            // create, and the column is NOT NULL — never leave it empty here.
            data_change_last_modified_by: Some(operator.to_string()),
            // Upstream `AccessKey.DataChange_LastTime` is NOT NULL.
            data_change_last_time: Some(now),
        };

        let created = self.persistence.create(stored).await?;
        Ok(created.into())
    }

    /// Returns the requested value.
    pub async fn list_by_app(&self, app_id: &str) -> Result<Vec<AccessKeyDTO>, anyhow::Error> {
        let stored_list = self.persistence.get_by_app(app_id).await?;
        Ok(stored_list.into_iter().map(|s| s.into()).collect())
    }

    /// Performs the `delete` operation.
    pub async fn delete(
        &self,
        _app_id: &str,
        id: i64,
        _operator: &str,
    ) -> Result<(), anyhow::Error> {
        self.persistence.delete(id).await?;
        Ok(())
    }

    /// Performs the `enable` operation.
    pub async fn enable(
        &self,
        app_id: &str,
        id: i64,
        mode: i32,
        operator: &str,
    ) -> Result<AccessKeyDTO, anyhow::Error> {
        let stored_list = self.persistence.get_by_app(app_id).await?;
        let mut stored = stored_list
            .into_iter()
            .find(|k| k.id == id)
            .ok_or_else(|| anyhow::anyhow!("Access key not found: {}", id))?;
        stored.is_enabled = true;
        // Upstream persists `AccessKeyMode` on enable (FILTER=0, OBSERVER=1).
        stored.mode = mode;
        stored.data_change_last_modified_by = Some(operator.to_string());
        stored.data_change_last_time = Some(Utc::now().timestamp_millis());
        let updated = self.persistence.update(stored).await?;
        Ok(updated.into())
    }

    /// Performs the `disable` operation.
    pub async fn disable(
        &self,
        app_id: &str,
        id: i64,
        operator: &str,
    ) -> Result<AccessKeyDTO, anyhow::Error> {
        let stored_list = self.persistence.get_by_app(app_id).await?;
        let mut stored = stored_list
            .into_iter()
            .find(|k| k.id == id)
            .ok_or_else(|| anyhow::anyhow!("Access key not found: {}", id))?;
        stored.is_enabled = false;
        stored.data_change_last_modified_by = Some(operator.to_string());
        stored.data_change_last_time = Some(Utc::now().timestamp_millis());
        let updated = self.persistence.update(stored).await?;
        Ok(updated.into())
    }

    fn generate_secret() -> String {
        // Upstream generates a random UUID-style secret; use a 128-bit
        // CSPRNG value (OS-seeded) instead of a time-derived one.
        format!("{:032x}", rand::random::<u128>())
    }
}

impl From<StoredAccessKey> for AccessKeyDTO {
    fn from(stored: StoredAccessKey) -> Self {
        Self {
            id: Some(stored.id),
            app_id: stored.app_id,
            secret: stored.secret,
            mode: stored.mode,
            is_enabled: stored.is_enabled,
            data_change_created_by: Some(stored.data_change_created_by),
            data_change_created_time: Some(format_timestamp(stored.data_change_created_time)),
        }
    }
}

fn format_timestamp(ts: i64) -> String {
    batata_common::datetime::from_millis(ts)
        .unwrap_or_else(batata_common::datetime::default_utc)
        .format_apollo()
}
