use serde::{Deserialize, Deserializer, Serialize};

/// Parse the persisted JSON-string rule column into upstream `ruleItems`.
/// Older fixtures stored `rules` as an escaped JSON array; both shapes decode
/// to the same typed array.
pub fn parse_gray_rule_items(raw: &str) -> Option<Vec<serde_json::Value>> {
    if raw.trim().is_empty() {
        return Some(Vec::new());
    }
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(serde_json::Value::Array(items)) => Some(items),
        Ok(serde_json::Value::Null) => None,
        _ => None,
    }
}

fn default_delete_branch() -> bool {
    true
}

fn deserialize_gray_rule_items<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<serde_json::Value>>, D::Error>
where
    D: Deserializer<'de>,
{
    match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Array(items) => Ok(Some(items)),
        serde_json::Value::String(raw) => Ok(parse_gray_rule_items(&raw)),
        _ => Err(serde::de::Error::custom("ruleItems must be a JSON array")),
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `AppDTO` entity.
pub struct AppDTO {
    /// The `app_id` field.
    pub app_id: String,
    /// The `name` field.
    pub name: String,
    /// The `org_id` field.
    pub org_id: String,
    /// The `org_name` field.
    pub org_name: String,
    /// The `owner_name` field.
    pub owner_name: String,
    /// The `owner_email` field.
    pub owner_email: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_last_modified_by` field.
    pub data_change_last_modified_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
    // Upstream BaseDTO field is `dataChangeLastModifiedTime`; Gson emits the
    // Java field name verbatim. Keep the legacy key readable on input only.
    #[serde(
        rename = "dataChangeLastModifiedTime",
        alias = "dataChangeLastTime",
        skip_serializing_if = "Option::is_none"
    )]
    /// The `data_change_last_time` field.
    pub data_change_last_time: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `NamespaceDTO` entity.
pub struct NamespaceDTO {
    /// The `app_id` field.
    pub app_id: String,
    /// The `cluster_name` field.
    pub cluster_name: String,
    /// The `namespace_name` field.
    pub namespace_name: String,
    // Upstream `NamespaceDTO` (apollo-common) has only id/appId/clusterName/
    // namespaceName plus BaseDTO fields; `format`, `isPublic` and `comment`
    // belong to `AppNamespaceDTO`. Keep them deserializable for internal
    // callers that pass namespace traits into NamespaceService::create, but
    // never emit them on the wire.
    #[serde(skip_serializing)]
    /// The `format` field.
    pub format: Option<String>,
    #[serde(skip_serializing)]
    /// The `is_public` field.
    pub is_public: Option<bool>,
    #[serde(skip_serializing)]
    /// The `comment` field.
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_last_modified_by` field.
    pub data_change_last_modified_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
    // Upstream BaseDTO field is `dataChangeLastModifiedTime`; Gson emits the
    // Java field name verbatim. Keep the legacy key readable on input only.
    #[serde(
        rename = "dataChangeLastModifiedTime",
        alias = "dataChangeLastTime",
        skip_serializing_if = "Option::is_none"
    )]
    /// The `data_change_last_time` field.
    pub data_change_last_time: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `ItemDTO` entity.
pub struct ItemDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Upstream `ItemDTO.namespaceId`: namespace pk this item belongs to.
    pub namespace_id: Option<i64>,
    /// The `key` field.
    pub key: String,
    /// The `value` field.
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `type` field.
    pub r#type: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `comment` field.
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `line_num` field.
    pub line_num: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_last_modified_by` field.
    pub data_change_last_modified_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
    // Upstream BaseDTO field is `dataChangeLastModifiedTime`; Gson emits the
    // Java field name verbatim. Keep the legacy key readable on input only.
    #[serde(
        rename = "dataChangeLastModifiedTime",
        alias = "dataChangeLastTime",
        skip_serializing_if = "Option::is_none"
    )]
    /// The `data_change_last_time` field.
    pub data_change_last_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `ReleaseDTO` entity.
pub struct ReleaseDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    /// The `release_key` field.
    pub release_key: String,
    /// The `name` field.
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `comment` field.
    pub comment: Option<String>,
    /// The `app_id` field.
    pub app_id: String,
    /// The `cluster_name` field.
    pub cluster_name: String,
    /// The `namespace_name` field.
    pub namespace_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `configurations` field.
    pub configurations: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `is_abandoned` field.
    pub is_abandoned: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_last_modified_by` field.
    pub data_change_last_modified_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
    #[serde(
        rename = "dataChangeLastModifiedTime",
        alias = "dataChangeLastTime",
        skip_serializing_if = "Option::is_none"
    )]
    /// The `data_change_last_time` field.
    pub data_change_last_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `ApolloConfig` entity.
pub struct ApolloConfig {
    /// The `app_id` field.
    pub app_id: String,
    /// The `cluster` field.
    pub cluster: String,
    /// The `namespace_name` field.
    pub namespace_name: String,
    /// The `release_key` field.
    pub release_key: String,
    /// The `configurations` field.
    pub configurations: std::collections::HashMap<String, String>,
    /// Upstream `configSyncType`: `FullSync` / `IncrementalSync` / `Unknown`.
    /// Omitted for full sync, matching upstream when incremental sync is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_sync_type: Option<String>,
    /// Upstream `configurationChanges`, only sent for incremental sync.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration_changes: Option<Vec<ConfigurationChange>>,
}

/// Upstream `ConfigurationChange` DTO (all three fields are Strings on the wire).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigurationChange {
    /// Changed key.
    pub key: String,
    /// New value after the change.
    pub new_value: String,
    /// `ADDED` / `MODIFIED` / `DELETED`.
    pub configuration_change_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `NotificationDTO` entity.
pub struct NotificationDTO {
    /// The `namespace_name` field.
    pub namespace_name: String,
    /// The `notification_id` field.
    pub notification_id: i64,
    /// The `messages` field.
    pub messages: NotificationMessageDTO,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `NotificationMessageDTO` entity.
pub struct NotificationMessageDTO {
    /// ApolloNotificationMessages.details is `Map<String, Long>` upstream;
    /// values are notification ids, not decimal strings.
    pub details: std::collections::HashMap<String, i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `NotificationRequestDTO` entity.
pub struct NotificationRequestDTO {
    /// The `namespace_name` field.
    pub namespace_name: String,
    /// The `notification_id` field.
    pub notification_id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Represents the `ErrorResponse` entity.
pub struct ErrorResponse {
    /// The `status` field.
    pub status: i32,
    /// The `message` field.
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `ClusterDTO` entity.
pub struct ClusterDTO {
    /// The `name` field.
    pub name: String,
    /// The `app_id` field.
    pub app_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `parent_cluster_id` field.
    pub parent_cluster_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `comment` field.
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_last_modified_by` field.
    pub data_change_last_modified_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
    // Upstream BaseDTO field is `dataChangeLastModifiedTime`; Gson emits the
    // Java field name verbatim. Keep the legacy key readable on input only.
    #[serde(
        rename = "dataChangeLastModifiedTime",
        alias = "dataChangeLastTime",
        skip_serializing_if = "Option::is_none"
    )]
    /// The `data_change_last_time` field.
    pub data_change_last_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `CommitDTO` entity.
pub struct CommitDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    /// The `change_sets` field.
    pub change_sets: String,
    /// The `app_id` field.
    pub app_id: String,
    /// The `cluster_name` field.
    pub cluster_name: String,
    /// The `namespace_name` field.
    pub namespace_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `comment` field.
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_last_modified_by` field.
    pub data_change_last_modified_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
    #[serde(
        rename = "dataChangeLastModifiedTime",
        alias = "dataChangeLastTime",
        skip_serializing_if = "Option::is_none"
    )]
    /// The `data_change_last_time` field.
    pub data_change_last_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `GrayReleaseRuleDTO` entity.
pub struct GrayReleaseRuleDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    /// The `app_id` field.
    pub app_id: String,
    /// The `cluster_name` field.
    pub cluster_name: String,
    /// The `namespace_name` field.
    pub namespace_name: String,
    /// The `branch_name` field.
    pub branch_name: String,
    /// Upstream `GrayReleaseRuleDTO.ruleItems` is a `Set<GrayReleaseRuleItemDTO>`.
    /// The legacy escaped-JSON-string `rules` key is accepted on input, but
    /// never emitted: clients must see the upstream array shape.
    #[serde(
        default,
        alias = "rules",
        deserialize_with = "deserialize_gray_rule_items",
        skip_serializing_if = "Option::is_none"
    )]
    pub rule_items: Option<Vec<serde_json::Value>>,
    /// The `release_id` field.
    pub release_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `branch_status` field.
    pub branch_status: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `priority` field.
    pub priority: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_last_modified_by` field.
    pub data_change_last_modified_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `InstanceDTO` entity.
pub struct InstanceDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    /// The `app_id` field.
    pub app_id: String,
    /// The `cluster_name` field.
    pub cluster_name: String,
    /// The `data_center` field.
    pub data_center: String,
    /// The `ip` field.
    pub ip: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
    // Upstream BaseDTO field is `dataChangeLastModifiedTime`; Gson emits the
    // Java field name verbatim. Keep the legacy key readable on input only.
    #[serde(
        rename = "dataChangeLastModifiedTime",
        alias = "dataChangeLastTime",
        skip_serializing_if = "Option::is_none"
    )]
    /// The `data_change_last_time` field.
    pub data_change_last_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `ServerConfigDTO` entity.
pub struct ServerConfigDTO {
    #[serde(default = "default_server_config_cluster")]
    /// The `cluster` field.
    pub cluster: String,
    /// The `key` field.
    pub key: String,
    /// The `value` field.
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `comment` field.
    pub comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `AccessKeyDTO` entity.
pub struct AccessKeyDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    /// The `app_id` field.
    pub app_id: String,
    /// The `secret` field.
    pub secret: String,
    /// The `mode` field.
    pub mode: i32,
    /// Upstream field is `enabled` (boxed Boolean), not Gson `isEnabled`.
    #[serde(rename = "enabled", alias = "isEnabled")]
    pub is_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `ReleaseHistoryDTO` entity.
pub struct ReleaseHistoryDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    /// The `app_id` field.
    pub app_id: String,
    /// The `cluster_name` field.
    pub cluster_name: String,
    /// The `namespace_name` field.
    pub namespace_name: String,
    /// The `branch_name` field.
    pub branch_name: String,
    /// The `release_id` field.
    pub release_id: i64,
    /// The `previous_release_id` field.
    pub previous_release_id: i64,
    /// The `operation` field.
    pub operation: i32,
    /// Upstream `ReleaseHistoryDTO.operationContext` is `Map<String, Object>`;
    /// only the persistence entity stores it as a JSON string.
    pub operation_context: serde_json::Map<String, serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_last_modified_by` field.
    pub data_change_last_modified_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
    #[serde(
        rename = "dataChangeLastModifiedTime",
        alias = "dataChangeLastTime",
        skip_serializing_if = "Option::is_none"
    )]
    /// The `data_change_last_time` field.
    pub data_change_last_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `AppNamespaceDTO` entity.
pub struct AppNamespaceDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    /// The `name` field.
    pub name: String,
    /// The `app_id` field.
    pub app_id: String,
    /// The `format` field.
    pub format: String,
    /// The `is_public` field.
    pub is_public: bool,
    /// The `comment` field.
    pub comment: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_last_modified_by` field.
    pub data_change_last_modified_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
    #[serde(
        rename = "dataChangeLastModifiedTime",
        alias = "dataChangeLastTime",
        skip_serializing_if = "Option::is_none"
    )]
    /// The `data_change_last_time` field.
    pub data_change_last_time: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `ItemChangeSets` entity.
pub struct ItemChangeSets {
    /// The `create_items` field.
    pub create_items: Vec<ItemDTO>,
    /// The `update_items` field.
    pub update_items: Vec<ItemDTO>,
    /// The `delete_items` field.
    pub delete_items: Vec<ItemDTO>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Item snapshot before and after an update.
///
/// Upstream `ConfigChangeContentBuilder.ItemPair`.
pub struct ItemPair {
    /// The item snapshot before the update.
    pub old_item: ItemDTO,
    /// The item snapshot after the update.
    pub new_item: ItemDTO,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Change-set payload persisted into `apollo_commit.change_sets`.
///
/// Upstream stores the serialized `ConfigChangeContentBuilder`
/// (`apollo-biz/.../utils/ConfigChangeContentBuilder.java`) verbatim in the
/// commit row: `createItems` and `deleteItems` hold full item snapshots while
/// `updateItems` holds `{oldItem, newItem}` pairs. This is deliberately
/// distinct from `ItemChangeSets`, which is the OpenAPI request contract where
/// `updateItems` is a plain list of item DTOs.
pub struct ConfigChangeContent {
    /// Items created by the change set.
    pub create_items: Vec<ItemDTO>,
    /// Item snapshots before and after each update.
    pub update_items: Vec<ItemPair>,
    /// Items deleted by the change set.
    pub delete_items: Vec<ItemDTO>,
}

impl ConfigChangeContent {
    /// Whether the change set carries any item mutation.
    ///
    /// Upstream `ConfigChangeContentBuilder.hasContent()`.
    pub fn has_content(&self) -> bool {
        !self.create_items.is_empty()
            || !self.update_items.is_empty()
            || !self.delete_items.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `InstanceConfigDTO` entity.
pub struct InstanceConfigDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    #[serde(default)]
    /// The `instance_id` field.
    pub instance_id: Option<i64>,
    #[serde(default)]
    /// The `config_app_id` field.
    pub config_app_id: Option<String>,
    #[serde(default = "default_config_cluster_name", alias = "clusterName")]
    /// The `config_cluster_name` field.
    pub config_cluster_name: String,
    #[serde(default = "default_config_namespace_name", alias = "namespaceName")]
    /// The `config_namespace_name` field.
    pub config_namespace_name: String,
    /// The `release_key` field.
    pub release_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// The `release_delivery_time` field.
    pub release_delivery_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
    // Upstream BaseDTO field is `dataChangeLastModifiedTime`; Gson emits the
    // Java field name verbatim. Keep the legacy key readable on input only.
    #[serde(
        rename = "dataChangeLastModifiedTime",
        alias = "dataChangeLastTime",
        skip_serializing_if = "Option::is_none"
    )]
    /// The `data_change_last_time` field.
    pub data_change_last_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `AuditDTO` entity.
pub struct AuditDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    /// The `audit_key` field.
    pub audit_key: String,
    /// The `entity_name` field.
    pub entity_name: String,
    /// The `entity_id` field.
    pub entity_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// The `comment` field.
    pub comment: Option<String>,
    /// The `op_name` field.
    pub op_name: String,
    /// The `op_time` field.
    pub op_time: String,
    /// The `op_by` field.
    pub op_by: String,
    /// The `op_client_ip` field.
    pub op_client_ip: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `detail` field.
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `ConsumerDTO` entity.
pub struct ConsumerDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    /// The `app_id` field.
    pub app_id: String,
    /// The `name` field.
    pub name: String,
    /// The `org_id` field.
    pub org_id: String,
    /// The `org_name` field.
    pub org_name: String,
    /// The `owner_name` field.
    pub owner_name: String,
    /// The `owner_email` field.
    pub owner_email: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `ConsumerTokenDTO` entity.
pub struct ConsumerTokenDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    /// The `consumer_id` field.
    pub consumer_id: i64,
    /// The `token` field.
    pub token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `PermissionDTO` entity.
pub struct PermissionDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    /// The `permission_type` field.
    pub permission_type: String,
    /// The `target_id` field.
    pub target_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `RoleDTO` entity.
pub struct RoleDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    /// The `role_name` field.
    pub role_name: String,
    /// The `role_type` field.
    pub role_type: i32,
    /// The `target_id` field.
    pub target_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// A portal user.
///
/// Upstream `apollo-portal` `UserInfo` / `apollo_users`. The `password` field is
/// never serialized back to clients: upstream strips it from every response and
/// the OpenAPI user endpoint only ever returns the username.
pub struct UserDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    /// The account name, which upstream uses as the primary key too.
    pub username: String,
    #[serde(default, skip_serializing)]
    /// The stored password hash. Never returned to clients.
    pub password: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// The contact email.
    pub email: Option<String>,
    #[serde(default = "default_user_enabled")]
    /// Whether the account can log in.
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
}

/// Default for `UserDTO::enabled` — a freshly created account can log in.
fn default_user_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Links an open-platform consumer to a role.
///
/// Upstream `apollo_consumer_role`; this is what grants an OpenAPI consumer its
/// permissions.
pub struct ConsumerRoleDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    /// The consumer this link belongs to.
    pub consumer_id: i64,
    /// The granted role.
    pub role_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `UserRoleDTO` entity.
pub struct UserRoleDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    /// The `user_id` field.
    pub user_id: String,
    /// The `role_id` field.
    pub role_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `FavoriteDTO` entity.
pub struct FavoriteDTO {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// The `position` field.
    pub position: Option<i32>,
    /// The `user_id` field.
    pub user_id: String,
    /// The `app_id` field.
    pub app_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_time` field.
    pub data_change_created_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `ConfigExportDTO` entity.
pub struct ConfigExportDTO {
    /// The `app_id` field.
    pub app_id: String,
    /// The `cluster_name` field.
    pub cluster_name: String,
    /// The `namespace_name` field.
    pub namespace_name: String,
    /// The `items` field.
    pub items: Vec<ItemDTO>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `ConfigImportDTO` entity.
pub struct ConfigImportDTO {
    /// The `app_id` field.
    pub app_id: String,
    /// The `cluster_name` field.
    pub cluster_name: String,
    /// The `namespace_name` field.
    pub namespace_name: String,
    /// The `items` field.
    pub items: Vec<ItemDTO>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `data_change_created_by` field.
    pub data_change_created_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// Represents the `SearchDTO` entity.
pub struct SearchDTO {
    /// The `app_id` field.
    pub app_id: String,
    /// The `cluster_name` field.
    pub cluster_name: String,
    /// The `namespace_name` field.
    pub namespace_name: String,
    /// The `key` field.
    pub key: String,
    /// The `value` field.
    pub value: String,
}

/// Request body for merging a gray (canary) release into the main branch.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NamespaceGrayReleaseDTO {
    /// Branch name.
    pub branch_name: String,
    /// Release title.
    pub release_title: String,
    /// Release comment / notes.
    #[serde(default)]
    pub release_comment: String,
    /// Releaser, i.e. the user who performed the release.
    pub released_by: String,
    /// Whether this is an emergency release.
    #[serde(default)]
    pub is_emergency_publish: bool,
    /// Change set containing the configuration changes to apply to the main branch.
    #[serde(default)]
    pub change_sets: ItemChangeSets,
    /// Whether to delete the branch after merging. Upstream
    /// `NamespaceBranchController.merge` uses `deleteBranch == null || deleteBranch`,
    /// so an absent/null key must mean `true`.
    #[serde(default = "default_delete_branch")]
    pub delete_branch: bool,
}

/// A single instance config view returned by the OpenAPI instance endpoints.
///
/// Upstream `apollo-portal` `OpenApiController` -> `OpenInstanceDTO`. It joins
/// the `InstanceConfig` (release binding) with the underlying `Instance`
/// (`ip`, `dataCenter`). `instance_app_id` is the app that *owns* the instance
/// config (the upstream `configAppId`); `app_id` is the namespace's app.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenInstanceDTO {
    /// The namespace's app id (`appId`).
    pub app_id: String,
    /// The app that owns this instance config (`instanceAppId` / `configAppId`).
    pub instance_app_id: String,
    /// The cluster name.
    pub cluster_name: String,
    /// The namespace name.
    pub namespace_name: String,
    /// The data center the instance belongs to (`dataCenter`).
    pub data_center: Option<String>,
    /// The instance IP address (`ip`).
    pub ip: String,
    /// The release key this instance is currently bound to (`releaseKey`).
    pub release_key: Option<String>,
    /// The release id this instance is currently bound to (`releaseId`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_id: Option<i64>,
    /// The last time this instance config was modified (`lastModifiedTime`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_modified_time: Option<String>,
}

/// Paged response for the OpenAPI instance endpoints.
///
/// Upstream wraps a `PageDTO<OpenInstanceDTO>` in `OpenInstancePageDTO` so the
/// same envelope is used by every instance listing endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenInstancePageDTO {
    /// The paged content.
    pub content: Vec<OpenInstanceDTO>,
    /// 1-based page index.
    pub page: i32,
    /// Page size.
    pub size: i32,
    /// Total number of matching rows.
    pub total: i64,
}

/// A single namespace's diff produced by the `items/diff` endpoint.
///
/// Upstream `apollo-portal` `ItemController.diff(...)` returns
/// `Map<namespaceName, ItemDiffs>`; each value carries the create/update/delete
/// item lists that would result from synchronizing the source items into that
/// target namespace. `namespace_name` identifies the target.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemDiffs {
    /// The target namespace name these diffs apply to.
    pub namespace_name: String,
    /// Items to create in the target namespace.
    pub create_items: Vec<ItemDTO>,
    /// Items to update in the target namespace.
    pub update_items: Vec<ItemDTO>,
    /// Items to delete in the target namespace.
    pub delete_items: Vec<ItemDTO>,
}

/// Request body for the `items/diff` and `items` (synchronize) endpoints.
///
/// Upstream `apollo-portal` `NamespaceSyncModel`: the items to sync plus the
/// list of target namespaces (`sync_to_namespaces`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NamespaceSyncModel {
    /// The namespace name of the source (the item set being synchronized from).
    pub namespace_name: String,
    /// The change sets (create/update/delete items) to synchronize.
    pub sync_items: ItemChangeSets,
    /// The target namespaces to synchronize the items into.
    #[serde(default)]
    pub sync_to_namespaces: Vec<String>,
}

/// Per-env cluster info returned by `env-cluster-info`.
///
/// Upstream `apollo-portal` `EnvClusterInfoDTO` carries `env` plus the list of
/// `ClusterInfoDTO` describing each cluster of that env.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvClusterInfo {
    /// The environment name (e.g. `DEV`, `PRO`).
    pub env: String,
    /// The clusters present under this env.
    pub clusters: Vec<ClusterInfoDTO>,
}

/// Env + cluster listing for an app.
///
/// Upstream `apollo-portal` `EnvClusterInfoDTO` is returned by
/// `openapi/v1/apps/{appId}/env-cluster-info`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvClusterInfoDTO {
    /// One entry per environment the app exists in.
    pub env_cluster_info: Vec<EnvClusterInfo>,
}

/// A cluster summary inside `EnvClusterInfo`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClusterInfoDTO {
    /// The cluster name.
    pub cluster_name: String,
    /// The cluster's parent (empty for the default cluster).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_cluster_name: Option<String>,
    /// The config app id (cluster app label).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_app_id: Option<String>,
}

/// Where an app namespace is used (which envs / clusters), returned by
/// `appnamespaces/{namespaceName}/usage`.
///
/// Upstream `apollo-portal` `AppNamespaceUsageDTO`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppNamespaceUsageDTO {
    /// The app namespace name.
    pub namespace_name: String,
    /// The environments where this app namespace is used.
    pub envs: Vec<String>,
    /// The clusters where this app namespace is used.
    pub clusters: Vec<String>,
    /// The apps that use this app namespace.
    pub used_by: Vec<String>,
}

/// An organization entry returned by `GET /openapi/v1/organizations`.
///
/// Upstream `apollo-portal` `OrganizationDTO` (`orgId` + `orgName`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrganizationDTO {
    /// The organization id.
    pub org_id: String,
    /// The organization name.
    pub org_name: String,
}

/// System information returned by `GET /openapi/v1/system-info`.
///
/// Upstream `apollo-portal` `SystemInfoDTO` (`apolloVersion` +
/// `gitCommitId`). batata fills these from the build-time cargo environment
/// variables.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemInfoDTO {
    /// The build version string.
    pub apollo_version: String,
    /// The git commit id of the build.
    pub git_commit_id: String,
}

/// Input for creating a distributed audit-log entry.
#[derive(Debug, Clone, Default)]
pub struct NewAuditLog {
    /// Trace identifier shared by entries from one request.
    pub trace_id: String,
    /// Span identifier of this operation.
    pub span_id: String,
    /// Parent span identifier, when nested.
    pub parent_span_id: Option<String>,
    /// Follows-from span identifier, when applicable.
    pub follows_from_span_id: Option<String>,
    /// The operator account or consumer id.
    pub operator: String,
    /// Upstream operation type.
    pub op_type: String,
    /// Upstream operation name.
    pub op_name: String,
    /// Human readable description.
    pub description: Option<String>,
    /// Creator of the row.
    pub created_by: Option<String>,
}

/// Input for creating an audit-log data influence.
#[derive(Debug, Clone, Default)]
pub struct NewAuditLogDataInfluence {
    /// The owning audit-log span.
    pub span_id: String,
    /// Influenced entity id.
    pub entity_id: String,
    /// Influenced entity name.
    pub entity_name: String,
    /// Changed field name.
    pub field_name: Option<String>,
    /// Value before the operation.
    pub old_value: Option<String>,
    /// Value after the operation.
    pub new_value: Option<String>,
    /// Creator of the row.
    pub created_by: Option<String>,
}

/// Input for recording a user-token authenticated request.
#[derive(Debug, Clone, Default)]
pub struct NewUserTokenAudit {
    /// The user token that authenticated the request.
    pub token_id: Option<i64>,
    /// The resolved portal account name.
    pub user_id: String,
    /// The request URI.
    pub uri: String,
    /// The HTTP method.
    pub method: String,
}

/// Input for recording a consumer management operation.
#[derive(Debug, Clone, Default)]
pub struct NewConsumerAudit {
    /// The consumer affected by the operation.
    pub consumer_id: i64,
    /// Operation name.
    pub op_name: String,
    /// Operator account name.
    pub op_by: String,
}

/// Distributed audit-log entry returned by the OpenAPI audit endpoints.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditLogDTO {
    /// Row id.
    pub id: Option<i64>,
    /// Trace identifier.
    pub trace_id: String,
    /// Span identifier.
    pub span_id: String,
    /// Parent span identifier.
    pub parent_span_id: Option<String>,
    /// Follows-from span identifier.
    pub follows_from_span_id: Option<String>,
    /// Operator account or consumer id.
    pub operator: String,
    /// Operation type.
    pub op_type: String,
    /// Operation name.
    pub op_name: String,
    /// Human readable description.
    pub description: Option<String>,
    /// Whether the row is soft-deleted.
    pub is_deleted: bool,
    /// Soft-delete timestamp.
    pub deleted_at: i64,
    /// Creation timestamp.
    pub data_change_created_time: Option<String>,
    /// Last update timestamp (upstream BaseDTO: `dataChangeLastModifiedTime`).
    #[serde(rename = "dataChangeLastModifiedTime", alias = "dataChangeLastTime")]
    pub data_change_last_time: Option<String>,
    /// Influenced entities and fields.
    pub data_influences: Vec<AuditLogDataInfluenceDTO>,
}

/// Data influence returned together with an audit-log entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditLogDataInfluenceDTO {
    /// Row id.
    pub id: Option<i64>,
    /// Influenced entity id.
    pub entity_id: String,
    /// Influenced entity name.
    pub entity_name: String,
    /// Changed field name.
    pub field_name: Option<String>,
    /// Value before the operation.
    pub field_old_value: Option<String>,
    /// Value after the operation.
    pub field_new_value: Option<String>,
}

/// User-token request audit record.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserTokenAuditDTO {
    /// Row id.
    pub id: Option<i64>,
    /// User token id.
    pub token_id: Option<i64>,
    /// Resolved portal account name.
    pub user_id: String,
    /// Request URI.
    pub uri: String,
    /// HTTP method.
    pub method: String,
    /// Request timestamp.
    pub created_time: String,
}

/// Consumer management audit record.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsumerAuditDTO {
    /// Row id.
    pub id: Option<i64>,
    /// Consumer id.
    pub consumer_id: i64,
    /// Operation name.
    pub op_name: String,
    /// Operator account name.
    pub op_by: String,
    /// Operation timestamp.
    pub op_time: String,
}

/// Apollo uses Gson with `FieldNamingPolicy.IDENTITY`, so the wire key is the
/// Java field name verbatim. Note that boolean fields keep their `is` prefix
/// (`isPublic`), unlike Jackson bean properties.
fn default_server_config_cluster() -> String {
    "default".to_string()
}

fn default_config_cluster_name() -> String {
    "default".to_string()
}

fn default_config_namespace_name() -> String {
    "default".to_string()
}

#[cfg(test)]
mod serde_naming_contract {
    use super::*;

    fn app() -> AppDTO {
        AppDTO {
            app_id: "app-1".to_string(),
            name: "demo".to_string(),
            org_id: "org-1".to_string(),
            org_name: "org".to_string(),
            owner_name: "alice".to_string(),
            owner_email: "alice@example.com".to_string(),
            data_change_created_by: None,
            data_change_last_modified_by: None,
            data_change_created_time: None,
            data_change_last_time: None,
        }
    }

    #[test]
    fn apollo_dtos_emit_camel_case_keys() {
        let value = serde_json::to_value(app()).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(object.get("appId").and_then(|v| v.as_str()), Some("app-1"));
        assert_eq!(object.get("orgId").and_then(|v| v.as_str()), Some("org-1"));
        assert_eq!(
            object.get("ownerEmail").and_then(|v| v.as_str()),
            Some("alice@example.com")
        );
        assert!(!object.contains_key("app_id"));

        let namespace = NamespaceDTO {
            app_id: "app-1".to_string(),
            cluster_name: "default".to_string(),
            namespace_name: "application".to_string(),
            format: None,
            is_public: Some(true),
            comment: None,
            data_change_created_by: None,
            data_change_last_modified_by: None,
            data_change_created_time: None,
            data_change_last_time: None,
        };
        let value = serde_json::to_value(namespace).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(
            object.get("clusterName").and_then(|v| v.as_str()),
            Some("default")
        );
        assert_eq!(
            object.get("namespaceName").and_then(|v| v.as_str()),
            Some("application")
        );
        // Upstream `NamespaceDTO` has no `format`/`isPublic`/`comment`: those
        // belong to `AppNamespaceDTO` and must never leak on the wire.
        assert!(!object.contains_key("isPublic"));
        assert!(!object.contains_key("format"));
        assert!(!object.contains_key("comment"));
        assert!(!object.contains_key("public"));
    }

    #[test]
    fn upstream_dto_field_shapes_are_preserved() {
        let release = ReleaseDTO {
            id: Some(7),
            release_key: "rk".into(),
            name: "r".into(),
            comment: None,
            app_id: "a".into(),
            cluster_name: "default".into(),
            namespace_name: "application".into(),
            configurations: Some("{}".into()),
            is_abandoned: Some(false),
            data_change_created_by: Some("alice".into()),
            data_change_last_modified_by: Some("alice".into()),
            data_change_created_time: Some("t1".into()),
            data_change_last_time: Some("t2".into()),
        };
        let value = serde_json::to_value(&release).unwrap();
        assert!(
            !value.as_object().unwrap().contains_key("releaseId"),
            "upstream ReleaseDTO has no releaseId"
        );
        assert_eq!(value["dataChangeLastModifiedBy"], json!("alice"));
        assert_eq!(value["dataChangeLastModifiedTime"], json!("t2"));

        let item: ItemDTO = serde_json::from_value(json!({
            "id": 3, "namespaceId": 66, "key": "k", "value": "v"
        }))
        .unwrap();
        assert_eq!(item.namespace_id, Some(66));
        assert_eq!(
            serde_json::to_value(&item).unwrap()["namespaceId"],
            json!(66)
        );
    }

    #[test]
    fn apollo_dtos_accept_camel_case_input() {
        let parsed: AppDTO = serde_json::from_str(
            r#"{"appId":"app-1","name":"demo","orgId":"org-1","orgName":"org","ownerName":"alice","ownerEmail":"a@b.c"}"#,
        )
        .unwrap();
        assert_eq!(parsed.app_id, "app-1");
        assert_eq!(parsed.owner_email, "a@b.c");
    }

    // ====================================================================
    // BaseDTO characterization (table-driven)
    // ====================================================================

    use serde::{Serialize, de::DeserializeOwned};
    use serde_json::{Value, json};

    /// `(name, minimal wire fixture, has dataChangeCreatedBy, has lastTime)`
    ///
    /// Covers every DTO in this module that carries upstream `BaseDTO` fields
    /// (the 21 classic ones plus the batata-specific import/audit records).
    fn base_field_dtos() -> Vec<(&'static str, Value, bool, bool)> {
        vec![
            (
                "AppDTO",
                json!({"appId":"a","name":"n","orgId":"o","orgName":"on","ownerName":"u","ownerEmail":"e"}),
                true,
                true,
            ),
            (
                "NamespaceDTO",
                json!({"appId":"a","clusterName":"c","namespaceName":"n"}),
                true,
                true,
            ),
            ("ItemDTO", json!({"key":"k","value":"v"}), true, true),
            (
                "ReleaseDTO",
                json!({"releaseKey":"rk","name":"n","appId":"a","clusterName":"c","namespaceName":"ns"}),
                true,
                true,
            ),
            ("ClusterDTO", json!({"name":"c","appId":"a"}), true, true),
            (
                "CommitDTO",
                json!({"changeSets":"{}","appId":"a","clusterName":"c","namespaceName":"ns"}),
                true,
                true,
            ),
            (
                "GrayReleaseRuleDTO",
                json!({"appId":"a","clusterName":"c","namespaceName":"ns","branchName":"b","releaseId":1}),
                true,
                false,
            ),
            (
                "InstanceDTO",
                json!({"appId":"a","clusterName":"c","dataCenter":"dc","ip":"127.0.0.1"}),
                false,
                true,
            ),
            (
                "ServerConfigDTO",
                json!({"key":"k","value":"v"}),
                true,
                false,
            ),
            (
                "AccessKeyDTO",
                json!({"appId":"a","secret":"s","mode":0,"enabled":true}),
                true,
                false,
            ),
            (
                "ReleaseHistoryDTO",
                json!({"appId":"a","clusterName":"c","namespaceName":"ns","branchName":"b","releaseId":2,"previousReleaseId":1,"operation":1,"operationContext":{}}),
                true,
                true,
            ),
            (
                "AppNamespaceDTO",
                json!({"name":"n","appId":"a","format":"properties","isPublic":true,"comment":""}),
                true,
                true,
            ),
            (
                "InstanceConfigDTO",
                json!({"instanceId":1,"namespaceName":"ns","clusterName":"c","releaseKey":"rk"}),
                true,
                true,
            ),
            (
                "AuditDTO",
                json!({"auditKey":"ak","entityName":"en","entityId":"ei","opName":"op","opTime":"t","opBy":"u","opClientIp":"ip"}),
                true,
                false,
            ),
            (
                "ConsumerDTO",
                json!({"appId":"a","name":"n","orgId":"o","orgName":"on","ownerName":"u","ownerEmail":"e"}),
                true,
                false,
            ),
            (
                "ConsumerTokenDTO",
                json!({"consumerId":1,"token":"t"}),
                true,
                false,
            ),
            (
                "PermissionDTO",
                json!({"permissionType":"CreateApplication","targetId":"t"}),
                true,
                false,
            ),
            (
                "RoleDTO",
                json!({"roleName":"r","roleType":1,"targetId":"t"}),
                true,
                false,
            ),
            (
                "UserDTO",
                json!({"username":"u","password":"p"}),
                true,
                false,
            ),
            (
                "ConsumerRoleDTO",
                json!({"consumerId":1,"roleId":2}),
                true,
                false,
            ),
            ("UserRoleDTO", json!({"userId":"u","roleId":2}), true, false),
            (
                "FavoriteDTO",
                json!({"userId":"u","appId":"a"}),
                true,
                false,
            ),
            (
                "ConfigImportDTO",
                json!({"appId":"a","clusterName":"c","namespaceName":"ns","items":[]}),
                true,
                false,
            ),
            (
                "AuditLogDTO",
                json!({"traceId":"tr","spanId":"sp","operator":"u","opType":"t","opName":"n","isDeleted":false,"deletedAt":0,"dataInfluences":[]}),
                false,
                true,
            ),
        ]
    }

    fn assert_base_fields<T: DeserializeOwned + Serialize>(
        name: &str,
        mut fixture: Value,
        has_created_by: bool,
        has_last_time: bool,
    ) -> Value {
        fixture["dataChangeCreatedBy"] = json!("alice");
        fixture["dataChangeCreatedTime"] = json!("created");
        if has_last_time {
            fixture["dataChangeLastModifiedTime"] = json!("last");
        }
        let parsed: T = serde_json::from_value(fixture)
            .unwrap_or_else(|e| panic!("{name}: fixture must deserialize: {e}"));
        let out = serde_json::to_value(parsed).unwrap();
        // AuditDTO carries only `dataChangeCreatedBy` upstream; the other
        // records also carry `dataChangeCreatedTime`.
        if out
            .as_object()
            .unwrap()
            .contains_key("dataChangeCreatedTime")
        {
            assert_eq!(out["dataChangeCreatedTime"], json!("created"), "{name}");
        }
        if has_created_by {
            assert_eq!(out["dataChangeCreatedBy"], json!("alice"), "{name}");
        }
        if has_last_time {
            assert_eq!(out["dataChangeLastModifiedTime"], json!("last"), "{name}");
            assert!(
                !out.as_object().unwrap().contains_key("dataChangeLastTime"),
                "{name} must not emit the legacy alias"
            );
        }
        out
    }

    /// One shared helper per DTO keeps the table readable: each row is
    /// deserialized and re-serialized through its own concrete type.
    macro_rules! check_base {
        ($name:expr, $fixture:expr, $created:expr, $last:expr, $ty:ty) => {{ assert_base_fields::<$ty>($name, $fixture, $created, $last) }};
    }

    #[test]
    fn all_base_dtos_round_trip_their_base_fields() {
        let cases = base_field_dtos();
        assert!(
            cases.len() >= 21,
            "expected at least the 21 BaseDTO-carrying DTOs, got {}",
            cases.len()
        );
        for (name, fixture, created, last) in cases {
            match name {
                "AppDTO" => {
                    check_base!(name, fixture, created, last, AppDTO);
                }
                "NamespaceDTO" => {
                    check_base!(name, fixture, created, last, NamespaceDTO);
                }
                "ItemDTO" => {
                    check_base!(name, fixture, created, last, ItemDTO);
                }
                "ReleaseDTO" => {
                    check_base!(name, fixture, created, last, ReleaseDTO);
                }
                "ClusterDTO" => {
                    check_base!(name, fixture, created, last, ClusterDTO);
                }
                "CommitDTO" => {
                    check_base!(name, fixture, created, last, CommitDTO);
                }
                "GrayReleaseRuleDTO" => {
                    check_base!(name, fixture, created, last, GrayReleaseRuleDTO);
                }
                "InstanceDTO" => {
                    check_base!(name, fixture, created, last, InstanceDTO);
                }
                "ServerConfigDTO" => {
                    check_base!(name, fixture, created, last, ServerConfigDTO);
                }
                "AccessKeyDTO" => {
                    check_base!(name, fixture, created, last, AccessKeyDTO);
                }
                "ReleaseHistoryDTO" => {
                    check_base!(name, fixture, created, last, ReleaseHistoryDTO);
                }
                "AppNamespaceDTO" => {
                    check_base!(name, fixture, created, last, AppNamespaceDTO);
                }
                "InstanceConfigDTO" => {
                    check_base!(name, fixture, created, last, InstanceConfigDTO);
                }
                "AuditDTO" => {
                    check_base!(name, fixture, created, last, AuditDTO);
                }
                "ConsumerDTO" => {
                    check_base!(name, fixture, created, last, ConsumerDTO);
                }
                "ConsumerTokenDTO" => {
                    check_base!(name, fixture, created, last, ConsumerTokenDTO);
                }
                "PermissionDTO" => {
                    check_base!(name, fixture, created, last, PermissionDTO);
                }
                "RoleDTO" => {
                    check_base!(name, fixture, created, last, RoleDTO);
                }
                "UserDTO" => {
                    check_base!(name, fixture, created, last, UserDTO);
                }
                "ConsumerRoleDTO" => {
                    check_base!(name, fixture, created, last, ConsumerRoleDTO);
                }
                "UserRoleDTO" => {
                    check_base!(name, fixture, created, last, UserRoleDTO);
                }
                "FavoriteDTO" => {
                    check_base!(name, fixture, created, last, FavoriteDTO);
                }
                "ConfigImportDTO" => {
                    check_base!(name, fixture, created, last, ConfigImportDTO);
                }
                "AuditLogDTO" => {
                    check_base!(name, fixture, created, last, AuditLogDTO);
                }
                other => panic!("table entry {other} has no concrete type assertion"),
            }
        }
    }

    #[test]
    fn all_eleven_data_change_last_time_aliases_are_accepted() {
        let aliased: Vec<_> = base_field_dtos()
            .into_iter()
            .filter(|(_, _, _, has_last)| *has_last)
            .collect();
        assert_eq!(
            aliased.len(),
            11,
            "upstream audit identified eleven aliases"
        );
        for (name, mut fixture, _, _) in aliased {
            fixture["dataChangeLastTime"] = json!("legacy-time");
            let out = match name {
                "AppDTO" => assert_base_fields::<AppDTO>(name, fixture, false, false),
                "NamespaceDTO" => assert_base_fields::<NamespaceDTO>(name, fixture, false, false),
                "ItemDTO" => assert_base_fields::<ItemDTO>(name, fixture, false, false),
                "ReleaseDTO" => assert_base_fields::<ReleaseDTO>(name, fixture, false, false),
                "ClusterDTO" => assert_base_fields::<ClusterDTO>(name, fixture, false, false),
                "CommitDTO" => assert_base_fields::<CommitDTO>(name, fixture, false, false),
                "ReleaseHistoryDTO" => {
                    assert_base_fields::<ReleaseHistoryDTO>(name, fixture, false, false)
                }
                "AppNamespaceDTO" => {
                    assert_base_fields::<AppNamespaceDTO>(name, fixture, false, false)
                }
                "InstanceDTO" => assert_base_fields::<InstanceDTO>(name, fixture, false, false),
                "InstanceConfigDTO" => {
                    assert_base_fields::<InstanceConfigDTO>(name, fixture, false, false)
                }
                "AuditLogDTO" => assert_base_fields::<AuditLogDTO>(name, fixture, false, false),
                other => panic!("missing alias case for {other}"),
            };
            // The legacy key is accepted on input but canonical on output.
            assert_eq!(
                out["dataChangeLastModifiedTime"],
                json!("legacy-time"),
                "{name}"
            );
            assert!(
                !out.as_object().unwrap().contains_key("dataChangeLastTime"),
                "{name}"
            );
        }
    }

    #[test]
    fn audit_log_dto_emits_null_last_modified_time() {
        let (_, fixture, _, _) = base_field_dtos()
            .into_iter()
            .find(|(name, _, _, _)| *name == "AuditLogDTO")
            .unwrap();
        let mut legacy_null = fixture.clone();
        legacy_null["dataChangeLastTime"] = Value::Null;
        let parsed: AuditLogDTO = serde_json::from_value(legacy_null).unwrap();
        assert!(parsed.data_change_last_time.is_none());
        let out = serde_json::to_value(parsed).unwrap();
        // Unlike the other six DTOs, AuditLogDTO has no skip_serializing_if on
        // this field: upstream emits the JSON null explicitly.
        assert!(
            out.as_object()
                .unwrap()
                .contains_key("dataChangeLastModifiedTime")
        );
        assert_eq!(out["dataChangeLastModifiedTime"], Value::Null);

        let mut canonical_null = fixture;
        canonical_null["dataChangeLastModifiedTime"] = Value::Null;
        let parsed: AuditLogDTO = serde_json::from_value(canonical_null).unwrap();
        assert_eq!(
            serde_json::to_value(parsed).unwrap()["dataChangeLastModifiedTime"],
            Value::Null
        );
    }

    #[test]
    fn gray_release_rule_accepts_legacy_string_and_array_rule_items() {
        let mut base = json!({
            "appId":"a","clusterName":"c","namespaceName":"ns","branchName":"b","releaseId":1
        });
        base["rules"] = json!("[{\"clientAppId\":\"legacy\",\"clientIpList\":[\"*\"]}]");
        let legacy: GrayReleaseRuleDTO = serde_json::from_value(base.clone()).unwrap();
        // The alias and canonical key must not be supplied together: serde
        // treats them as the same field and would reject the duplicate.
        base.as_object_mut().unwrap().remove("rules");
        base["ruleItems"] = json!([{"clientAppId":"legacy","clientIpList":["*"]}]);
        let array: GrayReleaseRuleDTO = serde_json::from_value(base).unwrap();
        assert_eq!(legacy.rule_items, array.rule_items);
        let out = serde_json::to_value(legacy).unwrap();
        assert_eq!(out["ruleItems"][0]["clientAppId"], json!("legacy"));
        assert!(!out.as_object().unwrap().contains_key("rules"));

        let empty: GrayReleaseRuleDTO = serde_json::from_value(json!({
            "appId":"a","clusterName":"c","namespaceName":"ns","branchName":"b","releaseId":1,
            "rules":""
        }))
        .unwrap();
        assert_eq!(empty.rule_items, Some(vec![]));
    }

    #[test]
    fn access_key_emits_enabled_and_reads_is_enabled_alias() {
        for (key, expected) in [("enabled", true), ("isEnabled", false)] {
            let mut fixture = json!({"appId":"a","secret":"s","mode":0});
            fixture[key] = json!(expected);
            let parsed: AccessKeyDTO = serde_json::from_value(fixture).unwrap();
            assert_eq!(parsed.is_enabled, expected, "{key}");
            let out = serde_json::to_value(parsed).unwrap();
            assert_eq!(out["enabled"], json!(expected), "{key}");
            assert!(!out.as_object().unwrap().contains_key("isEnabled"), "{key}");
        }
    }

    #[test]
    fn source_guard_keeps_alias_and_rename_attributes_intact() {
        let source = include_str!("dto.rs");
        let alias_count = source.matches("alias = \"dataChangeLastTime\"").count();
        assert_eq!(alias_count, 11, "eleven DTOs must keep the legacy alias");
        assert_eq!(
            source
                .matches("#[serde(rename = \"enabled\", alias = \"isEnabled\")]")
                .count(),
            1
        );
        assert_eq!(source.matches("alias = \"rules\"").count(), 1);
    }
}
