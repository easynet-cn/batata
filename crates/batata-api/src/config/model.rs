//! Configuration management API models
//!
//! This module defines request/response models for configuration management operations.

use std::collections::{HashMap, HashSet};

use prost_types::Any;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::{
    grpc::Payload,
    model::CONFIG_MODULE,
    remote::model::{Request, RequestTrait, Response, ResponseCode, ResponseTrait, ServerRequest},
};

fn serialize_config_module<S>(_: &str, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(CONFIG_MODULE)
}

fn deserialize_config_module<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    // Must consume the token from the deserializer to advance the parser position
    let _: serde::de::IgnoredAny = serde::Deserialize::deserialize(deserializer)?;
    Ok(CONFIG_MODULE.to_string())
}

fn default_listen_true() -> bool {
    true
}

/// Base configuration request structure
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigRequest {
    #[serde(flatten)]
    /// The `request` field.
    pub request: Request,
    /// The `data_id` field.
    pub data_id: String,
    /// The `group` field.
    pub group: String,
    /// The `tenant` field.
    pub tenant: String,
    #[serde(
        serialize_with = "serialize_config_module",
        deserialize_with = "deserialize_config_module"
    )]
    module: String,
}

impl ConfigRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            request: Request::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(base ConfigRequest, request);

/// Configuration clone information
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigCloneInfo {
    /// The `config_id` field.
    ///
    /// Upstream binds this as a Java `Long`, which Jackson also accepts as a
    /// numeric string (the value normally comes from `ConfigBasicInfo.id`).
    #[serde(with = "crate::serde_ext::flex_i64")]
    pub config_id: i64,
    /// The `target_group_name` field (optional upstream, null means keep group).
    #[serde(default)]
    pub target_group_name: String,
    /// The `target_data_id` field (optional upstream, null means keep dataId).
    #[serde(default)]
    pub target_data_id: String,
}

/// Configuration listener information
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigListenerInfo {
    /// The `query_type` field.
    pub query_type: String,
    /// The `listeners_status` field.
    pub listeners_status: HashMap<String, String>,
}

impl ConfigListenerInfo {
    /// The `QUERY_TYPE_CONFIG` constant.
    pub const QUERY_TYPE_CONFIG: &str = "config";
    /// The `QUERY_TYPE_IP` constant.
    pub const QUERY_TYPE_IP: &str = "ip";
}

/// Policy for handling same configuration during import
#[derive(Default)]
pub enum SameConfigPolicy {
    #[default]
    /// The `variant` variant.
    Abort,
    /// The `variant` variant.
    Skip,
    /// The `variant` variant.
    Overwrite,
}

impl SameConfigPolicy {
    /// The `as_str` method.
    pub fn as_str(self) -> &'static str {
        match self {
            SameConfigPolicy::Abort => "ABORT",
            SameConfigPolicy::Skip => "SKIP",
            SameConfigPolicy::Overwrite => "OVERWRITE",
        }
    }
}

impl std::str::FromStr for SameConfigPolicy {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "ABORT" => Ok(SameConfigPolicy::Abort),
            "SKIP" => Ok(SameConfigPolicy::Skip),
            "OVERWRITE" => Ok(SameConfigPolicy::Overwrite),
            _ => Err(format!("Invalid same config policy: {}", s)),
        }
    }
}

/// Configuration listen context
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigListenContext {
    /// The `group` field.
    pub group: String,
    /// The `md5` field.
    pub md5: String,
    /// The `data_id` field.
    pub data_id: String,
    /// The `tenant` field.
    pub tenant: String,
}

/// Batch listen request for configuration changes
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigBatchListenRequest {
    #[serde(flatten)]
    /// The `config_request` field.
    pub config_request: ConfigRequest,
    #[serde(default = "default_listen_true")]
    /// The `listen` field.
    pub listen: bool,
    /// The `config_listen_contexts` field.
    pub config_listen_contexts: Vec<ConfigListenContext>,
}

impl ConfigBatchListenRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            config_request: ConfigRequest::new(),
            listen: true,
            config_listen_contexts: Vec::new(),
        }
    }
}

impl_request_trait!(ConfigBatchListenRequest, config_request);

impl From<&Payload> for ConfigBatchListenRequest {
    fn from(value: &Payload) -> Self {
        ConfigBatchListenRequest::from_payload(value)
    }
}

/// Request to publish configuration
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigPublishRequest {
    #[serde(flatten)]
    /// The `config_request` field.
    pub config_request: ConfigRequest,
    /// The `content` field.
    pub content: String,
    /// The `cas_md5` field.
    pub cas_md5: String,
    /// The `addition_map` field.
    pub addition_map: HashMap<String, String>,
}

impl ConfigPublishRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            config_request: ConfigRequest::new(),
            addition_map: HashMap::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(ConfigPublishRequest, config_request);

impl From<&Payload> for ConfigPublishRequest {
    fn from(value: &Payload) -> Self {
        ConfigPublishRequest::from_payload(value)
    }
}

/// Request to query configuration
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigQueryRequest {
    #[serde(flatten)]
    /// The `config_request` field.
    pub config_request: ConfigRequest,
    /// The `tag` field.
    pub tag: String,
    /// Local cached MD5 for the GA 3.3.0 304 conditional GET.
    ///
    /// Serialized on the gRPC wire as `localMd5`. Empty means an unconditional
    /// query: older servers and older clients simply omit the field.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub local_md5: String,
}

impl ConfigQueryRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            config_request: ConfigRequest::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(ConfigQueryRequest, config_request);

impl From<&Payload> for ConfigQueryRequest {
    fn from(value: &Payload) -> Self {
        ConfigQueryRequest::from_payload(value)
    }
}

/// Request to remove configuration
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigRemoveRequest {
    #[serde(flatten)]
    /// The `config_request` field.
    pub config_request: ConfigRequest,
    /// The `tag` field.
    pub tag: String,
}

impl ConfigRemoveRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            config_request: ConfigRequest::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(ConfigRemoveRequest, config_request);

impl From<&Payload> for ConfigRemoveRequest {
    fn from(value: &Payload) -> Self {
        ConfigRemoveRequest::from_payload(value)
    }
}

/// Base fuzzy watch notify request
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FuzzyWatchNotifyRequest {
    #[serde(flatten)]
    /// The `server_request` field.
    pub server_request: ServerRequest,
    #[serde(
        serialize_with = "serialize_config_module",
        deserialize_with = "deserialize_config_module"
    )]
    module: String,
}

impl FuzzyWatchNotifyRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            server_request: ServerRequest::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(base FuzzyWatchNotifyRequest, server_request);

/// Configuration fuzzy watch change notify request
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigFuzzyWatchChangeNotifyRequest {
    #[serde(flatten)]
    /// The `fuzzy_watch_notify_request` field.
    pub fuzzy_watch_notify_request: FuzzyWatchNotifyRequest,
    /// The `group_key` field.
    pub group_key: String,
    /// The `change_type` field.
    pub change_type: String,
}

impl ConfigFuzzyWatchChangeNotifyRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            fuzzy_watch_notify_request: FuzzyWatchNotifyRequest::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(
    ConfigFuzzyWatchChangeNotifyRequest,
    fuzzy_watch_notify_request
);

impl From<&Payload> for ConfigFuzzyWatchChangeNotifyRequest {
    fn from(value: &Payload) -> Self {
        ConfigFuzzyWatchChangeNotifyRequest::from_payload(value)
    }
}

/// Context for fuzzy watch sync
#[derive(Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Context {
    /// The `group_key` field.
    pub group_key: String,
    /// Named `changedType` in the upstream Java SDK; omitted during initial
    /// sync, and `changeType` was the older batata wire spelling.
    #[serde(rename = "changedType", alias = "changeType")]
    pub change_type: String,
}

/// Configuration fuzzy watch sync request
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigFuzzyWatchSyncRequest {
    #[serde(flatten)]
    /// The `fuzzy_watch_notify_request` field.
    pub fuzzy_watch_notify_request: FuzzyWatchNotifyRequest,
    /// The `group_key_pattern` field.
    pub group_key_pattern: String,
    /// The `sync_type` field.
    pub sync_type: String,
    /// The `total_batch` field.
    pub total_batch: i32,
    /// The `current_batch` field.
    pub current_batch: i32,
    /// The `contexts` field.
    pub contexts: HashSet<Context>,
}

impl ConfigFuzzyWatchSyncRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            fuzzy_watch_notify_request: FuzzyWatchNotifyRequest::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(ConfigFuzzyWatchSyncRequest, fuzzy_watch_notify_request);

impl From<&Payload> for ConfigFuzzyWatchSyncRequest {
    fn from(value: &Payload) -> Self {
        ConfigFuzzyWatchSyncRequest::from_payload(value)
    }
}

/// Metrics key for client config metrics
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricsKey {
    /// The `type` field.
    pub r#type: String,
    /// The `key` field.
    pub key: String,
}

impl MetricsKey {
    /// The `CACHE_DATA` constant.
    pub const CACHE_DATA: &str = "cacheData";
    /// The `SNAPSHOT_DATA` constant.
    pub const SNAPSHOT_DATA: &str = "snapshotData";

    /// Creates a new instance.
    pub fn new() -> Self {
        MetricsKey::default()
    }
}

/// Client configuration metric request
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClientConfigMetricRequest {
    #[serde(flatten)]
    /// The `server_request` field.
    pub server_request: ServerRequest,
    /// The `metrics_keys` field.
    pub metrics_keys: Vec<MetricsKey>,
    #[serde(
        serialize_with = "serialize_config_module",
        deserialize_with = "deserialize_config_module"
    )]
    module: String,
}

impl ClientConfigMetricRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            server_request: ServerRequest::new(),
            metrics_keys: Vec::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(ClientConfigMetricRequest, server_request);

impl From<&Payload> for ClientConfigMetricRequest {
    fn from(value: &Payload) -> Self {
        ClientConfigMetricRequest::from_payload(value)
    }
}

/// Configuration change notify request
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigChangeNotifyRequest {
    #[serde(flatten)]
    /// The `server_request` field.
    pub server_request: ServerRequest,
    /// The `data_id` field.
    pub data_id: String,
    /// The `group` field.
    pub group: String,
    /// The `tenant` field.
    pub tenant: String,
    #[serde(
        serialize_with = "serialize_config_module",
        deserialize_with = "deserialize_config_module"
    )]
    module: String,
}

impl ConfigChangeNotifyRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            server_request: ServerRequest::new(),
            ..Default::default()
        }
    }

    /// Create a new config change notification for a specific config
    pub fn for_config(data_id: &str, group: &str, tenant: &str) -> Self {
        Self {
            server_request: ServerRequest::new(),
            data_id: data_id.to_string(),
            group: group.to_string(),
            tenant: tenant.to_string(),
            module: "config".to_string(),
        }
    }
}

impl_request_trait!(ConfigChangeNotifyRequest, server_request);

impl From<&Payload> for ConfigChangeNotifyRequest {
    fn from(value: &Payload) -> Self {
        ConfigChangeNotifyRequest::from_payload(value)
    }
}

/// Configuration fuzzy watch request
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigFuzzyWatchRequest {
    /// The `request` field.
    pub request: Request,
    /// The `group_key_pattern` field.
    pub group_key_pattern: String,
    #[serde(default)]
    /// The `received_group_keys` field.
    pub received_group_keys: HashSet<String>,
    /// The `watch_type` field.
    pub watch_type: String,
    /// Jackson serializes Java `boolean isInitializing` as `initializing` (strips `is` prefix)
    #[serde(default, alias = "isInitializing")]
    pub initializing: bool,
    #[serde(
        serialize_with = "serialize_config_module",
        deserialize_with = "deserialize_config_module"
    )]
    module: String,
}

impl ConfigFuzzyWatchRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            request: Request::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(ConfigFuzzyWatchRequest, request);

impl From<&Payload> for ConfigFuzzyWatchRequest {
    fn from(value: &Payload) -> Self {
        ConfigFuzzyWatchRequest::from_payload(value)
    }
}

/// Request for syncing configuration changes across cluster nodes
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigChangeClusterSyncRequest {
    #[serde(flatten)]
    /// The `config_request` field.
    pub config_request: ConfigRequest,
    /// The `last_modified` field.
    pub last_modified: i64,
    /// The `gray_name` field.
    pub gray_name: String,
}

impl ConfigChangeClusterSyncRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            config_request: ConfigRequest::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(ConfigChangeClusterSyncRequest, config_request);

impl From<&Payload> for ConfigChangeClusterSyncRequest {
    fn from(value: &Payload) -> Self {
        ConfigChangeClusterSyncRequest::from_payload(value)
    }
}

/// Configuration context
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigContext {
    /// The `group` field.
    pub group: String,
    /// The `data_id` field.
    pub data_id: String,
    /// The `tenant` field.
    pub tenant: String,
}

/// Response for batch listen configuration changes
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigChangeBatchListenResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
    /// The `changed_configs` field.
    pub changed_configs: Vec<ConfigContext>,
}

impl ConfigChangeBatchListenResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
            ..Default::default()
        }
    }
}

impl_response_trait!(ConfigChangeBatchListenResponse);

impl From<ConfigChangeBatchListenResponse> for Any {
    fn from(val: ConfigChangeBatchListenResponse) -> Self {
        val.to_any()
    }
}

/// Response for publish configuration
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigPublishResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
}

impl ConfigPublishResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
        }
    }
}

impl_response_trait!(ConfigPublishResponse);

impl From<ConfigPublishResponse> for Any {
    fn from(val: ConfigPublishResponse) -> Self {
        val.to_any()
    }
}

/// Response for query configuration
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigQueryResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
    /// The `content` field. Upstream Nacos omits content/md5 and the other
    /// payload fields on a `CONFIG_NOT_FOUND` (300) response, so the Rust SDK
    /// must accept their absence when talking to upstream.
    #[serde(default)]
    pub content: String,
    /// The `encrypted_data_key` field.
    #[serde(default)]
    pub encrypted_data_key: String,
    /// The `content_type` field.
    #[serde(default)]
    pub content_type: String,
    /// The `md5` field.
    #[serde(default)]
    pub md5: String,
    /// The `last_modified` field.
    #[serde(default)]
    pub last_modified: i64,
    /// The beta flag. Upstream Jackson derives the wire name `beta` from
    /// `isBeta()` / `setBeta()`; accept `isBeta` on input for older peers but
    /// always emit `beta` to match upstream 3.3.1.
    #[serde(default, rename = "beta", alias = "isBeta")]
    pub is_beta: bool,
    /// The `tag` field. Upstream `JacksonUtils` omits null fields, so a plain
    /// config query carries no `tag` key at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

impl ConfigQueryResponse {
    /// The `CONFIG_NOT_FOUND` constant.
    pub const CONFIG_NOT_FOUND: i32 = 300;
    /// The `CONFIG_NOT_MODIFIED` constant (GA 3.3.0 304 conditional GET).
    pub const CONFIG_NOT_MODIFIED: i32 = 304;
    /// The `CONFIG_QUERY_CONFLICT` constant.
    pub const CONFIG_QUERY_CONFLICT: i32 = 400;
    /// The `NO_RIGHT` constant.
    pub const NO_RIGHT: i32 = 403;

    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
            ..Default::default()
        }
    }

    /// Builds a fail response with all base fields set consistently.
    ///
    /// Upstream `Response.isSuccess()` is computed as `resultCode == 200`, so a
    /// fail response must carry `resultCode=500` together with `success=false`.
    /// Centralizing this prevents individual handlers from forgetting one half.
    pub fn fail(error_code: i32, message: impl Into<String>) -> Self {
        Self {
            response: Response {
                result_code: ResponseCode::Fail.code(),
                error_code,
                success: false,
                message: message.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

impl_response_trait!(ConfigQueryResponse);

impl From<ConfigQueryResponse> for Any {
    fn from(val: ConfigQueryResponse) -> Self {
        val.to_any()
    }
}

/// Response for remove configuration
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigRemoveResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
}

impl ConfigRemoveResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
        }
    }
}

impl_response_trait!(ConfigRemoveResponse);

impl From<ConfigRemoveResponse> for Any {
    fn from(val: ConfigRemoveResponse) -> Self {
        val.to_any()
    }
}

/// Response for fuzzy watch change notify
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigFuzzyWatchChangeNotifyResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
}

impl ConfigFuzzyWatchChangeNotifyResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
        }
    }
}

impl_response_trait!(ConfigFuzzyWatchChangeNotifyResponse);

impl From<ConfigFuzzyWatchChangeNotifyResponse> for Any {
    fn from(val: ConfigFuzzyWatchChangeNotifyResponse) -> Self {
        val.to_any()
    }
}

/// Response for fuzzy watch sync
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigFuzzyWatchSyncResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
}

impl ConfigFuzzyWatchSyncResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
        }
    }
}

impl_response_trait!(ConfigFuzzyWatchSyncResponse);

impl From<ConfigFuzzyWatchSyncResponse> for Any {
    fn from(val: ConfigFuzzyWatchSyncResponse) -> Self {
        val.to_any()
    }
}

/// Response for client config metric
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientConfigMetricResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
    /// The `metrics` field.
    pub metrics: HashMap<String, Value>,
}

impl ClientConfigMetricResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
            ..Default::default()
        }
    }
}

impl_response_trait!(ClientConfigMetricResponse);

impl From<ClientConfigMetricResponse> for Any {
    fn from(val: ClientConfigMetricResponse) -> Self {
        val.to_any()
    }
}

/// Response for config change notify
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigChangeNotifyResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
}

impl ConfigChangeNotifyResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
        }
    }
}

impl_response_trait!(ConfigChangeNotifyResponse);

impl From<ConfigChangeNotifyResponse> for Any {
    fn from(val: ConfigChangeNotifyResponse) -> Self {
        val.to_any()
    }
}

/// Response for fuzzy watch
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigFuzzyWatchResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
}

impl ConfigFuzzyWatchResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
        }
    }
}

impl_response_trait!(ConfigFuzzyWatchResponse);

impl From<ConfigFuzzyWatchResponse> for Any {
    fn from(val: ConfigFuzzyWatchResponse) -> Self {
        val.to_any()
    }
}

/// Response for cluster sync
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigChangeClusterSyncResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
}

impl ConfigChangeClusterSyncResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
        }
    }
}

impl_response_trait!(ConfigChangeClusterSyncResponse);

impl From<ConfigChangeClusterSyncResponse> for Any {
    fn from(val: ConfigChangeClusterSyncResponse) -> Self {
        val.to_any()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_request() {
        let req = ConfigRequest::new();
        assert!(req.headers().is_empty());
    }

    #[test]
    fn test_config_change_cluster_sync_request() {
        let req = ConfigChangeClusterSyncRequest::new();
        assert_eq!(req.request_type(), "ConfigChangeClusterSyncRequest");
        assert_eq!(req.last_modified, 0);
    }

    #[test]
    fn test_config_publish_request_creation() {
        let mut req = ConfigPublishRequest::new();
        req.config_request.data_id = "test.yaml".to_string();
        req.config_request.group = "DEFAULT_GROUP".to_string();
        req.content = "key: value".to_string();

        assert_eq!(req.config_request.data_id, "test.yaml");
        assert_eq!(req.content, "key: value");
    }

    #[test]
    fn test_config_query_request_creation() {
        let mut req = ConfigQueryRequest::new();
        req.config_request.data_id = "app.properties".to_string();
        req.config_request.group = "DEFAULT_GROUP".to_string();
        req.config_request.tenant = "public".to_string();

        assert_eq!(req.config_request.data_id, "app.properties");
        assert_eq!(req.config_request.tenant, "public");
    }

    #[test]
    fn test_config_query_request_local_md5_wire_shape() {
        // An unconditional query must not put the new field on the wire, so an
        // older server that does not know `localMd5` sees an unchanged payload.
        let plain = ConfigQueryRequest::new();
        let plain_value = serde_json::to_value(&plain).unwrap();
        assert!(plain_value.get("localMd5").is_none());

        let mut conditional = ConfigQueryRequest::new();
        conditional.local_md5 = "0123456789abcdef".to_string();
        let value = serde_json::to_value(&conditional).unwrap();
        assert_eq!(value["localMd5"], "0123456789abcdef");

        // A payload produced by an older client has no field; default must win.
        let mut legacy = plain_value;
        legacy.as_object_mut().unwrap().remove("localMd5");
        let decoded: ConfigQueryRequest = serde_json::from_value(legacy).unwrap();
        assert!(decoded.local_md5.is_empty());
    }

    #[test]
    fn test_config_query_request_local_md5_payload_roundtrip() {
        use crate::remote::model::RequestTrait;

        let mut req = ConfigQueryRequest::new();
        req.config_request.data_id = "app.yaml".to_string();
        req.config_request.group = "DEFAULT_GROUP".to_string();
        req.local_md5 = "deadbeef".to_string();

        let payload = req.build_server_push_payload();
        let decoded = ConfigQueryRequest::from(&payload);
        assert_eq!(decoded.local_md5, "deadbeef");
        assert_eq!(decoded.config_request.data_id, "app.yaml");
    }

    #[test]
    fn test_config_query_response_not_modified_constant() {
        assert_eq!(ConfigQueryResponse::CONFIG_NOT_MODIFIED, 304);
    }

    #[test]
    fn config_query_fail_response_wire_contract() {
        // Upstream 3.3.1: Response.isSuccess() is computed from resultCode,
        // so every fail response must carry resultCode=500 + success=false.
        // A missing config uses errorCode=300 with the exact upstream message.
        let response = ConfigQueryResponse::fail(
            ConfigQueryResponse::CONFIG_NOT_FOUND,
            "config data not exist",
        );
        let wire = serde_json::to_value(&response).unwrap();

        assert_eq!(wire["resultCode"], serde_json::json!(500));
        assert_eq!(wire["errorCode"], serde_json::json!(300));
        assert_eq!(wire["success"], serde_json::json!(false));
        assert_eq!(wire["message"], serde_json::json!("config data not exist"));

        // The gRPC payload body the handler actually emits must carry the
        // same success=false semantics on the wire.
        let payload = response.build_payload();
        let body = payload.body.expect("response body");
        let decoded_wire: serde_json::Value =
            serde_json::from_slice(&body.value).expect("response body is JSON");
        assert_eq!(decoded_wire["success"], serde_json::json!(false));
        assert_eq!(decoded_wire["resultCode"], serde_json::json!(500));
    }

    #[test]
    fn config_query_new_response_is_success() {
        // Success path: a plain response stays successful (regression guard).
        let response = ConfigQueryResponse::new();
        let wire = serde_json::to_value(&response).unwrap();
        assert_eq!(wire["resultCode"], serde_json::json!(200));
        assert_eq!(wire["success"], serde_json::json!(true));
    }

    #[test]
    fn config_query_response_beta_wire_name() {
        let mut response = ConfigQueryResponse::new();
        response.is_beta = true;
        let wire = serde_json::to_value(&response).unwrap();

        // Upstream emits `beta`, never `isBeta`.
        assert_eq!(wire["beta"], serde_json::json!(true));
        assert!(wire.get("isBeta").is_none());

        // Input accepts both the upstream name and the legacy peer name.
        // Build from serialized wire so every required field is present.
        let upstream_wire = serde_json::to_string(&response).unwrap();
        let legacy_wire = upstream_wire.replace("\"beta\"", "\"isBeta\"");
        let from_upstream: ConfigQueryResponse = serde_json::from_str(&upstream_wire).unwrap();
        let from_legacy: ConfigQueryResponse = serde_json::from_str(&legacy_wire).unwrap();
        assert!(from_upstream.is_beta);
        assert!(from_legacy.is_beta);
    }

    #[test]
    fn config_query_response_accepts_upstream_not_found_shape() {
        // Upstream Nacos 3.3.2 omits content/md5/contentType/lastModified/beta
        // on a CONFIG_NOT_FOUND response; the SDK must deserialize it without
        // failing (regression guard for serde(default) on payload fields).
        let upstream_not_found = r#"{"resultCode":300,"errorCode":300,"success":false,"message":"config data not exist"}"#;
        let parsed: ConfigQueryResponse = serde_json::from_str(upstream_not_found).unwrap();
        assert_eq!(
            parsed.response.result_code,
            ConfigQueryResponse::CONFIG_NOT_FOUND
        );
        assert_eq!(parsed.content, "");
        assert_eq!(parsed.md5, "");
        assert_eq!(parsed.content_type, "");
        assert_eq!(parsed.last_modified, 0);
        assert!(!parsed.is_beta);
    }

    #[test]
    fn test_config_remove_request_creation() {
        let mut req = ConfigRemoveRequest::new();
        req.config_request.data_id = "old-config.yaml".to_string();
        req.config_request.group = "DEFAULT_GROUP".to_string();

        assert_eq!(req.config_request.data_id, "old-config.yaml");
    }

    #[test]
    fn test_config_batch_listen_request() {
        let req = ConfigBatchListenRequest {
            config_request: ConfigRequest::new(),
            listen: true,
            config_listen_contexts: vec![],
        };
        assert!(req.listen);
        assert!(req.config_listen_contexts.is_empty());
    }

    #[test]
    fn config_clone_info_accepts_numeric_string_config_id() {
        let from_string: ConfigCloneInfo =
            serde_json::from_str(r#"{"configId":"42","targetDataId":"b","targetGroupName":"g"}"#)
                .unwrap();
        let from_number: ConfigCloneInfo =
            serde_json::from_str(r#"{"configId":42,"targetDataId":"b","targetGroupName":"g"}"#)
                .unwrap();

        assert_eq!(from_string.config_id, 42);
        assert_eq!(from_number.config_id, 42);
        assert_eq!(from_string.target_data_id, "b");
        assert_eq!(from_string.target_group_name, "g");

        // Upstream clone ids are Java Long: output must stay numeric.
        let json = serde_json::to_value(&from_string).unwrap();
        assert_eq!(json["configId"], serde_json::json!(42));
    }

    #[test]
    fn fuzzy_watch_sync_context_accepts_upstream_changed_type_and_omission() {
        // Upstream ConfigFuzzyWatchSyncRequest.Context uses `changedType` and
        // omits it entirely for initial key syncs.
        let upstream = r#"{"contexts":[{"groupKey":"public@@DEFAULT_GROUP@@a"},{"groupKey":"public@@DEFAULT_GROUP@@b","changedType":"ADD_CONFIG"}]}"#;
        let decoded: ConfigFuzzyWatchSyncRequest =
            serde_json::from_str(upstream).expect("upstream sync payload must deserialize");
        assert_eq!(decoded.contexts.len(), 2);
        assert!(
            decoded
                .contexts
                .iter()
                .any(|c| c.group_key.ends_with("@@a") && c.change_type.is_empty())
        );
        assert!(
            decoded
                .contexts
                .iter()
                .any(|c| c.change_type == "ADD_CONFIG")
        );

        // Legacy batata `changeType` spelling still decodes, and outbound wire
        // uses the upstream `changedType` name.
        let legacy: Context =
            serde_json::from_str(r#"{"groupKey":"g","changeType":"ADD"}"#).unwrap();
        assert_eq!(legacy.change_type, "ADD");
        let wire = serde_json::to_value(&legacy).unwrap();
        assert_eq!(wire["changedType"], serde_json::json!("ADD"));
        assert!(wire.get("changeType").is_none());
    }
}
