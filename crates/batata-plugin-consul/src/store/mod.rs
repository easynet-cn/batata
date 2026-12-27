//! Storage abstraction for Consul persistent state.
//!
//! Consul keeps a small set of column families (`consul_kv`, `consul_sessions`,
//! `consul_acl`, `consul_indexes`). With the storage abstraction the same
//! byte-level operations are served either by RocksDB (embedded standalone and
//! the cluster Raft state machine) or by the shared external database
//! (`ExternalDb` standalone and cluster).
//!
//! The store API is async so the SQL backend shares the server's
//! `DatabaseConnection` pool directly (like Apollo). Pure read planners remain
//! synchronous over [`ConsulRead`]: RocksDB and Raft apply use them directly,
//! while the SQL backend prefetches the relevant rows inside one transaction
//! and runs the exact same planners over that snapshot.

/// RocksDB backend.
pub mod rocks;
/// SQL backend.
pub mod sql;

use async_trait::async_trait;
use std::sync::Arc;

use crate::kv::{TxnOp, TxnResult};
use crate::raft::request::ConsulRaftResponse;

/// Column families that live in the shared external database.
pub const DB_BACKED_COLUMN_FAMILIES: &[&str] = &[
    crate::constants::CF_CONSUL_INDEXES,
    crate::constants::CF_CONSUL_KV,
    crate::constants::CF_CONSUL_SESSIONS,
    crate::constants::CF_CONSUL_ACL,
];

/// Maximum raw key length accepted by the SQL backend.
pub const SQL_MAX_KEY_BYTES: usize = 2048;

/// A single mutation in an atomic [`ConsulStore::write_batch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteOp {
    /// Insert or replace `key` under `cf`.
    Put {
        /// Column family name.
        cf: &'static str,
        /// Raw key bytes.
        key: Vec<u8>,
        /// Raw value bytes.
        value: Vec<u8>,
    },
    /// Remove `key` from `cf`.
    Delete {
        /// Column family name.
        cf: &'static str,
        /// Raw key bytes.
        key: Vec<u8>,
    },
}

impl WriteOp {
    /// Build a put operation.
    pub fn put(cf: &'static str, key: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Self {
        Self::Put {
            cf,
            key: key.into(),
            value: value.into(),
        }
    }

    /// Build a delete operation.
    pub fn delete(cf: &'static str, key: impl Into<Vec<u8>>) -> Self {
        Self::Delete {
            cf,
            key: key.into(),
        }
    }
}

/// Read-only view used by pure planners (KV transaction, session destroy).
///
/// Planners never write; they return a list of [`WriteOp`]s the caller commits
/// atomically. This keeps one planner shared by RocksDB (direct reads) and SQL
/// (reads preloaded inside the database transaction).
pub trait ConsulRead {
    /// Read one raw value.
    fn read(&mut self, cf: &str, key: &[u8]) -> Result<Option<Vec<u8>>, String>;

    /// Read every entry whose key starts with `prefix`, ascending by raw key
    /// bytes.
    fn scan_prefix(&mut self, cf: &str, prefix: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String>;
}

/// Synchronous write target for Consul table indexes and KV tombstones.
///
/// Raft apply hooks are synchronous: RocksDB writes happen inline, while SQL
/// writes are queued onto an async task that uses the shared database pool.
#[derive(Clone)]
pub enum IndexSink {
    /// Inline RocksDB writer.
    Rocks(Arc<crate::store::rocks::RocksStore>),
    /// Queued SQL writer.
    Sql(tokio::sync::mpsc::UnboundedSender<WriteOp>),
}

impl std::fmt::Debug for IndexSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rocks(_) => f.write_str("IndexSink::Rocks"),
            Self::Sql(_) => f.write_str("IndexSink::Sql"),
        }
    }
}

impl IndexSink {
    /// Enqueue or apply one index write.
    pub fn put(&self, op: WriteOp) {
        match self {
            Self::Rocks(store) => {
                let WriteOp::Put { cf, key, value } = op else {
                    return;
                };
                if let Err(e) = store.put_sync(cf, &key, &value) {
                    tracing::error!(error = %e, "failed to persist Consul index");
                }
            }
            Self::Sql(tx) => {
                if tx.send(op).is_err() {
                    tracing::error!("Consul SQL index writer has stopped");
                }
            }
        }
    }
}

/// Persistent byte-level store for Consul standalone state.
#[async_trait]
pub trait ConsulStore: Send + Sync + std::fmt::Debug {
    /// Return a synchronous index sink for Raft apply hooks, if this backend
    /// supports persisting `consul_indexes`.
    fn index_sink(&self) -> Option<IndexSink> {
        None
    }

    /// Read one raw value.
    async fn get(&self, cf: &str, key: &[u8]) -> Result<Option<Vec<u8>>, String>;

    /// Insert or replace one raw value.
    async fn put(&self, cf: &str, key: &[u8], value: &[u8]) -> Result<(), String>;

    /// Delete one raw key. Returns whether the key existed.
    async fn delete(&self, cf: &str, key: &[u8]) -> Result<bool, String>;

    /// Scan entries under `prefix`, ascending by raw key bytes.
    async fn scan(&self, cf: &str, prefix: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String>;

    /// Apply all operations atomically (one RocksDB `WriteBatch` or one SQL
    /// transaction).
    async fn write_batch(&self, ops: Vec<WriteOp>) -> Result<(), String>;

    /// Apply a `/v1/txn` KV transaction atomically.
    ///
    /// Implementations must serialize the read-modify-write so concurrent
    /// requests cannot interleave between the validation read and the write.
    async fn kv_transaction(&self, ops: &[TxnOp], index: u64) -> Result<TxnResult, String>;

    /// Atomically replace the KV entry at `key` when its committed
    /// `ModifyIndex` matches `expected_modify` (`None` requires the key to be
    /// absent). Optionally maintains the session→key index entry in
    /// `consul_sessions` (`session_index = Some((session_id, true))` puts it,
    /// `false` deletes it).
    ///
    /// Returns `Ok(false)` when the precondition does not hold; the caller
    /// treats that as a CAS/lock conflict instead of an error.
    async fn kv_put_conditional(
        &self,
        key: &str,
        expected_modify: Option<u64>,
        stored_json: &[u8],
        session_index: Option<(&str, bool)>,
    ) -> Result<bool, String>;

    /// Atomically delete the KV entry at `key` when its committed
    /// `ModifyIndex` equals `expected_modify`, removing the optional
    /// session→key index entry in the same transaction.
    async fn kv_delete_conditional(
        &self,
        key: &str,
        expected_modify: u64,
        session_index: Option<&str>,
    ) -> Result<bool, String>;

    /// Delete every KV key under `prefix` plus their session index entries.
    /// Returns the number of KV keys removed.
    async fn kv_delete_prefix(&self, prefix: &str) -> Result<u32, String>;

    /// Apply the session-destroy cascade (session removal plus release/delete
    /// of every KV key held by the session) atomically.
    async fn session_destroy(
        &self,
        session_id: &str,
        log_index: u64,
    ) -> Result<ConsulRaftResponse, String>;
}

/// Map a runtime column-family name to one of the standalone CF constants
/// accepted by the SQL backend.
pub fn resolve_standalone_cf(cf: &str) -> Result<&'static str, String> {
    if cf == crate::constants::CF_CONSUL_KV {
        Ok(crate::constants::CF_CONSUL_KV)
    } else if cf == crate::constants::CF_CONSUL_SESSIONS {
        Ok(crate::constants::CF_CONSUL_SESSIONS)
    } else if cf == crate::constants::CF_CONSUL_ACL {
        Ok(crate::constants::CF_CONSUL_ACL)
    } else if cf == crate::constants::CF_CONSUL_INDEXES {
        Ok(crate::constants::CF_CONSUL_INDEXES)
    } else {
        Err(format!(
            "column family '{}' is not supported by the Consul SQL store",
            cf
        ))
    }
}

/// Plan an atomic conditional KV put.
///
/// Returns `Ok(None)` when the committed `ModifyIndex` does not match
/// `expected_modify` (`None` requires the key to be absent).
pub fn plan_kv_put_conditional<R: ConsulRead + ?Sized>(
    read: &mut R,
    key: &str,
    expected_modify: Option<u64>,
    stored_json: &[u8],
    session_index: Option<(&str, bool)>,
) -> Result<Option<Vec<WriteOp>>, String> {
    let existing = read.read(crate::constants::CF_CONSUL_KV, key.as_bytes())?;
    let current = existing.as_deref().and_then(json_modify_index);
    if current != expected_modify {
        return Ok(None);
    }
    let mut ops = vec![WriteOp::put(
        crate::constants::CF_CONSUL_KV,
        key.as_bytes().to_vec(),
        stored_json.to_vec(),
    )];
    if let Some((session_id, add)) = session_index {
        let idx_key = format!("kidx:{}:{}", session_id, key).into_bytes();
        if add {
            ops.push(WriteOp::put(
                crate::constants::CF_CONSUL_SESSIONS,
                idx_key,
                Vec::new(),
            ));
        } else {
            ops.push(WriteOp::delete(
                crate::constants::CF_CONSUL_SESSIONS,
                idx_key,
            ));
        }
    }
    Ok(Some(ops))
}

/// Plan an atomic conditional KV delete.
///
/// Returns `Ok(None)` when the key is absent or its committed `ModifyIndex`
/// differs from `expected_modify`.
pub fn plan_kv_delete_conditional<R: ConsulRead + ?Sized>(
    read: &mut R,
    key: &str,
    expected_modify: u64,
    session_index: Option<&str>,
) -> Result<Option<Vec<WriteOp>>, String> {
    let existing = read.read(crate::constants::CF_CONSUL_KV, key.as_bytes())?;
    let Some(existing) = existing else {
        return Ok(None);
    };
    if json_modify_index(&existing) != Some(expected_modify) {
        return Ok(None);
    }
    let mut ops = vec![WriteOp::delete(
        crate::constants::CF_CONSUL_KV,
        key.as_bytes().to_vec(),
    )];
    if let Some(session_id) = session_index {
        ops.push(WriteOp::delete(
            crate::constants::CF_CONSUL_SESSIONS,
            format!("kidx:{}:{}", session_id, key).into_bytes(),
        ));
    }
    Ok(Some(ops))
}

/// Extract `pair.ModifyIndex` from a stored KV JSON document.
pub fn json_modify_index(bytes: &[u8]) -> Option<u64> {
    serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()?
        .get("pair")?
        .get("ModifyIndex")?
        .as_u64()
}

/// Extract `pair.Session` from a stored KV JSON document.
pub fn json_kv_session(bytes: &[u8]) -> Option<String> {
    serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()?
        .get("pair")?
        .get("Session")?
        .as_str()
        .filter(|session| !session.is_empty())
        .map(str::to_string)
}

/// Build the delete plan for a KV prefix from scanned rows.
///
/// Returns the operations (KV deletes plus session index deletes) and the
/// number of KV keys removed.
pub fn plan_delete_prefix(rows: Vec<(Vec<u8>, Vec<u8>)>) -> (Vec<WriteOp>, u32) {
    let mut ops = Vec::with_capacity(rows.len());
    let mut count = 0u32;
    for (key, value) in rows {
        let Some(key_str) = std::str::from_utf8(&key).ok().map(str::to_string) else {
            continue;
        };
        ops.push(WriteOp::delete(crate::constants::CF_CONSUL_KV, key.clone()));
        if let Some(session) = json_kv_session(&value) {
            ops.push(WriteOp::delete(
                crate::constants::CF_CONSUL_SESSIONS,
                format!("kidx:{}:{}", session, key_str).into_bytes(),
            ));
        }
        count += 1;
    }
    (ops, count)
}

/// Smallest byte string strictly greater than every string that starts with
/// `prefix`, or `None` when no upper bound exists (empty prefix or all `0xFF`).
///
/// Used by the SQL backend to express raw byte-order prefix scans as a range
/// predicate `k >= prefix AND k < upper`.
pub fn prefix_upper_bound(prefix: &[u8]) -> Option<Vec<u8>> {
    if prefix.is_empty() {
        return None;
    }
    let mut upper = prefix.to_vec();
    while let Some(last) = upper.pop() {
        if last != 0xFF {
            upper.push(last + 1);
            return Some(upper);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_upper_bound_increments_last_byte() {
        assert_eq!(prefix_upper_bound(b"abc"), Some(b"abd".to_vec()));
        assert_eq!(prefix_upper_bound(b"a"), Some(b"b".to_vec()));
    }

    #[test]
    fn prefix_upper_bound_skips_trailing_ff() {
        assert_eq!(prefix_upper_bound(&[0x01, 0xFF]), Some(vec![0x02]));
        assert_eq!(prefix_upper_bound(&[0xFF]), None);
        assert_eq!(prefix_upper_bound(b""), None);
    }
}
