//! Embedded implementation of InstancePersistence trait

use crate::bincode;
use batata_common::datetime::DateTimeExt;
use std::sync::Arc;

use async_trait::async_trait;
use rocksdb::DB;

use batata_consistency::raft::state_machine::CF_APOLLO_INSTANCE;

use super::id_generator::IdGenerator;
use crate::persistence::shared::StoredInstance;
use crate::persistence::traits::InstancePersistence;

/// Embedded Instance persistence using RocksDB
pub struct InstanceEmbedded {
    db: Arc<DB>,
    id_gen: Arc<IdGenerator>,
}

impl InstanceEmbedded {
    /// Create from RocksDB
    pub fn new(db: Arc<DB>, id_gen: Arc<IdGenerator>) -> Self {
        Self { db, id_gen }
    }

    /// Get column family handle
    fn cf(&self) -> anyhow::Result<&rocksdb::ColumnFamily> {
        self.db
            .cf_handle(CF_APOLLO_INSTANCE)
            .ok_or_else(|| anyhow::anyhow!("Column family '{}' not found", CF_APOLLO_INSTANCE))
    }

    /// Build key for instance: "instance:{app_id}:{ip}"
    fn key(app_id: &str, ip: &str) -> String {
        format!("instance:{}:{}", app_id, ip)
    }

    /// Build prefix for listing by app: "instance:{app_id}:"
    fn prefix_by_app(app_id: &str) -> String {
        format!("instance:{}:", app_id)
    }

    /// Deterministic write used by the Raft apply phase.
    ///
    /// `id` is supplied by the caller (from the Raft `log_index`) for a new
    /// row. Existing rows keep their original id and creation time, matching
    /// upstream Apollo's upsert-by-business-key behavior.
    pub fn upsert_raw(db: &DB, instance: &StoredInstance) -> Result<StoredInstance, String> {
        let cf = db
            .cf_handle(CF_APOLLO_INSTANCE)
            .ok_or_else(|| format!("CF {} not found", CF_APOLLO_INSTANCE))?;
        let key = Self::key(&instance.app_id, &instance.ip);
        let mut stored = instance.clone();
        if let Some(data) = db
            .get_cf(cf, key.as_bytes())
            .map_err(|e| format!("RocksDB get error: {}", e))?
        {
            let existing: StoredInstance = bincode::deserialize(&data)
                .map_err(|e| format!("deserialize instance error: {}", e))?;
            stored.id = existing.id;
            stored.data_change_created_time = existing.data_change_created_time;
        }
        let bytes =
            bincode::serialize(&stored).map_err(|e| format!("serialize instance error: {}", e))?;
        db.put_cf(cf, key.as_bytes(), &bytes)
            .map_err(|e| format!("RocksDB put error: {}", e))?;
        Ok(stored)
    }

    /// Read back one applied instance by its business key.
    pub fn get_by_key_raw(
        db: &DB,
        app_id: &str,
        ip: &str,
    ) -> Result<Option<StoredInstance>, String> {
        let cf = db
            .cf_handle(CF_APOLLO_INSTANCE)
            .ok_or_else(|| format!("CF {} not found", CF_APOLLO_INSTANCE))?;
        let key = Self::key(app_id, ip);
        let data = db
            .get_cf(cf, key.as_bytes())
            .map_err(|e| format!("RocksDB get error: {}", e))?;
        match data {
            Some(bytes) => bincode::deserialize(&bytes)
                .map(Some)
                .map_err(|e| format!("deserialize instance error: {}", e)),
            None => Ok(None),
        }
    }

    /// Deterministic cleanup used by the Raft apply phase. Returns the number
    /// of rows removed, encoded into `RaftResponse::data` by the handler.
    pub fn delete_expired_raw(db: &DB, before_timestamp: i64) -> Result<usize, String> {
        let cf = db
            .cf_handle(CF_APOLLO_INSTANCE)
            .ok_or_else(|| format!("CF {} not found", CF_APOLLO_INSTANCE))?;
        let mut keys_to_delete = Vec::new();
        for item in db.iterator_cf(cf, rocksdb::IteratorMode::Start) {
            let (key, value) = item.map_err(|e| format!("RocksDB iterator error: {}", e))?;
            let instance: StoredInstance = bincode::deserialize(&value)
                .map_err(|e| format!("deserialize instance error: {}", e))?;
            let last_time = instance
                .data_change_last_time
                .unwrap_or(instance.data_change_created_time);
            if last_time < before_timestamp {
                keys_to_delete.push(key.to_vec());
            }
        }
        let count = keys_to_delete.len();
        if count > 0 {
            let mut batch = rocksdb::WriteBatch::default();
            for key in &keys_to_delete {
                batch.delete_cf(cf, key);
            }
            db.write(batch)
                .map_err(|e| format!("RocksDB batch delete error: {}", e))?;
        }
        Ok(count)
    }
}

#[async_trait]
impl InstancePersistence for InstanceEmbedded {
    async fn upsert(&self, instance: StoredInstance) -> anyhow::Result<StoredInstance> {
        let cf = self.cf()?;
        let key = Self::key(&instance.app_id, &instance.ip);
        // Check if exists to preserve id
        let mut instance = instance;
        if let Some(data) = self.db.get_cf(cf, key.as_bytes())? {
            let existing: StoredInstance = bincode::deserialize(&data)?;
            instance.id = existing.id;
            instance.data_change_created_time = existing.data_change_created_time;
        } else {
            instance.id = self.id_gen.next_id();
        }
        instance.data_change_last_time =
            Some(batata_common::datetime::Utc::now().timestamp_millis());

        let bytes = bincode::serialize(&instance)?;
        self.db
            .put_cf(cf, key.as_bytes(), &bytes)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
        Ok(instance)
    }

    async fn get_by_app(
        &self,
        app_id: &str,
        cluster_name: Option<&str>,
    ) -> anyhow::Result<Vec<StoredInstance>> {
        let cf = self.cf()?;
        let prefix = Self::prefix_by_app(app_id);
        let mut results = Vec::new();
        let iter = self.db.prefix_iterator_cf(cf, prefix.as_bytes());
        for item in iter {
            let (key, value) =
                item.map_err(|e| anyhow::anyhow!("RocksDB iterator error: {}", e))?;
            let key_str = String::from_utf8_lossy(&key);
            if !key_str.starts_with(&prefix) {
                break;
            }
            let instance: StoredInstance = bincode::deserialize(&value)?;
            // Filter by cluster if provided
            if let Some(cluster) = cluster_name
                && instance.cluster_name != cluster
            {
                continue;
            }
            results.push(instance);
        }
        Ok(results)
    }

    async fn delete_expired(&self, before_timestamp: i64) -> anyhow::Result<usize> {
        let cf = self.cf()?;
        let mut keys_to_delete = Vec::new();
        let iter = self.db.iterator_cf(cf, rocksdb::IteratorMode::Start);
        for item in iter {
            let (key, value) =
                item.map_err(|e| anyhow::anyhow!("RocksDB iterator error: {}", e))?;
            let instance: StoredInstance = bincode::deserialize(&value)?;
            let last_time = instance
                .data_change_last_time
                .unwrap_or(instance.data_change_created_time);
            if last_time < before_timestamp {
                keys_to_delete.push(key.to_vec());
            }
        }
        let count = keys_to_delete.len();
        if count > 0 {
            let mut batch = rocksdb::WriteBatch::default();
            for key in &keys_to_delete {
                batch.delete_cf(cf, key);
            }
            self.db
                .write(batch)
                .map_err(|e| anyhow::anyhow!("RocksDB batch delete error: {}", e))?;
        }
        Ok(count)
    }

    async fn list_all(&self) -> anyhow::Result<Vec<StoredInstance>> {
        let cf = self.cf()?;
        let mut results = Vec::new();
        let iter = self.db.iterator_cf(cf, rocksdb::IteratorMode::Start);
        for item in iter {
            let (_, value) = item.map_err(|e| anyhow::anyhow!("RocksDB iterator error: {}", e))?;
            let instance: StoredInstance = bincode::deserialize(&value)?;
            results.push(instance);
        }
        Ok(results)
    }

    async fn get_instance_by_id(&self, id: i64) -> anyhow::Result<Option<StoredInstance>> {
        let cf = self.cf()?;
        let iter = self.db.iterator_cf(cf, rocksdb::IteratorMode::Start);
        for item in iter {
            let (_, value) = item.map_err(|e| anyhow::anyhow!("RocksDB iterator error: {}", e))?;
            let instance: StoredInstance = bincode::deserialize(&value)?;
            if instance.id == id {
                return Ok(Some(instance));
            }
        }
        Ok(None)
    }
}
