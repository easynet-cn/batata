use std::sync::Arc;
/// Per-table index tracking for Consul blocking queries and X-Consul-Index headers.
///
/// Matches Consul's original architecture where each data table (kvs, sessions,
/// catalog, etc.) has its own high water mark derived from the Raft log index.
///
/// Blocking queries only wake when the **relevant table** changes, not on
/// any write — this is the key difference from the previous global counter.
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use dashmap::DashMap;
use rocksdb::DB;
use tokio::sync::watch;

use crate::constants::{CF_CONSUL_INDEXES, CF_CONSUL_KV};

/// Prefix for durable KV graveyard rows inside the `consul_indexes` CF.
/// Kept separate from the fixed `ConsulTable::ALL` keys so table restore never
/// confuses a tombstone with a table high-water mark.
const KV_TOMBSTONE_PREFIX: &str = "kvs_tombstone:";

/// Maximum blocking query wait time (10 minutes, consistent with Consul).
const MAX_BLOCKING_WAIT: Duration = Duration::from_secs(600);

/// Default blocking query wait time (5 minutes, consistent with Consul).
const DEFAULT_BLOCKING_WAIT: Duration = Duration::from_secs(300);

/// Consul data tables that track independent indexes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConsulTable {
    /// Key-value store (includes tombstones for delete tracking)
    KVS,
    /// Sessions (create, destroy, renew)
    Sessions,
    /// Catalog (services, nodes)
    Catalog,
    /// ACL tokens, policies, roles, auth methods
    ACL,
    /// Config entries (service-defaults, proxy-defaults, etc.)
    ConfigEntries,
    /// Connect CA roots, config, and intentions
    ConnectCA,
    /// Network coordinates
    Coordinates,
    /// Cluster peering
    Peering,
    /// Operator (autopilot, keyring)
    Operator,
    /// Prepared queries
    Queries,
    /// Namespaces
    Namespaces,
    /// Partitions (simplified Enterprise feature)
    Partitions,
    /// User events
    Events,
}

impl ConsulTable {
    /// Stable key in the durable `consul_indexes` column family.
    ///
    /// Matches upstream Consul's `IndexEntry{Key: <table name>, Value: idx}`
    /// rows; renaming a key would silently reset that table's watch index.
    pub fn index_key(self) -> &'static str {
        match self {
            ConsulTable::KVS => "kvs",
            ConsulTable::Sessions => "sessions",
            ConsulTable::Catalog => "catalog",
            ConsulTable::ACL => "acl",
            ConsulTable::ConfigEntries => "config_entries",
            ConsulTable::ConnectCA => "connect_ca",
            ConsulTable::Coordinates => "coordinates",
            ConsulTable::Peering => "peering",
            ConsulTable::Operator => "operator",
            ConsulTable::Queries => "queries",
            ConsulTable::Namespaces => "namespaces",
            ConsulTable::Partitions => "partitions",
            ConsulTable::Events => "events",
        }
    }

    const ALL: [Self; 13] = [
        Self::KVS,
        Self::Sessions,
        Self::Catalog,
        Self::ACL,
        Self::ConfigEntries,
        Self::ConnectCA,
        Self::Coordinates,
        Self::Peering,
        Self::Operator,
        Self::Queries,
        Self::Namespaces,
        Self::Partitions,
        Self::Events,
    ];
}

/// RAII guard that removes an empty scoped watch channel as soon as its last
/// receiver goes away, so ramp/steady/churn watchers do not leave tens of
/// thousands of abandoned senders resident in memory.
struct WatchGuard<'a> {
    watches: &'a DashMap<String, watch::Sender<u64>>,
    key: String,
    tx: watch::Sender<u64>,
}

impl Drop for WatchGuard<'_> {
    fn drop(&mut self) {
        self.watches.remove_if(&self.key, |_, current| {
            current.same_channel(&self.tx) && current.receiver_count() == 0
        });
    }
}

/// Per-table state: high water mark + change notification.
///
/// The `watch` channel carries the index so a waiter can never miss an update:
/// `Notify::notify_waiters()` only wakes waiters registered **at that moment**,
/// so a waiter sitting between "notification consumed" and "re-registered"
/// would sleep until the timeout even though the index had already moved.
/// `watch::Receiver::wait_for` re-checks the latest value instead.
struct TableState {
    /// Highest Raft log index that affected this table.
    /// In standalone mode, this is a local counter.
    index: AtomicU64,
    /// Broadcast channel used to wake blocking queries.
    tx: watch::Sender<u64>,
}

impl TableState {
    fn new(initial_index: u64) -> Self {
        let (tx, _rx) = watch::channel(initial_index);
        Self {
            index: AtomicU64::new(initial_index),
            tx,
        }
    }
}

/// Per-table index tracker for Consul operations.
///
/// Each table has its own index and notification channel.
/// This allows KV blocking queries to wake only on KV changes,
/// not on session or catalog changes.
#[derive(Clone)]
pub struct ConsulTableIndex {
    kvs: Arc<TableState>,
    sessions: Arc<TableState>,
    catalog: Arc<TableState>,
    acl: Arc<TableState>,
    config_entries: Arc<TableState>,
    connect_ca: Arc<TableState>,
    coordinates: Arc<TableState>,
    peering: Arc<TableState>,
    operator: Arc<TableState>,
    queries: Arc<TableState>,
    namespaces: Arc<TableState>,
    partitions: Arc<TableState>,
    events: Arc<TableState>,
    /// Durable table-index store. `None` keeps the historical in-memory-only
    /// behavior used by isolated unit tests; production code always attaches
    /// a Consul store before serving requests.
    persisted_store: Arc<RwLock<Option<crate::store::IndexSink>>>,
    /// Exact-key blocking-query waiters on `/v1/kv/{key}`.
    ///
    /// Upstream Consul's KV blocking query registers a memdb watch on the
    /// exact key (or its prefix for `?recurse`/`?keys`). Waking the whole
    /// `KVS` table on every single-key write turned thousands of independent
    /// watchers into a thundering herd; these channels preserve the exact
    /// `X-Consul-Index` high-water mark while waking only affected watchers.
    kv_exact_watches: Arc<DashMap<String, watch::Sender<u64>>>,
    /// Prefix blocking-query waiters on `/v1/kv/{prefix}?recurse` / `?keys`.
    kv_prefix_watches: Arc<DashMap<String, watch::Sender<u64>>>,
    /// Upstream KV graveyard (`state.Graveyard` / "tombstones" table).
    ///
    /// Deleting a key or tree removes its memdb entry but leaves a tombstone at
    /// that key/prefix with the delete's Raft log index. `KVSList` combines the
    /// max `ModifyIndex` of matching entries with the max tombstone index under
    /// the requested prefix so `X-Consul-Index` never falls back to the full
    /// table high-water mark on unrelated writes.
    kv_graveyard: Arc<DashMap<String, u64>>,
    /// Latest `ModifyIndex` of every live KV key (`CF_CONSUL_KV` mirror).
    ///
    /// Blocking-query wake-ups must recompute the scoped index without touching
    /// RocksDB: at 10K concurrent watchers a per-waiter `get_cf` saturates the
    /// blocking pool and turns a 4 ms wake into seconds. This map is updated
    /// on every committed KV mutation in both standalone and Raft apply paths.
    kv_key_index: Arc<DashMap<String, u64>>,
    /// Service-scoped blocking-query waiters for `/v1/health/service/{name}`
    /// and `/v1/catalog/service/{name}`. Key: service name.
    ///
    /// Upstream registers a memdb watch scoped to the queried service, so a
    /// health flip on one service does not wake thousands of unrelated
    /// long-polls. Global catalog endpoints keep using `catalog.tx`.
    catalog_service_watches: Arc<DashMap<String, watch::Sender<u64>>>,
    /// Last global catalog index at which each service changed. This gives
    /// service-scoped waits the same numeric domain as the global
    /// `X-Consul-Index` returned to clients without being woken by unrelated
    /// services' catalog mutations.
    catalog_service_index: Arc<DashMap<String, u64>>,
    /// Last catalog index of a broadcast (node/namespace/partition/check-config)
    /// mutation that could affect any service; late watchers must not miss it.
    catalog_broadcast_index: Arc<AtomicU64>,
}

impl ConsulTableIndex {
    /// Create a new table index with all tables starting at index 1.
    pub fn new() -> Self {
        Self {
            kvs: Arc::new(TableState::new(1)),
            sessions: Arc::new(TableState::new(1)),
            catalog: Arc::new(TableState::new(1)),
            acl: Arc::new(TableState::new(1)),
            config_entries: Arc::new(TableState::new(1)),
            connect_ca: Arc::new(TableState::new(1)),
            coordinates: Arc::new(TableState::new(1)),
            peering: Arc::new(TableState::new(1)),
            operator: Arc::new(TableState::new(1)),
            queries: Arc::new(TableState::new(1)),
            namespaces: Arc::new(TableState::new(1)),
            partitions: Arc::new(TableState::new(1)),
            events: Arc::new(TableState::new(1)),
            persisted_store: Arc::new(RwLock::new(None)),
            kv_exact_watches: Arc::new(DashMap::new()),
            kv_prefix_watches: Arc::new(DashMap::new()),
            kv_graveyard: Arc::new(DashMap::new()),
            kv_key_index: Arc::new(DashMap::new()),
            catalog_service_watches: Arc::new(DashMap::new()),
            catalog_service_index: Arc::new(DashMap::new()),
            catalog_broadcast_index: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Get the table state for a given table.
    fn table(&self, table: ConsulTable) -> &Arc<TableState> {
        match table {
            ConsulTable::KVS => &self.kvs,
            ConsulTable::Sessions => &self.sessions,
            ConsulTable::Catalog => &self.catalog,
            ConsulTable::ACL => &self.acl,
            ConsulTable::ConfigEntries => &self.config_entries,
            ConsulTable::ConnectCA => &self.connect_ca,
            ConsulTable::Coordinates => &self.coordinates,
            ConsulTable::Peering => &self.peering,
            ConsulTable::Operator => &self.operator,
            ConsulTable::Queries => &self.queries,
            ConsulTable::Namespaces => &self.namespaces,
            ConsulTable::Partitions => &self.partitions,
            ConsulTable::Events => &self.events,
        }
    }

    /// Get the current index for a single table.
    /// Always returns >= 1 to prevent blocking query busy loops.
    pub fn current_index(&self, table: ConsulTable) -> u64 {
        self.table(table).index.load(Ordering::SeqCst).max(1)
    }

    /// Get the maximum index across multiple tables.
    /// Used for queries that span tables (e.g., KV reads include tombstones).
    pub fn max_index(&self, tables: &[ConsulTable]) -> u64 {
        tables
            .iter()
            .map(|t| self.current_index(*t))
            .max()
            .unwrap_or(1)
    }

    /// Attach the persistent index table and restore all high-water marks.
    ///
    /// This is the startup path corresponding to upstream Consul restoring
    /// `IndexEntry` rows from its state-store snapshot/FSM: after a full
    /// cluster restart `X-Consul-Index` must never fall back to 1 while the
    /// KV body still carries the old `ModifyIndex`.
    pub fn attach_db(&self, db: Arc<DB>) -> Result<()> {
        self.restore_from_db(&db)?;
        let sink =
            crate::store::IndexSink::Rocks(Arc::new(crate::store::rocks::RocksStore::new(db)));
        let mut guard = self
            .persisted_store
            .write()
            .map_err(|e| anyhow::anyhow!("index provider DB lock poisoned: {e}"))?;
        *guard = Some(sink);
        Ok(())
    }

    /// Attach a [`ConsulStore`] (RocksDB or SQL-backed) and restore all
    /// high-water marks and KV tombstones from it.
    pub async fn attach_store(&self, store: Arc<dyn crate::store::ConsulStore>) -> Result<()> {
        self.restore_from_store(store.as_ref()).await?;
        let sink = store
            .index_sink()
            .ok_or_else(|| anyhow::anyhow!("Consul store does not support an index sink"))?;
        let mut guard = self
            .persisted_store
            .write()
            .map_err(|e| anyhow::anyhow!("index provider DB lock poisoned: {e}"))?;
        *guard = Some(sink);
        Ok(())
    }

    /// Restore from whatever store backs the durable CFs. Shared by RocksDB
    /// and SQL backends because both expose the same byte-level scan API.
    async fn restore_from_store(&self, store: &dyn crate::store::ConsulStore) -> Result<()> {
        for table in ConsulTable::ALL {
            let restored = store
                .get(CF_CONSUL_INDEXES, table.index_key().as_bytes())
                .await
                .map_err(|e| {
                    anyhow::anyhow!("reading persisted index for {}: {e}", table.index_key())
                })?;
            if let Some(bytes) = restored {
                let index = decode_index(&bytes, table)?;
                self.observe(table, index);
            }
        }

        let index_rows = store
            .scan(CF_CONSUL_INDEXES, b"")
            .await
            .map_err(|e| anyhow::anyhow!("scanning Consul index rows: {e}"))?;
        for (key_bytes, value_bytes) in index_rows {
            let Ok(key) = std::str::from_utf8(&key_bytes) else {
                continue;
            };
            if let Some(tombstone_key) = key.strip_prefix(KV_TOMBSTONE_PREFIX)
                && let Ok(index) = decode_index(&value_bytes, ConsulTable::KVS)
            {
                self.observe_tombstone(tombstone_key, index);
            }
        }

        let kv_rows = store
            .scan(CF_CONSUL_KV, b"")
            .await
            .map_err(|e| anyhow::anyhow!("scanning Consul KV rows: {e}"))?;
        for (key_bytes, value_bytes) in kv_rows {
            let Ok(key) = std::str::from_utf8(&key_bytes) else {
                continue;
            };
            let Ok(stored) = serde_json::from_slice::<serde_json::Value>(&value_bytes) else {
                continue;
            };
            if let Some(index) = stored
                .get("pair")
                .and_then(|pair| pair.get("ModifyIndex"))
                .and_then(|value| value.as_u64())
            {
                self.observe(ConsulTable::KVS, index);
                self.observe_kv_key(key, index);
            }
        }

        Ok(())
    }

    /// Restore from the durable `consul_indexes` CF and repair KVS from the
    /// largest committed `ModifyIndex` if the last index write was lost.
    pub fn restore_from_db(&self, db: &DB) -> Result<()> {
        let cf = db
            .cf_handle(CF_CONSUL_INDEXES)
            .context("Consul index column family is missing")?;

        for table in ConsulTable::ALL {
            let restored = db.get_cf(cf, table.index_key().as_bytes()).map_err(|e| {
                anyhow::anyhow!("reading persisted index for {}: {e}", table.index_key())
            })?;
            if let Some(bytes) = restored {
                let index = decode_index(&bytes, table)?;
                self.observe(table, index);
            }
        }

        for item in db.iterator_cf(cf, rocksdb::IteratorMode::Start).flatten() {
            let Ok(key) = std::str::from_utf8(&item.0) else {
                continue;
            };
            if let Some(tombstone_key) = key.strip_prefix(KV_TOMBSTONE_PREFIX)
                && let Ok(index) = decode_index(&item.1, ConsulTable::KVS)
            {
                self.observe_tombstone(tombstone_key, index);
            }
        }

        // A committed FSM write may precede the durable index update on a
        // crash. KV entries carry their authoritative ModifyIndex, so use it
        // to advance the restored table index to at least that value.
        if let Some(kv_cf) = db.cf_handle(CF_CONSUL_KV) {
            for item in db
                .iterator_cf(kv_cf, rocksdb::IteratorMode::Start)
                .flatten()
            {
                let Ok(key) = std::str::from_utf8(&item.0) else {
                    continue;
                };
                let Ok(stored) = serde_json::from_slice::<serde_json::Value>(&item.1) else {
                    continue;
                };
                if let Some(index) = stored
                    .get("pair")
                    .and_then(|pair| pair.get("ModifyIndex"))
                    .and_then(|value| value.as_u64())
                {
                    self.observe(ConsulTable::KVS, index);
                    self.observe_kv_key(key, index);
                }
            }
        }

        Ok(())
    }

    /// Advance an index without persisting. Used during restore so every
    /// table's high-water mark is monotonic even with partially written data.
    fn observe(&self, table: ConsulTable, candidate: u64) -> u64 {
        if candidate == 0 {
            return self.current_index(table);
        }
        let state = self.table(table);
        let previous = state.index.fetch_max(candidate, Ordering::SeqCst);
        let new_index = previous.max(candidate);
        if new_index != previous {
            let _ = state.tx.send(new_index);
        }
        new_index
    }

    fn persist(&self, table: ConsulTable, index: u64) {
        let store = self
            .persisted_store
            .read()
            .map_err(|e| anyhow::anyhow!("index provider store lock poisoned: {e}"))
            .ok()
            .and_then(|guard| guard.clone());
        let Some(sink) = store else { return };
        sink.put(crate::store::WriteOp::put(
            CF_CONSUL_INDEXES,
            table.index_key().as_bytes().to_vec(),
            index.to_be_bytes().to_vec(),
        ));
    }

    /// Update a table's index after a successful Raft write.
    ///
    /// `raft_log_index` is the Raft log index from `write_with_index()`.
    /// Uses `fetch_max` to ensure monotonic increase (never goes backwards).
    /// Notifies all blocking queries waiting on this table.
    pub fn update(&self, table: ConsulTable, raft_log_index: u64) {
        let new_index = self.observe(table, raft_log_index);
        self.persist(table, new_index);
    }

    /// Increment a table's index locally (for standalone mode without Raft).
    /// Returns the new index value.
    pub fn increment(&self, table: ConsulTable) -> u64 {
        let state = self.table(table);
        let new_idx = state.index.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = state.tx.send(new_idx);
        self.persist(table, new_idx);
        new_idx
    }

    /// Block until the given table's index exceeds `target_index`,
    /// or until the wait duration elapses.
    ///
    /// Returns `true` if the index was reached, `false` on timeout.
    pub async fn wait_for_change(
        &self,
        table: ConsulTable,
        target_index: u64,
        wait: Option<Duration>,
    ) -> bool {
        let state = self.table(table);

        // Already past target — return immediately. `index == 0` means "do not
        // block", matching Consul: a client that has never queried before sends
        // 0 and expects the current value back at once.
        if target_index == 0 || state.index.load(Ordering::SeqCst) > target_index {
            return true;
        }

        let timeout = wait.unwrap_or(DEFAULT_BLOCKING_WAIT).min(MAX_BLOCKING_WAIT);

        let mut rx = state.tx.subscribe();
        tokio::select! {
            changed = rx.wait_for(|i| *i > target_index) => changed.is_ok(),
            _ = tokio::time::sleep(timeout) => state.index.load(Ordering::SeqCst) > target_index,
        }
    }

    /// Block until a service-scoped catalog change advances the catalog index
    /// past `target_index`, or until `wait` elapses.
    ///
    /// Used by `/v1/health/service/{name}` and `/v1/catalog/service/{name}`.
    /// Unrelated catalog mutations still advance the returned `X-Consul-Index`
    /// (global monotonicity), but only wake watchers of the changed service.
    pub async fn wait_for_catalog_service_change(
        &self,
        service: &str,
        target_index: u64,
        wait: Option<Duration>,
    ) -> bool {
        // A service that never changed must not be woken just because the
        // global catalog index advanced for a different service.
        let service_index = || {
            let broadcast = self
                .catalog_broadcast_index
                .load(std::sync::atomic::Ordering::SeqCst);
            let per_service = self
                .catalog_service_index
                .get(service)
                .map(|v| *v)
                .unwrap_or_else(|| self.current_index(ConsulTable::Catalog));
            per_service.max(broadcast)
        };
        if target_index == 0 || service_index() > target_index {
            return true;
        }
        let timeout = wait.unwrap_or(DEFAULT_BLOCKING_WAIT).min(MAX_BLOCKING_WAIT);
        let watches = &self.catalog_service_watches;
        if watches.len() > 65536 {
            watches.retain(|_, tx| tx.receiver_count() > 0);
        }
        if self.catalog_service_index.len() > 65536 {
            self.catalog_service_index
                .retain(|svc, _| watches.contains_key(svc));
        }
        // Freeze this service's baseline at registration time if it has never
        // changed, so later catalog mutations for other services cannot advance
        // its watch channel via the global index. Compute `baseline` BEFORE
        // taking a Vacant entry: that entry holds a DashMap shard write lock
        // and `service_index()` reads the same shard.
        let baseline = service_index();
        let current = match self.catalog_service_index.entry(service.to_string()) {
            dashmap::mapref::entry::Entry::Occupied(e) => (*e.get()).max(
                self.catalog_broadcast_index
                    .load(std::sync::atomic::Ordering::SeqCst),
            ),
            dashmap::mapref::entry::Entry::Vacant(e) => *e.insert(baseline),
        };
        let tx = watches
            .entry(service.to_string())
            .or_insert_with(|| watch::channel(current).0)
            .clone();
        let _guard = WatchGuard {
            watches,
            key: service.to_string(),
            tx: tx.clone(),
        };
        let mut rx = tx.subscribe();
        // Post-subscribe re-check closes the lost-wakeup window where a
        // service update lands before `subscribe()` on a freshly created
        // sender with zero receivers.
        if service_index() > target_index || *tx.borrow() > target_index {
            return true;
        }
        tokio::select! {
            changed = rx.wait_for(|i| *i > target_index) => changed.is_ok(),
            _ = tokio::time::sleep(timeout) => service_index() > target_index,
        }
    }

    /// Wake service-scoped blocking queries after a catalog/health mutation
    /// for `service`. Must be called **after** incrementing `ConsulTable::Catalog`.
    pub fn notify_catalog_service(&self, service: &str) {
        if service.is_empty() {
            return;
        }
        let idx = self.current_index(ConsulTable::Catalog);
        self.catalog_service_index.insert(service.to_string(), idx);
        if let Some(tx) = self.catalog_service_watches.get(service) {
            tx.send_replace(idx);
        }
    }

    /// Wake every service-scoped blocking query. Used for catalog mutations
    /// whose affected service set is not known (node/partition/namespace or
    /// check-configuration changes); `None` is otherwise reserved for the
    /// hot per-service path to avoid unnecessary wake-up amplification.
    pub fn notify_all_catalog_services(&self) {
        let idx = self.current_index(ConsulTable::Catalog);
        self.catalog_broadcast_index
            .fetch_max(idx, std::sync::atomic::Ordering::SeqCst);
        for entry in self.catalog_service_watches.iter() {
            self.catalog_service_index.insert(entry.key().clone(), idx);
            entry.value().send_replace(idx);
        }
    }

    /// Advance the global catalog index and wake only watchers of `service`.
    /// For catalog mutations with an unknown service set, pass `None` to wake
    /// all service-scoped watchers conservatively.
    pub fn increment_catalog_for_service(&self, service: Option<&str>) -> u64 {
        let idx = self.increment(ConsulTable::Catalog);
        match service {
            Some(service) if !service.is_empty() => self.notify_catalog_service(service),
            _ => self.notify_all_catalog_services(),
        }
        idx
    }

    /// Record a KV deletion tombstone at `key` (exact delete) or `prefix`
    /// (recursive delete), matching upstream `kvsGraveyard.InsertTxn`.
    /// The graveyard is persisted so `X-Consul-Index` survives restarts without
    /// regressing on deleted subtrees.
    pub fn record_kv_tombstone(&self, key: &str, index: u64) {
        self.record_kv_tombstone_inner(key, index, false);
    }

    /// Recursive-delete tombstone: also drops live key indexes under `prefix`.
    pub fn record_kv_tombstone_tree(&self, prefix: &str, index: u64) {
        self.record_kv_tombstone_inner(prefix, index, true);
    }

    fn record_kv_tombstone_inner(&self, key: &str, index: u64, tree: bool) {
        if index == 0 {
            return;
        }
        self.observe_tombstone(key, index);
        if tree {
            self.kv_key_index.retain(|k, _| !k.starts_with(key));
        } else {
            self.kv_key_index.remove(key);
        }
        let store = self
            .persisted_store
            .read()
            .map_err(|e| anyhow::anyhow!("index provider store lock poisoned: {e}"))
            .ok()
            .and_then(|guard| guard.clone());
        if let Some(sink) = store {
            let tombstone_key = format!("{KV_TOMBSTONE_PREFIX}{key}");
            sink.put(crate::store::WriteOp::put(
                CF_CONSUL_INDEXES,
                tombstone_key.into_bytes(),
                index.to_be_bytes().to_vec(),
            ));
        }
    }

    fn observe_tombstone(&self, key: &str, index: u64) -> u64 {
        let mut entry = self.kv_graveyard.entry(key.to_string()).or_insert(0);
        let new_index = (*entry).max(index);
        *entry = new_index;
        new_index
    }

    /// Upstream `Graveyard::GetMaxIndexTxn`: maximum tombstone index under
    /// `prefix` (including tombstones at `prefix` itself).
    pub fn kv_graveyard_max_index(&self, prefix: &str) -> u64 {
        let mut max_index = 0u64;
        for entry in self.kv_graveyard.iter() {
            if prefix.is_empty() || entry.key().starts_with(prefix) {
                max_index = max_index.max(*entry.value());
            }
        }
        max_index
    }

    /// Record the latest `ModifyIndex` of a live KV key.
    pub fn observe_kv_key(&self, key: &str, index: u64) {
        if index == 0 {
            return;
        }
        let mut entry = self.kv_key_index.entry(key.to_string()).or_insert(0);
        *entry = (*entry).max(index);
    }

    /// O(1) live-key `ModifyIndex` lookup; 0 means the key is absent.
    pub fn kv_key_index(&self, key: &str) -> u64 {
        self.kv_key_index.get(key).map(|v| *v).unwrap_or(0)
    }

    /// Maximum `ModifyIndex` among live keys under `prefix` (in-memory).
    pub fn kv_prefix_range_max(&self, prefix: &str) -> u64 {
        let mut max_index = 0u64;
        for entry in self.kv_key_index.iter() {
            if prefix.is_empty() || entry.key().starts_with(prefix) {
                max_index = max_index.max(*entry.value());
            }
        }
        max_index
    }

    /// Block until a KV change relevant to `key` (or `prefix` when `recurse`
    /// is true) advances the **scoped** KV index past `target_index`.
    ///
    /// Matches upstream `blockingquery.Query`: the client's `?index=` is
    /// compared against the same per-key/per-prefix index returned in
    /// `X-Consul-Index`, not the whole-table high-water mark. The per-key/prefix
    /// watch channel is only a wake-up signal; on every wake (including a
    /// conservative `notify_all_kv`) the current scoped index is recomputed so
    /// unrelated writes never return a spurious response.
    pub async fn wait_for_kv_change<F>(
        &self,
        key: &str,
        recurse: bool,
        target_index: u64,
        wait: Option<Duration>,
        scoped_index: F,
    ) -> bool
    where
        F: Fn() -> u64,
    {
        if target_index == 0 || scoped_index() > target_index {
            return true;
        }
        let timeout = wait.unwrap_or(DEFAULT_BLOCKING_WAIT).min(MAX_BLOCKING_WAIT);
        let deadline = tokio::time::Instant::now() + timeout;
        let watches = if recurse {
            &self.kv_prefix_watches
        } else {
            &self.kv_exact_watches
        };
        if watches.len() > 65536 {
            watches.retain(|_, tx| tx.receiver_count() > 0);
        }
        let initial = self.current_index(ConsulTable::KVS);
        let tx = watches
            .entry(key.to_string())
            .or_insert_with(|| watch::channel(initial).0)
            .clone();
        let _guard = WatchGuard {
            watches,
            key: key.to_string(),
            tx: tx.clone(),
        };
        let mut rx = tx.subscribe();
        // A write may land between the pre-check above and `tx.subscribe()`.
        // In that window the freshly created sender had zero receivers, so a
        // `notify_kv_key` call could not wake anyone and `rx` now holds a stale
        // value. Re-check after subscribing so no wake-up is ever lost.
        if scoped_index() > target_index {
            return true;
        }
        loop {
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() {
                        return scoped_index() > target_index;
                    }
                    if scoped_index() > target_index {
                        return true;
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    return scoped_index() > target_index;
                }
            }
        }
    }

    /// Wake KV blocking queries affected by a write to `key`.
    ///
    /// Must be called after advancing the `KVS` table index.
    pub fn notify_kv_key(&self, key: &str) {
        let idx = self.current_index(ConsulTable::KVS);
        // Always publish the latest index, even with zero current receivers:
        // a waiter that subscribed to this sender just after the check will
        // read the fresh value via the post-subscribe re-check in
        // `wait_for_kv_change`. `send_replace` never fails and keeps the
        // channel's stored value current.
        if let Some(tx) = self.kv_exact_watches.get(key) {
            tx.send_replace(idx);
        }
        for entry in self.kv_prefix_watches.iter() {
            let prefix = entry.key();
            if prefix.is_empty() || key.starts_with(prefix) {
                entry.value().send_replace(idx);
            }
        }
    }

    /// Conservatively wake every KV blocking query (session invalidation,
    /// prefix/tree deletion, or cluster-mode replication where the exact key
    /// set is not available to the index hook).
    pub fn notify_all_kv(&self) {
        let idx = self.current_index(ConsulTable::KVS);
        for entry in self.kv_exact_watches.iter() {
            entry.value().send_replace(idx);
        }
        for entry in self.kv_prefix_watches.iter() {
            entry.value().send_replace(idx);
        }
    }

    /// Parse the `wait` query parameter from Consul/Go duration format.
    ///
    /// Delegates to the unified `parse_go_duration` which supports all
    /// Go `time.Duration` units: `ns`, `us`, `ms`, `s`, `m`, `h` and
    /// compound formats like `1h30m`.
    pub fn parse_wait_duration(wait_str: &str) -> Option<Duration> {
        crate::consul_meta::parse_go_duration(wait_str)
    }
}

fn decode_index(bytes: &[u8], table: ConsulTable) -> Result<u64> {
    let array: [u8; 8] = bytes
        .try_into()
        .with_context(|| format!("corrupt persisted index for {}", table.index_key()))?;
    Ok(u64::from_be_bytes(array))
}

impl Default for ConsulTableIndex {
    fn default() -> Self {
        Self::new()
    }
}

/// Backward-compatible alias. Old code references `ConsulIndexProvider`;
/// it now resolves to `ConsulTableIndex`. Callers need to update to
/// use per-table methods (`current_index(table)` instead of `current_index()`).
pub type ConsulIndexProvider = ConsulTableIndex;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_wait_duration() {
        assert_eq!(
            ConsulTableIndex::parse_wait_duration("5m"),
            Some(Duration::from_secs(300))
        );
        assert_eq!(
            ConsulTableIndex::parse_wait_duration("30s"),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            ConsulTableIndex::parse_wait_duration("100ms"),
            Some(Duration::from_millis(100))
        );
        assert_eq!(
            ConsulTableIndex::parse_wait_duration("60"),
            Some(Duration::from_secs(60))
        );
        assert_eq!(ConsulTableIndex::parse_wait_duration(""), None);
        assert_eq!(ConsulTableIndex::parse_wait_duration("abc"), None);
    }

    #[test]
    fn test_current_index_minimum_is_one() {
        let idx = ConsulTableIndex::new();
        assert_eq!(idx.current_index(ConsulTable::KVS), 1);
        assert_eq!(idx.current_index(ConsulTable::Sessions), 1);
        assert_eq!(idx.current_index(ConsulTable::Catalog), 1);
    }

    #[test]
    fn test_update_monotonic() {
        let idx = ConsulTableIndex::new();
        idx.update(ConsulTable::KVS, 10);
        assert_eq!(idx.current_index(ConsulTable::KVS), 10);

        // Lower value should not decrease
        idx.update(ConsulTable::KVS, 5);
        assert_eq!(idx.current_index(ConsulTable::KVS), 10);

        // Higher value should increase
        idx.update(ConsulTable::KVS, 20);
        assert_eq!(idx.current_index(ConsulTable::KVS), 20);
    }

    #[test]
    fn test_tables_independent() {
        let idx = ConsulTableIndex::new();
        idx.update(ConsulTable::KVS, 100);
        idx.update(ConsulTable::Sessions, 50);
        idx.update(ConsulTable::Catalog, 75);

        assert_eq!(idx.current_index(ConsulTable::KVS), 100);
        assert_eq!(idx.current_index(ConsulTable::Sessions), 50);
        assert_eq!(idx.current_index(ConsulTable::Catalog), 75);
    }

    #[test]
    fn test_max_index() {
        let idx = ConsulTableIndex::new();
        idx.update(ConsulTable::KVS, 100);
        idx.update(ConsulTable::Sessions, 50);

        assert_eq!(
            idx.max_index(&[ConsulTable::KVS, ConsulTable::Sessions]),
            100
        );
    }

    #[test]
    fn test_increment_standalone() {
        let idx = ConsulTableIndex::new();
        assert_eq!(idx.increment(ConsulTable::KVS), 2); // 1 -> 2
        assert_eq!(idx.increment(ConsulTable::KVS), 3); // 2 -> 3
        assert_eq!(idx.current_index(ConsulTable::Sessions), 1); // unaffected
    }

    #[tokio::test]
    async fn test_wait_already_past() {
        let idx = ConsulTableIndex::new();
        idx.update(ConsulTable::KVS, 10);
        assert!(idx.wait_for_change(ConsulTable::KVS, 5, None).await);
    }

    #[tokio::test]
    async fn test_wait_timeout() {
        let idx = ConsulTableIndex::new();
        let reached = idx
            .wait_for_change(ConsulTable::KVS, 100, Some(Duration::from_millis(50)))
            .await;
        assert!(!reached);
    }

    #[tokio::test]
    async fn test_wait_notified() {
        let idx = ConsulTableIndex::new();
        let idx2 = idx.clone();

        let handle = tokio::spawn(async move {
            idx2.wait_for_change(ConsulTable::KVS, 1, Some(Duration::from_secs(5)))
                .await
        });

        tokio::time::sleep(Duration::from_millis(10)).await;
        idx.update(ConsulTable::KVS, 5);

        assert!(handle.await.unwrap());
    }

    #[tokio::test]
    async fn test_wait_only_wakes_on_relevant_table() {
        let idx = ConsulTableIndex::new();
        let idx2 = idx.clone();

        // Wait on KVS
        let handle = tokio::spawn(async move {
            idx2.wait_for_change(ConsulTable::KVS, 1, Some(Duration::from_millis(100)))
                .await
        });

        tokio::time::sleep(Duration::from_millis(10)).await;
        // Update Sessions — should NOT wake the KVS waiter
        idx.update(ConsulTable::Sessions, 100);

        let reached = handle.await.unwrap();
        assert!(!reached, "KVS wait should NOT be woken by Sessions update");
    }

    #[tokio::test]
    async fn test_kv_wake_is_scoped_to_watched_key() {
        let idx = ConsulTableIndex::new();
        let a = idx.clone();
        let b = idx.clone();

        let a2 = a.clone();
        let ha = tokio::spawn(async move {
            a.wait_for_kv_change("scale/a", false, 1, Some(Duration::from_secs(2)), || {
                a2.current_index(ConsulTable::KVS)
            })
            .await
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        let new_idx = idx.increment(ConsulTable::KVS);
        let b2 = b.clone();
        let hb = tokio::spawn(async move {
            b.wait_for_kv_change(
                "scale/b",
                false,
                new_idx,
                Some(Duration::from_secs(2)),
                || b2.current_index(ConsulTable::KVS),
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        idx.notify_kv_key("scale/a");

        assert!(ha.await.unwrap(), "exact-key watcher must wake");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !hb.is_finished(),
            "unrelated exact-key watcher must not wake early on another key"
        );
        idx.increment(ConsulTable::KVS);
        idx.notify_kv_key("scale/b");
        assert!(hb.await.unwrap(), "watcher must wake on its own key");
    }

    #[tokio::test]
    async fn test_kv_prefix_wake_matches_upstream_prefix_semantics() {
        let idx = ConsulTableIndex::new();
        let p = idx.clone();
        let p2 = p.clone();
        let hp = tokio::spawn(async move {
            p.wait_for_kv_change("scale/", true, 1, Some(Duration::from_secs(2)), || {
                p2.current_index(ConsulTable::KVS)
            })
            .await
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        idx.increment(ConsulTable::KVS);
        idx.notify_kv_key("unrelated/key");
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(
            !hp.is_finished(),
            "prefix watcher must not wake on a key outside its prefix"
        );
        idx.increment(ConsulTable::KVS);
        idx.notify_kv_key("scale/kv/0001");
        assert!(
            hp.await.unwrap(),
            "prefix watcher must wake on matching key"
        );
    }

    #[tokio::test]
    async fn test_kv_notify_publishes_without_receivers() {
        let idx = ConsulTableIndex::new();
        let tx = idx
            .kv_exact_watches
            .entry("race/key".into())
            .or_insert_with(|| watch::channel(1).0)
            .clone();
        assert_eq!(tx.receiver_count(), 0);
        let new_idx = idx.increment(ConsulTable::KVS);
        idx.observe_kv_key("race/key", new_idx);
        idx.notify_kv_key("race/key");
        assert_eq!(
            *tx.borrow(),
            new_idx,
            "a zero-receiver sender must still publish the latest index for future subscribers"
        );
        let mut rx = tx.subscribe();
        assert_eq!(*rx.borrow_and_update(), new_idx);
    }

    #[tokio::test]
    async fn test_kv_wait_recovers_write_between_precheck_and_subscribe() {
        let idx = ConsulTableIndex::new();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let idx2 = idx.clone();
        let calls2 = calls.clone();
        let woke = tokio::time::timeout(
            Duration::from_millis(200),
            idx.wait_for_kv_change(
                "race/key",
                false,
                1,
                Some(Duration::from_millis(100)),
                move || {
                    // First call is the pre-check; the second is the
                    // post-subscribe re-check. Simulate a write landing in
                    // that window with no `notify_kv_key` (lost-wake race).
                    if calls2.fetch_add(1, Ordering::SeqCst) == 1 {
                        let new_idx = idx2.increment(ConsulTable::KVS);
                        idx2.observe_kv_key("race/key", new_idx);
                    }
                    idx2.kv_key_index("race/key")
                },
            ),
        )
        .await
        .expect("wait_for_kv_change must not hang when a write lands before subscribe");
        assert!(woke, "post-subscribe generation check must catch the write");
    }

    #[test]
    fn test_indexes_survive_reopen() {
        let (db, _dir) = crate::kv::open_temp_consul_db();
        let index = ConsulTableIndex::new();
        index.attach_db(db.clone()).unwrap();

        index.update(ConsulTable::KVS, 12345);
        index.update(ConsulTable::Sessions, 900);

        let restored = ConsulTableIndex::new();
        restored.attach_db(db).unwrap();
        assert_eq!(restored.current_index(ConsulTable::KVS), 12345);
        assert_eq!(restored.current_index(ConsulTable::Sessions), 900);
    }

    #[test]
    fn test_kvs_index_repairs_from_committed_modify_index() {
        let (db, _dir) = crate::kv::open_temp_consul_db();
        let cf = db.cf_handle(CF_CONSUL_KV).unwrap();
        db.put_cf(
            cf,
            b"persisted/key",
            serde_json::json!({ "pair": { "ModifyIndex": 777 } })
                .to_string()
                .as_bytes(),
        )
        .unwrap();

        let restored = ConsulTableIndex::new();
        restored.attach_db(db).unwrap();
        assert_eq!(restored.current_index(ConsulTable::KVS), 777);
    }

    #[test]
    fn test_kv_tombstone_survives_reopen() {
        let (db, _dir) = crate::kv::open_temp_consul_db();
        let index = ConsulTableIndex::new();
        index.attach_db(db.clone()).unwrap();
        index.update(ConsulTable::KVS, 400);
        index.record_kv_tombstone("pfx/deleted", 410);
        index.record_kv_tombstone("other/deleted", 420);

        let restored = ConsulTableIndex::new();
        restored.attach_db(db).unwrap();
        assert_eq!(restored.kv_graveyard_max_index("pfx/"), 410);
        assert_eq!(restored.kv_graveyard_max_index("other/"), 420);
        assert_eq!(restored.kv_graveyard_max_index("missing/"), 0);
        assert_eq!(restored.kv_graveyard_max_index(""), 420);
    }

    #[tokio::test]
    async fn test_catalog_service_wake_is_scoped_to_service_name() {
        let idx = ConsulTableIndex::new();
        let idx_a = idx.clone();
        let idx_b = idx.clone();

        let a = tokio::spawn(async move {
            idx_a
                .wait_for_catalog_service_change("svc-a", 1, Some(Duration::from_secs(2)))
                .await
        });
        let b = tokio::spawn(async move {
            idx_b
                .wait_for_catalog_service_change("svc-b", 1, Some(Duration::from_secs(2)))
                .await
        });
        tokio::time::sleep(Duration::from_millis(10)).await;

        idx.increment(ConsulTable::Catalog);
        idx.notify_catalog_service("svc-a");
        assert!(a.await.unwrap(), "watcher must wake on its own service");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !b.is_finished(),
            "unrelated service watcher must not wake on another service"
        );

        idx.increment(ConsulTable::Catalog);
        idx.notify_catalog_service("svc-b");
        assert!(b.await.unwrap(), "watcher must wake on its own service");
    }

    #[tokio::test]
    async fn test_scoped_watches_are_cleaned_up_after_last_waiter_exits() {
        let idx = ConsulTableIndex::new();
        let idx2 = idx.clone();
        let handle = tokio::spawn(async move {
            idx2.wait_for_kv_change(
                "ephemeral/key",
                false,
                1,
                Some(Duration::from_secs(5)),
                || 1,
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(idx.kv_exact_watches.contains_key("ephemeral/key"));
        handle.abort();
        let _ = handle.await;
        assert!(
            !idx.kv_exact_watches.contains_key("ephemeral/key"),
            "abandoned zero-receiver watch senders must be removed eagerly"
        );
    }

    #[tokio::test]
    async fn test_catalog_service_wake_recovers_update_before_subscribe() {
        let idx = ConsulTableIndex::new();
        let pre = idx.current_index(ConsulTable::Catalog);
        // Create the sender with zero receivers, advance and notify before
        // any wait registers, matching the KV lost-wakeup regression.
        let tx = idx
            .catalog_service_watches
            .entry("svc-race".into())
            .or_insert_with(|| watch::channel(pre).0)
            .clone();
        let advanced = idx.increment(ConsulTable::Catalog);
        tx.send_replace(advanced);

        assert!(
            idx.wait_for_catalog_service_change("svc-race", pre, Some(Duration::from_millis(200)))
                .await,
            "post-subscribe re-check must observe the update that landed before subscribe"
        );
    }
}
