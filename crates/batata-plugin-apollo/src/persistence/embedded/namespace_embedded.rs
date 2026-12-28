//! Embedded implementation of NamespacePersistence trait

use crate::bincode;
use std::sync::Arc;

use async_trait::async_trait;
use rocksdb::DB;

use batata_consistency::raft::state_machine::CF_APOLLO_NAMESPACE;

use super::id_generator::IdGenerator;
use crate::persistence::shared::StoredNamespace;
use crate::persistence::traits::NamespacePersistence;

/// Represents the `NamespaceEmbedded` entity.
pub struct NamespaceEmbedded {
    db: Arc<DB>,
    id_gen: Arc<IdGenerator>,
}

impl NamespaceEmbedded {
    /// Creates a new `NamespaceEmbedded`.
    pub fn new(db: Arc<DB>, id_gen: Arc<IdGenerator>) -> Self {
        Self { db, id_gen }
    }

    /// Get column family handle
    fn cfh(db: &DB) -> anyhow::Result<&rocksdb::ColumnFamily> {
        db.cf_handle(CF_APOLLO_NAMESPACE)
            .ok_or_else(|| anyhow::anyhow!("Column family '{}' not found", CF_APOLLO_NAMESPACE))
    }

    /// Build key for namespace by id: "ns_id:{id}"
    fn key_by_id(id: i64) -> String {
        format!("ns_id:{}", id)
    }

    /// Build key for namespace by composite key: "ns:{app_id}:{cluster}:{name}"
    fn key(app_id: &str, cluster: &str, name: &str) -> String {
        format!("ns:{}:{}:{}", app_id, cluster, name)
    }

    /// Build prefix for listing by app: "ns:{app_id}:"
    fn prefix_by_app(app_id: &str) -> String {
        format!("ns:{}:", app_id)
    }

    /// Writes a fully-formed `StoredNamespace` (including its `id`) to RocksDB.
    ///
    /// Deterministic write path shared by the local `create` (`id` from
    /// `IdGenerator`) and the Raft apply phase (`id` derived from the Raft
    /// `log_index`). Operates on a `&DB` so it can be called from the Raft
    /// state machine.
    pub fn write_raw(db: &DB, namespace: &StoredNamespace) -> anyhow::Result<StoredNamespace> {
        let cf = db
            .cf_handle(CF_APOLLO_NAMESPACE)
            .ok_or_else(|| anyhow::anyhow!("CF {} not found", CF_APOLLO_NAMESPACE))?;
        let bytes = bincode::serialize(namespace)?;
        // Store by id
        let key_id = Self::key_by_id(namespace.id);
        db.put_cf(cf, key_id.as_bytes(), &bytes)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;

        // Store by composite key for lookup by app/cluster/name
        let key_comp = Self::key(
            &namespace.app_id,
            &namespace.cluster_name,
            &namespace.namespace_name,
        );
        db.put_cf(cf, key_comp.as_bytes(), &bytes)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;

        Ok(namespace.clone())
    }

    /// Deletes a namespace by `id`, removing both the id key and the composite
    /// key. Deterministic counterpart to `write_raw`.
    pub fn delete_raw(db: &DB, id: i64) -> anyhow::Result<()> {
        let cf = db
            .cf_handle(CF_APOLLO_NAMESPACE)
            .ok_or_else(|| anyhow::anyhow!("CF {} not found", CF_APOLLO_NAMESPACE))?;
        // First get to find composite key
        let key_id = Self::key_by_id(id);
        if let Some(data) = db.get_cf(cf, key_id.as_bytes())? {
            let ns: StoredNamespace = bincode::deserialize(&data)?;
            let key_comp = Self::key(&ns.app_id, &ns.cluster_name, &ns.namespace_name);
            // Delete both keys
            db.delete_cf(cf, key_id.as_bytes())
                .map_err(|e| anyhow::anyhow!("RocksDB delete error: {}", e))?;
            db.delete_cf(cf, key_comp.as_bytes())
                .map_err(|e| anyhow::anyhow!("RocksDB delete error: {}", e))?;
        }
        Ok(())
    }

    /// Synchronous helpers below run on the bounded blocking pool so long
    /// iterators and disk reads never stall Actix single-threaded workers.
    fn get_raw(db: &DB, id: i64) -> anyhow::Result<Option<StoredNamespace>> {
        let cf = Self::cfh(db)?;
        let key = Self::key_by_id(id);
        match db.get_cf(cf, key.as_bytes())? {
            Some(data) => {
                let ns: StoredNamespace = bincode::deserialize(&data)?;
                if !ns.is_deleted {
                    Ok(Some(ns))
                } else {
                    Ok(None)
                }
            }
            None => Ok(None),
        }
    }

    fn get_by_comp_raw(
        db: &DB,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> anyhow::Result<Option<StoredNamespace>> {
        let cf = Self::cfh(db)?;
        let key = Self::key(app_id, cluster_name, namespace_name);
        match db.get_cf(cf, key.as_bytes())? {
            Some(data) => {
                let ns: StoredNamespace = bincode::deserialize(&data)?;
                if !ns.is_deleted {
                    Ok(Some(ns))
                } else {
                    Ok(None)
                }
            }
            None => Ok(None),
        }
    }

    fn list_by_app_raw(db: &DB, app_id: &str) -> anyhow::Result<Vec<StoredNamespace>> {
        let cf = Self::cfh(db)?;
        let prefix = Self::prefix_by_app(app_id);
        let mut results = Vec::new();
        let iter = db.prefix_iterator_cf(cf, prefix.as_bytes());
        for item in iter {
            let (key, value) =
                item.map_err(|e| anyhow::anyhow!("RocksDB iterator error: {}", e))?;
            let key_str = String::from_utf8_lossy(&key);
            // Only iterate over composite keys (ns:{app_id}:...)
            if !key_str.starts_with(&prefix) {
                break;
            }
            let ns: StoredNamespace = bincode::deserialize(&value)?;
            if !ns.is_deleted {
                results.push(ns);
            }
        }
        Ok(results)
    }

    fn list_all_raw(db: &DB) -> anyhow::Result<Vec<StoredNamespace>> {
        let cf = Self::cfh(db)?;
        let mut seen: std::collections::HashMap<i64, StoredNamespace> =
            std::collections::HashMap::new();
        for item in db.iterator_cf(cf, rocksdb::IteratorMode::Start) {
            let (_, value) = item.map_err(|e| anyhow::anyhow!("RocksDB iterator error: {}", e))?;
            let ns: StoredNamespace = bincode::deserialize(&value)?;
            seen.insert(ns.id, ns);
        }
        Ok(seen.into_values().filter(|n| !n.is_deleted).collect())
    }

    fn update_raw(db: &DB, namespace: StoredNamespace) -> anyhow::Result<StoredNamespace> {
        let cf = Self::cfh(db)?;
        let key_id = Self::key_by_id(namespace.id);
        if db.get_cf(cf, key_id.as_bytes())?.is_none() {
            anyhow::bail!("Namespace '{}' not found", namespace.id);
        }
        let bytes = bincode::serialize(&namespace)?;
        db.put_cf(cf, key_id.as_bytes(), &bytes)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
        let key_comp = Self::key(
            &namespace.app_id,
            &namespace.cluster_name,
            &namespace.namespace_name,
        );
        db.put_cf(cf, key_comp.as_bytes(), &bytes)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
        Ok(namespace)
    }
}

#[async_trait]
impl NamespacePersistence for NamespaceEmbedded {
    async fn create(&self, namespace: StoredNamespace) -> anyhow::Result<StoredNamespace> {
        let mut namespace = namespace;
        namespace.id = self.id_gen.next_id();
        let db = self.db.clone();
        batata_common::blocking::run_blocking(move || Self::write_raw(&db, &namespace)).await
    }

    async fn get(&self, id: i64) -> anyhow::Result<Option<StoredNamespace>> {
        let db = self.db.clone();
        batata_common::blocking::run_blocking(move || Self::get_raw(&db, id)).await
    }

    async fn get_by_app_cluster(
        &self,
        app_id: &str,
        cluster_name: &str,
        namespace_name: &str,
    ) -> anyhow::Result<Option<StoredNamespace>> {
        let db = self.db.clone();
        let app_id = app_id.to_string();
        let cluster_name = cluster_name.to_string();
        let namespace_name = namespace_name.to_string();
        batata_common::blocking::run_blocking(move || {
            Self::get_by_comp_raw(&db, &app_id, &cluster_name, &namespace_name)
        })
        .await
    }

    async fn list_by_app(&self, app_id: &str) -> anyhow::Result<Vec<StoredNamespace>> {
        let db = self.db.clone();
        let app_id = app_id.to_string();
        batata_common::blocking::run_blocking(move || Self::list_by_app_raw(&db, &app_id)).await
    }

    async fn list_all(&self) -> anyhow::Result<Vec<StoredNamespace>> {
        let db = self.db.clone();
        batata_common::blocking::run_blocking(move || Self::list_all_raw(&db)).await
    }

    async fn update(&self, namespace: StoredNamespace) -> anyhow::Result<StoredNamespace> {
        let db = self.db.clone();
        batata_common::blocking::run_blocking(move || Self::update_raw(&db, namespace)).await
    }

    async fn delete(&self, id: i64) -> anyhow::Result<()> {
        let db = self.db.clone();
        batata_common::blocking::run_blocking(move || Self::delete_raw(&db, id)).await
    }
}
