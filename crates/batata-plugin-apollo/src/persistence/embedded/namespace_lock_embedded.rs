//! Embedded implementation of NamespaceLockPersistence trait

use crate::bincode;
use std::sync::Arc;

use async_trait::async_trait;
use rocksdb::DB;

use batata_consistency::raft::state_machine::CF_APOLLO_NAMESPACE_LOCK;

use crate::persistence::shared::StoredNamespaceLock;
use crate::persistence::traits::NamespaceLockPersistence;

/// Embedded Namespace Lock persistence using RocksDB
pub struct NamespaceLockEmbedded {
    db: Arc<DB>,
}

impl NamespaceLockEmbedded {
    /// Create from RocksDB
    pub fn new(db: Arc<DB>) -> Self {
        Self { db }
    }

    /// Get column family handle
    fn cfh(db: &DB) -> anyhow::Result<&rocksdb::ColumnFamily> {
        db.cf_handle(CF_APOLLO_NAMESPACE_LOCK).ok_or_else(|| {
            anyhow::anyhow!("Column family '{}' not found", CF_APOLLO_NAMESPACE_LOCK)
        })
    }

    /// Build key for namespace lock: "lock:{app_id}:{cluster}:{namespace}"
    fn key(app_id: &str, cluster: &str, namespace: &str) -> String {
        format!("lock:{}:{}:{}", app_id, cluster, namespace)
    }

    /// Deterministic write used by the Raft apply phase.
    ///
    /// Upstream Apollo stores one `NamespaceLock` row per namespace in the
    /// shared DB; a second owner must be rejected. Doing that check inside
    /// `apply` (rather than only before the proposal) makes every replica
    /// reach the same decision from the same replicated state.
    pub fn try_lock_raw(db: &DB, lock: &StoredNamespaceLock) -> Result<(), String> {
        let cf = db
            .cf_handle(CF_APOLLO_NAMESPACE_LOCK)
            .ok_or_else(|| format!("CF {} not found", CF_APOLLO_NAMESPACE_LOCK))?;
        let key = Self::key(&lock.app_id, &lock.cluster_name, &lock.namespace_name);
        if let Some(data) = db
            .get_cf(cf, key.as_bytes())
            .map_err(|e| format!("RocksDB get error: {}", e))?
        {
            let existing: StoredNamespaceLock = bincode::deserialize(&data)
                .map_err(|e| format!("deserialize lock error: {}", e))?;
            if existing.locked_by == lock.locked_by {
                // Idempotent re-lock by the same owner, as in upstream.
                return Ok(());
            }
            return Err(format!(
                "Namespace {}+{}+{} is already locked by {}",
                lock.app_id, lock.cluster_name, lock.namespace_name, existing.locked_by
            ));
        }
        let bytes = bincode::serialize(lock).map_err(|e| format!("serialize lock error: {}", e))?;
        db.put_cf(cf, key.as_bytes(), &bytes)
            .map_err(|e| format!("RocksDB put error: {}", e))
    }

    /// Deterministic counterpart of `unlock` for the Raft apply phase.
    pub fn unlock_raw(
        db: &DB,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> Result<(), String> {
        let cf = db
            .cf_handle(CF_APOLLO_NAMESPACE_LOCK)
            .ok_or_else(|| format!("CF {} not found", CF_APOLLO_NAMESPACE_LOCK))?;
        let key = Self::key(app_id, cluster_name, namespace_name);
        db.delete_cf(cf, key.as_bytes())
            .map_err(|e| format!("RocksDB delete error: {}", e))
    }

    /// Read back the applied lock so callers return the Raft-derived id.
    pub fn get_raw(
        db: &DB,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> Result<Option<StoredNamespaceLock>, String> {
        let cf = db
            .cf_handle(CF_APOLLO_NAMESPACE_LOCK)
            .ok_or_else(|| format!("CF {} not found", CF_APOLLO_NAMESPACE_LOCK))?;
        let key = Self::key(app_id, cluster_name, namespace_name);
        let data = db
            .get_cf(cf, key.as_bytes())
            .map_err(|e| format!("RocksDB get error: {}", e))?;
        match data {
            Some(bytes) => bincode::deserialize(&bytes)
                .map(Some)
                .map_err(|e| format!("deserialize lock error: {}", e)),
            None => Ok(None),
        }
    }

    /// Synchronous helpers run on the bounded blocking pool.
    fn lock_raw(db: &DB, lock: StoredNamespaceLock) -> anyhow::Result<StoredNamespaceLock> {
        let cf = Self::cfh(db)?;
        let key = Self::key(&lock.app_id, &lock.cluster_name, &lock.namespace_name);
        if let Some(data) = db.get_cf(cf, key.as_bytes())? {
            let existing: StoredNamespaceLock = bincode::deserialize(&data)?;
            if existing.locked_by == lock.locked_by {
                return Ok(existing);
            }
            anyhow::bail!(
                "Namespace {}+{}+{} is already locked by {}",
                lock.app_id,
                lock.cluster_name,
                lock.namespace_name,
                existing.locked_by
            );
        }
        let bytes = bincode::serialize(&lock)?;
        db.put_cf(cf, key.as_bytes(), &bytes)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
        Ok(lock)
    }

    fn unlock_local_raw(
        db: &DB,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> anyhow::Result<()> {
        let cf = Self::cfh(db)?;
        let key = Self::key(app_id, cluster_name, namespace_name);
        db.delete_cf(cf, key.as_bytes())
            .map_err(|e| anyhow::anyhow!("RocksDB delete error: {}", e))?;
        Ok(())
    }

    fn get_lock_local_raw(
        db: &DB,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> anyhow::Result<Option<StoredNamespaceLock>> {
        let cf = Self::cfh(db)?;
        let key = Self::key(app_id, cluster_name, namespace_name);
        match db.get_cf(cf, key.as_bytes())? {
            Some(data) => Ok(Some(bincode::deserialize(&data)?)),
            None => Ok(None),
        }
    }
}

#[async_trait]
impl NamespaceLockPersistence for NamespaceLockEmbedded {
    async fn lock(&self, lock: StoredNamespaceLock) -> anyhow::Result<StoredNamespaceLock> {
        let db = self.db.clone();
        batata_common::blocking::run_blocking(move || Self::lock_raw(&db, lock)).await
    }

    async fn unlock(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> anyhow::Result<()> {
        let db = self.db.clone();
        let app_id = app_id.to_string();
        let cluster_name = cluster_name.to_string();
        let namespace_name = namespace_name.to_string();
        batata_common::blocking::run_blocking(move || {
            Self::unlock_local_raw(&db, &app_id, &cluster_name, &namespace_name)
        })
        .await
    }

    async fn get(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> anyhow::Result<Option<StoredNamespaceLock>> {
        let db = self.db.clone();
        let app_id = app_id.to_string();
        let cluster_name = cluster_name.to_string();
        let namespace_name = namespace_name.to_string();
        batata_common::blocking::run_blocking(move || {
            Self::get_lock_local_raw(&db, &app_id, &cluster_name, &namespace_name)
        })
        .await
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
