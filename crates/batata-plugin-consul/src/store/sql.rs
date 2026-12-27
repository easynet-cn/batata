//! SQL-backed implementation of [`ConsulStore`].
//!
//! Used whenever the server runs with `ExternalDb` storage (standalone and
//! cluster). Every persistent Consul object is stored as a row in
//! `consul_state (cf, k, v)`: the exact JSON/bytes previously written to
//! RocksDB, so wire-visible indexes, base64 KV values and ACL payloads stay
//! byte-compatible.
//!
//! The store is async and shares the server's `DatabaseConnection` pool
//! directly (like Apollo). Compound read-modify-write operations run inside
//! one SQL transaction: they first acquire a transaction-scoped row lock on a
//! sentinel row, prefetch the relevant rows, run the same pure synchronous
//! planners used by RocksDB over that snapshot, and commit the resulting
//! writes atomically. The sentinel lock works on both MySQL and PostgreSQL and
//! is released automatically by the database on commit/rollback.

use std::collections::{HashMap, HashSet};

use sea_orm::{
    ConnectionTrait, DatabaseBackend, DatabaseConnection, DatabaseTransaction, Statement,
    TransactionTrait, Value,
};

use crate::constants::{CF_CONSUL_KV, CF_CONSUL_SESSIONS};
use crate::kv::{TxnOp, TxnResult};
use crate::raft::request::ConsulRaftResponse;
use crate::store::{
    ConsulRead, ConsulStore, SQL_MAX_KEY_BYTES, WriteOp, plan_delete_prefix,
    plan_kv_delete_conditional, plan_kv_put_conditional, prefix_upper_bound, resolve_standalone_cf,
};

/// Sentinel row used to serialize Consul KV/session transactions across
/// processes and connection pools.
const LOCK_CF: &str = "__consul_txn_lock__";
const LOCK_KEY: &[u8] = b"txn";

fn placeholder(backend: DatabaseBackend, index: usize) -> String {
    match backend {
        DatabaseBackend::Postgres => format!("${}", index),
        _ => "?".to_string(),
    }
}

fn validate_ops(ops: &[WriteOp]) -> Result<(), String> {
    for op in ops {
        let (cf, key) = match op {
            WriteOp::Put { cf, key, .. } => (*cf, key),
            WriteOp::Delete { cf, key } => (*cf, key),
        };
        resolve_standalone_cf(cf)?;
        if key.len() > SQL_MAX_KEY_BYTES {
            return Err(format!(
                "Consul key exceeds SQL limit: {} bytes (max {})",
                key.len(),
                SQL_MAX_KEY_BYTES
            ));
        }
    }
    Ok(())
}

fn needs_txn_lock(cf: &str) -> bool {
    cf == CF_CONSUL_KV || cf == CF_CONSUL_SESSIONS
}

async fn query_rows<C: ConnectionTrait>(
    conn: &C,
    backend: DatabaseBackend,
    sql: String,
    values: impl IntoIterator<Item = Value>,
) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
    let stmt = Statement::from_sql_and_values(backend, &sql, values);
    let rows = conn.query_all_raw(stmt).await.map_err(|e| e.to_string())?;
    rows.into_iter()
        .map(|row| {
            let key: Vec<u8> = row.try_get("", "k").map_err(|e| e.to_string())?;
            let value: Vec<u8> = row.try_get("", "v").map_err(|e| e.to_string())?;
            Ok((key, value))
        })
        .collect()
}

async fn load_key<C: ConnectionTrait>(
    conn: &C,
    backend: DatabaseBackend,
    cf: &'static str,
    key: &[u8],
) -> Result<Option<Vec<u8>>, String> {
    let sql = format!(
        "SELECT k, v FROM consul_state WHERE cf = {} AND k = {}",
        placeholder(backend, 1),
        placeholder(backend, 2)
    );
    let mut rows = query_rows(conn, backend, sql, [Value::from(cf), Value::from(key)]).await?;
    Ok(rows.pop().map(|(_, value)| value))
}

async fn load_prefix<C: ConnectionTrait>(
    conn: &C,
    backend: DatabaseBackend,
    cf: &'static str,
    prefix: &[u8],
) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
    let mut sql = format!(
        "SELECT k, v FROM consul_state WHERE cf = {} AND k >= {}",
        placeholder(backend, 1),
        placeholder(backend, 2)
    );
    let mut values = vec![Value::from(cf), Value::from(prefix)];
    if let Some(upper) = prefix_upper_bound(prefix) {
        sql.push_str(&format!(" AND k < {}", placeholder(backend, 3)));
        values.push(Value::from(upper));
    }
    sql.push_str(" ORDER BY k");
    query_rows(conn, backend, sql, values).await
}

/// In-memory snapshot of the rows a planner is allowed to read.
///
/// Every key and prefix must be prefetched inside the active SQL transaction;
/// unknown reads return an error instead of silently observing an absent key.
#[derive(Default)]
struct SqlSnapshot {
    rows: HashMap<(String, Vec<u8>), Vec<u8>>,
    known_keys: HashSet<(String, Vec<u8>)>,
    scanned_prefixes: HashSet<(String, Vec<u8>)>,
}

impl SqlSnapshot {
    fn new() -> Self {
        Self::default()
    }

    async fn prefetch_key<C: ConnectionTrait>(
        &mut self,
        conn: &C,
        backend: DatabaseBackend,
        cf: &'static str,
        key: &[u8],
    ) -> Result<(), String> {
        let ident = (cf.to_string(), key.to_vec());
        if self.known_keys.contains(&ident) {
            return Ok(());
        }
        self.known_keys.insert(ident.clone());
        if let Some(value) = load_key(conn, backend, cf, key).await? {
            self.rows.insert(ident, value);
        }
        Ok(())
    }

    async fn prefetch_prefix<C: ConnectionTrait>(
        &mut self,
        conn: &C,
        backend: DatabaseBackend,
        cf: &'static str,
        prefix: &[u8],
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        let ident = (cf.to_string(), prefix.to_vec());
        let rows = if self.scanned_prefixes.contains(&ident) {
            self.scan_prefix(cf, prefix)?
        } else {
            let rows = load_prefix(conn, backend, cf, prefix).await?;
            self.scanned_prefixes.insert(ident);
            for (key, value) in &rows {
                let key_ident = (cf.to_string(), key.clone());
                self.known_keys.insert(key_ident.clone());
                self.rows.insert(key_ident, value.clone());
            }
            rows
        };
        Ok(rows)
    }
}

impl ConsulRead for SqlSnapshot {
    fn read(&mut self, cf: &str, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        let ident = (cf.to_string(), key.to_vec());
        if !self.known_keys.contains(&ident) {
            return Err(format!(
                "SQL snapshot did not prefetch '{}' key '{}'",
                cf,
                String::from_utf8_lossy(key)
            ));
        }
        Ok(self.rows.get(&ident).cloned())
    }

    fn scan_prefix(&mut self, cf: &str, prefix: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        let ident = (cf.to_string(), prefix.to_vec());
        if !self.scanned_prefixes.contains(&ident) {
            return Err(format!(
                "SQL snapshot did not prefetch '{}' prefix '{}'",
                cf,
                String::from_utf8_lossy(prefix)
            ));
        }
        let mut rows: Vec<_> = self
            .rows
            .iter()
            .filter(|((row_cf, key), _)| row_cf == cf && key.starts_with(prefix))
            .map(|((_, key), value)| (key.clone(), value.clone()))
            .collect();
        rows.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(rows)
    }
}

/// SQL-backed Consul store over the server's shared [`DatabaseConnection`].
#[derive(Debug)]
pub struct SqlConsulStore {
    db: DatabaseConnection,
    backend: DatabaseBackend,
}

impl SqlConsulStore {
    /// Create the store over an existing connection pool and ensure the
    /// transaction sentinel row exists.
    pub async fn new(db: DatabaseConnection) -> Result<Self, String> {
        let backend = db.get_database_backend();
        match backend {
            DatabaseBackend::MySql | DatabaseBackend::Postgres => {}
            other => {
                return Err(format!(
                    "Consul SQL store does not support database backend {:?}",
                    other
                ));
            }
        }
        let store = Self { db, backend };
        store.ensure_lock_row().await?;
        Ok(store)
    }

    async fn ensure_lock_row(&self) -> Result<(), String> {
        let sql = match self.backend {
            DatabaseBackend::MySql => {
                "INSERT INTO consul_state (cf, k, v) VALUES (?, ?, ?) \
                 ON DUPLICATE KEY UPDATE cf = cf"
            }
            DatabaseBackend::Postgres => {
                "INSERT INTO consul_state (cf, k, v) VALUES ($1, $2, $3) \
                 ON CONFLICT (cf, k) DO NOTHING"
            }
            _ => {
                "INSERT INTO consul_state (cf, k, v) VALUES (?, ?, ?) \
                 ON CONFLICT (cf, k) DO NOTHING"
            }
        };
        let stmt = Statement::from_sql_and_values(
            self.backend,
            sql,
            [
                Value::from(LOCK_CF),
                Value::from(LOCK_KEY),
                Value::from(&b"1"[..]),
            ],
        );
        self.db.execute_raw(stmt).await.map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Acquire the transaction-scoped sentinel row lock.
    async fn lock_txn(&self, txn: &DatabaseTransaction) -> Result<(), String> {
        let sql = format!(
            "SELECT k FROM consul_state WHERE cf = {} AND k = {} FOR UPDATE",
            placeholder(self.backend, 1),
            placeholder(self.backend, 2)
        );
        let stmt = Statement::from_sql_and_values(
            self.backend,
            &sql,
            [Value::from(LOCK_CF), Value::from(LOCK_KEY)],
        );
        txn.query_one_raw(stmt).await.map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Execute [`WriteOp`]s on a transaction without committing it.
    async fn write_ops_txn(
        &self,
        txn: &DatabaseTransaction,
        ops: &[WriteOp],
    ) -> Result<(), String> {
        validate_ops(ops)?;
        for op in ops {
            match op {
                WriteOp::Put { cf, key, value } => {
                    let sql = match self.backend {
                        DatabaseBackend::MySql => {
                            "INSERT INTO consul_state (cf, k, v) VALUES (?, ?, ?) \
                             ON DUPLICATE KEY UPDATE v = VALUES(v)"
                        }
                        DatabaseBackend::Postgres => {
                            "INSERT INTO consul_state (cf, k, v) VALUES ($1, $2, $3) \
                             ON CONFLICT (cf, k) DO UPDATE SET v = EXCLUDED.v"
                        }
                        _ => {
                            "INSERT INTO consul_state (cf, k, v) VALUES (?, ?, ?) \
                             ON CONFLICT (cf, k) DO UPDATE SET v = excluded.v"
                        }
                    };
                    let stmt = Statement::from_sql_and_values(
                        self.backend,
                        sql,
                        [
                            Value::from(*cf),
                            Value::from(key.as_slice()),
                            Value::from(value.as_slice()),
                        ],
                    );
                    txn.execute_raw(stmt).await.map_err(|e| e.to_string())?;
                }
                WriteOp::Delete { cf, key } => {
                    let sql = format!(
                        "DELETE FROM consul_state WHERE cf = {} AND k = {}",
                        placeholder(self.backend, 1),
                        placeholder(self.backend, 2)
                    );
                    let stmt = Statement::from_sql_and_values(
                        self.backend,
                        &sql,
                        [Value::from(*cf), Value::from(key.as_slice())],
                    );
                    txn.execute_raw(stmt).await.map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(())
    }
}

impl Clone for SqlConsulStore {
    fn clone(&self) -> Self {
        Self {
            db: self.db.clone(),
            backend: self.backend,
        }
    }
}

/// Spawn a task that drains index writes onto the shared SQL pool.
pub fn spawn_index_sink(store: SqlConsulStore) -> crate::store::IndexSink {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<WriteOp>();
    tokio::spawn(async move {
        while let Some(op) = rx.recv().await {
            if let Err(e) = store.write_batch(vec![op]).await {
                tracing::error!(error = %e, "failed to persist Consul index to SQL");
            }
        }
    });
    crate::store::IndexSink::Sql(tx)
}

#[async_trait::async_trait]
impl ConsulStore for SqlConsulStore {
    fn index_sink(&self) -> Option<crate::store::IndexSink> {
        Some(spawn_index_sink(self.clone()))
    }

    async fn get(&self, cf: &str, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        let cf = resolve_standalone_cf(cf)?;
        load_key(&self.db, self.backend, cf, key).await
    }

    async fn put(&self, cf: &str, key: &[u8], value: &[u8]) -> Result<(), String> {
        let cf = resolve_standalone_cf(cf)?;
        if key.len() > SQL_MAX_KEY_BYTES {
            return Err(format!(
                "Consul key exceeds SQL limit: {} bytes (max {})",
                key.len(),
                SQL_MAX_KEY_BYTES
            ));
        }
        let txn = self.db.begin().await.map_err(|e| e.to_string())?;
        if needs_txn_lock(cf) {
            self.lock_txn(&txn).await?;
        }
        self.write_ops_txn(&txn, &[WriteOp::put(cf, key.to_vec(), value.to_vec())])
            .await?;
        txn.commit().await.map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn delete(&self, cf: &str, key: &[u8]) -> Result<bool, String> {
        let cf = resolve_standalone_cf(cf)?;
        if key.len() > SQL_MAX_KEY_BYTES {
            return Err(format!(
                "Consul key exceeds SQL limit: {} bytes (max {})",
                key.len(),
                SQL_MAX_KEY_BYTES
            ));
        }
        let txn = self.db.begin().await.map_err(|e| e.to_string())?;
        if needs_txn_lock(cf) {
            self.lock_txn(&txn).await?;
        }
        let existed = load_key(&txn, self.backend, cf, key).await?.is_some();
        self.write_ops_txn(&txn, &[WriteOp::delete(cf, key.to_vec())])
            .await?;
        txn.commit().await.map_err(|e| e.to_string())?;
        Ok(existed)
    }

    async fn scan(&self, cf: &str, prefix: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        let cf = resolve_standalone_cf(cf)?;
        load_prefix(&self.db, self.backend, cf, prefix).await
    }

    async fn write_batch(&self, ops: Vec<WriteOp>) -> Result<(), String> {
        if ops.is_empty() {
            return Ok(());
        }
        validate_ops(&ops)?;
        let txn = self.db.begin().await.map_err(|e| e.to_string())?;
        if ops.iter().any(|op| match op {
            WriteOp::Put { cf, .. } | WriteOp::Delete { cf, .. } => needs_txn_lock(cf),
        }) {
            self.lock_txn(&txn).await?;
        }
        self.write_ops_txn(&txn, &ops).await?;
        txn.commit().await.map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn kv_transaction(&self, ops: &[TxnOp], index: u64) -> Result<TxnResult, String> {
        let txn = self.db.begin().await.map_err(|e| e.to_string())?;
        self.lock_txn(&txn).await?;
        let mut snapshot = SqlSnapshot::new();
        for op in ops {
            let Some(kv) = op.kv.as_ref() else {
                continue;
            };
            if kv.key.len() > SQL_MAX_KEY_BYTES {
                return Err(format!(
                    "Consul key exceeds SQL limit: {} bytes (max {})",
                    kv.key.len(),
                    SQL_MAX_KEY_BYTES
                ));
            }
            match kv.verb.as_str() {
                "get-tree" | "delete-tree" => {
                    snapshot
                        .prefetch_prefix(&txn, self.backend, CF_CONSUL_KV, kv.key.as_bytes())
                        .await?;
                }
                "lock" => {
                    if let Some(session) = kv.session.as_deref().filter(|s| !s.is_empty()) {
                        snapshot
                            .prefetch_key(
                                &txn,
                                self.backend,
                                CF_CONSUL_SESSIONS,
                                session.as_bytes(),
                            )
                            .await?;
                    }
                    snapshot
                        .prefetch_key(&txn, self.backend, CF_CONSUL_KV, kv.key.as_bytes())
                        .await?;
                }
                _ => {
                    snapshot
                        .prefetch_key(&txn, self.backend, CF_CONSUL_KV, kv.key.as_bytes())
                        .await?;
                }
            }
        }
        let (result, writes) = crate::kv::plan_kv_transaction(&mut snapshot, ops, index)?;
        if result.errors.is_none() && !writes.is_empty() {
            self.write_ops_txn(&txn, &writes).await?;
        }
        txn.commit().await.map_err(|e| e.to_string())?;
        Ok(result)
    }

    async fn kv_put_conditional(
        &self,
        key: &str,
        expected_modify: Option<u64>,
        stored_json: &[u8],
        session_index: Option<(&str, bool)>,
    ) -> Result<bool, String> {
        if key.len() > SQL_MAX_KEY_BYTES {
            return Err(format!(
                "Consul key exceeds SQL limit: {} bytes (max {})",
                key.len(),
                SQL_MAX_KEY_BYTES
            ));
        }
        let txn = self.db.begin().await.map_err(|e| e.to_string())?;
        self.lock_txn(&txn).await?;
        let mut snapshot = SqlSnapshot::new();
        snapshot
            .prefetch_key(&txn, self.backend, CF_CONSUL_KV, key.as_bytes())
            .await?;
        let Some(ops) = plan_kv_put_conditional(
            &mut snapshot,
            key,
            expected_modify,
            stored_json,
            session_index,
        )?
        else {
            txn.commit().await.map_err(|e| e.to_string())?;
            return Ok(false);
        };
        self.write_ops_txn(&txn, &ops).await?;
        txn.commit().await.map_err(|e| e.to_string())?;
        Ok(true)
    }

    async fn kv_delete_conditional(
        &self,
        key: &str,
        expected_modify: u64,
        session_index: Option<&str>,
    ) -> Result<bool, String> {
        let txn = self.db.begin().await.map_err(|e| e.to_string())?;
        self.lock_txn(&txn).await?;
        let mut snapshot = SqlSnapshot::new();
        snapshot
            .prefetch_key(&txn, self.backend, CF_CONSUL_KV, key.as_bytes())
            .await?;
        let Some(ops) =
            plan_kv_delete_conditional(&mut snapshot, key, expected_modify, session_index)?
        else {
            txn.commit().await.map_err(|e| e.to_string())?;
            return Ok(false);
        };
        self.write_ops_txn(&txn, &ops).await?;
        txn.commit().await.map_err(|e| e.to_string())?;
        Ok(true)
    }

    async fn kv_delete_prefix(&self, prefix: &str) -> Result<u32, String> {
        let txn = self.db.begin().await.map_err(|e| e.to_string())?;
        self.lock_txn(&txn).await?;
        let mut snapshot = SqlSnapshot::new();
        let rows = snapshot
            .prefetch_prefix(&txn, self.backend, CF_CONSUL_KV, prefix.as_bytes())
            .await?;
        let (ops, count) = plan_delete_prefix(rows);
        if !ops.is_empty() {
            self.write_ops_txn(&txn, &ops).await?;
        }
        txn.commit().await.map_err(|e| e.to_string())?;
        Ok(count)
    }

    async fn session_destroy(
        &self,
        session_id: &str,
        log_index: u64,
    ) -> Result<ConsulRaftResponse, String> {
        let txn = self.db.begin().await.map_err(|e| e.to_string())?;
        self.lock_txn(&txn).await?;
        let mut snapshot = SqlSnapshot::new();
        snapshot
            .prefetch_key(
                &txn,
                self.backend,
                CF_CONSUL_SESSIONS,
                session_id.as_bytes(),
            )
            .await?;
        let idx_prefix = format!("kidx:{}:", session_id);
        let idx_rows = snapshot
            .prefetch_prefix(
                &txn,
                self.backend,
                CF_CONSUL_SESSIONS,
                idx_prefix.as_bytes(),
            )
            .await?;
        for (idx_key, _) in idx_rows {
            let idx_str = String::from_utf8_lossy(&idx_key);
            if let Some(kv_key) = idx_str.strip_prefix(&idx_prefix) {
                snapshot
                    .prefetch_key(&txn, self.backend, CF_CONSUL_KV, kv_key.as_bytes())
                    .await?;
            }
        }
        let plan =
            crate::raft::plugin_handler::plan_session_destroy(&mut snapshot, session_id, log_index);
        if plan.response.success && !plan.ops.is_empty() {
            self.write_ops_txn(&txn, &plan.ops).await?;
        }
        txn.commit().await.map_err(|e| e.to_string())?;
        Ok(plan.response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_key_and_ops_whitelist() {
        assert!(resolve_standalone_cf(CF_CONSUL_KV).is_ok());
        assert!(resolve_standalone_cf(CF_CONSUL_SESSIONS).is_ok());
        assert!(resolve_standalone_cf("consul_catalog").is_err());
        assert!(validate_ops(&[WriteOp::put(CF_CONSUL_KV, vec![0u8; 2049], b"v")]).is_err());
        assert!(validate_ops(&[WriteOp::put(CF_CONSUL_KV, vec![0u8; 2048], b"v")]).is_ok());
    }

    #[test]
    fn sql_snapshot_rejects_unprefetched_reads() {
        let mut snapshot = SqlSnapshot::new();
        assert!(snapshot.read(CF_CONSUL_KV, b"missing").is_err());
        assert!(snapshot.scan_prefix(CF_CONSUL_KV, b"").is_err());
    }
}
