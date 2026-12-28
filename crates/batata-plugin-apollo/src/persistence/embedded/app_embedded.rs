//! Embedded implementation of AppPersistence trait

use crate::bincode;
use std::sync::Arc;

use async_trait::async_trait;
use rocksdb::DB;

use batata_consistency::raft::state_machine::CF_APOLLO_APP;

use crate::persistence::shared::StoredApp;
use crate::persistence::traits::AppPersistence;

/// Embedded App persistence using RocksDB
pub struct AppEmbedded {
    db: Arc<DB>,
}

impl AppEmbedded {
    /// Create from RocksDB
    pub fn new(db: Arc<DB>) -> Self {
        Self { db }
    }

    /// Get column family handle
    fn cfh(db: &DB) -> anyhow::Result<&rocksdb::ColumnFamily> {
        db.cf_handle(CF_APOLLO_APP)
            .ok_or_else(|| anyhow::anyhow!("Column family '{}' not found", CF_APOLLO_APP))
    }

    /// Build key for app: "app:{app_id}"
    fn key(app_id: &str) -> String {
        format!("app:{}", app_id)
    }

    /// Writes a fully-formed `StoredApp` to RocksDB.
    ///
    /// Deterministic write path shared by the local `create`/`update` and the
    /// Raft apply phase. `StoredApp` has no numeric auto-increment id (it is
    /// keyed by `app_id`), so no `log_index` derivation is needed.
    pub fn write_raw(db: &DB, app: &StoredApp) -> anyhow::Result<StoredApp> {
        let cf = db
            .cf_handle(CF_APOLLO_APP)
            .ok_or_else(|| anyhow::anyhow!("CF {} not found", CF_APOLLO_APP))?;
        let key = Self::key(&app.app_id);
        let bytes = bincode::serialize(app)?;
        db.put_cf(cf, key.as_bytes(), &bytes)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
        Ok(app.clone())
    }

    /// Deletes an app by `app_id`. Deterministic counterpart to `write_raw`.
    pub fn delete_raw(db: &DB, app_id: &str) -> anyhow::Result<()> {
        let cf = db
            .cf_handle(CF_APOLLO_APP)
            .ok_or_else(|| anyhow::anyhow!("CF {} not found", CF_APOLLO_APP))?;
        let key = Self::key(app_id);
        db.delete_cf(cf, key.as_bytes())
            .map_err(|e| anyhow::anyhow!("RocksDB delete error: {}", e))?;
        Ok(())
    }

    /// Synchronous helpers run on the bounded blocking pool to avoid stalling
    /// Actix single-threaded HTTP workers on RocksDB I/O.
    fn get_raw(db: &DB, app_id: &str) -> anyhow::Result<Option<StoredApp>> {
        let cf = Self::cfh(db)?;
        let key = Self::key(app_id);
        match db.get_cf(cf, key.as_bytes())? {
            Some(data) => Ok(Some(bincode::deserialize(&data)?)),
            None => Ok(None),
        }
    }

    fn get_by_ids_raw(db: &DB, app_ids: &[String]) -> anyhow::Result<Vec<StoredApp>> {
        let cf = Self::cfh(db)?;
        let mut results = Vec::with_capacity(app_ids.len());
        for app_id in app_ids {
            let key = Self::key(app_id);
            if let Some(data) = db.get_cf(cf, key.as_bytes())? {
                let app: StoredApp = bincode::deserialize(&data)?;
                if !app.is_deleted {
                    results.push(app);
                }
            }
        }
        Ok(results)
    }

    fn list_raw(db: &DB) -> anyhow::Result<Vec<StoredApp>> {
        let cf = Self::cfh(db)?;
        let mut results = Vec::new();
        let prefix = "app:";
        let iter = db.prefix_iterator_cf(cf, prefix.as_bytes());
        for item in iter {
            let (key, value) =
                item.map_err(|e| anyhow::anyhow!("RocksDB iterator error: {}", e))?;
            if !String::from_utf8_lossy(&key).starts_with(prefix) {
                continue;
            }
            let app: StoredApp = bincode::deserialize(&value)?;
            if !app.is_deleted {
                results.push(app);
            }
        }
        Ok(results)
    }

    fn update_raw(db: &DB, app: StoredApp) -> anyhow::Result<StoredApp> {
        let cf = Self::cfh(db)?;
        let key = Self::key(&app.app_id);
        if db.get_cf(cf, key.as_bytes())?.is_none() {
            anyhow::bail!("App '{}' not found", app.app_id);
        }
        let bytes = bincode::serialize(&app)?;
        db.put_cf(cf, key.as_bytes(), &bytes)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
        Ok(app)
    }
}

#[async_trait]
impl AppPersistence for AppEmbedded {
    async fn create(&self, app: StoredApp) -> anyhow::Result<StoredApp> {
        let db = self.db.clone();
        batata_common::blocking::run_blocking(move || Self::write_raw(&db, &app)).await
    }

    async fn get(&self, app_id: &str) -> anyhow::Result<Option<StoredApp>> {
        let db = self.db.clone();
        let app_id = app_id.to_string();
        batata_common::blocking::run_blocking(move || Self::get_raw(&db, &app_id)).await
    }

    async fn get_by_ids(&self, app_ids: &[String]) -> anyhow::Result<Vec<StoredApp>> {
        let db = self.db.clone();
        let app_ids = app_ids.to_vec();
        batata_common::blocking::run_blocking(move || Self::get_by_ids_raw(&db, &app_ids)).await
    }

    async fn list(&self) -> anyhow::Result<Vec<StoredApp>> {
        let db = self.db.clone();
        batata_common::blocking::run_blocking(move || Self::list_raw(&db)).await
    }

    async fn update(&self, app: StoredApp) -> anyhow::Result<StoredApp> {
        let db = self.db.clone();
        batata_common::blocking::run_blocking(move || Self::update_raw(&db, app)).await
    }

    async fn delete(&self, app_id: &str) -> anyhow::Result<()> {
        let db = self.db.clone();
        let app_id = app_id.to_string();
        batata_common::blocking::run_blocking(move || Self::delete_raw(&db, &app_id)).await
    }
}
