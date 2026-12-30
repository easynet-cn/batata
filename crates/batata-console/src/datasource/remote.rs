//! Remote data source implementation.
//!
//! Provides HTTP-based access to console operations via remote server.

use async_trait::async_trait;
use std::{
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tracing::{debug, info, warn};

use batata_common::ClusterManager;

use batata_api::config::ConfigListenerInfo;
use batata_api::model::Page;
use batata_api::naming::Instance;
use batata_maintainer_client::{MaintainerClient, MaintainerClientConfig};
use batata_server_common::console::api_model::{
    CloneConfigInfo, ConfigBasicInfo, ConfigDetailInfo, ConfigGrayInfo, ConfigHistoryBasicInfo,
    ConfigHistoryDetailInfo, ImportResult, SameConfigPolicy,
};
use batata_server_common::console::datasource::ConsoleDataSource;
use batata_server_common::console::model::{
    ClusterHealthResponse, ClusterHealthSummary as ClusterHealthSummaryResponse, Member, Namespace,
    SelfMemberResponse,
};
use batata_server_common::model::config::Configuration;

use std::collections::HashMap;

// ============== Type Conversions ==============

/// Build MaintainerClientConfig from server Configuration.
///
/// Server discovery order (same as Nacos 3.x cluster member lookup):
/// 1. `batata.member.list` config property
/// 2. `conf/cluster.conf` file
/// 3. `batata.console.remote.server_addr` (fallback)
///
/// Authentication priority:
/// 1. Server identity headers (no login needed, used for console-server trust)
/// 2. JWT username/password (fallback for backward compatibility)
fn build_maintainer_config(configuration: &Configuration) -> MaintainerClientConfig {
    let server_addrs = configuration.resolve_remote_server_addrs();

    MaintainerClientConfig {
        server_addrs,
        // Server identity (primary auth, no login needed)
        server_identity_key: configuration.server_identity_key(),
        server_identity_value: configuration.server_identity_value(),
        // JWT fallback (kept for backward compatibility)
        username: configuration.console_remote_username(),
        password: configuration.console_remote_password(),
        connect_timeout_ms: configuration.console_remote_connect_timeout_ms(),
        read_timeout_ms: configuration.console_remote_read_timeout_ms(),
        context_path: configuration.server_context_path(),
        ..Default::default()
    }
}

fn convert_namespace(v: batata_maintainer_client::model::Namespace) -> Namespace {
    Namespace {
        namespace: v.namespace,
        namespace_show_name: v.namespace_show_name,
        namespace_desc: v.namespace_desc,
        quota: v.quota,
        config_count: v.config_count,
        type_: v.type_,
    }
}

fn convert_config_basic_info(
    v: batata_maintainer_client::model::ConfigBasicInfo,
) -> ConfigBasicInfo {
    ConfigBasicInfo {
        id: v.id,
        namespace_id: v.namespace_id,
        group_name: v.group_name,
        data_id: v.data_id,
        md5: v.md5,
        r#type: v.r#type,
        app_name: v.app_name,
        create_time: v.create_time,
        modify_time: v.modify_time,
        desc: v.desc,
        config_tags: v.config_tags,
    }
}

fn convert_config_gray_info(v: batata_maintainer_client::model::ConfigGrayInfo) -> ConfigGrayInfo {
    use batata_server_common::console::api_model::ConfigDetailInfo;

    ConfigGrayInfo {
        config_detail_info: ConfigDetailInfo {
            config_basic_info: convert_config_basic_info(v.config_detail_info.config_basic_info),
            content: v.config_detail_info.content,
            encrypted_data_key: nonempty_option(v.config_detail_info.encrypted_data_key),
            create_user: v.config_detail_info.create_user,
            create_ip: v.config_detail_info.create_ip,
            schema: v.config_detail_info.schema,
        },
        gray_name: v.gray_name,
        gray_rule: v.gray_rule,
    }
}

fn convert_config_history_basic_info(
    v: batata_maintainer_client::model::ConfigHistoryBasicInfo,
) -> ConfigHistoryBasicInfo {
    ConfigHistoryBasicInfo {
        config_basic_info: convert_config_basic_info(v.config_basic_info),
        src_ip: v.src_ip,
        src_user: v.src_user,
        op_type: v.op_type,
        publish_type: v.publish_type,
    }
}

fn convert_config_history_detail_info(
    v: batata_maintainer_client::model::ConfigHistoryDetailInfo,
) -> ConfigHistoryDetailInfo {
    ConfigHistoryDetailInfo {
        config_history_basic_info: convert_config_history_basic_info(v.config_history_basic_info),
        content: v.content,
        encrypted_data_key: v.encrypted_data_key,
        gray_name: v.gray_name,
        ext_info: v.ext_info,
        schema: v.schema,
        change_message: v.change_message,
    }
}

fn convert_page<S, T>(v: batata_maintainer_client::model::Page<S>, f: fn(S) -> T) -> Page<T> {
    Page {
        total_count: v.total_count,
        page_number: v.page_number,
        pages_available: v.pages_available,
        page_items: v.page_items.into_iter().map(f).collect(),
    }
}

fn convert_import_result(v: batata_maintainer_client::model::ImportResult) -> ImportResult {
    use batata_server_common::console::api_model::ImportFailItem;

    ImportResult {
        success_count: v.success_count,
        skip_count: v.skip_count,
        fail_count: v.fail_count,
        fail_data: v
            .fail_data
            .into_iter()
            .map(|item| ImportFailItem {
                data_id: item.data_id,
                group: item.group,
                reason: item.reason,
            })
            .collect(),
    }
}

fn convert_member(v: batata_maintainer_client::model::Member) -> Member {
    Member {
        ip: v.ip,
        port: v.port,
        state: v.state,
        extend_info: Default::default(),
        address: v.address,
        abilities: Default::default(),
        grpc_report_enabled: true,
        fail_access_cnt: v.fail_access_cnt,
    }
}

fn convert_cluster_health(
    v: batata_maintainer_client::model::ClusterHealthResponse,
) -> ClusterHealthResponse {
    ClusterHealthResponse {
        is_healthy: v.is_healthy,
        summary: ClusterHealthSummaryResponse {
            total: v.summary.total,
            up: v.summary.up,
            down: v.summary.down,
            suspicious: v.summary.suspicious,
            starting: v.summary.starting,
            isolation: v.summary.isolation,
        },
        standalone: v.standalone,
    }
}

fn convert_self_member(
    v: batata_maintainer_client::model::SelfMemberResponse,
) -> SelfMemberResponse {
    SelfMemberResponse {
        ip: v.ip,
        port: v.port,
        address: v.address,
        state: v.state,
        is_standalone: v.is_standalone,
        version: v.version,
    }
}

/// Map a maintainer-client encrypted key into the upstream-nullable console
/// DTO field: upstream emits NULL for an unset gray `encrypted_data_key`.
fn nonempty_option(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

fn convert_config_detail_info(
    v: batata_maintainer_client::model::ConfigDetailInfo,
) -> ConfigDetailInfo {
    ConfigDetailInfo {
        config_basic_info: convert_config_basic_info(v.config_basic_info),
        content: v.content,
        encrypted_data_key: nonempty_option(v.encrypted_data_key),
        create_user: v.create_user,
        create_ip: v.create_ip,
        schema: v.schema,
    }
}

fn convert_instance(v: batata_maintainer_client::model::Instance) -> Instance {
    Instance {
        instance_id: v.instance_id,
        ip: v.ip,
        port: v.port,
        weight: v.weight,
        healthy: v.healthy,
        enabled: v.enabled,
        ephemeral: v.ephemeral,
        cluster_name: v.cluster_name,
        service_name: v.service_name,
        metadata: v.metadata,
    }
}

fn convert_config_listener_info(
    v: batata_maintainer_client::model::ConfigListenerInfo,
) -> ConfigListenerInfo {
    ConfigListenerInfo {
        query_type: v.query_type,
        listeners_status: v.listeners_status,
    }
}

fn convert_same_config_policy(
    policy: SameConfigPolicy,
) -> batata_maintainer_client::model::SameConfigPolicy {
    match policy {
        SameConfigPolicy::Abort => batata_maintainer_client::model::SameConfigPolicy::Abort,
        SameConfigPolicy::Skip => batata_maintainer_client::model::SameConfigPolicy::Skip,
        SameConfigPolicy::Overwrite => batata_maintainer_client::model::SameConfigPolicy::Overwrite,
    }
}

// ============== RemoteDataSource ==============

/// Configuration for auto-refresh behavior
#[derive(Clone, Debug)]
pub struct AutoRefreshConfig {
    /// Whether auto-refresh is enabled
    pub enabled: bool,
    /// Refresh interval
    pub interval: Duration,
    /// Initial delay before starting refresh
    pub initial_delay: Duration,
}

impl Default for AutoRefreshConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: Duration::from_secs(30),
            initial_delay: Duration::from_secs(5),
        }
    }
}

/// Remote data source - HTTP-based access to remote server
pub struct RemoteDataSource {
    client: Arc<MaintainerClient>,
    // Cached cluster info (refreshed periodically)
    cached_members: Arc<RwLock<Vec<Member>>>,
    cached_health: Arc<RwLock<Option<ClusterHealthResponse>>>,
    cached_self: Arc<RwLock<Option<SelfMemberResponse>>>,
    // Auto-refresh state
    auto_refresh_config: AutoRefreshConfig,
    running: Arc<AtomicBool>,
}

impl RemoteDataSource {
    /// Create a new [`RemoteDataSource`] with default auto-refresh configuration.
    pub async fn new(configuration: &Configuration) -> anyhow::Result<Self> {
        Self::with_auto_refresh(configuration, AutoRefreshConfig::default()).await
    }

    /// Create with custom auto-refresh configuration
    pub async fn with_auto_refresh(
        configuration: &Configuration,
        auto_refresh_config: AutoRefreshConfig,
    ) -> anyhow::Result<Self> {
        let maintainer_config = build_maintainer_config(configuration);
        let client = Arc::new(MaintainerClient::new(maintainer_config).await?);

        let datasource = Self {
            client,
            cached_members: Arc::new(RwLock::new(Vec::new())),
            cached_health: Arc::new(RwLock::new(None)),
            cached_self: Arc::new(RwLock::new(None)),
            auto_refresh_config,
            running: Arc::new(AtomicBool::new(false)),
        };

        // Pre-fetch cluster info
        datasource.refresh_cluster_cache().await;

        // Start auto-refresh if enabled
        if datasource.auto_refresh_config.enabled {
            datasource.start_auto_refresh();
        }

        Ok(datasource)
    }

    /// Start the auto-refresh background task
    pub fn start_auto_refresh(&self) {
        if self
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            debug!("Auto-refresh already running");
            return;
        }

        info!(
            "Starting remote data source auto-refresh (interval: {:?})",
            self.auto_refresh_config.interval
        );

        let client = self.client.clone();
        let cached_members = self.cached_members.clone();
        let cached_health = self.cached_health.clone();
        let cached_self = self.cached_self.clone();
        let config = self.auto_refresh_config.clone();
        let running = self.running.clone();

        tokio::spawn(async move {
            // Initial delay
            tokio::time::sleep(config.initial_delay).await;

            while running.load(Ordering::SeqCst) {
                debug!("Refreshing remote data source cache");

                // Refresh members
                match client.cluster_members().await {
                    Ok(members) => {
                        if let Ok(mut cache) = cached_members.write() {
                            *cache = members.into_iter().map(convert_member).collect();
                        }
                    }
                    Err(e) => {
                        warn!("Failed to refresh cluster members: {}", e);
                    }
                }

                // Refresh health
                match client.cluster_health().await {
                    Ok(health) => {
                        if let Ok(mut cache) = cached_health.write() {
                            *cache = Some(convert_cluster_health(health));
                        }
                    }
                    Err(e) => {
                        warn!("Failed to refresh cluster health: {}", e);
                    }
                }

                // Refresh self
                match client.cluster_self().await {
                    Ok(self_member) => {
                        if let Ok(mut cache) = cached_self.write() {
                            *cache = Some(convert_self_member(self_member));
                        }
                    }
                    Err(e) => {
                        warn!("Failed to refresh self member: {}", e);
                    }
                }

                // Wait for next refresh
                tokio::time::sleep(config.interval).await;
            }

            info!("Remote data source auto-refresh stopped");
        });
    }

    /// Stop the auto-refresh background task
    pub fn stop_auto_refresh(&self) {
        self.running.store(false, Ordering::SeqCst);
        info!("Stopping remote data source auto-refresh");
    }

    /// Check if auto-refresh is running
    pub fn is_auto_refresh_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Manually trigger a cache refresh
    pub async fn trigger_refresh(&self) {
        self.refresh_cluster_cache().await;
    }

    /// Refresh cached cluster information
    async fn refresh_cluster_cache(&self) {
        // Fetch members
        if let Ok(members) = self.client.cluster_members().await {
            let mut cache = self
                .cached_members
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *cache = members.into_iter().map(convert_member).collect();
        }

        // Fetch health
        if let Ok(health) = self.client.cluster_health().await {
            let mut cache = self
                .cached_health
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *cache = Some(convert_cluster_health(health));
        }

        // Fetch self
        if let Ok(self_member) = self.client.cluster_self().await {
            let mut cache = self.cached_self.write().unwrap_or_else(|e| e.into_inner());
            *cache = Some(convert_self_member(self_member));
        }
    }
}

#[async_trait]
impl ConsoleDataSource for RemoteDataSource {
    // ============== Namespace Operations ==============

    async fn namespace_find_all(&self) -> Vec<Namespace> {
        match self.client.namespace_list().await {
            Ok(namespaces) => namespaces.into_iter().map(convert_namespace).collect(),
            Err(e) => {
                warn!("Failed to fetch namespaces from remote server: {}", e);
                Vec::new()
            }
        }
    }

    async fn namespace_get_by_id(
        &self,
        namespace_id: &str,
        _tenant_id: &str,
    ) -> anyhow::Result<Namespace> {
        Ok(convert_namespace(
            self.client.namespace_get(namespace_id).await?,
        ))
    }

    async fn namespace_create(
        &self,
        namespace_id: &str,
        namespace_name: &str,
        namespace_desc: &str,
    ) -> anyhow::Result<()> {
        self.client
            .namespace_create(namespace_id, namespace_name, namespace_desc)
            .await?;
        Ok(())
    }

    async fn namespace_update(
        &self,
        namespace_id: &str,
        namespace_name: &str,
        namespace_desc: &str,
    ) -> anyhow::Result<bool> {
        self.client
            .namespace_update(namespace_id, namespace_name, namespace_desc)
            .await
    }

    async fn namespace_delete(&self, namespace_id: &str) -> anyhow::Result<bool> {
        self.client.namespace_delete(namespace_id).await
    }

    async fn namespace_check(&self, namespace_id: &str) -> anyhow::Result<bool> {
        self.client.namespace_exists(namespace_id).await
    }

    // ============== Config Operations ==============

    async fn config_find_one(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Option<ConfigDetailInfo>> {
        let data = self
            .client
            .config_get(data_id, group_name, namespace_id)
            .await?;

        Ok(data.map(convert_config_detail_info))
    }

    async fn config_search_page(
        &self,
        page_no: u64,
        page_size: u64,
        namespace_id: &str,
        data_id: &str,
        group_name: &str,
        app_name: &str,
        tags: Vec<String>,
        types: Vec<String>,
        content: &str,
        accurate: bool,
    ) -> anyhow::Result<Page<ConfigBasicInfo>> {
        let tags_str = tags.join(",");
        let types_str = types.join(",");
        let search = if accurate { "accurate" } else { "blur" };

        let page = self
            .client
            .config_search(
                page_no,
                page_size,
                namespace_id,
                data_id,
                group_name,
                app_name,
                &tags_str,
                &types_str,
                content,
                search,
            )
            .await?;
        Ok(convert_page(page, convert_config_basic_info))
    }

    async fn config_create_or_update(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
        content: &str,
        app_name: &str,
        _src_user: &str,
        _src_ip: &str,
        config_tags: &str,
        desc: &str,
        r#use: &str,
        effect: &str,
        r#type: &str,
        schema: &str,
        encrypted_data_key: &str,
    ) -> anyhow::Result<()> {
        self.client
            .config_publish(
                data_id,
                group_name,
                namespace_id,
                content,
                app_name,
                config_tags,
                desc,
                r#use,
                effect,
                r#type,
                schema,
                encrypted_data_key,
            )
            .await?;
        Ok(())
    }

    async fn config_delete(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
        _tag: &str,
        _client_ip: &str,
        _src_user: &str,
        _caas_user: &str,
    ) -> anyhow::Result<()> {
        self.client
            .config_delete(data_id, group_name, namespace_id)
            .await?;
        Ok(())
    }

    async fn config_find_gray_one(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Option<ConfigGrayInfo>> {
        let result = self
            .client
            .config_get_beta(data_id, group_name, namespace_id)
            .await?;
        Ok(result.map(convert_config_gray_info))
    }

    async fn config_create_or_update_gray(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
        content: &str,
        _gray_name: &str,
        _gray_rule: &str,
        src_user: &str,
        _src_ip: &str,
        app_name: &str,
        _encrypted_data_key: &str,
        _cas_md5: Option<&str>,
    ) -> anyhow::Result<()> {
        // Remote mode delegates to MaintainerClient which calls the admin API
        // The admin API builds gray_rule from betaIps on the server side
        self.client
            .config_publish_beta(
                data_id,
                group_name,
                namespace_id,
                content,
                app_name,
                src_user,
                "", // config_tags
                "", // desc
                "", // type
                "", // beta_ips - the admin server reconstructs from gray_rule
            )
            .await?;
        Ok(())
    }

    async fn config_delete_gray(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
        _gray_name: &str,
        _client_ip: &str,
        _src_user: &str,
    ) -> anyhow::Result<()> {
        self.client
            .config_stop_beta(data_id, group_name, namespace_id)
            .await?;
        Ok(())
    }

    async fn config_export(
        &self,
        namespace_id: &str,
        group: Option<&str>,
        data_ids: Option<Vec<String>>,
        app_name: Option<&str>,
    ) -> anyhow::Result<Vec<u8>> {
        let data_ids_str = data_ids.map(|ids| ids.join(","));
        self.client
            .config_export(namespace_id, group, data_ids_str.as_deref(), app_name)
            .await
    }

    async fn config_import(
        &self,
        file_data: Vec<u8>,
        namespace_id: &str,
        policy: SameConfigPolicy,
        _src_user: &str,
        _src_ip: &str,
    ) -> anyhow::Result<ImportResult> {
        let result = self
            .client
            .config_import(file_data, namespace_id, convert_same_config_policy(policy))
            .await?;
        Ok(convert_import_result(result))
    }

    async fn config_batch_delete(
        &self,
        _ids: &[i64],
        _client_ip: &str,
        _src_user: &str,
    ) -> anyhow::Result<()> {
        // Remote mode: not yet supported via client API
        Ok(())
    }

    async fn config_clone(
        &self,
        _sources: &[CloneConfigInfo],
        _src_namespace_id: &str,
        _target_namespace_id: &str,
        _policy: &str,
        _src_user: &str,
        _src_ip: &str,
    ) -> anyhow::Result<ImportResult> {
        // Remote mode: not yet supported via client API
        Ok(ImportResult::default())
    }

    async fn config_listener_list_by_ip(
        &self,
        _ip: &str,
        _all: bool,
        _namespace_id: &str,
    ) -> anyhow::Result<ConfigListenerInfo> {
        Ok(ConfigListenerInfo {
            query_type: ConfigListenerInfo::QUERY_TYPE_IP.to_string(),
            listeners_status: std::collections::HashMap::new(),
        })
    }

    // ============== History Operations ==============

    async fn history_find_by_id(
        &self,
        nid: i64,
    ) -> anyhow::Result<Option<ConfigHistoryDetailInfo>> {
        let result = self.client.history_get(nid, "", "", "").await?;
        Ok(result.map(convert_config_history_detail_info))
    }

    async fn history_search_page(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<ConfigHistoryBasicInfo>> {
        let page = self
            .client
            .history_list(data_id, group_name, namespace_id, page_no, page_size)
            .await?;
        Ok(convert_page(page, convert_config_history_basic_info))
    }

    async fn history_find_configs_by_namespace_id(
        &self,
        namespace_id: &str,
    ) -> anyhow::Result<Vec<ConfigBasicInfo>> {
        let items = self
            .client
            .history_configs_by_namespace(namespace_id)
            .await?;
        Ok(items.into_iter().map(convert_config_basic_info).collect())
    }

    async fn history_find_previous(
        &self,
        _data_id: &str,
        _group_name: &str,
        _namespace_id: &str,
        _id: i64,
    ) -> anyhow::Result<Option<ConfigHistoryDetailInfo>> {
        // Remote mode: not yet supported via client API
        Ok(None)
    }

    // ============== History Operations (Advanced) ==============

    async fn history_search_with_filters(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
        _op_type: Option<&str>,
        _src_user: Option<&str>,
        _start_time: Option<i64>,
        _end_time: Option<i64>,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<ConfigHistoryBasicInfo>> {
        // Remote mode: fall back to basic search (admin API may not support all filters)
        let page = self
            .client
            .history_list(data_id, group_name, namespace_id, page_no, page_size)
            .await?;
        Ok(convert_page(page, convert_config_history_basic_info))
    }

    // ============== Service Operations ==============

    async fn service_list(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        page_no: u64,
        page_size: u64,
        _has_ip_count: bool,
    ) -> anyhow::Result<(i32, Vec<serde_json::Value>)> {
        let page = self
            .client
            .service_list(namespace_id, group_name, service_name, page_no, page_size)
            .await?;

        let count = page.total_count as i32;
        let service_list = page
            .page_items
            .into_iter()
            .filter_map(|item| serde_json::to_value(item).ok())
            .collect();

        Ok((count, service_list))
    }

    async fn service_get(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
    ) -> anyhow::Result<Option<serde_json::Value>> {
        match self
            .client
            .service_get(namespace_id, group_name, service_name)
            .await
        {
            Ok(data) => {
                let value = serde_json::to_value(data)?;
                Ok(Some(value))
            }
            Err(_) => Ok(None),
        }
    }

    async fn service_create(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        protect_threshold: f64,
        metadata: &str,
        selector: &str,
        ephemeral: bool,
    ) -> anyhow::Result<bool> {
        self.client
            .service_create(
                namespace_id,
                group_name,
                service_name,
                protect_threshold,
                metadata,
                selector,
                ephemeral,
            )
            .await?;
        Ok(true)
    }

    async fn service_update(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        protect_threshold: Option<f64>,
        metadata: Option<&str>,
        selector: Option<&str>,
    ) -> anyhow::Result<bool> {
        self.client
            .service_update(
                namespace_id,
                group_name,
                service_name,
                protect_threshold.unwrap_or(0.0),
                metadata.unwrap_or(""),
                selector.unwrap_or(""),
            )
            .await?;
        Ok(true)
    }

    async fn service_delete(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
    ) -> anyhow::Result<bool> {
        self.client
            .service_delete(namespace_id, group_name, service_name)
            .await?;
        Ok(true)
    }

    async fn service_subscriber_list(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<(i32, Vec<String>)> {
        let page = self
            .client
            .service_subscribers(namespace_id, group_name, service_name, page_no, page_size)
            .await?;

        let count = page.total_count as i32;
        let subscribers = page
            .page_items
            .into_iter()
            .map(|s| format!("{}:{}", s.ip, s.port))
            .collect();

        Ok((count, subscribers))
    }

    // ============== Instance Operations ==============

    async fn instance_list(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        cluster_name: &str,
    ) -> anyhow::Result<Vec<Instance>> {
        let instances = self
            .client
            .instance_list(namespace_id, group_name, service_name, cluster_name)
            .await?;

        Ok(instances.into_iter().map(convert_instance).collect())
    }

    async fn instance_update(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        instance: Instance,
    ) -> anyhow::Result<bool> {
        let metadata_str = serde_json::to_string(&instance.metadata).unwrap_or_default();
        self.client
            .instance_update(
                namespace_id,
                group_name,
                service_name,
                &instance.ip,
                instance.port,
                &instance.cluster_name,
                instance.weight,
                instance.enabled,
                &metadata_str,
            )
            .await?;
        Ok(true)
    }

    async fn instance_delete(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        instance: Instance,
    ) -> anyhow::Result<bool> {
        let remote_instance = batata_maintainer_client::model::Instance {
            instance_id: instance.instance_id,
            ip: instance.ip,
            port: instance.port,
            weight: instance.weight,
            healthy: instance.healthy,
            enabled: instance.enabled,
            ephemeral: instance.ephemeral,
            cluster_name: instance.cluster_name,
            service_name: instance.service_name,
            metadata: instance.metadata,
        };
        self.client
            .instance_deregister(namespace_id, group_name, service_name, &remote_instance)
            .await?;
        Ok(true)
    }

    // ============== Config Listener Operations ==============

    async fn config_listener_list(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
    ) -> anyhow::Result<ConfigListenerInfo> {
        let data = self
            .client
            .config_listeners(data_id, group_name, namespace_id)
            .await?;

        Ok(convert_config_listener_info(data))
    }

    // ============== Server State Operations ==============

    async fn server_state(&self) -> HashMap<String, Option<String>> {
        match self.client.server_state().await {
            Ok(state) => state,
            Err(e) => {
                warn!("Failed to fetch server state from remote server: {}", e);
                HashMap::new()
            }
        }
    }

    async fn server_readiness(&self) -> bool {
        // In remote mode, check if we can reach the server
        self.client.server_readiness().await
    }

    // ============== Cluster Operations ==============

    fn cluster_all_members(&self) -> Vec<Member> {
        self.cached_members
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn cluster_healthy_members(&self) -> Vec<Member> {
        self.cached_members
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|m| m.state == "UP")
            .cloned()
            .collect()
    }

    fn cluster_get_health(&self) -> ClusterHealthResponse {
        self.cached_health
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or(ClusterHealthResponse {
                is_healthy: false,
                summary: ClusterHealthSummaryResponse {
                    total: 0,
                    up: 0,
                    down: 0,
                    suspicious: 0,
                    starting: 0,
                    isolation: 0,
                },
                standalone: true,
            })
    }

    fn cluster_get_self(&self) -> SelfMemberResponse {
        self.cached_self
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or(SelfMemberResponse {
                ip: "0.0.0.0".to_string(),
                port: 0,
                address: "not-initialized".to_string(),
                state: "STARTING".to_string(),
                is_standalone: true,
                version: env!("CARGO_PKG_VERSION").to_string(),
            })
    }

    fn cluster_get_member(&self, address: &str) -> Option<Member> {
        self.cached_members
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|m| m.address == address)
            .cloned()
    }

    fn cluster_member_count(&self) -> usize {
        self.cached_members
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    fn cluster_is_standalone(&self) -> bool {
        self.cached_health
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|h| h.standalone)
            .unwrap_or(true)
    }

    fn cluster_refresh_self(&self) {
        // Remote data source uses HTTP API, cache is refreshed periodically via other means
        // This method is a no-op for remote sources as the HTTP client handles connection failover
        // and the cluster cache is refreshed in the constructor and by other operations
    }

    async fn cluster_update_member_state(
        &self,
        _address: &str,
        _state: &str,
    ) -> anyhow::Result<String> {
        // In remote mode, member state updates are not supported directly
        Err(anyhow::anyhow!(
            "Member state update not supported in remote console mode"
        ))
    }

    fn cluster_is_leader(&self) -> bool {
        false
    }

    fn cluster_leader_address(&self) -> Option<String> {
        None
    }

    fn cluster_local_address(&self) -> String {
        self.cluster_get_self().address
    }

    // ============== Service Operations (Cluster) ==============

    async fn service_update_cluster(
        &self,
        _namespace_id: &str,
        _group_name: &str,
        _service_name: &str,
        _cluster_name: &str,
        _health_checker_type: Option<&str>,
        _metadata: Option<HashMap<String, String>>,
        _check_port: Option<i32>,
        _use_instance_port_for_check: Option<bool>,
    ) -> anyhow::Result<bool> {
        // In remote mode, cluster updates would go through the admin API
        Err(anyhow::anyhow!(
            "Service cluster update not supported in remote console mode"
        ))
    }

    // ============== Helper Methods ==============

    fn is_remote(&self) -> bool {
        true
    }

    fn get_cluster_manager(&self) -> Option<Arc<dyn ClusterManager>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use batata_maintainer_client::model as mc;
    use batata_server_common::console::api_model as am;
    use std::collections::HashMap;

    // These tests mirror Nacos' ConfigRemoteHandlerTest / *RemoteHandlerTest:
    // they verify that maintainer (core) responses are mapped 1:1 onto the
    // console data models used by the independent (remote) console deployment.
    // Previously this mapping had zero coverage.

    #[test]
    fn convert_namespace_is_identity() {
        let src = mc::Namespace {
            namespace: "dev".into(),
            namespace_show_name: "Dev NS".into(),
            namespace_desc: "for dev".into(),
            quota: 100,
            config_count: 7,
            type_: 1,
        };
        let dst = convert_namespace(src.clone());
        assert_eq!(dst.namespace, src.namespace);
        assert_eq!(dst.namespace_show_name, src.namespace_show_name);
        assert_eq!(dst.namespace_desc, src.namespace_desc);
        assert_eq!(dst.quota, src.quota);
        assert_eq!(dst.config_count, src.config_count);
        assert_eq!(dst.type_, src.type_);
    }

    #[test]
    fn convert_config_basic_info_is_identity() {
        let src = mc::ConfigBasicInfo {
            id: 42,
            namespace_id: "public".into(),
            group_name: "G".into(),
            data_id: "app.yml".into(),
            md5: "deadbeef".into(),
            r#type: "yaml".into(),
            app_name: "app".into(),
            create_time: 1,
            modify_time: 2,
            desc: "remote desc".into(),
            config_tags: "t1,t2".into(),
        };
        let dst = convert_config_basic_info(src.clone());
        assert_eq!(dst.id, src.id);
        assert_eq!(dst.namespace_id, src.namespace_id);
        assert_eq!(dst.group_name, src.group_name);
        assert_eq!(dst.data_id, src.data_id);
        assert_eq!(dst.md5, src.md5);
        assert_eq!(dst.r#type, src.r#type);
        assert_eq!(dst.app_name, src.app_name);
        assert_eq!(dst.create_time, src.create_time);
        assert_eq!(dst.modify_time, src.modify_time);
        assert_eq!(dst.desc, src.desc);
        assert_eq!(dst.config_tags, src.config_tags);
    }

    #[test]
    fn convert_config_detail_info_is_identity() {
        let src = mc::ConfigDetailInfo {
            config_basic_info: mc::ConfigBasicInfo {
                id: 9,
                data_id: "d".into(),
                desc: "desc".into(),
                config_tags: "tag1,tag2".into(),
                ..Default::default()
            },
            content: "k: v".into(),
            encrypted_data_key: "edk".into(),
            create_user: "u".into(),
            create_ip: "1.2.3.4".into(),
            schema: "s".into(),
        };
        let dst = convert_config_detail_info(src.clone());
        assert_eq!(dst.config_basic_info.id, src.config_basic_info.id);
        assert_eq!(dst.config_basic_info.data_id, src.config_basic_info.data_id);
        assert_eq!(dst.config_basic_info.desc, src.config_basic_info.desc);
        assert_eq!(
            dst.config_basic_info.config_tags,
            src.config_basic_info.config_tags
        );
        assert_eq!(dst.content, src.content);
        assert_eq!(
            dst.encrypted_data_key.as_deref(),
            Some(src.encrypted_data_key.as_str())
        );
        assert_eq!(dst.create_user, src.create_user);
        assert_eq!(dst.create_ip, src.create_ip);
    }

    #[test]
    fn convert_config_gray_info_preserves_nested_detail() {
        let src = mc::ConfigGrayInfo {
            config_detail_info: mc::ConfigDetailInfo {
                config_basic_info: mc::ConfigBasicInfo {
                    desc: "gray desc".into(),
                    config_tags: "gray-tag".into(),
                    ..Default::default()
                },
                content: "gray-content".into(),
                ..Default::default()
            },
            gray_name: "beta".into(),
            gray_rule: "expr".into(),
        };
        let dst = convert_config_gray_info(src.clone());
        assert_eq!(dst.config_detail_info.content, "gray-content");
        assert_eq!(dst.config_detail_info.config_basic_info.desc, "gray desc");
        assert_eq!(
            dst.config_detail_info.config_basic_info.config_tags,
            "gray-tag"
        );
        assert_eq!(dst.gray_name, "beta");
        assert_eq!(dst.gray_rule, "expr");
    }

    #[test]
    fn convert_config_history_basic_info_is_identity() {
        let src = mc::ConfigHistoryBasicInfo {
            config_basic_info: mc::ConfigBasicInfo {
                data_id: "h.yml".into(),
                ..Default::default()
            },
            src_ip: "10.0.0.1".into(),
            src_user: "admin".into(),
            op_type: "I".into(),
            publish_type: "NORMAL".into(),
        };
        let dst = convert_config_history_basic_info(src.clone());
        assert_eq!(dst.config_basic_info.data_id, "h.yml");
        assert_eq!(dst.src_ip, "10.0.0.1");
        assert_eq!(dst.src_user, "admin");
        assert_eq!(dst.op_type, "I");
        assert_eq!(dst.publish_type, "NORMAL");
    }

    #[test]
    fn convert_config_history_detail_info_is_identity() {
        let src = mc::ConfigHistoryDetailInfo {
            config_history_basic_info: mc::ConfigHistoryBasicInfo {
                src_user: "root".into(),
                ..Default::default()
            },
            content: "hist-content".into(),
            encrypted_data_key: "k".into(),
            gray_name: "g".into(),
            ext_info: "{}".into(),
            schema: "v1".into(),
            change_message: Some("fix auth".into()),
        };
        let dst = convert_config_history_detail_info(src.clone());
        assert_eq!(dst.config_history_basic_info.src_user, "root");
        assert_eq!(dst.content, "hist-content");
        assert_eq!(dst.encrypted_data_key, "k");
        assert_eq!(dst.gray_name, "g");
        assert_eq!(dst.ext_info, "{}");
        assert_eq!(dst.schema, "v1");
        assert_eq!(dst.change_message.as_deref(), Some("fix auth"));
    }

    #[test]
    fn convert_member_resets_volatile_fields() {
        // The conversion deliberately does NOT copy `extend_info`/`abilities`
        // from the core member (console only needs the stable identity) and
        // hard-codes `grpc_report_enabled = true`.
        let src = mc::Member {
            ip: "192.168.1.5".into(),
            port: 8848,
            state: "UP".into(),
            extend_info: {
                let mut m = HashMap::new();
                m.insert("version".into(), serde_json::Value::String("3.1.0".into()));
                m
            },
            address: "192.168.1.5:8848".into(),
            abilities: mc::NodeAbilities::default(),
            grpc_report_enabled: false,
            fail_access_cnt: 3,
        };
        let dst = convert_member(src.clone());
        assert_eq!(dst.ip, src.ip);
        assert_eq!(dst.port, src.port);
        assert_eq!(dst.state, src.state);
        assert_eq!(dst.address, src.address);
        assert_eq!(dst.fail_access_cnt, src.fail_access_cnt);
        // Volatile / server-trust fields are normalized by the console mapping.
        assert!(dst.extend_info.is_empty());
        assert!(dst.grpc_report_enabled);
    }

    #[test]
    fn convert_cluster_health_is_identity() {
        let src = mc::ClusterHealthResponse {
            is_healthy: true,
            summary: mc::ClusterHealthSummary {
                total: 5,
                up: 4,
                down: 1,
                suspicious: 0,
                starting: 0,
                isolation: 0,
            },
            standalone: false,
        };
        let dst = convert_cluster_health(src.clone());
        assert_eq!(dst.is_healthy, src.is_healthy);
        assert_eq!(dst.standalone, src.standalone);
        assert_eq!(dst.summary.total, src.summary.total);
        assert_eq!(dst.summary.up, src.summary.up);
        assert_eq!(dst.summary.down, src.summary.down);
        assert_eq!(dst.summary.suspicious, src.summary.suspicious);
        assert_eq!(dst.summary.starting, src.summary.starting);
        assert_eq!(dst.summary.isolation, src.summary.isolation);
    }

    #[test]
    fn convert_self_member_is_identity() {
        let src = mc::SelfMemberResponse {
            ip: "127.0.0.1".into(),
            port: 8848,
            address: "127.0.0.1:8848".into(),
            state: "UP".into(),
            is_standalone: true,
            version: "1.0.0".into(),
        };
        let dst = convert_self_member(src.clone());
        assert_eq!(dst.ip, src.ip);
        assert_eq!(dst.port, src.port);
        assert_eq!(dst.address, src.address);
        assert_eq!(dst.state, src.state);
        assert_eq!(dst.is_standalone, src.is_standalone);
        assert_eq!(dst.version, src.version);
    }

    #[test]
    fn convert_instance_is_identity() {
        let src = mc::Instance {
            instance_id: "i-1".into(),
            ip: "10.0.0.2".into(),
            port: 8080,
            weight: 1.5,
            healthy: true,
            enabled: true,
            ephemeral: false,
            cluster_name: "c1".into(),
            service_name: "svc".into(),
            metadata: {
                let mut m = HashMap::new();
                m.insert("k".into(), "v".into());
                m
            },
        };
        let dst = convert_instance(src.clone());
        assert_eq!(dst.instance_id, src.instance_id);
        assert_eq!(dst.ip, src.ip);
        assert_eq!(dst.port, src.port);
        assert_eq!(dst.weight, src.weight);
        assert_eq!(dst.healthy, src.healthy);
        assert_eq!(dst.enabled, src.enabled);
        assert_eq!(dst.ephemeral, src.ephemeral);
        assert_eq!(dst.cluster_name, src.cluster_name);
        assert_eq!(dst.service_name, src.service_name);
        assert_eq!(dst.metadata, src.metadata);
    }

    #[test]
    fn convert_config_listener_info_is_identity() {
        let mut listeners = HashMap::new();
        listeners.insert("192.168.1.1".into(), "abc".into());
        let src = mc::ConfigListenerInfo {
            query_type: "config".into(),
            listeners_status: listeners.clone(),
        };
        let dst = convert_config_listener_info(src.clone());
        assert_eq!(dst.query_type, src.query_type);
        assert_eq!(dst.listeners_status, listeners);
    }

    #[test]
    fn convert_import_result_maps_fail_items() {
        let src = mc::ImportResult {
            success_count: 5,
            skip_count: 1,
            fail_count: 2,
            fail_data: vec![mc::ImportFailItem {
                data_id: "a.yml".into(),
                group: "G".into(),
                reason: "dup".into(),
            }],
            skip_data: vec![],
        };
        let dst = convert_import_result(src.clone());
        assert_eq!(dst.success_count, 5);
        assert_eq!(dst.skip_count, 1);
        assert_eq!(dst.fail_count, 2);
        assert_eq!(dst.fail_data.len(), 1);
        assert_eq!(dst.fail_data[0].data_id, "a.yml");
        assert_eq!(dst.fail_data[0].group, "G");
        assert_eq!(dst.fail_data[0].reason, "dup");
    }

    #[test]
    fn convert_page_maps_items_and_metadata() {
        let src = mc::Page::<mc::ConfigBasicInfo> {
            total_count: 2,
            page_number: 1,
            pages_available: 1,
            page_items: vec![
                mc::ConfigBasicInfo {
                    id: 1,
                    data_id: "a".into(),
                    ..Default::default()
                },
                mc::ConfigBasicInfo {
                    id: 2,
                    data_id: "b".into(),
                    ..Default::default()
                },
            ],
        };
        let dst: batata_api::model::Page<am::ConfigBasicInfo> =
            convert_page(src.clone(), convert_config_basic_info);
        assert_eq!(dst.total_count, 2);
        assert_eq!(dst.page_number, 1);
        assert_eq!(dst.pages_available, 1);
        assert_eq!(dst.page_items.len(), 2);
        assert_eq!(dst.page_items[0].id, 1);
        assert_eq!(dst.page_items[0].data_id, "a");
        assert_eq!(dst.page_items[1].id, 2);
        assert_eq!(dst.page_items[1].data_id, "b");
    }

    #[test]
    fn convert_same_config_policy_round_trips() {
        assert_eq!(
            convert_same_config_policy(am::SameConfigPolicy::Abort),
            mc::SameConfigPolicy::Abort
        );
        assert_eq!(
            convert_same_config_policy(am::SameConfigPolicy::Skip),
            mc::SameConfigPolicy::Skip
        );
        assert_eq!(
            convert_same_config_policy(am::SameConfigPolicy::Overwrite),
            mc::SameConfigPolicy::Overwrite
        );
    }

    #[test]
    fn auto_refresh_config_defaults() {
        let cfg = AutoRefreshConfig::default();
        assert!(cfg.enabled);
        assert_eq!(cfg.interval, Duration::from_secs(30));
        assert_eq!(cfg.initial_delay, Duration::from_secs(5));
    }
}
