// Distributed persistence backend using Raft + RocksDB
// Provides multi-node consistency through Raft consensus

use batata_common::datetime::DateTimeExt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use moka::sync::Cache;

use batata_consistency::raft::node::RaftNode;
use batata_consistency::raft::reader::RocksDbReader;
use batata_consistency::raft::request::{RaftRequest, RaftResponse};
use batata_consistency::raft::state_machine::RocksStateMachine;

pub mod port;

use port::{RaftNodePort, RaftStatePort, classify_raft_write, health_from_leader};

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

// Re-use conversion helpers from embedded backend
use crate::embedded::EmbeddedPersistService;

/// Distributed persistence using Raft consensus + RocksDB
///
/// - Writes go through the [`RaftStatePort`] consensus proposal path
/// - Reads use linearizable_read() then read from local RocksDB
/// - Hot config reads are cached with configurable TTL (0 = disabled)
pub struct DistributedPersistService {
    reader: RocksDbReader,
    raft_port: Arc<dyn RaftStatePort>,
    /// Optional read cache for config_find_one (key: "dataId@@group@@tenant")
    config_cache: Option<Cache<String, Option<ConfigStorageData>>>,
    /// Short-TTL cache for `config_find_all_grays`, keyed by
    /// `(data_id, group, tenant)`. Invalidation is exposed publicly so Raft
    /// followers and snapshot reloads can drop stale lists without waiting
    /// for the TTL.
    gray_cache: Cache<crate::GrayCacheKey, Vec<ConfigGrayStorageData>>,
}

impl DistributedPersistService {
    /// Create from a concrete RaftNode (no cache).
    ///
    /// Production uses [`Self::with_port`] so the composition root owns the
    /// adapter; this convenience constructor keeps the Raft-cluster test
    /// harnesses unchanged.
    pub fn new(raft_node: Arc<RaftNode>, reader: RocksDbReader) -> Self {
        Self::with_port(Arc::new(RaftNodePort::new(raft_node)), reader, 0, 0)
    }

    /// Create with config read cache enabled.
    pub fn with_cache(
        raft_node: Arc<RaftNode>,
        reader: RocksDbReader,
        ttl_secs: u64,
        max_entries: u64,
    ) -> Self {
        Self::with_port(
            Arc::new(RaftNodePort::new(raft_node)),
            reader,
            ttl_secs,
            max_entries,
        )
    }

    /// Create from an injected consensus port (production composition root and
    /// mock-backed tests).
    pub fn with_port(
        raft_port: Arc<dyn RaftStatePort>,
        reader: RocksDbReader,
        ttl_secs: u64,
        max_entries: u64,
    ) -> Self {
        let config_cache = if ttl_secs > 0 {
            Some(
                Cache::builder()
                    .max_capacity(max_entries)
                    .time_to_live(Duration::from_secs(ttl_secs))
                    .build(),
            )
        } else {
            None
        };
        Self {
            reader,
            raft_port,
            config_cache,
            gray_cache: crate::new_gray_cache(),
        }
    }

    /// Invalidate a config cache entry after a write.
    /// Uses synchronous invalidation to prevent stale reads in the window between
    /// write completion and async cache eviction. Moka's invalidate() is lightweight
    /// (just marks the entry as invalid), so no need for tokio::spawn.
    fn invalidate_config_cache(&self, data_id: &str, group: &str, tenant: &str) {
        if let Some(ref cache) = self.config_cache {
            let key = format!("{}@@{}@@{}", data_id, group, tenant);
            cache.invalidate(&key);
        }
    }

    /// Invalidate a config cache entry from a cluster sync notification.
    /// Called when a remote node notifies us of a config change, ensuring
    /// Follower nodes don't serve stale cached data until TTL expiry.
    pub fn invalidate_config_cache_from_cluster(&self, data_id: &str, group: &str, tenant: &str) {
        self.invalidate_config_cache(data_id, group, tenant);
        self.invalidate_gray_cache(data_id, group, tenant);
    }

    /// Invalidate one gray lookup cache entry after a local Raft write or a
    /// cluster sync notification. Sorting/matching stay in the handler, so
    /// invalidating the unfiltered list preserves first-match semantics.
    pub fn invalidate_gray_cache(&self, data_id: &str, group: &str, tenant: &str) {
        self.gray_cache
            .invalidate(&(data_id.to_string(), group.to_string(), tenant.to_string()));
    }

    /// Drop all cached gray lists after a full state transfer / snapshot
    /// install. The state machine lives in `batata-consistency` (outside this
    /// crate); until it calls this hook the short TTL bounds staleness.
    pub fn invalidate_all_caches_for_snapshot(&self) {
        self.gray_cache.invalidate_all();
        if let Some(ref cache) = self.config_cache {
            cache.invalidate_all();
        }
    }

    /// Local, non-linearizable auth read, executed inline on the async worker.
    ///
    /// Auth data (users / roles / permissions) is replicated through Raft and
    /// changes extremely rarely, so reading the locally-applied state machine is
    /// safe — this mirrors how Nacos serves an auth check from a local DB
    /// connection pool instead of a per-request distributed consensus read, and
    /// matches the inline read the standalone `EmbeddedPersistService` already
    /// performs for every auth lookup.
    ///
    /// The previous code forced a (discarded) `linearizable_read()` consensus
    /// round-trip on every auth lookup and ran the blocking RocksDB read on a
    /// separate blocking thread. Under high concurrency the consensus wait
    /// head-of-line blocked the whole request pipeline and collapsed the
    /// cluster (see bench_ab cluster RBAC-off collapse). Dropping the consensus
    /// round-trip removed the collapse; we now read inline to skip the extra
    /// thread-hop of `spawn_blocking` and keep parity with the standalone path.
    async fn local_auth_read<F, T>(&self, op: F) -> anyhow::Result<T>
    where
        F: FnOnce(RocksDbReader) -> anyhow::Result<T>,
    {
        op(RocksDbReader::new(self.reader.db().clone()))
    }

    /// Write through Raft consensus
    async fn raft_write(&self, request: RaftRequest) -> anyhow::Result<()> {
        self.raft_write_response(request).await.map(|_| ())
    }

    /// Write through Raft consensus and keep the response.
    ///
    /// Needed by the handlers whose result is decided during apply: ID
    /// allocation and compare-and-set writes report their outcome in
    /// [`RaftResponse::data`].
    async fn raft_write_response(&self, request: RaftRequest) -> anyhow::Result<RaftResponse> {
        classify_raft_write(self.raft_port.write(request).await)
    }

    /// Compute MD5 hash with the shared persistence helper.
    fn compute_md5(content: &str) -> String {
        crate::content_md5(content)
    }
}

#[async_trait]
impl ConfigPersistence for DistributedPersistService {
    async fn config_find_one(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Option<ConfigStorageData>> {
        // Check cache first (if enabled)
        if let Some(ref cache) = self.config_cache {
            let cache_key = format!("{}@@{}@@{}", data_id, group, namespace_id);
            if let Some(cached) = cache.get(&cache_key) {
                return Ok(cached);
            }
            // Cache miss — typed read from RocksDB (local read; raft-replicated,
            // rarely changes). Include the persistent numeric config ID.
            let stored = self.reader.get_config_typed(data_id, group, namespace_id)?;
            let result = match stored {
                Some(stored) => {
                    let id = self
                        .reader
                        .get_config_id(data_id, group, namespace_id)?
                        .unwrap_or(0);
                    Some(ConfigStorageData::from_stored_with_id(stored, id))
                }
                None => None,
            };
            cache.insert(cache_key, result.clone());
            return Ok(result);
        }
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

        let page_items = items
            .iter()
            .map(EmbeddedPersistService::json_to_config)
            .collect();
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
        // Compute MD5 once here — passed through Raft to state machine and history
        let md5_val = Self::compute_md5(content);

        // Build ext_info JSON consistent with SQL and embedded modes.
        let mut ext_info: serde_json::Value =
            serde_json::from_str(&crate::model::build_formal_ext_info(
                r#type,
                config_tags,
                effect,
                src_user,
                desc,
                r#use,
                schema,
            ))
            .unwrap_or_default();
        if let Some(message) = change_message {
            ext_info["change_message"] = serde_json::Value::String(message.to_string());
        }
        let ext_info = ext_info.to_string();

        // Single Raft write: config publish + history insert atomically.
        // op_type (Insert/Update) is determined by the state machine during apply,
        // which already reads existing value for CAS — no pre-write read needed here.
        let request = RaftRequest::ConfigPublish(Box::new(
            batata_consistency::raft::request::ConfigPublishPayload {
                data_id: data_id.to_string(),
                group: group_id.to_string(),
                tenant: tenant_id.to_string(),
                content: content.to_string(),
                md5: md5_val,
                config_type: Some(r#type.to_string()),
                app_name: Some(app_name.to_string()),
                tag: if config_tags.is_empty() {
                    None
                } else {
                    Some(config_tags.to_string())
                },
                desc: Some(desc.to_string()),
                src_user: Some(src_user.to_string()),
                src_ip: Some(src_ip.to_string()),
                r#use: Some(r#use.to_string()),
                effect: Some(effect.to_string()),
                schema: Some(schema.to_string()),
                encrypted_data_key: Some(encrypted_data_key.to_string()),
                cas_md5: cas_md5.map(|s| s.to_string()),
                history: Some(batata_consistency::raft::request::ConfigHistoryInfo {
                    op_type: String::new(), // Determined by state machine from existing value
                    publish_type: Some("formal".to_string()),
                    ext_info: Some(ext_info),
                }),
                // Capture the clock at propose time; apply() must be deterministic.
                now_ms: batata_common::datetime::Utc::now().timestamp_millis(),
            },
        ));

        self.raft_write(request).await?;
        self.invalidate_config_cache(data_id, group_id, tenant_id);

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

        // Get existing config for history before deleting
        let existing = self.reader.get_config(data_id, group, namespace_id)?;

        // Build history info from existing config (if present)
        let history = existing.as_ref().map(|ex| {
            let ext_info = crate::model::build_formal_ext_info(
                ex["config_type"].as_str().unwrap_or(""),
                ex["config_tags"].as_str().unwrap_or(""),
                ex["effect"].as_str().unwrap_or(""),
                ex["src_user"].as_str().unwrap_or(""),
                ex["desc"].as_str().unwrap_or(""),
                ex["use"].as_str().unwrap_or(""),
                ex["schema"].as_str().unwrap_or(""),
            );

            Box::new(batata_consistency::raft::request::ConfigDeleteHistoryInfo {
                content: ex["content"].as_str().unwrap_or("").to_string(),
                md5: ex["md5"].as_str().unwrap_or("").to_string(),
                app_name: ex["app_name"].as_str().unwrap_or("").to_string(),
                src_user: src_user.to_string(),
                src_ip: client_ip.to_string(),
                ext_info,
                encrypted_data_key: ex["encrypted_data_key"].as_str().unwrap_or("").to_string(),
            })
        });

        // Single Raft write: config remove + history insert atomically
        let request = RaftRequest::ConfigRemove {
            data_id: data_id.to_string(),
            group: group.to_string(),
            tenant: namespace_id.to_string(),
            history,
            now_ms: batata_common::datetime::Utc::now().timestamp_millis(),
        };

        self.raft_write(request).await?;
        self.invalidate_config_cache(data_id, group, namespace_id);

        Ok(true)
    }

    async fn config_find_gray_one(
        &self,
        data_id: &str,
        group: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Option<ConfigGrayStorageData>> {
        let json = self.reader.get_config_gray(data_id, group, namespace_id)?;
        Ok(json.as_ref().map(EmbeddedPersistService::json_to_gray))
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
        let request = RaftRequest::ConfigGrayPublish(Box::new(
            batata_consistency::raft::request::ConfigGrayPublishPayload {
                data_id: data_id.to_string(),
                group: group_id.to_string(),
                tenant: tenant_id.to_string(),
                content: content.to_string(),
                gray_name: gray_name.to_string(),
                gray_rule: gray_rule.to_string(),
                app_name: Some(app_name.to_string()),
                encrypted_data_key: Some(encrypted_data_key.to_string()),
                src_user: Some(src_user.to_string()),
                src_ip: Some(src_ip.to_string()),
                cas_md5: cas_md5.map(|s| s.to_string()),
                now_ms: batata_common::datetime::Utc::now().timestamp_millis(),
            },
        ));
        self.raft_write(request).await?;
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
        // Errors are propagated uncached — identical to the pre-cache path.
        let jsons = self
            .reader
            .get_all_config_grays(data_id, group, namespace_id)?;
        let grays: Vec<ConfigGrayStorageData> = jsons
            .iter()
            .map(EmbeddedPersistService::json_to_gray)
            .collect();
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
        let request = RaftRequest::ConfigGrayRemove {
            data_id: data_id.to_string(),
            group: group.to_string(),
            tenant: namespace_id.to_string(),
            gray_name: gray_name.to_string(),
            src_user: src_user.to_string(),
            src_ip: client_ip.to_string(),
            now_ms: batata_common::datetime::Utc::now().timestamp_millis(),
        };
        self.raft_write(request).await?;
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
        Ok(json.as_ref().map(EmbeddedPersistService::json_to_history))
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

        let page_items = items
            .iter()
            .map(EmbeddedPersistService::json_to_history)
            .collect();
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
        // Targeted predecessor lookup directly over the history CF. The old
        // `search_config_history(..., 1, u64::MAX)` deserialized, sorted and
        // JSON-converted the ENTIRE history just to find one entry. Instead we
        // scan the prefix once and keep only the highest numeric `id` below
        // `current_nid`: O(n) time, O(1) memory, no global sort and no
        // serialize-all. This is a bounded single-pass fallback rather than a
        // reverse-iterator short-circuit because history keys carry the id as a
        // decimal string, so lexicographic key order is not guaranteed to match
        // numeric id order; comparing `stored.id` keeps the result exact.
        let prefix = RocksStateMachine::config_history_prefix(namespace_id, group, data_id);
        let db = self.reader.db();
        let cf = db
            .cf_handle(batata_consistency::raft::state_machine::CF_CONFIG_HISTORY)
            .ok_or_else(|| anyhow::anyhow!("Column family CF_CONFIG_HISTORY not found"))?;

        let mut best: Option<batata_consistency::raft::state_machine::StoredConfigHistory> = None;
        let iter = db.prefix_iterator_cf(cf, prefix.as_bytes());
        for item in iter {
            let (key, value) =
                item.map_err(|e| anyhow::anyhow!("RocksDB iterator error: {}", e))?;
            if !key.starts_with(prefix.as_bytes()) {
                break;
            }
            let stored: batata_consistency::raft::state_machine::StoredConfigHistory =
                crate::bincode::deserialize(&value)
                    .map_err(|e| anyhow::anyhow!("StoredConfigHistory decode error: {}", e))?;
            if stored.id < current_nid && best.as_ref().is_none_or(|b| stored.id > b.id) {
                best = Some(stored);
            }
        }

        Ok(best.map(|stored| EmbeddedPersistService::typed_to_history(&stored)))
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
        let prefix = RocksStateMachine::config_history_prefix(namespace_id, group, data_id);
        let (items, total) = self.reader.search_config_history_with_filters(
            &prefix, op_type, src_user, start_time, end_time, page_no, page_size,
        )?;

        let page_items = items
            .iter()
            .map(EmbeddedPersistService::json_to_history)
            .collect();
        Ok(Page::new(total, page_no, page_size, page_items))
    }

    async fn config_find_by_namespace(
        &self,
        namespace_id: &str,
    ) -> anyhow::Result<Vec<ConfigStorageData>> {
        let configs = self.reader.list_configs(namespace_id)?;
        Ok(configs
            .iter()
            .map(EmbeddedPersistService::json_to_config)
            .collect())
    }

    async fn config_find_for_export(
        &self,
        namespace_id: &str,
        group: Option<&str>,
        data_ids: Option<Vec<String>>,
        app_name: Option<&str>,
    ) -> anyhow::Result<Vec<ConfigStorageData>> {
        let all_configs = self.reader.list_configs_for_export(namespace_id)?;

        let filtered: Vec<ConfigStorageData> = all_configs
            .iter()
            .map(EmbeddedPersistService::json_to_config)
            .filter(|cfg| {
                // Filter by group if specified
                if let Some(g) = group
                    && !g.is_empty()
                    && cfg.group != g
                {
                    return false;
                }
                // Filter by data_ids if specified
                if let Some(ref ids) = data_ids
                    && !ids.is_empty()
                    && !ids.contains(&cfg.data_id)
                {
                    return false;
                }
                // Filter by app_name if specified
                if let Some(app) = app_name
                    && !app.is_empty()
                    && cfg.app_name != app
                {
                    return false;
                }
                true
            })
            .collect();

        Ok(filtered)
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
        let Some(_) = self.reader.get_config(data_id, group, namespace_id)? else {
            return Err(anyhow::anyhow!(
                "config is not found for dataId={}, group={}",
                data_id,
                group
            ));
        };
        let request = RaftRequest::ConfigMetadataUpdate {
            data_id: data_id.to_string(),
            group: group.to_string(),
            tenant: namespace_id.to_string(),
            desc: desc.map(str::to_string),
            config_tags: config_tags.map(str::to_string),
            now_ms: batata_common::datetime::Utc::now().timestamp_millis(),
        };
        self.raft_write(request).await?;
        self.invalidate_config_cache(data_id, group, namespace_id);
        Ok(true)
    }
}

#[async_trait]
impl NamespacePersistence for DistributedPersistService {
    async fn namespace_find_all(&self) -> anyhow::Result<Vec<NamespaceInfo>> {
        let namespaces = self.reader.list_namespaces()?;
        let mut result = Vec::with_capacity(namespaces.len());

        for ns in &namespaces {
            let ns_id = ns["namespace_id"].as_str().unwrap_or("");
            let config_count = self.reader.count_configs(ns_id)? as i64;
            result.push(EmbeddedPersistService::json_to_namespace(ns, config_count));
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
                Ok(Some(EmbeddedPersistService::json_to_namespace(
                    v,
                    config_count,
                )))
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
        let request = RaftRequest::NamespaceCreate {
            namespace_id: namespace_id.to_string(),
            namespace_name: name.to_string(),
            namespace_desc: Some(desc.to_string()),
            now_ms: batata_common::datetime::Utc::now().timestamp_millis(),
        };
        self.raft_write(request).await
    }

    async fn namespace_update(
        &self,
        namespace_id: &str,
        name: &str,
        desc: &str,
    ) -> anyhow::Result<bool> {
        let request = RaftRequest::NamespaceUpdate {
            namespace_id: namespace_id.to_string(),
            namespace_name: name.to_string(),
            namespace_desc: Some(desc.to_string()),
            now_ms: batata_common::datetime::Utc::now().timestamp_millis(),
        };
        self.raft_write(request).await?;
        Ok(true)
    }

    async fn namespace_delete(&self, namespace_id: &str) -> anyhow::Result<bool> {
        let request = RaftRequest::NamespaceDelete {
            namespace_id: namespace_id.to_string(),
        };
        self.raft_write(request).await?;
        Ok(true)
    }

    async fn namespace_check(&self, namespace_id: &str) -> anyhow::Result<bool> {
        Ok(self.reader.get_namespace(namespace_id)?.is_some())
    }
}

#[async_trait]
impl AuthPersistence for DistributedPersistService {
    async fn user_find_by_username(&self, username: &str) -> anyhow::Result<Option<UserInfo>> {
        let username = username.to_string();
        let json = self
            .local_auth_read(move |reader| reader.get_user(&username))
            .await?;
        Ok(json.as_ref().map(EmbeddedPersistService::json_to_user))
    }

    async fn user_find_page(
        &self,
        username: &str,
        page_no: u64,
        page_size: u64,
        accurate: bool,
    ) -> anyhow::Result<Page<UserInfo>> {
        let username = username.to_string();
        let (items, total) = self
            .local_auth_read(move |reader| {
                reader.search_users(&username, accurate, page_no, page_size)
            })
            .await?;
        let page_items = items
            .iter()
            .map(EmbeddedPersistService::json_to_user)
            .collect();
        Ok(Page::new(total, page_no, page_size, page_items))
    }

    async fn user_create_with_source(
        &self,
        username: &str,
        password_hash: &str,
        enabled: bool,
        source: &str,
    ) -> anyhow::Result<()> {
        let request = RaftRequest::UserCreate {
            username: username.to_string(),
            password_hash: password_hash.to_string(),
            enabled,
            source: source.to_string(),
            now_ms: batata_common::datetime::Utc::now().timestamp_millis(),
        };
        self.raft_write(request).await
    }

    async fn user_update_password(
        &self,
        username: &str,
        password_hash: &str,
    ) -> anyhow::Result<()> {
        let request = RaftRequest::UserUpdate {
            username: username.to_string(),
            password_hash: Some(password_hash.to_string()),
            enabled: None,
            now_ms: batata_common::datetime::Utc::now().timestamp_millis(),
        };
        self.raft_write(request).await
    }

    async fn user_delete(&self, username: &str) -> anyhow::Result<()> {
        let request = RaftRequest::UserDelete {
            username: username.to_string(),
        };
        self.raft_write(request).await
    }

    async fn user_search(&self, username: &str) -> anyhow::Result<Vec<String>> {
        let username = username.to_string();
        let (users, _) = self
            .local_auth_read(move |reader| reader.search_users(&username, false, 1, u64::MAX))
            .await?;
        Ok(users
            .iter()
            .map(|v| v["username"].as_str().unwrap_or("").to_string())
            .collect())
    }

    async fn role_find_by_username(&self, username: &str) -> anyhow::Result<Vec<RoleInfo>> {
        let username = username.to_string();
        let items = self
            .local_auth_read(move |reader| reader.get_roles_by_username(&username))
            .await?;
        Ok(items
            .iter()
            .map(EmbeddedPersistService::json_to_role)
            .collect())
    }

    async fn role_find_page(
        &self,
        username: &str,
        role: &str,
        page_no: u64,
        page_size: u64,
        accurate: bool,
    ) -> anyhow::Result<Page<RoleInfo>> {
        let username = username.to_string();
        let role = role.to_string();
        let (items, total) = self
            .local_auth_read(move |reader| {
                reader.search_roles(&username, &role, accurate, page_no, page_size)
            })
            .await?;
        let page_items = items
            .iter()
            .map(EmbeddedPersistService::json_to_role)
            .collect();
        Ok(Page::new(total, page_no, page_size, page_items))
    }

    async fn role_create(&self, role: &str, username: &str) -> anyhow::Result<()> {
        let request = RaftRequest::RoleCreate {
            role: role.to_string(),
            username: username.to_string(),
            now_ms: batata_common::datetime::Utc::now().timestamp_millis(),
        };
        self.raft_write(request).await
    }

    async fn role_delete(&self, role: &str, username: &str) -> anyhow::Result<()> {
        let request = RaftRequest::RoleDelete {
            role: role.to_string(),
            username: username.to_string(),
        };
        self.raft_write(request).await
    }

    async fn role_has_global_admin(&self) -> anyhow::Result<bool> {
        self.local_auth_read(|reader| reader.has_global_admin())
            .await
    }

    async fn role_has_global_admin_by_username(&self, username: &str) -> anyhow::Result<bool> {
        let username = username.to_string();
        self.local_auth_read(move |reader| reader.has_global_admin_by_username(&username))
            .await
    }

    async fn role_search(&self, role: &str) -> anyhow::Result<Vec<String>> {
        let role = role.to_string();
        // Use search_roles with empty username pattern, non-accurate, and large page to get all matches
        let (items, _total) = self
            .local_auth_read(move |reader| reader.search_roles("", &role, false, 1, u64::MAX))
            .await?;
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
        let role = role.to_string();
        let items = self
            .local_auth_read(move |reader| reader.get_permissions_by_role(&role))
            .await?;
        Ok(items
            .iter()
            .map(EmbeddedPersistService::json_to_permission)
            .collect())
    }

    async fn permission_find_by_roles(
        &self,
        roles: Vec<String>,
    ) -> anyhow::Result<Vec<PermissionInfo>> {
        let items = self
            .local_auth_read(move |reader| reader.get_permissions_by_roles(&roles))
            .await?;
        Ok(items
            .iter()
            .map(EmbeddedPersistService::json_to_permission)
            .collect())
    }

    async fn permission_find_page(
        &self,
        role: &str,
        page_no: u64,
        page_size: u64,
        accurate: bool,
    ) -> anyhow::Result<Page<PermissionInfo>> {
        let role = role.to_string();
        let (items, total) = self
            .local_auth_read(move |reader| {
                reader.search_permissions(&role, accurate, page_no, page_size)
            })
            .await?;
        let page_items = items
            .iter()
            .map(EmbeddedPersistService::json_to_permission)
            .collect();
        Ok(Page::new(total, page_no, page_size, page_items))
    }

    async fn permission_find_by_id(
        &self,
        role: &str,
        resource: &str,
        action: &str,
    ) -> anyhow::Result<Option<PermissionInfo>> {
        let role = role.to_string();
        let resource = resource.to_string();
        let action = action.to_string();
        let result = self
            .local_auth_read(move |reader| reader.get_permission(&role, &resource, &action))
            .await?;
        Ok(result.map(|v| EmbeddedPersistService::json_to_permission(&v)))
    }

    async fn permission_grant(
        &self,
        role: &str,
        resource: &str,
        action: &str,
    ) -> anyhow::Result<()> {
        let request = RaftRequest::PermissionGrant {
            role: role.to_string(),
            resource: resource.to_string(),
            action: action.to_string(),
            now_ms: batata_common::datetime::Utc::now().timestamp_millis(),
        };
        self.raft_write(request).await
    }

    async fn permission_revoke(
        &self,
        role: &str,
        resource: &str,
        action: &str,
    ) -> anyhow::Result<()> {
        let request = RaftRequest::PermissionRevoke {
            role: role.to_string(),
            resource: resource.to_string(),
            action: action.to_string(),
        };
        self.raft_write(request).await
    }
}

#[async_trait]
impl CapacityPersistence for DistributedPersistService {
    async fn capacity_get_tenant(&self, tenant_id: &str) -> anyhow::Result<Option<CapacityInfo>> {
        let key = format!("capacity:tenant:{}", tenant_id);
        match self.reader.db().get(key.as_bytes())? {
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
        let db = self.reader.db();

        // Read existing or create defaults
        let mut info = match db.get(key.as_bytes())? {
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
        db.put(key.as_bytes(), &json)?;

        Ok(info)
    }

    async fn capacity_delete_tenant(&self, tenant_id: &str) -> anyhow::Result<bool> {
        let key = format!("capacity:tenant:{}", tenant_id);
        let db = self.reader.db();
        let exists = db.get(key.as_bytes())?.is_some();
        if exists {
            db.delete(key.as_bytes())?;
        }
        Ok(exists)
    }

    async fn capacity_get_group(&self, group_id: &str) -> anyhow::Result<Option<CapacityInfo>> {
        let key = format!("capacity:group:{}", group_id);
        match self.reader.db().get(key.as_bytes())? {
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
        let db = self.reader.db();

        // Read existing or create defaults
        let mut info = match db.get(key.as_bytes())? {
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

        // Write back
        let json = serde_json::to_vec(&info)?;
        db.put(key.as_bytes(), &json)?;

        Ok(info)
    }

    async fn capacity_delete_group(&self, group_id: &str) -> anyhow::Result<bool> {
        let key = format!("capacity:group:{}", group_id);
        let db = self.reader.db();
        let exists = db.get(key.as_bytes())?.is_some();
        if exists {
            db.delete(key.as_bytes())?;
        }
        Ok(exists)
    }
}

#[async_trait]
impl PersistenceService for DistributedPersistService {
    fn storage_backend(&self) -> StorageBackend {
        StorageBackend::Embedded
    }

    fn deploy_topology(&self) -> DeployTopology {
        DeployTopology::Cluster
    }

    async fn health_check(&self) -> anyhow::Result<()> {
        // Verify Raft is working by checking if there's a leader
        health_from_leader(self.raft_port.has_leader())
    }

    fn invalidate_config_read_cache(&self, data_id: &str, group: &str, tenant: &str) {
        // Cluster-sync entry point used by `ConfigChangeClusterSyncHandler`:
        // invalidate both the main config read cache and the gray list cache.
        self.invalidate_config_cache_from_cluster(data_id, group, tenant);
    }
}

#[cfg(test)]
mod tests {
    use super::port::RaftWriteError;
    use super::*;
    use batata_consistency::raft::state_machine::{CF_CONFIG_GRAY, StoredConfigGray};
    use tempfile::TempDir;

    /// Compare cached lists without adding `PartialEq` to the public model.
    fn gray_values(grays: &[ConfigGrayStorageData]) -> Vec<serde_json::Value> {
        grays
            .iter()
            .map(|g| serde_json::to_value(g).unwrap())
            .collect()
    }

    /// Applies gray writes to the local RocksDB exactly like a Raft state
    /// machine would, so the cache can be exercised without a live cluster.
    struct ApplyingPort {
        db: Arc<rocksdb::DB>,
    }

    #[async_trait]
    impl RaftStatePort for ApplyingPort {
        async fn write(&self, request: RaftRequest) -> Result<RaftResponse, RaftWriteError> {
            let cf = self
                .db
                .cf_handle(CF_CONFIG_GRAY)
                .ok_or_else(|| std::io::Error::other("missing CF_CONFIG_GRAY"))?;
            match request {
                RaftRequest::ConfigGrayPublish(payload) => {
                    let stored = StoredConfigGray {
                        data_id: payload.data_id.clone(),
                        group: payload.group.clone(),
                        tenant: payload.tenant.clone(),
                        content: payload.content.clone(),
                        md5: crate::content_md5(&payload.content),
                        app_name: payload.app_name.unwrap_or_default(),
                        gray_name: payload.gray_name.clone(),
                        gray_rule: payload.gray_rule.clone(),
                        encrypted_data_key: payload.encrypted_data_key.unwrap_or_default(),
                        src_user: payload.src_user.unwrap_or_default(),
                        src_ip: payload.src_ip.unwrap_or_default(),
                        created_time: payload.now_ms,
                        modified_time: payload.now_ms,
                    };
                    let key = RocksStateMachine::config_gray_key(
                        &payload.data_id,
                        &payload.group,
                        &payload.tenant,
                        &payload.gray_name,
                    );
                    self.db
                        .put_cf(
                            cf,
                            key.as_bytes(),
                            crate::bincode::serialize(&stored).unwrap(),
                        )
                        .map_err(std::io::Error::other)?;
                }
                RaftRequest::ConfigGrayRemove {
                    data_id,
                    group,
                    tenant,
                    gray_name,
                    ..
                } => {
                    let key =
                        RocksStateMachine::config_gray_key(&data_id, &group, &tenant, &gray_name);
                    self.db
                        .delete_cf(cf, key.as_bytes())
                        .map_err(std::io::Error::other)?;
                }
                other => panic!("unexpected Raft write in gray cache test: {other:?}"),
            }
            Ok(RaftResponse::success())
        }

        fn has_leader(&self) -> bool {
            true
        }
    }

    async fn create_test_service() -> (DistributedPersistService, TempDir) {
        let tmp = TempDir::new().unwrap();
        let sm = RocksStateMachine::new(tmp.path()).await.unwrap();
        let port: Arc<dyn RaftStatePort> = Arc::new(ApplyingPort { db: sm.db() });
        let reader = RocksDbReader::from_state_machine(&sm);
        let service = DistributedPersistService::with_port(port, reader, 30, 1024);
        (service, tmp)
    }

    async fn publish_gray(svc: &DistributedPersistService, content: &str) {
        svc.config_create_or_update_gray(
            "d",
            "G",
            "T",
            content,
            "beta",
            "{}",
            "admin",
            "127.0.0.1",
            "app",
            "",
            None,
        )
        .await
        .unwrap();
    }

    /// Simulate a Raft apply on a follower (or a snapshot install) that
    /// bypasses the persistence write methods: write the record directly to
    /// the shared RocksDB without going through the cache invalidation path.
    fn apply_gray_outside_persistence(svc: &DistributedPersistService, content: &str) {
        let stored = StoredConfigGray {
            data_id: "d".into(),
            group: "G".into(),
            tenant: "T".into(),
            content: content.into(),
            md5: crate::content_md5(content),
            gray_name: "beta".into(),
            gray_rule: "{}".into(),
            ..Default::default()
        };
        let db = svc.reader.db();
        let cf = db.cf_handle(CF_CONFIG_GRAY).unwrap();
        let key = RocksStateMachine::config_gray_key("d", "G", "T", "beta");
        db.put_cf(
            cf,
            key.as_bytes(),
            crate::bincode::serialize(&stored).unwrap(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn test_gray_cache_invalidated_on_raft_write_and_delete() {
        let (svc, _tmp) = create_test_service().await;
        publish_gray(&svc, "v1").await;
        let first = svc.config_find_all_grays("d", "G", "T").await.unwrap();
        let cached = svc.config_find_all_grays("d", "G", "T").await.unwrap();
        assert_eq!(gray_values(&first), gray_values(&cached));
        assert_eq!(cached[0].content, "v1");

        publish_gray(&svc, "v2").await;
        let after_update = svc.config_find_all_grays("d", "G", "T").await.unwrap();
        assert_eq!(
            after_update[0].content, "v2",
            "gray write must invalidate cache"
        );

        svc.config_delete_gray("d", "G", "T", "beta", "127.0.0.1", "admin")
            .await
            .unwrap();
        assert!(
            svc.config_find_all_grays("d", "G", "T")
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn test_cluster_sync_and_snapshot_invalidate_gray_cache() {
        let (svc, _tmp) = create_test_service().await;
        publish_gray(&svc, "v1").await;
        let _ = svc.config_find_all_grays("d", "G", "T").await.unwrap();

        // Follower applies a write outside the persistence backend.
        apply_gray_outside_persistence(&svc, "v2");
        assert_eq!(
            svc.config_find_all_grays("d", "G", "T").await.unwrap()[0].content,
            "v1",
            "cache is expected to be stale until an invalidation arrives"
        );
        PersistenceService::invalidate_config_read_cache(&svc, "d", "G", "T");
        assert_eq!(
            svc.config_find_all_grays("d", "G", "T").await.unwrap()[0].content,
            "v2",
            "cluster sync must invalidate the gray cache"
        );

        // Same story for a full snapshot install.
        apply_gray_outside_persistence(&svc, "v3");
        let _ = svc.config_find_all_grays("d", "G", "T").await.unwrap();
        apply_gray_outside_persistence(&svc, "v4");
        svc.invalidate_all_caches_for_snapshot();
        assert_eq!(
            svc.config_find_all_grays("d", "G", "T").await.unwrap()[0].content,
            "v4",
            "snapshot invalidation must drop every cached gray list"
        );
    }

    #[test]
    fn test_snapshot_install_outside_persistence_is_a_documented_residual() {
        // Gray apply and snapshot install live in batata-consistency's state
        // machine, which is outside the files this slice may edit. The public
        // invalidation hooks above are available for that crate to call; until
        // then the short TTL bounds how long a follower can serve a stale list.
        let source = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../batata-consistency/src/raft/state_machine/mod.rs");
        let text = std::fs::read_to_string(source).unwrap_or_default();
        assert!(
            text.contains("install_snapshot"),
            "snapshot install path must still exist in batata-consistency"
        );
        let hooked = text.contains("invalidate_gray_cache")
            || text.contains("invalidate_all_caches_for_snapshot");
        assert!(
            hooked || crate::GRAY_CACHE_TTL_SECS <= 5,
            "residual snapshot gap must be bounded by the short gray cache TTL"
        );
    }

    #[tokio::test]
    async fn test_gray_cache_preserves_unsorted_list_and_order() {
        let (svc, _tmp) = create_test_service().await;
        for (name, content) in [("z", "z-content"), ("a", "a-content")] {
            svc.config_create_or_update_gray(
                "d", "G", "T", content, name, "{}", "", "", "", "", None,
            )
            .await
            .unwrap();
        }
        let direct = svc.reader.get_all_config_grays("d", "G", "T").unwrap();
        let from_persistence = svc.config_find_all_grays("d", "G", "T").await.unwrap();
        assert_eq!(direct.len(), from_persistence.len());
        let cached = svc.config_find_all_grays("d", "G", "T").await.unwrap();
        assert_eq!(
            gray_values(&from_persistence),
            gray_values(&cached),
            "cache hit must preserve list order"
        );
        // The exact order is whatever the reader produced (key order); the
        // cache must not sort or reorder it - the handler does that later.
        assert_eq!(
            gray_values(&cached),
            direct,
            "cache must preserve the reader's order"
        );
    }
}
