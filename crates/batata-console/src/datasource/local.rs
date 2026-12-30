//! Local data source implementation.
//!
//! Provides direct `PersistenceService` access for console operations in non-remote modes.

use async_trait::async_trait;
use std::sync::Arc;

use batata_common::ClusterManager;
use batata_persistence::PersistenceService;

use batata_api::config::ConfigListenerInfo;
use batata_api::model::Page;
use batata_api::naming::{Instance, NamingServiceProvider, ServiceMetadata};
use batata_config::model::config::ConfigAllInfo;
use batata_config::model::export::NacosExportItem;
use batata_server_common::console::api_model::{
    CloneConfigInfo, ConfigBasicInfo, ConfigDetailInfo, ConfigGrayInfo, ConfigHistoryBasicInfo,
    ConfigHistoryDetailInfo, ImportFailItem, ImportResult, SameConfigPolicy,
};
use batata_server_common::console::datasource::ConsoleDataSource;
use batata_server_common::console::model::{
    ClusterHealthResponse, ClusterHealthSummary as ClusterHealthSummaryResponse, Member, Namespace,
    SelfMemberResponse,
};

use std::collections::{HashMap, HashSet};

use batata_plugin::PluginStateProvider;
use batata_server_common::model::{
    AUTH_ADMIN_REQUEST, AUTH_ENABLED, AUTH_SYSTEM_TYPE, BATATA_VERSION_KEY, COMPAT_VERSION,
    COMPAT_VERSION_KEY, CONFIG_RENTENTION_DAYS_PROPERTY_STATE, Configuration,
    DATASOURCE_PLATFORM_PROPERTY_STATE, DEFAULT_CLUSTER_QUOTA, DEFAULT_GROUP_QUOTA,
    DEFAULT_MAX_AGGR_COUNT, DEFAULT_MAX_AGGR_SIZE, DEFAULT_MAX_SIZE, FUNCTION_MODE_STATE,
    IS_CAPACITY_LIMIT_CHECK, IS_HEALTH_CHECK, IS_MANAGE_CAPACITY, MAX_CONTENT,
    MAX_HEALTH_CHECK_FAIL_COUNT, NOTIFY_CONNECT_TIMEOUT, NOTIFY_SOCKET_TIMEOUT,
    PLUGIN_DATASOURCE_LOG_STATE, SERVER_PORT_STATE, STARTUP_MODE_STATE,
};

/// Build the wire `Page` used by console data-source methods.
///
/// The persistence page already carries upstream's computed `pagesAvailable`.
/// `Page::new` must receive the requested page size, not that page count.
fn console_page_from_storage<T, U>(result: batata_common::model::Page<T>, page_size: u64) -> Page<U>
where
    T: Into<U>,
{
    Page::new(
        result.total_count,
        result.page_number,
        page_size,
        result.page_items.into_iter().map(Into::into).collect(),
    )
}

/// Filter configs fetched by numeric ID for `GET .../export2`.
fn filter_export_by_ids(
    configs: Vec<batata_persistence::ConfigStorageData>,
    namespace_id: &str,
    group: Option<&str>,
    app_name: Option<&str>,
) -> Vec<ConfigAllInfo> {
    configs
        .into_iter()
        .filter(|cfg| {
            cfg.tenant == namespace_id
                && group.is_none_or(|g| g.is_empty() || cfg.group == g)
                && app_name.is_none_or(|a| a.is_empty() || cfg.app_name == a)
        })
        .map(ConfigAllInfo::from)
        .collect()
}

/// Convert a stored gray config into the console DTO.
///
/// Upstream detail DTOs inherit `desc`/`configTags` from `ConfigBasicInfo`;
/// embedded gray records do not store either value yet, so both stay empty.
fn gray_detail_from_storage(gray: batata_persistence::ConfigGrayStorageData) -> ConfigGrayInfo {
    let id = gray.stable_id();
    ConfigGrayInfo {
        config_detail_info: ConfigDetailInfo {
            config_basic_info: ConfigBasicInfo {
                id,
                namespace_id: gray.tenant,
                group_name: gray.group,
                data_id: gray.data_id,
                md5: gray.md5,
                r#type: String::new(),
                app_name: gray.app_name,
                // Upstream gray row mapper leaves createTime 0 and createIp null.
                create_time: 0,
                modify_time: gray.modified_time,
                desc: String::new(),
                config_tags: String::new(),
            },
            content: gray.content,
            // Upstream `config_info_gray.encrypted_data_key` defaults to NULL.
            encrypted_data_key: (!gray.encrypted_data_key.is_empty())
                .then_some(gray.encrypted_data_key),
            create_user: gray.src_user,
            create_ip: String::new(),
            schema: String::new(),
        },
        gray_name: gray.gray_name,
        gray_rule: gray.gray_rule,
    }
}

/// Local data source — direct PersistenceService access
///
/// Used in all non-remote modes (external DB, standalone embedded, distributed embedded).
/// Accesses storage through the PersistenceService trait abstraction.
pub struct LocalDataSource {
    persistence: Arc<dyn PersistenceService>,
    cluster_manager: Arc<dyn ClusterManager>,
    _config_subscriber_manager: Arc<dyn batata_common::ConfigSubscriptionService>,
    configuration: Configuration,
    naming_service: Option<Arc<dyn NamingServiceProvider>>,
    plugin_state_providers: Vec<Arc<dyn PluginStateProvider>>,
}

impl LocalDataSource {
    /// Create a new [`LocalDataSource`] from the required services and configuration.
    pub fn new(
        persistence: Arc<dyn PersistenceService>,
        cluster_manager: Arc<dyn ClusterManager>,
        config_subscriber_manager: Arc<dyn batata_common::ConfigSubscriptionService>,
        configuration: Configuration,
        naming_service: Option<Arc<dyn NamingServiceProvider>>,
        plugin_state_providers: Vec<Arc<dyn PluginStateProvider>>,
    ) -> Self {
        Self {
            persistence,
            cluster_manager,
            _config_subscriber_manager: config_subscriber_manager,
            configuration,
            naming_service,
            plugin_state_providers,
        }
    }
}

#[async_trait]
impl ConsoleDataSource for LocalDataSource {
    // ============== Namespace Operations ==============

    async fn namespace_find_all(&self) -> Vec<Namespace> {
        match self.persistence.namespace_find_all().await {
            Ok(infos) => infos.into_iter().map(Namespace::from).collect(),
            Err(e) => {
                tracing::error!("Failed to find all namespaces: {}", e);
                Vec::new()
            }
        }
    }

    async fn namespace_get_by_id(
        &self,
        namespace_id: &str,
        _tenant_id: &str,
    ) -> anyhow::Result<Namespace> {
        match self.persistence.namespace_get_by_id(namespace_id).await? {
            Some(info) => Ok(Namespace::from(info)),
            None => Err(anyhow::anyhow!("Namespace not found: {}", namespace_id)),
        }
    }

    async fn namespace_create(
        &self,
        namespace_id: &str,
        namespace_name: &str,
        namespace_desc: &str,
    ) -> anyhow::Result<()> {
        self.persistence
            .namespace_create(namespace_id, namespace_name, namespace_desc)
            .await
    }

    async fn namespace_update(
        &self,
        namespace_id: &str,
        namespace_name: &str,
        namespace_desc: &str,
    ) -> anyhow::Result<bool> {
        self.persistence
            .namespace_update(namespace_id, namespace_name, namespace_desc)
            .await
    }

    async fn namespace_delete(&self, namespace_id: &str) -> anyhow::Result<bool> {
        self.persistence.namespace_delete(namespace_id).await
    }

    async fn namespace_check(&self, namespace_id: &str) -> anyhow::Result<bool> {
        self.persistence.namespace_check(namespace_id).await
    }

    // ============== Config Operations ==============

    async fn config_find_one(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Option<ConfigDetailInfo>> {
        let storage = self
            .persistence
            .config_find_one(data_id, group_name, namespace_id)
            .await?;
        Ok(storage.map(ConfigDetailInfo::from))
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
        let result = self
            .persistence
            .config_search_page(
                page_no,
                page_size,
                namespace_id,
                data_id,
                group_name,
                app_name,
                tags,
                types,
                content,
                accurate,
            )
            .await?;

        Ok(console_page_from_storage(result, page_size))
    }

    async fn config_create_or_update(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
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
    ) -> anyhow::Result<()> {
        self.persistence
            .config_create_or_update(
                data_id,
                group_name,
                namespace_id,
                content,
                app_name,
                src_user,
                src_ip,
                config_tags,
                desc,
                r#use,
                effect,
                r#type,
                schema,
                encrypted_data_key,
                None,
            )
            .await?;
        Ok(())
    }

    async fn config_delete(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
        tag: &str,
        client_ip: &str,
        src_user: &str,
        _caas_user: &str,
    ) -> anyhow::Result<()> {
        self.persistence
            .config_delete(data_id, group_name, namespace_id, tag, client_ip, src_user)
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
            .persistence
            .config_find_gray_one(data_id, group_name, namespace_id)
            .await?;
        Ok(result.map(gray_detail_from_storage))
    }

    async fn config_create_or_update_gray(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
        content: &str,
        gray_name: &str,
        gray_rule: &str,
        src_user: &str,
        src_ip: &str,
        app_name: &str,
        encrypted_data_key: &str,
        cas_md5: Option<&str>,
    ) -> anyhow::Result<()> {
        self.persistence
            .config_create_or_update_gray(
                data_id,
                group_name,
                namespace_id,
                content,
                gray_name,
                gray_rule,
                src_user,
                src_ip,
                app_name,
                encrypted_data_key,
                cas_md5,
            )
            .await?;
        Ok(())
    }

    async fn config_delete_gray(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
        gray_name: &str,
        client_ip: &str,
        src_user: &str,
    ) -> anyhow::Result<()> {
        self.persistence
            .config_delete_gray(
                data_id,
                group_name,
                namespace_id,
                gray_name,
                client_ip,
                src_user,
            )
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
        let configs = self
            .persistence
            .config_find_for_export(namespace_id, group, data_ids, app_name)
            .await?;

        if configs.is_empty() {
            return Err(anyhow::anyhow!("No configurations found to export"));
        }

        let all_infos: Vec<ConfigAllInfo> = configs.into_iter().map(ConfigAllInfo::from).collect();
        batata_config::service::export::create_nacos_export_zip(all_infos)
    }

    async fn config_export_by_ids(
        &self,
        ids: &[i64],
        namespace_id: &str,
        group: Option<&str>,
        app_name: Option<&str>,
    ) -> anyhow::Result<Vec<u8>> {
        if ids.is_empty() {
            return Err(anyhow::anyhow!("No config IDs provided to export"));
        }
        let configs = self.persistence.config_find_by_ids(ids).await?;
        let filtered = filter_export_by_ids(configs, namespace_id, group, app_name);
        if filtered.is_empty() {
            return Err(anyhow::anyhow!("No configurations found to export"));
        }
        batata_config::service::export::create_nacos_export_zip(filtered)
    }

    async fn config_import(
        &self,
        file_data: Vec<u8>,
        namespace_id: &str,
        policy: SameConfigPolicy,
        src_user: &str,
        src_ip: &str,
    ) -> anyhow::Result<ImportResult> {
        let items = batata_config::service::import::parse_nacos_import_zip(&file_data)?;

        if items.is_empty() {
            return Err(anyhow::anyhow!("No configurations found in ZIP file"));
        }

        self.import_configs_via_persistence(items, namespace_id, policy, src_user, src_ip)
            .await
    }

    async fn config_batch_delete(
        &self,
        ids: &[i64],
        client_ip: &str,
        src_user: &str,
    ) -> anyhow::Result<()> {
        self.persistence
            .config_batch_delete(ids, client_ip, src_user)
            .await?;
        Ok(())
    }

    async fn config_clone(
        &self,
        sources: &[CloneConfigInfo],
        src_namespace_id: &str,
        target_namespace_id: &str,
        policy: &str,
        src_user: &str,
        src_ip: &str,
    ) -> anyhow::Result<ImportResult> {
        let policy = policy
            .parse::<SameConfigPolicy>()
            .unwrap_or(SameConfigPolicy::Abort);
        let mut result = ImportResult::default();

        // SQL backends resolve configs by integer id. The embedded backend
        // returns `id: 0` on reads and an empty list from `config_find_by_ids`,
        // so those configs must be resolved by their natural key instead.
        let ids: Vec<i64> = sources
            .iter()
            .map(|s| s.cfg_id)
            .filter(|id| *id > 0)
            .collect();
        let by_ids = if ids.is_empty() {
            Vec::new()
        } else {
            self.persistence.config_find_by_ids(&ids).await?
        };

        for bean in sources {
            let source = match by_ids.iter().find(|c| c.id == bean.cfg_id).cloned() {
                Some(config) => Some(config),
                None if !bean.data_id.is_empty() => {
                    self.persistence
                        .config_find_one(&bean.data_id, &bean.group, src_namespace_id)
                        .await?
                }
                None => None,
            };
            let Some(config) = source else {
                result.fail_count += 1;
                result.fail_data.push(ImportFailItem {
                    data_id: bean.data_id.clone(),
                    group: bean.group.clone(),
                    reason: "Source config not found".to_string(),
                });
                continue;
            };

            // Upstream `ConfigCloneService` honours ABORT/SKIP/OVERWRITE.
            let existing = self
                .persistence
                .config_find_one(&config.data_id, &config.group, target_namespace_id)
                .await?;
            if existing.is_some() {
                match policy {
                    SameConfigPolicy::Abort => {
                        result.fail_data.push(ImportFailItem {
                            data_id: config.data_id.clone(),
                            group: config.group.clone(),
                            reason: "Config already exists".to_string(),
                        });
                        return Ok(result);
                    }
                    SameConfigPolicy::Skip => {
                        result.skip_count += 1;
                        continue;
                    }
                    SameConfigPolicy::Overwrite => {}
                }
            }

            match self
                .persistence
                .config_create_or_update(
                    &config.data_id,
                    &config.group,
                    target_namespace_id,
                    &config.content,
                    &config.app_name,
                    src_user,
                    src_ip,
                    &config.config_tags,
                    &config.desc,
                    &config.r#use,
                    &config.effect,
                    &config.config_type,
                    &config.schema,
                    &config.encrypted_data_key,
                    None,
                )
                .await
            {
                Ok(_) => result.success_count += 1,
                Err(e) => {
                    result.fail_count += 1;
                    result.fail_data.push(ImportFailItem {
                        data_id: config.data_id.clone(),
                        group: config.group.clone(),
                        reason: e.to_string(),
                    });
                }
            }
        }
        Ok(result)
    }

    async fn config_listener_list_by_ip(
        &self,
        _ip: &str,
        _all: bool,
        _namespace_id: &str,
    ) -> anyhow::Result<ConfigListenerInfo> {
        Ok(ConfigListenerInfo {
            query_type: ConfigListenerInfo::QUERY_TYPE_IP.to_string(),
            listeners_status: HashMap::new(),
        })
    }

    // ============== History Operations ==============

    async fn history_find_by_id(
        &self,
        nid: i64,
    ) -> anyhow::Result<Option<ConfigHistoryDetailInfo>> {
        let result = self.persistence.config_history_find_by_id(nid).await?;
        Ok(result.map(ConfigHistoryDetailInfo::from))
    }

    async fn history_search_page(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<ConfigHistoryBasicInfo>> {
        let result = self
            .persistence
            .config_history_search_page(data_id, group_name, namespace_id, page_no, page_size)
            .await?;

        Ok(console_page_from_storage(result, page_size))
    }

    async fn history_find_configs_by_namespace_id(
        &self,
        namespace_id: &str,
    ) -> anyhow::Result<Vec<ConfigBasicInfo>> {
        let configs = self
            .persistence
            .config_find_by_namespace(namespace_id)
            .await?;
        Ok(configs.into_iter().map(ConfigBasicInfo::from).collect())
    }

    async fn history_find_previous(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
        id: i64,
    ) -> anyhow::Result<Option<ConfigHistoryDetailInfo>> {
        let result = self
            .persistence
            .config_history_get_previous(data_id, group_name, namespace_id, id)
            .await?;
        Ok(result.map(ConfigHistoryDetailInfo::from))
    }

    // ============== History Operations (Advanced) ==============

    async fn history_search_with_filters(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
        op_type: Option<&str>,
        src_user: Option<&str>,
        start_time: Option<i64>,
        end_time: Option<i64>,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<ConfigHistoryBasicInfo>> {
        let result = self
            .persistence
            .config_history_search_with_filters(
                data_id,
                group_name,
                namespace_id,
                op_type,
                src_user,
                start_time,
                end_time,
                page_no,
                page_size,
            )
            .await?;

        Ok(console_page_from_storage(result, page_size))
    }

    // ============== Service Operations ==============

    async fn service_list(
        &self,
        namespace_id: &str,
        group_name: &str,
        _service_name: &str,
        page_no: u64,
        page_size: u64,
        _has_ip_count: bool,
    ) -> anyhow::Result<(i32, Vec<serde_json::Value>)> {
        let naming = self
            .naming_service
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("NamingService not available"))?;

        let (total_count, service_names) =
            naming.list_services(namespace_id, group_name, page_no as i32, page_size as i32);

        let service_list: Vec<serde_json::Value> = service_names
            .iter()
            .map(|name| {
                // Zero-copy snapshot — we only need counts and cluster names.
                let instances =
                    naming.get_instances_snapshot(namespace_id, group_name, name, "", false);
                let clusters: HashSet<_> =
                    instances.iter().map(|i| i.cluster_name.clone()).collect();
                let healthy_count = instances.iter().filter(|i| i.healthy && i.enabled).count();
                let metadata_opt = naming.get_service_metadata(namespace_id, group_name, name);
                let (protect_threshold, metadata, selector) = if let Some(meta) = metadata_opt {
                    let sel = if meta.selector_type != "none" && !meta.selector_type.is_empty() {
                        serde_json::json!({
                            "type": meta.selector_type,
                            "expression": meta.selector_expression,
                        })
                    } else {
                        serde_json::Value::Null
                    };
                    (
                        meta.protect_threshold,
                        if meta.metadata.is_empty() {
                            serde_json::Value::Null
                        } else {
                            serde_json::to_value(&meta.metadata).unwrap_or_default()
                        },
                        sel,
                    )
                } else {
                    (0.0, serde_json::Value::Null, serde_json::Value::Null)
                };

                serde_json::json!({
                    "name": name,
                    "groupName": group_name,
                    "clusterCount": clusters.len(),
                    "ipCount": instances.len(),
                    "healthyInstanceCount": healthy_count,
                    // Upstream `ServiceView.triggerFlag` is a String (usually
                    // empty), not a boolean — keep the wire shape identical so
                    // String-typed clients can decode it.
                    "triggerFlag": "",
                    "protectThreshold": protect_threshold,
                    "metadata": metadata,
                    "selector": selector,
                })
            })
            .collect();

        Ok((total_count, service_list))
    }

    async fn service_get(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
    ) -> anyhow::Result<Option<serde_json::Value>> {
        let naming = self
            .naming_service
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("NamingService not available"))?;

        if !naming.service_exists(namespace_id, group_name, service_name) {
            return Ok(None);
        }

        let metadata_opt = naming.get_service_metadata(namespace_id, group_name, service_name);

        let (protect_threshold, metadata, selector, ephemeral) = if let Some(meta) = &metadata_opt {
            let sel = if meta.selector_type != "none" && !meta.selector_type.is_empty() {
                serde_json::json!({
                    "type": meta.selector_type,
                    "expression": meta.selector_expression,
                })
            } else {
                serde_json::Value::Null
            };
            (
                meta.protect_threshold,
                if meta.metadata.is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::to_value(&meta.metadata).unwrap_or_default()
                },
                sel,
                Some(meta.ephemeral),
            )
        } else {
            (0.0, serde_json::Value::Null, serde_json::Value::Null, None)
        };

        // Build clusterMap from real cluster configs — matches Nacos ServiceDetailInfo format
        let cluster_configs =
            naming.get_all_cluster_configs(namespace_id, group_name, service_name);
        let cluster_config_map: HashMap<&str, _> = cluster_configs
            .iter()
            .map(|c| (c.name.as_str(), c))
            .collect();

        // Collect cluster names from service storage (zero-copy snapshot).
        let instances =
            naming.get_instances_snapshot(namespace_id, group_name, service_name, "", false);
        let mut all_cluster_names: HashSet<String> =
            instances.iter().map(|i| i.cluster_name.clone()).collect();
        for cfg in &cluster_configs {
            all_cluster_names.insert(cfg.name.clone());
        }

        let mut cluster_map = serde_json::Map::new();
        for cluster_name in &all_cluster_names {
            let config = cluster_config_map.get(cluster_name.as_str());
            cluster_map.insert(
                cluster_name.clone(),
                serde_json::json!({
                    "clusterName": cluster_name,
                    "healthChecker": {
                        "type": config.map(|c| c.health_check_type.as_str()).unwrap_or("TCP"),
                    },
                    "healthyCheckPort": config.map(|c| c.check_port).unwrap_or(80),
                    "useInstancePortForCheck": config.map(|c| c.use_instance_port).unwrap_or(true),
                    "metadata": config.map(|c| &c.metadata).cloned().unwrap_or_default(),
                }),
            );
        }

        Ok(Some(serde_json::json!({
            "namespaceId": namespace_id,
            "serviceName": service_name,
            "groupName": group_name,
            "clusterMap": cluster_map,
            "metadata": metadata,
            "protectThreshold": protect_threshold,
            "selector": selector,
            "ephemeral": ephemeral,
        })))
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
        let naming = self
            .naming_service
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("NamingService not available"))?;

        if naming.service_exists(namespace_id, group_name, service_name) {
            return Err(anyhow::anyhow!("service {} already exists", service_name));
        }

        let metadata_map: HashMap<String, String> =
            serde_json::from_str(metadata).unwrap_or_default();

        let (selector_type, selector_expression) = if !selector.is_empty() {
            let selector_obj: serde_json::Value =
                serde_json::from_str(selector).unwrap_or_default();
            (
                selector_obj["type"].as_str().unwrap_or("none").to_string(),
                selector_obj["expression"]
                    .as_str()
                    .unwrap_or("")
                    .to_string(),
            )
        } else {
            ("none".to_string(), String::new())
        };

        let service_metadata = ServiceMetadata {
            protect_threshold,
            metadata: metadata_map,
            selector_type,
            selector_expression,
            ephemeral,
            ..Default::default()
        };

        naming.set_service_metadata(namespace_id, group_name, service_name, service_metadata);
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
        let naming = self
            .naming_service
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("NamingService not available"))?;

        if !naming.service_exists(namespace_id, group_name, service_name) {
            return Err(anyhow::anyhow!("service {} not found", service_name));
        }

        if let Some(threshold) = protect_threshold {
            naming.update_service_protect_threshold(
                namespace_id,
                group_name,
                service_name,
                threshold,
            );
        }

        if let Some(metadata_str) = metadata
            && let Ok(metadata_map) = serde_json::from_str::<HashMap<String, String>>(metadata_str)
        {
            naming.update_service_metadata_map(
                namespace_id,
                group_name,
                service_name,
                metadata_map,
            );
        }

        if let Some(selector_str) = selector {
            let selector_obj: serde_json::Value =
                serde_json::from_str(selector_str).unwrap_or_default();
            let selector_type = selector_obj["type"].as_str().unwrap_or("none");
            let selector_expression = selector_obj["expression"].as_str().unwrap_or("");
            naming.update_service_selector(
                namespace_id,
                group_name,
                service_name,
                selector_type,
                selector_expression,
            );
        }

        Ok(true)
    }

    async fn service_delete(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
    ) -> anyhow::Result<bool> {
        let naming = self
            .naming_service
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("NamingService not available"))?;

        if !naming.service_exists(namespace_id, group_name, service_name) {
            return Err(anyhow::anyhow!("service {} not found", service_name));
        }

        // Zero-copy snapshot — empty-check only.
        let instances =
            naming.get_instances_snapshot(namespace_id, group_name, service_name, "", false);
        if !instances.is_empty() {
            return Err(anyhow::anyhow!(
                "service {} has {} instances, cannot delete",
                service_name,
                instances.len()
            ));
        }

        naming.delete_service_metadata(namespace_id, group_name, service_name);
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
        let naming = self
            .naming_service
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("NamingService not available"))?;

        let all_subscribers = naming.get_subscribers(namespace_id, group_name, service_name);
        let total = all_subscribers.len() as i32;

        let start = ((page_no.saturating_sub(1)) * page_size) as usize;
        let subscribers: Vec<String> = all_subscribers
            .into_iter()
            .skip(start)
            .take(page_size as usize)
            .collect();

        Ok((total, subscribers))
    }

    // ============== Instance Operations ==============

    async fn instance_list(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        cluster_name: &str,
    ) -> anyhow::Result<Vec<Instance>> {
        let naming = self
            .naming_service
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("NamingService not available"))?;

        Ok(naming.get_instances(namespace_id, group_name, service_name, cluster_name, false))
    }

    async fn instance_update(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        instance: Instance,
    ) -> anyhow::Result<bool> {
        let naming = self
            .naming_service
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("NamingService not available"))?;

        naming.register_instance(namespace_id, group_name, service_name, instance);
        Ok(true)
    }

    async fn instance_delete(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        instance: Instance,
    ) -> anyhow::Result<bool> {
        let naming = self
            .naming_service
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("NamingService not available"))?;

        naming.deregister_instance(namespace_id, group_name, service_name, &instance);
        Ok(true)
    }

    // ============== Config Listener Operations ==============

    async fn config_listener_list(
        &self,
        _data_id: &str,
        _group_name: &str,
        _namespace_id: &str,
    ) -> anyhow::Result<ConfigListenerInfo> {
        Ok(ConfigListenerInfo {
            query_type: ConfigListenerInfo::QUERY_TYPE_CONFIG.to_string(),
            listeners_status: HashMap::new(),
        })
    }

    // ============== Server State Operations ==============

    async fn server_state(&self) -> HashMap<String, Option<String>> {
        let cfg = &self.configuration;
        let mut state_map = HashMap::with_capacity(30);

        // Stable UI contract: both plugin flags are always present as strings,
        // even when a disabled plugin never registers a state provider. The
        // console frontend uses these keys to decide whether the Consul/Apollo
        // provider entries are shown, so an absent key must not be a third
        // state. Read the raw effective configuration, the same source the
        // plugins and the console gateway use for their own opt-in checks.
        state_map.insert(
            "consul_enabled".to_string(),
            Some(cfg.plugin_enabled("consul").to_string()),
        );
        state_map.insert(
            "apollo_enabled".to_string(),
            Some(cfg.plugin_enabled("apollo").to_string()),
        );

        state_map.extend(
            Self::ai_and_copilot_state()
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.map(str::to_string))),
        );

        // Console server port
        state_map.insert(
            SERVER_PORT_STATE.to_string(),
            Some(format!("{}", cfg.console_server_port())),
        );

        // Config module state
        state_map.insert(
            DATASOURCE_PLATFORM_PROPERTY_STATE.to_string(),
            Some(cfg.datasource_platform()),
        );
        state_map.insert(
            PLUGIN_DATASOURCE_LOG_STATE.to_string(),
            Some(format!("{}", cfg.plugin_datasource_log())),
        );
        state_map.insert(
            NOTIFY_CONNECT_TIMEOUT.to_string(),
            Some(format!("{}", cfg.notify_connect_timeout())),
        );
        state_map.insert(
            NOTIFY_SOCKET_TIMEOUT.to_string(),
            Some(format!("{}", cfg.notify_socket_timeout())),
        );
        state_map.insert(
            IS_HEALTH_CHECK.to_string(),
            Some(format!("{}", cfg.is_health_check())),
        );
        state_map.insert(
            MAX_HEALTH_CHECK_FAIL_COUNT.to_string(),
            Some(format!("{}", cfg.max_health_check_fail_count())),
        );
        state_map.insert(
            MAX_CONTENT.to_string(),
            Some(format!("{}", cfg.max_content())),
        );
        state_map.insert(
            IS_MANAGE_CAPACITY.to_string(),
            Some(format!("{}", cfg.is_manage_capacity())),
        );
        state_map.insert(
            IS_CAPACITY_LIMIT_CHECK.to_string(),
            Some(format!("{}", cfg.is_capacity_limit_check())),
        );
        state_map.insert(
            DEFAULT_CLUSTER_QUOTA.to_string(),
            Some(format!("{}", cfg.default_cluster_quota())),
        );
        state_map.insert(
            DEFAULT_GROUP_QUOTA.to_string(),
            Some(format!("{}", cfg.default_group_quota())),
        );
        state_map.insert(
            DEFAULT_MAX_SIZE.to_string(),
            Some(format!("{}", cfg.default_max_size())),
        );
        state_map.insert(
            DEFAULT_MAX_AGGR_COUNT.to_string(),
            Some(format!("{}", cfg.default_max_aggr_count())),
        );
        state_map.insert(
            DEFAULT_MAX_AGGR_SIZE.to_string(),
            Some(format!("{}", cfg.default_max_aggr_size())),
        );
        state_map.insert(
            CONFIG_RENTENTION_DAYS_PROPERTY_STATE.to_string(),
            Some(format!("{}", cfg.config_rentention_days())),
        );

        // Auth module state — use PersistenceService directly
        let auth_enabled = cfg.auth_enabled();
        let global_admin = self
            .persistence
            .role_has_global_admin()
            .await
            .unwrap_or_else(|e| {
                tracing::error!("Failed to check global admin role: {}", e);
                false
            });
        state_map.insert(AUTH_ENABLED.to_string(), Some(format!("{}", auth_enabled)));
        state_map.insert(AUTH_SYSTEM_TYPE.to_string(), Some(cfg.auth_system_type()));
        state_map.insert(
            AUTH_ADMIN_REQUEST.to_string(),
            Some(format!("{}", auth_enabled && !global_admin)),
        );

        // Env module state
        state_map.insert(STARTUP_MODE_STATE.to_string(), Some(cfg.startup_mode()));
        state_map.insert(FUNCTION_MODE_STATE.to_string(), cfg.function_mode());
        state_map.insert(COMPAT_VERSION.to_string(), Some(cfg.version()));
        state_map.insert(COMPAT_VERSION_KEY.to_string(), Some(cfg.compat_version()));
        state_map.insert(BATATA_VERSION_KEY.to_string(), Some(cfg.batata_version()));

        // Console module state
        state_map.insert(
            "console_ui_enabled".to_string(),
            Some(format!("{}", cfg.console_ui_enabled())),
        );
        state_map.insert(
            "login_page_enabled".to_string(),
            Some(format!("{}", cfg.auth_console_enabled())),
        );

        // Plugin module state (dynamically collected from providers)
        for provider in &self.plugin_state_providers {
            state_map.extend(provider.plugin_state());
        }
        state_map
    }

    async fn server_readiness(&self) -> bool {
        self.persistence.health_check().await.is_ok()
    }

    // ============== Cluster Operations ==============

    fn cluster_all_members(&self) -> Vec<Member> {
        self.cluster_manager
            .all_members_extended()
            .into_iter()
            .map(Member::from)
            .collect()
    }

    fn cluster_healthy_members(&self) -> Vec<Member> {
        self.cluster_manager
            .healthy_members_extended()
            .into_iter()
            .map(Member::from)
            .collect()
    }

    fn cluster_get_health(&self) -> ClusterHealthResponse {
        let summary = self.cluster_manager.health_summary();
        let healthy = self.cluster_manager.is_cluster_healthy();
        let standalone_mode = self.cluster_manager.is_standalone();

        ClusterHealthResponse {
            is_healthy: healthy,
            summary: ClusterHealthSummaryResponse::from(summary),
            standalone: standalone_mode,
        }
    }

    fn cluster_get_self(&self) -> SelfMemberResponse {
        let self_member = self.cluster_manager.get_self_member();
        let version = self_member
            .extend_info
            .get("version")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_default();

        SelfMemberResponse {
            ip: self_member.ip.clone(),
            port: self_member.port,
            address: self_member.address.clone(),
            state: self_member.state.to_string(),
            is_standalone: self.cluster_manager.is_standalone(),
            version,
        }
    }

    fn cluster_get_member(&self, address: &str) -> Option<Member> {
        self.cluster_manager.get_member(address).map(Member::from)
    }

    fn cluster_member_count(&self) -> usize {
        self.cluster_manager.member_count()
    }

    fn cluster_is_standalone(&self) -> bool {
        self.cluster_manager.is_standalone()
    }

    fn cluster_refresh_self(&self) {
        self.cluster_manager.refresh_self();
    }

    async fn cluster_update_member_state(
        &self,
        address: &str,
        state: &str,
    ) -> anyhow::Result<String> {
        self.cluster_manager
            .update_member_state(address, state)
            .map_err(|e| anyhow::anyhow!(e))
    }

    fn cluster_is_leader(&self) -> bool {
        self.cluster_manager.is_leader()
    }

    fn cluster_leader_address(&self) -> Option<String> {
        self.cluster_manager.leader_address()
    }

    fn cluster_local_address(&self) -> String {
        self.cluster_manager.local_address().to_string()
    }

    // ============== Service Operations (Cluster) ==============

    async fn service_update_cluster(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        cluster_name: &str,
        health_checker_type: Option<&str>,
        metadata: Option<HashMap<String, String>>,
        check_port: Option<i32>,
        use_instance_port_for_check: Option<bool>,
    ) -> anyhow::Result<bool> {
        let naming = self
            .naming_service
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("NamingService not available"))?;

        if let Some(checker_type) = health_checker_type {
            // Upstream `UpdateClusterForm` forwards both `checkPort` and
            // `useInstancePort4Check`; default to the Nacos values (80 / true)
            // when the console client omits them.
            naming.update_cluster_health_check(
                namespace_id,
                group_name,
                service_name,
                cluster_name,
                checker_type,
                check_port.unwrap_or(80),
                use_instance_port_for_check.unwrap_or(true),
            );
        }

        if let Some(meta) = metadata {
            naming.update_cluster_metadata(
                namespace_id,
                group_name,
                service_name,
                cluster_name,
                meta,
            );
        }

        Ok(true)
    }

    // ============== Helper Methods ==============

    fn is_remote(&self) -> bool {
        false
    }

    fn get_cluster_manager(&self) -> Option<Arc<dyn ClusterManager>> {
        Some(self.cluster_manager.clone())
    }
}

// Private helper methods
impl LocalDataSource {
    /// Upstream GA `server/state` flags consumed by console-ui-next to gate AI
    /// and Copilot navigation. Batata always mounts both scopes.
    fn ai_and_copilot_state() -> [(&'static str, Option<&'static str>); 2] {
        [
            ("ai_enabled", Some("true")),
            ("copilot_enabled", Some("true")),
        ]
    }

    /// Import configs via PersistenceService
    async fn import_configs_via_persistence(
        &self,
        items: Vec<NacosExportItem>,
        namespace_id: &str,
        policy: SameConfigPolicy,
        src_user: &str,
        src_ip: &str,
    ) -> anyhow::Result<ImportResult> {
        let mut result = ImportResult::default();

        for item in items {
            let data_id = &item.metadata.data_id;
            let group = &item.metadata.group;
            let content = &item.content;
            let app_name = &item.metadata.app_name;
            let config_type = &item.metadata.content_type;
            let desc = &item.metadata.desc;
            let config_tags = &item.metadata.config_tags;
            let encrypted_data_key = &item.metadata.encrypted_data_key;

            // Check if config already exists
            let existing = self
                .persistence
                .config_find_one(data_id, group, namespace_id)
                .await?;

            if existing.is_some() {
                match policy {
                    SameConfigPolicy::Abort => {
                        result.fail_data.push(ImportFailItem {
                            data_id: data_id.clone(),
                            group: group.clone(),
                            reason: "Config already exists".to_string(),
                        });
                        return Ok(result);
                    }
                    SameConfigPolicy::Skip => {
                        result.skip_count += 1;
                        continue;
                    }
                    SameConfigPolicy::Overwrite => {
                        // Fall through to create_or_update
                    }
                }
            }

            match self
                .persistence
                .config_create_or_update(
                    data_id,
                    group,
                    namespace_id,
                    content,
                    app_name,
                    src_user,
                    src_ip,
                    config_tags,
                    desc,
                    "",
                    "",
                    config_type,
                    "",
                    encrypted_data_key,
                    None,
                )
                .await
            {
                Ok(_) => result.success_count += 1,
                Err(e) => {
                    result.fail_data.push(ImportFailItem {
                        data_id: data_id.clone(),
                        group: group.clone(),
                        reason: e.to_string(),
                    });
                }
            }
        }

        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_page_uses_requested_page_size() {
        // Shared by all three console list methods: persistence already has
        // the upstream-computed page count, which must not be divided again.
        let storage = batata_common::model::Page {
            total_count: 100,
            page_number: 1,
            pages_available: 5,
            page_items: vec![ConfigBasicInfo::default()],
        };

        let wire: Page<ConfigBasicInfo> = console_page_from_storage(storage, 20);
        assert_eq!(wire.total_count, 100);
        assert_eq!(wire.pages_available, 5, "100 items / 20 per page = 5 pages");

        let json = serde_json::to_value(&wire).unwrap();
        assert_eq!(json["pagesAvailable"], serde_json::json!(5));
    }

    #[test]
    fn gray_detail_carries_inherited_metadata_once() {
        let mut info = gray_detail_from_storage(batata_persistence::ConfigGrayStorageData {
            data_id: "gray.yaml".to_string(),
            ..Default::default()
        });
        // Gray storage has no desc/configTags/schema values; upstream Jackson
        // default inclusion emits those fields as explicit JSON nulls.
        let empty_json: serde_json::Value = serde_json::to_value(&info).unwrap();
        assert!(empty_json.get("desc").is_some_and(|v| v.is_null()));
        assert!(empty_json.get("configTags").is_some_and(|v| v.is_null()));
        assert!(empty_json.get("schema").is_some_and(|v| v.is_null()));
        assert!(
            empty_json
                .get("encryptedDataKey")
                .is_some_and(|v| v.is_null()),
            "upstream config_info_gray.encrypted_data_key defaults to NULL"
        );
        assert_eq!(empty_json.get("appName"), Some(&serde_json::json!("")));

        // When inherited metadata is populated it must be flattened once, not
        // duplicated by ConfigDetailInfo.
        info.config_detail_info.config_basic_info.desc = "gray desc".into();
        info.config_detail_info.config_basic_info.config_tags = "gray-tag".into();
        let basic = &info.config_detail_info.config_basic_info;
        assert_eq!(basic.data_id, "gray.yaml");
        assert_eq!(basic.desc, "gray desc");
        assert_eq!(basic.config_tags, "gray-tag");

        let json = serde_json::to_string(&info).unwrap();
        assert_eq!(json.matches("\"desc\"").count(), 1);
        assert_eq!(json.matches("\"configTags\"").count(), 1);
    }

    #[test]
    fn export_by_ids_filters_namespace_group_and_app() {
        let make =
            |id: i64, tenant: &str, group: &str, app: &str| batata_persistence::ConfigStorageData {
                id,
                data_id: format!("data-{id}.yaml"),
                group: group.to_string(),
                tenant: tenant.to_string(),
                app_name: app.to_string(),
                ..Default::default()
            };
        let rows = vec![
            make(1, "public", "DEFAULT_GROUP", "app-a"),
            make(2, "public", "OTHER_GROUP", "app-a"),
            make(3, "public", "DEFAULT_GROUP", "app-b"),
            make(4, "ns2", "DEFAULT_GROUP", "app-a"),
        ];
        let selected = filter_export_by_ids(rows, "public", Some("DEFAULT_GROUP"), None);
        let ids: Vec<i64> = selected
            .iter()
            .map(|c| c.config_info.config_info_base.id)
            .collect();
        assert_eq!(ids, vec![1, 3]);

        let selected = filter_export_by_ids(
            vec![make(1, "public", "DEFAULT_GROUP", "app-a")],
            "public",
            Some("DEFAULT_GROUP"),
            Some("app-b"),
        );
        assert!(selected.is_empty());
    }

    #[test]
    fn server_state_emits_upstream_ai_flags() {
        let flags: HashMap<String, Option<String>> = LocalDataSource::ai_and_copilot_state()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.map(str::to_string)))
            .collect();
        assert_eq!(flags.get("ai_enabled"), Some(&Some("true".to_string())));
        assert_eq!(
            flags.get("copilot_enabled"),
            Some(&Some("true".to_string()))
        );
    }
}
