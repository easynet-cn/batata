/// Consul plugin handler for the unified Raft state machine.
///
/// Implements `RaftPluginHandler` so Consul write operations (KV, Sessions)
/// can be replicated through the core Raft group instead of a separate
/// Consul-only Raft.
///
/// All Consul apply logic is implemented here — the
/// handler receives `ConsulRaftRequest` (deserialized from `PluginWrite.payload`)
/// and applies it to the shared RocksDB.
use std::hash::Hasher;
use std::sync::Arc;

use batata_consistency::RaftNode;
use batata_consistency::raft::plugin::RaftPluginHandler;
use batata_consistency::raft::request::{RaftRequest, RaftResponse};
use rocksdb::{DB, WriteBatch};
use tracing::{debug, error, info, warn};

use super::apply_hook::{SharedConsulApplyHook, current_apply_hook, new_shared_hook};
use super::request::{ConsulRaftRequest, ConsulRaftResponse};
use crate::constants::{
    CF_CONSUL_ACL, CF_CONSUL_CA_ROOTS, CF_CONSUL_CATALOG, CF_CONSUL_CONFIG_ENTRIES,
    CF_CONSUL_COORDINATES, CF_CONSUL_HEALTH_CHECKS, CF_CONSUL_INTENTIONS, CF_CONSUL_KV,
    CF_CONSUL_NAMESPACES, CF_CONSUL_OPERATOR, CF_CONSUL_PARTITIONS, CF_CONSUL_PEERING,
    CF_CONSUL_QUERIES, CF_CONSUL_SESSIONS, CONSUL_COLUMN_FAMILIES, ROCKS_KEY_CA_KEY,
};
use crate::index_provider::{ConsulTable, ConsulTableIndex};
use crate::store::DB_BACKED_COLUMN_FAMILIES;

/// Plugin identifier used in `PluginWrite { plugin_id, .. }`.
pub const CONSUL_PLUGIN_ID: &str = "consul";

/// Snapshot data: column family name -> list of (key, value) pairs
type SnapshotCfData = std::collections::HashMap<String, Vec<(Vec<u8>, Vec<u8>)>>;

/// Size of the checksum trailer appended to snapshot data (8 bytes for u64)
const SNAPSHOT_CHECKSUM_SIZE: usize = std::mem::size_of::<u64>();

/// Per-variant payload the apply-back hook needs after a successful apply.
/// Stored alongside the original request so the handler can invoke the
/// hook without re-deserializing or cloning the whole request enum.
enum HookDispatch {
    CatalogRegister {
        key: String,
        registration_json: String,
    },
    CatalogDeregister {
        key: String,
    },
    /// Any ACL mutation (token/policy/role/auth-method/binding-rule).
    /// The hook clears all ACL caches — no per-entity dispatch needed.
    AclChange,
    /// A health check config was persisted/removed. `check_key` is the
    /// node-qualified registry key.
    HealthCheckRegister {
        check_key: String,
        config_json: String,
    },
    HealthCheckDeregister {
        check_key: String,
    },
    /// Any Connect CA mutation (root/config/key) or intention change. The
    /// hook refreshes its CA service from RocksDB — no per-variant data is
    /// needed because a single refresh picks up every committed CA change.
    CaChange,
    /// A session was destroyed: every node records the same local wall-time
    /// lock-delay expiration for the keys that session held.
    SessionLockDelay(SessionDelayInfo),
}

/// Keys released by a destroyed session plus the session's configured
/// `LockDelay` in nanoseconds. Computed before the FSM apply removes the
/// session index, then handed to the apply hook on every node.
#[derive(Debug, Default)]
pub(crate) struct SessionDelayInfo {
    pub keys: Vec<String>,
    pub lock_delay_nanos: u64,
}

/// Represents `ConsulRaftPluginHandler`.
pub struct ConsulRaftPluginHandler {
    /// Per-table index — updated on every apply to notify blocking queries.
    table_index: ConsulTableIndex,
    /// Apply-back hook slot. When registered, the handler invokes the hook
    /// after writing to RocksDB so follower nodes can refresh their
    /// in-memory caches (notably `ConsulNamingStore`). Shared `Arc<RwLock>`
    /// lets plugin construction install the hook after the handler is
    /// already embedded in the core Raft state machine.
    apply_hook: SharedConsulApplyHook,
    /// When true, KV/Session/ACL/Indexes live in the shared external database
    /// and must not be created, applied, or restored by the Raft state machine.
    db_backed_cfs: bool,
}

impl ConsulRaftPluginHandler {
    /// The `new` associated function (all Consul CFs in RocksDB/Raft).
    pub fn new(table_index: ConsulTableIndex) -> Self {
        Self::with_db_backed_cfs(table_index, false)
    }

    /// Build a handler for either the RocksDB-only or hybrid `ExternalDb`
    /// cluster layout. With `db_backed_cfs = true`, catalog/health/service
    /// state stays in Raft+RocksDB while KV/Session/ACL/Indexes are DB-owned.
    pub fn with_db_backed_cfs(table_index: ConsulTableIndex, db_backed_cfs: bool) -> Self {
        Self {
            table_index,
            apply_hook: new_shared_hook(),
            db_backed_cfs,
        }
    }

    /// The `new_arc` associated function.
    pub fn new_arc(table_index: ConsulTableIndex) -> Arc<Self> {
        Arc::new(Self::new(table_index))
    }

    /// Arc constructor for the hybrid `ExternalDb` cluster layout.
    pub fn new_arc_with_db_backed_cfs(
        table_index: ConsulTableIndex,
        db_backed_cfs: bool,
    ) -> Arc<Self> {
        Arc::new(Self::with_db_backed_cfs(table_index, db_backed_cfs))
    }

    /// Get a shared handle to the apply hook slot so callers can install
    /// their concrete hook implementation after construction.
    pub fn apply_hook(&self) -> SharedConsulApplyHook {
        self.apply_hook.clone()
    }
}

impl RaftPluginHandler for ConsulRaftPluginHandler {
    fn plugin_id(&self) -> &str {
        CONSUL_PLUGIN_ID
    }

    fn column_families(&self) -> Vec<String> {
        CONSUL_COLUMN_FAMILIES
            .iter()
            .filter(|name| !self.db_backed_cfs || !DB_BACKED_COLUMN_FAMILIES.contains(name))
            .map(|name| name.to_string())
            .collect()
    }

    /// Every Raft-owned Consul CF goes into the snapshot, health checks included.
    ///
    /// DB-backed CFs are excluded in `ExternalDb` mode: RocksDB is not their
    /// source of truth, so restoring them from a Raft snapshot would resurrect
    /// stale KV/session/ACL/index rows over the shared database.
    fn snapshot_column_families(&self) -> Vec<String> {
        self.column_families()
    }

    fn apply(&self, db: &DB, op_type: &str, payload: &[u8], log_index: u64) -> RaftResponse {
        let request: ConsulRaftRequest = match serde_json::from_slice(payload) {
            Ok(r) => r,
            Err(e) => {
                error!(op_type = %op_type, error = %e, "Failed to deserialize ConsulRaftRequest");
                return RaftResponse::failure(format!("deserialize error: {}", e));
            }
        };
        if self.db_backed_cfs && request.is_db_backed() {
            return RaftResponse::failure(format!(
                "Consul {} state is DB-backed; Raft apply must not write RocksDB",
                op_type
            ));
        }

        // Snapshot request metadata the hook needs BEFORE the request is
        // moved into `apply_consul_request`. Variants that don't carry
        // hook-relevant data leave this as None.
        let hook_dispatch: Option<HookDispatch> = match &request {
            ConsulRaftRequest::CatalogRegister {
                key,
                registration_json,
            } => Some(HookDispatch::CatalogRegister {
                key: key.clone(),
                registration_json: registration_json.clone(),
            }),
            ConsulRaftRequest::CatalogDeregister { key } => {
                Some(HookDispatch::CatalogDeregister { key: key.clone() })
            }
            // Read the session index before the apply removes it. The hook
            // fires on every node, so lock delay is leader-independent state
            // recorded from the same committed request.
            ConsulRaftRequest::SessionDestroy { session_id } => Some(
                HookDispatch::SessionLockDelay(session_delay_info(db, session_id)),
            ),
            // All ACL mutations flow through a single hook dispatch —
            // the concrete hook impl invalidates every cached entry on
            // every ACL change, so per-variant discrimination would buy
            // nothing.
            ConsulRaftRequest::ACLTokenSet { .. }
            | ConsulRaftRequest::ACLTokenDelete { .. }
            | ConsulRaftRequest::ACLPolicySet { .. }
            | ConsulRaftRequest::ACLPolicyDelete { .. }
            | ConsulRaftRequest::ACLRoleSet { .. }
            | ConsulRaftRequest::ACLRoleDelete { .. }
            | ConsulRaftRequest::ACLAuthMethodSet { .. }
            | ConsulRaftRequest::ACLAuthMethodDelete { .. }
            | ConsulRaftRequest::ACLBindingRuleSet { .. }
            | ConsulRaftRequest::ACLBindingRuleDelete { .. }
            | ConsulRaftRequest::ACLBootstrap { .. } => Some(HookDispatch::AclChange),
            ConsulRaftRequest::HealthCheckRegister {
                check_id,
                config_json,
            } => Some(HookDispatch::HealthCheckRegister {
                check_key: check_id.clone(),
                config_json: config_json.clone(),
            }),
            ConsulRaftRequest::HealthCheckDeregister { check_id } => {
                Some(HookDispatch::HealthCheckDeregister {
                    check_key: check_id.clone(),
                })
            }
            // Every CA root/config/key write and every intention variant
            // changes CA state the xDS SDS layer observes, so they all share
            // one blunt refresh notification.
            ConsulRaftRequest::CARootSet { .. }
            | ConsulRaftRequest::CAConfigUpdate { .. }
            | ConsulRaftRequest::CAKeySet { .. }
            | ConsulRaftRequest::IntentionUpsert { .. }
            | ConsulRaftRequest::IntentionDelete { .. }
            | ConsulRaftRequest::IntentionUpsertExact { .. } => Some(HookDispatch::CaChange),
            _ => None,
        };

        let (consul_resp, deferred) = apply_consul_request_inner(db, request, log_index);

        // Fire the apply-back hook only on success. `current_apply_hook`
        // takes a blocking read (this runs on Tokio's blocking pool), clones
        // the owned `Arc` out and drops the guard *before* dispatching. A
        // fail-open read here would silently drop a committed notification
        // whenever a startup writer held the slot; reads are never held across
        // hook calls, so a hook that installs or replaces the slot cannot
        // deadlock against its own write lock.
        let hook = if consul_resp.success && hook_dispatch.is_some() {
            current_apply_hook(&self.apply_hook)
        } else {
            None
        };

        if consul_resp.success
            && let Some(dispatch) = hook_dispatch
            && let Some(hook) = hook
        {
            match &dispatch {
                HookDispatch::CatalogRegister {
                    key,
                    registration_json,
                } => hook.on_catalog_register(key, registration_json),
                HookDispatch::CatalogDeregister { key } => hook.on_catalog_deregister(key),
                HookDispatch::AclChange => hook.on_acl_change(),
                HookDispatch::HealthCheckRegister {
                    check_key,
                    config_json,
                } => hook.on_health_check_register(check_key, config_json),
                HookDispatch::HealthCheckDeregister { check_key } => {
                    hook.on_health_check_deregister(check_key)
                }
                HookDispatch::CaChange => hook.on_ca_change(),
                HookDispatch::SessionLockDelay(info) => {
                    hook.on_session_lock_delay(&info.keys, info.lock_delay_nanos)
                }
            }
        }

        // Publish the table/index wake-ups only once every apply hook has
        // updated the in-memory read view; see `DeferredIndexUpdate`.
        publish_consul_index(&self.table_index, &deferred, &consul_resp);

        // Keep the FSM payload intact: KVTransaction returns the full TxnResult
        // here, and the HTTP handler cannot serve /v1/txn without it.
        raft_response_from_consul(consul_resp)
    }

    fn build_snapshot(&self, db: &DB) -> Result<Vec<u8>, String> {
        let mut snapshot_data: SnapshotCfData = std::collections::HashMap::new();

        for cf_name in self.column_families() {
            let cf_name = cf_name.as_str();
            if let Some(cf) = db.cf_handle(cf_name) {
                let mut cf_data = Vec::new();
                let iter = db.iterator_cf(cf, rocksdb::IteratorMode::Start);
                for (key, value) in iter.flatten() {
                    cf_data.push((key.to_vec(), value.to_vec()));
                }
                snapshot_data.insert(cf_name.to_string(), cf_data);
            }
        }

        let payload = serde_json::to_vec(&snapshot_data)
            .map_err(|e| format!("snapshot serialize error: {}", e))?;

        let checksum = compute_checksum(&payload);
        let mut data = payload;
        data.extend_from_slice(&checksum.to_le_bytes());

        info!("Built Consul plugin snapshot with {} bytes", data.len());
        Ok(data)
    }

    fn install_snapshot(&self, db: &DB, data: &[u8]) -> Result<(), String> {
        if data.is_empty() {
            return Ok(());
        }

        // Validate checksum
        let payload = if data.len() > SNAPSHOT_CHECKSUM_SIZE {
            let (payload, checksum_bytes) = data.split_at(data.len() - SNAPSHOT_CHECKSUM_SIZE);
            let expected = u64::from_le_bytes(
                checksum_bytes
                    .try_into()
                    .map_err(|_| "Invalid checksum trailer size".to_string())?,
            );
            let actual = compute_checksum(payload);
            if actual != expected {
                return Err(format!(
                    "Consul snapshot checksum mismatch: expected {:#x}, got {:#x}",
                    expected, actual
                ));
            }
            info!("Consul plugin snapshot checksum verified ({:#x})", actual);
            payload
        } else {
            warn!("Consul plugin snapshot has no checksum trailer, skipping integrity check");
            data
        };

        let snapshot_data: SnapshotCfData =
            serde_json::from_slice(payload).map_err(|e| format!("snapshot deserialize: {}", e))?;

        for (cf_name, cf_data) in snapshot_data {
            if let Some(cf) = db.cf_handle(&cf_name) {
                let mut batch = WriteBatch::default();

                // Clear existing data
                let iter = db.iterator_cf(cf, rocksdb::IteratorMode::Start);
                for (key, _) in iter.flatten() {
                    batch.delete_cf(cf, &key);
                }

                // Restore snapshot data
                for (key, value) in cf_data {
                    batch.put_cf(cf, &key, &value);
                }

                db.write(batch)
                    .map_err(|e| format!("snapshot restore CF {}: {}", cf_name, e))?;
            }
        }

        // Restore the in-memory watch indexes from the just-installed index
        // table. Upstream restores `IndexEntry` rows with the rest of the FSM
        // snapshot; without this step a follower that installs a snapshot
        // would answer blocking queries from index 1.
        self.table_index
            .restore_from_db(db)
            .map_err(|e| format!("restore Consul indexes after snapshot: {e}"))?;

        info!("Consul plugin snapshot installed");
        Ok(())
    }
}

// ============================================================================
// Apply logic for Consul Raft operations
// ============================================================================

/// Index publication metadata collected while applying one Raft request.
///
/// The production FSM apply path publishes these indexes *after* `ConsulApplyHook`
/// has updated the in-memory read view (`ConsulNamingStore`, check registry,
/// CA material, lock delay). Publishing earlier would wake blocking queries
/// (notably `catalog.Services`) with a new `X-Consul-Index` while still serving
/// the old result, which makes Consul's Go watch advance `WaitIndex` and drop
/// the update via `reflect.DeepEqual`, permanently stalling the watch.
struct DeferredIndexUpdate {
    table: ConsulTable,
    log_index: u64,
    session_destroy: bool,
    kv_transaction: bool,
    kv_written_keys: Vec<String>,
    kv_tombstones: Vec<(String, bool)>,
    /// `"{namespace}/{service_name}/{service_id}"` → `service_name` for
    /// catalog mutations; `None` for catalog changes with an unknown service
    /// set (partition/namespace/check-configuration changes).
    catalog_service: Option<String>,
}

/// Publish the collected table/KV indexes and wake blocking queries.
fn publish_consul_index(
    table_index: &ConsulTableIndex,
    deferred: &DeferredIndexUpdate,
    resp: &ConsulRaftResponse,
) {
    let DeferredIndexUpdate {
        table,
        log_index,
        session_destroy,
        kv_transaction,
        kv_written_keys,
        kv_tombstones,
        catalog_service,
    } = deferred;

    // Update table index AFTER apply. A transaction that rolled back must not
    // wake blocking queries as if the KV table had changed.
    if !kv_transaction || resp.success {
        table_index.update(*table, *log_index);
        for key in kv_written_keys {
            table_index.observe_kv_key(key, *log_index);
        }
        for (key, tree) in kv_tombstones {
            if *tree {
                table_index.record_kv_tombstone_tree(key, *log_index);
            } else {
                table_index.record_kv_tombstone(key, *log_index);
            }
        }
        if *table == ConsulTable::Catalog && resp.success {
            match catalog_service.as_deref() {
                Some(service) => table_index.notify_catalog_service(service),
                None => table_index.notify_all_catalog_services(),
            }
        }
    }
    if *session_destroy && resp.success {
        table_index.update(ConsulTable::KVS, *log_index);
        table_index.notify_all_kv();
    } else if *table == ConsulTable::KVS && resp.success {
        // Cluster mode advances the KVS index through the Raft apply hook;
        // wake key-scoped blocking queries conservatively here (the exact
        // modified key set is not available after the request is consumed).
        table_index.notify_all_kv();
    }
}

#[cfg(test)]
fn apply_consul_request(
    db: &DB,
    table_index: &ConsulTableIndex,
    request: ConsulRaftRequest,
    log_index: u64,
) -> ConsulRaftResponse {
    let (resp, deferred) = apply_consul_request_inner(db, request, log_index);
    publish_consul_index(table_index, &deferred, &resp);
    resp
}

fn apply_consul_request_inner(
    db: &DB,
    request: ConsulRaftRequest,
    log_index: u64,
) -> (ConsulRaftResponse, DeferredIndexUpdate) {
    let table =
        match &request {
            // KV
            ConsulRaftRequest::KVPut { .. }
            | ConsulRaftRequest::KVDelete { .. }
            | ConsulRaftRequest::KVCasDelete { .. }
            | ConsulRaftRequest::KVDeletePrefix { .. }
            | ConsulRaftRequest::KVAcquireSession { .. }
            | ConsulRaftRequest::KVReleaseSessionKey { .. }
            | ConsulRaftRequest::KVReleaseSession { .. }
            | ConsulRaftRequest::KVCas { .. }
            | ConsulRaftRequest::KVTransaction { .. } => ConsulTable::KVS,
            // Session
            ConsulRaftRequest::SessionCreate { .. }
            | ConsulRaftRequest::SessionDestroy { .. }
            | ConsulRaftRequest::SessionRenew { .. }
            | ConsulRaftRequest::SessionCleanupExpired { .. } => ConsulTable::Sessions,
            // ACL
            ConsulRaftRequest::ACLTokenSet { .. }
            | ConsulRaftRequest::ACLTokenDelete { .. }
            | ConsulRaftRequest::ACLPolicySet { .. }
            | ConsulRaftRequest::ACLPolicyDelete { .. }
            | ConsulRaftRequest::ACLRoleSet { .. }
            | ConsulRaftRequest::ACLRoleDelete { .. }
            | ConsulRaftRequest::ACLAuthMethodSet { .. }
            | ConsulRaftRequest::ACLAuthMethodDelete { .. }
            | ConsulRaftRequest::ACLBootstrap { .. }
            | ConsulRaftRequest::ACLBindingRuleSet { .. }
            | ConsulRaftRequest::ACLBindingRuleDelete { .. } => ConsulTable::ACL,
            // Query
            ConsulRaftRequest::QueryCreate { .. }
            | ConsulRaftRequest::QueryUpdate { .. }
            | ConsulRaftRequest::QueryDelete { .. } => ConsulTable::Queries,
            // ConfigEntry
            ConsulRaftRequest::ConfigEntryApply { .. }
            | ConsulRaftRequest::ConfigEntryDelete { .. } => ConsulTable::ConfigEntries,
            // ConnectCA
            ConsulRaftRequest::CARootSet { .. }
            | ConsulRaftRequest::CAConfigUpdate { .. }
            | ConsulRaftRequest::CAKeySet { .. }
            | ConsulRaftRequest::IntentionUpsert { .. }
            | ConsulRaftRequest::IntentionDelete { .. }
            | ConsulRaftRequest::IntentionUpsertExact { .. } => ConsulTable::ConnectCA,
            // Coordinate
            ConsulRaftRequest::CoordinateBatchUpdate { .. } => ConsulTable::Coordinates,
            // Peering
            ConsulRaftRequest::PeeringWrite { .. } | ConsulRaftRequest::PeeringDelete { .. } => {
                ConsulTable::Peering
            }
            // Operator
            ConsulRaftRequest::OperatorRemovePeer { .. }
            | ConsulRaftRequest::OperatorAutopilotUpdate { .. } => ConsulTable::Operator,
            // Namespace
            ConsulRaftRequest::NamespaceUpsert { .. }
            | ConsulRaftRequest::NamespaceDelete { .. } => ConsulTable::Namespaces,
            // Partition
            ConsulRaftRequest::PartitionUpsert { .. }
            | ConsulRaftRequest::PartitionDelete { .. } => ConsulTable::Partitions,
            // Catalog
            ConsulRaftRequest::CatalogRegister { .. }
            | ConsulRaftRequest::CatalogDeregister { .. } => ConsulTable::Catalog,
            // HealthCheck
            ConsulRaftRequest::HealthCheckRegister { .. }
            | ConsulRaftRequest::HealthCheckDeregister { .. } => ConsulTable::Catalog,
            // Internal
            ConsulRaftRequest::Noop => ConsulTable::KVS,
        };
    // Session destroy mutates KV as well as the session row. Upstream does
    // both in one state-store transaction; advance the KVS watch index too
    // so blocking queries see the cascaded release/delete.
    let session_destroy = matches!(&request, ConsulRaftRequest::SessionDestroy { .. });
    let kv_transaction = matches!(&request, ConsulRaftRequest::KVTransaction { .. });
    // Capture affected KV keys before `request` is consumed by the match below
    // so the in-memory key-index mirror and graveyard stay consistent with the
    // committed FSM state (used by O(1) X-Consul-Index / blocking wake-ups).
    let mut kv_written_keys: Vec<String> = Vec::new();
    let mut kv_tombstones: Vec<(String, bool)> = Vec::new();
    let catalog_service = match &request {
        ConsulRaftRequest::CatalogRegister { key, .. }
        | ConsulRaftRequest::CatalogDeregister { key } => key
            .split('/')
            .nth(1)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        _ => None,
    };
    match &request {
        ConsulRaftRequest::KVPut { key, .. }
        | ConsulRaftRequest::KVCas { key, .. }
        | ConsulRaftRequest::KVAcquireSession { key, .. }
        | ConsulRaftRequest::KVReleaseSessionKey { key, .. } => {
            kv_written_keys.push(key.clone());
        }
        ConsulRaftRequest::KVReleaseSession { updates, .. } => {
            kv_written_keys.extend(updates.iter().map(|(key, _)| key.clone()));
        }
        ConsulRaftRequest::KVDelete { key, .. } | ConsulRaftRequest::KVCasDelete { key, .. } => {
            kv_tombstones.push((key.clone(), false));
        }
        ConsulRaftRequest::KVDeletePrefix { prefix } if !prefix.is_empty() => {
            kv_tombstones.push((prefix.clone(), true));
        }
        ConsulRaftRequest::KVTransaction { ops } => {
            for op in ops {
                let Some(kv) = op.kv.as_ref() else { continue };
                let verb = kv.verb.to_ascii_lowercase();
                match verb.as_str() {
                    "set" | "cas" | "lock" | "unlock" => kv_written_keys.push(kv.key.clone()),
                    "delete" | "delete-cas" => kv_tombstones.push((kv.key.clone(), false)),
                    "delete-tree" if !kv.key.is_empty() => {
                        kv_tombstones.push((kv.key.clone(), true));
                    }
                    _ => {}
                }
            }
        }
        ConsulRaftRequest::SessionDestroy { session_id } => {
            let delay_info = session_delay_info(db, session_id);
            let delete_behavior = db
                .get_cf(cf_sessions(db), session_id.as_bytes())
                .ok()
                .flatten()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .and_then(|val| {
                    val.get("session")
                        .and_then(|s| s.get("Behavior").or_else(|| s.get("behavior")))
                        .and_then(|b| b.as_str().map(|s| s == "delete"))
                })
                .unwrap_or(false);
            if delete_behavior {
                kv_tombstones.extend(delay_info.keys.into_iter().map(|k| (k, false)));
            } else {
                kv_written_keys = delay_info.keys;
            }
        }
        _ => {}
    }

    let resp = match request {
        ConsulRaftRequest::KVPut {
            key,
            stored_kv_json,
            session_index_key,
        } => apply_kv_put(
            db,
            &key,
            &stored_kv_json,
            session_index_key.as_deref(),
            log_index,
        ),
        ConsulRaftRequest::KVDelete {
            key,
            session_index_cleanup,
        } => apply_kv_delete(db, &key, session_index_cleanup.as_deref(), log_index),
        ConsulRaftRequest::KVCasDelete {
            key,
            expected_modify_index,
        } => apply_kv_cas_delete(db, &key, expected_modify_index),
        ConsulRaftRequest::KVDeletePrefix { prefix } => {
            apply_kv_delete_prefix(db, &prefix, log_index)
        }
        ConsulRaftRequest::KVAcquireSession {
            key,
            session_id,
            stored_kv_json,
        } => apply_kv_acquire_session(db, &key, &session_id, &stored_kv_json, log_index),
        ConsulRaftRequest::KVReleaseSessionKey {
            key,
            session_id,
            stored_kv_json,
        } => apply_kv_release_session_key(db, &key, &session_id, &stored_kv_json, log_index),
        ConsulRaftRequest::KVReleaseSession {
            session_id,
            updates,
            index_keys_to_delete,
        } => apply_kv_release_session(db, &session_id, updates, index_keys_to_delete, log_index),
        ConsulRaftRequest::KVCas {
            key,
            stored_kv_json,
            expected_modify_index,
        } => apply_kv_cas(db, &key, &stored_kv_json, expected_modify_index, log_index),
        ConsulRaftRequest::KVTransaction { ops } => apply_kv_transaction(db, &ops, log_index),
        ConsulRaftRequest::SessionCreate {
            session_id,
            stored_session_json,
        } => apply_session_create(db, &session_id, &stored_session_json, log_index),
        ConsulRaftRequest::SessionDestroy { session_id } => {
            apply_session_destroy(db, &session_id, log_index)
        }
        ConsulRaftRequest::SessionRenew {
            session_id,
            stored_session_json,
        } => apply_session_renew(db, &session_id, &stored_session_json, log_index),
        ConsulRaftRequest::SessionCleanupExpired {
            expired_session_ids,
        } => apply_session_cleanup_expired(db, expired_session_ids, log_index),

        // === ACL: write to CF_CONSUL_ACL ===
        ConsulRaftRequest::ACLTokenSet {
            accessor_id,
            token_json,
        } => apply_acl_token_put(db, &accessor_id, &token_json, log_index),
        ConsulRaftRequest::ACLBootstrap { token_json } => {
            // Bootstrap token: accessor_id and secret_id are embedded in the JSON
            apply_acl_token_put_from_json(db, &token_json, log_index)
        }
        ConsulRaftRequest::ACLTokenDelete { accessor_id } => {
            apply_acl_token_delete(db, &accessor_id, log_index)
        }
        ConsulRaftRequest::ACLPolicySet { id, policy_json } => apply_generic_put(
            db,
            CF_CONSUL_ACL,
            &format!("policy::{}", id),
            &policy_json,
            log_index,
        ),
        ConsulRaftRequest::ACLPolicyDelete { id } => {
            apply_generic_delete(db, CF_CONSUL_ACL, &format!("policy::{}", id), log_index)
        }
        ConsulRaftRequest::ACLRoleSet { id, role_json } => apply_generic_put(
            db,
            CF_CONSUL_ACL,
            &format!("role::{}", id),
            &role_json,
            log_index,
        ),
        ConsulRaftRequest::ACLRoleDelete { id } => {
            apply_generic_delete(db, CF_CONSUL_ACL, &format!("role::{}", id), log_index)
        }
        ConsulRaftRequest::ACLAuthMethodSet { name, method_json } => apply_generic_put(
            db,
            CF_CONSUL_ACL,
            &format!("auth_method::{}", name),
            &method_json,
            log_index,
        ),
        ConsulRaftRequest::ACLAuthMethodDelete { name } => apply_generic_delete(
            db,
            CF_CONSUL_ACL,
            &format!("auth_method::{}", name),
            log_index,
        ),
        ConsulRaftRequest::ACLBindingRuleSet { id, rule_json } => apply_generic_put(
            db,
            CF_CONSUL_ACL,
            &format!("binding_rule::{}", id),
            &rule_json,
            log_index,
        ),
        ConsulRaftRequest::ACLBindingRuleDelete { id } => apply_generic_delete(
            db,
            CF_CONSUL_ACL,
            &format!("binding_rule::{}", id),
            log_index,
        ),

        // === Query: write to CF_CONSUL_QUERIES ===
        ConsulRaftRequest::QueryCreate { id, query_json }
        | ConsulRaftRequest::QueryUpdate { id, query_json } => {
            apply_generic_put(db, CF_CONSUL_QUERIES, &id, &query_json, log_index)
        }
        ConsulRaftRequest::QueryDelete { id } => {
            apply_generic_delete(db, CF_CONSUL_QUERIES, &id, log_index)
        }

        // === ConfigEntry: write to CF_CONSUL_CONFIG_ENTRIES ===
        ConsulRaftRequest::ConfigEntryApply { key, entry_json } => {
            apply_generic_put(db, CF_CONSUL_CONFIG_ENTRIES, &key, &entry_json, log_index)
        }
        ConsulRaftRequest::ConfigEntryDelete { key } => {
            apply_generic_delete(db, CF_CONSUL_CONFIG_ENTRIES, &key, log_index)
        }

        // === ConnectCA: write to CF_CONSUL_CA_ROOTS / CF_CONSUL_INTENTIONS ===
        ConsulRaftRequest::CARootSet { id, root_json } => {
            apply_generic_put(db, CF_CONSUL_CA_ROOTS, &id, &root_json, log_index)
        }
        ConsulRaftRequest::CAConfigUpdate { config_json } => apply_generic_put(
            db,
            CF_CONSUL_CA_ROOTS,
            "__ca_config__",
            &config_json,
            log_index,
        ),
        // PEM is not JSON, so `apply_generic_put` stores the key verbatim.
        ConsulRaftRequest::CAKeySet { key_pem } => apply_generic_put(
            db,
            CF_CONSUL_CA_ROOTS,
            ROCKS_KEY_CA_KEY,
            &key_pem,
            log_index,
        ),
        ConsulRaftRequest::IntentionUpsert { id, intention_json } => {
            apply_generic_put(db, CF_CONSUL_INTENTIONS, &id, &intention_json, log_index)
        }
        ConsulRaftRequest::IntentionDelete { id } => {
            apply_generic_delete(db, CF_CONSUL_INTENTIONS, &id, log_index)
        }
        ConsulRaftRequest::IntentionUpsertExact {
            source,
            destination,
            intention_json,
        } => {
            let key = format!("{}:{}", source, destination);
            apply_generic_put(db, CF_CONSUL_INTENTIONS, &key, &intention_json, log_index)
        }

        // === Coordinate: write to CF_CONSUL_COORDINATES ===
        ConsulRaftRequest::CoordinateBatchUpdate { key, entry_json } => {
            apply_generic_put(db, CF_CONSUL_COORDINATES, &key, &entry_json, log_index)
        }

        // === Peering: write to CF_CONSUL_PEERING ===
        ConsulRaftRequest::PeeringWrite { name, peering_json } => {
            apply_generic_put(db, CF_CONSUL_PEERING, &name, &peering_json, log_index)
        }
        ConsulRaftRequest::PeeringDelete { name } => {
            apply_generic_delete(db, CF_CONSUL_PEERING, &name, log_index)
        }

        // === Operator: write to CF_CONSUL_OPERATOR ===
        ConsulRaftRequest::OperatorRemovePeer { server_key } => apply_generic_delete(
            db,
            CF_CONSUL_OPERATOR,
            &format!("server:{}", server_key),
            log_index,
        ),
        ConsulRaftRequest::OperatorAutopilotUpdate { config_json } => apply_generic_put(
            db,
            CF_CONSUL_OPERATOR,
            "autopilot_config",
            &config_json,
            log_index,
        ),

        // === Namespace: write to CF_CONSUL_NAMESPACES ===
        ConsulRaftRequest::NamespaceUpsert {
            name,
            namespace_json,
        } => apply_generic_put(db, CF_CONSUL_NAMESPACES, &name, &namespace_json, log_index),
        ConsulRaftRequest::NamespaceDelete { name } => {
            apply_generic_delete(db, CF_CONSUL_NAMESPACES, &name, log_index)
        }

        // === Partition: write to CF_CONSUL_PARTITIONS ===
        ConsulRaftRequest::PartitionUpsert {
            name,
            partition_json,
        } => apply_generic_put(db, CF_CONSUL_PARTITIONS, &name, &partition_json, log_index),
        ConsulRaftRequest::PartitionDelete { name } => {
            apply_generic_delete(db, CF_CONSUL_PARTITIONS, &name, log_index)
        }

        // === Catalog: write to CF_CONSUL_CATALOG ===
        ConsulRaftRequest::CatalogRegister {
            key,
            registration_json,
        } => apply_generic_put(db, CF_CONSUL_CATALOG, &key, &registration_json, log_index),
        ConsulRaftRequest::CatalogDeregister { key } => {
            apply_generic_delete(db, CF_CONSUL_CATALOG, &key, log_index)
        }

        // === HealthCheck: write to CF_CONSUL_HEALTH_CHECKS ===
        ConsulRaftRequest::HealthCheckRegister {
            check_id,
            config_json,
        } => apply_generic_put(
            db,
            CF_CONSUL_HEALTH_CHECKS,
            &check_id,
            &config_json,
            log_index,
        ),
        ConsulRaftRequest::HealthCheckDeregister { check_id } => {
            apply_generic_delete(db, CF_CONSUL_HEALTH_CHECKS, &check_id, log_index)
        }

        ConsulRaftRequest::Noop => ConsulRaftResponse::success(),
    };

    let deferred = DeferredIndexUpdate {
        table,
        log_index,
        session_destroy,
        kv_transaction,
        kv_written_keys,
        kv_tombstones,
        catalog_service,
    };
    (resp, deferred)
}

// ============================================================================
// KV apply methods
// ============================================================================

fn cf_kv(db: &DB) -> &rocksdb::ColumnFamily {
    db.cf_handle(CF_CONSUL_KV).expect("CF consul_kv must exist")
}

fn cf_sessions(db: &DB) -> &rocksdb::ColumnFamily {
    db.cf_handle(CF_CONSUL_SESSIONS)
        .expect("CF consul_sessions must exist")
}

fn apply_kv_put(
    db: &DB,
    key: &str,
    stored_kv_json: &str,
    session_index_key: Option<&str>,
    log_index: u64,
) -> ConsulRaftResponse {
    let json = rewrite_kv_indexes(db, key, stored_kv_json, log_index);

    if let Some(idx_key) = session_index_key {
        let mut batch = WriteBatch::default();
        batch.put_cf(cf_kv(db), key.as_bytes(), json.as_bytes());
        batch.put_cf(cf_sessions(db), idx_key.as_bytes(), b"");
        write_batch(db, batch, "KV put")
    } else {
        match db.put_cf(cf_kv(db), key.as_bytes(), json.as_bytes()) {
            Ok(_) => ConsulRaftResponse::success(),
            Err(e) => ConsulRaftResponse::failure(format!("KV put failed: {}", e)),
        }
    }
}

fn apply_kv_delete(
    db: &DB,
    key: &str,
    session_index_cleanup: Option<&str>,
    _log_index: u64,
) -> ConsulRaftResponse {
    if let Some(idx_key) = session_index_cleanup {
        let mut batch = WriteBatch::default();
        batch.delete_cf(cf_kv(db), key.as_bytes());
        batch.delete_cf(cf_sessions(db), idx_key.as_bytes());
        write_batch(db, batch, "KV delete")
    } else {
        match db.delete_cf(cf_kv(db), key.as_bytes()) {
            Ok(_) => ConsulRaftResponse::success(),
            Err(e) => ConsulRaftResponse::failure(format!("KV delete failed: {}", e)),
        }
    }
}

/// Delete a key only when the committed ModifyIndex still matches the
/// caller's CAS index. Consul performs this check inside the state store so a
/// concurrent write cannot slip between the HTTP read and the FSM apply.
fn apply_kv_cas_delete(db: &DB, key: &str, expected_modify_index: u64) -> ConsulRaftResponse {
    let cf_kv = cf_kv(db);

    let committed = match db.get_cf(cf_kv, key.as_bytes()) {
        Ok(bytes) => bytes,
        Err(e) => return ConsulRaftResponse::failure(format!("KV CAS delete read failed: {}", e)),
    };

    let Some(committed) = committed else {
        // Upstream `kvsDeleteCASTxn` returns true for CAS=0 against a missing
        // key without deleting anything, and false for any other stale index.
        return if expected_modify_index == 0 {
            ConsulRaftResponse::success()
        } else {
            ConsulRaftResponse::failure("CAS failed: key not found".into())
        };
    };

    let stored: serde_json::Value = match serde_json::from_slice(&committed) {
        Ok(value) => value,
        Err(e) => {
            return ConsulRaftResponse::failure(format!(
                "KV CAS delete failed: corrupt committed state for '{}': {}",
                key, e
            ));
        }
    };

    let Some(current_index) = stored
        .get("pair")
        .and_then(|pair| pair.get("ModifyIndex"))
        .and_then(|index| index.as_u64())
    else {
        return ConsulRaftResponse::failure(format!(
            "KV CAS delete failed: missing ModifyIndex for '{}'",
            key
        ));
    };

    if current_index != expected_modify_index {
        return ConsulRaftResponse::failure("CAS failed: index mismatch".into());
    }

    let mut batch = WriteBatch::default();
    batch.delete_cf(cf_kv, key.as_bytes());

    if let Some(session_id) = stored
        .get("pair")
        .and_then(|pair| pair.get("Session"))
        .and_then(|session| session.as_str())
        && !session_id.is_empty()
    {
        let idx_key = format!("kidx:{}:{}", session_id, key);
        batch.delete_cf(cf_sessions(db), idx_key.as_bytes());
    }

    write_batch(db, batch, "KV CAS delete")
}

fn apply_kv_delete_prefix(db: &DB, prefix: &str, _log_index: u64) -> ConsulRaftResponse {
    let cf_k = cf_kv(db);
    let cf_s = cf_sessions(db);

    let mode = if prefix.is_empty() {
        rocksdb::IteratorMode::Start
    } else {
        rocksdb::IteratorMode::From(prefix.as_bytes(), rocksdb::Direction::Forward)
    };

    let mut batch = WriteBatch::default();
    let mut count = 0u32;

    for item in db.iterator_cf(cf_k, mode).flatten() {
        let (key_bytes, value_bytes) = item;
        let key = match String::from_utf8(key_bytes.to_vec()) {
            Ok(k) => k,
            Err(_) => continue,
        };
        if !prefix.is_empty() && !key.starts_with(prefix) {
            break;
        }

        batch.delete_cf(cf_k, key.as_bytes());

        if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&value_bytes)
            && let Some(pair) = val.get("pair")
            && let Some(session_id) = pair.get("Session").and_then(|s| s.as_str())
        {
            let idx_key = format!("kidx:{}:{}", session_id, key);
            batch.delete_cf(cf_s, idx_key.as_bytes());
        }

        count += 1;
    }

    if count > 0 {
        write_batch(db, batch, "KV delete prefix")
    } else {
        ConsulRaftResponse::success()
    }
}

fn apply_kv_acquire_session(
    db: &DB,
    key: &str,
    session_id: &str,
    stored_kv_json: &str,
    log_index: u64,
) -> ConsulRaftResponse {
    let json = match rewrite_acquire_indexes(db, key, stored_kv_json, session_id, log_index) {
        Ok(json) => json,
        Err(reason) => return ConsulRaftResponse::failure(reason),
    };

    let mut batch = WriteBatch::default();
    batch.put_cf(cf_kv(db), key.as_bytes(), json.as_bytes());
    let idx_key = format!("kidx:{}:{}", session_id, key);
    batch.put_cf(cf_sessions(db), idx_key.as_bytes(), b"");
    write_batch(db, batch, "KV acquire session")
}

fn apply_kv_release_session_key(
    db: &DB,
    key: &str,
    session_id: &str,
    stored_kv_json: &str,
    log_index: u64,
) -> ConsulRaftResponse {
    let json = rewrite_kv_indexes(db, key, stored_kv_json, log_index);

    let mut batch = WriteBatch::default();
    batch.put_cf(cf_kv(db), key.as_bytes(), json.as_bytes());
    let idx_key = format!("kidx:{}:{}", session_id, key);
    batch.delete_cf(cf_sessions(db), idx_key.as_bytes());
    write_batch(db, batch, "KV release session key")
}

fn apply_kv_release_session(
    db: &DB,
    _session_id: &str,
    updates: Vec<(String, String)>,
    index_keys_to_delete: Vec<String>,
    log_index: u64,
) -> ConsulRaftResponse {
    let mut batch = WriteBatch::default();

    for (kv_key, stored_kv_json) in &updates {
        let json = rewrite_kv_indexes(db, kv_key, stored_kv_json, log_index);
        batch.put_cf(cf_kv(db), kv_key.as_bytes(), json.as_bytes());
    }

    for idx_key in &index_keys_to_delete {
        batch.delete_cf(cf_sessions(db), idx_key.as_bytes());
    }

    write_batch(db, batch, "KV release session")
}

fn apply_kv_cas(
    db: &DB,
    key: &str,
    stored_kv_json: &str,
    expected_modify_index: u64,
    log_index: u64,
) -> ConsulRaftResponse {
    let cf_k = cf_kv(db);

    if let Ok(Some(existing_bytes)) = db.get_cf(cf_k, key.as_bytes()) {
        if let Ok(existing) = serde_json::from_slice::<serde_json::Value>(&existing_bytes) {
            let current_index = existing
                .get("pair")
                .and_then(|p| p.get("ModifyIndex"))
                .and_then(|i| i.as_u64())
                .unwrap_or(0);

            if current_index != expected_modify_index {
                return ConsulRaftResponse::failure("CAS failed: index mismatch".into());
            }
        }
    } else if expected_modify_index != 0 {
        return ConsulRaftResponse::failure("CAS failed: key not found".into());
    }

    let json = rewrite_kv_indexes(db, key, stored_kv_json, log_index);
    match db.put_cf(cf_k, key.as_bytes(), json.as_bytes()) {
        Ok(_) => ConsulRaftResponse::success(),
        Err(e) => ConsulRaftResponse::failure(format!("CAS write failed: {}", e)),
    }
}

fn apply_kv_transaction(db: &DB, ops: &[crate::kv::TxnOp], log_index: u64) -> ConsulRaftResponse {
    match crate::kv::apply_kv_transaction_ops(db, ops, log_index) {
        Ok(result) => {
            let success = result.errors.is_none();
            let data = serde_json::to_vec(&result).ok();
            ConsulRaftResponse {
                success,
                data,
                message: None,
            }
        }
        Err(e) => ConsulRaftResponse::failure(e),
    }
}

// ============================================================================
// Session apply methods
// ============================================================================

fn apply_session_create(
    db: &DB,
    session_id: &str,
    stored_session_json: &str,
    log_index: u64,
) -> ConsulRaftResponse {
    let json = rewrite_json_index(stored_session_json, log_index, true);
    match db.put_cf(cf_sessions(db), session_id.as_bytes(), json.as_bytes()) {
        Ok(_) => ConsulRaftResponse::success(),
        Err(e) => ConsulRaftResponse::failure(format!("Session create failed: {}", e)),
    }
}

/// Collect the lock-delay payload for a session destroy before the FSM
/// removes the `kidx:` index. Corrupt or missing state yields an empty
/// payload; the FSM still owns the authoritative release/delete decision.
pub(crate) fn session_delay_info(db: &DB, session_id: &str) -> SessionDelayInfo {
    let Some(cf) = db.cf_handle(CF_CONSUL_SESSIONS) else {
        return SessionDelayInfo::default();
    };
    let Ok(Some(bytes)) = db.get_cf(cf, session_id.as_bytes()) else {
        return SessionDelayInfo::default();
    };
    let Ok(stored) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return SessionDelayInfo::default();
    };
    let lock_delay_nanos = stored
        .get("session")
        .and_then(|session| {
            session
                .get("LockDelay")
                .or_else(|| session.get("lock_delay"))
        })
        .and_then(|delay| delay.as_u64())
        .unwrap_or_default();

    let prefix = format!("kidx:{}:", session_id);
    let keys = db
        .iterator_cf(
            cf,
            rocksdb::IteratorMode::From(prefix.as_bytes(), rocksdb::Direction::Forward),
        )
        .flatten()
        .take_while(|(key, _)| key.starts_with(prefix.as_bytes()))
        .filter_map(|(key, _)| {
            String::from_utf8(key[prefix.len()..].to_vec())
                .ok()
                .filter(|key| !key.is_empty())
        })
        .collect();

    SessionDelayInfo {
        keys,
        lock_delay_nanos,
    }
}

/// [`session_delay_info`] for a [`ConsulStore`]-backed session table.
///
/// Used by the leader-side lock-delay guard and standalone session destroy
/// when `consul_sessions` lives in the external database rather than RocksDB.
pub(crate) async fn session_delay_info_store(
    store: &dyn crate::store::ConsulStore,
    session_id: &str,
) -> SessionDelayInfo {
    let Ok(Some(bytes)) = store.get(CF_CONSUL_SESSIONS, session_id.as_bytes()).await else {
        return SessionDelayInfo::default();
    };
    let Ok(stored) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return SessionDelayInfo::default();
    };
    let lock_delay_nanos = stored
        .get("session")
        .and_then(|session| {
            session
                .get("LockDelay")
                .or_else(|| session.get("lock_delay"))
        })
        .and_then(|delay| delay.as_u64())
        .unwrap_or_default();

    let prefix = format!("kidx:{}:", session_id);
    let Ok(rows) = store.scan(CF_CONSUL_SESSIONS, prefix.as_bytes()).await else {
        return SessionDelayInfo {
            keys: Vec::new(),
            lock_delay_nanos,
        };
    };
    let keys = rows
        .into_iter()
        .filter_map(|(key, _)| {
            let suffix = key.strip_prefix(prefix.as_bytes())?;
            String::from_utf8(suffix.to_vec())
                .ok()
                .filter(|key| !key.is_empty())
        })
        .collect();

    SessionDelayInfo {
        keys,
        lock_delay_nanos,
    }
}

/// Destroy a session and apply its `Behavior` to every key it holds.
///
/// Upstream `Store::deleteSessionTxn` looks up the session, walks the KV
/// session index, and either clears `Session` (`release`) or deletes the key
/// (`delete`) in the same state-store transaction as the session removal.
/// Doing this in the FSM gives every node the same atomic decision and closes
/// the old gap where `Behavior=delete` was applied only on the node that
/// handled the HTTP request.
pub(crate) fn apply_session_destroy(
    db: &DB,
    session_id: &str,
    log_index: u64,
) -> ConsulRaftResponse {
    let mut reader = crate::store::rocks::RocksReader::new(db);
    let plan = plan_session_destroy(&mut reader, session_id, log_index);
    if !plan.response.success || plan.ops.is_empty() {
        return plan.response;
    }
    match crate::store::rocks::apply_ops_to_db(db, plan.ops) {
        Ok(()) => {
            debug!("Consul session destroy");
            ConsulRaftResponse::success()
        }
        Err(e) => {
            error!("Consul session destroy failed: {}", e);
            ConsulRaftResponse::failure(format!("session destroy failed: {}", e))
        }
    }
}

/// Result of planning a session-destroy cascade without touching storage.
#[derive(Debug)]
pub(crate) struct SessionDestroyPlan {
    /// Whether the cascade is valid and may be committed.
    pub response: ConsulRaftResponse,
    /// Atomic writes to commit when `response.success` is true.
    pub ops: Vec<crate::store::WriteOp>,
}

/// Plan a session destroy against a read-only view.
///
/// Upstream `Store::deleteSessionTxn` looks up the session, walks the KV
/// session index, and either clears `Session` (`release`) or deletes the key
/// (`delete`) in the same state-store transaction as the session removal.
/// Planning it separately keeps the exact cascade shared between the cluster
/// Raft FSM (RocksDB) and the standalone SQL backend.
pub(crate) fn plan_session_destroy<R: crate::store::ConsulRead + ?Sized>(
    read: &mut R,
    session_id: &str,
    log_index: u64,
) -> SessionDestroyPlan {
    use crate::store::WriteOp;

    let failure = |message: String| SessionDestroyPlan {
        response: ConsulRaftResponse::failure(message),
        ops: Vec::new(),
    };
    let success = || SessionDestroyPlan {
        response: ConsulRaftResponse::success(),
        ops: Vec::new(),
    };

    let stored_bytes = match read.read(CF_CONSUL_SESSIONS, session_id.as_bytes()) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return success(),
        Err(e) => {
            return failure(format!("Session destroy read failed: {}", e));
        }
    };
    let stored: serde_json::Value = match serde_json::from_slice(&stored_bytes) {
        Ok(value) => value,
        Err(e) => {
            return failure(format!(
                "Session destroy failed: corrupt stored session '{}': {}",
                session_id, e
            ));
        }
    };

    let raw_behavior = stored
        .get("session")
        .and_then(|session| session.get("Behavior").or_else(|| session.get("behavior")))
        .and_then(|behavior| behavior.as_str())
        .unwrap_or_default();
    let behavior = if raw_behavior.is_empty() {
        "release"
    } else {
        raw_behavior
    };
    if behavior != "release" && behavior != "delete" {
        return failure(format!(
            "Session destroy failed: unknown behavior '{}'",
            behavior
        ));
    }

    let idx_prefix = format!("kidx:{}:", session_id);
    let idx_rows = match read.scan_prefix(CF_CONSUL_SESSIONS, idx_prefix.as_bytes()) {
        Ok(rows) => rows,
        Err(e) => {
            return failure(format!("Session destroy failed to scan index: {}", e));
        }
    };
    let mut indexed_keys = Vec::new();
    for (idx_key_bytes, _) in idx_rows {
        let idx_key = String::from_utf8_lossy(&idx_key_bytes).into_owned();
        if !idx_key.starts_with(&idx_prefix) {
            continue;
        }
        let kv_key = idx_key[idx_prefix.len()..].to_string();
        indexed_keys.push((idx_key, kv_key));
    }

    let mut ops = Vec::new();
    ops.push(WriteOp::delete(
        CF_CONSUL_SESSIONS,
        session_id.as_bytes().to_vec(),
    ));

    for (idx_key, kv_key) in indexed_keys {
        let kv_bytes = match read.read(CF_CONSUL_KV, kv_key.as_bytes()) {
            Ok(bytes) => bytes,
            Err(e) => {
                return failure(format!(
                    "Session destroy failed to read '{}': {}",
                    kv_key, e
                ));
            }
        };

        if let Some(bytes) = kv_bytes {
            let mut stored_kv: serde_json::Value = match serde_json::from_slice(&bytes) {
                Ok(value) => value,
                Err(e) => {
                    return failure(format!(
                        "Session destroy failed: corrupt KV '{}': {}",
                        kv_key, e
                    ));
                }
            };
            let holder = stored_kv
                .get("pair")
                .and_then(|pair| pair.get("Session"))
                .and_then(|session| session.as_str())
                .unwrap_or_default();

            if holder == session_id {
                if behavior == "delete" {
                    ops.push(WriteOp::delete(CF_CONSUL_KV, kv_key.as_bytes().to_vec()));
                } else {
                    let Some(pair) = stored_kv
                        .get_mut("pair")
                        .and_then(|pair| pair.as_object_mut())
                    else {
                        return failure(format!(
                            "Session destroy failed: corrupt KV pair '{}'",
                            kv_key
                        ));
                    };
                    pair.remove("Session");
                    let updated = match serde_json::to_string(&stored_kv) {
                        Ok(json) => json,
                        Err(e) => {
                            return failure(format!(
                                "Session destroy failed to encode '{}': {}",
                                kv_key, e
                            ));
                        }
                    };
                    let rewritten = rewrite_kv_indexes_with(read, &kv_key, &updated, log_index);
                    ops.push(WriteOp::put(
                        CF_CONSUL_KV,
                        kv_key.as_bytes().to_vec(),
                        rewritten.into_bytes(),
                    ));
                }
            }
        }

        // Drop the index entry even when the KV entry was already gone or
        // re-acquired by another session; it no longer describes this holder.
        ops.push(WriteOp::delete(CF_CONSUL_SESSIONS, idx_key.into_bytes()));
    }

    SessionDestroyPlan {
        response: ConsulRaftResponse::success(),
        ops,
    }
}

fn apply_session_renew(
    db: &DB,
    session_id: &str,
    stored_session_json: &str,
    log_index: u64,
) -> ConsulRaftResponse {
    let json = rewrite_json_index(stored_session_json, log_index, false);
    match db.put_cf(cf_sessions(db), session_id.as_bytes(), json.as_bytes()) {
        Ok(_) => ConsulRaftResponse::success(),
        Err(e) => ConsulRaftResponse::failure(format!("Session renew failed: {}", e)),
    }
}

fn apply_session_cleanup_expired(
    db: &DB,
    expired_session_ids: Vec<String>,
    _log_index: u64,
) -> ConsulRaftResponse {
    let cf = cf_sessions(db);
    let mut batch = WriteBatch::default();
    for id in &expired_session_ids {
        batch.delete_cf(cf, id.as_bytes());
    }
    write_batch(db, batch, "Session cleanup expired")
}

// ============================================================================
// Helpers
// ============================================================================

/// Rewrite CreateIndex/ModifyIndex on a StoredKV JSON entry.
fn rewrite_kv_indexes(db: &DB, key: &str, stored_kv_json: &str, log_index: u64) -> String {
    let mut reader = crate::store::rocks::RocksReader::new(db);
    rewrite_kv_indexes_with(&mut reader, key, stored_kv_json, log_index)
}

/// Rewrite CreateIndex/ModifyIndex against an arbitrary read view.
fn rewrite_kv_indexes_with<R: crate::store::ConsulRead + ?Sized>(
    read: &mut R,
    key: &str,
    stored_kv_json: &str,
    log_index: u64,
) -> String {
    let mut val: serde_json::Value = match serde_json::from_str(stored_kv_json) {
        Ok(v) => v,
        Err(_) => return stored_kv_json.to_string(),
    };

    if let Some(pair) = val.get_mut("pair") {
        pair["ModifyIndex"] = serde_json::json!(log_index);

        let existing_create_index = get_existing_create_index(read, key);
        if let Some(ci) = existing_create_index {
            pair["CreateIndex"] = serde_json::json!(ci);
        } else {
            pair["CreateIndex"] = serde_json::json!(log_index);
        }
    }

    serde_json::to_string(&val).unwrap_or_else(|_| stored_kv_json.to_string())
}

/// Validate a session acquire against committed FSM state and rewrite indexes.
///
/// The client-side holder check in `try_put_and_acquire` is not sufficient:
/// two concurrent proposers can both observe a free key. Upstream performs the
/// check inside the state transaction, so the FSM must be authoritative too.
fn rewrite_acquire_indexes(
    db: &DB,
    key: &str,
    stored_kv_json: &str,
    session_id: &str,
    log_index: u64,
) -> Result<String, String> {
    let existing_bytes = db
        .get_cf(cf_kv(db), key.as_bytes())
        .map_err(|e| format!("KV acquire read failed for '{}': {}", key, e))?;

    let (existing_pair, create_index) = match existing_bytes.as_deref() {
        Some(bytes) => {
            let value: serde_json::Value = serde_json::from_slice(bytes)
                .map_err(|e| format!("Invalid stored KV for '{}': {}", key, e))?;
            let pair = value.get("pair").cloned();
            let index = pair
                .as_ref()
                .and_then(|p| p.get("CreateIndex"))
                .and_then(|v| v.as_u64());
            (pair, index)
        }
        None => (None, None),
    };

    let mut authoritative_lock_index = None;
    if let Some(pair) = existing_pair.as_ref() {
        let holder = pair
            .get("Session")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if !holder.is_empty() && holder != session_id {
            return Err(format!("Lock is held by session {}", holder));
        }
        if let Some(index) = pair.get("LockIndex").and_then(|v| v.as_u64()) {
            authoritative_lock_index = Some(if holder.is_empty() {
                index.saturating_add(1)
            } else {
                index
            });
        }
    }

    let mut value: serde_json::Value = serde_json::from_str(stored_kv_json)
        .map_err(|e| format!("Invalid acquired KV for '{}': {}", key, e))?;
    if let Some(pair) = value.get_mut("pair") {
        pair["CreateIndex"] = serde_json::json!(create_index.unwrap_or(log_index));
        pair["ModifyIndex"] = serde_json::json!(log_index);
        if let Some(index) = authoritative_lock_index {
            pair["LockIndex"] = serde_json::json!(index);
        }
    }
    serde_json::to_string(&value)
        .map_err(|e| format!("Failed to encode acquired KV for '{}': {}", key, e))
}

fn get_existing_create_index<R: crate::store::ConsulRead + ?Sized>(
    read: &mut R,
    key: &str,
) -> Option<u64> {
    let bytes = read.read(CF_CONSUL_KV, key.as_bytes()).ok()??;
    let val: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    val.get("pair")?.get("CreateIndex")?.as_u64()
}

/// Rewrite ModifyIndex (and optionally CreateIndex) on a generic JSON entry.
fn rewrite_json_index(json_str: &str, log_index: u64, set_create_index: bool) -> String {
    if let Ok(mut val) = serde_json::from_str::<serde_json::Value>(json_str) {
        val["ModifyIndex"] = serde_json::json!(log_index);
        if set_create_index {
            val["CreateIndex"] = serde_json::json!(log_index);
        }
        serde_json::to_string(&val).unwrap_or_else(|_| json_str.to_string())
    } else {
        json_str.to_string()
    }
}

fn write_batch(db: &DB, batch: WriteBatch, op: &str) -> ConsulRaftResponse {
    match db.write(batch) {
        Ok(_) => {
            debug!("Consul {}", op);
            ConsulRaftResponse::success()
        }
        Err(e) => {
            error!("Consul {} failed: {}", op, e);
            ConsulRaftResponse::failure(format!("{} failed: {}", op, e))
        }
    }
}

// ============================================================================
// Generic apply helpers for non-KV/Session column families
// ============================================================================

/// Write a JSON value to a column family, rewriting ModifyIndex = log_index.
fn apply_generic_put(
    db: &DB,
    cf_name: &str,
    key: &str,
    json_str: &str,
    log_index: u64,
) -> ConsulRaftResponse {
    let json = rewrite_json_index(json_str, log_index, false);
    let Some(cf) = db.cf_handle(cf_name) else {
        return ConsulRaftResponse::failure(format!("CF '{}' not found", cf_name));
    };
    match db.put_cf(cf, key.as_bytes(), json.as_bytes()) {
        Ok(_) => {
            debug!("Consul put {}:{}", cf_name, key);
            ConsulRaftResponse::success()
        }
        Err(e) => ConsulRaftResponse::failure(format!("put {}:{} failed: {}", cf_name, key, e)),
    }
}

/// Delete a key from a column family.
fn apply_generic_delete(db: &DB, cf_name: &str, key: &str, _log_index: u64) -> ConsulRaftResponse {
    let Some(cf) = db.cf_handle(cf_name) else {
        return ConsulRaftResponse::failure(format!("CF '{}' not found", cf_name));
    };
    match db.delete_cf(cf, key.as_bytes()) {
        Ok(_) => {
            debug!("Consul delete {}:{}", cf_name, key);
            ConsulRaftResponse::success()
        }
        Err(e) => ConsulRaftResponse::failure(format!("delete {}:{} failed: {}", cf_name, key, e)),
    }
}

// ============================================================================
// ACL token helpers — maintain both token::{secret_id} and the
// token_accessor::{accessor_id} index so AclStore::Persistent can read
// replicated tokens correctly on followers.
// ============================================================================

/// Write a token to RocksDB with the correct key layout:
/// `token::{secret_id}` → token JSON, `token_accessor::{accessor_id}` → secret_id.
fn apply_acl_token_put(
    db: &DB,
    accessor_id: &str,
    token_json: &str,
    log_index: u64,
) -> ConsulRaftResponse {
    // Extract secret_id from the token JSON so we can build the correct key.
    let secret_id = extract_secret_id_from_token_json(token_json);
    let json = rewrite_json_index(token_json, log_index, false);

    let Some(cf) = db.cf_handle(CF_CONSUL_ACL) else {
        return ConsulRaftResponse::failure(format!("CF '{}' not found", CF_CONSUL_ACL));
    };

    let token_key = format!("token::{}", secret_id);
    let index_key = format!("token_accessor::{}", accessor_id);

    match db.put_cf(cf, token_key.as_bytes(), json.as_bytes()) {
        Ok(_) => {
            if let Err(e) = db.put_cf(cf, index_key.as_bytes(), secret_id.as_bytes()) {
                error!("Failed to write ACL token accessor index: {}", e);
            }
            debug!("Consul ACL token put {}", token_key);
            ConsulRaftResponse::success()
        }
        Err(e) => ConsulRaftResponse::failure(format!("put ACL token failed: {}", e)),
    }
}

/// Same as `apply_acl_token_put` but extracts accessor_id from the JSON too
/// (used by ACLBootstrap where accessor_id is not a separate field).
fn apply_acl_token_put_from_json(db: &DB, token_json: &str, log_index: u64) -> ConsulRaftResponse {
    let parsed: serde_json::Value = match serde_json::from_str(token_json) {
        Ok(v) => v,
        Err(e) => {
            return ConsulRaftResponse::failure(format!("invalid token JSON: {}", e));
        }
    };
    let accessor_id = parsed["AccessorID"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let secret_id = parsed["SecretID"].as_str().unwrap_or_default().to_string();
    if accessor_id.is_empty() || secret_id.is_empty() {
        return ConsulRaftResponse::failure(
            "missing accessor_id or secret_id in token JSON".to_string(),
        );
    }
    apply_acl_token_put(db, &accessor_id, token_json, log_index)
}

/// Delete a token from RocksDB by accessor_id.
/// Looks up the accessor index to find the secret_id, then deletes both keys.
fn apply_acl_token_delete(db: &DB, accessor_id: &str, _log_index: u64) -> ConsulRaftResponse {
    let Some(cf) = db.cf_handle(CF_CONSUL_ACL) else {
        return ConsulRaftResponse::failure(format!("CF '{}' not found", CF_CONSUL_ACL));
    };

    let index_key = format!("token_accessor::{}", accessor_id);

    // Try the index first (O(1)).
    let secret_id = db
        .get_cf(cf, index_key.as_bytes())
        .ok()
        .flatten()
        .and_then(|v| String::from_utf8(v).ok())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            // Fallback: scan token:: prefix to find a token with matching accessor_id.
            let prefix = b"token::";
            let iter = db.iterator_cf(
                cf,
                rocksdb::IteratorMode::From(prefix, rocksdb::Direction::Forward),
            );
            for item in iter.flatten() {
                let (key_bytes, value_bytes) = item;
                if !key_bytes.starts_with(prefix) {
                    break;
                }
                // Skip token_accessor:: entries
                if key_bytes.starts_with(b"token_accessor::") {
                    continue;
                }
                if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&value_bytes)
                    && val["AccessorID"].as_str() == Some(accessor_id)
                {
                    let key_str = String::from_utf8_lossy(&key_bytes);
                    return Some(key_str.strip_prefix("token::").unwrap_or("").to_string());
                }
            }
            None
        });

    match secret_id {
        Some(sid) => {
            let token_key = format!("token::{}", sid);
            if let Err(e) = db.delete_cf(cf, token_key.as_bytes()) {
                return ConsulRaftResponse::failure(format!("delete ACL token failed: {}", e));
            }
            let _ = db.delete_cf(cf, index_key.as_bytes());
            debug!("Consul ACL token delete {}", token_key);
            ConsulRaftResponse::success()
        }
        None => {
            // Token not found — still succeed (idempotent delete).
            debug!("Consul ACL token delete (not found): {}", accessor_id);
            ConsulRaftResponse::success()
        }
    }
}

/// Extract the SecretID field from a serialized AclToken JSON.
fn extract_secret_id_from_token_json(token_json: &str) -> String {
    serde_json::from_str::<serde_json::Value>(token_json)
        .ok()
        .and_then(|v| v["SecretID"].as_str().map(|s| s.to_string()))
        .unwrap_or_default()
}

fn compute_checksum(data: &[u8]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hasher.write(data);
    hasher.finish()
}

// ============================================================================
// ConsulRaftWriter — adapter from core RaftNode to Consul write interface
// ============================================================================

/// Thin adapter that wraps the core `RaftNode` and exposes the same
/// `write()` / `write_with_index()` interface for Consul write operations.
///
/// Internally converts `ConsulRaftRequest` → `RaftRequest::PluginWrite` and
/// sends it through the unified Raft group.
#[derive(Clone)]
pub struct ConsulRaftWriter {
    core_raft: Arc<RaftNode>,
}

/// Convert a core Raft response without losing the state machine's payload.
///
/// The FSM returns `data` for operations whose result is not just a boolean
/// (e.g. `KVTransaction` returns the whole `TxnResult`). Collapsing every
/// success to `ConsulRaftResponse::success()` silently empties that payload
/// and makes cluster-mode writes such as `/v1/txn` fail with 503 even though
/// the entry was committed on every node.
fn consul_response_from_raft(resp: RaftResponse) -> ConsulRaftResponse {
    ConsulRaftResponse {
        success: resp.success,
        data: resp.data,
        message: resp.message,
    }
}

/// Inverse conversion at the FSM boundary; the same payload must survive.
fn raft_response_from_consul(resp: ConsulRaftResponse) -> RaftResponse {
    RaftResponse {
        success: resp.success,
        data: resp.data,
        message: resp.message,
    }
}

impl ConsulRaftWriter {
    /// The `new` associated function.
    pub fn new(core_raft: Arc<RaftNode>) -> Self {
        Self { core_raft }
    }

    /// Write a Consul request through the core Raft and return the response
    /// along with the Raft log index.
    pub async fn write_with_index(
        &self,
        request: ConsulRaftRequest,
    ) -> Result<(ConsulRaftResponse, u64), Box<dyn std::error::Error + Send + Sync>> {
        let op_type = request.op_type().to_string();
        let payload = serde_json::to_vec(&request)?;

        let raft_request = RaftRequest::PluginWrite {
            plugin_id: CONSUL_PLUGIN_ID.to_string(),
            op_type,
            payload,
        };

        let (resp, log_index) = self.core_raft.write_with_index(raft_request).await?;

        Ok((consul_response_from_raft(resp), log_index))
    }

    /// Write without returning the log index (convenience method).
    pub async fn write(
        &self,
        request: ConsulRaftRequest,
    ) -> Result<ConsulRaftResponse, Box<dyn std::error::Error + Send + Sync>> {
        let (resp, _) = self.write_with_index(request).await?;
        Ok(resp)
    }

    /// Check whether this node is currently the Raft leader.
    ///
    /// Callers use this to gate leader-only background tasks (e.g. session
    /// TTL expiration sweep) so that exactly one node decides when a
    /// committed state change should happen. The actual mutation still
    /// flows through `write`, which replicates the decision to followers.
    pub fn is_leader(&self) -> bool {
        self.core_raft.is_leader()
    }

    /// Satisfy a linearizable read — wait until this node has applied all
    /// entries committed at the time of the call.
    ///
    /// Used by Consul `?consistent` query mode. Only succeeds on the leader;
    /// followers get a `ForwardToLeader` error because openraft's
    /// `ensure_linearizable` can only be invoked on the leader. Callers
    /// should detect the error and either forward the HTTP request or
    /// emit an HTTP 307 redirect to the leader's address.
    pub async fn linearizable_read(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.core_raft.linearizable_read().await
    }

    /// Get the current Raft leader's address, if known.
    /// Used by consistent-read redirect path.
    pub fn leader_addr(&self) -> Option<String> {
        self.core_raft.leader_addr()
    }

    /// Get this node's own Raft listener address.
    ///
    /// Read forwarding uses the port delta between the leader's address and
    /// this address to derive the leader's Consul HTTP port. Taking the real
    /// address avoids depending on any assumed `main_port - 1000` derivation.
    pub fn local_addr(&self) -> &str {
        self.core_raft.addr()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raft::apply_hook::ConsulApplyHook;

    use serde_json::{Value, json};
    use std::time::Duration;

    use crate::kv::{KVTxnOp, TxnOp, TxnResult, open_temp_consul_db};

    /// A hook that tries to take the slot's write lock from inside dispatch.
    /// It can only succeed if the `try_read` guard was dropped first.
    struct GuardProbeHook {
        slot: SharedConsulApplyHook,
        observed: Arc<std::sync::Mutex<bool>>,
    }

    impl ConsulApplyHook for GuardProbeHook {
        fn on_acl_change(&self) {
            *self.observed.lock().unwrap() = self.slot.try_write().is_ok();
        }
    }

    #[test]
    fn apply_hook_guard_is_dropped_before_dispatch() {
        let (db, _dir) = open_temp_consul_db();
        let handler = ConsulRaftPluginHandler::new(ConsulTableIndex::new());
        let slot = handler.apply_hook();
        let observed = Arc::new(std::sync::Mutex::new(false));
        let hook = Arc::new(GuardProbeHook {
            slot: slot.clone(),
            observed: observed.clone(),
        });
        *slot
            .try_write()
            .unwrap_or_else(|_| panic!("hook slot must be free")) = Some(hook);

        let request = ConsulRaftRequest::ACLPolicySet {
            id: "probe-policy".to_string(),
            policy_json: "{}".to_string(),
        };
        let payload = serde_json::to_vec(&request).expect("serialize request");
        let response = handler.apply(&db, "ACLPolicySet", &payload, 1);
        assert!(response.success, "ACLPolicySet must succeed");
        assert!(
            *observed.lock().unwrap(),
            "hook dispatch must not hold the slot read guard"
        );
    }

    struct CatalogOrderProbeHook {
        table_index: ConsulTableIndex,
        observed: Arc<std::sync::Mutex<(u64, bool)>>,
    }

    impl crate::raft::apply_hook::ConsulApplyHook for CatalogOrderProbeHook {
        fn on_catalog_register(&self, key: &str, _registration_json: &str) {
            let index_at_hook = self.table_index.current_index(ConsulTable::Catalog);
            let view_ready = key == "public/order-svc/order-svc-1";
            *self.observed.lock().unwrap() = (index_at_hook, view_ready);
        }
    }

    #[test]
    fn catalog_index_is_published_after_apply_hook() {
        let (db, _dir) = open_temp_consul_db();
        let table_index = ConsulTableIndex::new();
        let handler = ConsulRaftPluginHandler::new(table_index.clone());
        let observed = Arc::new(std::sync::Mutex::new((0, false)));
        let slot = handler.apply_hook();
        *slot
            .try_write()
            .unwrap_or_else(|_| panic!("hook slot must be free")) =
            Some(Arc::new(CatalogOrderProbeHook {
                table_index: table_index.clone(),
                observed: observed.clone(),
            }));

        let request = ConsulRaftRequest::CatalogRegister {
            key: "public/order-svc/order-svc-1".to_string(),
            registration_json: "{}".to_string(),
        };
        let payload = serde_json::to_vec(&request).expect("serialize request");
        let response = handler.apply(&db, "CatalogRegister", &payload, 77);
        assert!(response.success, "CatalogRegister must succeed");

        let (index_at_hook, view_ready) = *observed.lock().unwrap();
        assert!(view_ready, "apply hook must receive the registration");
        assert_eq!(
            index_at_hook, 1,
            "table index must NOT be published before the hook updates the read view"
        );
        assert_eq!(
            table_index.current_index(ConsulTable::Catalog),
            77,
            "table index must be published after the hook returns"
        );
    }

    #[tokio::test]
    async fn catalog_raft_apply_wakes_only_the_registered_service() {
        let (db, _dir) = open_temp_consul_db();
        let table_index = ConsulTableIndex::new();
        let handler = ConsulRaftPluginHandler::new(table_index.clone());
        let request = ConsulRaftRequest::CatalogRegister {
            key: "public/order-svc/order-svc-1".to_string(),
            registration_json: "{}".to_string(),
        };
        let payload = serde_json::to_vec(&request).expect("serialize request");

        let other = {
            let idx = table_index.clone();
            tokio::spawn(async move {
                idx.wait_for_catalog_service_change(
                    "other-svc",
                    1,
                    Some(Duration::from_millis(120)),
                )
                .await
            })
        };
        tokio::time::sleep(Duration::from_millis(10)).await;

        let response = handler.apply(&db, "CatalogRegister", &payload, 77);
        assert!(response.success, "CatalogRegister must succeed");
        assert!(
            table_index
                .wait_for_catalog_service_change("order-svc", 1, Some(Duration::from_millis(120)))
                .await,
            "registered service watcher must wake after FSM apply"
        );
        assert!(
            !other.await.unwrap(),
            "unrelated service watcher must not be woken by CatalogRegister"
        );
    }

    #[test]
    fn apply_kv_put_persists_index_table_and_body_index() {
        let (db, _dir) = open_temp_consul_db();
        let index = ConsulTableIndex::new();
        index.attach_db(db.clone()).unwrap();

        let stored = serde_json::json!({
            "pair": {
                "Key": "persist/key",
                "Value": "v",
                "Flags": 0,
                "CreateIndex": 1,
                "ModifyIndex": 1,
                "LockIndex": 0,
                "Session": ""
            }
        })
        .to_string();

        let response = apply_consul_request(
            &db,
            &index,
            ConsulRaftRequest::KVPut {
                key: "persist/key".to_string(),
                stored_kv_json: stored,
                session_index_key: None,
            },
            42,
        );
        assert!(response.success);

        let bytes = db
            .get_cf(cf_kv(&db), b"persist/key")
            .unwrap()
            .expect("committed KV must exist");
        let stored: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(stored["pair"]["ModifyIndex"], 42);

        let restored = ConsulTableIndex::new();
        restored.attach_db(db).unwrap();
        assert_eq!(restored.current_index(ConsulTable::KVS), 42);
    }

    #[test]
    fn snapshot_install_restores_table_indexes() {
        let (db, _dir) = open_temp_consul_db();
        let index = ConsulTableIndex::new();
        index.attach_db(db.clone()).unwrap();
        index.update(ConsulTable::KVS, 88);
        index.update(ConsulTable::Catalog, 41);

        let handler = ConsulRaftPluginHandler::new(index);
        let snapshot = handler.build_snapshot(&db).expect("build snapshot");

        let (follower_db, _follower_dir) = open_temp_consul_db();
        let follower_index = ConsulTableIndex::new();
        let follower_handler = ConsulRaftPluginHandler::new(follower_index.clone());
        follower_handler
            .install_snapshot(&follower_db, &snapshot)
            .expect("install snapshot");

        assert_eq!(follower_index.current_index(ConsulTable::KVS), 88);
        assert_eq!(follower_index.current_index(ConsulTable::Catalog), 41);
    }

    #[test]
    fn apply_hook_guard_is_not_held_across_dispatch() {
        let src = include_str!("plugin_handler.rs");
        let hook_src = include_str!("apply_hook.rs");
        let tests_start = src
            .find("#[cfg(test)]\nmod tests")
            .expect("tests module must exist");
        let production = &src[..tests_start];
        let apply = production
            .find("fn apply(&self, db: &DB")
            .expect("RaftPluginHandler::apply must exist");
        let apply_end = production
            .find("fn build_snapshot(&self, db: &DB")
            .expect("build_snapshot must exist");
        let body = &production[apply..apply_end];
        assert!(
            body.contains("current_apply_hook(&self.apply_hook)"),
            "hook resolution must go through the blocking, fail-closed resolver"
        );
        assert!(
            !body.contains("try_read") && !body.contains("try_read().ok()"),
            "a contended slot must never silently drop a committed notification"
        );
        assert!(
            body.contains("let hook = if consul_resp.success && hook_dispatch.is_some()"),
            "hook resolution must stay gated on success and dispatch"
        );
        assert!(
            hook_src.contains("Arc<std::sync::RwLock<Option<Arc<dyn ConsulApplyHook>>>>"),
            "the slot must stay a synchronous lock (apply runs on the blocking pool)"
        );
        assert!(
            hook_src.contains("pub fn current_apply_hook(") && hook_src.contains("guard.clone()"),
            "the resolver must clone the owned Arc out before the guard is dropped"
        );
    }

    /// Reverting to `try_read().ok()` (or any other fail-open read) drops the
    /// committed notification whenever a startup writer holds the slot. This
    /// test holds the write lock and proves the reader *waits* and then sees
    /// the installed hook instead of returning `None`.
    #[test]
    fn contended_slot_read_waits_for_the_writer() {
        use super::super::apply_hook::{current_apply_hook, install_apply_hook};
        use std::time::Duration;

        let slot = new_shared_hook();
        install_apply_hook(
            &slot,
            Arc::new(GuardProbeHook {
                slot: slot.clone(),
                observed: Arc::new(std::sync::Mutex::new(false)),
            }),
        );

        let write_guard = slot.write().expect("slot uncontended before the test");
        let reader_slot = slot.clone();
        let resolved = std::thread::scope(|scope| {
            let reader = scope.spawn(move || current_apply_hook(&reader_slot));
            std::thread::sleep(Duration::from_millis(50));
            assert!(
                !reader.is_finished(),
                "a blocking read must wait for the writer, not fail fast"
            );
            drop(write_guard);
            reader.join().expect("reader thread")
        });
        assert!(
            resolved.is_some(),
            "contention must not silently drop the installed hook"
        );
    }

    /// The helper-level test above only proves the resolver blocks. This one
    /// goes through `RaftPluginHandler::apply`, so reverting the resolution to
    /// a fail-open read is caught exactly where a committed notification is
    /// produced and could be lost.
    #[test]
    fn committed_notification_survives_a_contended_slot() {
        use super::super::apply_hook::install_apply_hook;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        struct FlagHook {
            called: Arc<AtomicBool>,
        }

        impl ConsulApplyHook for FlagHook {
            fn on_acl_change(&self) {
                self.called.store(true, Ordering::SeqCst);
            }
        }

        let (db, _dir) = open_temp_consul_db();
        let handler = ConsulRaftPluginHandler::new(ConsulTableIndex::new());
        let slot = handler.apply_hook();
        let called = Arc::new(AtomicBool::new(false));
        install_apply_hook(
            &slot,
            Arc::new(FlagHook {
                called: called.clone(),
            }),
        );

        let request = ConsulRaftRequest::ACLPolicySet {
            id: "contended-policy".to_string(),
            policy_json: "{}".to_string(),
        };
        let payload = serde_json::to_vec(&request).expect("serialize request");

        let write_guard = slot.write().expect("slot uncontended before the test");
        let response = std::thread::scope(|scope| {
            let reader = scope.spawn(|| handler.apply(&db, "ACLPolicySet", &payload, 1));
            std::thread::sleep(Duration::from_millis(50));
            assert!(
                !reader.is_finished(),
                "apply must wait for the writer, not fail open on a contended slot"
            );
            drop(write_guard);
            reader.join().expect("apply thread")
        });
        assert!(response.success, "ACLPolicySet must succeed");
        assert!(
            called.load(Ordering::SeqCst),
            "a committed ACL change must still notify the hook under contention"
        );
    }

    fn stored_json(session: Option<&str>, lock_index: u64, create_index: u64) -> String {
        let mut pair = json!({
            "Key": "lock/key",
            "CreateIndex": create_index,
            "ModifyIndex": create_index,
            "LockIndex": lock_index,
            "Flags": 0u64,
        });
        if let Some(session_id) = session {
            pair["Session"] = json!(session_id);
        }
        json!({
            "pair": pair,
            "created_at": 1i64,
            "modified_at": 1i64,
        })
        .to_string()
    }

    fn committed_kv(db: &DB, key: &str) -> Value {
        let bytes = db
            .get_cf(cf_kv(db), key.as_bytes())
            .expect("read committed KV")
            .expect("KV exists");
        serde_json::from_slice(&bytes).expect("valid stored KV JSON")
    }

    #[test]
    fn apply_kv_acquire_rejects_key_held_by_another_session() {
        let (db, _dir) = open_temp_consul_db();
        let key = "lock/key";
        db.put_cf(
            cf_kv(&db),
            key.as_bytes(),
            stored_json(Some("session-1"), 3, 10).as_bytes(),
        )
        .expect("seed held KV");

        let response = apply_kv_acquire_session(
            &db,
            key,
            "session-2",
            &stored_json(Some("session-2"), 99, 10),
            42,
        );

        assert!(!response.success);
        let stored = committed_kv(&db, key);
        assert_eq!(stored["pair"]["Session"], "session-1");
        assert_eq!(stored["pair"]["LockIndex"], 3);
        assert_eq!(stored["pair"]["ModifyIndex"], 10);
        assert!(
            db.get_cf(cf_sessions(&db), b"kidx:session-2:lock/key")
                .expect("read session index")
                .is_none()
        );
    }

    #[test]
    fn apply_kv_acquire_is_reentrant_for_holding_session() {
        let (db, _dir) = open_temp_consul_db();
        let key = "lock/key";
        db.put_cf(
            cf_kv(&db),
            key.as_bytes(),
            stored_json(Some("session-1"), 3, 10).as_bytes(),
        )
        .expect("seed held KV");

        let response = apply_kv_acquire_session(
            &db,
            key,
            "session-1",
            &stored_json(Some("session-1"), 99, 10),
            42,
        );

        assert!(response.success);
        let stored = committed_kv(&db, key);
        assert_eq!(stored["pair"]["Session"], "session-1");
        assert_eq!(stored["pair"]["LockIndex"], 3);
        assert_eq!(stored["pair"]["CreateIndex"], 10);
        assert_eq!(stored["pair"]["ModifyIndex"], 42);
    }

    #[test]
    fn apply_kv_acquire_bumps_lock_index_for_free_key() {
        let (db, _dir) = open_temp_consul_db();
        let key = "lock/key";
        db.put_cf(
            cf_kv(&db),
            key.as_bytes(),
            stored_json(None, 3, 10).as_bytes(),
        )
        .expect("seed free KV");

        let response = apply_kv_acquire_session(
            &db,
            key,
            "session-2",
            &stored_json(Some("session-2"), 99, 10),
            42,
        );

        assert!(response.success);
        let stored = committed_kv(&db, key);
        assert_eq!(stored["pair"]["Session"], "session-2");
        assert_eq!(stored["pair"]["LockIndex"], 4);
        assert_eq!(stored["pair"]["CreateIndex"], 10);
        assert_eq!(stored["pair"]["ModifyIndex"], 42);
    }

    #[test]
    fn apply_kv_acquire_fails_closed_on_corrupt_committed_state() {
        let (db, _dir) = open_temp_consul_db();
        let key = "lock/key";
        db.put_cf(cf_kv(&db), key.as_bytes(), b"not-json")
            .expect("seed corrupt KV");

        let response = apply_kv_acquire_session(
            &db,
            key,
            "session-1",
            &stored_json(Some("session-1"), 1, 10),
            42,
        );

        assert!(!response.success);
        let bytes = db
            .get_cf(cf_kv(&db), key.as_bytes())
            .expect("read committed KV")
            .expect("KV exists");
        assert_eq!(bytes, b"not-json");
    }

    #[test]
    fn apply_kv_cas_delete_rejects_stale_index() {
        let (db, _dir) = open_temp_consul_db();
        let key = "lock/key";
        db.put_cf(
            cf_kv(&db),
            key.as_bytes(),
            stored_json(Some("session-1"), 3, 10).as_bytes(),
        )
        .expect("seed KV");

        let response = apply_kv_cas_delete(&db, key, 9);

        assert!(!response.success);
        committed_kv(&db, key);
    }

    #[test]
    fn apply_kv_cas_delete_removes_matching_key_and_session_index() {
        let (db, _dir) = open_temp_consul_db();
        let key = "lock/key";
        db.put_cf(
            cf_kv(&db),
            key.as_bytes(),
            stored_json(Some("session-1"), 3, 10).as_bytes(),
        )
        .expect("seed KV");
        db.put_cf(cf_sessions(&db), b"kidx:session-1:lock/key", b"")
            .expect("seed session index");

        let response = apply_kv_cas_delete(&db, key, 10);

        assert!(response.success);
        assert!(
            db.get_cf(cf_kv(&db), key.as_bytes())
                .expect("read KV")
                .is_none()
        );
        assert!(
            db.get_cf(cf_sessions(&db), b"kidx:session-1:lock/key")
                .expect("read session index")
                .is_none()
        );
    }

    #[test]
    fn apply_kv_cas_delete_zero_index_on_missing_key_is_success_noop() {
        let (db, _dir) = open_temp_consul_db();

        let response = apply_kv_cas_delete(&db, "missing/key", 0);

        assert!(response.success);
    }

    #[test]
    fn apply_kv_cas_delete_fails_closed_on_corrupt_committed_state() {
        let (db, _dir) = open_temp_consul_db();
        let key = "lock/key";
        db.put_cf(cf_kv(&db), key.as_bytes(), b"not-json")
            .expect("seed corrupt KV");

        let response = apply_kv_cas_delete(&db, key, 0);

        assert!(!response.success);
        let bytes = db
            .get_cf(cf_kv(&db), key.as_bytes())
            .expect("read committed KV")
            .expect("KV exists");
        assert_eq!(bytes, b"not-json");
    }

    fn stored_session_json(behavior: &str) -> String {
        json!({
            "session": {
                "ID": "session-1",
                "Behavior": behavior,
            },
            "created_at_unix": 1u64,
            "ttl_secs": 0u64,
            "last_renewed_unix": 1u64,
        })
        .to_string()
    }

    fn seed_locked_session(db: &DB, behavior: &str) {
        db.put_cf(
            cf_sessions(db),
            b"session-1",
            stored_session_json(behavior).as_bytes(),
        )
        .expect("seed session");
        db.put_cf(
            cf_kv(db),
            b"lock/key",
            stored_json(Some("session-1"), 3, 10).as_bytes(),
        )
        .expect("seed held KV");
        db.put_cf(cf_sessions(db), b"kidx:session-1:lock/key", b"")
            .expect("seed session index");
    }

    #[test]
    fn apply_session_destroy_delete_removes_locked_key_and_index() {
        let (db, _dir) = open_temp_consul_db();
        seed_locked_session(&db, "delete");

        let response = apply_session_destroy(&db, "session-1", 42);

        assert!(response.success);
        assert!(
            db.get_cf(cf_kv(&db), b"lock/key")
                .expect("read KV")
                .is_none()
        );
        assert!(
            db.get_cf(cf_sessions(&db), b"kidx:session-1:lock/key")
                .expect("read session index")
                .is_none()
        );
        assert!(
            db.get_cf(cf_sessions(&db), b"session-1")
                .expect("read session")
                .is_none()
        );
    }

    #[test]
    fn apply_session_destroy_release_keeps_key_and_clears_holder() {
        let (db, _dir) = open_temp_consul_db();
        seed_locked_session(&db, "release");

        let response = apply_session_destroy(&db, "session-1", 42);

        assert!(response.success);
        let stored = committed_kv(&db, "lock/key");
        assert!(stored["pair"].get("Session").is_none());
        assert_eq!(stored["pair"]["ModifyIndex"], 42);
        assert_eq!(stored["pair"]["CreateIndex"], 10);
        assert!(
            db.get_cf(cf_sessions(&db), b"kidx:session-1:lock/key")
                .expect("read session index")
                .is_none()
        );
        assert!(
            db.get_cf(cf_sessions(&db), b"session-1")
                .expect("read session")
                .is_none()
        );
    }

    #[test]
    fn apply_session_destroy_rejects_unknown_behavior() {
        let (db, _dir) = open_temp_consul_db();
        seed_locked_session(&db, "bogus");

        let response = apply_session_destroy(&db, "session-1", 42);

        assert!(!response.success);
        assert!(
            db.get_cf(cf_sessions(&db), b"session-1")
                .expect("read session")
                .is_some()
        );
        committed_kv(&db, "lock/key");
    }

    #[test]
    fn apply_session_destroy_fails_closed_on_corrupt_session() {
        let (db, _dir) = open_temp_consul_db();
        seed_locked_session(&db, "delete");
        db.put_cf(cf_sessions(&db), b"session-1", b"not-json")
            .expect("seed corrupt session");

        let response = apply_session_destroy(&db, "session-1", 42);

        assert!(!response.success);
        let bytes = db
            .get_cf(cf_sessions(&db), b"session-1")
            .expect("read session")
            .expect("session exists");
        assert_eq!(bytes, b"not-json");
        committed_kv(&db, "lock/key");
    }

    #[test]
    fn apply_session_destroy_advances_kvs_watch_index() {
        let (db, _dir) = open_temp_consul_db();
        seed_locked_session(&db, "delete");
        let table_index = ConsulTableIndex::new();

        let response = apply_consul_request(
            &db,
            &table_index,
            ConsulRaftRequest::SessionDestroy {
                session_id: "session-1".to_string(),
            },
            42,
        );

        assert!(response.success);
        assert_eq!(table_index.current_index(ConsulTable::Sessions), 42);
        assert_eq!(table_index.current_index(ConsulTable::KVS), 42);
    }

    #[test]
    fn apply_session_destroy_does_not_touch_key_reacquired_by_another_session() {
        let (db, _dir) = open_temp_consul_db();
        seed_locked_session(&db, "delete");
        db.put_cf(
            cf_kv(&db),
            b"lock/key",
            stored_json(Some("session-2"), 4, 10).as_bytes(),
        )
        .expect("reacquire KV for another session");

        let response = apply_session_destroy(&db, "session-1", 42);

        assert!(response.success);
        let stored = committed_kv(&db, "lock/key");
        assert_eq!(stored["pair"]["Session"], "session-2");
        assert_eq!(stored["pair"]["LockIndex"], 4);
        assert!(
            db.get_cf(cf_sessions(&db), b"kidx:session-1:lock/key")
                .expect("read session index")
                .is_none()
        );
    }

    fn txn_op(
        verb: &str,
        key: &str,
        value: Option<&str>,
        index: Option<u64>,
        session: Option<&str>,
    ) -> TxnOp {
        use base64::{Engine, engine::general_purpose::STANDARD as BASE64};

        TxnOp {
            kv: Some(KVTxnOp {
                verb: verb.to_string(),
                key: key.to_string(),
                value: value.map(|value| BASE64.encode(value.as_bytes())),
                flags: None,
                index,
                session: session.map(str::to_string),
            }),
            ..Default::default()
        }
    }

    fn txn_stored_json(key: &str, modify_index: u64) -> String {
        json!({
            "pair": {
                "Key": key,
                "CreateIndex": modify_index,
                "ModifyIndex": modify_index,
                "LockIndex": 0u64,
                "Flags": 0u64,
            },
            "created_at": 1i64,
            "modified_at": 1i64,
        })
        .to_string()
    }

    #[test]
    fn apply_kv_transaction_commits_every_write_with_one_index() {
        let (db, _dir) = open_temp_consul_db();
        let ops = vec![
            txn_op("set", "txn/a", Some("a"), None, None),
            txn_op("set", "txn/b", Some("b"), None, None),
        ];

        let response = apply_kv_transaction(&db, &ops, 42);

        assert!(response.success);
        let result: TxnResult =
            serde_json::from_slice(response.data.expect("transaction result data").as_slice())
                .expect("decode transaction result");
        assert!(result.errors.is_none());
        assert_eq!(committed_kv(&db, "txn/a")["pair"]["ModifyIndex"], 42);
        assert_eq!(committed_kv(&db, "txn/b")["pair"]["ModifyIndex"], 42);
    }

    #[test]
    fn apply_kv_transaction_rolls_back_the_whole_batch_on_conflict() {
        let (db, _dir) = open_temp_consul_db();
        db.put_cf(
            cf_kv(&db),
            b"txn/seed",
            txn_stored_json("txn/seed", 10).as_bytes(),
        )
        .expect("seed key");
        let ops = vec![
            txn_op("set", "txn/new", Some("value"), None, None),
            txn_op("delete-cas", "txn/seed", None, Some(9), None),
        ];

        let response = apply_kv_transaction(&db, &ops, 43);

        assert!(!response.success);
        let result: TxnResult =
            serde_json::from_slice(response.data.expect("transaction result data").as_slice())
                .expect("decode transaction result");
        assert!(result.errors.is_some());
        assert!(result.results.is_none());
        assert!(
            db.get_cf(cf_kv(&db), b"txn/new")
                .expect("read new key")
                .is_none()
        );
        assert_eq!(committed_kv(&db, "txn/seed")["pair"]["ModifyIndex"], 10);
    }

    #[test]
    fn apply_kv_transaction_advances_watch_index_only_on_success() {
        let (db, _dir) = open_temp_consul_db();
        let table_index = ConsulTableIndex::new();
        let success = ConsulRaftRequest::KVTransaction {
            ops: vec![txn_op("set", "txn/ok", Some("v"), None, None)],
        };

        let response = apply_consul_request(&db, &table_index, success, 50);
        assert!(response.success);
        assert_eq!(table_index.current_index(ConsulTable::KVS), 50);

        let conflict = ConsulRaftRequest::KVTransaction {
            ops: vec![txn_op("check-index", "txn/ok", None, Some(999), None)],
        };
        let response = apply_consul_request(&db, &table_index, conflict, 51);
        assert!(!response.success);
        assert_eq!(table_index.current_index(ConsulTable::KVS), 50);
    }

    #[test]
    fn writer_preserves_fsm_result_data_and_message() {
        // KVTransaction is the reason this exists: its FSM result carries the
        // TxnResult in `data`. Dropping it makes the HTTP /v1/txn handler
        // report "transaction response missing result data" -> 503 on cluster.
        let payload = br#"{"Results":[],"Errors":null}"#.to_vec();
        let ok = consul_response_from_raft(RaftResponse {
            success: true,
            data: Some(payload.clone()),
            message: None,
        });
        assert!(ok.success);
        assert_eq!(ok.data, Some(payload.clone()));
        assert_eq!(ok.message, None);

        let failed = consul_response_from_raft(RaftResponse {
            success: false,
            data: Some(vec![1, 2, 3]),
            message: Some("CAS conflict".to_string()),
        });
        assert!(!failed.success);
        assert_eq!(failed.data, Some(vec![1, 2, 3]));
        assert_eq!(failed.message.as_deref(), Some("CAS conflict"));

        // The FSM -> core Raft conversion must not drop the same payload.
        let round_trip = raft_response_from_consul(ConsulRaftResponse {
            success: true,
            data: Some(payload.clone()),
            message: None,
        });
        assert!(round_trip.success);
        assert_eq!(round_trip.data, Some(payload.clone()));
    }

    #[test]
    fn hybrid_db_backed_handler_excludes_db_cfs_from_snapshots() {
        let handler = ConsulRaftPluginHandler::with_db_backed_cfs(ConsulTableIndex::new(), true);
        let cfs = handler.column_families();
        assert_eq!(handler.snapshot_column_families(), cfs);
        for cf in DB_BACKED_COLUMN_FAMILIES {
            assert!(
                !cfs.contains(&cf.to_string()),
                "DB-backed CF {cf} must not be restored by Raft snapshots"
            );
        }
        assert!(cfs.contains(&CF_CONSUL_CATALOG.to_string()));
        assert!(cfs.contains(&CF_CONSUL_HEALTH_CHECKS.to_string()));

        let all = ConsulRaftPluginHandler::new(ConsulTableIndex::new()).column_families();
        assert_eq!(all.len(), CONSUL_COLUMN_FAMILIES.len());
    }

    #[test]
    fn hybrid_db_backed_handler_rejects_db_cf_apply_and_keeps_raft_apply() {
        let (db, _dir) = open_temp_consul_db();
        let handler = ConsulRaftPluginHandler::with_db_backed_cfs(ConsulTableIndex::new(), true);

        let kv_request = ConsulRaftRequest::KVPut {
            key: "db-owned/key".to_string(),
            stored_kv_json: "{}".to_string(),
            session_index_key: None,
        };
        let payload = serde_json::to_vec(&kv_request).unwrap();
        let resp = handler.apply(&db, "KVPut", &payload, 1);
        assert!(!resp.success, "DB-backed KVPut must never apply to RocksDB");
        let cf = db.cf_handle(CF_CONSUL_KV).unwrap();
        assert!(db.get_cf(cf, b"db-owned/key").unwrap().is_none());

        let catalog_request = ConsulRaftRequest::CatalogDeregister {
            key: "default/svc/svc-1".to_string(),
        };
        let payload = serde_json::to_vec(&catalog_request).unwrap();
        let resp = handler.apply(&db, "CatalogDeregister", &payload, 2);
        assert!(resp.success, "catalog/health state stays Raft-replicated");
    }
}
