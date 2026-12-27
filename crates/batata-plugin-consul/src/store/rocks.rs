//! RocksDB implementation of [`ConsulStore`].
//!
//! Used by embedded standalone mode (sharing the core RocksDB instance) and by
//! every cluster path (where the core Raft state machine owns the CFs).

use std::sync::{Arc, Mutex};

use rocksdb::DB;

use crate::kv::{TxnOp, TxnResult};
use crate::raft::request::ConsulRaftResponse;
use crate::store::{
    ConsulRead, ConsulStore, WriteOp, plan_delete_prefix, plan_kv_delete_conditional,
    plan_kv_put_conditional,
};

/// RocksDB-backed store over a shared [`DB`].
#[derive(Debug)]
pub struct RocksStore {
    db: Arc<DB>,
    /// Serializes compound read-modify-write operations inside this process.
    ///
    /// RocksDB `WriteBatch` is atomic, but the validation read that decides
    /// what to write is not. Going through one lock makes standalone semantics
    /// match the SQL backend's serialized transactions.
    txn_lock: Mutex<()>,
}

impl RocksStore {
    /// Wrap an existing RocksDB handle.
    pub fn new(db: Arc<DB>) -> Self {
        Self {
            db,
            txn_lock: Mutex::new(()),
        }
    }

    /// Borrow the underlying database handle.
    pub fn db(&self) -> &Arc<DB> {
        &self.db
    }

    /// Synchronous single-key write for sync callers (index persistence on
    /// the Raft apply path). RocksDB's API is already synchronous.
    pub fn put_sync(&self, cf: &'static str, key: &[u8], value: &[u8]) -> Result<(), String> {
        let Some(handle) = self.db.cf_handle(cf) else {
            return Err(format!("column family '{}' is missing", cf));
        };
        self.db
            .put_cf(handle, key, value)
            .map_err(|e| format!("failed to write '{}': {}", cf, e))
    }
}

/// Read-only adapter over a borrowed [`DB`] for pure planners.
pub struct RocksReader<'a> {
    db: &'a DB,
}

impl<'a> RocksReader<'a> {
    /// Wrap a borrowed database handle.
    pub fn new(db: &'a DB) -> Self {
        Self { db }
    }
}

impl ConsulRead for RocksReader<'_> {
    fn read(&mut self, cf: &str, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        let Some(handle) = self.db.cf_handle(cf) else {
            return Err(format!("column family '{}' is missing", cf));
        };
        self.db
            .get_cf(handle, key)
            .map_err(|e| format!("failed to read '{}': {}", cf, e))
    }

    fn scan_prefix(&mut self, cf: &str, prefix: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        let Some(handle) = self.db.cf_handle(cf) else {
            return Err(format!("column family '{}' is missing", cf));
        };
        let mode = if prefix.is_empty() {
            rocksdb::IteratorMode::Start
        } else {
            rocksdb::IteratorMode::From(prefix, rocksdb::Direction::Forward)
        };
        let mut rows = Vec::new();
        for item in self.db.iterator_cf(handle, mode) {
            let (key, value) = item.map_err(|e| format!("failed to scan '{}': {}", cf, e))?;
            if !prefix.is_empty() && !key.starts_with(prefix) {
                break;
            }
            rows.push((key.to_vec(), value.to_vec()));
        }
        Ok(rows)
    }
}

/// Apply a list of [`WriteOp`]s to a borrowed database in one `WriteBatch`.
pub(crate) fn apply_ops_to_db(db: &DB, ops: Vec<WriteOp>) -> Result<(), String> {
    if ops.is_empty() {
        return Ok(());
    }
    let mut batch = rocksdb::WriteBatch::default();
    for op in ops {
        match op {
            WriteOp::Put { cf, key, value } => {
                let Some(handle) = db.cf_handle(cf) else {
                    return Err(format!("column family '{}' is missing", cf));
                };
                batch.put_cf(handle, key, value);
            }
            WriteOp::Delete { cf, key } => {
                let Some(handle) = db.cf_handle(cf) else {
                    return Err(format!("column family '{}' is missing", cf));
                };
                batch.delete_cf(handle, key);
            }
        }
    }
    db.write(batch).map_err(|e| e.to_string())
}

#[async_trait::async_trait]
impl ConsulStore for RocksStore {
    fn index_sink(&self) -> Option<crate::store::IndexSink> {
        Some(crate::store::IndexSink::Rocks(Arc::new(RocksStore::new(
            self.db.clone(),
        ))))
    }

    async fn get(&self, cf: &str, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        let Some(handle) = self.db.cf_handle(cf) else {
            return Err(format!("column family '{}' is missing", cf));
        };
        self.db
            .get_cf(handle, key)
            .map_err(|e| format!("failed to read '{}': {}", cf, e))
    }

    async fn put(&self, cf: &str, key: &[u8], value: &[u8]) -> Result<(), String> {
        let Some(handle) = self.db.cf_handle(cf) else {
            return Err(format!("column family '{}' is missing", cf));
        };
        self.db
            .put_cf(handle, key, value)
            .map_err(|e| format!("failed to write '{}': {}", cf, e))
    }

    async fn delete(&self, cf: &str, key: &[u8]) -> Result<bool, String> {
        let Some(handle) = self.db.cf_handle(cf) else {
            return Err(format!("column family '{}' is missing", cf));
        };
        let existed = self
            .db
            .get_cf(handle, key)
            .map_err(|e| format!("failed to read '{}': {}", cf, e))?
            .is_some();
        self.db
            .delete_cf(handle, key)
            .map_err(|e| format!("failed to delete '{}': {}", cf, e))?;
        Ok(existed)
    }

    async fn scan(&self, cf: &str, prefix: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        RocksReader::new(&self.db).scan_prefix(cf, prefix)
    }

    async fn write_batch(&self, ops: Vec<WriteOp>) -> Result<(), String> {
        apply_ops_to_db(&self.db, ops)
    }

    async fn kv_transaction(&self, ops: &[TxnOp], index: u64) -> Result<TxnResult, String> {
        let _guard = self.txn_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut reader = RocksReader::new(&self.db);
        let (result, writes) = crate::kv::plan_kv_transaction(&mut reader, ops, index)?;
        if result.errors.is_none() {
            apply_ops_to_db(&self.db, writes)?;
        }
        Ok(result)
    }

    async fn kv_put_conditional(
        &self,
        key: &str,
        expected_modify: Option<u64>,
        stored_json: &[u8],
        session_index: Option<(&str, bool)>,
    ) -> Result<bool, String> {
        let _guard = self.txn_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut reader = RocksReader::new(&self.db);
        let Some(ops) = plan_kv_put_conditional(
            &mut reader,
            key,
            expected_modify,
            stored_json,
            session_index,
        )?
        else {
            return Ok(false);
        };
        apply_ops_to_db(&self.db, ops)?;
        Ok(true)
    }

    async fn kv_delete_conditional(
        &self,
        key: &str,
        expected_modify: u64,
        session_index: Option<&str>,
    ) -> Result<bool, String> {
        let _guard = self.txn_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut reader = RocksReader::new(&self.db);
        let Some(ops) =
            plan_kv_delete_conditional(&mut reader, key, expected_modify, session_index)?
        else {
            return Ok(false);
        };
        apply_ops_to_db(&self.db, ops)?;
        Ok(true)
    }

    async fn kv_delete_prefix(&self, prefix: &str) -> Result<u32, String> {
        let _guard = self.txn_lock.lock().unwrap_or_else(|e| e.into_inner());
        let rows = RocksReader::new(&self.db)
            .scan_prefix(crate::constants::CF_CONSUL_KV, prefix.as_bytes())?;
        let (ops, count) = plan_delete_prefix(rows);
        if !ops.is_empty() {
            apply_ops_to_db(&self.db, ops)?;
        }
        Ok(count)
    }

    async fn session_destroy(
        &self,
        session_id: &str,
        log_index: u64,
    ) -> Result<ConsulRaftResponse, String> {
        let _guard = self.txn_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut reader = RocksReader::new(&self.db);
        let plan =
            crate::raft::plugin_handler::plan_session_destroy(&mut reader, session_id, log_index);
        if plan.response.success {
            apply_ops_to_db(&self.db, plan.ops)?;
        }
        Ok(plan.response)
    }
}
