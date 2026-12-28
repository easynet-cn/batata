use crate::bincode;
use batata_common::datetime::DateTimeExt;
use std::sync::Arc;

use async_trait::async_trait;
use rocksdb::DB;

use batata_consistency::raft::state_machine::CF_APOLLO_CLUSTER;

use super::id_generator::IdGenerator;
use crate::persistence::shared::StoredCluster;
use crate::persistence::traits::ClusterPersistence;

/// Represents the `ClusterEmbedded` entity.
pub struct ClusterEmbedded {
    db: Arc<DB>,
    id_gen: Arc<IdGenerator>,
}

impl ClusterEmbedded {
    /// Creates a new `ClusterEmbedded`.
    pub fn new(db: Arc<DB>, id_gen: Arc<IdGenerator>) -> Self {
        Self { db, id_gen }
    }

    fn cfh(db: &DB) -> anyhow::Result<&rocksdb::ColumnFamily> {
        db.cf_handle(CF_APOLLO_CLUSTER)
            .ok_or_else(|| anyhow::anyhow!("Column family '{}' not found", CF_APOLLO_CLUSTER))
    }

    fn key(app_id: &str, cluster_name: &str) -> String {
        format!("cluster:{}:{}", app_id, cluster_name)
    }

    /// Reverse index keyed by the numeric `id`, so the Raft apply / delete
    /// phase (which only carries the id) can locate the business key.
    fn key_by_id(id: i64) -> String {
        format!("cluster_id:{}", id)
    }

    /// Writes a fully-formed `StoredCluster` (including its `id`) to RocksDB.
    ///
    /// Deterministic write path shared by the local `create` (`id` from
    /// `IdGenerator`) and the Raft apply phase (`id` derived from the Raft
    /// `log_index`). Operates on a `&DB` so it can be called from the Raft
    /// state machine.
    pub fn write_raw(db: &DB, cluster: &StoredCluster) -> anyhow::Result<StoredCluster> {
        let cf = db
            .cf_handle(CF_APOLLO_CLUSTER)
            .ok_or_else(|| anyhow::anyhow!("CF {} not found", CF_APOLLO_CLUSTER))?;
        let key = Self::key(&cluster.app_id, &cluster.name);
        let bytes = bincode::serialize(cluster)?;
        db.put_cf(cf, key.as_bytes(), &bytes)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
        // Maintain the id -> business-key reverse index for raft delete.
        let key_id = Self::key_by_id(cluster.id);
        db.put_cf(cf, key_id.as_bytes(), &bytes)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
        Ok(cluster.clone())
    }

    /// Soft-deletes a cluster by its numeric `id` (deterministic counterpart to
    /// `write_raw`, callable from the Raft apply phase where only `&DB` is
    /// available).
    pub fn delete_raw(db: &DB, id: i64) -> anyhow::Result<()> {
        let cf = db
            .cf_handle(CF_APOLLO_CLUSTER)
            .ok_or_else(|| anyhow::anyhow!("CF {} not found", CF_APOLLO_CLUSTER))?;
        let key_id = Self::key_by_id(id);
        match db.get_cf(cf, key_id.as_bytes())? {
            Some(data) => {
                let mut cluster: StoredCluster = bincode::deserialize(&data)?;
                cluster.is_deleted = true;
                cluster.deleted_at = batata_common::datetime::Utc::now().timestamp_millis();
                let bytes = bincode::serialize(&cluster)?;
                let key = Self::key(&cluster.app_id, &cluster.name);
                db.put_cf(cf, key.as_bytes(), &bytes)
                    .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
                db.put_cf(cf, key_id.as_bytes(), &bytes)
                    .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
                Ok(())
            }
            None => anyhow::bail!("Cluster not found: id={}", id),
        }
    }

    /// Synchronous helpers run on the bounded blocking pool.
    fn get_raw(db: &DB, app_id: &str, cluster_name: &str) -> anyhow::Result<Option<StoredCluster>> {
        let cf = Self::cfh(db)?;
        let key = Self::key(app_id, cluster_name);
        match db.get_cf(cf, key.as_bytes())? {
            Some(data) => {
                let cluster: StoredCluster = bincode::deserialize(&data)?;
                if !cluster.is_deleted {
                    Ok(Some(cluster))
                } else {
                    Ok(None)
                }
            }
            None => Ok(None),
        }
    }

    fn list_raw(db: &DB, app_id: &str) -> anyhow::Result<Vec<StoredCluster>> {
        let cf = Self::cfh(db)?;
        let mut results = Vec::new();
        let prefix = format!("cluster:{}:", app_id);
        let iter = db.prefix_iterator_cf(cf, prefix.as_bytes());
        for item in iter {
            let (key, value) =
                item.map_err(|e| anyhow::anyhow!("RocksDB iterator error: {}", e))?;
            let key_str = String::from_utf8_lossy(&key);
            // The same CF also holds `cluster_id:{id}` reverse indexes; a
            // prefix seek can start before/after the business prefix, so check
            // it explicitly instead of trusting the iterator.
            if !key_str.starts_with(&prefix) {
                continue;
            }
            let cluster: StoredCluster = bincode::deserialize(&value)?;
            if !cluster.is_deleted {
                results.push(cluster);
            }
        }
        Ok(results)
    }

    fn update_raw(db: &DB, cluster: StoredCluster) -> anyhow::Result<StoredCluster> {
        let cf = Self::cfh(db)?;
        let key = Self::key(&cluster.app_id, &cluster.name);
        if db.get_cf(cf, key.as_bytes())?.is_none() {
            anyhow::bail!("Cluster not found: {}/{}", cluster.app_id, cluster.name);
        }
        let bytes = bincode::serialize(&cluster)?;
        db.put_cf(cf, key.as_bytes(), &bytes)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
        Ok(cluster)
    }

    fn delete_raw_by_key(db: &DB, app_id: &str, cluster_name: &str) -> anyhow::Result<()> {
        let cf = Self::cfh(db)?;
        let key = Self::key(app_id, cluster_name);
        match db.get_cf(cf, key.as_bytes())? {
            Some(data) => {
                let mut cluster: StoredCluster = bincode::deserialize(&data)?;
                cluster.is_deleted = true;
                cluster.deleted_at = batata_common::datetime::Utc::now().timestamp_millis();
                let bytes = bincode::serialize(&cluster)?;
                db.put_cf(cf, key.as_bytes(), &bytes)
                    .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
                Ok(())
            }
            None => anyhow::bail!("Cluster not found: {}/{}", app_id, cluster_name),
        }
    }
}

#[async_trait]
impl ClusterPersistence for ClusterEmbedded {
    async fn create(&self, mut cluster: StoredCluster) -> anyhow::Result<StoredCluster> {
        // Upstream Cluster.Id is a DB auto-increment consumed by
        // ParentClusterId; without it branch relationships cannot work.
        cluster.id = self.id_gen.next_id();
        let db = self.db.clone();
        batata_common::blocking::run_blocking(move || Self::write_raw(&db, &cluster)).await
    }

    async fn get(&self, app_id: &str, cluster_name: &str) -> anyhow::Result<Option<StoredCluster>> {
        let db = self.db.clone();
        let app_id = app_id.to_string();
        let cluster_name = cluster_name.to_string();
        batata_common::blocking::run_blocking(move || Self::get_raw(&db, &app_id, &cluster_name))
            .await
    }

    async fn list(&self, app_id: &str) -> anyhow::Result<Vec<StoredCluster>> {
        let db = self.db.clone();
        let app_id = app_id.to_string();
        batata_common::blocking::run_blocking(move || Self::list_raw(&db, &app_id)).await
    }

    async fn update(&self, cluster: StoredCluster) -> anyhow::Result<StoredCluster> {
        let db = self.db.clone();
        batata_common::blocking::run_blocking(move || Self::update_raw(&db, cluster)).await
    }

    async fn delete(&self, app_id: &str, cluster_name: &str) -> anyhow::Result<()> {
        let db = self.db.clone();
        let app_id = app_id.to_string();
        let cluster_name = cluster_name.to_string();
        batata_common::blocking::run_blocking(move || {
            Self::delete_raw_by_key(&db, &app_id, &cluster_name)
        })
        .await
    }
}
