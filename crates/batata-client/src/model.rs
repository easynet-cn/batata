//! Client model types
//!
//! This module defines data structures used by the client for API responses.

use serde::{Deserialize, Serialize};

/// Generic API response wrapper
#[derive(Debug, Deserialize)]
pub struct ApiResponse<T> {
    /// Response code (0 indicates success).
    pub code: i32,
    /// Response message from the server.
    pub message: String,
    /// Response payload.
    pub data: T,
}

/// A boolean-like type that also accepts string "ok" from V3 console APIs.
/// Many Nacos V3 console endpoints return `"ok"` instead of `true`.
#[derive(Debug)]
pub struct OkOrBool(pub bool);

impl<'de> serde::Deserialize<'de> for OkOrBool {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        match value {
            serde_json::Value::Bool(b) => Ok(OkOrBool(b)),
            serde_json::Value::String(s) => Ok(OkOrBool(
                s == "ok" || s == "true" || s.contains("ok") || s.contains("success"),
            )),
            _ => Ok(OkOrBool(false)),
        }
    }
}

/// Namespace information
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Namespace {
    /// Namespace ID.
    pub namespace: String,
    /// Display name of the namespace.
    pub namespace_show_name: String,
    /// Namespace description.
    pub namespace_desc: String,
    /// Config quota for the namespace.
    pub quota: i32,
    /// Number of configs in the namespace.
    pub config_count: i32,
    #[serde(rename = "type")]
    /// Namespace type.
    pub type_: i32,
}

/// Basic configuration info for list queries
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigBasicInfo {
    /// Config ID. Upstream serializes this as a JSON string.
    #[serde(with = "batata_api::serde_ext::string_i64")]
    pub id: i64,
    /// Namespace ID.
    pub namespace_id: String,
    /// Group name.
    pub group_name: String,
    /// Config data ID.
    pub data_id: String,
    /// MD5 hash of the config content. Upstream `history/configs` returns
    /// `null` for internal config rows, so tolerate null/absent here.
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    pub md5: String,
    /// Config type (e.g. "text", "yaml", "json").
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    pub r#type: String,
    /// Owning application name.
    pub app_name: String,
    /// Creation timestamp (millis).
    pub create_time: i64,
    /// Last modification timestamp (millis).
    pub modify_time: i64,
    /// Config description.
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    pub desc: String,
    /// Comma-separated config tags.
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    pub config_tags: String,
}

/// Full configuration info
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigAllInfo {
    /// Config ID. Upstream inherits `ConfigBasicInfo.id` (JSON string).
    #[serde(default, with = "batata_api::serde_ext::string_i64")]
    pub id: i64,
    /// Config data ID.
    pub data_id: String,
    #[serde(alias = "groupName")]
    /// Group name.
    pub group: String,
    /// Config content.
    pub content: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// MD5 hash of the config content.
    pub md5: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Namespace/tenant ID.
    pub tenant: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Owning application name.
    pub app_name: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Config type (e.g. "text", "yaml", "json").
    pub r#type: String,
    #[serde(default)]
    /// Creation timestamp (millis).
    pub create_time: i64,
    #[serde(default)]
    /// Last modification timestamp (millis).
    pub modify_time: i64,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// User that created the config.
    pub create_user: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// IP that created the config.
    pub create_ip: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Config description.
    pub desc: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Usage tag of the config.
    pub r#use: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Effect scope of the config.
    pub effect: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Config schema (e.g. for form-based editing).
    pub schema: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Config tags.
    pub config_tags: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Encrypted data key, if the config is encrypted.
    pub encrypted_data_key: String,
}

/// Gray/beta configuration info
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigGrayInfo {
    /// Gray config ID. Upstream `ConfigGrayInfo` inherits the string id.
    #[serde(default, with = "batata_api::serde_ext::string_i64")]
    pub id: i64,
    /// Config data ID.
    pub data_id: String,
    #[serde(alias = "groupName")]
    /// Group name.
    pub group: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Config content.
    pub content: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// MD5 hash of the config content.
    pub md5: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Namespace/tenant ID.
    pub tenant: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Gray/beta release name.
    pub gray_name: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Gray release rule.
    pub gray_rule: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Source user.
    pub src_user: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Config type.
    pub r#type: String,
}

/// Basic history info for list queries
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigHistoryBasicInfo {
    /// History record ID. Signed to match the server's `his_config_info.id`
    /// and the `nid` query parameter of `history_get` — the client used to
    /// model it as `u64`, which made the two ends of the same API disagree.
    ///
    /// Upstream v3 `ConfigHistoryBasicInfo` inherits `ConfigBasicInfo.id`,
    /// which is serialized as a JSON string.
    #[serde(default, with = "batata_api::serde_ext::string_i64")]
    pub id: i64,
    /// Config data ID.
    pub data_id: String,
    #[serde(alias = "groupName")]
    /// Group name.
    pub group: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Namespace/tenant ID.
    pub tenant: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Operation type.
    pub op_type: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Publish type.
    pub publish_type: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Gray/beta release name.
    pub gray_name: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Source user.
    pub src_user: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Source IP.
    pub src_ip: String,
    #[serde(default)]
    /// Creation timestamp (millis).
    pub created_time: i64,
    #[serde(default)]
    /// Last modified timestamp (millis).
    pub last_modified_time: i64,
}

/// Detailed history info
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigHistoryDetailInfo {
    /// History record ID. Signed, for the same reason as
    /// `ConfigHistoryBasicInfo::id`, and string-shaped like upstream v3.
    #[serde(default, with = "batata_api::serde_ext::string_i64")]
    pub id: i64,
    /// Config data ID.
    pub data_id: String,
    #[serde(alias = "groupName")]
    /// Group name.
    pub group: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Namespace/tenant ID.
    pub tenant: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Config content.
    pub content: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// MD5 hash of the config content.
    pub md5: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Owning application name.
    pub app_name: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Operation type.
    pub op_type: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Publish type.
    pub publish_type: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Gray/beta release name.
    pub gray_name: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Extended info.
    pub ext_info: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Schema text from `ext_info["c_schema"]` (Nacos 3.3.1).
    pub schema: String,
    #[serde(default)]
    /// Optional publish operation message (Nacos 3.3.1).
    pub change_message: Option<String>,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Source user.
    pub src_user: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Source IP.
    pub src_ip: String,
    #[serde(default)]
    /// Creation timestamp (millis).
    pub created_time: i64,
    #[serde(default)]
    /// Last modified timestamp (millis).
    pub last_modified_time: i64,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Encrypted data key, if the config is encrypted.
    pub encrypted_data_key: String,
}

/// Remote connection ability information
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteAbility {
    #[serde(default)]
    /// Whether remote connection is supported.
    pub support_remote_connection: bool,
    #[serde(default)]
    /// Whether gRPC metrics reporting is enabled.
    pub grpc_report_enabled: bool,
}

/// Configuration management ability information
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigAbility {
    #[serde(default)]
    /// Whether remote metrics are supported.
    pub support_remote_metrics: bool,
}

/// Naming/service discovery ability information
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NamingAbility {
    #[serde(default)]
    /// Whether JRaft consensus is supported.
    pub support_jraft: bool,
}

/// Aggregated node abilities
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeAbilities {
    #[serde(default)]
    /// Remote connection abilities.
    pub remote_ability: RemoteAbility,
    #[serde(default)]
    /// Config management abilities.
    pub config_ability: ConfigAbility,
    #[serde(default)]
    /// Naming abilities.
    pub naming_ability: NamingAbility,
}

/// Cluster member info
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    /// Member IP address.
    pub ip: String,
    /// Member port.
    pub port: i32,
    /// Member state (e.g. "UP").
    pub state: String,
    #[serde(default)]
    /// Extended metadata key-value pairs.
    pub extend_info: std::collections::HashMap<String, serde_json::Value>,
    /// Member address (host:port).
    pub address: String,
    /// Number of consecutive failed accesses.
    pub fail_access_cnt: i32,
    #[serde(default)]
    /// Node abilities.
    pub abilities: NodeAbilities,
    #[serde(default)]
    /// Whether gRPC metrics reporting is enabled.
    pub grpc_report_enabled: bool,
}

/// Cluster health response
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClusterHealthResponse {
    #[serde(default)]
    /// Whether the cluster is healthy.
    pub healthy: bool,
    #[serde(default)]
    /// Total number of members.
    pub member_count: usize,
    #[serde(default)]
    /// Number of healthy members.
    pub healthy_count: usize,
    #[serde(default)]
    /// Number of unhealthy members.
    pub unhealthy_count: usize,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Server status string.
    pub server_status: String,
    #[serde(default)]
    /// Whether the server runs in standalone mode.
    pub standalone: bool,
}

/// Self member response (flat structure matching server's NodeSelfResponse)
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfMemberResponse {
    /// Member IP address.
    pub ip: String,
    /// Member port.
    pub port: u16,
    /// Member address (host:port).
    pub address: String,
    /// Member state (e.g. "UP").
    pub state: String,
    #[serde(default)]
    /// Extended metadata.
    pub extend_info: serde_json::Value,
    #[serde(default)]
    /// Number of consecutive failed accesses.
    pub fail_access_cnt: u64,
    #[serde(default)]
    /// Node abilities (raw JSON).
    pub abilities: serde_json::Value,
}

/// Client list response from `/v3/admin/ns/client/list`
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientListResponse {
    /// Number of connected clients.
    pub count: i32,
    /// Connected client IDs.
    pub client_ids: Vec<String>,
}

impl<'de> serde::Deserialize<'de> for ClientListResponse {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        // Batata returns `{"count": N, "clientIds": [...]}` while upstream
        // Nacos 3.3.x returns a bare `["client-id", ...]` array from
        // `ClientControllerV3#getClientList`. Accept both wire shapes.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            #[serde(rename_all = "camelCase")]
            Object {
                #[serde(default)]
                count: i32,
                #[serde(alias = "clients", default)]
                client_ids: Vec<String>,
            },
            Ids(Vec<String>),
        }
        match Wire::deserialize(deserializer)? {
            Wire::Object { count, client_ids } => Ok(Self {
                count: if count > 0 {
                    count
                } else {
                    client_ids.len() as i32
                },
                client_ids,
            }),
            Wire::Ids(client_ids) => Ok(Self {
                count: client_ids.len() as i32,
                client_ids,
            }),
        }
    }
}

/// Paginated response (re-exported from batata-common)
pub use batata_api::model::Page;

// ============== Service/Naming Models ==============

/// Service detail for API response
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceDetail {
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Namespace ID.
    pub namespace_id: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Group name.
    pub group_name: String,
    #[serde(alias = "name", default)]
    /// Service name.
    pub service_name: String,
    #[serde(default)]
    /// Protection threshold (0-1).
    pub protect_threshold: f32,
    #[serde(default)]
    /// Service metadata.
    pub metadata: Option<std::collections::HashMap<String, String>>,
    #[serde(default)]
    /// Service selector.
    pub selector: Option<ServiceSelector>,
    #[serde(default)]
    /// Clusters belonging to the service.
    pub clusters: Vec<ClusterInfo>,
    #[serde(default)]
    /// Total instance count.
    pub ip_count: i32,
    #[serde(default)]
    /// Healthy instance count.
    pub healthy_instance_count: i32,
    #[serde(default)]
    /// Number of clusters.
    pub cluster_count: i32,
    // Upstream `ServiceDetailInfo` has no `triggerFlag` — that field belongs to
    // `ServiceView`, the item type of the service *list*. It is deliberately
    // absent here so the struct mirrors `ServiceControllerV3#detail`.
}

/// Service selector
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSelector {
    #[serde(rename = "type")]
    /// Selector type.
    pub selector_type: String,
    /// Selector expression.
    pub expression: String,
}

impl<'de> serde::Deserialize<'de> for ServiceSelector {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        // Upstream 3.3.x Jackson serializes `NoneSelector` with a duplicate
        // `type` key (`{"type":"NoneSelector","contextType":"NONE","type":"none"}`)
        // and omits `expression`. serde_json's derived struct deserializer
        // rejects duplicate keys, so parse into a Value (last-wins) first.
        let value = serde_json::Value::deserialize(deserializer)?;
        let obj = value
            .as_object()
            .ok_or_else(|| serde::de::Error::custom("service selector must be a JSON object"))?;
        let str_field = |key: &str| {
            obj.get(key)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        Ok(Self {
            selector_type: str_field("type"),
            expression: str_field("expression"),
        })
    }
}

/// Cluster info in service detail
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClusterInfo {
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Cluster name.
    pub name: String,
    #[serde(default)]
    /// Health checker configuration.
    pub health_checker: HealthChecker,
    #[serde(default)]
    /// Cluster metadata.
    pub metadata: Option<std::collections::HashMap<String, String>>,
}

/// Health checker configuration
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthChecker {
    #[serde(rename = "type", default)]
    /// Health check type.
    pub check_type: String,
    #[serde(default)]
    /// Health check port.
    pub port: i32,
    #[serde(default)]
    /// Whether to use the instance port for health checks.
    pub use_instance_port: bool,
}

/// Service list item for pagination
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceListItem {
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Service name.
    pub name: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Group name.
    pub group_name: String,
    #[serde(default)]
    /// Number of clusters.
    pub cluster_count: u32,
    #[serde(default)]
    /// Total instance count.
    pub ip_count: u32,
    #[serde(default)]
    /// Healthy instance count.
    pub healthy_instance_count: u32,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Trigger flag.
    ///
    /// Upstream `ServiceView` models this as a `String` (it is frequently
    /// empty), so a `bool` here fails to deserialize every real response.
    pub trigger_flag: String,
    #[serde(default)]
    /// Service metadata.
    pub metadata: Option<std::collections::HashMap<String, String>>,
}

/// Subscriber info for API response
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriberInfo {
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Subscriber address.
    pub address: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Subscriber agent.
    pub agent: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Subscriber application name.
    pub app: String,
}

/// Instance info for API response
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceInfo {
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Instance IP.
    pub ip: String,
    #[serde(default)]
    /// Instance port.
    pub port: i32,
    #[serde(default)]
    /// Instance weight.
    pub weight: f64,
    #[serde(default)]
    /// Whether the instance is healthy.
    pub healthy: bool,
    #[serde(default)]
    /// Whether the instance is enabled.
    pub enabled: bool,
    #[serde(default)]
    /// Whether the instance is ephemeral.
    pub ephemeral: bool,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Cluster name.
    pub cluster_name: String,
    #[serde(
        default,
        deserialize_with = "batata_api::serde_ext::null_as_empty_string::deserialize"
    )]
    /// Service name.
    pub service_name: String,
    #[serde(default)]
    /// Instance metadata.
    pub metadata: Option<std::collections::HashMap<String, String>>,
    #[serde(default)]
    /// Heartbeat interval (millis).
    pub instance_heart_beat_interval: i64,
    #[serde(default)]
    /// Heartbeat timeout (millis).
    pub instance_heart_beat_timeout: i64,
    #[serde(default)]
    /// IP delete timeout (millis).
    pub ip_delete_timeout: i64,
}

/// Config listener info
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigListenerInfo {
    /// Connection ID.
    pub connection_id: String,
    /// Client IP.
    pub client_ip: String,
    /// Config data ID.
    pub data_id: String,
    #[serde(alias = "groupName")]
    /// Group name.
    pub group: String,
    #[serde(default)]
    /// Namespace/tenant ID.
    pub tenant: String,
    /// MD5 hash of the listened config content.
    pub md5: String,
}

/// Clone result
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloneResult {
    /// Number of succeeded items.
    pub succeeded: usize,
    /// Number of skipped items.
    pub skipped: usize,
    /// Number of failed items.
    pub failed: usize,
}

/// Import / clone operation result summary.
///
/// Upstream Nacos returns `succCount`, `skipCount`, `failData` and `skipData`;
/// public field names stay backwards-compatible for SDK consumers while
/// deserialization accepts both the upstream and legacy Batata wire shapes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", from = "ImportResultWire")]
pub struct ImportResult {
    /// Number of successfully imported items.
    pub success_count: u32,
    /// Number of skipped items.
    pub skip_count: u32,
    /// Number of failed items.
    pub fail_count: u32,
    /// Details of failed items.
    pub fail_data: Vec<ImportFailItem>,
    /// Details of skipped items.
    pub skip_data: Vec<ImportFailItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportResultWire {
    #[serde(default, alias = "succCount")]
    success_count: u32,
    #[serde(default)]
    skip_count: u32,
    #[serde(default)]
    fail_count: Option<u32>,
    #[serde(default)]
    fail_data: Vec<ImportFailItem>,
    #[serde(default)]
    skip_data: Vec<ImportFailItem>,
}

impl From<ImportResultWire> for ImportResult {
    fn from(wire: ImportResultWire) -> Self {
        Self {
            success_count: wire.success_count,
            skip_count: wire.skip_count,
            fail_count: wire.fail_count.unwrap_or(wire.fail_data.len() as u32),
            fail_data: wire.fail_data,
            skip_data: wire.skip_data,
        }
    }
}

/// Details of a failed import item
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportFailItem {
    /// Config data ID.
    pub data_id: String,
    #[serde(alias = "groupName")]
    /// Group name.
    pub group: String,
    /// Failure reason (omitted on upstream `failData` / `skipData` entries).
    #[serde(default)]
    pub reason: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_namespace_default() {
        let ns = Namespace::default();
        assert!(ns.namespace.is_empty());
        assert_eq!(ns.quota, 0);
    }

    #[test]
    fn test_config_basic_info_serialization() {
        let info = ConfigBasicInfo {
            id: 1,
            namespace_id: "public".to_string(),
            group_name: "DEFAULT_GROUP".to_string(),
            data_id: "test.yaml".to_string(),
            desc: "test desc".to_string(),
            config_tags: "tag1,tag2".to_string(),
            ..Default::default()
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(json.contains(r#""id":"1""#));
        assert!(json.contains("namespaceId"));
        assert!(json.contains("groupName"));
        assert!(json.contains(r#""desc":"test desc""#));
        assert!(json.contains(r#""configTags":"tag1,tag2""#));

        let decoded: ConfigBasicInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.id, 1);
        assert_eq!(decoded.desc, "test desc");
        assert_eq!(decoded.config_tags, "tag1,tag2");
    }

    #[test]
    fn test_page_default() {
        let page: Page<ConfigBasicInfo> = Page::default();
        assert_eq!(page.total_count, 0);
        assert!(page.page_items.is_empty());
    }

    #[test]
    fn inherited_config_ids_match_upstream_string_shape() {
        let all = ConfigAllInfo {
            id: 862_926_428_394_491_904,
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&all).unwrap()["id"],
            serde_json::json!("862926428394491904")
        );

        let gray = ConfigGrayInfo {
            id: 9,
            ..Default::default()
        };
        let history = ConfigHistoryBasicInfo {
            id: 9,
            ..Default::default()
        };
        let history_detail = ConfigHistoryDetailInfo {
            id: 9,
            ..Default::default()
        };
        for value in [
            serde_json::to_value(&gray).unwrap(),
            serde_json::to_value(&history).unwrap(),
            serde_json::to_value(&history_detail).unwrap(),
        ] {
            assert_eq!(value["id"], serde_json::json!("9"));
        }

        // Java/Jackson still accepts a numeric id; Rust SDK must do the same.
        let legacy: ConfigHistoryDetailInfo = serde_json::from_value(serde_json::json!({
            "id": 9,
            "dataId": "app.yaml",
            "groupName": "DEFAULT_GROUP"
        }))
        .unwrap();
        assert_eq!(legacy.id, 9);
    }

    #[test]
    fn import_result_accepts_upstream_wire_shape() {
        let upstream = serde_json::json!({
            "succCount": 2,
            "skipCount": 1,
            "failData": [{"dataId": "a.yml", "group": "G"}],
            "skipData": [{"dataId": "b.yml", "group": "G"}]
        });
        let decoded: ImportResult = serde_json::from_value(upstream).unwrap();
        assert_eq!(decoded.success_count, 2);
        assert_eq!(decoded.skip_count, 1);
        assert_eq!(decoded.fail_count, 1);
        assert_eq!(decoded.fail_data[0].data_id, "a.yml");
        assert_eq!(decoded.skip_data[0].data_id, "b.yml");

        let legacy = serde_json::json!({"successCount": 3, "failCount": 0});
        let decoded: ImportResult = serde_json::from_value(legacy).unwrap();
        assert_eq!(decoded.success_count, 3);
        assert_eq!(decoded.fail_count, 0);
    }
}

#[cfg(test)]
mod upstream_null_field_contract_tests {
    use super::{ClientListResponse, ConfigBasicInfo, ConfigGrayInfo};

    #[test]
    fn gray_info_accepts_upstream_null_fields() {
        let upstream = r#"{"id":"1111974386834874368","namespaceId":"public","groupName":"DEFAULT_GROUP","dataId":"app.yaml","md5":"abc","type":null,"appName":"","createTime":0,"modifyTime":1798544593307,"desc":null,"configTags":null,"content":"v1","encryptedDataKey":null,"createUser":null,"createIp":null,"schema":null,"grayName":"beta","grayRule":"{\"type\":\"beta\"}"}"#;
        let decoded: ConfigGrayInfo =
            serde_json::from_str(upstream).expect("upstream gray JSON with nulls must deserialize");
        assert_eq!(decoded.gray_name, "beta");
        assert_eq!(decoded.r#type, "");
        assert_eq!(decoded.content, "v1");
    }

    #[test]
    fn config_basic_info_accepts_upstream_history_null_fields() {
        // Upstream `/v3/admin/cs/history/configs` emits null md5 and type for
        // internal config rows; the SDK must not reject the whole page.
        let upstream = r#"{"id":"0","namespaceId":"public","groupName":"nacos_internal","dataId":"nacos.ai.resource.search.readiness.agent.v1","md5":null,"type":null,"appName":"","createTime":0,"modifyTime":1798813024218,"desc":null,"configTags":null}"#;
        let decoded: ConfigBasicInfo = serde_json::from_str(upstream)
            .expect("upstream history/configs JSON with nulls must deserialize");
        assert_eq!(decoded.id, 0);
        assert_eq!(
            decoded.data_id,
            "nacos.ai.resource.search.readiness.agent.v1"
        );
        assert_eq!(decoded.md5, "");
        assert_eq!(decoded.r#type, "");
        assert_eq!(decoded.namespace_id, "public");
    }

    #[test]
    fn service_detail_accepts_upstream_none_selector() {
        let upstream = r#"{"clusterMap":{},"ephemeral":false,"groupName":"DEFAULT_GROUP","metadata":{},"namespaceId":"public","protectThreshold":0.0,"selector":{"type":"NoneSelector","contextType":"NONE","type":"none"},"serviceName":"triage-svc"}"#;
        let decoded: super::ServiceDetail = serde_json::from_str(upstream)
            .expect("upstream service detail with NoneSelector must deserialize");
        assert_eq!(decoded.service_name, "triage-svc");
        assert_eq!(decoded.selector.unwrap().selector_type, "none");
        assert_eq!(decoded.clusters.len(), 0);
    }

    #[test]
    fn client_list_response_accepts_upstream_array_and_batata_object() {
        let upstream = r#"["conn-a","conn-b"]"#;
        let decoded: ClientListResponse =
            serde_json::from_str(upstream).expect("upstream client/list array must deserialize");
        assert_eq!(decoded.count, 2);
        assert_eq!(decoded.client_ids, vec!["conn-a", "conn-b"]);

        let batata = r#"{"count":1,"clientIds":["conn-c"]}"#;
        let decoded: ClientListResponse =
            serde_json::from_str(batata).expect("batata client/list object must deserialize");
        assert_eq!(decoded.count, 1);
        assert_eq!(decoded.client_ids, vec!["conn-c"]);
    }
}
