// Config module gRPC handlers
// Implements handlers for configuration management requests

use batata_common::datetime::DateTimeExt;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

/// Build config group key: dataId+group+tenant (pre-allocated capacity)
#[inline]
fn build_group_key(data_id: &str, group: &str, tenant: &str) -> String {
    let mut key = String::with_capacity(data_id.len() + group.len() + tenant.len() + 2);
    key.push_str(data_id);
    key.push('+');
    key.push_str(group);
    key.push('+');
    key.push_str(tenant);
    key
}

/// Upstream `ConfigOperationService` returns a fixed message for CAS publish
/// conflicts instead of leaking the raw persistence error.
fn cas_publish_error_message(err: impl std::fmt::Display, gray: bool) -> String {
    let text = err.to_string();
    if text.contains("CAS conflict") {
        if gray {
            "Cas publish gray config fail, server md5 may have changed.".to_string()
        } else {
            "Cas publish fail, server md5 may have changed.".to_string()
        }
    } else {
        text
    }
}

use futures::StreamExt;
use futures::future::join_all;
use tokio::sync::Semaphore;
use tonic::Status;
use tracing::{debug, info, warn};

use batata_core::{
    ClientConnectionManager,
    model::Connection,
    service::cluster_client::{ClusterClientManager, ClusterRequestSender},
};
use batata_persistence::PersistenceService;

use crate::api::config_model::{
    ClientConfigMetricRequest, ClientConfigMetricResponse, ConfigBatchListenRequest,
    ConfigChangeBatchListenResponse, ConfigChangeClusterSyncRequest,
    ConfigChangeClusterSyncResponse, ConfigChangeNotifyRequest, ConfigChangeNotifyResponse,
    ConfigContext, ConfigFuzzyWatchChangeNotifyRequest, ConfigFuzzyWatchChangeNotifyResponse,
    ConfigFuzzyWatchRequest, ConfigFuzzyWatchResponse, ConfigFuzzyWatchSyncRequest,
    ConfigFuzzyWatchSyncResponse, ConfigPublishRequest, ConfigPublishResponse, ConfigQueryRequest,
    ConfigQueryResponse, ConfigRemoveRequest, ConfigRemoveResponse,
};
use crate::handler::config_fuzzy_watch::{ConfigFuzzyWatchManager, ConfigFuzzyWatchPattern};
use crate::model::config::normalize_change_message;
use batata_api::grpc::Payload;
use batata_api::remote::model::{RequestTrait, ResponseCode, ResponseTrait};
use batata_common::ConfigSubscriberInfo;
use batata_common::error;
use batata_core::handler::rpc::{AuthRequirement, PayloadHandler};
use batata_core::{GrpcResource, PermissionAction};
use batata_plugin::spi::{ConfigChangeRequest, ConfigPointcut, ExecuteType};
use batata_server_common::model::AppState;

/// Default max gray versions per config (overridden by batata.config.gray.version.max_count)
#[allow(dead_code)]
const DEFAULT_MAX_GRAY_VERSION_COUNT: usize = 10;

/// Max concurrent background config-push tasks. Bounds fire-and-forget spawns
/// and subscriber fan-out under high publish/remove load.
const MAX_CONCURRENT_CONFIG_PUSH_TASKS: usize = 64;

/// Build the change-notification payload for one subscriber.
///
/// Nacos 3.3.1 bugfix #16051: the tenant in a push must come from the
/// subscriber's original namespace, never from a loop-scoped mutable variable
/// shared with other subscribers. Keeping this per-subscriber conversion in
/// one place makes the mixed empty/`public` case trivially testable.
fn config_change_push_payload(
    subscriber: &ConfigSubscriberInfo,
    data_id: &str,
    group: &str,
) -> Payload {
    ConfigChangeNotifyRequest::for_config(data_id, group, &subscriber.client_tenant)
        .build_server_push_payload()
}

/// Group subscriber connection IDs by the tenant value originally sent by the
/// SDK. Public-namespace Go SDK clients use an empty tenant in their cache key,
/// so a cluster-sync push carrying the normalized `public` tenant would not
/// match their local cache entry.
fn group_subscriber_ids_by_client_tenant(
    subscribers: &[ConfigSubscriberInfo],
) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut grouped: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for subscriber in subscribers {
        grouped
            .entry(subscriber.client_tenant.clone())
            .or_default()
            .push(subscriber.connection_id.clone());
    }
    grouped
}

/// Shared semaphore limiting concurrent config-push tasks across all handlers.
static CONFIG_PUSH_SEMAPHORE: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(MAX_CONCURRENT_CONFIG_PUSH_TASKS)));

use crate::model::gray_rule::GrayRule;

/// Cached parsed gray rules to avoid re-parsing on every config query.
/// Key: gray_rule JSON string, Value: parsed gray rule (Arc-wrapped for shared ownership).
/// TTL of 30 seconds ensures stale rules are evicted quickly after updates.
static GRAY_RULE_CACHE: LazyLock<moka::sync::Cache<String, Arc<dyn GrayRule>>> =
    LazyLock::new(|| {
        moka::sync::Cache::builder()
            .max_capacity(1000)
            .time_to_live(Duration::from_secs(30))
            .build()
    });

/// Parse a gray rule from JSON, using a cache to avoid redundant parsing.
fn cached_parse_gray_rule(gray_rule_json: &str) -> Option<Arc<dyn GrayRule>> {
    if let Some(cached) = GRAY_RULE_CACHE.get(gray_rule_json) {
        return Some(cached);
    }
    let rule = crate::model::gray_rule::parse_gray_rule(gray_rule_json)?;
    let arc_rule: Arc<dyn GrayRule> = Arc::from(rule);
    GRAY_RULE_CACHE.insert(gray_rule_json.to_string(), arc_rule.clone());
    Some(arc_rule)
}

/// Check if adding a new gray version would exceed the max count.
/// Returns true if over the limit (and the gray_name doesn't already exist).
async fn is_gray_version_over_max_count(
    persistence: &dyn PersistenceService,
    data_id: &str,
    group: &str,
    tenant: &str,
    gray_name: &str,
    max_count: usize,
) -> bool {
    match persistence
        .config_find_all_grays(data_id, group, tenant)
        .await
    {
        Ok(grays) => {
            // If this gray_name already exists, it's an update, not a new version
            if grays.iter().any(|g| g.gray_name == gray_name) {
                return false;
            }
            grays.len() >= max_count
        }
        Err(_) => false,
    }
}

/// Build client labels from the connection metadata for gray rule matching.
fn build_client_labels(connection: &Connection) -> HashMap<String, String> {
    let mut labels = connection.meta_info.get_app_labels();
    // Add client IP as a label for beta (IP-based) gray rules
    let client_ip = if !connection.meta_info.client_ip.is_empty() {
        &connection.meta_info.client_ip
    } else {
        &connection.meta_info.remote_ip
    };
    labels.insert(
        crate::model::gray_rule::labels::CLIENT_IP.to_string(),
        client_ip.to_string(),
    );
    labels
}

/// A gray config matched for a query/listen request.
///
/// Carries the raw persisted rule metadata so response mapping can follow
/// upstream wire semantics (`beta=true` for beta, URL-encoded raw expression
/// for tag) instead of exposing the internal gray name.
#[derive(Clone, Debug)]
pub struct MatchedGrayConfig {
    /// Gray content.
    pub content: String,
    /// Gray content MD5.
    pub md5: String,
    /// Encrypted data key.
    pub encrypted_data_key: String,
    /// Last modified millis.
    pub modified_time: i64,
    /// Stored gray name.
    pub gray_name: String,
    /// Rule type from the persisted rule (`beta`, `tag`, `tagv2`, ...).
    pub rule_type: String,
    /// Raw rule expression from the persisted rule.
    pub raw_expr: String,
    /// Parsed rule priority.
    pub priority: i32,
    /// Content type reported by upstream `GrayRuleMatchHandler` via
    /// `CacheItem.getType()` (the formal config's type, default `text`).
    pub config_type: String,
}

/// Java-compatible URL encoding (`URLEncoder.encode(value, UTF-8)`).
///
/// Used for the gRPC/HTTP `tag` field on tag gray matches, which upstream sets
/// to the URL-encoded raw gray rule expression.
pub fn java_url_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                encoded.push(*byte as char);
            }
            b' ' => encoded.push('+'),
            other => {
                encoded.push('%');
                encoded.push_str(&format!("{:02X}", other));
            }
        }
    }
    encoded
}

/// Insert an explicit request tag into gray matching labels.
///
/// Upstream maps the HTTP query `tag` and the `Vipserver-Tag` header onto the
/// same `Vipserver-Tag` app label used by `TagGrayRule`.
pub fn insert_tag_label(labels: &mut HashMap<String, String>, tag: &str) {
    let tag = tag.trim();
    if !tag.is_empty() {
        labels.insert(
            crate::model::gray_rule::labels::VIP_SERVER_TAG.to_string(),
            tag.to_string(),
        );
    }
}

/// Find a matching gray config, preserving persistence errors.
///
/// Returns `Ok(Some(..))` when a gray config matches, `Ok(None)` when none
/// matches, and `Err` when the underlying lookup fails.
pub async fn try_find_matching_gray_config(
    persistence: &dyn PersistenceService,
    data_id: &str,
    group: &str,
    tenant: &str,
    labels: &HashMap<String, String>,
) -> anyhow::Result<Option<MatchedGrayConfig>> {
    let grays = persistence
        .config_find_all_grays(data_id, group, tenant)
        .await?;

    if grays.is_empty() {
        return Ok(None);
    }

    // Parse (with caching) and sort by priority desc, then grayName asc,
    // matching upstream `CacheItem.sortConfigGray`.
    let mut candidates: Vec<_> = grays
        .iter()
        .filter_map(|gray| {
            let rule = cached_parse_gray_rule(&gray.gray_rule)?;
            let info =
                crate::model::gray_rule::GrayRulePersistInfo::from_json(&gray.gray_rule).ok()?;
            Some((gray, rule, info))
        })
        .collect();

    candidates.sort_by(|a, b| {
        b.1.priority()
            .cmp(&a.1.priority())
            .then_with(|| a.0.gray_name.cmp(&b.0.gray_name))
    });

    // Return the first matching gray config
    for (gray, rule, info) in candidates {
        if rule.matches(labels) {
            debug!(
                "Gray config matched: data_id={}, group={}, tenant={}, gray_name={}",
                data_id, group, tenant, gray.gray_name
            );
            // Upstream `GrayRuleMatchHandler` sets `response.setConfigType(cacheItem.getType())`,
            // where `CacheItem.type` comes from the formal config dump.
            let config_type = match persistence.config_find_one(data_id, group, tenant).await {
                Ok(Some(formal)) if !formal.config_type.is_empty() => formal.config_type,
                _ => crate::model::config::ConfigType::default()
                    .as_str()
                    .to_string(),
            };
            return Ok(Some(MatchedGrayConfig {
                content: gray.content.clone(),
                md5: gray.md5.clone(),
                encrypted_data_key: gray.encrypted_data_key.clone(),
                modified_time: gray.modified_time,
                gray_name: gray.gray_name.clone(),
                rule_type: info.rule_type,
                raw_expr: info.expr,
                priority: info.priority,
                config_type,
            }));
        }
    }

    Ok(None)
}

/// Find a matching gray config for the given connection and config key.
/// Persistence errors are logged and treated as "no match", preserving the
/// original contract for callers that cannot propagate errors.
pub async fn find_matching_gray_config(
    persistence: &dyn PersistenceService,
    data_id: &str,
    group: &str,
    tenant: &str,
    labels: &HashMap<String, String>,
) -> Option<MatchedGrayConfig> {
    match try_find_matching_gray_config(persistence, data_id, group, tenant, labels).await {
        Ok(matched) => matched,
        Err(e) => {
            debug!(
                "Failed to find gray configs for {}/{}/{}: {}",
                data_id, group, tenant, e
            );
            None
        }
    }
}

/// Apply the GA 3.3.0 304 conditional-GET contract to a successful query.
///
/// Upstream `ConfigQueryRequestHandler.buildNotModifiedResponse()` returns
/// `ConfigQueryResponse.CONFIG_NOT_MODIFIED` with the md5 / contentType /
/// lastModified metadata but no content when the client's `localMd5` matches
/// the resolved server md5. GA's `Response.setErrorInfo()` sets a FAIL result
/// code, a false success flag and the supplied error code, so a Java client
/// sees `NacosException.NOT_MODIFIED` rather than an empty successful config.
///
/// Returns `true` when the response was converted to a 304.
fn apply_conditional_get(response: &mut ConfigQueryResponse, local_md5: &str) -> bool {
    if local_md5.is_empty() || response.md5.is_empty() || local_md5 != response.md5 {
        return false;
    }

    response.response.result_code = ResponseCode::Fail.code();
    response.response.error_code = ConfigQueryResponse::CONFIG_NOT_MODIFIED;
    response.response.success = false;
    response.response.message = "config not modified, use local cache".to_string();
    // GA's 304 response carries md5 / contentType / lastModified only.
    response.content.clear();
    response.encrypted_data_key.clear();
    true
}

/// Single exit point for a successful `ConfigQueryRequest` response.
///
/// Both the gray and the formal branches must go through here so the 304 guard
/// cannot be skipped by one of them. The wiring test below asserts both calls.
fn finalize_config_query_response(
    mut response: ConfigQueryResponse,
    local_md5: &str,
) -> ConfigQueryResponse {
    apply_conditional_get(&mut response, local_md5);
    response
}

// Handler for ConfigQueryRequest - queries configuration by dataId, group, tenant
#[derive(Clone)]
/// `ConfigQueryHandler` data model.
pub struct ConfigQueryHandler {
    /// The `app_state` value.
    pub app_state: Arc<AppState>,
}

#[tonic::async_trait]
impl PayloadHandler for ConfigQueryHandler {
    async fn handle(
        &self,
        __connection: &Connection,
        payload: &Payload,
    ) -> Result<Payload, Status> {
        let request = ConfigQueryRequest::from(payload);
        let request_id = request.request_id();
        // GA 3.3.0 conditional GET: an empty value means an unconditional query.
        let local_md5 = request.local_md5.clone();

        let data_id = &request.config_request.data_id;
        let group = &request.config_request.group;
        let tenant_raw = &request.config_request.tenant;
        let tenant = if tenant_raw.trim().is_empty() {
            "public"
        } else {
            tenant_raw.as_str()
        };
        if let Err((code, message)) = validate_grpc_query_params(data_id, group, tenant) {
            let mut response = ConfigQueryResponse::fail(code, message);
            response.response.request_id = request_id;
            return Ok(response.build_payload());
        }

        debug!(
            "ConfigQuery: data_id={}, group={}, tenant={}",
            data_id, group, tenant
        );

        let persistence = self.app_state.persistence();

        // Execute ConfigChangePluginV2 Before hook for Get
        // For read operations, plugins can audit access or deny access
        let src_ip = payload
            .metadata
            .as_ref()
            .map(|m| m.client_ip.as_str())
            .unwrap_or("");
        let operator = ""; // gRPC query handler doesn't extract src_user from request
        // These may be modified by Before plugins (parameter replacement)
        let mut data_id = data_id.to_string();
        let mut group = group.to_string();
        let mut tenant = tenant.to_string();
        let mut content = String::new(); // Empty for get operations
        if let Some(plugin_mgr) = self.app_state.try_plugin_manager() {
            let mut req = ConfigChangeRequest::new(
                &data_id,
                &group,
                &tenant,
                &content,
                ConfigPointcut::Get,
                ExecuteType::Before,
                operator,
            );
            req.client_ip = Some(src_ip.to_string());
            let resp = plugin_mgr.execute_config_change_v2(req).await;
            if !resp.allowed {
                let mut response = ConfigQueryResponse::new();
                response.response.request_id = request_id;
                response.response.result_code = ResponseCode::Fail.code();
                response.response.error_code = error::SERVER_ERROR.code;
                response.response.success = false;
                response.response.message =
                    resp.message.unwrap_or_else(|| "plugin denied".to_string());
                return Ok(response.build_payload());
            }
            // Apply parameter replacement from Before plugins
            if let Some(modified_req) = resp.request {
                data_id = modified_req.data_id;
                group = modified_req.group;
                tenant = modified_req.tenant;
                content = modified_req.content;
            }
        }
        let data_id = data_id.as_str();
        let group = group.as_str();
        let tenant = tenant.as_str();
        let _content = content.as_str(); // Unused for Get, but kept for consistency

        // Get encryption service for decryption
        let enc_svc = crate::service::encryption::get_encryption_provider(&self.app_state);

        // Check for matching gray config first.
        // Upstream `DefaultChainRequestExtractor(ConfigQueryRequest)`:
        // explicit request tag wins and replaces connection app labels;
        // otherwise connection app labels are used. Client IP is always present.
        let request_tag = request.tag.trim();
        let mut labels = HashMap::new();
        labels.insert(
            crate::model::gray_rule::labels::CLIENT_IP.to_string(),
            if !__connection.meta_info.client_ip.is_empty() {
                __connection.meta_info.client_ip.clone()
            } else {
                __connection.meta_info.remote_ip.clone()
            },
        );
        if request_tag.is_empty() {
            for (k, v) in __connection.meta_info.get_app_labels() {
                labels.insert(k, v);
            }
        } else {
            insert_tag_label(&mut labels, request_tag);
        }
        if let Some(matched) =
            find_matching_gray_config(persistence, data_id, group, tenant, &labels).await
        {
            let decrypted = enc_svc
                .decrypt_if_needed(data_id, &matched.content, &matched.encrypted_data_key)
                .await;
            let mut response = ConfigQueryResponse::new();
            response.response.request_id = request_id;
            response.content = decrypted;
            response.md5 = matched.md5;
            response.encrypted_data_key = matched.encrypted_data_key;
            response.content_type = matched.config_type;
            response.last_modified = matched.modified_time;
            // Upstream maps only beta and tag rules onto response flags:
            // beta => beta=true; tag => tag=URLEncoded(raw rule expression);
            // other rule types (tagv2, extensions) set neither.
            if matched.rule_type == crate::model::gray_rule::rule_type::BETA {
                response.is_beta = true;
            } else if matched.rule_type == crate::model::gray_rule::rule_type::TAG {
                response.tag = Some(java_url_encode(&matched.raw_expr));
            }
            return Ok(finalize_config_query_response(response, &local_md5).build_payload());
        }

        // Upstream `SpecialTagNotFoundHandler`: an explicit non-blank request
        // tag with no matching gray rule returns CONFIG_NOT_FOUND (echoing the
        // tag) instead of falling back to the formal config.
        if !request_tag.is_empty() {
            let mut response = ConfigQueryResponse::fail(
                ConfigQueryResponse::CONFIG_NOT_FOUND,
                "config data not exist",
            );
            response.response.request_id = request_id;
            response.tag = Some(request.tag.clone());
            return Ok(response.build_payload());
        }

        // Fall through to formal config query
        match persistence.config_find_one(data_id, group, tenant).await {
            Ok(Some(config)) => {
                let decrypted = enc_svc
                    .decrypt_if_needed(data_id, &config.content, &config.encrypted_data_key)
                    .await;

                // Execute ConfigChangePluginV2 After hook for Get
                if let Some(plugin_mgr) = self.app_state.try_plugin_manager() {
                    let mut req = ConfigChangeRequest::new(
                        data_id,
                        group,
                        tenant,
                        &decrypted,
                        ConfigPointcut::Get,
                        ExecuteType::After,
                        operator,
                    );
                    req.client_ip = Some(src_ip.to_string());
                    req.content_type = Some(config.config_type.clone());
                    let _ = plugin_mgr.execute_config_change_v2(req).await;
                }

                let mut response = ConfigQueryResponse::new();
                response.response.request_id = request_id;
                response.content = decrypted;
                response.md5 = config.md5;
                response.content_type = config.config_type;
                response.encrypted_data_key = config.encrypted_data_key;
                response.last_modified = config.modified_time;

                Ok(finalize_config_query_response(response, &local_md5).build_payload())
            }
            Ok(None) => {
                let mut response = ConfigQueryResponse::fail(
                    ConfigQueryResponse::CONFIG_NOT_FOUND,
                    "config data not exist",
                );
                response.response.request_id = request_id;

                Ok(response.build_payload())
            }
            Err(e) => {
                let mut response = ConfigQueryResponse::new();
                response.response.request_id = request_id;
                response.response.result_code = ResponseCode::Fail.code();
                response.response.error_code = error::SERVER_ERROR.code;
                response.response.success = false;
                response.response.message = e.to_string();

                Ok(response.build_payload())
            }
        }
    }

    fn can_handle(&self) -> &'static str {
        "ConfigQueryRequest"
    }

    fn auth_requirement(&self) -> AuthRequirement {
        AuthRequirement::Read
    }

    fn sign_type(&self) -> &'static str {
        "config"
    }

    fn resource_type(&self) -> batata_core::ResourceType {
        batata_core::ResourceType::Config
    }

    fn resource_from_payload(
        &self,
        payload: &batata_api::grpc::Payload,
    ) -> Option<(GrpcResource, PermissionAction)> {
        let request = ConfigQueryRequest::from(payload);
        let tenant = if request.config_request.tenant.is_empty() {
            "public"
        } else {
            &request.config_request.tenant
        };
        Some((
            GrpcResource::config(
                tenant,
                &request.config_request.group,
                &request.config_request.data_id,
            ),
            PermissionAction::Read,
        ))
    }
}

/// Java `String.length()` (UTF-16 code units) used by upstream tag checks.
fn java_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Upstream `ConfigPublishRequestHandler` validation:
/// `ParamUtils.checkParam(dataId, group, "datumId", content)` then
/// `ParamUtils.checkParam(tag)`.
fn validate_grpc_publish_params(
    data_id: &str,
    group: &str,
    content: &str,
    max_content: usize,
    tag: &str,
) -> Result<(), (i32, String)> {
    if data_id.trim().is_empty() || !batata_common::is_valid(data_id.trim()) {
        return Err((
            error::PARAMETER_VALIDATE_ERROR.code,
            format!("invalid dataId : {data_id}"),
        ));
    }
    if group.trim().is_empty() || !batata_common::is_valid(group) {
        return Err((
            error::PARAMETER_VALIDATE_ERROR.code,
            format!("invalid group : {group}"),
        ));
    }
    if content.trim().is_empty() {
        return Err((
            error::PARAMETER_VALIDATE_ERROR.code,
            format!("content is blank : {content}"),
        ));
    }
    if java_len(content) > max_content {
        return Err((
            error::PARAMETER_VALIDATE_ERROR.code,
            format!("invalid content, over {max_content}"),
        ));
    }
    // ParamUtils.checkParam(tag) throws IllegalArgumentException, which the
    // upstream remote handler maps to NacosException.INVALID_PARAM (400).
    if !tag.trim().is_empty() {
        if !batata_common::is_valid(tag.trim()) {
            return Err((400, format!("invalid tag : {tag}")));
        }
        if java_len(tag) > 16 {
            return Err((400, "too long tag, over 16".to_string()));
        }
    }
    Ok(())
}

/// Upstream `ConfigQueryRequestHandler` validates with
/// `ParamUtils.checkParam(dataId, group, namespaceId)`.
fn validate_grpc_query_params(
    data_id: &str,
    group: &str,
    namespace_id: &str,
) -> Result<(), (i32, String)> {
    if data_id.trim().is_empty() || !batata_common::is_valid(data_id.trim()) {
        return Err((
            error::PARAMETER_VALIDATE_ERROR.code,
            format!("invalid dataId : {data_id}"),
        ));
    }
    if group.trim().is_empty() || !batata_common::is_valid(group) {
        return Err((
            error::PARAMETER_VALIDATE_ERROR.code,
            format!("invalid group : {group}"),
        ));
    }
    if !namespace_id.trim().is_empty() {
        if !batata_common::is_valid(namespace_id.trim()) {
            return Err((
                error::PARAMETER_VALIDATE_ERROR.code,
                "invalid namespaceId".to_string(),
            ));
        }
        if java_len(namespace_id) > 128 {
            return Err((
                error::PARAMETER_VALIDATE_ERROR.code,
                "too long namespaceId, over 128".to_string(),
            ));
        }
    }
    Ok(())
}

/// Upstream `ConfigRemoveRequestHandler`: `ParamUtils.checkTenant(tenant)`,
/// `ParamUtils.checkParam(dataId, group, "datumId", "rm")` and
/// `ParamUtils.checkParam(tag)`. All failures map to `INVALID_PARAM` (400).
fn validate_grpc_remove_params(
    data_id: &str,
    group: &str,
    tenant: &str,
    tag: &str,
) -> Result<(), (i32, String)> {
    if !tenant.trim().is_empty() {
        if !batata_common::is_valid(tenant.trim()) {
            return Err((400, "invalid tenant".to_string()));
        }
        if java_len(tenant) > 128 {
            return Err((400, "too long tenant, over 128".to_string()));
        }
    }
    if data_id.trim().is_empty() || !batata_common::is_valid(data_id.trim()) {
        return Err((
            error::PARAMETER_VALIDATE_ERROR.code,
            format!("invalid dataId : {data_id}"),
        ));
    }
    if group.trim().is_empty() || !batata_common::is_valid(group) {
        return Err((
            error::PARAMETER_VALIDATE_ERROR.code,
            format!("invalid group : {group}"),
        ));
    }
    if !tag.trim().is_empty() {
        if !batata_common::is_valid(tag.trim()) {
            return Err((400, format!("invalid tag : {tag}")));
        }
        if java_len(tag) > 16 {
            return Err((400, "too long tag, over 16".to_string()));
        }
    }
    Ok(())
}

/// Upstream `ParamUtils.checkParam(String tag)` used by
/// `ConfigChangeBatchListenRequestHandler`. It throws IllegalArgumentException;
/// the gRPC acceptor converts uncaught exceptions to `ErrorResponse.build(e)`
/// with resultCode/errorCode 500 (`ResponseCode.FAIL`) and the raw message.
fn validate_grpc_tag_v1(tag: &str) -> Result<(), (i32, String)> {
    if !tag.trim().is_empty() {
        if !batata_common::is_valid(tag.trim()) {
            return Err((500, format!("invalid tag : {tag}")));
        }
        if java_len(tag) > 16 {
            return Err((500, "too long tag, over 16".to_string()));
        }
    }
    Ok(())
}

// Handler for ConfigPublishRequest - publishes/updates configuration
#[derive(Clone)]
/// `ConfigPublishHandler` data model.
pub struct ConfigPublishHandler {
    /// The `app_state` value.
    pub app_state: Arc<AppState>,
    /// The `fuzzy_watch_manager` value.
    pub fuzzy_watch_manager: Arc<ConfigFuzzyWatchManager>,
    /// The `connection_manager` value.
    pub connection_manager: Arc<dyn ClientConnectionManager>,
    /// Cluster client manager for broadcasting config changes to other nodes
    pub cluster_client_manager: Option<Arc<ClusterClientManager>>,
    /// Notifier for waking up long-polling HTTP listeners on config changes
    pub config_change_notifier: Arc<crate::service::notifier::ConfigChangeNotifier>,
}

#[tonic::async_trait]
impl PayloadHandler for ConfigPublishHandler {
    async fn handle(&self, _connection: &Connection, payload: &Payload) -> Result<Payload, Status> {
        let request = ConfigPublishRequest::from(payload);
        let request_id = request.request_id();

        let data_id = &request.config_request.data_id;
        let group = &request.config_request.group;
        let tenant_raw = &request.config_request.tenant;
        let tenant = if tenant_raw.is_empty() {
            "public"
        } else {
            tenant_raw.as_str()
        };
        let content = &request.content;

        // Upstream ConfigPublishRequestHandler validates with
        // ParamUtils.checkParam(dataId, group, "datumId", content) before
        // reading any optional publish parameters.
        let max_content = self.app_state.configuration.max_content() as usize;
        let tag_param = request
            .addition_map
            .get("tag")
            .map(String::as_str)
            .unwrap_or("");
        if let Err((code, message)) =
            validate_grpc_publish_params(data_id, group, content, max_content, tag_param)
        {
            let client_ip = payload
                .metadata
                .as_ref()
                .map(|m| m.client_ip.as_str())
                .unwrap_or("");
            warn!(
                "Invalid config publish request: data_id={}, group={}, content_length={}, client_ip={}, error={}",
                data_id,
                group,
                content.len(),
                client_ip,
                message
            );
            let mut response = ConfigPublishResponse::new();
            response.response.request_id = request_id;
            response.response.result_code = ResponseCode::Fail.code();
            response.response.error_code = code;
            response.response.success = false;
            response.response.message = message;
            return Ok(response.build_payload());
        }

        // Extract additional params from addition_map - optimized single iteration
        let mut app_name = "";
        let mut config_tags = "";
        let mut desc = "";
        let mut r#use = "";
        let mut effect = "";
        let mut r#type = "";
        let mut schema = "";
        let mut encrypted_data_key = "";
        let mut src_user = "";
        let mut beta_ips = "";
        let mut tag = "";
        let mut cas_md5: Option<&str> = None;
        let mut raw_change_message: Option<&str> = None;

        for (key, value) in &request.addition_map {
            match key.as_str() {
                "appName" => app_name = value.as_str(),
                "config_tags" | "configTags" => config_tags = value.as_str(),
                "desc" => desc = value.as_str(),
                "use" => r#use = value.as_str(),
                "effect" => effect = value.as_str(),
                "type" => r#type = value.as_str(),
                "schema" => schema = value.as_str(),
                "encryptedDataKey" => encrypted_data_key = value.as_str(),
                "src_user" => src_user = value.as_str(),
                "betaIps" => beta_ips = value.as_str(),
                "tag" => tag = value.as_str(),
                "casMd5" => cas_md5 = Some(value.as_str()),
                "changeMessage" => raw_change_message = Some(value.as_str()),
                _ => {}
            }
        }

        // Also check the dedicated cas_md5 field (Rust SDK sets it here, not in addition_map)
        if cas_md5.is_none() && !request.cas_md5.is_empty() {
            cas_md5 = Some(request.cas_md5.as_str());
        }

        let src_ip = payload
            .metadata
            .as_ref()
            .map(|m| m.client_ip.as_str())
            .unwrap_or("");

        debug!(
            "ConfigPublish: data_id={}, group={}, tenant={}, src_user={}, src_ip={}",
            data_id, group, tenant, src_user, src_ip
        );

        let persistence = self.app_state.persistence();
        let max_gray_count = self.app_state.configuration.config_gray_max_version_count();

        // Execute ConfigChangePluginV2 Before hook for Publish
        let operator = if src_user.is_empty() {
            "anonymous"
        } else {
            src_user
        };
        // These may be modified by Before plugins (parameter replacement, like Nacos)
        let mut data_id = data_id.to_string();
        let mut group = group.to_string();
        let mut tenant = tenant.to_string();
        let mut content = content.to_string();
        if let Some(plugin_mgr) = self.app_state.try_plugin_manager() {
            let mut req = ConfigChangeRequest::new(
                &data_id,
                &group,
                &tenant,
                &content,
                ConfigPointcut::Publish,
                ExecuteType::Before,
                operator,
            );
            req.client_ip = Some(src_ip.to_string());
            let resp = plugin_mgr.execute_config_change_v2(req).await;
            if !resp.allowed {
                let mut response = ConfigPublishResponse::new();
                response.response.request_id = request_id;
                response.response.result_code = ResponseCode::Fail.code();
                response.response.error_code = error::SERVER_ERROR.code;
                response.response.success = false;
                response.response.message =
                    resp.message.unwrap_or_else(|| "plugin denied".to_string());
                return Ok(response.build_payload());
            }
            // Apply parameter replacement from Before plugins (Nacos ConfigChangeAspect pattern)
            if let Some(modified_req) = resp.request {
                data_id = modified_req.data_id;
                group = modified_req.group;
                tenant = modified_req.tenant;
                content = modified_req.content;
            }
        }
        let data_id = data_id.as_str();
        let group = group.as_str();
        let tenant = tenant.as_str();
        let content = content.as_str();

        // Encrypt content if needed (based on data_id pattern)
        // Must run AFTER Before plugins so that plugin-modified content is also encrypted
        let enc_svc = crate::service::encryption::get_encryption_provider(&self.app_state);
        let (content, encrypted_data_key) = if encrypted_data_key.is_empty() {
            let (enc_content, enc_key) = enc_svc.encrypt_if_needed(data_id, content).await;
            (enc_content, enc_key)
        } else {
            (content.to_string(), encrypted_data_key.to_string())
        };
        let content = content.as_str();
        let encrypted_data_key = encrypted_data_key.as_str();

        // Handle gray (beta/tag) publish
        if !beta_ips.trim().is_empty() {
            // Check max gray version count
            if is_gray_version_over_max_count(
                persistence,
                data_id,
                group,
                tenant,
                "beta",
                max_gray_count,
            )
            .await
            {
                let mut response = ConfigPublishResponse::new();
                response.response.request_id = request_id;
                response.response.result_code = ResponseCode::Fail.code();
                response.response.error_code = error::CONFIG_GRAY_OVER_MAX_VERSION_COUNT.code;
                response.response.success = false;
                response.response.message =
                    format!("gray config version is over max count :{}", max_gray_count);
                return Ok(response.build_payload());
            }
            let gray_rule_info = crate::model::gray_rule::GrayRulePersistInfo::new_beta(
                beta_ips,
                crate::model::gray_rule::BetaGrayRule::PRIORITY,
            );
            let gray_rule = match gray_rule_info.to_json() {
                Ok(json) => json,
                Err(e) => {
                    let mut response = ConfigPublishResponse::new();
                    response.response.request_id = request_id;
                    response.response.result_code = ResponseCode::Fail.code();
                    response.response.error_code = error::SERVER_ERROR.code;
                    response.response.success = false;
                    response.response.message = format!("Failed to serialize gray rule: {}", e);
                    return Ok(response.build_payload());
                }
            };

            match persistence
                .config_create_or_update_gray(
                    data_id,
                    group,
                    tenant,
                    content,
                    "beta",
                    &gray_rule,
                    src_user,
                    src_ip,
                    app_name,
                    encrypted_data_key,
                    cas_md5,
                )
                .await
            {
                Ok(_) => {
                    self.config_change_notifier
                        .notify_change(tenant, group, data_id);
                    let mut response = ConfigPublishResponse::new();
                    response.response.request_id = request_id;
                    return Ok(response.build_payload());
                }
                Err(e) => {
                    let mut response = ConfigPublishResponse::new();
                    response.response.request_id = request_id;
                    response.response.result_code = ResponseCode::Fail.code();
                    response.response.error_code = error::SERVER_ERROR.code;
                    response.response.success = false;
                    response.response.message = cas_publish_error_message(&e, true);
                    return Ok(response.build_payload());
                }
            }
        }

        if !tag.trim().is_empty() {
            let gray_name = format!("tag_{}", tag);
            // Check max gray version count
            if is_gray_version_over_max_count(
                persistence,
                data_id,
                group,
                tenant,
                &gray_name,
                max_gray_count,
            )
            .await
            {
                let mut response = ConfigPublishResponse::new();
                response.response.request_id = request_id;
                response.response.result_code = ResponseCode::Fail.code();
                response.response.error_code = error::CONFIG_GRAY_OVER_MAX_VERSION_COUNT.code;
                response.response.success = false;
                response.response.message =
                    format!("gray config version is over max count :{}", max_gray_count);
                return Ok(response.build_payload());
            }

            let gray_rule_info = crate::model::gray_rule::GrayRulePersistInfo::new_tag(
                tag,
                crate::model::gray_rule::TagGrayRule::PRIORITY,
            );
            let gray_rule = match gray_rule_info.to_json() {
                Ok(json) => json,
                Err(e) => {
                    let mut response = ConfigPublishResponse::new();
                    response.response.request_id = request_id;
                    response.response.result_code = ResponseCode::Fail.code();
                    response.response.error_code = error::SERVER_ERROR.code;
                    response.response.success = false;
                    response.response.message = format!("Failed to serialize gray rule: {}", e);
                    return Ok(response.build_payload());
                }
            };

            match persistence
                .config_create_or_update_gray(
                    data_id,
                    group,
                    tenant,
                    content,
                    &gray_name,
                    &gray_rule,
                    src_user,
                    src_ip,
                    app_name,
                    encrypted_data_key,
                    cas_md5,
                )
                .await
            {
                Ok(_) => {
                    self.config_change_notifier
                        .notify_change(tenant, group, data_id);
                    let mut response = ConfigPublishResponse::new();
                    response.response.request_id = request_id;
                    return Ok(response.build_payload());
                }
                Err(e) => {
                    let mut response = ConfigPublishResponse::new();
                    response.response.request_id = request_id;
                    response.response.result_code = ResponseCode::Fail.code();
                    response.response.error_code = error::SERVER_ERROR.code;
                    response.response.success = false;
                    response.response.message = cas_publish_error_message(&e, true);
                    return Ok(response.build_payload());
                }
            }
        }

        // Upstream `ConfigOperationService.publishConfig` calls
        // `validateChangeMessage()` only on the formal publish branch; beta/tag
        // gray publishes do not validate it.
        let change_message = match normalize_change_message(raw_change_message.map(str::to_string))
        {
            Ok(message) => message,
            Err(message) => {
                let mut response = ConfigPublishResponse::new();
                response.response.request_id = request_id;
                response.response.result_code = ResponseCode::Fail.code();
                response.response.error_code = error::PARAMETER_VALIDATE_ERROR.code;
                response.response.success = false;
                response.response.message = message;
                return Ok(response.build_payload());
            }
        };

        // Normal (formal) config publish
        match persistence
            .config_create_or_update_with_change_message(
                data_id,
                group,
                tenant,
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
                cas_md5,
                change_message.as_deref(),
            )
            .await
        {
            Ok(_) => {
                // The MD5 persisted for this content equals compute_md5(content) used by
                // config_create_or_update. Compute it locally instead of reading the config
                // back from storage in notify_fuzzy_watchers.
                let new_md5 = batata_persistence::content_md5(content);

                // Execute ConfigChangePluginV2 After hook for Publish
                if let Some(plugin_mgr) = self.app_state.try_plugin_manager() {
                    let mut req = ConfigChangeRequest::new(
                        data_id,
                        group,
                        tenant,
                        content,
                        ConfigPointcut::Publish,
                        ExecuteType::After,
                        operator,
                    );
                    req.client_ip = Some(src_ip.to_string());
                    let _ = plugin_mgr.execute_config_change_v2(req).await;
                }

                // Notify long-polling HTTP listeners about config change
                self.config_change_notifier
                    .notify_publish(tenant, group, data_id, config_tags);

                // Notify fuzzy watchers about config change (non-blocking)
                {
                    let handler = self.clone();
                    let did = data_id.to_string();
                    let grp = group.to_string();
                    let tnt = tenant.to_string();
                    let sip = src_ip.to_string();
                    let md5 = new_md5;
                    let semaphore = CONFIG_PUSH_SEMAPHORE.clone();
                    tokio::spawn(async move {
                        let _permit = semaphore.acquire().await;
                        if let Err(e) = handler
                            .notify_fuzzy_watchers(&did, &grp, &tnt, &sip, &md5)
                            .await
                        {
                            warn!("Failed to notify fuzzy watchers on config publish: {}", e);
                        }
                    });
                }

                // Broadcast config change to other cluster nodes
                if let Some(ref ccm) = self.cluster_client_manager
                    && let Some(cm) = self.app_state.try_cluster_manager()
                    && !cm.is_standalone()
                {
                    let members: Vec<batata_api::model::Member> = cm
                        .all_members_extended()
                        .into_iter()
                        .map(|m| batata_api::model::MemberBuilder::new(m.ip, m.port).build())
                        .collect();
                    let sender = ClusterRequestSender::new(ccm.clone());
                    let data_id = data_id.to_string();
                    let group = group.to_string();
                    let tenant = tenant.to_string();
                    let last_modified = batata_common::datetime::Utc::now().timestamp_millis();
                    let semaphore = CONFIG_PUSH_SEMAPHORE.clone();
                    tokio::spawn(async move {
                        let _permit = semaphore.acquire().await;
                        sender
                            .broadcast_config_change(
                                &members,
                                &data_id,
                                &group,
                                &tenant,
                                last_modified,
                            )
                            .await;
                    });
                }

                let mut response = ConfigPublishResponse::new();
                response.response.request_id = request_id;

                Ok(response.build_payload())
            }
            Err(e) => {
                let mut response = ConfigPublishResponse::new();
                response.response.request_id = request_id;
                response.response.result_code = ResponseCode::Fail.code();
                response.response.error_code = error::SERVER_ERROR.code;
                response.response.success = false;
                response.response.message = cas_publish_error_message(&e, false);

                Ok(response.build_payload())
            }
        }
    }

    fn can_handle(&self) -> &'static str {
        "ConfigPublishRequest"
    }

    fn auth_requirement(&self) -> AuthRequirement {
        AuthRequirement::Write
    }

    fn sign_type(&self) -> &'static str {
        "config"
    }

    fn resource_type(&self) -> batata_core::ResourceType {
        batata_core::ResourceType::Config
    }

    fn resource_from_payload(
        &self,
        payload: &batata_api::grpc::Payload,
    ) -> Option<(GrpcResource, PermissionAction)> {
        let request = ConfigPublishRequest::from(payload);
        let tenant = if request.config_request.tenant.is_empty() {
            "public"
        } else {
            &request.config_request.tenant
        };
        Some((
            GrpcResource::config(
                tenant,
                &request.config_request.group,
                &request.config_request.data_id,
            ),
            PermissionAction::Write,
        ))
    }
}

impl ConfigPublishHandler {
    /// Notify both fuzzy watchers and regular subscribers about configuration change
    async fn notify_fuzzy_watchers(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        _source_ip: &str,
        new_md5: &str,
    ) -> anyhow::Result<()> {
        // Notify fuzzy watchers
        let fuzzy_watchers = self
            .fuzzy_watch_manager
            .get_watchers_for_config(tenant, group, data_id);

        debug!(
            "[FUZZY-DIAG] get_watchers_for_config(tenant={}, group={}, dataId={}) → {} matches (total={})",
            tenant,
            group,
            data_id,
            fuzzy_watchers.len(),
            self.fuzzy_watch_manager.watcher_count()
        );

        if !fuzzy_watchers.is_empty() {
            // Build group key in Nacos GroupKey format: dataId+group+tenant
            let group_key = build_group_key(data_id, group, tenant);

            // Use ConfigFuzzyWatchChangeNotifyRequest (not ConfigChangeNotifyRequest)
            // — the SDK expects this specific type for fuzzy watch notifications
            let mut notification = ConfigFuzzyWatchChangeNotifyRequest::new();
            notification.group_key = group_key.clone();
            notification.change_type = "CONFIG_CHANGED".to_string();
            let payload = notification.build_server_push_payload();

            info!(
                "Notifying {} fuzzy watchers for config change: {}",
                fuzzy_watchers.len(),
                group_key
            );

            // Mark all watchers as received before sending
            for connection_id in &fuzzy_watchers {
                self.fuzzy_watch_manager
                    .mark_received(connection_id, &group_key);
            }

            // Push notification to all fuzzy watchers using batch API
            let sent = self
                .connection_manager
                .push_message_to_many(&fuzzy_watchers, payload)
                .await;

            info!(
                "Notified {}/{} fuzzy watchers for config change: {}",
                sent,
                fuzzy_watchers.len(),
                group_key
            );
        }

        // Notify regular subscribers via ConfigSubscriptionService
        let config_key = batata_common::ConfigSubscriptionKey::new(data_id, group, tenant);
        let subscribers = self
            .app_state
            .config_subscriber_manager
            .get_subscribers(&config_key);

        if !subscribers.is_empty() {
            info!(
                "Notifying {} regular subscribers for config change: {}@@{}@@{}",
                subscribers.len(),
                tenant,
                group,
                data_id
            );

            // Update subscriber MD5 to the new server MD5 BEFORE pushing notification
            // to prevent duplicate notifications from ConfigBatchListen on the next check.
            // The SDK sends a new ConfigBatchListenRequest immediately after receiving the push,
            // so the MD5 must already be updated by that time.
            //
            // Use the MD5 computed from the just-published content (`new_md5`) instead of
            // reading the config back from storage. It is identical to what
            // `config_create_or_update` persisted via `compute_md5(content)`, so no
            // storage round-trip (and no linearizable/consistency concern) is needed.
            for subscriber in &subscribers {
                self.app_state.config_subscriber_manager.update_md5(
                    &subscriber.connection_id,
                    &config_key,
                    new_md5,
                );
            }

            // Push notification to each subscriber in a background task.
            // This avoids blocking the publish response on slow clients.
            // Use subscriber's client_tenant (original value from SDK) so the SDK
            // can match the notification against its local cache key.
            let cm = self.connection_manager.clone();
            let data_id_owned = data_id.to_string();
            let group_owned = group.to_string();
            let tenant_owned = tenant.to_string();
            let subscriber_count = subscribers.len();
            let semaphore = CONFIG_PUSH_SEMAPHORE.clone();
            tokio::spawn(async move {
                let _permit = semaphore.acquire().await;
                let futs: Vec<_> = subscribers
                    .iter()
                    .map(|subscriber| {
                        let cm = &cm;
                        let p =
                            config_change_push_payload(subscriber, &data_id_owned, &group_owned);
                        let cid = subscriber.connection_id.clone();
                        async move {
                            if !cm.push_message(&cid, p).await {
                                warn!(
                                    "Failed to push config change notification to connection {}",
                                    cid
                                );
                            }
                        }
                    })
                    .collect();
                // Bound the fan-out so a config with many subscribers cannot
                // open an unbounded number of concurrent pushes.
                futures::stream::iter(futs)
                    .buffer_unordered(MAX_CONCURRENT_CONFIG_PUSH_TASKS)
                    .for_each(|_| std::future::ready(()))
                    .await;

                info!(
                    "Notified {} regular subscribers for config change: {}@@{}@@{}",
                    subscriber_count, tenant_owned, group_owned, data_id_owned
                );
            });
        }

        Ok(())
    }
}

// Handler for ConfigRemoveRequest - removes configuration
#[derive(Clone)]
/// `ConfigRemoveHandler` data model.
pub struct ConfigRemoveHandler {
    /// The `app_state` value.
    pub app_state: Arc<AppState>,
    /// The `fuzzy_watch_manager` value.
    pub fuzzy_watch_manager: Arc<ConfigFuzzyWatchManager>,
    /// The `connection_manager` value.
    pub connection_manager: Arc<dyn ClientConnectionManager>,
    /// Cluster client manager for broadcasting config removals to other nodes
    pub cluster_client_manager: Option<Arc<ClusterClientManager>>,
    /// Notifier for waking up long-polling HTTP listeners on config changes
    pub config_change_notifier: Arc<crate::service::notifier::ConfigChangeNotifier>,
}

#[tonic::async_trait]
impl PayloadHandler for ConfigRemoveHandler {
    async fn handle(&self, _connection: &Connection, payload: &Payload) -> Result<Payload, Status> {
        let request = ConfigRemoveRequest::from(payload);
        let request_id = request.request_id();

        let data_id = &request.config_request.data_id;
        let group = &request.config_request.group;
        let tenant_raw = &request.config_request.tenant;
        let tag = &request.tag;
        let tenant = if tenant_raw.trim().is_empty() {
            "public"
        } else {
            tenant_raw.as_str()
        };
        if let Err((code, message)) = validate_grpc_remove_params(data_id, group, tenant, tag) {
            let mut response = ConfigRemoveResponse::new();
            response.response.request_id = request_id;
            response.response.result_code = ResponseCode::Fail.code();
            response.response.error_code = code;
            response.response.success = false;
            response.response.message = message;
            return Ok(response.build_payload());
        }

        let src_user = "";
        let src_ip = payload
            .metadata
            .as_ref()
            .map(|m| m.client_ip.as_str())
            .unwrap_or("");

        let persistence = self.app_state.persistence();

        // Execute ConfigChangePluginV2 Before hook for Remove
        let operator = "anonymous";
        // These may be modified by Before plugins (parameter replacement, like Nacos)
        let mut data_id = data_id.to_string();
        let mut group = group.to_string();
        let mut tenant = tenant.to_string();
        if let Some(plugin_mgr) = self.app_state.try_plugin_manager() {
            let mut req = ConfigChangeRequest::new(
                &data_id,
                &group,
                &tenant,
                "",
                ConfigPointcut::Remove,
                ExecuteType::Before,
                operator,
            );
            req.client_ip = Some(src_ip.to_string());
            let resp = plugin_mgr.execute_config_change_v2(req).await;
            if !resp.allowed {
                let mut response = ConfigRemoveResponse::new();
                response.response.request_id = request_id;
                response.response.result_code = ResponseCode::Fail.code();
                response.response.error_code = error::SERVER_ERROR.code;
                response.response.success = false;
                response.response.message =
                    resp.message.unwrap_or_else(|| "plugin denied".to_string());
                return Ok(response.build_payload());
            }
            // Apply parameter replacement from Before plugins (Nacos ConfigChangeAspect pattern)
            if let Some(modified_req) = resp.request {
                data_id = modified_req.data_id;
                group = modified_req.group;
                tenant = modified_req.tenant;
            }
        }
        let data_id = data_id.as_str();
        let group = group.as_str();
        let tenant = tenant.as_str();

        match persistence
            .config_delete(data_id, group, tenant, tag, src_ip, src_user)
            .await
        {
            Ok(_) => {
                // Execute ConfigChangePluginV2 After hook for Remove
                if let Some(plugin_mgr) = self.app_state.try_plugin_manager() {
                    let mut req = ConfigChangeRequest::new(
                        data_id,
                        group,
                        tenant,
                        "",
                        ConfigPointcut::Remove,
                        ExecuteType::After,
                        operator,
                    );
                    req.client_ip = Some(src_ip.to_string());
                    let _ = plugin_mgr.execute_config_change_v2(req).await;
                }

                // Notify long-polling HTTP listeners about config removal
                self.config_change_notifier
                    .notify_change(tenant, group, data_id);

                // Notify fuzzy watchers and subscribers about config removal (non-blocking)
                {
                    let handler = self.clone();
                    let data_id = data_id.to_string();
                    let group = group.to_string();
                    let tenant = tenant.to_string();
                    let src_ip = src_ip.to_string();
                    let semaphore = CONFIG_PUSH_SEMAPHORE.clone();
                    tokio::spawn(async move {
                        let _permit = semaphore.acquire().await;
                        if let Err(e) = handler
                            .notify_fuzzy_watchers(&data_id, &group, &tenant, &src_ip)
                            .await
                        {
                            warn!("Failed to notify fuzzy watchers on config removal: {}", e);
                        }
                    });
                }

                // Broadcast config removal to other cluster nodes
                if let Some(ref ccm) = self.cluster_client_manager
                    && let Some(cm) = self.app_state.try_cluster_manager()
                    && !cm.is_standalone()
                {
                    let members: Vec<batata_api::model::Member> = cm
                        .all_members_extended()
                        .into_iter()
                        .map(|m| batata_api::model::MemberBuilder::new(m.ip, m.port).build())
                        .collect();
                    let sender = ClusterRequestSender::new(ccm.clone());
                    let data_id = data_id.to_string();
                    let group = group.to_string();
                    let tenant = tenant.to_string();
                    let last_modified = batata_common::datetime::Utc::now().timestamp_millis();
                    let semaphore = CONFIG_PUSH_SEMAPHORE.clone();
                    tokio::spawn(async move {
                        let _permit = semaphore.acquire().await;
                        sender
                            .broadcast_config_change(
                                &members,
                                &data_id,
                                &group,
                                &tenant,
                                last_modified,
                            )
                            .await;
                    });
                }

                let mut response = ConfigRemoveResponse::new();
                response.response.request_id = request_id;

                Ok(response.build_payload())
            }
            Err(e) => {
                let mut response = ConfigRemoveResponse::new();
                response.response.request_id = request_id;
                response.response.result_code = ResponseCode::Fail.code();
                response.response.error_code = error::SERVER_ERROR.code;
                response.response.success = false;
                response.response.message = e.to_string();

                Ok(response.build_payload())
            }
        }
    }

    fn can_handle(&self) -> &'static str {
        "ConfigRemoveRequest"
    }

    fn auth_requirement(&self) -> AuthRequirement {
        AuthRequirement::Write
    }

    fn sign_type(&self) -> &'static str {
        "config"
    }

    fn resource_type(&self) -> batata_core::ResourceType {
        batata_core::ResourceType::Config
    }

    fn resource_from_payload(
        &self,
        payload: &batata_api::grpc::Payload,
    ) -> Option<(GrpcResource, PermissionAction)> {
        let request = ConfigRemoveRequest::from(payload);
        let tenant = if request.config_request.tenant.is_empty() {
            "public"
        } else {
            &request.config_request.tenant
        };
        Some((
            GrpcResource::config(
                tenant,
                &request.config_request.group,
                &request.config_request.data_id,
            ),
            PermissionAction::Write,
        ))
    }
}

impl ConfigRemoveHandler {
    /// Notify both fuzzy watchers and regular subscribers about configuration removal
    async fn notify_fuzzy_watchers(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        _source_ip: &str,
    ) -> anyhow::Result<()> {
        // Notify fuzzy watchers
        let fuzzy_watchers = self
            .fuzzy_watch_manager
            .get_watchers_for_config(tenant, group, data_id);

        debug!(
            "[FUZZY-DIAG] get_watchers_for_config(tenant={}, group={}, dataId={}) → {} matches (total={})",
            tenant,
            group,
            data_id,
            fuzzy_watchers.len(),
            self.fuzzy_watch_manager.watcher_count()
        );

        if !fuzzy_watchers.is_empty() {
            // Build group key in Nacos GroupKey format: dataId+group+tenant
            let group_key = build_group_key(data_id, group, tenant);

            // Use DELETE_CONFIG for removal notifications
            let mut notification = ConfigFuzzyWatchChangeNotifyRequest::new();
            notification.group_key = group_key.clone();
            notification.change_type = "DELETE_CONFIG".to_string();
            let payload = notification.build_server_push_payload();

            info!(
                "Notifying {} fuzzy watchers for config removal: {}",
                fuzzy_watchers.len(),
                group_key
            );

            // Mark all watchers as received before sending
            for connection_id in &fuzzy_watchers {
                self.fuzzy_watch_manager
                    .mark_received(connection_id, &group_key);
            }

            // Push notification to all fuzzy watchers using batch API
            let sent = self
                .connection_manager
                .push_message_to_many(&fuzzy_watchers, payload)
                .await;

            info!(
                "Notified {}/{} fuzzy watchers for config removal: {}",
                sent,
                fuzzy_watchers.len(),
                group_key
            );
        }

        // Notify regular subscribers via ConfigSubscriptionService
        let config_key = batata_common::ConfigSubscriptionKey::new(data_id, group, tenant);
        let subscribers = self
            .app_state
            .config_subscriber_manager
            .get_subscribers(&config_key);

        if !subscribers.is_empty() {
            info!(
                "Notifying {} regular subscribers for config removal: {}@@{}@@{}",
                subscribers.len(),
                tenant,
                group,
                data_id
            );

            // Push notification to each subscriber in parallel.
            // Use subscriber's client_tenant so the SDK can match against its local cache.
            let futs: Vec<_> = subscribers
                .iter()
                .map(|subscriber| {
                    let cm = &self.connection_manager;
                    let p = config_change_push_payload(subscriber, data_id, group);
                    let cid = subscriber.connection_id.clone();
                    async move {
                        if !cm.push_message(&cid, p).await {
                            warn!(
                                "Failed to push config removal notification to connection {}",
                                cid
                            );
                        }
                    }
                })
                .collect();
            // Bound the fan-out so a config with many subscribers cannot open an
            // unbounded number of concurrent pushes.
            futures::stream::iter(futs)
                .buffer_unordered(MAX_CONCURRENT_CONFIG_PUSH_TASKS)
                .for_each(|_| std::future::ready(()))
                .await;

            // Update subscriber MD5 to empty to prevent duplicate notifications
            for subscriber in &subscribers {
                self.app_state.config_subscriber_manager.update_md5(
                    &subscriber.connection_id,
                    &config_key,
                    "",
                );
            }

            info!(
                "Notified {} regular subscribers for config removal: {}@@{}@@{}",
                subscribers.len(),
                tenant,
                group,
                data_id
            );
        }

        Ok(())
    }
}

/// Outcome of resolving the effective md5 for a listened config.
enum EffectiveMd5 {
    /// A matching gray (or formal) config with its server md5.
    Found(String),
    /// No config exists on the server ("null" sentinel).
    Missing,
    /// A persistence lookup failed; must never be reported as a change.
    LookupFailed,
}

/// Decide whether a batch-listen client should be told the config changed.
/// Kept pure so the DB-error / not-found / md5-mismatch decision matrix is
/// unit testable without an `AppState`.
fn is_config_changed_for_listen(
    effective: &EffectiveMd5,
    is_listen: bool,
    client_md5: &str,
) -> bool {
    match effective {
        EffectiveMd5::Found(server_md5) => client_md5 != server_md5,
        EffectiveMd5::Missing => {
            // Upstream ConfigCacheService.isUptodate() treats a missing config
            // as the "null" sentinel. A client that already knows there is
            // nothing to fetch (empty md5) must not be told "changed" again.
            is_listen && !client_md5.is_empty()
        }
        // A failed lookup must not emit a spurious "changed" push.
        EffectiveMd5::LookupFailed => false,
    }
}

// Handler for ConfigBatchListenRequest - batch listen for config changes
#[derive(Clone)]
/// `ConfigBatchListenHandler` data model.
pub struct ConfigBatchListenHandler {
    /// The `app_state` value.
    pub app_state: Arc<AppState>,
}

#[tonic::async_trait]
impl PayloadHandler for ConfigBatchListenHandler {
    async fn handle(&self, _connection: &Connection, payload: &Payload) -> Result<Payload, Status> {
        let request = ConfigBatchListenRequest::from(payload);
        let request_id = request.request_id();

        let tag_header = request.get_header("Vipserver-Tag").unwrap_or_default();
        if let Err((code, message)) = validate_grpc_tag_v1(&tag_header) {
            let mut response = ConfigChangeBatchListenResponse::new();
            response.response.request_id = request_id;
            response.response.result_code = ResponseCode::Fail.code();
            response.response.error_code = code;
            response.response.success = false;
            response.response.message = message;
            return Ok(response.build_payload());
        }

        let subscriber_manager = &self.app_state.config_subscriber_manager;
        let connection_id = &_connection.meta_info.connection_id;
        let client_ip = &_connection.meta_info.remote_ip;

        debug!(
            "ConfigBatchListen: listen={}, contexts={}, connection_id={}, client_ip={}",
            request.listen,
            request.config_listen_contexts.len(),
            connection_id,
            client_ip
        );

        // Build client labels once for gray matching. Upstream reads the
        // `Vipserver-Tag` header off the batch-listen request and passes it
        // into the gray matcher alongside client IP and connection labels.
        let mut labels = build_client_labels(_connection);
        if !tag_header.is_empty() {
            insert_tag_label(&mut labels, &tag_header);
        }

        // Phase 1: Register/unregister subscriptions (fast, in-memory DashMap ops)
        // and collect normalized contexts for DB queries.
        struct ListenContext<'a> {
            data_id: &'a str,
            group: &'a str,
            tenant: String,
            response_tenant: &'a str,
            client_md5: &'a str,
        }
        let mut contexts_to_check = Vec::with_capacity(request.config_listen_contexts.len());

        for ctx in &request.config_listen_contexts {
            let data_id = ctx.data_id.as_str();
            let group = ctx.group.as_str();
            let tenant = if ctx.tenant.is_empty() {
                "public".to_string()
            } else {
                ctx.tenant.clone()
            };
            let response_tenant = ctx.tenant.as_str();
            let client_md5 = ctx.md5.as_str();

            let config_key = batata_common::ConfigSubscriptionKey::new(data_id, group, &tenant);

            if request.listen {
                subscriber_manager.subscribe(
                    connection_id,
                    client_ip,
                    &config_key,
                    client_md5,
                    response_tenant,
                );
            } else {
                subscriber_manager.unsubscribe(connection_id, &config_key);
            }

            contexts_to_check.push(ListenContext {
                data_id,
                group,
                tenant,
                response_tenant,
                client_md5,
            });
        }

        // Phase 2: Check for changes in parallel using join_all
        let persistence_arc = self
            .app_state
            .persistence
            .as_ref()
            .ok_or_else(|| {
                warn!("ConfigBatchListen: persistence service not available");
                Status::unavailable("Persistence service not available")
            })?
            .clone();
        let is_listen = request.listen;
        let check_futs: Vec<_> = contexts_to_check
            .iter()
            .map(|ctx| {
                let p = persistence_arc.clone();
                let labels = labels.clone();
                let data_id = ctx.data_id.to_string();
                let group = ctx.group.to_string();
                let tenant = ctx.tenant.clone();
                let response_tenant = ctx.response_tenant.to_string();
                let client_md5 = ctx.client_md5.to_string();
                async move {
                    // Resolve the effective md5, short-circuiting the formal
                    // lookup when a gray config already answers the question.
                    // Persistences errors become LookupFailed so no spurious
                    // "changed" push is ever emitted for them.
                    let effective = match try_find_matching_gray_config(
                        p.as_ref(),
                        &data_id,
                        &group,
                        &tenant,
                        &labels,
                    )
                    .await
                    {
                        Ok(Some(matched)) => EffectiveMd5::Found(matched.md5),
                        Err(e) => {
                            warn!(
                                error = %e,
                                "ConfigBatchListen: gray config lookup failed, skipping change detection"
                            );
                            EffectiveMd5::LookupFailed
                        }
                        Ok(None) => match p.config_find_one(&data_id, &group, &tenant).await {
                            Ok(Some(config)) => EffectiveMd5::Found(config.md5),
                            Ok(None) => EffectiveMd5::Missing,
                            Err(e) => {
                                warn!(
                                    error = %e,
                                    "ConfigBatchListen: formal config lookup failed, skipping change detection"
                                );
                                EffectiveMd5::LookupFailed
                            }
                        },
                    };

                    if is_config_changed_for_listen(&effective, is_listen, &client_md5) {
                        Some(ConfigContext {
                            data_id,
                            group,
                            tenant: response_tenant,
                        })
                    } else {
                        None
                    }
                }
            })
            .collect();

        let changed_configs: Vec<ConfigContext> =
            join_all(check_futs).await.into_iter().flatten().collect();

        // Log changes (replicate original logging behavior)
        for ctx in &changed_configs {
            info!(
                "ConfigBatchListen: config changed for data_id={}, group={}, tenant={}",
                ctx.data_id, ctx.group, ctx.tenant
            );
        }

        debug!(
            "ConfigBatchListen: returning {} changed configs",
            changed_configs.len()
        );

        let mut response = ConfigChangeBatchListenResponse::new();
        response.response.request_id = request_id;
        response.changed_configs = changed_configs;

        Ok(response.build_payload())
    }

    fn can_handle(&self) -> &'static str {
        "ConfigBatchListenRequest"
    }

    fn auth_requirement(&self) -> AuthRequirement {
        AuthRequirement::Read
    }

    fn sign_type(&self) -> &'static str {
        "config"
    }

    fn resource_type(&self) -> batata_core::ResourceType {
        batata_core::ResourceType::Config
    }
}

// Handler for ConfigChangeNotifyRequest - notifies clients of config changes
// Note: This is typically a server-push request, handler acknowledges receipt
#[derive(Clone)]
/// `ConfigChangeNotifyHandler` data model.
pub struct ConfigChangeNotifyHandler {
    /// The `app_state` value.
    pub app_state: Arc<AppState>,
}

#[tonic::async_trait]
impl PayloadHandler for ConfigChangeNotifyHandler {
    async fn handle(
        &self,
        __connection: &Connection,
        payload: &Payload,
    ) -> Result<Payload, Status> {
        let request = ConfigChangeNotifyRequest::from(payload);
        let request_id = request.request_id();

        // This handler is for receiving acknowledgment from client
        // In server-side context, just acknowledge the request
        let mut response = ConfigChangeNotifyResponse::new();
        response.response.request_id = request_id;

        Ok(response.build_payload())
    }

    fn can_handle(&self) -> &'static str {
        "ConfigChangeNotifyRequest"
    }
}

// Handler for ConfigChangeClusterSyncRequest - syncs config changes across cluster nodes
#[derive(Clone)]
/// `ConfigChangeClusterSyncHandler` data model.
pub struct ConfigChangeClusterSyncHandler {
    /// The `app_state` value.
    pub app_state: Arc<AppState>,
    /// Fuzzy watch manager for notifying local fuzzy watchers
    pub fuzzy_watch_manager: Arc<ConfigFuzzyWatchManager>,
    /// Connection manager for pushing notifications to local clients
    pub connection_manager: Arc<dyn ClientConnectionManager>,
    /// Notifier for waking up long-polling HTTP listeners on config changes
    pub config_change_notifier: Arc<crate::service::notifier::ConfigChangeNotifier>,
}

#[tonic::async_trait]
impl PayloadHandler for ConfigChangeClusterSyncHandler {
    async fn handle(&self, _connection: &Connection, payload: &Payload) -> Result<Payload, Status> {
        let request = ConfigChangeClusterSyncRequest::from(payload);
        let request_id = request.request_id();

        let data_id = &request.config_request.data_id;
        let group = &request.config_request.group;
        let tenant = &request.config_request.tenant;
        let last_modified = request.last_modified;
        let gray_name = &request.gray_name;

        // Log the cluster sync event for observability
        info!(
            "Config cluster sync from {}: dataId={}, group={}, tenant={}, lastModified={}, grayName={}",
            _connection.meta_info.remote_ip, data_id, group, tenant, last_modified, gray_name
        );

        // In a distributed cluster, this notification indicates another node has
        // changed a config. Since we use a shared database, the change is already
        // persisted. This handler implements:
        // 1. Local cache invalidation
        // 2. Notification to local listeners via config subscriber manager
        // 3. Metrics/audit logging

        // Invalidate local read cache so followers don't serve stale data
        if let Some(persistence) = self.app_state.try_persistence() {
            persistence.invalidate_config_read_cache(data_id, group, tenant);
        }

        // Notify long-polling HTTP listeners about config change from cluster
        self.config_change_notifier
            .notify_change(tenant, group, data_id);

        // Notify config subscribers about change
        if let Err(e) = self
            .notify_config_change(
                data_id,
                group,
                tenant,
                gray_name.as_str(),
                _connection.meta_info.remote_ip.as_str(),
            )
            .await
        {
            warn!("Failed to notify config subscribers: {}", e);
        }

        let mut response = ConfigChangeClusterSyncResponse::new();
        response.response.request_id = request_id;

        Ok(response.build_payload())
    }

    fn can_handle(&self) -> &'static str {
        "ConfigChangeClusterSyncRequest"
    }

    fn auth_requirement(&self) -> AuthRequirement {
        AuthRequirement::Internal
    }

    fn sign_type(&self) -> &'static str {
        "internal"
    }

    fn resource_type(&self) -> batata_core::ResourceType {
        batata_core::ResourceType::Internal
    }
}

impl ConfigChangeClusterSyncHandler {
    /// Notify local config subscribers and fuzzy watchers about configuration changes
    /// received from another cluster node. Does NOT re-broadcast to avoid infinite loops.
    ///
    /// Note: `gray_name` is intentionally not used for subscriber filtering.
    /// Consistent with Nacos, all subscribers are notified regardless of gray type.
    /// Gray matching happens at query time when subscribers re-fetch the config.
    async fn notify_config_change(
        &self,
        data_id: &str,
        group: &str,
        tenant: &str,
        _gray_name: &str,
        source_ip: &str,
    ) -> anyhow::Result<()> {
        // Build the notification payload once for reuse
        let notification = ConfigChangeNotifyRequest::for_config(data_id, group, tenant);
        let payload = notification.build_server_push_payload();

        // Notify fuzzy watchers
        let fuzzy_watchers = self
            .fuzzy_watch_manager
            .get_watchers_for_config(tenant, group, data_id);

        debug!(
            "[FUZZY-DIAG] get_watchers_for_config(tenant={}, group={}, dataId={}) → {} matches (total={})",
            tenant,
            group,
            data_id,
            fuzzy_watchers.len(),
            self.fuzzy_watch_manager.watcher_count()
        );

        if !fuzzy_watchers.is_empty() {
            let group_key = ConfigFuzzyWatchPattern::build_group_key(tenant, group, data_id);

            info!(
                "Cluster sync: notifying {} fuzzy watchers for config change: {} (source: {})",
                fuzzy_watchers.len(),
                group_key,
                source_ip
            );

            // Mark all watchers as received first (cheap in-memory ops)
            for connection_id in &fuzzy_watchers {
                self.fuzzy_watch_manager
                    .mark_received(connection_id, &group_key);
            }
            // Batch push avoids N payload clones — last send moves instead of cloning
            self.connection_manager
                .push_message_to_many(&fuzzy_watchers, payload)
                .await;
        }

        // Notify regular subscribers via ConfigSubscriptionService.
        // Use each subscriber's original client_tenant so clients whose cache
        // key uses an empty tenant for the public namespace (Go SDK v2) can
        // match the pushed notification, mirroring the local publish path.
        let config_key = batata_common::ConfigSubscriptionKey::new(data_id, group, tenant);
        let subscribers = self
            .app_state
            .config_subscriber_manager
            .get_subscribers(&config_key);

        if !subscribers.is_empty() {
            info!(
                "Cluster sync: notifying {} regular subscribers for config change: {}@@{}@@{} (source: {})",
                subscribers.len(),
                tenant,
                group,
                data_id,
                source_ip
            );

            for (client_tenant, connection_ids) in
                group_subscriber_ids_by_client_tenant(&subscribers)
            {
                let payload = ConfigChangeNotifyRequest::for_config(data_id, group, &client_tenant)
                    .build_server_push_payload();
                self.connection_manager
                    .push_message_to_many(&connection_ids, payload)
                    .await;
            }
        }

        Ok(())
    }
}

// Handler for ConfigFuzzyWatchRequest - handles fuzzy pattern watch for configs
#[derive(Clone)]
/// `ConfigFuzzyWatchHandler` data model.
pub struct ConfigFuzzyWatchHandler {
    /// The `app_state` value.
    pub app_state: Arc<AppState>,
    /// The `fuzzy_watch_manager` value.
    pub fuzzy_watch_manager: Arc<ConfigFuzzyWatchManager>,
    /// The `connection_manager` value.
    pub connection_manager: Arc<dyn ClientConnectionManager>,
}

#[tonic::async_trait]
impl PayloadHandler for ConfigFuzzyWatchHandler {
    async fn handle(&self, _connection: &Connection, payload: &Payload) -> Result<Payload, Status> {
        let request = ConfigFuzzyWatchRequest::from(payload);
        let request_id = request.request_id();

        let connection_id = &_connection.meta_info.connection_id;
        let group_key_pattern = &request.group_key_pattern;
        let watch_type = &request.watch_type;

        // Register the fuzzy watch pattern for this connection
        match self
            .fuzzy_watch_manager
            .register_watch(connection_id, group_key_pattern, watch_type)
        {
            Ok(true) => {
                debug!(
                    "Registered config fuzzy watch for connection {}: pattern={}, type={}",
                    connection_id, group_key_pattern, watch_type
                );
            }
            Ok(false) => {
                // Invalid pattern, ignored
            }
            Err(e) => {
                warn!(
                    "Config fuzzy watch registration rejected for connection {}: {}",
                    connection_id, e
                );
                return Err(Status::resource_exhausted(e.to_string()));
            }
        }

        // Mark received group keys as already sent to client
        self.fuzzy_watch_manager
            .mark_received_batch(connection_id, &request.received_group_keys);

        // Initial sync: send existing matching configs to client via push
        if request.initializing && request.watch_type == "WATCH" {
            let pattern = ConfigFuzzyWatchPattern::from_group_key_pattern(group_key_pattern);
            if let Some(pat) = pattern {
                let persistence = self.app_state.persistence();
                // Find all configs matching the pattern's namespace
                match persistence.config_find_by_namespace(&pat.namespace).await {
                    Ok(configs) => {
                        let conn_id = connection_id.to_string();
                        let cm = self.connection_manager.clone();
                        // Build all INIT notifications up front, then push them
                        // with bounded concurrency instead of awaiting each send
                        // sequentially.
                        let payloads: Vec<_> = configs
                            .iter()
                            .filter(|config| {
                                pat.matches(&pat.namespace, &config.group, &config.data_id)
                            })
                            .map(|config| {
                                let group_key =
                                    build_group_key(&config.data_id, &config.group, &pat.namespace);
                                let mut notification = ConfigFuzzyWatchChangeNotifyRequest::new();
                                notification.group_key = group_key;
                                notification.change_type = "ADD_CONFIG".to_string();
                                notification.build_server_push_payload()
                            })
                            .collect();

                        futures::stream::iter(payloads.into_iter().map(move |payload| {
                            let cm = cm.clone();
                            let conn_id = conn_id.clone();
                            async move {
                                cm.push_message(&conn_id, payload).await;
                            }
                        }))
                        .buffer_unordered(MAX_CONCURRENT_CONFIG_PUSH_TASKS)
                        .for_each(|_| std::future::ready(()))
                        .await;
                    }
                    Err(e) => {
                        warn!(
                            error = %e,
                            "Config fuzzy watch init: failed to load configs for namespace"
                        );
                    }
                }
            }

            // Send init finish notification so SDK's Future completes
            let mut finish_req = ConfigFuzzyWatchSyncRequest::new();
            finish_req.group_key_pattern = group_key_pattern.to_string();
            finish_req.sync_type = "FINISH_FUZZY_WATCH_INIT_NOTIFY".to_string();
            let finish_payload = finish_req.build_server_push_payload();
            self.connection_manager
                .push_message(connection_id, finish_payload)
                .await;
        }

        let mut response = ConfigFuzzyWatchResponse::new();
        response.response.request_id = request_id;

        Ok(response.build_payload())
    }

    fn can_handle(&self) -> &'static str {
        "ConfigFuzzyWatchRequest"
    }

    fn auth_requirement(&self) -> AuthRequirement {
        AuthRequirement::Read
    }

    fn sign_type(&self) -> &'static str {
        "config"
    }

    fn resource_type(&self) -> batata_core::ResourceType {
        batata_core::ResourceType::Config
    }
}

// Handler for ConfigFuzzyWatchChangeNotifyRequest - notifies fuzzy watch changes
#[derive(Clone)]
/// `ConfigFuzzyWatchChangeNotifyHandler` data model.
pub struct ConfigFuzzyWatchChangeNotifyHandler {
    /// The `app_state` value.
    pub app_state: Arc<AppState>,
}

#[tonic::async_trait]
impl PayloadHandler for ConfigFuzzyWatchChangeNotifyHandler {
    async fn handle(
        &self,
        __connection: &Connection,
        payload: &Payload,
    ) -> Result<Payload, Status> {
        let request = ConfigFuzzyWatchChangeNotifyRequest::from(payload);
        let request_id = request.request_id();

        let mut response = ConfigFuzzyWatchChangeNotifyResponse::new();
        response.response.request_id = request_id;

        Ok(response.build_payload())
    }

    fn can_handle(&self) -> &'static str {
        "ConfigFuzzyWatchChangeNotifyRequest"
    }
}

// Handler for ConfigFuzzyWatchSyncRequest - syncs fuzzy watch state
#[derive(Clone)]
/// `ConfigFuzzyWatchSyncHandler` data model.
pub struct ConfigFuzzyWatchSyncHandler {
    /// The `app_state` value.
    pub app_state: Arc<AppState>,
    /// The `fuzzy_watch_manager` value.
    pub fuzzy_watch_manager: Arc<ConfigFuzzyWatchManager>,
}

#[tonic::async_trait]
impl PayloadHandler for ConfigFuzzyWatchSyncHandler {
    async fn handle(&self, _connection: &Connection, payload: &Payload) -> Result<Payload, Status> {
        let request = ConfigFuzzyWatchSyncRequest::from(payload);
        let request_id = request.request_id();

        let connection_id = &_connection.meta_info.connection_id;
        let group_key_pattern = &request.group_key_pattern;
        let sync_type = &request.sync_type;

        // Register the pattern if not already registered
        match self
            .fuzzy_watch_manager
            .register_watch(connection_id, group_key_pattern, sync_type)
        {
            Ok(_) => {}
            Err(e) => {
                warn!(
                    "Config fuzzy watch sync registration rejected for connection {}: {}",
                    connection_id, e
                );
                return Err(Status::resource_exhausted(e.to_string()));
            }
        }

        debug!(
            "Config fuzzy watch sync for connection {}: pattern={}, sync_type={}, batch={}/{}",
            connection_id, group_key_pattern, sync_type, request.current_batch, request.total_batch
        );

        let mut response = ConfigFuzzyWatchSyncResponse::new();
        response.response.request_id = request_id;

        Ok(response.build_payload())
    }

    fn can_handle(&self) -> &'static str {
        "ConfigFuzzyWatchSyncRequest"
    }

    fn auth_requirement(&self) -> AuthRequirement {
        AuthRequirement::Internal
    }

    fn sign_type(&self) -> &'static str {
        "internal"
    }

    fn resource_type(&self) -> batata_core::ResourceType {
        batata_core::ResourceType::Internal
    }
}

// Handler for ClientConfigMetricRequest - collects client config metrics
#[derive(Clone)]
/// `ClientConfigMetricHandler` data model.
pub struct ClientConfigMetricHandler {
    /// The `app_state` value.
    pub app_state: Arc<AppState>,
    /// The `fuzzy_watch_manager` value.
    pub fuzzy_watch_manager: Arc<ConfigFuzzyWatchManager>,
}

#[tonic::async_trait]
impl PayloadHandler for ClientConfigMetricHandler {
    async fn handle(
        &self,
        __connection: &Connection,
        payload: &Payload,
    ) -> Result<Payload, Status> {
        let request = ClientConfigMetricRequest::from(payload);
        let request_id = request.request_id();

        let mut response = ClientConfigMetricResponse::new();
        response.response.request_id = request_id;

        // Populate metrics based on request.metrics_keys
        for metric_key in &request.metrics_keys {
            let value = match metric_key.key.as_str() {
                "fuzzyWatcherCount" => {
                    Some(serde_json::json!(self.fuzzy_watch_manager.watcher_count()))
                }
                "fuzzyPatternCount" => {
                    Some(serde_json::json!(self.fuzzy_watch_manager.pattern_count()))
                }
                _ => None,
            };
            if let Some(v) = value {
                response.metrics.insert(metric_key.key.clone(), v);
            }
        }

        Ok(response.build_payload())
    }

    fn can_handle(&self) -> &'static str {
        "ClientConfigMetricRequest"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Upstream #16051: a namespace-transfer subscriber (empty tenant) and a
    /// `public` subscriber on the same config must each receive their own
    /// tenant in the push, never a value mutated by an earlier iteration.
    #[test]
    fn test_config_change_push_uses_each_subscriber_tenant() {
        let empty_tenant = ConfigSubscriberInfo {
            connection_id: "conn-empty".to_string(),
            client_ip: "127.0.0.1".to_string(),
            md5: "md5-1".to_string(),
            client_tenant: String::new(),
        };
        let public_tenant = ConfigSubscriberInfo {
            connection_id: "conn-public".to_string(),
            client_ip: "127.0.0.2".to_string(),
            md5: "md5-2".to_string(),
            client_tenant: "public".to_string(),
        };

        let first = ConfigChangeNotifyRequest::from(&config_change_push_payload(
            &empty_tenant,
            "app.yaml",
            "DEFAULT_GROUP",
        ));
        let second = ConfigChangeNotifyRequest::from(&config_change_push_payload(
            &public_tenant,
            "app.yaml",
            "DEFAULT_GROUP",
        ));

        assert_eq!(first.tenant, "");
        assert_eq!(second.tenant, "public");
        assert_eq!(first.data_id, "app.yaml");
        assert_eq!(second.group, "DEFAULT_GROUP");
    }

    /// Cluster-sync notifications must preserve every subscriber's original
    /// client_tenant (including empty public-namespace Go SDK tenants), not
    /// the normalized `public` tenant used to look up subscribers.
    #[test]
    fn test_cluster_sync_groups_subscribers_by_original_client_tenant() {
        let subscribers = vec![
            ConfigSubscriberInfo {
                connection_id: "conn-empty".to_string(),
                client_ip: "127.0.0.1".to_string(),
                md5: "md5-1".to_string(),
                client_tenant: String::new(),
            },
            ConfigSubscriberInfo {
                connection_id: "conn-public".to_string(),
                client_ip: "127.0.0.2".to_string(),
                md5: "md5-2".to_string(),
                client_tenant: "public".to_string(),
            },
            ConfigSubscriberInfo {
                connection_id: "conn-empty-2".to_string(),
                client_ip: "127.0.0.3".to_string(),
                md5: "md5-3".to_string(),
                client_tenant: String::new(),
            },
        ];

        let grouped = group_subscriber_ids_by_client_tenant(&subscribers);
        assert_eq!(grouped.len(), 2);
        assert_eq!(
            grouped.get(""),
            Some(&vec!["conn-empty".to_string(), "conn-empty-2".to_string()])
        );
        assert_eq!(
            grouped.get("public"),
            Some(&vec!["conn-public".to_string()])
        );

        for client_tenant in grouped.keys() {
            let payload =
                ConfigChangeNotifyRequest::for_config("app.yaml", "DEFAULT_GROUP", client_tenant)
                    .build_server_push_payload();
            let request = ConfigChangeNotifyRequest::from(&payload);
            assert_eq!(&request.tenant, client_tenant);
            assert_eq!(request.data_id, "app.yaml");
            assert_eq!(request.group, "DEFAULT_GROUP");
        }
    }

    fn sample_query_response() -> ConfigQueryResponse {
        let mut response = ConfigQueryResponse::new();
        response.response.request_id = "req-1".to_string();
        response.content = "key=value".to_string();
        response.md5 = "md5-1".to_string();
        response.content_type = "properties".to_string();
        response.encrypted_data_key = "edk-1".to_string();
        response.last_modified = 1234;
        response
    }

    #[test]
    fn test_conditional_get_requires_matching_nonblank_md5() {
        // No local MD5: unconditional query, GA never returns 304.
        assert!(!apply_conditional_get(&mut sample_query_response(), ""));
        // No server MD5: never claim a match.
        let mut without_md5 = sample_query_response();
        without_md5.md5.clear();
        assert!(!apply_conditional_get(&mut without_md5, "md5-1"));
        // Mismatch: full response must be returned.
        assert!(!apply_conditional_get(
            &mut sample_query_response(),
            "md5-2"
        ));
        assert!(apply_conditional_get(&mut sample_query_response(), "md5-1"));
    }

    #[test]
    fn test_conditional_get_304_response_shape() {
        let response = finalize_config_query_response(sample_query_response(), "md5-1");

        assert_eq!(
            response.response.result_code,
            ResponseCode::Fail.code(),
            "GA setErrorInfo marks a FAIL result so Java clients get NOT_MODIFIED"
        );
        assert_eq!(
            response.response.error_code,
            ConfigQueryResponse::CONFIG_NOT_MODIFIED
        );
        assert!(!response.response.success);
        assert_eq!(
            response.response.message,
            "config not modified, use local cache"
        );
        assert!(
            response.content.is_empty(),
            "304 must not carry config content"
        );
        assert!(
            response.encrypted_data_key.is_empty(),
            "GA buildNotModifiedResponse does not set encryptedDataKey"
        );
        // Metadata survives so the client can rebuild ConfigQueryResult.
        assert_eq!(response.md5, "md5-1");
        assert_eq!(response.content_type, "properties");
        assert_eq!(response.last_modified, 1234);
        assert_eq!(response.response.request_id, "req-1");
    }

    #[test]
    fn test_conditional_get_mismatch_keeps_full_response() {
        let response = finalize_config_query_response(sample_query_response(), "md5-2");

        assert_eq!(response.response.result_code, ResponseCode::Success.code());
        assert!(response.response.success);
        assert_eq!(response.response.error_code, 0);
        assert_eq!(response.content, "key=value");
        assert_eq!(response.encrypted_data_key, "edk-1");
        assert_eq!(response.md5, "md5-1");
    }

    /// The 304 guard is only real if both successful query branches consume it
    /// and the wire field is actually read. Removing either call site, or
    /// leaving `localMd5` bound-but-ignored, must turn this test red.
    #[test]
    fn test_conditional_get_is_wired_into_both_query_branches() {
        const SOURCE: &str = include_str!("config_handler.rs");
        // Split the needles so this test does not count its own source text.
        const CALL: &str = concat!("finalize_config_query_response", "(response, &local_md5)");
        const BINDING: &str = concat!("let local_md5 = request.local_md5", ".clone();");
        assert_eq!(
            SOURCE.matches(CALL).count(),
            2,
            "gray and formal query branches must both apply the 304 guard"
        );
        assert_eq!(
            SOURCE.matches(BINDING).count(),
            1,
            "ConfigQueryRequest.localMd5 must be read by the handler"
        );
    }

    // Mutant-checkable for finding 12: a DB error (LookupFailed) must never be
    // reported as a change, and the missing-config sentinel must not fire for
    // an empty client md5. Also covers the success paths (md5 match / mismatch).
    #[test]
    fn test_is_config_changed_for_listen_md5_paths() {
        assert!(is_config_changed_for_listen(
            &EffectiveMd5::Found("new-md5".to_string()),
            true,
            "old-md5",
        ));
        assert!(!is_config_changed_for_listen(
            &EffectiveMd5::Found("same-md5".to_string()),
            true,
            "same-md5",
        ));
    }

    #[test]
    fn test_is_config_changed_for_listen_error_never_changes() {
        assert!(!is_config_changed_for_listen(
            &EffectiveMd5::LookupFailed,
            true,
            "anything",
        ));
        assert!(!is_config_changed_for_listen(
            &EffectiveMd5::LookupFailed,
            false,
            "",
        ));
    }

    #[test]
    fn test_is_config_changed_for_listen_missing_sentinel() {
        // A listen client with a non-empty md5 must be told about a missing config.
        assert!(is_config_changed_for_listen(
            &EffectiveMd5::Missing,
            true,
            "stale-md5",
        ));
        // A client that already knows nothing exists must not be told "changed".
        assert!(!is_config_changed_for_listen(
            &EffectiveMd5::Missing,
            true,
            ""
        ));
        // Non-listen requests never report a missing config as changed.
        assert!(!is_config_changed_for_listen(
            &EffectiveMd5::Missing,
            false,
            "stale-md5",
        ));
    }

    // Mutant-checkable for the shared bound (finding 13): the semaphore must
    // reject any push task beyond MAX_CONCURRENT_CONFIG_PUSH_TASKS and grant
    // permits again once released.
    #[test]
    fn test_config_push_semaphore_enforces_cap() {
        let mut permits = Vec::with_capacity(MAX_CONCURRENT_CONFIG_PUSH_TASKS);
        for _ in 0..MAX_CONCURRENT_CONFIG_PUSH_TASKS {
            permits.push(
                CONFIG_PUSH_SEMAPHORE
                    .clone()
                    .try_acquire_owned()
                    .expect("permit within the cap must be available"),
            );
        }
        assert!(
            CONFIG_PUSH_SEMAPHORE.clone().try_acquire_owned().is_err(),
            "a push task beyond the cap must be rejected"
        );
        drop(permits);
        assert!(
            CONFIG_PUSH_SEMAPHORE.clone().try_acquire_owned().is_ok(),
            "permits must be reusable after the in-flight tasks finish"
        );
    }

    #[test]
    fn test_fuzzy_watch_md5_uses_shared_persistence_helper() {
        // Both persistence publishes and the fuzzy-watch notification must
        // derive the digest from the same helper (no duplicated Md5::digest).
        let source = include_str!("config_handler.rs");
        assert!(
            source.contains("batata_persistence::content_md5(content)"),
            "fuzzy-watch path must call the shared MD5 helper"
        );
        // Split the needle so the source guard does not match its own text.
        let duplicate_needle = "md5".to_string() + "::Md5::digest";
        assert!(
            !source.contains(&duplicate_needle),
            "duplicate MD5 computation must not reappear in the handler"
        );
        assert_eq!(
            batata_persistence::content_md5("key=value"),
            "ef176a6c424f954fa42d4cde03949897"
        );
    }

    #[test]
    fn test_grpc_publish_validation_matches_upstream_param_order() {
        // ParamUtils.checkParam(dataId, group, "datumId", content)
        assert_eq!(
            validate_grpc_publish_params("", "G", "c", 100, ""),
            Err((20002, "invalid dataId : ".to_string()))
        );
        assert_eq!(validate_grpc_publish_params("d", "G", "c", 100, ""), Ok(()));
        assert_eq!(
            validate_grpc_publish_params("d", "bad group", "c", 100, ""),
            Err((20002, "invalid group : bad group".to_string()))
        );
        assert_eq!(
            validate_grpc_publish_params("d", "G", "   ", 100, ""),
            Err((20002, "content is blank :    ".to_string()))
        );
        assert_eq!(
            validate_grpc_publish_params("d", "G", "12345", 4, ""),
            Err((20002, "invalid content, over 4".to_string()))
        );
        // ParamUtils.checkParam(tag) maps IllegalArgumentException to 400.
        assert_eq!(
            validate_grpc_publish_params("d", "G", "c", 100, "bad tag"),
            Err((400, "invalid tag : bad tag".to_string()))
        );
        assert_eq!(
            validate_grpc_publish_params("d", "G", "c", 100, &"a".repeat(17)),
            Err((400, "too long tag, over 16".to_string()))
        );
        // Unicode letters are valid (Character.isLetterOrDigit), and the tag
        // length check counts UTF-16 units rather than bytes.
        assert_eq!(
            validate_grpc_publish_params("d", "G", "c", 100, "汉汉汉汉"),
            Ok(())
        );
        assert_eq!(
            validate_grpc_publish_params("d", "G", "c", 100, &"汉".repeat(17)),
            Err((400, "too long tag, over 16".to_string()))
        );
    }

    #[test]
    fn test_grpc_query_validation_matches_upstream_check_param() {
        assert_eq!(validate_grpc_query_params("d", "G", "public"), Ok(()));
        assert_eq!(
            validate_grpc_query_params("../x", "G", "public"),
            Err((20002, "invalid dataId : ../x".to_string()))
        );
        assert_eq!(
            validate_grpc_query_params("d", "..", "public"),
            Err((20002, "invalid group : ..".to_string()))
        );
        assert_eq!(
            validate_grpc_query_params("d", "G", "bad namespace"),
            Err((20002, "invalid namespaceId".to_string()))
        );
        assert_eq!(
            validate_grpc_query_params("d", "G", &"n".repeat(129)),
            Err((20002, "too long namespaceId, over 128".to_string()))
        );
    }

    #[test]
    fn test_grpc_remove_and_listen_validation_match_upstream() {
        assert_eq!(
            validate_grpc_remove_params("d", "G", "public", "canary"),
            Ok(())
        );
        assert_eq!(
            validate_grpc_remove_params("d", "G", "bad tenant", ""),
            Err((400, "invalid tenant".to_string()))
        );
        assert_eq!(
            validate_grpc_remove_params("d", "G", &"t".repeat(129), ""),
            Err((400, "too long tenant, over 128".to_string()))
        );
        assert_eq!(
            validate_grpc_remove_params("", "G", "public", ""),
            Err((20002, "invalid dataId : ".to_string()))
        );
        assert_eq!(
            validate_grpc_remove_params("d", "G", "public", "bad tag"),
            Err((400, "invalid tag : bad tag".to_string()))
        );
        // ConfigChangeBatchListenRequestHandler calls ParamUtils.checkParam
        // (v1) outside a response-typed catch; the acceptor builds an
        // ErrorResponse with ResponseCode.FAIL (500).
        assert_eq!(validate_grpc_tag_v1("canary"), Ok(()));
        assert_eq!(
            validate_grpc_tag_v1("bad tag"),
            Err((500, "invalid tag : bad tag".to_string()))
        );
        assert_eq!(
            validate_grpc_tag_v1(&"a".repeat(17)),
            Err((500, "too long tag, over 16".to_string()))
        );
    }

    #[test]
    fn test_cas_publish_error_message_matches_upstream() {
        assert_eq!(
            cas_publish_error_message("CAS conflict: expected md5=a, actual md5=b", false),
            "Cas publish fail, server md5 may have changed."
        );
        assert_eq!(
            cas_publish_error_message("CAS conflict: config does not exist", true),
            "Cas publish gray config fail, server md5 may have changed."
        );
        assert_eq!(cas_publish_error_message("disk full", false), "disk full");
    }
}
