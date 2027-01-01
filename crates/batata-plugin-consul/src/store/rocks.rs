//! RocksDB implementation of [`ConsulStore`].
//!
//! Used by embedded standalone mode (sharing the core RocksDB instance) and by
//! every cluster path (where the core Raft state machine owns the CFs).

use std::sync::{Arc, Mutex, MutexGuard};

use rocksdb::DB;

use crate::kv::{TxnOp, TxnResult};
use crate::raft::request::ConsulRaftResponse;
use crate::store::{
    ConsulRead, ConsulStore, WriteOp, plan_delete_prefix, plan_kv_delete_conditional,
    plan_kv_put_conditional,
};

/// Number of key shards used to serialize single-key read-modify-write plans.
const KEY_SHARD_COUNT: usize = 64;

/// Serialization state for compound read-modify-write operations.
///
/// RocksDB `WriteBatch` is atomic, but the validation read that decides what
/// to write is not. Single-key plans take only the shard owning that key's
/// bytes (including the derived `kidx:<session>:<key>` session index), so
/// unrelated keys proceed concurrently. Prefix scans and multi-key
/// transactions take `broad`, which excludes all shards. No operation ever
/// holds `broad` and a shard at the same time.
#[derive(Debug)]
struct TxnLocks {
    broad: Mutex<()>,
    shards: Vec<Mutex<()>>,
}

impl TxnLocks {
    fn new() -> Self {
        Self {
            broad: Mutex::new(()),
            shards: (0..KEY_SHARD_COUNT).map(|_| Mutex::new(())).collect(),
        }
    }

    fn lock_broad(&self) -> MutexGuard<'_, ()> {
        self.broad.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn shard_index(key: &str) -> usize {
        // Deterministic FNV-1a over key bytes; the session index key is
        // derived from the same key so it always hashes to the same shard.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in key.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
        (hash as usize) % KEY_SHARD_COUNT
    }

    fn lock_shard(&self, key: &str) -> MutexGuard<'_, ()> {
        self.shards[Self::shard_index(key)]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    fn shard_is_locked(&self, key: &str) -> bool {
        self.shards[Self::shard_index(key)].try_lock().is_err()
    }
}

/// Returns the single key touched by a `/v1/txn` batch when every verb is
/// confined to that key; `None` requires the broad lock.
fn single_key_txn(ops: &[TxnOp]) -> Option<&str> {
    let mut key: Option<&str> = None;
    for op in ops {
        let kv = op.kv.as_ref()?;
        match kv.verb.to_ascii_lowercase().as_str() {
            "get" | "get-or-empty" | "set" | "cas" | "delete" | "delete-cas" | "check-index"
            | "check-not-exists" | "check-session" | "lock" | "unlock" => {}
            // get-tree / delete-tree / unknown verbs can touch arbitrary keys.
            _ => return None,
        }
        match key {
            None => key = Some(&kv.key),
            Some(expected) if expected == kv.key => {}
            Some(_) => return None,
        }
    }
    key
}

/// Run synchronous RocksDB I/O on the blocking pool, away from tokio workers.
async fn run_blocking<F, T>(f: F) -> Result<T, String>
where
    F: FnOnce() -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("blocking RocksDB task failed: {e}"))?
}

/// RocksDB-backed store over a shared [`DB`].
#[derive(Debug)]
pub struct RocksStore {
    db: Arc<DB>,
    /// Serializes compound read-modify-write operations inside this process.
    locks: Arc<TxnLocks>,
}

impl RocksStore {
    /// Wrap an existing RocksDB handle.
    pub fn new(db: Arc<DB>) -> Self {
        Self {
            db,
            locks: Arc::new(TxnLocks::new()),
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
        let db = self.db.clone();
        let cf = cf.to_string();
        let key = key.to_vec();
        run_blocking(move || {
            let Some(handle) = db.cf_handle(&cf) else {
                return Err(format!("column family '{}' is missing", cf));
            };
            db.get_cf(handle, &key)
                .map_err(|e| format!("failed to read '{}': {}", cf, e))
        })
        .await
    }

    async fn put(&self, cf: &str, key: &[u8], value: &[u8]) -> Result<(), String> {
        let db = self.db.clone();
        let cf = cf.to_string();
        let key = key.to_vec();
        let value = value.to_vec();
        run_blocking(move || {
            let Some(handle) = db.cf_handle(&cf) else {
                return Err(format!("column family '{}' is missing", cf));
            };
            db.put_cf(handle, &key, &value)
                .map_err(|e| format!("failed to write '{}': {}", cf, e))
        })
        .await
    }

    async fn delete(&self, cf: &str, key: &[u8]) -> Result<bool, String> {
        let db = self.db.clone();
        let cf = cf.to_string();
        let key = key.to_vec();
        run_blocking(move || {
            let Some(handle) = db.cf_handle(&cf) else {
                return Err(format!("column family '{}' is missing", cf));
            };
            let existed = db
                .get_cf(handle, &key)
                .map_err(|e| format!("failed to read '{}': {}", cf, e))?
                .is_some();
            db.delete_cf(handle, &key)
                .map_err(|e| format!("failed to delete '{}': {}", cf, e))?;
            Ok(existed)
        })
        .await
    }

    async fn scan(&self, cf: &str, prefix: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        let db = self.db.clone();
        let cf = cf.to_string();
        let prefix = prefix.to_vec();
        run_blocking(move || RocksReader::new(&db).scan_prefix(&cf, &prefix)).await
    }

    async fn write_batch(&self, ops: Vec<WriteOp>) -> Result<(), String> {
        let db = self.db.clone();
        run_blocking(move || apply_ops_to_db(&db, ops)).await
    }

    async fn kv_transaction(&self, ops: &[TxnOp], index: u64) -> Result<TxnResult, String> {
        let db = self.db.clone();
        let locks = self.locks.clone();
        let ops = ops.to_vec();
        run_blocking(move || {
            let _guard = match single_key_txn(&ops) {
                Some(key) => locks.lock_shard(key),
                None => locks.lock_broad(),
            };
            let mut reader = RocksReader::new(&db);
            let (result, writes) = crate::kv::plan_kv_transaction(&mut reader, &ops, index)?;
            if result.errors.is_none() {
                apply_ops_to_db(&db, writes)?;
            }
            Ok(result)
        })
        .await
    }

    async fn kv_put_conditional(
        &self,
        key: &str,
        expected_modify: Option<u64>,
        stored_json: &[u8],
        session_index: Option<(&str, bool)>,
    ) -> Result<bool, String> {
        let db = self.db.clone();
        let locks = self.locks.clone();
        let key = key.to_string();
        let stored_json = stored_json.to_vec();
        let session_index = session_index.map(|(session, add)| (session.to_string(), add));
        run_blocking(move || {
            let _guard = locks.lock_shard(&key);
            let mut reader = RocksReader::new(&db);
            let Some(ops) = plan_kv_put_conditional(
                &mut reader,
                &key,
                expected_modify,
                &stored_json,
                session_index.as_ref().map(|(s, add)| (s.as_str(), *add)),
            )?
            else {
                return Ok(false);
            };
            apply_ops_to_db(&db, ops)?;
            Ok(true)
        })
        .await
    }

    async fn kv_delete_conditional(
        &self,
        key: &str,
        expected_modify: u64,
        session_index: Option<&str>,
    ) -> Result<bool, String> {
        let db = self.db.clone();
        let locks = self.locks.clone();
        let key = key.to_string();
        let session_index = session_index.map(str::to_string);
        run_blocking(move || {
            let _guard = locks.lock_shard(&key);
            let mut reader = RocksReader::new(&db);
            let Some(ops) = plan_kv_delete_conditional(
                &mut reader,
                &key,
                expected_modify,
                session_index.as_deref(),
            )?
            else {
                return Ok(false);
            };
            apply_ops_to_db(&db, ops)?;
            Ok(true)
        })
        .await
    }

    async fn kv_delete_prefix(&self, prefix: &str) -> Result<u32, String> {
        let db = self.db.clone();
        let locks = self.locks.clone();
        let prefix = prefix.to_string();
        run_blocking(move || {
            let _guard = locks.lock_broad();
            let rows = RocksReader::new(&db)
                .scan_prefix(crate::constants::CF_CONSUL_KV, prefix.as_bytes())?;
            let (ops, count) = plan_delete_prefix(rows);
            if !ops.is_empty() {
                apply_ops_to_db(&db, ops)?;
            }
            Ok(count)
        })
        .await
    }

    async fn session_destroy(
        &self,
        session_id: &str,
        log_index: u64,
    ) -> Result<ConsulRaftResponse, String> {
        let db = self.db.clone();
        let locks = self.locks.clone();
        let session_id = session_id.to_string();
        run_blocking(move || {
            let _guard = locks.lock_broad();
            let mut reader = RocksReader::new(&db);
            let plan = crate::raft::plugin_handler::plan_session_destroy(
                &mut reader,
                &session_id,
                log_index,
            );
            if plan.response.success {
                apply_ops_to_db(&db, plan.ops)?;
            }
            Ok(plan.response)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::CF_CONSUL_KV;
    use std::time::Duration;

    fn test_store() -> (RocksStore, Arc<tempfile::TempDir>) {
        let (db, dir) = crate::kv::open_temp_consul_db();
        (RocksStore::new(db), dir)
    }

    fn stored_json(modify_index: u64) -> Vec<u8> {
        serde_json::json!({ "pair": { "Key": "k", "ModifyIndex": modify_index } })
            .to_string()
            .into_bytes()
    }

    #[tokio::test]
    async fn test_conditional_puts_use_key_shards_not_one_global_lock() {
        let (store, _dir) = test_store();

        // Hold shard A on a dedicated std thread (no guard across `.await`)
        // while a conditional put on B must still complete.
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let locks = store.locks.clone();
        let holder = std::thread::spawn(move || {
            let _guard = locks.lock_shard("a");
            let _ = release_rx.recv();
        });
        for _ in 0..200 {
            if store.locks.shard_is_locked("a") {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(store.locks.shard_is_locked("a"));

        let store_b = RocksStore {
            db: store.db.clone(),
            locks: store.locks.clone(),
        };
        let put_b = tokio::time::timeout(
            Duration::from_millis(1000),
            store_b.kv_put_conditional("b", None, &stored_json(1), None),
        )
        .await
        .expect("distinct key must not be blocked by another key's shard");
        assert!(put_b.unwrap());

        // The same shard must remain serialized until the guard is released.
        let store_a = RocksStore {
            db: store.db.clone(),
            locks: store.locks.clone(),
        };
        let mut put_a = tokio::spawn(async move {
            store_a
                .kv_put_conditional("a", None, &stored_json(1), None)
                .await
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut put_a)
                .await
                .is_err(),
            "same shard must stay serialized"
        );
        release_tx.send(()).unwrap();
        holder.join().unwrap();

        let put_a = tokio::time::timeout(Duration::from_millis(1000), put_a)
            .await
            .expect("same-shard put must finish after guard drop")
            .unwrap();
        assert!(put_a.unwrap());
        let cf = store.db.cf_handle(CF_CONSUL_KV).unwrap();
        assert!(store.db.get_cf(cf, b"a").unwrap().is_some());
        assert!(store.db.get_cf(cf, b"b").unwrap().is_some());
    }

    #[test]
    fn test_single_key_txn_detects_cross_key_and_tree_verbs() {
        use crate::kv::KVTxnOp;

        let op = |verb: &str, key: &str| TxnOp {
            kv: Some(KVTxnOp {
                verb: verb.into(),
                key: key.into(),
                value: None,
                flags: None,
                index: None,
                session: None,
            }),
            ..Default::default()
        };
        assert_eq!(single_key_txn(&[op("set", "k"), op("cas", "k")]), Some("k"));
        assert_eq!(single_key_txn(&[op("set", "k"), op("get", "other")]), None);
        assert_eq!(single_key_txn(&[op("delete-tree", "k")]), None);
    }
}
