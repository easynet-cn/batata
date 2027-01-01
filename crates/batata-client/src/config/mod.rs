//! Configuration management service
//!
//! Provides `BatataConfigService` for config CRUD operations,
//! config listening, and server push handling.
//!
//! Matches Nacos Java `ClientWorker` with:
//! - Background listen loop coordinated by a bell signal (`tokio::sync::Notify`)
//! - MD5-based change detection with per-listener tracking
//! - `receiveNotifyChanged` + `consistentWithServer` state flags
//! - Batch listen protocol with deduplication

pub mod cache;
pub mod change_parser;
pub mod encryption;
pub mod filter;
pub mod fuzzy_watch;
pub mod listener;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use batata_api::{
    config::model::{
        ClientConfigMetricRequest, ClientConfigMetricResponse, ConfigBatchListenRequest,
        ConfigChangeBatchListenResponse, ConfigChangeNotifyRequest, ConfigChangeNotifyResponse,
        ConfigListenContext, ConfigPublishRequest, ConfigPublishResponse, ConfigQueryRequest,
        ConfigQueryResponse, ConfigRemoveRequest, ConfigRemoveResponse, ConfigRequest, MetricsKey,
    },
    grpc::Payload,
    model::CLIENT_VERSION,
    remote::model::{RequestTrait, ResponseTrait},
};
use dashmap::DashMap;
use tokio::sync::Notify;
use tracing::{debug, error, info, warn};

use crate::error::{ClientError, Result};
use crate::grpc::{GrpcClient, ServerPushHandler};
use crate::local_config::LocalConfigInfoProcessor;

/// Error code returned by the server when a config does not exist.
///
/// Upstream: `ConfigQueryResponse.CONFIG_NOT_FOUND`.
const CONFIG_NOT_FOUND: i32 = 300;

/// Minimum gap between two listen cycles.
///
/// Upstream `ClientWorker` sleeps 50ms whenever a listen cycle fails. Without
/// any floor, a key that can never converge (for example a config the server
/// does not have) re-arms the bell as soon as the cycle ends and turns the loop
/// into a sub-millisecond busy spin that saturates the runtime.
const MIN_LISTEN_CYCLE_INTERVAL: Duration = Duration::from_millis(50);

/// Helper to create a ConfigRequest with data_id, group, and tenant.
fn make_config_request(data_id: &str, group: &str, tenant: &str) -> ConfigRequest {
    let mut req = ConfigRequest::new();
    req.data_id = data_id.to_string();
    req.group = group.to_string();
    req.tenant = tenant.to_string();
    req
}

use self::cache::{CacheData, build_cache_key};
use self::filter::{
    ConfigFilterChainManager, ConfigRequest as FilterConfigRequest,
    ConfigResponse as FilterConfigResponse,
};
use self::listener::ConfigChangeListener;

/// Default listen loop poll timeout in seconds.
const DEFAULT_LISTEN_POLL_TIMEOUT_SECS: u64 = 5;

/// Batata config service backed by gRPC (Nacos-compatible).
///
/// Implements the ClientWorker pattern with a background listen loop
/// that coordinates between server push notifications and batch listen requests.
pub struct BatataConfigService {
    grpc_client: Arc<GrpcClient>,
    cache_map: DashMap<String, CacheData>,
    filter_chain: Arc<tokio::sync::RwLock<ConfigFilterChainManager>>,
    local_processor: Option<Arc<LocalConfigInfoProcessor>>,
    /// Bell signal to wake the listen loop (matches Nacos `listenExecutebell`)
    listen_bell: Arc<Notify>,
    /// Shutdown flag for the listen loop
    shutdown: Arc<AtomicBool>,
}

/// A (content, server-md5) pair captured before a conditional GET.
///
/// GA `ClientWorker.LocalConfigContent` retains the content at request time so
/// a 304 can be answered without re-reading a cache that may have changed in
/// between. This mirror keeps the same content/MD5 consistency guarantee.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct LocalConfigContent {
    content: String,
    md5: String,
    config_type: String,
    encrypted_data_key: String,
}

/// Resolve a usable local representation for the 304 conditional GET.
///
/// GA refuses to send `localMd5` when no matching local content exists (a 304
/// could not be restored) and skips encrypted configs, whose content/key
/// pairing cannot be proven. An explicit MD5 that does not match the local
/// representation also degrades to an unconditional query.
fn resolve_local_content(cache: &CacheData, explicit_md5: &str) -> Option<LocalConfigContent> {
    if !cache.encrypted_data_key.is_empty()
        || cache.content.is_empty()
        || cache.server_md5.is_empty()
    {
        return None;
    }
    if !explicit_md5.is_empty() && explicit_md5 != cache.server_md5 {
        return None;
    }
    Some(LocalConfigContent {
        content: cache.content.clone(),
        md5: cache.server_md5.clone(),
        config_type: cache.config_type.clone(),
        encrypted_data_key: cache.encrypted_data_key.clone(),
    })
}

/// Rebuild `ConfigQueryResult` from a 304 using the retained local content.
///
/// The 304 response carries md5 / contentType metadata but no content; GA
/// restores the retained content and takes the remaining metadata from the
/// response.
fn restore_not_modified(
    resp: &ConfigQueryResponse,
    local: &LocalConfigContent,
) -> crate::traits::ConfigQueryResult {
    let config_type = if resp.content_type.is_empty() {
        local.config_type.clone()
    } else {
        resp.content_type.clone()
    };
    crate::traits::ConfigQueryResult {
        content: local.content.clone(),
        md5: resp.md5.clone(),
        config_type,
        encrypted_data_key: local.encrypted_data_key.clone(),
    }
}

impl BatataConfigService {
    /// Create a new config service with the given gRPC client.
    pub fn new(grpc_client: Arc<GrpcClient>) -> Self {
        Self {
            grpc_client,
            cache_map: DashMap::new(),
            filter_chain: Arc::new(tokio::sync::RwLock::new(ConfigFilterChainManager::new())),
            local_processor: None,
            listen_bell: Arc::new(Notify::new()),
            shutdown: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Create with local processor for snapshot/failover
    pub fn with_local_processor(
        grpc_client: Arc<GrpcClient>,
        local_processor: Arc<LocalConfigInfoProcessor>,
    ) -> Self {
        Self {
            grpc_client,
            cache_map: DashMap::new(),
            filter_chain: Arc::new(tokio::sync::RwLock::new(ConfigFilterChainManager::new())),
            local_processor: Some(local_processor),
            listen_bell: Arc::new(Notify::new()),
            shutdown: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Create with custom filter chain
    pub fn with_filter_chain(
        grpc_client: Arc<GrpcClient>,
        filter_chain: ConfigFilterChainManager,
    ) -> Self {
        Self {
            grpc_client,
            cache_map: DashMap::new(),
            filter_chain: Arc::new(tokio::sync::RwLock::new(filter_chain)),
            local_processor: None,
            listen_bell: Arc::new(Notify::new()),
            shutdown: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Create with all options
    pub fn with_all(
        grpc_client: Arc<GrpcClient>,
        filter_chain: ConfigFilterChainManager,
        local_processor: Option<Arc<LocalConfigInfoProcessor>>,
    ) -> Self {
        Self {
            grpc_client,
            cache_map: DashMap::new(),
            filter_chain: Arc::new(tokio::sync::RwLock::new(filter_chain)),
            local_processor,
            listen_bell: Arc::new(Notify::new()),
            shutdown: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Register server push handlers on the gRPC client and start the listen loop.
    ///
    /// Must be called after wrapping in `Arc` to enable the push handler
    /// to call back into the config service when config change notifications arrive.
    pub fn register_push_handlers(self: &Arc<Self>) {
        self.grpc_client.register_push_handler(
            "ConfigChangeNotifyRequest",
            ConfigChangeNotifyHandler::new(self.clone()),
        );
        self.grpc_client.register_push_handler(
            "ClientConfigMetricRequest",
            ClientConfigMetricHandler::new(self.clone()),
        );

        // Start the background listen loop
        self.start_listen_loop();
    }

    /// Add a filter to the chain
    pub async fn add_filter(&self, filter: Arc<dyn filter::IConfigFilter>) {
        let mut chain = self.filter_chain.write().await;
        chain.add_filter(filter);
    }

    /// Get filter chain manager
    pub fn filter_chain(&self) -> Arc<tokio::sync::RwLock<ConfigFilterChainManager>> {
        self.filter_chain.clone()
    }

    /// Signal the listen loop to run a check cycle.
    ///
    /// Equivalent to Nacos `notifyListenConfig()`.
    pub fn notify_listen_config(&self) {
        self.listen_bell.notify_one();
    }

    /// Get a config value from the server.
    pub async fn get_config(&self, data_id: &str, group: &str, tenant: &str) -> Result<String> {
        match self.get_config_full(data_id, group, tenant).await {
            Ok(result) => Ok(result.content),
            Err(e) => {
                // Try failover if available. The lookup is offloaded to
                // `spawn_blocking` so its sync disk IO never blocks a worker.
                if let Some(processor) = &self.local_processor
                    && let Some(failover_content) = processor
                        .get_failover_async(data_id, group, tenant)
                        .await
                        .ok()
                        .flatten()
                {
                    warn!(
                        "Using failover config for dataId={}, group={}, tenant={}",
                        data_id, group, tenant
                    );
                    return Ok(failover_content);
                }
                Err(e)
            }
        }
    }

    /// Get a config value with full metadata (MD5, type, encrypted_data_key).
    ///
    /// Equivalent to Nacos `getConfigWithResult()`.
    pub async fn get_config_with_result(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
    ) -> Result<crate::traits::ConfigQueryResult> {
        match self.get_config_full(data_id, group, tenant).await {
            Ok(result) => Ok(result),
            Err(err) => {
                self.failover_config_result(data_id, group, tenant, err)
                    .await
            }
        }
    }

    /// Get a config using the extensible GA 3.3.0 request object.
    ///
    /// Rust has no overloads, so this is the named equivalent of
    /// `ConfigService.getConfig(GetConfigRequest)`. Setting `local_md5`
    /// enables the 304 conditional GET; a value that cannot be paired with a
    /// usable local representation degrades to an unconditional query.
    pub async fn get_config_with_request(
        &self,
        request: &crate::traits::GetConfigRequest,
    ) -> Result<crate::traits::ConfigQueryResult> {
        match self
            .query_config(
                &request.data_id,
                &request.group,
                &request.tenant,
                &request.local_md5,
                true,
            )
            .await
        {
            Ok(result) => Ok(result),
            Err(err) => {
                self.failover_config_result(&request.data_id, &request.group, &request.tenant, err)
                    .await
            }
        }
    }

    /// Shared failover fallback for metadata-returning config queries.
    async fn failover_config_result(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        err: ClientError,
    ) -> Result<crate::traits::ConfigQueryResult> {
        // The lookup is offloaded to `spawn_blocking` so its sync disk IO never
        // blocks a worker.
        if let Some(processor) = &self.local_processor
            && let Some(failover_content) = processor
                .get_failover_async(data_id, group, tenant)
                .await
                .ok()
                .flatten()
        {
            warn!(
                "Using failover config for dataId={}, group={}, tenant={}",
                data_id, group, tenant
            );
            return Ok(crate::traits::ConfigQueryResult {
                content: failover_content,
                ..Default::default()
            });
        }
        Err(err)
    }

    /// Internal: get config with full metadata from server
    async fn get_config_full(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
    ) -> Result<crate::traits::ConfigQueryResult> {
        self.query_config(data_id, group, tenant, "", true).await
    }

    /// Query config with the GA 3.3.0 304 conditional GET.
    ///
    /// A local (content, server-md5) pair is captured **before** the request;
    /// its MD5 is sent as `localMd5`. On 304 the retained content is reused
    /// directly (GA `ClientWorker.queryConfigInner`), so content and MD5 can
    /// never drift if the cache changes concurrently. Without a retained
    /// representation GA retries unconditionally; `allow_304_retry` bounds
    /// that fallback to one extra request.
    async fn query_config(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        explicit_md5: &str,
        allow_304_retry: bool,
    ) -> Result<crate::traits::ConfigQueryResult> {
        let key = build_cache_key(data_id, group, tenant);
        let local = {
            let entry = self.cache_map.get(&key);
            entry
                .as_ref()
                .and_then(|cache| resolve_local_content(cache.value(), explicit_md5))
        };

        let mut req = ConfigQueryRequest {
            config_request: make_config_request(data_id, group, tenant),
            tag: String::new(),
            local_md5: local.as_ref().map(|l| l.md5.clone()).unwrap_or_default(),
        };
        req.config_request.request.request_id = uuid::Uuid::new_v4().to_string();

        let resp: ConfigQueryResponse = self
            .grpc_client
            .request_typed_allowing(&req, ConfigQueryResponse::CONFIG_NOT_MODIFIED)
            .await?;

        if resp.response.error_code == ConfigQueryResponse::CONFIG_NOT_MODIFIED {
            if let Some(local) = local {
                return Ok(restore_not_modified(&resp, &local));
            }
            if allow_304_retry {
                warn!(
                    "304 without retained local content; retrying unconditionally: dataId={}, group={}, tenant={}",
                    data_id, group, tenant
                );
                return Box::pin(self.query_config(data_id, group, tenant, "", false)).await;
            }
            return Err(ClientError::ServerError {
                code: ConfigQueryResponse::CONFIG_NOT_MODIFIED,
                message: "config not modified without local content".to_string(),
            });
        }

        // Apply filter chain
        let mut filter_resp = FilterConfigResponse::new();
        filter_resp.data_id = data_id.to_string();
        filter_resp.group = group.to_string();
        filter_resp.tenant = tenant.to_string();
        filter_resp.content = resp.content.clone();
        filter_resp.encrypted_data_key = resp.encrypted_data_key.clone();

        {
            // Snapshot the chain and drop the read guard before awaiting user filters.
            let chain = self.filter_chain.read().await.clone();
            if let Err(e) = chain.do_filter_query(&mut filter_resp).await {
                warn!("Filter query failed: {}", e);
            }
        }

        let content = filter_resp.content;
        // GA `ConfigQueryResult.md5` is the server MD5, not a hash of the
        // post-filter content; only the server value is valid as `localMd5`.
        let md5 = resp.md5.clone();

        // Cache the content
        self.cache_map
            .entry(key)
            .and_modify(|cache| {
                cache.update_content(&content);
                cache.encrypted_data_key = resp.encrypted_data_key.clone();
                cache.config_type = resp.content_type.clone();
                cache.server_md5 = resp.md5.clone();
            })
            .or_insert_with(|| {
                let mut cache = CacheData::new(data_id, group, tenant);
                cache.update_content(&content);
                cache.encrypted_data_key = resp.encrypted_data_key.clone();
                cache.config_type = resp.content_type.clone();
                cache.server_md5 = resp.md5.clone();
                cache
            });

        // Save snapshot if available (offloaded to spawn_blocking).
        if let Some(processor) = &self.local_processor
            && let Err(e) = processor
                .save_snapshot_async(data_id, group, tenant, Some(&content))
                .await
        {
            warn!("Failed to save snapshot: {}", e);
        }

        Ok(crate::traits::ConfigQueryResult {
            content,
            md5,
            config_type: resp.content_type,
            encrypted_data_key: resp.encrypted_data_key,
        })
    }

    /// Publish (create or update) a config on the server.
    pub async fn publish_config(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        content: &str,
    ) -> Result<bool> {
        self.publish_config_inner(data_id, group, tenant, content, "", None)
            .await
    }

    /// Publish config with type
    pub async fn publish_config_with_type(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        content: &str,
        config_type: &str,
    ) -> Result<bool> {
        self.publish_config_inner(data_id, group, tenant, content, config_type, None)
            .await
    }

    /// Publish config with CAS (Compare-And-Swap) to avoid concurrent overwrites
    pub async fn publish_config_cas(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        content: &str,
        cas_md5: &str,
    ) -> Result<bool> {
        self.publish_config_inner(data_id, group, tenant, content, "", Some(cas_md5))
            .await
    }

    /// Publish config with CAS and type
    pub async fn publish_config_cas_with_type(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        content: &str,
        cas_md5: &str,
        config_type: &str,
    ) -> Result<bool> {
        self.publish_config_inner(data_id, group, tenant, content, config_type, Some(cas_md5))
            .await
    }

    /// Internal publish method
    async fn publish_config_inner(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        content: &str,
        config_type: &str,
        cas_md5: Option<&str>,
    ) -> Result<bool> {
        // Apply filter chain
        let mut filter_req =
            FilterConfigRequest::new(data_id.to_string(), group.to_string(), tenant.to_string());
        filter_req.content = content.to_string();
        filter_req.r#type = if config_type.is_empty() {
            "text".to_string()
        } else {
            config_type.to_string()
        };

        {
            // Snapshot the chain and drop the read guard before awaiting user filters.
            let chain = self.filter_chain.read().await.clone();
            if let Err(e) = chain.do_filter_publish(&mut filter_req).await {
                warn!("Filter publish failed: {}", e);
            }
        }

        let mut req = ConfigPublishRequest {
            config_request: make_config_request(data_id, group, tenant),
            content: filter_req.content.clone(),
            cas_md5: cas_md5.unwrap_or("").to_string(),
            addition_map: Default::default(),
        };
        req.config_request.request.request_id = uuid::Uuid::new_v4().to_string();

        let resp: ConfigPublishResponse = self.grpc_client.request_typed(&req).await?;

        // Update cache and snapshot on success
        if resp.response.success {
            let key = build_cache_key(data_id, group, tenant);
            if let Some(mut entry) = self.cache_map.get_mut(&key) {
                entry.update_content(&filter_req.content);
            }

            if let Some(processor) = &self.local_processor
                && let Err(e) = processor
                    .save_snapshot_async(data_id, group, tenant, Some(&filter_req.content))
                    .await
            {
                warn!("Failed to save snapshot: {}", e);
            }
        }

        Ok(resp.response.success)
    }

    /// Remove a config from the server.
    pub async fn remove_config(&self, data_id: &str, group: &str, tenant: &str) -> Result<bool> {
        let mut req = ConfigRemoveRequest {
            config_request: make_config_request(data_id, group, tenant),
            tag: String::new(),
        };
        req.config_request.request.request_id = uuid::Uuid::new_v4().to_string();

        let resp: ConfigRemoveResponse = self.grpc_client.request_typed(&req).await?;

        if resp.response.success {
            // Remove from cache
            let key = build_cache_key(data_id, group, tenant);
            self.cache_map.remove(&key);

            // Remove snapshot (offloaded to spawn_blocking).
            if let Some(processor) = &self.local_processor
                && let Err(e) = processor
                    .save_snapshot_async(data_id, group, tenant, None)
                    .await
            {
                warn!("Failed to remove snapshot: {}", e);
            }
        }

        Ok(resp.response.success)
    }

    /// Add a listener for config changes.
    ///
    /// If this is the first listener for the config, a `ConfigBatchListenRequest`
    /// is sent to the server. The background listen loop will handle subsequent
    /// change detection.
    pub async fn add_listener(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        listener: Arc<dyn ConfigChangeListener>,
    ) -> Result<()> {
        let key = build_cache_key(data_id, group, tenant);
        let should_subscribe;

        // Pre-populate cache with current content so the MD5 in the listen
        // request matches the server and no spurious notification fires.
        self.ensure_cache_populated(data_id, group, tenant).await;

        {
            let mut entry = self
                .cache_map
                .entry(key.clone())
                .or_insert_with(|| CacheData::new(data_id, group, tenant));
            entry.add_listener(listener);
            entry.is_discard = false;
            should_subscribe = !entry.is_consistent_with_server.load(Ordering::Relaxed);
        }

        if should_subscribe {
            self.send_listen_request(data_id, group, tenant, true)
                .await?;
            debug!(
                "Started listening for config: data_id={}, group={}, tenant={}",
                data_id, group, tenant
            );
        }

        // Signal listen loop to pick up the new listener
        self.notify_listen_config();

        Ok(())
    }

    /// Add a detailed change event listener that receives field-level diffs.
    pub async fn add_change_event_listener(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        config_type: &str,
        listener: Arc<dyn listener::ConfigChangeEventListener>,
    ) -> Result<()> {
        let key = build_cache_key(data_id, group, tenant);
        let should_subscribe;

        self.ensure_cache_populated(data_id, group, tenant).await;

        {
            let mut entry = self
                .cache_map
                .entry(key.clone())
                .or_insert_with(|| CacheData::new(data_id, group, tenant));
            entry.add_change_event_listener(listener);
            if !config_type.is_empty() {
                entry.config_type = config_type.to_string();
            }
            entry.is_discard = false;
            should_subscribe = !entry.is_consistent_with_server.load(Ordering::Relaxed);
        }

        if should_subscribe {
            self.send_listen_request(data_id, group, tenant, true)
                .await?;
        }

        self.notify_listen_config();

        Ok(())
    }

    /// Remove all listeners for a config.
    ///
    /// Marks the cache entry for discard. The listen loop will send
    /// the unsubscribe request.
    pub async fn remove_listener(&self, data_id: &str, group: &str, tenant: &str) -> Result<()> {
        let key = build_cache_key(data_id, group, tenant);

        {
            if let Some(mut entry) = self.cache_map.get_mut(&key) {
                entry.remove_all_listeners();
                // is_discard is set by remove_all_listeners
                entry
                    .is_consistent_with_server
                    .store(false, Ordering::Relaxed);
            } else {
                return Ok(());
            }
        }

        // Signal listen loop to process the discard
        self.notify_listen_config();

        debug!(
            "Stopped listening for config: data_id={}, group={}, tenant={}",
            data_id, group, tenant
        );

        Ok(())
    }

    /// Remove a specific listener for a config.
    ///
    /// Unlike `remove_listener` which removes ALL listeners, this removes only
    /// the specified listener instance (matched by pointer equality).
    /// Matches Nacos Java `removeListener(dataId, group, listener)`.
    pub async fn remove_specific_listener(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        listener: &Arc<dyn ConfigChangeListener>,
    ) -> Result<()> {
        let key = build_cache_key(data_id, group, tenant);

        let should_unsubscribe = {
            if let Some(mut entry) = self.cache_map.get_mut(&key) {
                entry.remove_listener(listener);
                if !entry.has_listeners() {
                    entry
                        .is_consistent_with_server
                        .store(false, Ordering::Relaxed);
                    true
                } else {
                    false
                }
            } else {
                return Ok(());
            }
        };

        if should_unsubscribe {
            self.notify_listen_config();
        }

        Ok(())
    }

    /// Re-establish all config listen subscriptions (called after reconnect).
    pub async fn redo_listeners(&self) -> Result<()> {
        // Mark all listening entries as inconsistent
        for entry in self.cache_map.iter_mut() {
            if entry.has_listeners() {
                entry
                    .is_consistent_with_server
                    .store(false, Ordering::Relaxed);
            }
        }

        // Signal the listen loop to re-sync
        self.notify_listen_config();

        info!("Marked config listeners for re-sync after reconnect");
        Ok(())
    }

    /// Get config and atomically register a listener in one call.
    pub async fn get_config_and_sign_listener(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        listener: Arc<dyn ConfigChangeListener>,
    ) -> Result<String> {
        // Register listener FIRST so we don't miss any changes
        self.add_listener(data_id, group, tenant, listener).await?;
        // Then fetch the current config
        self.get_config(data_id, group, tenant).await
    }

    /// Check if the config server is healthy.
    pub async fn get_server_status(&self) -> String {
        if self.grpc_client.is_connected().await {
            "UP".to_string()
        } else {
            "DOWN".to_string()
        }
    }

    /// Gracefully shutdown the config service.
    pub async fn shutdown(&self) {
        info!("Shutting down config service...");
        self.shutdown.store(true, Ordering::Relaxed);
        self.listen_bell.notify_one(); // Wake loop to exit
        self.cache_map.clear();
        info!("Config service shutdown complete");
    }

    // --- Background Listen Loop (ClientWorker pattern) ---

    /// Start the background listen loop.
    ///
    /// Equivalent to Nacos Java `ClientWorker.startInternal()`.
    /// Spawns a tokio task that:
    /// 1. Waits on the bell signal or a 5-second timeout
    /// 2. Collects inconsistent cache entries
    /// 3. Sends batch listen requests and processes responses
    /// 4. Notifies listeners (outside the cache lock) via `take_content_notifications()`
    fn start_listen_loop(self: &Arc<Self>) {
        let service = Arc::downgrade(self);
        let bell = self.listen_bell.clone();
        let shutdown = self.shutdown.clone();

        tokio::spawn(async move {
            let mut last_cycle = tokio::time::Instant::now();
            loop {
                if shutdown.load(Ordering::Relaxed) {
                    debug!("Config listen loop: shutdown");
                    break;
                }

                // Wait for bell signal or timeout (matches Nacos 5s poll)
                tokio::select! {
                    _ = bell.notified() => {},
                    _ = tokio::time::sleep(std::time::Duration::from_secs(DEFAULT_LISTEN_POLL_TIMEOUT_SECS)) => {},
                }

                if shutdown.load(Ordering::Relaxed) {
                    break;
                }

                // Floor the cycle rate. The bell is re-armed by the cycle itself
                // whenever a key changed, so without this a key that can never
                // converge would spin the loop with no delay at all.
                let elapsed = last_cycle.elapsed();
                if elapsed < MIN_LISTEN_CYCLE_INTERVAL {
                    tokio::time::sleep(MIN_LISTEN_CYCLE_INTERVAL - elapsed).await;
                }
                last_cycle = tokio::time::Instant::now();

                let Some(service) = service.upgrade() else {
                    debug!("Config listen loop: service dropped");
                    break;
                };

                if let Err(e) = service.execute_config_listen().await {
                    error!("Config listen loop error: {}", e);
                    // Signal to retry (matches Nacos: notifyListenConfig on error)
                    service.notify_listen_config();
                }
            }
        });
    }

    /// Execute one config listen cycle.
    ///
    /// Matches Nacos Java `ClientWorker.executeConfigListen()` and `checkListenCache()`.
    async fn execute_config_listen(&self) -> Result<()> {
        // Step 1: Collect entries that need checking.
        //
        // IMPORTANT: no `await` while the DashMap iterator is alive. `iter()`
        // holds a read guard on the shard, and `refresh_content_and_check()`
        // takes a write guard on the same shard — awaiting inside the loop
        // deadlocks (the write waits for the read that only ends when the loop
        // ends). Pushed entries are refreshed after the iterator is dropped.
        let mut listen_contexts = Vec::new();
        let mut discard_contexts = Vec::new();
        let mut notify_refreshes: Vec<(String, String, String, bool)> = Vec::new();

        {
            for entry in self.cache_map.iter() {
                // Handle discarded entries (no listeners left)
                if entry.is_discard {
                    discard_contexts.push((
                        entry.data_id.clone(),
                        entry.group.clone(),
                        entry.tenant.clone(),
                    ));
                    continue;
                }

                // Handle entries with receiveNotifyChanged flag (set by server push)
                if entry.receive_notify_changed.load(Ordering::Relaxed) {
                    // Reset the flag
                    entry.receive_notify_changed.store(false, Ordering::Relaxed);

                    notify_refreshes.push((
                        entry.data_id.clone(),
                        entry.group.clone(),
                        entry.tenant.clone(),
                        !entry.is_initializing,
                    ));
                    continue;
                }

                // Collect inconsistent entries for batch listen
                if !entry.is_consistent_with_server.load(Ordering::Relaxed) && entry.has_listeners()
                {
                    listen_contexts.push(ConfigListenContext {
                        data_id: entry.data_id.clone(),
                        group: entry.group.clone(),
                        tenant: entry.tenant.clone(),
                        md5: entry.md5.clone(),
                    });
                }
            }
        }

        // Step 1b: Re-fetch configs flagged by a server push (iterator released).
        for (data_id, group, tenant, notify) in notify_refreshes {
            if let Err(e) = self
                .refresh_content_and_check(&data_id, &group, &tenant, notify)
                .await
            {
                warn!(
                    "Failed to refresh config on notify: data_id={}, error={}",
                    data_id, e
                );
            }
        }

        // Step 2: Send unsubscribe for discarded entries
        for (data_id, group, tenant) in &discard_contexts {
            if let Err(e) = self
                .send_listen_request(data_id, group, tenant, false)
                .await
            {
                warn!("Failed to unsubscribe discarded config: {}", e);
            }
            let key = build_cache_key(data_id, group, tenant);
            self.cache_map.remove(&key);
        }

        // Step 3: Send batch listen for inconsistent entries
        if listen_contexts.is_empty() {
            return Ok(());
        }

        let mut req = ConfigBatchListenRequest {
            config_request: ConfigRequest::default(),
            listen: true,
            config_listen_contexts: listen_contexts.clone(),
        };
        req.config_request.request.request_id = uuid::Uuid::new_v4().to_string();

        let resp: ConfigChangeBatchListenResponse = self.grpc_client.request_typed(&req).await?;

        // Step 4: Process changed configs from response
        let mut changed_keys = std::collections::HashSet::new();

        for changed in &resp.changed_configs {
            let key = build_cache_key(&changed.data_id, &changed.group, &changed.tenant);
            changed_keys.insert(key);

            let is_initializing = self
                .cache_map
                .get(&build_cache_key(
                    &changed.data_id,
                    &changed.group,
                    &changed.tenant,
                ))
                .map(|e| e.is_initializing)
                .unwrap_or(false);

            if let Err(e) = self
                .refresh_content_and_check(
                    &changed.data_id,
                    &changed.group,
                    &changed.tenant,
                    !is_initializing,
                )
                .await
            {
                warn!("Failed to refresh changed config: {}", e);
            }
        }

        // Step 5: Also check entries that were pushed during our listen request
        for ctx in &listen_contexts {
            let key = build_cache_key(&ctx.data_id, &ctx.group, &ctx.tenant);
            if changed_keys.contains(&key) {
                continue; // Already handled
            }

            let was_pushed = self
                .cache_map
                .get(&key)
                .map(|e| e.receive_notify_changed.load(Ordering::Relaxed))
                .unwrap_or(false);

            if was_pushed && let Some(entry) = self.cache_map.get(&key) {
                entry.receive_notify_changed.store(false, Ordering::Relaxed);
                let is_initializing = entry.is_initializing;
                let data_id = entry.data_id.clone();
                let group = entry.group.clone();
                let tenant = entry.tenant.clone();
                drop(entry);

                if let Err(e) = self
                    .refresh_content_and_check(&data_id, &group, &tenant, !is_initializing)
                    .await
                {
                    warn!("Failed to refresh pushed config: {}", e);
                }
                changed_keys.insert(key);
            }
        }

        // Step 6: Mark unchanged configs as consistent with server
        for ctx in &listen_contexts {
            let key = build_cache_key(&ctx.data_id, &ctx.group, &ctx.tenant);
            if !changed_keys.contains(&key)
                && let Some(mut entry) = self.cache_map.get_mut(&key)
                && !entry.receive_notify_changed.load(Ordering::Relaxed)
            {
                entry
                    .is_consistent_with_server
                    .store(true, Ordering::Relaxed);
                entry.is_initializing = false;
            }
        }

        // If there were changes, signal another cycle
        if !changed_keys.is_empty() {
            self.notify_listen_config();
        }

        Ok(())
    }

    /// Re-fetch config content from server and notify listeners if changed.
    ///
    /// Matches Nacos Java `ClientWorker.refreshContentAndCheck()`.
    async fn refresh_content_and_check(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        notify: bool,
    ) -> Result<()> {
        let content = match self.get_config_full(data_id, group, tenant).await {
            Ok(result) => result.content,
            Err(ClientError::ServerError { code, .. }) if code == CONFIG_NOT_FOUND => {
                // The config does not exist on the server. Upstream treats this as
                // a "no data" state rather than a transport failure: the cache
                // entry is cleared and marked consistent with the server. Leaving
                // it inconsistent would make the next batch listen report the key
                // as changed again, and the loop would never converge.
                debug!(
                    "Config reported missing by server: data_id={}, group={}, tenant={}",
                    data_id, group, tenant
                );
                self.mark_config_missing(data_id, group, tenant);
                return Ok(());
            }
            Err(e) => return Err(e),
        };

        let key = build_cache_key(data_id, group, tenant);

        // Scope the cache entry guard: notifications are only *collected*
        // here, never delivered. The callbacks run on this very listen-loop
        // task, so invoking them while the shard is still held deadlocks any
        // callback that touches the same config service.
        let (content_notifications, change_notifications) = {
            let Some(mut entry) = self.cache_map.get_mut(&key) else {
                return Ok(());
            };

            let changed = entry.update_content(&content);
            entry.is_initializing = false;

            debug!(
                "Config refreshed: data_id={}, group={}, tenant={}, changed={}, notify={}, md5={}, listeners={}",
                data_id,
                group,
                tenant,
                changed,
                notify,
                entry.md5,
                entry.listeners.len()
            );

            // Notify whenever this is not the initial sync. Whether a listener
            // actually fires is decided per listener by its `last_call_md5`,
            // matching upstream `CacheData.checkListenerMd5()`. `changed`
            // cannot be used as the gate: `get_config_full()` above already
            // writes the fetched content into this same cache entry, so
            // `update_content()` reports no change even on the first delivery.
            if notify {
                (
                    entry.take_content_notifications(),
                    entry.take_change_event_notifications(),
                )
            } else {
                (Vec::new(), Vec::new())
            }
        };

        if !content_notifications.is_empty() {
            debug!(
                "Notifying {} listeners for data_id={}, group={}, tenant={}",
                content_notifications.len(),
                data_id,
                group,
                tenant
            );
        }

        for notification in content_notifications {
            notification.deliver();
        }
        for notification in change_notifications {
            notification.deliver();
        }

        Ok(())
    }

    /// Drop a cache entry's content after the server reported it as missing.
    ///
    /// See [`CacheData::mark_missing`]: the entry becomes consistent so the
    /// listen loop stops re-querying a config that is not there.
    fn mark_config_missing(&self, data_id: &str, group: &str, tenant: &str) {
        let key = build_cache_key(data_id, group, tenant);
        if let Some(mut entry) = self.cache_map.get_mut(&key) {
            entry.mark_missing();
        }
    }

    /// Pre-fetch config into the cache if not already present.
    async fn ensure_cache_populated(&self, data_id: &str, group: &str, tenant: &str) {
        let key = build_cache_key(data_id, group, tenant);
        let already_has_content = self
            .cache_map
            .get(&key)
            .map(|e| !e.content.is_empty())
            .unwrap_or(false);

        if !already_has_content && let Ok(content) = self.get_config(data_id, group, tenant).await {
            debug!(
                "Pre-populated cache for: data_id={}, group={}, tenant={}, len={}",
                data_id,
                group,
                tenant,
                content.len()
            );
        }
    }

    /// Send a ConfigBatchListenRequest.
    async fn send_listen_request(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        listen: bool,
    ) -> Result<()> {
        let key = build_cache_key(data_id, group, tenant);
        let md5 = self
            .cache_map
            .get(&key)
            .map(|e| e.md5.clone())
            .unwrap_or_default();

        let context = ConfigListenContext {
            data_id: data_id.to_string(),
            group: group.to_string(),
            tenant: tenant.to_string(),
            md5,
        };

        let mut req = ConfigBatchListenRequest {
            config_request: ConfigRequest::default(),
            listen,
            config_listen_contexts: vec![context],
        };
        req.config_request.request.request_id = uuid::Uuid::new_v4().to_string();

        let _resp: ConfigChangeBatchListenResponse = self.grpc_client.request_typed(&req).await?;

        Ok(())
    }
}

/// Server push handler for `ConfigChangeNotifyRequest`.
///
/// Instead of immediately re-fetching (old behavior), this handler sets
/// the `receive_notify_changed` flag and signals the listen loop, matching
/// the Nacos Java `ClientWorker.handleConfigChangeNotifyRequest()` pattern.
pub struct ConfigChangeNotifyHandler {
    config_service: Arc<BatataConfigService>,
}

impl ConfigChangeNotifyHandler {
    /// Create a new config-change push handler for the given service.
    pub fn new(config_service: Arc<BatataConfigService>) -> Self {
        Self { config_service }
    }
}

impl ServerPushHandler for ConfigChangeNotifyHandler {
    fn handle(&self, payload: &Payload) -> Option<Payload> {
        let req: ConfigChangeNotifyRequest = crate::grpc::deserialize_payload(payload);

        info!(
            "[server-push] config changed: data_id={}, group={}, tenant={}",
            req.data_id, req.group, req.tenant
        );

        let key = build_cache_key(&req.data_id, &req.group, &req.tenant);

        // Set flags on the cache entry (matches Nacos Java pattern)
        if let Some(entry) = self.config_service.cache_map.get(&key) {
            entry.receive_notify_changed.store(true, Ordering::Relaxed);
            entry
                .is_consistent_with_server
                .store(false, Ordering::Relaxed);
        }

        // Signal the listen loop to process the change
        self.config_service.notify_listen_config();

        // Send acknowledgment
        let resp = ConfigChangeNotifyResponse::new();
        Some(resp.build_payload())
    }
}

/// Server push handler for `ClientConfigMetricRequest`.
///
/// Upstream Nacos servers query SDK clients for diagnostic metrics over gRPC;
/// the official Java SDK replies with a `ClientConfigMetricResponse` whose
/// `metrics` map is keyed by a stable client UUID. Replying here prevents the
/// server's metric query from timing out on `batata-client`.
pub struct ClientConfigMetricHandler {
    config_service: Arc<BatataConfigService>,
    uuid: String,
}

impl ClientConfigMetricHandler {
    /// Create a new metric push handler for the given service.
    pub fn new(config_service: Arc<BatataConfigService>) -> Self {
        Self {
            config_service,
            uuid: uuid::Uuid::new_v4().to_string(),
        }
    }
}

impl ServerPushHandler for ClientConfigMetricHandler {
    fn handle(&self, payload: &Payload) -> Option<Payload> {
        let req: ClientConfigMetricRequest = crate::grpc::deserialize_payload(payload);
        let mut resp = ClientConfigMetricResponse::new();
        resp.response.request_id = req.request_id();

        let mut metric = serde_json::Map::new();
        metric.insert(
            "listenConfigSize".to_string(),
            serde_json::json!(self.config_service.cache_map.len()),
        );
        metric.insert(
            "clientVersion".to_string(),
            serde_json::json!(CLIENT_VERSION),
        );
        let addrs = self.config_service.grpc_client.server_addrs();
        metric.insert(
            "isFixedServer".to_string(),
            serde_json::json!(addrs.len() <= 1),
        );
        metric.insert("serverUrls".to_string(), serde_json::json!(addrs.join(",")));
        metric.insert(
            "addressUrl".to_string(),
            serde_json::json!(self.config_service.grpc_client.current_server_addr()),
        );

        // Mirror Java `ClientWorker.getMetricsValue`: requested keys resolve to
        // `content:md5` for cached config data, or the local snapshot content.
        let mut metric_values = serde_json::Map::new();
        for key in &req.metrics_keys {
            match key.r#type.as_str() {
                MetricsKey::CACHE_DATA => {
                    if let Some(entry) = self.config_service.cache_map.get(&key.key) {
                        metric_values.insert(
                            key.key.clone(),
                            serde_json::json!(format!("{}:{}", entry.content, entry.md5)),
                        );
                    }
                }
                MetricsKey::SNAPSHOT_DATA => {
                    let parts: Vec<&str> = key.key.split('+').collect();
                    if parts.len() >= 2 {
                        let data_id = parts[0];
                        let group = parts.get(1).copied().unwrap_or("DEFAULT_GROUP");
                        let tenant = parts.get(2).copied().unwrap_or("");
                        if let Some(snapshot) = self
                            .config_service
                            .local_processor
                            .as_ref()
                            .and_then(|p| p.get_snapshot(data_id, group, tenant).ok().flatten())
                        {
                            metric_values.insert(key.key.clone(), serde_json::json!(snapshot));
                        }
                    }
                }
                _ => {}
            }
        }
        metric.insert(
            "metricValues".to_string(),
            serde_json::Value::Object(metric_values),
        );
        resp.metrics
            .insert(self.uuid.clone(), serde_json::Value::Object(metric));

        Some(resp.build_payload())
    }
}

// ============================================================================
// ConfigService trait implementation
// ============================================================================

#[async_trait::async_trait]
impl crate::traits::ConfigService for BatataConfigService {
    async fn get_config(
        &self,
        data_id: &str,
        group: &str,
        timeout: std::time::Duration,
    ) -> Result<String> {
        tokio::time::timeout(timeout, self.get_config(data_id, group, ""))
            .await
            .map_err(|_| crate::error::ClientError::Timeout)?
    }

    async fn get_config_with_result(
        &self,
        data_id: &str,
        group: &str,
        timeout: std::time::Duration,
    ) -> Result<crate::traits::ConfigQueryResult> {
        tokio::time::timeout(timeout, self.get_config_with_result(data_id, group, ""))
            .await
            .map_err(|_| crate::error::ClientError::Timeout)?
    }

    async fn get_config_and_sign_listener(
        &self,
        data_id: &str,
        group: &str,
        timeout: std::time::Duration,
        listener: Arc<dyn ConfigChangeListener>,
    ) -> Result<String> {
        tokio::time::timeout(
            timeout,
            self.get_config_and_sign_listener(data_id, group, "", listener),
        )
        .await
        .map_err(|_| crate::error::ClientError::Timeout)?
    }

    async fn publish_config(&self, data_id: &str, group: &str, content: &str) -> Result<bool> {
        self.publish_config(data_id, group, "", content).await
    }

    async fn publish_config_with_type(
        &self,
        data_id: &str,
        group: &str,
        content: &str,
        config_type: &str,
    ) -> Result<bool> {
        self.publish_config_with_type(data_id, group, "", content, config_type)
            .await
    }

    async fn publish_config_cas(
        &self,
        data_id: &str,
        group: &str,
        content: &str,
        cas_md5: &str,
    ) -> Result<bool> {
        self.publish_config_cas(data_id, group, "", content, cas_md5)
            .await
    }

    async fn publish_config_cas_with_type(
        &self,
        data_id: &str,
        group: &str,
        content: &str,
        cas_md5: &str,
        config_type: &str,
    ) -> Result<bool> {
        self.publish_config_cas_with_type(data_id, group, "", content, cas_md5, config_type)
            .await
    }

    async fn remove_config(&self, data_id: &str, group: &str) -> Result<bool> {
        self.remove_config(data_id, group, "").await
    }

    async fn add_listener(
        &self,
        data_id: &str,
        group: &str,
        listener: Arc<dyn ConfigChangeListener>,
    ) -> Result<()> {
        self.add_listener(data_id, group, "", listener).await
    }

    async fn add_change_event_listener(
        &self,
        data_id: &str,
        group: &str,
        config_type: &str,
        listener: Arc<dyn listener::ConfigChangeEventListener>,
    ) -> Result<()> {
        self.add_change_event_listener(data_id, group, "", config_type, listener)
            .await
    }

    async fn remove_listener(&self, data_id: &str, group: &str) -> Result<()> {
        self.remove_listener(data_id, group, "").await
    }

    async fn remove_specific_listener(
        &self,
        data_id: &str,
        group: &str,
        listener: &Arc<dyn ConfigChangeListener>,
    ) -> Result<()> {
        self.remove_specific_listener(data_id, group, "", listener)
            .await
    }

    async fn get_server_status(&self) -> String {
        self.get_server_status().await
    }

    async fn shut_down(&self) {
        self.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use batata_api::config::model::ConfigQueryResponse;

    use super::cache::*;
    use super::{LocalConfigContent, resolve_local_content, restore_not_modified};

    #[test]
    fn test_resolve_local_content_requires_restorable_pair() {
        let mut cache = CacheData::new("id", "group", "");
        cache.content = "k=v".to_string();
        cache.md5 = compute_md5("k=v");
        // No server MD5 yet: GA sends an unconditional query.
        assert!(resolve_local_content(&cache, "").is_none());

        cache.server_md5 = "server-md5".to_string();
        cache.config_type = "properties".to_string();
        let local = resolve_local_content(&cache, "").unwrap();
        assert_eq!(local.md5, "server-md5");
        assert_eq!(local.content, "k=v");
        assert_eq!(local.config_type, "properties");

        // An explicit MD5 that cannot be paired with local content must not be
        // sent (GA resolveLocalConfigContentWithMd5 queries unconditionally).
        assert!(resolve_local_content(&cache, "other-md5").is_none());
        assert!(resolve_local_content(&cache, "server-md5").is_some());

        // Encrypted configs cannot prove content/key pairing.
        cache.encrypted_data_key = "edk".to_string();
        assert!(resolve_local_content(&cache, "").is_none());

        // Empty content cannot restore a 304.
        cache.encrypted_data_key.clear();
        cache.content.clear();
        assert!(resolve_local_content(&cache, "").is_none());
    }

    #[test]
    fn test_restore_not_modified_uses_retained_content() {
        let local = LocalConfigContent {
            content: "k=v".to_string(),
            md5: "server-md5".to_string(),
            config_type: "properties".to_string(),
            encrypted_data_key: String::new(),
        };
        let mut resp = ConfigQueryResponse::new();
        resp.response.error_code = ConfigQueryResponse::CONFIG_NOT_MODIFIED;
        resp.md5 = "server-md5".to_string();
        resp.content_type = "yaml".to_string();
        resp.content = "MUST NOT BE USED".to_string();

        let result = restore_not_modified(&resp, &local);
        assert_eq!(result.content, "k=v");
        assert_eq!(result.md5, "server-md5");
        assert_eq!(result.config_type, "yaml");

        // GA falls back to TEXT when contentType is blank; batata keeps the
        // retained type because the content is unchanged.
        resp.content_type.clear();
        let result = restore_not_modified(&resp, &local);
        assert_eq!(result.config_type, "properties");
        assert_eq!(result.content, "k=v");
    }

    #[test]
    fn test_get_config_request_builder() {
        let req = crate::traits::GetConfigRequest::new("app.yaml", "DEFAULT_GROUP");
        assert_eq!(req.data_id, "app.yaml");
        assert_eq!(req.group, "DEFAULT_GROUP");
        assert!(req.tenant.is_empty());
        assert!(req.local_md5.is_empty());
    }

    /// A 304 contract is only real if the wire field is populated, the
    /// response is decoded instead of erroring out, the retained content is
    /// restored, and both cache branches persist the server MD5. Deleting any
    /// of those call sites must turn this test red.
    #[test]
    fn test_conditional_get_is_wired_into_query_path() {
        const SOURCE: &str = include_str!("mod.rs");
        // Needles are split so this test never counts its own source text.
        const ALLOW: &str = concat!(
            "request_typed_allowing",
            "(&req, ConfigQueryResponse::CONFIG_NOT_MODIFIED)"
        );
        const FIELD: &str = concat!("local_md5: local", ".as_ref()");
        // Anchor on the production call site, not the plain helper calls in
        // the tests above.
        const RESTORE: &str = concat!("return Ok(restore_not_modified", "(&resp, &local));");
        const SAVE: &str = concat!("cache.server_md5 = resp.md5", ".clone()");
        assert_eq!(SOURCE.matches(ALLOW).count(), 1);
        assert_eq!(
            SOURCE.matches(FIELD).count(),
            1,
            "localMd5 must be put on the wire"
        );
        assert_eq!(
            SOURCE.matches(RESTORE).count(),
            1,
            "304 must restore the retained content"
        );
        assert_eq!(
            SOURCE.matches(SAVE).count(),
            2,
            "both cache branches must persist the server MD5"
        );
    }

    #[test]
    fn test_build_cache_key_empty_tenant() {
        assert_eq!(build_cache_key("id", "group", ""), "id+group");
    }

    #[test]
    fn test_build_cache_key_with_tenant() {
        assert_eq!(build_cache_key("id", "group", "tenant"), "id+group+tenant");
    }

    #[tokio::test]
    async fn test_shutdown_clears_cache() {
        let config = crate::grpc::GrpcClientConfig::default();
        let client = Arc::new(crate::grpc::GrpcClient::new(config).unwrap());
        let service = super::BatataConfigService::new(client);

        // Populate cache
        service.cache_map.insert(
            build_cache_key("id1", "group1", ""),
            CacheData::new("id1", "group1", ""),
        );
        service.cache_map.insert(
            build_cache_key("id2", "group2", "tenant"),
            CacheData::new("id2", "group2", "tenant"),
        );
        assert_eq!(service.cache_map.len(), 2);

        service.shutdown().await;
        assert_eq!(service.cache_map.len(), 0);
    }

    #[test]
    fn test_client_config_metric_handler_returns_requested_cache_data() {
        use super::{
            ClientConfigMetricHandler, ClientConfigMetricRequest, ClientConfigMetricResponse,
        };
        use crate::grpc::ServerPushHandler;
        use batata_api::{config::model::MetricsKey, remote::RequestTrait};

        let config = crate::grpc::GrpcClientConfig::default();
        let client = Arc::new(crate::grpc::GrpcClient::new(config).unwrap());
        let service = Arc::new(super::BatataConfigService::new(client));
        let mut cache = CacheData::new("id1", "group1", "");
        cache.content = "hello".to_string();
        cache.md5 = "md5-hello".to_string();
        service
            .cache_map
            .insert(build_cache_key("id1", "group1", ""), cache);

        let handler = ClientConfigMetricHandler::new(Arc::clone(&service));
        let mut req = ClientConfigMetricRequest::new();
        req.server_request.request.request_id = "req-42".to_string();
        req.metrics_keys.push(MetricsKey {
            r#type: MetricsKey::CACHE_DATA.to_string(),
            key: build_cache_key("id1", "group1", ""),
        });
        let ack = handler.handle(&req.build_server_push_payload()).unwrap();
        assert_eq!(
            ack.metadata.as_ref().map(|m| m.r#type.as_str()),
            Some("ClientConfigMetricResponse")
        );
        let resp: ClientConfigMetricResponse = crate::grpc::deserialize_payload(&ack);
        assert_eq!(resp.response.request_id, "req-42");
        assert_eq!(resp.metrics.len(), 1);
        let metric = resp.metrics.values().next().unwrap();
        assert_eq!(metric["listenConfigSize"], 1);
        assert_eq!(metric["metricValues"]["id1+group1"], "hello:md5-hello");
    }
}
