// Embedded persistence backend using RocksDB
// Provides standalone (single-node) storage without an external database

use crate::bincode;
use batata_common::datetime::DateTimeExt;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use batata_common::model::clamp_page;
use rocksdb::DB;

use batata_consistency::raft::reader::RocksDbReader;
use batata_consistency::raft::state_machine::{
    CF_CONFIG, CF_CONFIG_GRAY, CF_CONFIG_HISTORY, CF_NAMESPACE, CF_PERMISSIONS, CF_ROLES, CF_USERS,
    RocksStateMachine, config_id,
};

use crate::model::{
    CapacityInfo, ConfigGrayStorageData, ConfigHistoryStorageData, ConfigStorageData,
    DeployTopology, NamespaceInfo, Page, PermissionInfo, RoleInfo, StorageBackend, UserInfo,
};
use crate::traits::PersistenceService;
use crate::traits::auth::AuthPersistence;
use crate::traits::capacity::CapacityPersistence;
use crate::traits::config::ConfigPersistence;
use crate::traits::namespace::NamespacePersistence;

mod ai_resource;

/// Default number of independent locks guarding config CAS sequences.
///
/// A single global mutex serializes every standalone config publish. Sharding
/// by config key lets unrelated keys proceed in parallel while keeping the
/// read -> CAS check -> write sequence atomic for one key. 64 was selected by
/// same-binary A/B measurements (see `docs/database.md`, "Config CAS lock
/// sharding"). Deployments override it with
/// `batata.persistence.embedded.cas_shards`; this is the single source of
/// truth for both the config default and the library fallback.
pub const DEFAULT_CONFIG_CAS_SHARDS: usize = 64;

/// Upper bound for `batata.persistence.embedded.cas_shards`.
///
/// Each shard is one `Mutex<()>`, so a very large value only wastes memory and
/// cannot improve throughput once the lock is no longer contended.
pub const MAX_CONFIG_CAS_SHARDS: usize = 1024;

/// Standalone embedded persistence using RocksDB
///
/// Reads via `RocksDbReader`, writes directly to RocksDB (no Raft).
/// Suitable for single-node deployments without an external database.
pub struct EmbeddedPersistService {
    reader: RocksDbReader,
    db: Arc<DB>,
    /// Serializes index-task mutations.
    ///
    /// Claiming a task is a read-modify-write that has to be atomic: the store
    /// is updated only when it still holds the revision and lease token the
    /// caller read. RocksDB has no compare-and-set, so the read and the write
    /// are held together under this lock. Nothing is awaited while it is held.
    task_lock: Mutex<()>,
    /// Serializes config CAS (read -> check -> WriteBatch) sequences per key.
    ///
    /// RocksDB has no compare-and-set, so two concurrent publishes with the
    /// same `casMd5` could both pass the check and both write. The read, the
    /// CAS check and the write are held together under the shard selected by
    /// the config key; gray and main publishes deliberately share a shard, so
    /// the mutual exclusion of the former global lock is preserved. The
    /// guarded methods contain no `.await`, so a `std::sync` guard is safe and
    /// deadlock-free (no other lock is taken while it is held).
    config_cas_locks: Vec<Mutex<()>>,
    /// Serializes numeric config ID sequence allocation with the atomic
    /// config WriteBatch. Acquired *after* `config_cas_shard` so lock order is
    /// always shard -> id sequence; never awaited while held.
    config_id_lock: Mutex<()>,
    /// Short-TTL cache of `config_find_all_grays` results, keyed by
    /// `(data_id, group, tenant)`. Lives here rather than in the handler so a
    /// local gray write can invalidate it synchronously.
    gray_cache: moka::sync::Cache<crate::GrayCacheKey, Vec<ConfigGrayStorageData>>,
}

impl EmbeddedPersistService {
    /// Create from a RocksStateMachine with the default CAS shard count.
    pub fn from_state_machine(sm: &RocksStateMachine) -> Self {
        Self::from_state_machine_with_cas_shards(sm, DEFAULT_CONFIG_CAS_SHARDS)
    }

    /// Create from a RocksStateMachine with an explicit CAS shard count.
    ///
    /// The count is clamped to `1..=MAX_CONFIG_CAS_SHARDS` so a caller can
    /// never build a service whose shard vector is empty (which would make
    /// every shard lookup panic on a modulo by zero).
    pub fn from_state_machine_with_cas_shards(sm: &RocksStateMachine, cas_shards: usize) -> Self {
        let db = sm.db();
        Self::from_db_with_cas_shards(db, cas_shards)
    }

    /// Create from a raw RocksDB instance with the default CAS shard count.
    pub fn new(db: Arc<DB>) -> Self {
        Self::new_with_cas_shards(db, DEFAULT_CONFIG_CAS_SHARDS)
    }

    /// Create from a raw RocksDB instance with an explicit CAS shard count.
    pub fn new_with_cas_shards(db: Arc<DB>, cas_shards: usize) -> Self {
        Self::from_db_with_cas_shards(db, cas_shards)
    }

    fn from_db_with_cas_shards(db: Arc<DB>, cas_shards: usize) -> Self {
        let shards = cas_shards.clamp(1, MAX_CONFIG_CAS_SHARDS);
        Self {
            reader: RocksDbReader::new(db.clone()),
            db,
            task_lock: Mutex::new(()),
            config_cas_locks: (0..shards).map(|_| Mutex::new(())).collect(),
            config_id_lock: Mutex::new(()),
            gray_cache: crate::new_gray_cache(),
        }
    }

    /// Invalidate one cached gray list after a local write. The cached value
    /// is the unfiltered list, so the handler's priority sort / first-match
    /// behaviour is unaffected by a hit or a miss.
    pub fn invalidate_gray_cache(&self, data_id: &str, group: &str, tenant: &str) {
        self.gray_cache
            .invalidate(&(data_id.to_string(), group.to_string(), tenant.to_string()));
    }

    /// Invalidate every cached gray list (snapshot install / bulk reload).
    pub fn invalidate_all_gray_cache(&self) {
        self.gray_cache.invalidate_all();
    }

    /// Map a config key to one of `shards` CAS shards.
    ///
    /// `DefaultHasher::new()` uses fixed keys, so the mapping is stable for
    /// the lifetime of the process. Every part of the compound key is hashed;
    /// hasher output for `&str` is length-delimited, so concatenating the
    /// three fields cannot alias (for example `("ab", "c")` vs `("a", "bc")`).
    fn config_cas_shard_index(
        data_id: &str,
        group_id: &str,
        tenant_id: &str,
        shards: usize,
    ) -> usize {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let mut hasher = DefaultHasher::new();
        (data_id, group_id, tenant_id).hash(&mut hasher);
        (hasher.finish() as usize) % shards
    }

    /// Return the CAS lock guarding a main config publish.
    fn config_cas_shard(&self, data_id: &str, group_id: &str, tenant_id: &str) -> &Mutex<()> {
        let index =
            Self::config_cas_shard_index(data_id, group_id, tenant_id, self.config_cas_locks.len());
        &self.config_cas_locks[index]
    }

    /// Return the CAS lock guarding a gray publish.
    ///
    /// `gray_name` is accepted to keep the call site explicit but is not part
    /// of the shard key: gray and main publishes for one dataId must contend
    /// on the same lock, exactly as they did under the single global mutex.
    fn config_cas_shard_for_gray(
        &self,
        data_id: &str,
        group_id: &str,
        tenant_id: &str,
        _gray_name: &str,
    ) -> &Mutex<()> {
        self.config_cas_shard(data_id, group_id, tenant_id)
    }

    /// Get a column family handle
    fn cf(&self, name: &str) -> anyhow::Result<&rocksdb::ColumnFamily> {
        self.db
            .cf_handle(name)
            .ok_or_else(|| anyhow::anyhow!("Column family '{}' not found", name))
    }

    /// Delete a key from a column family
    fn delete_key(&self, cf_name: &str, key: &str) -> anyhow::Result<()> {
        let cf = self.cf(cf_name)?;
        self.db
            .delete_cf(cf, key.as_bytes())
            .map_err(|e| anyhow::anyhow!("RocksDB delete error: {}", e))
    }

    /// Compute MD5 hash of content using the shared persistence helper.
    fn compute_md5(content: &str) -> String {
        crate::content_md5(content)
    }

    /// Build a RocksDB scan prefix for keys laid out as
    /// `tenant@@group@@data_id@@...` (config, gray and history CFs).
    ///
    /// Delegates to the canonical `RocksStateMachine::config_history_prefix`
    /// (batata-consistency is not editable from this crate) so the
    /// empty-tenant / empty-leading-segment behaviour is identical to the
    /// history-search path: an empty tenant yields an empty prefix (full scan),
    /// and empty group / data_id segments widen the prefix instead of producing
    /// `@@` gaps that match nothing.
    #[inline]
    fn config_scan_prefix(tenant: &str, group: &str, data_id: &str) -> String {
        RocksStateMachine::config_history_prefix(tenant, group, data_id)
    }

    /// Convert a JSON value from RocksDB into a [`ConfigStorageData`].
    pub fn json_to_config(v: &serde_json::Value) -> ConfigStorageData {
        ConfigStorageData {
            id: v["id"].as_i64().unwrap_or(0),
            data_id: v["data_id"].as_str().unwrap_or("").to_string(),
            group: v["group"].as_str().unwrap_or("").to_string(),
            tenant: v["tenant"].as_str().unwrap_or("").to_string(),
            content: v["content"].as_str().unwrap_or("").to_string(),
            md5: v["md5"].as_str().unwrap_or("").to_string(),
            app_name: v["app_name"].as_str().unwrap_or("").to_string(),
            config_type: v["config_type"].as_str().unwrap_or("").to_string(),
            desc: v["desc"].as_str().unwrap_or("").to_string(),
            r#use: v["use"].as_str().unwrap_or("").to_string(),
            effect: v["effect"].as_str().unwrap_or("").to_string(),
            schema: v["schema"].as_str().unwrap_or("").to_string(),
            config_tags: v["config_tags"].as_str().unwrap_or("").to_string(),
            encrypted_data_key: v["encrypted_data_key"].as_str().unwrap_or("").to_string(),
            src_user: v["src_user"].as_str().unwrap_or("").to_string(),
            src_ip: v["src_ip"].as_str().unwrap_or("").to_string(),
            created_time: v["created_time"].as_i64().unwrap_or(0),
            modified_time: v["modified_time"].as_i64().unwrap_or(0),
        }
    }

    /// Convert a JSON value from RocksDB into a [`ConfigHistoryStorageData`].
    pub fn json_to_history(v: &serde_json::Value) -> ConfigHistoryStorageData {
        ConfigHistoryStorageData {
            id: v["id"].as_i64().unwrap_or(0),
            data_id: v["data_id"].as_str().unwrap_or("").to_string(),
            group: v["group"].as_str().unwrap_or("").to_string(),
            tenant: v["tenant"].as_str().unwrap_or("").to_string(),
            content: v["content"].as_str().unwrap_or("").to_string(),
            md5: v["md5"].as_str().unwrap_or("").to_string(),
            app_name: v["app_name"].as_str().unwrap_or("").to_string(),
            src_user: v["src_user"].as_str().unwrap_or("").to_string(),
            src_ip: v["src_ip"].as_str().unwrap_or("").to_string(),
            op_type: v["op_type"].as_str().unwrap_or("").to_string(),
            publish_type: v["publish_type"].as_str().unwrap_or("").to_string(),
            gray_name: v["gray_name"].as_str().unwrap_or("").to_string(),
            ext_info: v["ext_info"].as_str().unwrap_or("").to_string(),
            encrypted_data_key: v["encrypted_data_key"].as_str().unwrap_or("").to_string(),
            created_time: v["created_time"].as_i64().unwrap_or(0),
            modified_time: v["modified_time"].as_i64().unwrap_or(0),
        }
    }

    /// Convert a typed `StoredConfigHistory` directly into a
    /// `ConfigHistoryStorageData`.
    ///
    /// The filtered history search already has the deserialized typed record;
    /// building the response from it avoids the `serde_json::to_value` ->
    /// `json_to_history` round-trip, whose `unwrap_or_default()` silently
    /// turned a serialization failure into an all-empty record. Crate-visible
    /// so the distributed backend's predecessor lookup can reuse it.
    pub(crate) fn typed_to_history(
        stored: &batata_consistency::raft::state_machine::StoredConfigHistory,
    ) -> ConfigHistoryStorageData {
        ConfigHistoryStorageData {
            id: stored.id,
            data_id: stored.data_id.clone(),
            group: stored.group.clone(),
            tenant: stored.tenant.clone(),
            content: stored.content.clone(),
            md5: stored.md5.clone(),
            app_name: stored.app_name.clone(),
            src_user: stored.src_user.clone().unwrap_or_default(),
            src_ip: stored.src_ip.clone().unwrap_or_default(),
            op_type: stored.op_type.clone(),
            publish_type: stored.publish_type.clone(),
            gray_name: stored.gray_name.clone(),
            ext_info: stored.ext_info.clone(),
            encrypted_data_key: stored.encrypted_data_key.clone(),
            created_time: stored.created_time,
            modified_time: stored.modified_time,
        }
    }

    /// Convert a JSON value from RocksDB into a [`ConfigGrayStorageData`].
    pub fn json_to_gray(v: &serde_json::Value) -> ConfigGrayStorageData {
        ConfigGrayStorageData {
            id: v["id"].as_i64().unwrap_or(0),
            data_id: v["data_id"].as_str().unwrap_or("").to_string(),
            group: v["group"].as_str().unwrap_or("").to_string(),
            tenant: v["tenant"].as_str().unwrap_or("").to_string(),
            content: v["content"].as_str().unwrap_or("").to_string(),
            md5: v["md5"].as_str().unwrap_or("").to_string(),
            app_name: v["app_name"].as_str().unwrap_or("").to_string(),
            gray_name: v["gray_name"].as_str().unwrap_or("").to_string(),
            gray_rule: v["gray_rule"].as_str().unwrap_or("").to_string(),
            encrypted_data_key: v["encrypted_data_key"].as_str().unwrap_or("").to_string(),
            src_user: v["src_user"].as_str().unwrap_or("").to_string(),
            src_ip: v["src_ip"].as_str().unwrap_or("").to_string(),
            created_time: v["created_time"].as_i64().unwrap_or(0),
            modified_time: v["modified_time"].as_i64().unwrap_or(0),
        }
    }

    /// Convert a JSON value from RocksDB into a [`NamespaceInfo`].
    pub fn json_to_namespace(v: &serde_json::Value, config_count: i64) -> NamespaceInfo {
        NamespaceInfo {
            namespace_id: v["namespace_id"].as_str().unwrap_or("").to_string(),
            namespace_name: v["namespace_name"].as_str().unwrap_or("").to_string(),
            namespace_desc: v["namespace_desc"].as_str().unwrap_or("").to_string(),
            config_count,
            quota: 200,
        }
    }

    /// Convert a JSON value from RocksDB into a [`UserInfo`].
    pub fn json_to_user(v: &serde_json::Value) -> UserInfo {
        let source = v["source"].as_str().unwrap_or("");
        UserInfo {
            username: v["username"].as_str().unwrap_or("").to_string(),
            password: v["password_hash"].as_str().unwrap_or("").to_string(),
            enabled: v["enabled"].as_bool().unwrap_or(true),
            source: if source.is_empty() {
                "local".to_string()
            } else {
                source.to_string()
            },
        }
    }

    /// Convert a JSON value from RocksDB into a [`RoleInfo`].
    pub fn json_to_role(v: &serde_json::Value) -> RoleInfo {
        RoleInfo {
            role: v["role"].as_str().unwrap_or("").to_string(),
            username: v["username"].as_str().unwrap_or("").to_string(),
        }
    }

    /// Convert a JSON value from RocksDB into a [`PermissionInfo`].
    pub fn json_to_permission(v: &serde_json::Value) -> PermissionInfo {
        PermissionInfo {
            role: v["role"].as_str().unwrap_or("").to_string(),
            resource: v["resource"].as_str().unwrap_or("").to_string(),
            action: v["action"].as_str().unwrap_or("").to_string(),
        }
    }

    /// Generate a cluster-unique history ID: timestamp-seeded sequence + a
    /// per-process salt in the low bits.
    ///
    /// Two failure modes have to be avoided:
    /// * the timestamp alone is NOT unique — two publishes inside the same
    ///   millisecond (routine when tests or clients run concurrently) produce
    ///   the same `nid`, and `config_history_find_by_id` then returns whichever
    ///   entry comes first in key order, i.e. a detail for a *different*
    ///   data_id;
    /// * the sequence is process-local, so in an embedded **cluster** a node
    ///   that becomes Raft leader later starts its own counter from the wall
    ///   clock and can hand out ids the previous leader already used.
    ///
    /// The counter keeps ids monotonic within a process; the salt keeps two
    /// processes from ever emitting the same id. Seeding the sequence from the
    /// wall clock keeps ids moving forward across restarts.
    fn generate_history_id() -> u64 {
        static LAST_HISTORY_ID: AtomicU64 = AtomicU64::new(0);
        static SALT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let salt = *SALT.get_or_init(|| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            std::hash::Hasher::write_u32(&mut hasher, std::process::id());
            std::hash::Hasher::write_u64(
                &mut hasher,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0),
            );
            (std::hash::Hasher::finish(&hasher) & 0xFFFF) | 1
        });

        let now = batata_common::datetime::Utc::now().timestamp_millis() as u64;
        // try_update hands back the value the CAS saw, not the one it stored,
        // so the +1 has to be applied here too.
        let prev = LAST_HISTORY_ID
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |prev| {
                Some(prev.max(now) + 1)
            })
            .unwrap_or(now);
        ((prev.max(now) + 1) << 16) | salt
    }
}

/// Scan helpers executed on the bounded blocking pool so heavy RocksDB
/// iterations never stall single-threaded Actix HTTP workers.
impl EmbeddedPersistService {
    fn config_history_get_previous_raw(
        db: &rocksdb::DB,
        prefix: &str,
        current_nid: i64,
    ) -> anyhow::Result<Option<ConfigHistoryStorageData>> {
        let cf = db
            .cf_handle(CF_CONFIG_HISTORY)
            .ok_or_else(|| anyhow::anyhow!("Column family {} not found", CF_CONFIG_HISTORY))?;
        let mut best: Option<serde_json::Value> = None;
        let mut best_id: i64 = 0;
        let iter = db.prefix_iterator_cf(cf, prefix.as_bytes());
        for item in iter {
            let (key, value) =
                item.map_err(|e| anyhow::anyhow!("RocksDB iterator error: {}", e))?;
            let key_str = String::from_utf8_lossy(&key);
            if !key_str.starts_with(prefix) {
                break;
            }
            let stored: batata_consistency::raft::state_machine::StoredConfigHistory =
                bincode::deserialize(&value)?;
            let id = stored.id as i64;
            if id < current_nid && id > best_id {
                best_id = id;
                best = Some(serde_json::to_value(&stored)?);
            }
        }
        Ok(best.as_ref().map(Self::json_to_history))
    }

    fn config_history_search_with_filters_raw(
        db: &rocksdb::DB,
        prefix: &str,
        op_type: Option<&str>,
        src_user: Option<&str>,
        start_time: Option<i64>,
        end_time: Option<i64>,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<ConfigHistoryStorageData>> {
        let cf = db
            .cf_handle(CF_CONFIG_HISTORY)
            .ok_or_else(|| anyhow::anyhow!("Column family {} not found", CF_CONFIG_HISTORY))?;
        let (offset, page_size) = clamp_page(page_no, page_size);
        let limit = offset.saturating_add(page_size) as usize;
        let mut window: std::collections::BTreeMap<
            i64,
            batata_consistency::raft::state_machine::StoredConfigHistory,
        > = std::collections::BTreeMap::new();
        let mut total = 0u64;
        let iter = db.prefix_iterator_cf(cf, prefix.as_bytes());
        for item in iter {
            let (key, value) =
                item.map_err(|e| anyhow::anyhow!("RocksDB iterator error: {}", e))?;
            let key_str = String::from_utf8_lossy(&key);
            if !key_str.starts_with(prefix) {
                break;
            }
            let stored: batata_consistency::raft::state_machine::StoredConfigHistory =
                bincode::deserialize(&value)?;
            if let Some(op) = op_type
                && stored.op_type != op
            {
                continue;
            }
            if let Some(user) = src_user {
                let entry_user = stored.src_user.as_deref().unwrap_or("");
                if !entry_user.contains(user) {
                    continue;
                }
            }
            if let Some(start) = start_time
                && stored.modified_time < start
            {
                continue;
            }
            if let Some(end) = end_time
                && stored.modified_time > end
            {
                continue;
            }
            total += 1;
            window.insert(stored.id, stored);
            if window.len() > limit {
                let _ = window.pop_first();
            }
        }
        let page_items: Vec<ConfigHistoryStorageData> = window
            .into_iter()
            .rev()
            .skip(offset as usize)
            .take(page_size as usize)
            .map(|(_, stored)| Self::typed_to_history(&stored))
            .collect();
        Ok(Page::new(total, page_no, page_size, page_items))
    }

    fn config_find_by_namespace_raw(
        db: &rocksdb::DB,
        prefix: &str,
    ) -> anyhow::Result<Vec<ConfigStorageData>> {
        let cf = db
            .cf_handle(CF_CONFIG)
            .ok_or_else(|| anyhow::anyhow!("Column family {} not found", CF_CONFIG))?;
        let mut results = Vec::new();
        let iter = db.prefix_iterator_cf(cf, prefix.as_bytes());
        for item in iter {
            let (key, value) =
                item.map_err(|e| anyhow::anyhow!("RocksDB iterator error: {}", e))?;
            let key_str = String::from_utf8_lossy(&key);
            if !key_str.starts_with(prefix) {
                break;
            }
            let stored: batata_consistency::raft::state_machine::StoredConfig =
                bincode::deserialize(&value)?;
            let mut json = serde_json::to_value(&stored)?;
            let id = config_id::lookup_config_id_by_config_key(db, &key)?.unwrap_or(0);
            if let Some(obj) = json.as_object_mut() {
                obj.insert("id".to_string(), serde_json::Value::from(id));
            }
            results.push(Self::json_to_config(&json));
        }
        Ok(results)
    }

    fn user_search_raw(db: &rocksdb::DB, username: &str) -> anyhow::Result<Vec<String>> {
        let cf = db
            .cf_handle(CF_USERS)
            .ok_or_else(|| anyhow::anyhow!("Column family {} not found", CF_USERS))?;
        let mut results = Vec::new();
        let iter = db.iterator_cf(cf, rocksdb::IteratorMode::Start);
        for item in iter {
            let (_, value) = item.map_err(|e| anyhow::anyhow!("RocksDB iterator error: {}", e))?;
            let stored: batata_consistency::raft::state_machine::StoredUser =
                bincode::deserialize(&value)?;
            if username.is_empty() || stored.username.contains(username) {
                results.push(stored.username);
            }
        }
        Ok(results)
    }
}

#[async_trait]
impl ConfigPersistence for EmbeddedPersistService {
    async fn config_find_one(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Option<ConfigStorageData>> {
        let stored = self.reader.get_config_typed(data_id, group, namespace_id)?;
        match stored {
            Some(stored) => {
                let id = self
                    .reader
                    .get_config_id(data_id, group, namespace_id)?
                    .unwrap_or(0);
                Ok(Some(ConfigStorageData::from_stored_with_id(stored, id)))
            }
            None => Ok(None),
        }
    }

    async fn config_search_page(
        &self,
        page_no: u64,
        page_size: u64,
        namespace_id: &str,
        data_id: &str,
        group_id: &str,
        app_name: &str,
        tags: Vec<String>,
        types: Vec<String>,
        content: &str,
        accurate: bool,
    ) -> anyhow::Result<Page<ConfigStorageData>> {
        let (items, total) = self.reader.search_configs(
            namespace_id,
            data_id,
            group_id,
            app_name,
            &tags,
            &types,
            content,
            page_no,
            page_size,
            accurate,
        )?;

        let page_items = items.iter().map(Self::json_to_config).collect();
        Ok(Page::new(total, page_no, page_size, page_items))
    }

    async fn config_create_or_update_inner(
        &self,
        data_id: &str,
        group_id: &str,
        tenant_id: &str,
        content: &str,
        app_name: &str,
        src_user: &str,
        src_ip: &str,
        config_tags: &str,
        desc: &str,
        r#use: &str,
        effect: &str,
        r#type: &str,
        schema: &str,
        encrypted_data_key: &str,
        cas_md5: Option<&str>,
        change_message: Option<&str>,
    ) -> anyhow::Result<bool> {
        // Serialize the whole read -> CAS check -> WriteBatch sequence so two
        // concurrent publishes cannot both observe the same pre-write md5 and
        // both pass the check. This method has no `.await`, so the std::sync
        // guard keeps the async_trait future Send and never blocks a runtime
        // worker across an await.
        let _cas_guard = self
            .config_cas_shard(data_id, group_id, tenant_id)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let key = RocksStateMachine::config_key(data_id, group_id, tenant_id);
        let now = batata_common::datetime::Utc::now().timestamp_millis();
        let md5_val = Self::compute_md5(content);

        // Check if config already exists
        let existing = self.reader.get_config(data_id, group_id, tenant_id)?;
        let is_update = existing.is_some();

        // CAS check: if cas_md5 provided, verify current MD5 matches
        if let Some(expected_md5) = cas_md5 {
            if let Some(ref ex) = existing {
                let current_md5 = ex["md5"].as_str().unwrap_or("");
                if current_md5 != expected_md5 {
                    anyhow::bail!(
                        "CAS conflict: expected md5={}, actual md5={}",
                        expected_md5,
                        current_md5
                    );
                }
            } else if !expected_md5.is_empty() {
                anyhow::bail!("CAS conflict: config does not exist");
            }
        }
        let created_time = if let Some(ref ex) = existing {
            ex["created_time"].as_i64().unwrap_or(now)
        } else {
            now
        };

        let stored_config = batata_consistency::raft::state_machine::StoredConfig {
            data_id: data_id.to_string(),
            group: group_id.to_string(),
            tenant: tenant_id.to_string(),
            content: content.to_string(),
            md5: md5_val.clone(),
            config_type: if r#type.is_empty() {
                None
            } else {
                Some(r#type.to_string())
            },
            app_name: Some(app_name.to_string()),
            config_tags: Some(config_tags.to_string()),
            desc: Some(desc.to_string()),
            r#use: Some(r#use.to_string()),
            effect: Some(effect.to_string()),
            schema: Some(schema.to_string()),
            encrypted_data_key: Some(encrypted_data_key.to_string()),
            src_user: Some(src_user.to_string()),
            src_ip: Some(src_ip.to_string()),
            created_time,
            modified_time: now,
        };

        // Upstream inserts a "U" history row from the OLD ConfigAllInfo
        // (content, md5, appName, encryptedDataKey, ext_info) plus the new
        // operation's srcIp/srcUser/changeMessage. See upstream
        // `EmbeddedConfigInfoPersistServiceImpl#updateConfigInfo`.
        let (history_content, history_md5, history_app, history_enc_key, mut ext_info) =
            if is_update && let Some(ref ex) = existing {
                let old_ext = crate::model::build_formal_ext_info(
                    ex["config_type"].as_str().unwrap_or(""),
                    ex["config_tags"].as_str().unwrap_or(""),
                    ex["effect"].as_str().unwrap_or(""),
                    ex["src_user"].as_str().unwrap_or(""),
                    ex["desc"].as_str().unwrap_or(""),
                    ex["use"].as_str().unwrap_or(""),
                    ex["schema"].as_str().unwrap_or(""),
                );
                (
                    ex["content"].as_str().unwrap_or("").to_string(),
                    ex["md5"].as_str().unwrap_or("").to_string(),
                    ex["app_name"].as_str().unwrap_or("").to_string(),
                    ex["encrypted_data_key"].as_str().unwrap_or("").to_string(),
                    serde_json::from_str::<serde_json::Value>(&old_ext).unwrap_or_default(),
                )
            } else {
                (
                    content.to_string(),
                    md5_val.clone(),
                    app_name.to_string(),
                    encrypted_data_key.to_string(),
                    serde_json::from_str(&crate::model::build_formal_ext_info(
                        r#type,
                        config_tags,
                        effect,
                        src_user,
                        desc,
                        r#use,
                        schema,
                    ))
                    .unwrap_or_default(),
                )
            };
        if let Some(message) = change_message {
            ext_info["change_message"] = serde_json::Value::String(message.to_string());
        }
        let ext_info = ext_info.to_string();

        let history_id = Self::generate_history_id();
        let op_type = if is_update { "U" } else { "I" };
        let history_key =
            RocksStateMachine::config_history_key(data_id, group_id, tenant_id, history_id);
        let stored_history = batata_consistency::raft::state_machine::StoredConfigHistory {
            id: history_id as i64,
            data_id: data_id.to_string(),
            group: group_id.to_string(),
            tenant: tenant_id.to_string(),
            content: history_content,
            md5: history_md5,
            app_name: history_app,
            src_user: Some(src_user.to_string()),
            src_ip: Some(src_ip.to_string()),
            op_type: op_type.to_string(),
            publish_type: "formal".to_string(),
            gray_name: String::new(),
            ext_info,
            encrypted_data_key: history_enc_key,
            created_time: now,
            modified_time: now,
        };

        // Atomic config + history write using WriteBatch (bincode-encoded).
        let cf_config = self
            .db
            .cf_handle(CF_CONFIG)
            .ok_or_else(|| anyhow::anyhow!("Column family {} not found", CF_CONFIG))?;
        let cf_history = self
            .db
            .cf_handle(CF_CONFIG_HISTORY)
            .ok_or_else(|| anyhow::anyhow!("Column family {} not found", CF_CONFIG_HISTORY))?;
        let config_bytes = bincode::serialize(&stored_config)?;
        let history_bytes = bincode::serialize(&stored_history)?;
        let mut batch = rocksdb::WriteBatch::default();
        batch.put_cf(&cf_config, key.as_bytes(), &config_bytes);
        batch.put_cf(&cf_history, history_key.as_bytes(), &history_bytes);
        // Hold the ID sequence lock until the atomic batch commits so no two
        // concurrent publishes can claim the same numeric config ID.
        let _id_guard = self
            .config_id_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        config_id::ensure_config_id_ops(&self.db, data_id, group_id, tenant_id, &mut batch)?;
        self.db.write(batch)?;

        Ok(true)
    }

    async fn config_delete(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        gray_name: &str,
        client_ip: &str,
        src_user: &str,
    ) -> anyhow::Result<bool> {
        if !gray_name.is_empty() {
            return self
                .config_delete_gray(data_id, group, namespace_id, gray_name, client_ip, src_user)
                .await;
        }

        let key = RocksStateMachine::config_key(data_id, group, namespace_id);
        // Serialize with publishes on the same config key and with all ID
        // sequence allocations, matching the shard -> id_lock order.
        let _cas_guard = self
            .config_cas_shard(data_id, group, namespace_id)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _id_guard = self
            .config_id_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        // Get existing config for history
        let existing = self.reader.get_config(data_id, group, namespace_id)?;
        let Some(existing) = existing else {
            return Ok(false);
        };

        // Atomic delete + history insert using WriteBatch
        let ext_info = crate::model::build_formal_ext_info(
            existing["config_type"].as_str().unwrap_or(""),
            existing["config_tags"].as_str().unwrap_or(""),
            existing["effect"].as_str().unwrap_or(""),
            existing["src_user"].as_str().unwrap_or(""),
            existing["desc"].as_str().unwrap_or(""),
            existing["use"].as_str().unwrap_or(""),
            existing["schema"].as_str().unwrap_or(""),
        );

        let history_id = Self::generate_history_id();
        let now = batata_common::datetime::Utc::now().timestamp_millis();
        let history_key =
            RocksStateMachine::config_history_key(data_id, group, namespace_id, history_id);
        let stored_history = batata_consistency::raft::state_machine::StoredConfigHistory {
            id: history_id as i64,
            data_id: data_id.to_string(),
            group: group.to_string(),
            tenant: namespace_id.to_string(),
            content: existing["content"].as_str().unwrap_or("").to_string(),
            md5: existing["md5"].as_str().unwrap_or("").to_string(),
            app_name: existing["app_name"].as_str().unwrap_or("").to_string(),
            src_user: Some(src_user.to_string()),
            src_ip: Some(client_ip.to_string()),
            op_type: "D".to_string(),
            publish_type: "formal".to_string(),
            gray_name: String::new(),
            ext_info,
            encrypted_data_key: existing["encrypted_data_key"]
                .as_str()
                .unwrap_or("")
                .to_string(),
            created_time: now,
            modified_time: now,
        };

        let cf_config = self
            .db
            .cf_handle(CF_CONFIG)
            .ok_or_else(|| anyhow::anyhow!("Column family {} not found", CF_CONFIG))?;
        let cf_history = self
            .db
            .cf_handle(CF_CONFIG_HISTORY)
            .ok_or_else(|| anyhow::anyhow!("Column family {} not found", CF_CONFIG_HISTORY))?;
        let history_bytes = bincode::serialize(&stored_history)?;
        let mut batch = rocksdb::WriteBatch::default();
        batch.delete_cf(&cf_config, key.as_bytes());
        batch.put_cf(&cf_history, history_key.as_bytes(), &history_bytes);
        config_id::delete_config_id_ops(&self.db, data_id, group, namespace_id, &mut batch)?;
        self.db.write(batch)?;

        Ok(true)
    }

    async fn config_find_gray_one(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Option<ConfigGrayStorageData>> {
        let json = self.reader.get_config_gray(data_id, group, namespace_id)?;
        Ok(json.as_ref().map(Self::json_to_gray))
    }

    async fn config_create_or_update_gray(
        &self,
        data_id: &str,
        group_id: &str,
        tenant_id: &str,
        content: &str,
        gray_name: &str,
        gray_rule: &str,
        src_user: &str,
        src_ip: &str,
        app_name: &str,
        encrypted_data_key: &str,
        cas_md5: Option<&str>,
    ) -> anyhow::Result<bool> {
        // Same CAS serialization as `config_create_or_update`: the gray read,
        // check and write must be atomic with respect to other publishes. No
        // `.await` in this method, so a std::sync guard is safe here.
        let _cas_guard = self
            .config_cas_shard_for_gray(data_id, group_id, tenant_id, gray_name)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let key = RocksStateMachine::config_gray_key(data_id, group_id, tenant_id, gray_name);
        let now = batata_common::datetime::Utc::now().timestamp_millis();
        let md5_val = Self::compute_md5(content);
        let cf = self.cf(CF_CONFIG_GRAY)?;

        // Exact-key lookup: gray versions are keyed by (tenant, group, data,
        // grayName); CAS must compare the same grayName being written.
        let existing: Option<batata_consistency::raft::state_machine::StoredConfigGray> = self
            .db
            .get_cf(cf, key.as_bytes())
            .map_err(|e| anyhow::anyhow!("RocksDB get error: {}", e))?
            .and_then(|bytes| bincode::deserialize(&bytes).ok());

        // Upstream `insertOrUpdateGrayCas` inserts a missing row even when
        // casMd5 is supplied; CAS only guards updates of an existing row.
        if let (Some(expected_md5), Some(ex)) = (cas_md5, &existing) {
            // Upstream `updateConfigInfo4GrayCas`: empty/null stored md5
            // bypasses the comparison (`md5 = ? OR md5 IS NULL OR md5 = ''`).
            if !ex.md5.is_empty() && ex.md5 != expected_md5 {
                anyhow::bail!(
                    "CAS conflict: expected md5={}, actual md5={}",
                    expected_md5,
                    ex.md5
                );
            }
        }

        let created_time = existing.as_ref().map(|ex| ex.created_time).unwrap_or(now);
        let (history_content, history_md5, history_ext, history_app, history_enc_key) =
            match &existing {
                Some(ex) => (
                    ex.content.clone(),
                    ex.md5.clone(),
                    crate::sql::config::build_gray_ext_info(gray_name, &ex.gray_rule, &ex.src_user)
                        .unwrap_or_default(),
                    ex.app_name.clone(),
                    ex.encrypted_data_key.clone(),
                ),
                None => (
                    content.to_string(),
                    md5_val.clone(),
                    crate::sql::config::build_gray_ext_info(gray_name, gray_rule, src_user)
                        .unwrap_or_default(),
                    app_name.to_string(),
                    encrypted_data_key.to_string(),
                ),
            };

        let stored_gray = batata_consistency::raft::state_machine::StoredConfigGray {
            data_id: data_id.to_string(),
            group: group_id.to_string(),
            tenant: tenant_id.to_string(),
            content: content.to_string(),
            md5: md5_val,
            app_name: app_name.to_string(),
            gray_name: gray_name.to_string(),
            gray_rule: gray_rule.to_string(),
            encrypted_data_key: encrypted_data_key.to_string(),
            src_user: src_user.to_string(),
            src_ip: src_ip.to_string(),
            created_time,
            modified_time: now,
        };

        let history_id = Self::generate_history_id();
        let history_key =
            RocksStateMachine::config_history_key(data_id, group_id, tenant_id, history_id);
        let stored_history = batata_consistency::raft::state_machine::StoredConfigHistory {
            id: history_id as i64,
            data_id: data_id.to_string(),
            group: group_id.to_string(),
            tenant: tenant_id.to_string(),
            content: history_content,
            md5: history_md5,
            app_name: history_app,
            src_user: Some(src_user.to_string()),
            src_ip: Some(src_ip.to_string()),
            op_type: if existing.is_some() { "U" } else { "I" }.to_string(),
            publish_type: "gray".to_string(),
            gray_name: gray_name.to_string(),
            ext_info: history_ext,
            encrypted_data_key: history_enc_key,
            created_time: now,
            modified_time: now,
        };

        let cf_history = self.cf(CF_CONFIG_HISTORY)?;
        let bytes = bincode::serialize(&stored_gray)?;
        let history_bytes = bincode::serialize(&stored_history)?;
        let mut batch = rocksdb::WriteBatch::default();
        batch.put_cf(cf, key.as_bytes(), &bytes);
        batch.put_cf(&cf_history, history_key.as_bytes(), &history_bytes);
        self.db
            .write(batch)
            .map_err(|e| anyhow::anyhow!("RocksDB write error: {}", e))?;
        self.invalidate_gray_cache(data_id, group_id, tenant_id);
        Ok(true)
    }

    async fn config_find_all_grays(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Vec<ConfigGrayStorageData>> {
        let key = (
            data_id.to_string(),
            group.to_string(),
            namespace_id.to_string(),
        );
        if let Some(cached) = self.gray_cache.get(&key) {
            return Ok(cached);
        }
        // A reader error is never cached: the Err must reach the caller just
        // as before, and the next attempt may succeed.
        let jsons = self
            .reader
            .get_all_config_grays(data_id, group, namespace_id)?;
        let grays: Vec<ConfigGrayStorageData> = jsons.iter().map(Self::json_to_gray).collect();
        self.gray_cache.insert(key, grays.clone());
        Ok(grays)
    }

    async fn config_delete_gray(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        gray_name: &str,
        client_ip: &str,
        src_user: &str,
    ) -> anyhow::Result<bool> {
        let cf = self.cf(CF_CONFIG_GRAY)?;
        let cf_history = self.cf(CF_CONFIG_HISTORY)?;
        let now = batata_common::datetime::Utc::now().timestamp_millis();

        if !gray_name.is_empty() {
            // Delete a specific gray config by name and record gray delete history.
            let key = RocksStateMachine::config_gray_key(data_id, group, namespace_id, gray_name);
            let Some(bytes) = self
                .db
                .get_cf(cf, key.as_bytes())
                .map_err(|e| anyhow::anyhow!("RocksDB get error: {}", e))?
            else {
                return Ok(false);
            };
            let existing: batata_consistency::raft::state_machine::StoredConfigGray =
                bincode::deserialize(&bytes)?;
            let history_id = Self::generate_history_id();
            let history_key =
                RocksStateMachine::config_history_key(data_id, group, namespace_id, history_id);
            let stored_history = batata_consistency::raft::state_machine::StoredConfigHistory {
                id: history_id as i64,
                data_id: data_id.to_string(),
                group: group.to_string(),
                tenant: namespace_id.to_string(),
                content: existing.content.clone(),
                md5: existing.md5.clone(),
                app_name: existing.app_name.clone(),
                src_user: Some(src_user.to_string()),
                src_ip: Some(client_ip.to_string()),
                op_type: "D".to_string(),
                publish_type: "gray".to_string(),
                gray_name: existing.gray_name.clone(),
                ext_info: crate::sql::config::build_gray_ext_info(
                    &existing.gray_name,
                    &existing.gray_rule,
                    &existing.src_user,
                )
                .unwrap_or_default(),
                encrypted_data_key: existing.encrypted_data_key.clone(),
                created_time: now,
                modified_time: now,
            };
            let history_bytes = bincode::serialize(&stored_history)?;
            let mut batch = rocksdb::WriteBatch::default();
            batch.delete_cf(cf, key.as_bytes());
            batch.put_cf(&cf_history, history_key.as_bytes(), &history_bytes);
            self.db
                .write(batch)
                .map_err(|e| anyhow::anyhow!("RocksDB delete error: {}", e))?;
            self.invalidate_gray_cache(data_id, group, namespace_id);
            return Ok(true);
        }

        // Delete all gray configs for this data_id/group/namespace
        let prefix = Self::config_scan_prefix(namespace_id, group, data_id);
        // An empty tenant yields an empty prefix (full CF scan). Never perform
        // a full-scan delete: it would remove grays belonging to every tenant.
        if prefix.is_empty() {
            return Ok(false);
        }
        let mut keys_to_delete = Vec::new();
        let mut grays_to_delete: Vec<batata_consistency::raft::state_machine::StoredConfigGray> =
            Vec::new();

        let iter = self.db.prefix_iterator_cf(cf, prefix.as_bytes());
        for item in iter {
            let (key, value) =
                item.map_err(|e| anyhow::anyhow!("RocksDB iterator error: {}", e))?;
            let key_str = String::from_utf8_lossy(&key);
            if !key_str.starts_with(&prefix) {
                break;
            }
            keys_to_delete.push(key.to_vec());
            if let Ok(gray) = bincode::deserialize::<
                batata_consistency::raft::state_machine::StoredConfigGray,
            >(&value)
            {
                grays_to_delete.push(gray);
            }
        }

        if keys_to_delete.is_empty() {
            return Ok(false);
        }

        let mut batch = rocksdb::WriteBatch::default();
        for key in &keys_to_delete {
            batch.delete_cf(cf, key);
        }
        for existing in &grays_to_delete {
            let history_id = Self::generate_history_id();
            let history_key =
                RocksStateMachine::config_history_key(data_id, group, namespace_id, history_id);
            let stored_history = batata_consistency::raft::state_machine::StoredConfigHistory {
                id: history_id as i64,
                data_id: data_id.to_string(),
                group: group.to_string(),
                tenant: namespace_id.to_string(),
                content: existing.content.clone(),
                md5: existing.md5.clone(),
                app_name: existing.app_name.clone(),
                src_user: Some(src_user.to_string()),
                src_ip: Some(client_ip.to_string()),
                op_type: "D".to_string(),
                publish_type: "gray".to_string(),
                gray_name: existing.gray_name.clone(),
                ext_info: crate::sql::config::build_gray_ext_info(
                    &existing.gray_name,
                    &existing.gray_rule,
                    &existing.src_user,
                )
                .unwrap_or_default(),
                encrypted_data_key: existing.encrypted_data_key.clone(),
                created_time: now,
                modified_time: now,
            };
            let history_bytes = bincode::serialize(&stored_history)?;
            batch.put_cf(&cf_history, history_key.as_bytes(), &history_bytes);
        }
        self.db
            .write(batch)
            .map_err(|e| anyhow::anyhow!("RocksDB batch delete error: {}", e))?;
        self.invalidate_gray_cache(data_id, group, namespace_id);

        Ok(true)
    }

    async fn config_batch_delete(
        &self,
        ids: &[i64],
        client_ip: &str,
        src_user: &str,
    ) -> anyhow::Result<usize> {
        let mut deleted = 0usize;
        for id in ids {
            for config in self.config_find_by_ids(&[*id]).await? {
                if self
                    .config_delete(
                        &config.data_id,
                        &config.group,
                        &config.tenant,
                        "",
                        client_ip,
                        src_user,
                    )
                    .await?
                {
                    deleted += 1;
                }
            }
        }
        Ok(deleted)
    }

    async fn config_history_find_by_id(
        &self,
        nid: i64,
    ) -> anyhow::Result<Option<ConfigHistoryStorageData>> {
        let json = self.reader.get_config_history_by_id(nid)?;
        Ok(json.as_ref().map(Self::json_to_history))
    }

    async fn config_history_search_page(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<ConfigHistoryStorageData>> {
        let (items, total) =
            self.reader
                .search_config_history(data_id, group, namespace_id, page_no, page_size)?;

        let page_items = items.iter().map(Self::json_to_history).collect();
        Ok(Page::new(total, page_no, page_size, page_items))
    }

    async fn config_count_by_namespace(&self, namespace_id: &str) -> anyhow::Result<i64> {
        self.reader.count_configs(namespace_id).map(|v| v as i64)
    }

    async fn config_find_all_group_names(&self, namespace_id: &str) -> anyhow::Result<Vec<String>> {
        self.reader.find_all_group_names(namespace_id)
    }

    async fn config_history_get_previous(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        current_nid: i64,
    ) -> anyhow::Result<Option<ConfigHistoryStorageData>> {
        let prefix = Self::config_scan_prefix(namespace_id, group, data_id);
        let db = self.db.clone();
        batata_common::blocking::run_blocking(move || {
            Self::config_history_get_previous_raw(&db, &prefix, current_nid)
        })
        .await
    }

    async fn config_history_search_with_filters(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        op_type: Option<&str>,
        src_user: Option<&str>,
        start_time: Option<i64>,
        end_time: Option<i64>,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<ConfigHistoryStorageData>> {
        // Build prefix for history entries matching data_id/group/namespace.
        // Empty leading segments fall back to a scan-all prefix.
        let prefix = RocksStateMachine::config_history_prefix(namespace_id, group, data_id);
        let db = self.db.clone();
        let op_type = op_type.map(str::to_string);
        let src_user = src_user.map(str::to_string);
        batata_common::blocking::run_blocking(move || {
            Self::config_history_search_with_filters_raw(
                &db,
                &prefix,
                op_type.as_deref(),
                src_user.as_deref(),
                start_time,
                end_time,
                page_no,
                page_size,
            )
        })
        .await
    }

    async fn config_find_by_namespace(
        &self,
        namespace_id: &str,
    ) -> anyhow::Result<Vec<ConfigStorageData>> {
        let prefix = Self::config_scan_prefix(namespace_id, "", "");
        let db = self.db.clone();
        batata_common::blocking::run_blocking(move || {
            Self::config_find_by_namespace_raw(&db, &prefix)
        })
        .await
    }

    async fn config_find_for_export(
        &self,
        namespace_id: &str,
        group: Option<&str>,
        data_ids: Option<Vec<String>>,
        app_name: Option<&str>,
    ) -> anyhow::Result<Vec<ConfigStorageData>> {
        let all_configs = self.reader.list_configs_for_export(namespace_id)?;
        let mut results = Vec::new();

        for json in &all_configs {
            // Filter by group if provided
            if let Some(g) = group {
                let config_group = json["group"].as_str().unwrap_or("");
                if config_group != g {
                    continue;
                }
            }

            // Filter by data_ids if provided
            if let Some(ref ids) = data_ids {
                let config_data_id = json["data_id"].as_str().unwrap_or("");
                if !ids.iter().any(|id| id == config_data_id) {
                    continue;
                }
            }

            // Filter by app_name if provided
            if let Some(app) = app_name {
                let config_app_name = json["app_name"].as_str().unwrap_or("");
                if config_app_name != app {
                    continue;
                }
            }

            results.push(Self::json_to_config(json));
        }

        Ok(results)
    }

    async fn config_find_by_ids(&self, ids: &[i64]) -> anyhow::Result<Vec<ConfigStorageData>> {
        let mut results = Vec::new();
        for id in ids {
            if let Some((data_id, group, tenant)) = self.reader.get_config_key_by_id(*id)?
                && let Some(stored) = self.reader.get_config_typed(&data_id, &group, &tenant)?
            {
                results.push(ConfigStorageData::from_stored_with_id(stored, *id));
            }
        }
        Ok(results)
    }

    async fn config_update_metadata(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
        config_tags: Option<&str>,
        desc: Option<&str>,
    ) -> anyhow::Result<bool> {
        // Upstream `updateConfigInfoMetadata`: update only non-null fields,
        // refresh gmt_modified, and do not append a history record.
        let Some(mut stored) = self.reader.get_config_typed(data_id, group, namespace_id)? else {
            return Err(anyhow::anyhow!(
                "config is not found for dataId={}, group={}",
                data_id,
                group
            ));
        };
        if let Some(desc) = desc {
            stored.desc = Some(desc.to_string());
        }
        if let Some(config_tags) = config_tags {
            stored.config_tags = Some(config_tags.to_string());
        }
        stored.modified_time = batata_common::datetime::Utc::now().timestamp_millis();
        let cf = self.cf(CF_CONFIG)?;
        let key = RocksStateMachine::config_key(data_id, group, namespace_id);
        self.db
            .put_cf(cf, key.as_bytes(), bincode::serialize(&stored)?)?;
        Ok(true)
    }
}

#[async_trait]
impl NamespacePersistence for EmbeddedPersistService {
    async fn namespace_find_all(&self) -> anyhow::Result<Vec<NamespaceInfo>> {
        let namespaces = self.reader.list_namespaces()?;
        let mut result = Vec::with_capacity(namespaces.len());

        for ns in &namespaces {
            let ns_id = ns["namespace_id"].as_str().unwrap_or("");
            let config_count = self.reader.count_configs(ns_id)? as i64;
            result.push(Self::json_to_namespace(ns, config_count));
        }

        Ok(result)
    }

    async fn namespace_get_by_id(
        &self,
        namespace_id: &str,
    ) -> anyhow::Result<Option<NamespaceInfo>> {
        let json = self.reader.get_namespace(namespace_id)?;
        match json {
            Some(ref v) => {
                let config_count = self.reader.count_configs(namespace_id)? as i64;
                Ok(Some(Self::json_to_namespace(v, config_count)))
            }
            None => Ok(None),
        }
    }

    async fn namespace_create(
        &self,
        namespace_id: &str,
        name: &str,
        desc: &str,
    ) -> anyhow::Result<()> {
        let key = RocksStateMachine::namespace_key(namespace_id);
        let now = batata_common::datetime::Utc::now().timestamp_millis();
        let stored = batata_consistency::raft::state_machine::StoredNamespace {
            namespace_id: namespace_id.to_string(),
            namespace_name: name.to_string(),
            namespace_desc: if desc.is_empty() {
                None
            } else {
                Some(desc.to_string())
            },
            created_time: now,
            modified_time: now,
        };
        let cf = self.cf(CF_NAMESPACE)?;
        self.db
            .put_cf(cf, key.as_bytes(), &bincode::serialize(&stored)?)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
        Ok(())
    }

    async fn namespace_update(
        &self,
        namespace_id: &str,
        name: &str,
        desc: &str,
    ) -> anyhow::Result<bool> {
        let key = RocksStateMachine::namespace_key(namespace_id);

        let existing_json = match self.reader.get_namespace(namespace_id)? {
            Some(v) => v,
            None => return Ok(false),
        };
        let created_time = existing_json["created_time"].as_i64().unwrap_or(0);

        let now = batata_common::datetime::Utc::now().timestamp_millis();
        let stored = batata_consistency::raft::state_machine::StoredNamespace {
            namespace_id: namespace_id.to_string(),
            namespace_name: name.to_string(),
            namespace_desc: if desc.is_empty() {
                None
            } else {
                Some(desc.to_string())
            },
            created_time,
            modified_time: now,
        };
        let cf = self.cf(CF_NAMESPACE)?;
        self.db
            .put_cf(cf, key.as_bytes(), &bincode::serialize(&stored)?)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
        Ok(true)
    }

    async fn namespace_delete(&self, namespace_id: &str) -> anyhow::Result<bool> {
        let key = RocksStateMachine::namespace_key(namespace_id);

        if self.reader.get_namespace(namespace_id)?.is_none() {
            return Ok(false);
        }

        self.delete_key(CF_NAMESPACE, &key)?;
        Ok(true)
    }

    async fn namespace_check(&self, namespace_id: &str) -> anyhow::Result<bool> {
        Ok(self.reader.get_namespace(namespace_id)?.is_some())
    }
}

#[async_trait]
impl AuthPersistence for EmbeddedPersistService {
    async fn user_find_by_username(&self, username: &str) -> anyhow::Result<Option<UserInfo>> {
        let json = self.reader.get_user(username)?;
        Ok(json.as_ref().map(Self::json_to_user))
    }

    async fn user_find_page(
        &self,
        username: &str,
        page_no: u64,
        page_size: u64,
        accurate: bool,
    ) -> anyhow::Result<Page<UserInfo>> {
        let (items, total) = self
            .reader
            .search_users(username, accurate, page_no, page_size)?;
        let page_items = items.iter().map(Self::json_to_user).collect();
        Ok(Page::new(total, page_no, page_size, page_items))
    }

    async fn user_create_with_source(
        &self,
        username: &str,
        password_hash: &str,
        enabled: bool,
        source: &str,
    ) -> anyhow::Result<()> {
        let key = RocksStateMachine::user_key(username);
        let now = batata_common::datetime::Utc::now().timestamp_millis();
        let stored = batata_consistency::raft::state_machine::StoredUser {
            username: username.to_string(),
            password_hash: password_hash.to_string(),
            enabled,
            created_time: now,
            modified_time: now,
            source: source.to_string(),
        };
        let cf = self.cf(CF_USERS)?;
        self.db
            .put_cf(cf, key.as_bytes(), &bincode::serialize(&stored)?)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
        Ok(())
    }

    async fn user_update_password(
        &self,
        username: &str,
        password_hash: &str,
    ) -> anyhow::Result<()> {
        let key = RocksStateMachine::user_key(username);
        let now = batata_common::datetime::Utc::now().timestamp_millis();

        let existing_json = self
            .reader
            .get_user(username)?
            .ok_or_else(|| anyhow::anyhow!("User not found: {}", username))?;

        let stored = batata_consistency::raft::state_machine::StoredUser {
            username: username.to_string(),
            password_hash: password_hash.to_string(),
            enabled: existing_json["enabled"].as_bool().unwrap_or(true),
            created_time: existing_json["created_time"].as_i64().unwrap_or(now),
            modified_time: now,
            source: existing_json["source"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("local")
                .to_string(),
        };
        let cf = self.cf(CF_USERS)?;
        self.db
            .put_cf(cf, key.as_bytes(), &bincode::serialize(&stored)?)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
        Ok(())
    }

    async fn user_delete(&self, username: &str) -> anyhow::Result<()> {
        let key = RocksStateMachine::user_key(username);
        self.delete_key(CF_USERS, &key)
    }

    async fn user_search(&self, username: &str) -> anyhow::Result<Vec<String>> {
        let db = self.db.clone();
        let username = username.to_string();
        batata_common::blocking::run_blocking(move || Self::user_search_raw(&db, &username)).await
    }

    async fn role_find_by_username(&self, username: &str) -> anyhow::Result<Vec<RoleInfo>> {
        let items = self.reader.get_roles_by_username(username)?;
        Ok(items.iter().map(Self::json_to_role).collect())
    }

    async fn role_find_page(
        &self,
        username: &str,
        role: &str,
        page_no: u64,
        page_size: u64,
        accurate: bool,
    ) -> anyhow::Result<Page<RoleInfo>> {
        let (items, total) = self
            .reader
            .search_roles(username, role, accurate, page_no, page_size)?;
        let page_items = items.iter().map(Self::json_to_role).collect();
        Ok(Page::new(total, page_no, page_size, page_items))
    }

    async fn role_create(&self, role: &str, username: &str) -> anyhow::Result<()> {
        let key = RocksStateMachine::role_key(role, username);
        let now = batata_common::datetime::Utc::now().timestamp_millis();
        let stored = batata_consistency::raft::state_machine::StoredRole {
            role: role.to_string(),
            username: username.to_string(),
            created_time: now,
        };
        let cf = self.cf(CF_ROLES)?;
        self.db
            .put_cf(cf, key.as_bytes(), &bincode::serialize(&stored)?)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
        Ok(())
    }

    async fn role_delete(&self, role: &str, username: &str) -> anyhow::Result<()> {
        let key = RocksStateMachine::role_key(role, username);
        self.delete_key(CF_ROLES, &key)
    }

    async fn role_has_global_admin(&self) -> anyhow::Result<bool> {
        self.reader.has_global_admin()
    }

    async fn role_has_global_admin_by_username(&self, username: &str) -> anyhow::Result<bool> {
        self.reader.has_global_admin_by_username(username)
    }

    async fn role_search(&self, role: &str) -> anyhow::Result<Vec<String>> {
        // Use search_roles with empty username pattern, non-accurate, and large page to get all matches
        let (items, _total) = self.reader.search_roles("", role, false, 1, u64::MAX)?;
        let role_names: Vec<String> = items
            .iter()
            .filter_map(|v| {
                v.get("role")
                    .and_then(|r| r.as_str())
                    .map(|s| s.to_string())
            })
            .collect();
        Ok(role_names)
    }

    async fn permission_find_by_role(&self, role: &str) -> anyhow::Result<Vec<PermissionInfo>> {
        let items = self.reader.get_permissions_by_role(role)?;
        Ok(items.iter().map(Self::json_to_permission).collect())
    }

    async fn permission_find_by_roles(
        &self,
        roles: Vec<String>,
    ) -> anyhow::Result<Vec<PermissionInfo>> {
        let items = self.reader.get_permissions_by_roles(&roles)?;
        Ok(items.iter().map(Self::json_to_permission).collect())
    }

    async fn permission_find_page(
        &self,
        role: &str,
        page_no: u64,
        page_size: u64,
        accurate: bool,
    ) -> anyhow::Result<Page<PermissionInfo>> {
        let (items, total) = self
            .reader
            .search_permissions(role, accurate, page_no, page_size)?;
        let page_items = items.iter().map(Self::json_to_permission).collect();
        Ok(Page::new(total, page_no, page_size, page_items))
    }

    async fn permission_find_by_id(
        &self,
        role: &str,
        resource: &str,
        action: &str,
    ) -> anyhow::Result<Option<PermissionInfo>> {
        let key = RocksStateMachine::permission_key(role, resource, action);
        let cf = self.cf(CF_PERMISSIONS)?;

        match self.db.get_cf(cf, key.as_bytes())? {
            Some(data) => {
                let stored: batata_consistency::raft::state_machine::StoredPermission =
                    bincode::deserialize(&data)?;
                let v = serde_json::to_value(&stored)?;
                Ok(Some(Self::json_to_permission(&v)))
            }
            None => Ok(None),
        }
    }

    async fn permission_grant(
        &self,
        role: &str,
        resource: &str,
        action: &str,
    ) -> anyhow::Result<()> {
        let key = RocksStateMachine::permission_key(role, resource, action);
        let now = batata_common::datetime::Utc::now().timestamp_millis();
        let stored = batata_consistency::raft::state_machine::StoredPermission {
            role: role.to_string(),
            resource: resource.to_string(),
            action: action.to_string(),
            created_time: now,
        };
        let cf = self.cf(CF_PERMISSIONS)?;
        self.db
            .put_cf(cf, key.as_bytes(), &bincode::serialize(&stored)?)
            .map_err(|e| anyhow::anyhow!("RocksDB put error: {}", e))?;
        Ok(())
    }

    async fn permission_revoke(
        &self,
        role: &str,
        resource: &str,
        action: &str,
    ) -> anyhow::Result<()> {
        let key = RocksStateMachine::permission_key(role, resource, action);
        self.delete_key(CF_PERMISSIONS, &key)
    }
}

#[async_trait]
impl CapacityPersistence for EmbeddedPersistService {
    async fn capacity_get_tenant(&self, tenant_id: &str) -> anyhow::Result<Option<CapacityInfo>> {
        let key = format!("capacity:tenant:{}", tenant_id);
        match self.db.get(key.as_bytes())? {
            Some(data) => {
                let info: CapacityInfo = serde_json::from_slice(&data)?;
                Ok(Some(info))
            }
            None => Ok(None),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn capacity_upsert_tenant(
        &self,
        tenant_id: &str,
        quota: Option<i32>,
        max_size: Option<i32>,
        max_aggr_count: Option<i32>,
        max_aggr_size: Option<i32>,
        max_history_count: Option<i32>,
    ) -> anyhow::Result<CapacityInfo> {
        let key = format!("capacity:tenant:{}", tenant_id);

        // Read existing or create defaults
        let mut info = match self.db.get(key.as_bytes())? {
            Some(data) => serde_json::from_slice::<CapacityInfo>(&data)?,
            None => CapacityInfo {
                id: None,
                identifier: tenant_id.to_string(),
                quota: 200,
                usage: 0,
                max_size: 102400,
                max_aggr_count: 10000,
                max_aggr_size: 2097152,
                max_history_count: 24,
            },
        };

        // Merge provided fields
        if let Some(v) = quota {
            info.quota = v;
        }
        if let Some(v) = max_size {
            info.max_size = v;
        }
        if let Some(v) = max_aggr_count {
            info.max_aggr_count = v;
        }
        if let Some(v) = max_aggr_size {
            info.max_aggr_size = v;
        }
        if let Some(v) = max_history_count {
            info.max_history_count = v;
        }

        // Compute usage by counting configs in this namespace
        info.usage = self.reader.count_configs(tenant_id)?;

        // Write back
        let json = serde_json::to_vec(&info)?;
        self.db.put(key.as_bytes(), &json)?;

        Ok(info)
    }

    async fn capacity_delete_tenant(&self, tenant_id: &str) -> anyhow::Result<bool> {
        let key = format!("capacity:tenant:{}", tenant_id);
        let exists = self.db.get(key.as_bytes())?.is_some();
        if exists {
            self.db.delete(key.as_bytes())?;
        }
        Ok(exists)
    }

    async fn capacity_get_group(&self, group_id: &str) -> anyhow::Result<Option<CapacityInfo>> {
        let key = format!("capacity:group:{}", group_id);
        match self.db.get(key.as_bytes())? {
            Some(data) => {
                let info: CapacityInfo = serde_json::from_slice(&data)?;
                Ok(Some(info))
            }
            None => Ok(None),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn capacity_upsert_group(
        &self,
        group_id: &str,
        quota: Option<i32>,
        max_size: Option<i32>,
        max_aggr_count: Option<i32>,
        max_aggr_size: Option<i32>,
        max_history_count: Option<i32>,
    ) -> anyhow::Result<CapacityInfo> {
        let key = format!("capacity:group:{}", group_id);

        // Read existing or create defaults
        let mut info = match self.db.get(key.as_bytes())? {
            Some(data) => serde_json::from_slice::<CapacityInfo>(&data)?,
            None => CapacityInfo {
                id: None,
                identifier: group_id.to_string(),
                quota: 200,
                usage: 0,
                max_size: 102400,
                max_aggr_count: 10000,
                max_aggr_size: 2097152,
                max_history_count: 24,
            },
        };

        // Merge provided fields
        if let Some(v) = quota {
            info.quota = v;
        }
        if let Some(v) = max_size {
            info.max_size = v;
        }
        if let Some(v) = max_aggr_count {
            info.max_aggr_count = v;
        }
        if let Some(v) = max_aggr_size {
            info.max_aggr_size = v;
        }
        if let Some(v) = max_history_count {
            info.max_history_count = v;
        }

        // Write back (group capacity uses the stored usage value, no recount)
        let json = serde_json::to_vec(&info)?;
        self.db.put(key.as_bytes(), &json)?;

        Ok(info)
    }

    async fn capacity_delete_group(&self, group_id: &str) -> anyhow::Result<bool> {
        let key = format!("capacity:group:{}", group_id);
        let exists = self.db.get(key.as_bytes())?.is_some();
        if exists {
            self.db.delete(key.as_bytes())?;
        }
        Ok(exists)
    }
}

#[async_trait]
impl PersistenceService for EmbeddedPersistService {
    fn storage_backend(&self) -> StorageBackend {
        StorageBackend::Embedded
    }

    fn deploy_topology(&self) -> DeployTopology {
        DeployTopology::Standalone
    }

    async fn health_check(&self) -> anyhow::Result<()> {
        // Verify we can access column families
        self.cf(CF_CONFIG)?;
        self.cf(CF_NAMESPACE)?;
        self.cf(CF_USERS)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::StorageMode;
    use tempfile::TempDir;

    async fn create_test_service() -> (EmbeddedPersistService, TempDir) {
        create_test_service_with_cas_shards(DEFAULT_CONFIG_CAS_SHARDS).await
    }

    async fn create_test_service_with_cas_shards(
        cas_shards: usize,
    ) -> (EmbeddedPersistService, TempDir) {
        let tmp_dir = TempDir::new().unwrap();
        let sm = RocksStateMachine::new(tmp_dir.path()).await.unwrap();
        let service = EmbeddedPersistService::from_state_machine_with_cas_shards(&sm, cas_shards);
        (service, tmp_dir)
    }

    // ==================== CAS lock sharding ====================

    #[test]
    fn test_cas_shard_index_is_stable_and_bounded() {
        for shards in [1, 16, DEFAULT_CONFIG_CAS_SHARDS, 128, MAX_CONFIG_CAS_SHARDS] {
            for data_id in ["", "a", "app.properties", "bench-multi-0"] {
                for group_id in ["", "DEFAULT_GROUP"] {
                    for tenant_id in ["", "public", "tenant-a"] {
                        let index = EmbeddedPersistService::config_cas_shard_index(
                            data_id, group_id, tenant_id, shards,
                        );
                        assert!(
                            index < shards,
                            "shard index {index} is out of range for {shards} shards"
                        );
                        assert_eq!(
                            index,
                            EmbeddedPersistService::config_cas_shard_index(
                                data_id, group_id, tenant_id, shards
                            ),
                            "the same key must always resolve to the same shard"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn test_cas_shard_index_hashes_every_key_part() {
        let (data_id, group_id, tenant_id) = ("app.properties", "DEFAULT_GROUP", "public");
        let shards = DEFAULT_CONFIG_CAS_SHARDS;
        let base =
            EmbeddedPersistService::config_cas_shard_index(data_id, group_id, tenant_id, shards);

        // With 64 shards, a correct three-part hash lands on another shard well
        // within 64 tries. Dropping any part from the hash collapses every
        // candidate onto `base` and fails the assertion.
        let data_differs = (0..64).any(|i| {
            EmbeddedPersistService::config_cas_shard_index(
                &format!("app-{i}.properties"),
                group_id,
                tenant_id,
                shards,
            ) != base
        });
        assert!(data_differs, "dataId must affect the shard");

        let group_differs = (0..64).any(|i| {
            EmbeddedPersistService::config_cas_shard_index(
                data_id,
                &format!("GROUP-{i}"),
                tenant_id,
                shards,
            ) != base
        });
        assert!(group_differs, "groupId must affect the shard");

        let tenant_differs = (0..64).any(|i| {
            EmbeddedPersistService::config_cas_shard_index(
                data_id,
                group_id,
                &format!("tenant-{i}"),
                shards,
            ) != base
        });
        assert!(tenant_differs, "tenantId must affect the shard");
    }

    #[test]
    fn test_cas_shards_are_distributed_for_every_configured_count() {
        for shards in [16, 32, DEFAULT_CONFIG_CAS_SHARDS, 128] {
            let mut seen = std::collections::HashSet::new();
            for i in 0..shards * 8 {
                seen.insert(EmbeddedPersistService::config_cas_shard_index(
                    &format!("bench-multi-{i}"),
                    "DEFAULT_GROUP",
                    "public",
                    shards,
                ));
            }
            assert!(
                seen.len() > shards / 2,
                "only {} of {} shards were used",
                seen.len(),
                shards
            );
        }
    }

    #[tokio::test]
    async fn test_cas_shard_mutexes_are_independent_for_distinct_keys() {
        let (svc, _tmp) = create_test_service().await;
        let (group, tenant) = ("DEFAULT_GROUP", "public");
        let shards = DEFAULT_CONFIG_CAS_SHARDS;
        let first = "bench-multi-0";
        let other = (1..128)
            .map(|i| format!("bench-multi-{i}"))
            .find(|candidate| {
                EmbeddedPersistService::config_cas_shard_index(candidate, group, tenant, shards)
                    != EmbeddedPersistService::config_cas_shard_index(first, group, tenant, shards)
            })
            .expect("a key on another shard");

        let _held = svc.config_cas_shard(first, group, tenant).lock().unwrap();
        assert!(
            svc.config_cas_shard(&other, group, tenant)
                .try_lock()
                .is_ok(),
            "an unrelated key must not be blocked by another key's CAS guard"
        );
        assert!(
            svc.config_cas_shard(first, group, tenant)
                .try_lock()
                .is_err(),
            "the same key must still be serialized under one guard"
        );
    }

    #[tokio::test]
    async fn test_cas_shard_is_shared_by_gray_publish() {
        let (svc, _tmp) = create_test_service().await;
        let (data_id, group_id, tenant_id) = ("app.properties", "DEFAULT_GROUP", "public");
        let main = svc.config_cas_shard(data_id, group_id, tenant_id);
        for gray_name in ["", "beta", "canary"] {
            let gray = svc.config_cas_shard_for_gray(data_id, group_id, tenant_id, gray_name);
            assert!(
                std::ptr::eq(main, gray),
                "gray publish '{gray_name}' must contend on the main config shard"
            );
        }
    }

    #[tokio::test]
    async fn test_configured_cas_shard_count_is_applied() {
        let cases = [
            (1_usize, 1_usize),
            (16, 16),
            (128, 128),
            (0, 1), // an empty lock vector would make the modulo panic
            (MAX_CONFIG_CAS_SHARDS + 1, MAX_CONFIG_CAS_SHARDS),
        ];
        for (requested, expected) in cases {
            let (svc, _tmp) = create_test_service_with_cas_shards(requested).await;
            assert_eq!(
                svc.config_cas_locks.len(),
                expected,
                "requested {requested} shards"
            );
            // A lookup must stay in range for every configured count.
            let _guard = svc.config_cas_shard("a", "G", "T").lock().unwrap();
        }

        // With one shard, distinct keys still share the single guard.
        let (one, _tmp) = create_test_service_with_cas_shards(1).await;
        assert!(std::ptr::eq(
            one.config_cas_shard("a", "G", "T"),
            one.config_cas_shard("b", "G", "T")
        ));
    }

    // ==================== Config Tests ====================

    #[tokio::test]
    async fn test_config_create_and_find() {
        let (svc, _tmp) = create_test_service().await;

        // Create a config
        let result = svc
            .config_create_or_update(
                "app.properties",
                "DEFAULT_GROUP",
                "public",
                "server.port=8080",
                "my-app",
                "admin",
                "127.0.0.1",
                "",
                "Main config",
                "",
                "",
                "properties",
                "",
                "",
                None,
            )
            .await
            .unwrap();
        assert!(result);

        // Find the config
        let found = svc
            .config_find_one("app.properties", "DEFAULT_GROUP", "public")
            .await
            .unwrap();
        assert!(found.is_some());
        let config = found.unwrap();
        assert_eq!(config.data_id, "app.properties");
        assert_eq!(config.group, "DEFAULT_GROUP");
        assert_eq!(config.tenant, "public");
        assert_eq!(config.content, "server.port=8080");
        assert_eq!(config.config_type, "properties");
        assert_eq!(config.app_name, "my-app");
        assert_eq!(config.desc, "Main config");
        assert!(!config.md5.is_empty());

        // Not found
        let not_found = svc
            .config_find_one("nonexistent", "DEFAULT_GROUP", "public")
            .await
            .unwrap();
        assert!(not_found.is_none());
    }

    #[tokio::test]
    async fn test_config_update_preserves_created_time() {
        let (svc, _tmp) = create_test_service().await;

        // Create
        svc.config_create_or_update(
            "test",
            "G",
            "T",
            "v1",
            "",
            "admin",
            "127.0.0.1",
            "",
            "",
            "",
            "",
            "text",
            "",
            "",
            None,
        )
        .await
        .unwrap();

        let first = svc
            .config_find_one("test", "G", "T")
            .await
            .unwrap()
            .unwrap();
        let created_time = first.created_time;
        assert!(created_time > 0);

        // Update
        svc.config_create_or_update(
            "test",
            "G",
            "T",
            "v2",
            "",
            "admin",
            "127.0.0.1",
            "",
            "",
            "",
            "",
            "text",
            "",
            "",
            None,
        )
        .await
        .unwrap();

        let second = svc
            .config_find_one("test", "G", "T")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.content, "v2");
        assert_eq!(second.created_time, created_time); // created_time preserved
        assert!(second.modified_time >= first.modified_time);
    }

    #[tokio::test]
    async fn test_config_delete() {
        let (svc, _tmp) = create_test_service().await;

        // Create
        svc.config_create_or_update(
            "del-test",
            "G",
            "T",
            "content",
            "",
            "admin",
            "127.0.0.1",
            "",
            "",
            "",
            "",
            "text",
            "",
            "",
            None,
        )
        .await
        .unwrap();

        // Delete
        let deleted = svc
            .config_delete("del-test", "G", "T", "", "127.0.0.1", "admin")
            .await
            .unwrap();
        assert!(deleted);

        // Verify gone
        let found = svc.config_find_one("del-test", "G", "T").await.unwrap();
        assert!(found.is_none());

        // Delete non-existent returns false
        let deleted_again = svc
            .config_delete("del-test", "G", "T", "", "127.0.0.1", "admin")
            .await
            .unwrap();
        assert!(!deleted_again);
    }

    #[tokio::test]
    async fn test_config_search_page() {
        let (svc, _tmp) = create_test_service().await;

        // Create multiple configs
        for i in 0..5 {
            svc.config_create_or_update(
                &format!("data-{}", i),
                "DEFAULT_GROUP",
                "public",
                &format!("content-{}", i),
                "my-app",
                "admin",
                "127.0.0.1",
                "",
                "",
                "",
                "",
                "properties",
                "",
                "",
                None,
            )
            .await
            .unwrap();
        }

        // Search all
        let page = svc
            .config_search_page(1, 10, "public", "", "", "", vec![], vec![], "", false)
            .await
            .unwrap();
        assert_eq!(page.total_count, 5);
        assert_eq!(page.page_items.len(), 5);

        // Search with data_id pattern
        let page = svc
            .config_search_page(1, 10, "public", "data-3", "", "", vec![], vec![], "", false)
            .await
            .unwrap();
        assert_eq!(page.total_count, 1);
        assert_eq!(page.page_items[0].data_id, "data-3");

        // Search with pagination
        let page = svc
            .config_search_page(1, 2, "public", "", "", "", vec![], vec![], "", false)
            .await
            .unwrap();
        assert_eq!(page.total_count, 5);
        assert_eq!(page.page_items.len(), 2);

        // Page 2
        let page2 = svc
            .config_search_page(2, 2, "public", "", "", "", vec![], vec![], "", false)
            .await
            .unwrap();
        assert_eq!(page2.total_count, 5);
        assert_eq!(page2.page_items.len(), 2);

        // Accurate search uses exact equality (upstream findConfigInfo4Page).
        let exact = svc
            .config_search_page(
                1,
                10,
                "public",
                "data-3",
                "",
                "",
                vec![],
                vec!["properties".into()],
                "",
                true,
            )
            .await
            .unwrap();
        assert_eq!(exact.total_count, 1);
        assert_eq!(exact.page_items[0].data_id, "data-3");
        let no_match = svc
            .config_search_page(1, 10, "public", "data-", "", "", vec![], vec![], "", true)
            .await
            .unwrap();
        assert_eq!(no_match.total_count, 0);
    }

    #[tokio::test]
    async fn test_config_count_and_group_names() {
        let (svc, _tmp) = create_test_service().await;

        svc.config_create_or_update(
            "d1", "GROUP_A", "ns1", "c1", "", "", "", "", "", "", "", "text", "", "", None,
        )
        .await
        .unwrap();
        svc.config_create_or_update(
            "d2", "GROUP_A", "ns1", "c2", "", "", "", "", "", "", "", "text", "", "", None,
        )
        .await
        .unwrap();
        svc.config_create_or_update(
            "d3", "GROUP_B", "ns1", "c3", "", "", "", "", "", "", "", "text", "", "", None,
        )
        .await
        .unwrap();

        assert_eq!(svc.config_count_by_namespace("ns1").await.unwrap(), 3);
        assert_eq!(svc.config_count_by_namespace("ns2").await.unwrap(), 0);

        let mut groups = svc.config_find_all_group_names("ns1").await.unwrap();
        groups.sort();
        assert_eq!(groups, vec!["GROUP_A", "GROUP_B"]);
    }

    // ==================== Config History Tests ====================

    #[tokio::test]
    async fn test_config_history_tracking() {
        let (svc, _tmp) = create_test_service().await;

        // Create config (generates history entry with op_type "I")
        svc.config_create_or_update(
            "hist-test",
            "G",
            "T",
            "v1",
            "",
            "admin",
            "127.0.0.1",
            "",
            "",
            "",
            "",
            "text",
            "",
            "",
            None,
        )
        .await
        .unwrap();

        // Update config (generates history entry with op_type "U")
        // Small delay to ensure different timestamp
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        svc.config_create_or_update(
            "hist-test",
            "G",
            "T",
            "v2",
            "",
            "admin",
            "127.0.0.1",
            "",
            "",
            "",
            "",
            "text",
            "",
            "",
            None,
        )
        .await
        .unwrap();

        // Delete config (generates history entry with op_type "D")
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        svc.config_delete("hist-test", "G", "T", "", "127.0.0.1", "admin")
            .await
            .unwrap();

        // Search history
        let page = svc
            .config_history_search_page("hist-test", "G", "T", 1, 10)
            .await
            .unwrap();
        assert_eq!(page.total_count, 3);

        // Verify order (most recent first)
        assert_eq!(page.page_items[0].op_type, "D");
        assert_eq!(page.page_items[1].op_type, "U");
        assert_eq!(page.page_items[2].op_type, "I");

        // Find by ID
        let history_id = page.page_items[0].id;
        let found = svc.config_history_find_by_id(history_id).await.unwrap();
        assert!(found.is_some());
        assert_eq!(found.unwrap().op_type, "D");
    }

    /// Nacos 3.3.1 stores the optional publish message in history ext_info.
    #[tokio::test]
    async fn test_config_change_message_persisted_in_history_ext_info() {
        let (svc, _tmp) = create_test_service().await;
        svc.config_create_or_update_with_change_message(
            "change-msg-test",
            "G",
            "T",
            "v1",
            "",
            "admin",
            "127.0.0.1",
            "",
            "",
            "",
            "",
            "text",
            "",
            "",
            None,
            Some("rollback after incident"),
        )
        .await
        .unwrap();

        let page = svc
            .config_history_search_page("change-msg-test", "G", "T", 1, 10)
            .await
            .unwrap();
        assert_eq!(page.total_count, 1);
        let ext: serde_json::Value =
            serde_json::from_str(&page.page_items[0].ext_info).expect("ext_info JSON");
        assert_eq!(
            ext["change_message"],
            serde_json::json!("rollback after incident")
        );
    }

    /// Upstream `updateConfigInfo` inserts the "U" history row from the OLD
    /// `ConfigAllInfo` metadata, adding only the new operation's srcIp/srcUser
    /// and `change_message`.
    #[tokio::test]
    async fn test_update_history_ext_info_uses_old_metadata() {
        let (svc, _tmp) = create_test_service().await;
        svc.config_create_or_update_with_change_message(
            "hist-ext-test",
            "G",
            "T",
            "v1",
            "old-app",
            "alice",
            "198.51.100.1",
            "tag-alpha,tag-beta",
            "old desc",
            "",
            "",
            "text",
            "",
            "",
            None,
            None,
        )
        .await
        .unwrap();
        svc.config_create_or_update_with_change_message(
            "hist-ext-test",
            "G",
            "T",
            "v2",
            "new-app",
            "bob",
            "203.0.113.9",
            "tag-alpha",
            "new desc",
            "",
            "",
            "json",
            "",
            "",
            None,
            Some("update msg"),
        )
        .await
        .unwrap();

        let page = svc
            .config_history_search_page("hist-ext-test", "G", "T", 1, 10)
            .await
            .unwrap();
        assert_eq!(page.total_count, 2);
        let update = &page.page_items[0];
        assert_eq!(update.op_type, "U");
        assert_eq!(update.content, "v1");
        assert_eq!(update.md5, crate::content_md5("v1"));
        assert_eq!(update.app_name, "old-app");
        assert_eq!(update.src_user, "bob");
        assert_eq!(update.src_ip, "203.0.113.9");
        let ext: serde_json::Value = serde_json::from_str(&update.ext_info).expect("ext_info JSON");
        assert_eq!(ext["c_desc"], "old desc");
        assert_eq!(ext["config_tags"], "tag-alpha,tag-beta");
        assert_eq!(ext["src_user"], "alice");
        assert_eq!(ext["type"], "text");
        assert_eq!(ext["change_message"], "update msg");
    }

    // ==================== Config Gray Tests ====================

    #[tokio::test]
    async fn test_config_gray_crud() {
        let (svc, _tmp) = create_test_service().await;

        // Create gray config
        let result = svc
            .config_create_or_update_gray(
                "gray-test",
                "G",
                "T",
                "gray content",
                "gray-1",
                r#"{"type":"tag","expr":"tag=gray"}"#,
                "admin",
                "127.0.0.1",
                "my-app",
                "",
                None,
            )
            .await
            .unwrap();
        assert!(result);

        // Find gray config
        let found = svc
            .config_find_gray_one("gray-test", "G", "T")
            .await
            .unwrap();
        assert!(found.is_some());
        let gray = found.unwrap();
        assert_eq!(gray.content, "gray content");
        assert_eq!(gray.gray_name, "gray-1");

        // Delete gray config
        let deleted = svc
            .config_delete_gray("gray-test", "G", "T", "", "127.0.0.1", "admin")
            .await
            .unwrap();
        assert!(deleted);

        // Verify gone
        let found = svc
            .config_find_gray_one("gray-test", "G", "T")
            .await
            .unwrap();
        assert!(found.is_none());
    }

    #[tokio::test]
    async fn test_config_find_one_typed_path_matches_legacy_json_path() {
        let (svc, _tmp) = create_test_service().await;
        svc.config_create_or_update(
            "typed-data",
            "G",
            "T",
            "hello",
            "app",
            "alice",
            "127.0.0.1",
            "tag",
            "desc",
            "",
            "",
            "text",
            "",
            "",
            None,
        )
        .await
        .unwrap();

        let typed = svc
            .config_find_one("typed-data", "G", "T")
            .await
            .unwrap()
            .expect("config must exist");
        let legacy_json = svc
            .reader
            .get_config("typed-data", "G", "T")
            .unwrap()
            .expect("config must exist");
        let legacy = EmbeddedPersistService::json_to_config(&legacy_json);
        assert_eq!(
            serde_json::to_value(&typed).unwrap(),
            serde_json::to_value(&legacy).unwrap()
        );
        assert!(typed.id > 0);
        assert_eq!(typed.id, legacy.id);
        assert_eq!(typed.md5, crate::content_md5("hello"));

        let missing = svc.config_find_one("missing", "G", "T").await.unwrap();
        assert!(missing.is_none());
    }

    #[tokio::test]
    async fn test_gray_cache_is_invalidated_by_local_writes() {
        let (svc, _tmp) = create_test_service().await;
        let publish = |content: &'static str| async {
            svc.config_create_or_update_gray(
                "gray-cache",
                "G",
                "T",
                content,
                "beta",
                r#"{"type":"beta","priority":2,"expr":""}"#,
                "admin",
                "127.0.0.1",
                "app",
                "",
                None,
            )
            .await
            .unwrap()
        };

        publish("v1").await;
        // First lookup fills the cache; second proves it is served from cache.
        let first = svc
            .config_find_all_grays("gray-cache", "G", "T")
            .await
            .unwrap();
        let cached = svc
            .config_find_all_grays("gray-cache", "G", "T")
            .await
            .unwrap();
        let values = |grays: &[ConfigGrayStorageData]| {
            grays
                .iter()
                .map(|g| serde_json::to_value(g).unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(values(&first), values(&cached));
        assert_eq!(cached[0].content, "v1");

        // An update must invalidate the cached list even though the same key
        // and gray name were reused.
        publish("v2").await;
        let after_update = svc
            .config_find_all_grays("gray-cache", "G", "T")
            .await
            .unwrap();
        assert_eq!(after_update[0].content, "v2");

        // Deleting one gray by name must invalidate the key as well.
        svc.config_delete_gray("gray-cache", "G", "T", "beta", "127.0.0.1", "admin")
            .await
            .unwrap();
        assert!(
            svc.config_find_all_grays("gray-cache", "G", "T")
                .await
                .unwrap()
                .is_empty()
        );

        // Delete-all path (empty gray name) must invalidate too.
        publish("v3").await;
        let _ = svc
            .config_find_all_grays("gray-cache", "G", "T")
            .await
            .unwrap();
        svc.config_delete_gray("gray-cache", "G", "T", "", "127.0.0.1", "admin")
            .await
            .unwrap();
        assert!(
            svc.config_find_all_grays("gray-cache", "G", "T")
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn test_gray_cache_key_is_scoped_to_data_id_group_and_tenant() {
        let (svc, _tmp) = create_test_service().await;
        for (data, group, tenant) in [
            ("d1", "G", "T"),
            ("d2", "G", "T"),
            ("d1", "G2", "T"),
            ("d1", "G", "T2"),
        ] {
            svc.config_create_or_update_gray(
                data, group, tenant, "content", "beta", "{}", "", "", "", "", None,
            )
            .await
            .unwrap();
            let grays = svc
                .config_find_all_grays(data, group, tenant)
                .await
                .unwrap();
            assert_eq!(grays.len(), 1, "{data}/{group}/{tenant}");
        }
        svc.invalidate_gray_cache("d1", "G", "T");
        // The other keys remain cached; explicit invalidation must be precise.
        assert_eq!(
            svc.config_find_all_grays("d2", "G", "T")
                .await
                .unwrap()
                .len(),
            1
        );
    }

    // ==================== Namespace Tests ====================

    #[tokio::test]
    async fn test_namespace_crud() {
        let (svc, _tmp) = create_test_service().await;

        // Create namespace
        svc.namespace_create("dev", "Development", "Dev environment")
            .await
            .unwrap();

        // Check existence
        assert!(svc.namespace_check("dev").await.unwrap());
        assert!(!svc.namespace_check("nonexistent").await.unwrap());

        // Get by ID
        let ns = svc.namespace_get_by_id("dev").await.unwrap().unwrap();
        assert_eq!(ns.namespace_id, "dev");
        assert_eq!(ns.namespace_name, "Development");
        assert_eq!(ns.namespace_desc, "Dev environment");
        assert_eq!(ns.config_count, 0);

        // Update
        let updated = svc
            .namespace_update("dev", "Dev Updated", "Updated desc")
            .await
            .unwrap();
        assert!(updated);

        let ns = svc.namespace_get_by_id("dev").await.unwrap().unwrap();
        assert_eq!(ns.namespace_name, "Dev Updated");

        // Update non-existent
        let updated = svc.namespace_update("nonexistent", "X", "Y").await.unwrap();
        assert!(!updated);

        // List all
        svc.namespace_create("prod", "Production", "Prod environment")
            .await
            .unwrap();
        let all = svc.namespace_find_all().await.unwrap();
        assert_eq!(all.len(), 2);

        // Delete
        let deleted = svc.namespace_delete("dev").await.unwrap();
        assert!(deleted);
        assert!(!svc.namespace_check("dev").await.unwrap());

        // Delete non-existent
        let deleted = svc.namespace_delete("dev").await.unwrap();
        assert!(!deleted);
    }

    #[tokio::test]
    async fn test_namespace_config_count() {
        let (svc, _tmp) = create_test_service().await;

        svc.namespace_create("ns1", "NS1", "").await.unwrap();

        // Add configs to namespace
        svc.config_create_or_update(
            "d1", "G", "ns1", "c", "", "", "", "", "", "", "", "text", "", "", None,
        )
        .await
        .unwrap();
        svc.config_create_or_update(
            "d2", "G", "ns1", "c", "", "", "", "", "", "", "", "text", "", "", None,
        )
        .await
        .unwrap();

        let ns = svc.namespace_get_by_id("ns1").await.unwrap().unwrap();
        assert_eq!(ns.config_count, 2);
    }

    // ==================== Auth: User Tests ====================

    #[tokio::test]
    async fn test_user_crud() {
        let (svc, _tmp) = create_test_service().await;

        // Create user
        svc.user_create("alice", "hash123", true).await.unwrap();

        // Find by username
        let user = svc.user_find_by_username("alice").await.unwrap().unwrap();
        assert_eq!(user.username, "alice");
        assert_eq!(user.password, "hash123");
        assert!(user.enabled);

        // Not found
        let not_found = svc.user_find_by_username("bob").await.unwrap();
        assert!(not_found.is_none());

        // Update password
        svc.user_update_password("alice", "newhash").await.unwrap();
        let user = svc.user_find_by_username("alice").await.unwrap().unwrap();
        assert_eq!(user.password, "newhash");

        // Delete
        svc.user_delete("alice").await.unwrap();
        let not_found = svc.user_find_by_username("alice").await.unwrap();
        assert!(not_found.is_none());
    }

    #[tokio::test]
    async fn test_user_find_page() {
        let (svc, _tmp) = create_test_service().await;

        svc.user_create("alice", "h", true).await.unwrap();
        svc.user_create("alice_admin", "h", true).await.unwrap();
        svc.user_create("bob", "h", true).await.unwrap();

        // Search with fuzzy match
        let page = svc.user_find_page("alice", 1, 10, false).await.unwrap();
        assert_eq!(page.total_count, 2);

        // Accurate match
        let page = svc.user_find_page("alice", 1, 10, true).await.unwrap();
        assert_eq!(page.total_count, 1);
        assert_eq!(page.page_items[0].username, "alice");

        // All users
        let page = svc.user_find_page("", 1, 10, false).await.unwrap();
        assert_eq!(page.total_count, 3);

        // Pagination
        let page = svc.user_find_page("", 1, 2, false).await.unwrap();
        assert_eq!(page.total_count, 3);
        assert_eq!(page.page_items.len(), 2);
    }

    // ==================== Auth: Role Tests ====================

    #[tokio::test]
    async fn test_role_crud() {
        let (svc, _tmp) = create_test_service().await;

        // Create roles
        svc.role_create("ROLE_ADMIN", "admin").await.unwrap();
        svc.role_create("ROLE_USER", "alice").await.unwrap();

        // Find by username
        let roles = svc.role_find_by_username("admin").await.unwrap();
        assert_eq!(roles.len(), 1);
        assert_eq!(roles[0].role, "ROLE_ADMIN");

        // Global admin check
        assert!(svc.role_has_global_admin().await.unwrap());
        assert!(
            svc.role_has_global_admin_by_username("admin")
                .await
                .unwrap()
        );
        assert!(
            !svc.role_has_global_admin_by_username("alice")
                .await
                .unwrap()
        );

        // Search roles
        let page = svc.role_find_page("", "", 1, 10, false).await.unwrap();
        assert_eq!(page.total_count, 2);

        // Delete
        svc.role_delete("ROLE_ADMIN", "admin").await.unwrap();
        assert!(!svc.role_has_global_admin().await.unwrap());
    }

    // ==================== Auth: Permission Tests ====================

    #[tokio::test]
    async fn test_permission_crud() {
        let (svc, _tmp) = create_test_service().await;

        // Grant permissions
        svc.permission_grant("ROLE_ADMIN", "*:*:*", "rw")
            .await
            .unwrap();
        svc.permission_grant("ROLE_USER", "public:*:config/*", "r")
            .await
            .unwrap();

        // Find by role
        let perms = svc.permission_find_by_role("ROLE_ADMIN").await.unwrap();
        assert_eq!(perms.len(), 1);
        assert_eq!(perms[0].resource, "*:*:*");
        assert_eq!(perms[0].action, "rw");

        // Find by multiple roles
        let perms = svc
            .permission_find_by_roles(vec!["ROLE_ADMIN".to_string(), "ROLE_USER".to_string()])
            .await
            .unwrap();
        assert_eq!(perms.len(), 2);

        // Search permissions
        let page = svc
            .permission_find_page("ROLE_ADMIN", 1, 10, true)
            .await
            .unwrap();
        assert_eq!(page.total_count, 1);

        // Revoke
        svc.permission_revoke("ROLE_ADMIN", "*:*:*", "rw")
            .await
            .unwrap();
        let perms = svc.permission_find_by_role("ROLE_ADMIN").await.unwrap();
        assert_eq!(perms.len(), 0);
    }

    // ==================== Health Check & Storage Mode ====================

    #[tokio::test]
    async fn test_health_check_and_storage_mode() {
        let (svc, _tmp) = create_test_service().await;

        assert_eq!(svc.storage_mode(), StorageMode::StandaloneEmbedded);
        assert!(svc.health_check().await.is_ok());
    }

    // ==================== Guard regression tests (findings 17/18) ==========

    #[test]
    fn test_config_scan_prefix_uses_canonical_empty_tenant_semantics() {
        // Fully-qualified prefix is identical to the historical hand-written
        // format, so the success path is preserved.
        assert_eq!(
            EmbeddedPersistService::config_scan_prefix("tenant", "group", "data"),
            "tenant@@group@@data@@"
        );
        // Tenant-only prefix (used by namespace scans).
        assert_eq!(
            EmbeddedPersistService::config_scan_prefix("tenant", "", ""),
            "tenant@@"
        );
        // Empty tenant MUST widen to an empty (full-CF-scan) prefix. The old
        // hand-written `format!("{}@@{}@@{}@@", ...)` produced "@@group@@data@@"
        // here, which matches nothing; this assertion fails if that bug is
        // reintroduced.
        assert_eq!(
            EmbeddedPersistService::config_scan_prefix("", "group", "data"),
            ""
        );
        // Empty group widens the prefix rather than leaving an "@@" gap.
        assert_eq!(
            EmbeddedPersistService::config_scan_prefix("tenant", "", "data"),
            "tenant@@"
        );
    }

    #[tokio::test]
    async fn test_gray_cas_range_and_history_semantics_match_upstream() {
        let (svc, _tmp) = create_test_service().await;
        let rule_v1 = r#"{"type":"tagv2","expr":"region=hz","version":"1.0.0","priority":0}"#;
        let rule_v2 = r#"{"type":"tag","expr":"canary","version":"1.0.0","priority":2147483646}"#;

        // Upstream insertOrUpdateGrayCas inserts a missing row even when a
        // casMd5 is supplied; CAS only guards updates of an existing row.
        svc.config_create_or_update_gray(
            "gray-cas",
            "G",
            "T",
            "v1",
            "g1",
            rule_v1,
            "alice",
            "127.0.0.1",
            "app",
            "",
            Some("not-the-md5"),
        )
        .await
        .expect("CAS on a missing gray row must insert");

        let page = svc
            .config_history_search_page("gray-cas", "G", "T", 1, 10)
            .await
            .unwrap();
        assert_eq!(page.total_count, 1);
        let insert = &page.page_items[0];
        assert_eq!(insert.op_type, "I");
        assert_eq!(insert.publish_type, "gray");
        assert_eq!(insert.gray_name, "g1");
        assert_eq!(insert.content, "v1");
        assert_eq!(insert.md5, crate::content_md5("v1"));
        let ext: serde_json::Value = serde_json::from_str(&insert.ext_info).unwrap();
        assert_eq!(ext["gray_name"], "g1");
        assert_eq!(ext["src_user"], "alice");
        let gray_rule: serde_json::Value =
            serde_json::from_str(ext["gray_rule"].as_str().unwrap()).unwrap();
        assert_eq!(gray_rule["type"], "tagv2");
        assert_eq!(gray_rule["priority"], "0");

        // Existing row with a non-empty md5 rejects a mismatched casMd5.
        let err = svc
            .config_create_or_update_gray(
                "gray-cas",
                "G",
                "T",
                "v2",
                "g1",
                rule_v2,
                "bob",
                "127.0.0.2",
                "app",
                "",
                Some("wrong-md5"),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("CAS conflict"), "{err}");
        assert_eq!(
            svc.config_find_gray_by_name("gray-cas", "G", "T", "g1")
                .await
                .unwrap()
                .unwrap()
                .content,
            "v1"
        );

        // Matching md5 updates the row; history records the OLD gray version.
        svc.config_create_or_update_gray(
            "gray-cas",
            "G",
            "T",
            "v2",
            "g1",
            rule_v2,
            "bob",
            "127.0.0.2",
            "app",
            "",
            Some(&crate::content_md5("v1")),
        )
        .await
        .expect("matching casMd5 must update");
        let page = svc
            .config_history_search_page("gray-cas", "G", "T", 1, 10)
            .await
            .unwrap();
        assert_eq!(page.total_count, 2);
        let update = &page.page_items[0];
        assert_eq!(update.op_type, "U");
        assert_eq!(update.content, "v1");
        assert_eq!(update.md5, crate::content_md5("v1"));
        assert_eq!(update.publish_type, "gray");
        assert_eq!(update.gray_name, "g1");
        let ext: serde_json::Value = serde_json::from_str(&update.ext_info).unwrap();
        assert_eq!(ext["src_user"], "alice");
        assert!(ext["gray_rule"].as_str().unwrap().contains("region=hz"));
        assert_eq!(
            svc.config_find_gray_by_name("gray-cas", "G", "T", "g1")
                .await
                .unwrap()
                .unwrap()
                .content,
            "v2"
        );

        // Stored empty md5 bypasses the CAS comparison, as in upstream SQL
        // `WHERE md5 = ? OR md5 IS NULL OR md5 = ''`.
        let key = RocksStateMachine::config_gray_key("gray-cas", "G", "T", "g1");
        let mut stored = batata_consistency::raft::state_machine::StoredConfigGray {
            data_id: "gray-cas".to_string(),
            group: "G".to_string(),
            tenant: "T".to_string(),
            content: "v2".to_string(),
            md5: String::new(),
            app_name: "app".to_string(),
            gray_name: "g1".to_string(),
            gray_rule: rule_v2.to_string(),
            encrypted_data_key: String::new(),
            src_user: "bob".to_string(),
            src_ip: "127.0.0.2".to_string(),
            created_time: 1,
            modified_time: 1,
        };
        let cf = svc.cf(CF_CONFIG_GRAY).unwrap();
        svc.db
            .put_cf(cf, key.as_bytes(), bincode::serialize(&stored).unwrap())
            .unwrap();
        stored.content = "v3".to_string();
        svc.config_create_or_update_gray(
            "gray-cas",
            "G",
            "T",
            "v3",
            "g1",
            rule_v2,
            "bob",
            "127.0.0.2",
            "app",
            "",
            Some("arbitrary-md5"),
        )
        .await
        .expect("empty stored md5 must bypass CAS comparison");

        // Upstream gRPC/admin delete passes the tag value as grayName; the
        // generic config_delete dispatches to gray deletion and records a D
        // history row carrying the old gray content/rule.
        svc.config_delete("gray-cas", "G", "T", "g1", "127.0.0.3", "carol")
            .await
            .unwrap();
        assert!(
            svc.config_find_gray_by_name("gray-cas", "G", "T", "g1")
                .await
                .unwrap()
                .is_none()
        );
        let page = svc
            .config_history_search_page("gray-cas", "G", "T", 1, 10)
            .await
            .unwrap();
        let delete = &page.page_items[0];
        assert_eq!(delete.op_type, "D");
        assert_eq!(delete.publish_type, "gray");
        assert_eq!(delete.gray_name, "g1");
        assert_eq!(delete.content, "v3");
        let ext: serde_json::Value = serde_json::from_str(&delete.ext_info).unwrap();
        assert_eq!(ext["gray_name"], "g1");
        assert_eq!(ext["src_user"], "bob");
    }

    #[test]
    fn test_typed_to_history_preserves_typed_fields_without_serde_roundtrip() {
        let stored = batata_consistency::raft::state_machine::StoredConfigHistory {
            id: 42,
            data_id: "d".to_string(),
            group: "g".to_string(),
            tenant: "t".to_string(),
            content: "v=1".to_string(),
            md5: "abc".to_string(),
            app_name: "app".to_string(),
            src_user: Some("admin".to_string()),
            src_ip: Some("127.0.0.1".to_string()),
            op_type: "U".to_string(),
            publish_type: "formal".to_string(),
            gray_name: "beta".to_string(),
            ext_info: "{}".to_string(),
            encrypted_data_key: "key".to_string(),
            created_time: 100,
            modified_time: 200,
        };
        let history = EmbeddedPersistService::typed_to_history(&stored);
        assert_eq!(history.id, 42);
        assert_eq!(history.content, "v=1");
        assert_eq!(history.src_user, "admin");
        assert_eq!(history.src_ip, "127.0.0.1");
        assert_eq!(history.op_type, "U");
        assert_eq!(history.modified_time, 200);
        // Optional fields default to empty without swallowing the whole record
        // into an all-empty serde value.
        let none_user = batata_consistency::raft::state_machine::StoredConfigHistory {
            src_user: None,
            ..Default::default()
        };
        assert_eq!(
            EmbeddedPersistService::typed_to_history(&none_user).src_user,
            ""
        );
    }
}
