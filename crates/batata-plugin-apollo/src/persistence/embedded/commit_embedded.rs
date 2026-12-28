//! Embedded implementation of CommitPersistence trait

use crate::bincode;
use std::sync::Arc;

use async_trait::async_trait;
use rocksdb::DB;

use batata_consistency::raft::state_machine::CF_APOLLO_COMMIT;

use super::id_generator::IdGenerator;
use crate::persistence::shared::StoredCommit;
use crate::persistence::traits::CommitPersistence;

/// Represents the `CommitEmbedded` entity.
pub struct CommitEmbedded {
    db: Arc<DB>,
    id_gen: Arc<IdGenerator>,
}

impl CommitEmbedded {
    /// Creates a new `CommitEmbedded`.
    pub fn new(db: Arc<DB>, id_gen: Arc<IdGenerator>) -> Self {
        Self { db, id_gen }
    }

    /// Get column family handle
    fn cfh(db: &DB) -> anyhow::Result<&rocksdb::ColumnFamily> {
        db.cf_handle(CF_APOLLO_COMMIT)
            .ok_or_else(|| anyhow::anyhow!("Column family '{}' not found", CF_APOLLO_COMMIT))
    }

    /// Build key for commit by id: "commit:{commit_id}"
    fn key_by_id(id: i64) -> String {
        format!("commit:{}", id)
    }

    /// Build prefix for listing by namespace: "commit_by_ns:{app_id}:{cluster}:{namespace}:"
    fn prefix_by_namespace(app_id: &str, cluster: &str, namespace: &str) -> String {
        format!("commit_by_ns:{}:{}:{}:", app_id, cluster, namespace)
    }

    /// Build index key for listing: "commit_by_ns:{app_id}:{cluster}:{namespace}:{commit_id}"
    fn index_key(app_id: &str, cluster: &str, namespace: &str, commit_id: i64) -> String {
        format!(
            "commit_by_ns:{}:{}:{}:{}",
            app_id, cluster, namespace, commit_id
        )
    }

    /// Writes a fully-formed `StoredCommit` (including its `id`) to RocksDB.
    ///
    /// Deterministic write path shared by the local `create` (`id` from
    /// `IdGenerator`) and the Raft apply phase (`id` derived from the Raft
    /// `log_index`). Operates on a `&DB` so it can be called from the Raft
    /// state machine.
    pub fn write_raw(db: &DB, commit: &StoredCommit) -> anyhow::Result<StoredCommit> {
        let cf = db
            .cf_handle(CF_APOLLO_COMMIT)
            .ok_or_else(|| anyhow::anyhow!("CF {} not found", CF_APOLLO_COMMIT))?;
        let bytes = bincode::serialize(commit)?;

        // Store by id
        let key_id = Self::key_by_id(commit.id);
        db.put_cf(cf, key_id.as_bytes(), &bytes)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;

        // Store index for listing
        let index_key = Self::index_key(
            &commit.app_id,
            &commit.cluster_name,
            &commit.namespace_name,
            commit.id,
        );
        db.put_cf(cf, index_key.as_bytes(), &bytes)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;

        Ok(commit.clone())
    }

    /// Synchronous helpers run on the bounded blocking pool.
    fn get_by_id_raw(db: &DB, id: i64) -> anyhow::Result<Option<StoredCommit>> {
        let cf = Self::cfh(db)?;
        let key = Self::key_by_id(id);
        match db.get_cf(cf, key.as_bytes())? {
            Some(data) => {
                let commit: StoredCommit = bincode::deserialize(&data)?;
                if !commit.is_deleted {
                    Ok(Some(commit))
                } else {
                    Ok(None)
                }
            }
            None => Ok(None),
        }
    }

    fn list_by_namespace_raw(
        db: &DB,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> anyhow::Result<Vec<StoredCommit>> {
        let cf = Self::cfh(db)?;
        let prefix = Self::prefix_by_namespace(app_id, cluster_name, namespace_name);
        let mut results = Vec::new();
        let iter = db.prefix_iterator_cf(cf, prefix.as_bytes());
        for item in iter {
            let (key, value) =
                item.map_err(|e| anyhow::anyhow!("RocksDB iterator error: {}", e))?;
            let key_str = String::from_utf8_lossy(&key);
            if !key_str.starts_with(&prefix) {
                break;
            }
            let commit: StoredCommit = bincode::deserialize(&value)?;
            if !commit.is_deleted {
                results.push(commit);
            }
        }
        results.sort_by(|a, b| b.id.cmp(&a.id));
        Ok(results)
    }

    fn update_raw(db: &DB, commit: StoredCommit) -> anyhow::Result<StoredCommit> {
        let cf = Self::cfh(db)?;
        let bytes = bincode::serialize(&commit)?;
        let key_id = Self::key_by_id(commit.id);
        db.put_cf(cf, key_id.as_bytes(), &bytes)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
        let index_key = Self::index_key(
            &commit.app_id,
            &commit.cluster_name,
            &commit.namespace_name,
            commit.id,
        );
        db.put_cf(cf, index_key.as_bytes(), &bytes)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
        Ok(commit)
    }
}

#[async_trait]
impl CommitPersistence for CommitEmbedded {
    async fn create(&self, commit: StoredCommit) -> anyhow::Result<StoredCommit> {
        let mut commit = commit;
        commit.id = self.id_gen.next_id();
        let db = self.db.clone();
        batata_common::blocking::run_blocking(move || Self::write_raw(&db, &commit)).await
    }

    async fn get_by_id(&self, id: i64) -> anyhow::Result<Option<StoredCommit>> {
        let db = self.db.clone();
        batata_common::blocking::run_blocking(move || Self::get_by_id_raw(&db, id)).await
    }

    async fn list_by_namespace(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> anyhow::Result<Vec<StoredCommit>> {
        let db = self.db.clone();
        let app_id = app_id.to_string();
        let cluster_name = cluster_name.to_string();
        let namespace_name = namespace_name.to_string();
        batata_common::blocking::run_blocking(move || {
            Self::list_by_namespace_raw(&db, &app_id, &cluster_name, &namespace_name)
        })
        .await
    }

    async fn get_latest(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> anyhow::Result<Option<StoredCommit>> {
        let commits = self
            .list_by_namespace(app_id, cluster_name, namespace_name)
            .await?;
        Ok(commits.into_iter().next())
    }

    async fn update(&self, commit: StoredCommit) -> anyhow::Result<StoredCommit> {
        let db = self.db.clone();
        batata_common::blocking::run_blocking(move || Self::update_raw(&db, commit)).await
    }
}
