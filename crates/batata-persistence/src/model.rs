//! Domain model types for the persistence abstraction layer
//!
//! These types are used as return values from the persistence traits,
//! decoupled from specific storage backends.

use serde::{Deserialize, Serialize};

/// Basic user information returned from persistence
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserInfo {
    /// Username (unique login identifier).
    pub username: String,
    /// Hashed password. Empty/sentinel for externally sourced users.
    pub password: String,
    /// Whether the account is enabled.
    pub enabled: bool,
    /// Identity source: "local" (default), "oauth", or "ldap".
    #[serde(default = "default_user_source")]
    pub source: String,
}

fn default_user_source() -> String {
    "local".to_string()
}

/// Role assignment information
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleInfo {
    /// Role name (e.g. `ROLE_ADMIN`).
    pub role: String,
    /// Username this role assignment belongs to.
    pub username: String,
}

/// Permission information
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionInfo {
    /// Role this permission is granted to.
    pub role: String,
    /// Resource pattern the permission applies to.
    pub resource: String,
    /// Allowed action on the resource (e.g. `r`, `w`).
    pub action: String,
}

// ============================================================================
// AI Resource persistence models
// ============================================================================

/// AI resource metadata (storage-agnostic representation of ai_resource row)
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiResourceInfo {
    /// Primary key.
    pub id: i64,
    /// Resource name.
    pub name: String,
    /// Resource type (e.g. `skill`, `agentspec`).
    pub resource_type: String,
    /// Optional human-readable description.
    pub description: Option<String>,
    /// Optional lifecycle status.
    pub status: Option<String>,
    /// Owning namespace ID.
    pub namespace_id: String,
    /// Optional comma-separated business tags.
    pub biz_tags: Option<String>,
    /// Optional opaque extension JSON.
    pub ext: Option<String>,
    /// Origin of the resource (e.g. `user`, `system`).
    pub from: String,
    /// Optional serialized version metadata.
    pub version_info: Option<String>,
    /// Optimistic-lock version for `version_info` updates.
    pub meta_version: i64,
    /// Visibility scope (e.g. `PUBLIC`, `PRIVATE`).
    pub scope: String,
    /// Owner username.
    pub owner: String,
    /// Number of downloads.
    pub download_count: i64,
    /// Creation timestamp (string form).
    pub gmt_create: Option<String>,
    /// Last modification timestamp (string form).
    pub gmt_modified: Option<String>,
}

/// AI resource version (storage-agnostic representation of ai_resource_version row)
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiResourceVersionInfo {
    /// Primary key.
    pub id: i64,
    /// Resource type (e.g. `skill`, `agentspec`).
    pub resource_type: String,
    /// Optional author username.
    pub author: Option<String>,
    /// Resource name.
    pub name: String,
    /// Optional description.
    pub description: Option<String>,
    /// Lifecycle status.
    pub status: String,
    /// Version string.
    pub version: String,
    /// Owning namespace ID.
    pub namespace_id: String,
    /// Optional serialized storage location.
    pub storage: Option<String>,
    /// Optional serialized publish pipeline metadata.
    pub publish_pipeline_info: Option<String>,
    /// Number of downloads.
    pub download_count: i64,
    /// Creation timestamp (string form).
    pub gmt_create: Option<String>,
    /// Last modification timestamp (string form).
    pub gmt_modified: Option<String>,
}

/// AI resource search document (storage-agnostic representation of an
/// `ai_resource_search_document` row)
///
/// Mirrors upstream Nacos: one document per resource version, uniquely keyed by
/// (`namespace_id`, `resource_type`, `resource_name`, `resource_version`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AiResourceSearchDocumentInfo {
    /// Primary key.
    pub id: i64,
    /// Owning namespace ID.
    pub namespace_id: String,
    /// Resource type (e.g. `skill`, `mcp`).
    pub resource_type: String,
    /// Resource name.
    pub resource_name: String,
    /// Resource version.
    pub resource_version: String,
    /// Name shown in search results.
    pub display_name: String,
    /// Optional description.
    pub description: Option<String>,
    /// Serialized tags JSON.
    pub tags: Option<String>,
    /// Serialized capabilities JSON.
    pub capabilities: Option<String>,
    /// Serialized representative queries JSON.
    pub representative_queries: Option<String>,
    /// Serialized metadata JSON.
    pub metadata: Option<String>,
    /// Digest of the indexed source content, used to skip unchanged rebuilds.
    pub source_digest: String,
    /// Document status (`enabled` or `pending`).
    pub status: String,
    /// How the document was generated (`auto` upstream).
    pub generate_mode: String,
    /// Creation timestamp (string form).
    pub gmt_create: Option<String>,
    /// Last modification timestamp (string form).
    pub gmt_modified: Option<String>,
}

/// AI resource search chunk (storage-agnostic representation of an
/// `ai_resource_search_chunk` row)
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AiResourceSearchChunkInfo {
    /// Primary key.
    pub id: i64,
    /// Owning search document ID.
    pub document_id: i64,
    /// Owning namespace ID.
    pub namespace_id: String,
    /// Resource type (e.g. `skill`, `mcp`).
    pub resource_type: String,
    /// Resource name.
    pub resource_name: String,
    /// Resource version.
    pub resource_version: String,
    /// Chunk type (e.g. `description`, `capability`, `skill_content`).
    pub chunk_type: String,
    /// Raw chunk text.
    pub chunk_text: String,
    /// Normalized chunk text used for matching.
    pub canonical_text: String,
    /// Optional language code.
    pub language: Option<String>,
    /// Hash of the chunk content, used to skip unchanged rebuilds.
    pub chunk_hash: String,
    /// Serialized metadata JSON.
    pub metadata: Option<String>,
    /// Chunk status.
    pub status: String,
    /// Creation timestamp (string form).
    pub gmt_create: Option<String>,
    /// Last modification timestamp (string form).
    pub gmt_modified: Option<String>,
}

/// One keyword search hit (a matching `ai_resource_search_chunk` row).
///
/// `score` follows upstream: 1.0 when the canonical text matches, 0.8 when only
/// the raw chunk text matches, and 0.4 otherwise.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AiResourceSearchHitInfo {
    /// Owning search document ID.
    pub document_id: i64,
    /// Matching chunk ID.
    pub chunk_id: i64,
    /// Resource type.
    pub resource_type: String,
    /// Resource name.
    pub resource_name: String,
    /// Resource version.
    pub resource_version: String,
    /// Chunk type.
    pub chunk_type: String,
    /// Match score.
    pub score: f64,
}

/// AI resource async task (storage-agnostic representation of an
/// `ai_resource_task` row)
///
/// Upstream uses this as a lease-based queue: a worker takes a lease, runs one
/// stage, then either advances the stage or reschedules with a backoff.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AiResourceTaskInfo {
    /// Unique task key (primary key, not auto-increment).
    pub task_key: String,
    /// Owning namespace ID.
    pub namespace_id: String,
    /// Task type (upstream: `search_index`).
    pub task_type: String,
    /// Current stage (upstream: `base_index`, `llm_enhancement`).
    pub task_stage: String,
    /// Task status.
    pub status: String,
    /// Serialized task input JSON.
    pub task_payload: String,
    /// Serialized task result JSON.
    pub task_result: Option<String>,
    /// Number of retries spent on the current stage.
    pub retry_count: i32,
    /// Optimistic-lock revision of the task row.
    pub revision: i64,
    /// Lease token held by the worker currently processing the task.
    pub lease_token: i64,
    /// Earliest execution time, Unix epoch milliseconds.
    pub next_execute_at: i64,
    /// Lease expiry time, Unix epoch milliseconds.
    pub lease_expire_at: Option<i64>,
    /// Most recent error message.
    pub last_error: Option<String>,
    /// Creation timestamp (string form).
    pub gmt_create: Option<String>,
    /// Last modification timestamp (string form).
    pub gmt_modified: Option<String>,
}

/// Pipeline execution (storage-agnostic representation of pipeline_execution row)
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineExecutionInfo {
    /// Unique execution ID.
    pub execution_id: String,
    /// Resource type the pipeline ran for.
    pub resource_type: String,
    /// Resource name the pipeline ran for.
    pub resource_name: String,
    /// Optional owning namespace ID.
    pub namespace_id: Option<String>,
    /// Optional resource version.
    pub version: Option<String>,
    /// Execution status.
    pub status: String,
    /// Serialized pipeline definition.
    pub pipeline: String,
    /// Creation time (epoch millis).
    pub create_time: i64,
    /// Last update time (epoch millis).
    pub update_time: i64,
}

/// Filter parameters for ai_resource list queries.
///
/// Used by `AiResourcePersistence::ai_resource_list` to apply
/// visibility-aware filtering (scope, owner) alongside name search.
#[derive(Debug, Clone, Default)]
pub struct AiResourceListFilter<'a> {
    /// Optional name substring (or exact) match.
    pub name_filter: Option<&'a str>,
    /// When true, `name_filter` matches exactly instead of as a substring.
    pub search_accurate: bool,
    /// When true, order results by download count descending.
    pub order_by_downloads: bool,
    /// Filter by exact scope value (e.g., "PUBLIC", "PRIVATE")
    pub scope_filter: Option<&'a str>,
    /// Filter by exact owner value
    pub owner_filter: Option<&'a str>,
    /// When true alongside owner_filter, also include PUBLIC resources
    pub include_public_for_owner: bool,
}

impl<'a> AiResourceListFilter<'a> {
    /// Create an empty filter with default (no-op) settings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the name filter and whether matching is exact.
    pub fn with_name_filter(mut self, name: Option<&'a str>, accurate: bool) -> Self {
        self.name_filter = name;
        self.search_accurate = accurate;
        self
    }

    /// Enable or disable ordering results by download count.
    pub fn with_order_by_downloads(mut self, enabled: bool) -> Self {
        self.order_by_downloads = enabled;
        self
    }

    /// Set the exact scope filter.
    pub fn with_scope(mut self, scope: Option<&'a str>) -> Self {
        self.scope_filter = scope;
        self
    }

    /// Set the exact owner filter and whether PUBLIC resources are included.
    pub fn with_owner(mut self, owner: Option<&'a str>, include_public: bool) -> Self {
        self.owner_filter = owner;
        self.include_public_for_owner = include_public;
        self
    }
}

/// Generic paginated result (re-exported from batata-common)
pub use batata_common::model::Page;

/// Storage backend type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StorageBackend {
    /// External database (MySQL/PostgreSQL via SeaORM)
    ExternalDb,
    /// Embedded RocksDB (no external DB required)
    Embedded,
}

impl std::fmt::Display for StorageBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StorageBackend::ExternalDb => write!(f, "external_db"),
            StorageBackend::Embedded => write!(f, "embedded"),
        }
    }
}

/// Deployment topology
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeployTopology {
    /// Single node
    Standalone,
    /// Raft consensus cluster
    Cluster,
}

impl std::fmt::Display for DeployTopology {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeployTopology::Standalone => write!(f, "standalone"),
            DeployTopology::Cluster => write!(f, "cluster"),
        }
    }
}

/// Storage mode for the persistence layer (derived from StorageBackend + DeployTopology)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StorageMode {
    /// External database (MySQL/PostgreSQL via SeaORM)
    ExternalDb,
    /// Standalone embedded RocksDB (single node, no external DB)
    StandaloneEmbedded,
    /// Distributed embedded RocksDB (Raft cluster, no external DB)
    DistributedEmbedded,
}

impl StorageMode {
    /// Derive StorageMode from the two independent dimensions
    pub fn from_dimensions(backend: StorageBackend, topology: DeployTopology) -> Self {
        match (backend, topology) {
            (StorageBackend::ExternalDb, _) => StorageMode::ExternalDb,
            (StorageBackend::Embedded, DeployTopology::Standalone) => {
                StorageMode::StandaloneEmbedded
            }
            (StorageBackend::Embedded, DeployTopology::Cluster) => StorageMode::DistributedEmbedded,
        }
    }

    /// Return the storage backend of this mode.
    pub fn backend(&self) -> StorageBackend {
        match self {
            StorageMode::ExternalDb => StorageBackend::ExternalDb,
            StorageMode::StandaloneEmbedded | StorageMode::DistributedEmbedded => {
                StorageBackend::Embedded
            }
        }
    }

    /// Return the deploy topology of this mode.
    pub fn topology(&self) -> DeployTopology {
        match self {
            StorageMode::ExternalDb | StorageMode::StandaloneEmbedded => DeployTopology::Standalone,
            StorageMode::DistributedEmbedded => DeployTopology::Cluster,
        }
    }
}

impl std::fmt::Display for StorageMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StorageMode::ExternalDb => write!(f, "external_db"),
            StorageMode::StandaloneEmbedded => write!(f, "standalone_embedded"),
            StorageMode::DistributedEmbedded => write!(f, "distributed_embedded"),
        }
    }
}

impl std::str::FromStr for StorageMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "external_db" => Ok(StorageMode::ExternalDb),
            "standalone_embedded" => Ok(StorageMode::StandaloneEmbedded),
            "distributed_embedded" => Ok(StorageMode::DistributedEmbedded),
            _ => Err(format!("Invalid storage mode: {}", s)),
        }
    }
}

/// Namespace information
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NamespaceInfo {
    /// Unique namespace identifier.
    pub namespace_id: String,
    /// Human-readable namespace name.
    pub namespace_name: String,
    /// Namespace description.
    pub namespace_desc: String,
    /// Number of configs contained in the namespace.
    pub config_count: i64,
    /// Config quota for the namespace.
    pub quota: i32,
}

/// Config information stored in embedded backends
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ConfigStorageData {
    /// Primary key.
    pub id: i64,
    /// Config data ID.
    pub data_id: String,
    /// Config group.
    pub group: String,
    /// Tenant ID (namespace).
    pub tenant: String,
    /// Config content.
    pub content: String,
    /// MD5 hash of the content.
    pub md5: String,
    /// Owning application name.
    pub app_name: String,
    /// Config type (e.g. `properties`, `yaml`).
    pub config_type: String,
    /// Description.
    pub desc: String,
    /// Usage notes.
    pub r#use: String,
    /// Effect description.
    pub effect: String,
    /// Schema.
    pub schema: String,
    /// Comma-separated config tags.
    pub config_tags: String,
    /// Encrypted data key (for encrypted content).
    pub encrypted_data_key: String,
    /// User who created/modified the config.
    pub src_user: String,
    /// Source IP of the last modification.
    pub src_ip: String,
    /// Creation time (epoch millis).
    pub created_time: i64,
    /// Modification time (epoch millis).
    pub modified_time: i64,
}

impl ConfigStorageData {
    /// Convert a typed RocksDB record with its persistent numeric config ID.
    ///
    /// The ID comes from the reversible `CF_CONFIG_ID` index, not from the
    /// bincode `StoredConfig` value; optional strings collapse to `""` whether
    /// stored as `None` or `Some("")`.
    pub fn from_stored_with_id(
        stored: batata_consistency::raft::state_machine::StoredConfig,
        id: i64,
    ) -> Self {
        Self {
            id,
            data_id: stored.data_id,
            group: stored.group,
            tenant: stored.tenant,
            content: stored.content,
            md5: stored.md5,
            app_name: stored.app_name.unwrap_or_default(),
            config_type: stored.config_type.unwrap_or_default(),
            desc: stored.desc.unwrap_or_default(),
            r#use: stored.r#use.unwrap_or_default(),
            effect: stored.effect.unwrap_or_default(),
            schema: stored.schema.unwrap_or_default(),
            config_tags: stored.config_tags.unwrap_or_default(),
            encrypted_data_key: stored.encrypted_data_key.unwrap_or_default(),
            src_user: stored.src_user.unwrap_or_default(),
            src_ip: stored.src_ip.unwrap_or_default(),
            created_time: stored.created_time,
            modified_time: stored.modified_time,
        }
    }
}

impl From<batata_consistency::raft::state_machine::StoredConfig> for ConfigStorageData {
    /// Convert a typed RocksDB record without an ID lookup (`id = 0`).
    ///
    /// Only intended for tests and legacy callers; production read paths use
    /// [`Self::from_stored_with_id`] so upstream numeric IDs are preserved.
    fn from(stored: batata_consistency::raft::state_machine::StoredConfig) -> Self {
        Self::from_stored_with_id(stored, 0)
    }
}

#[cfg(test)]
mod stored_config_conversion_tests {
    use super::*;

    #[test]
    fn from_stored_with_id_preserves_numeric_identity() {
        let stored = batata_consistency::raft::state_machine::StoredConfig {
            data_id: "app.yml".to_string(),
            group: "DEFAULT_GROUP".to_string(),
            tenant: "public".to_string(),
            content: "v1".to_string(),
            md5: "abc".to_string(),
            ..Default::default()
        };
        let data = ConfigStorageData::from_stored_with_id(stored, 12345);
        assert_eq!(data.id, 12345);
        assert_eq!(data.data_id, "app.yml");
        assert_eq!(data.md5, "abc");
        assert!(data.app_name.is_empty());
    }
}

/// Config history entry stored in embedded backends
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ConfigHistoryStorageData {
    /// Primary key of the history entry.
    pub id: i64,
    /// Config data ID.
    pub data_id: String,
    /// Config group.
    pub group: String,
    /// Tenant ID (namespace).
    pub tenant: String,
    /// Config content at this historical version.
    pub content: String,
    /// MD5 hash of the content.
    pub md5: String,
    /// Owning application name.
    pub app_name: String,
    /// User who performed the operation.
    pub src_user: String,
    /// Source IP of the operation.
    pub src_ip: String,
    /// Operation type (`I`, `U`, `D`).
    pub op_type: String,
    /// Publish type (e.g. `formal`).
    pub publish_type: String,
    /// Gray (beta) config name, if applicable.
    pub gray_name: String,
    /// Serialized extension info (tags, desc, etc.).
    pub ext_info: String,
    /// Encrypted data key.
    pub encrypted_data_key: String,
    /// Creation time (epoch millis).
    pub created_time: i64,
    /// Modification time (epoch millis).
    pub modified_time: i64,
}

/// Capacity information for tenant or group quotas
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CapacityInfo {
    /// Unique identifier
    pub id: Option<i64>,
    /// Tenant ID or Group ID
    pub identifier: String,
    /// Maximum number of configs allowed
    pub quota: i32,
    /// Current usage count
    pub usage: i32,
    /// Maximum config size in bytes
    pub max_size: i32,
    /// Maximum aggregate config count
    pub max_aggr_count: i32,
    /// Maximum aggregate config size
    pub max_aggr_size: i32,
    /// Maximum history count
    pub max_history_count: i32,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

/// Gray config data stored in embedded backends
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ConfigGrayStorageData {
    /// Storage row id, mapped by upstream `ConfigInfoGrayWrapperRowMapper` into
    /// `ConfigGrayInfo.id`. `#[serde(default)]` keeps legacy RocksDB entries
    /// decodable.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub id: i64,
    /// Config data ID.
    pub data_id: String,
    /// Config group.
    pub group: String,
    /// Tenant ID (namespace).
    pub tenant: String,
    /// Gray config content.
    pub content: String,
    /// MD5 hash of the content.
    pub md5: String,
    /// Owning application name.
    pub app_name: String,
    /// Gray (beta) config name.
    pub gray_name: String,
    /// Gray rule expression.
    pub gray_rule: String,
    /// Encrypted data key.
    pub encrypted_data_key: String,
    /// User who created/modified the config.
    pub src_user: String,
    /// Source IP of the last modification.
    pub src_ip: String,
    /// Creation time (epoch millis).
    pub created_time: i64,
    /// Modification time (epoch millis).
    pub modified_time: i64,
}

/// Build upstream-compatible `history.ext_info` for formal config operations.
///
/// Mirrors `ConfigExtInfoUtil.getExtInfoFromAllInfo` and
/// `ConfigExtInfoUtil.getExtraInfoFromAdvanceInfoMap`: blank values are omitted
/// and `desc` / `use` / `schema` use the mapped `c_desc` / `c_use` / `c_schema`
/// keys (which `ConfigHistoryDetailInfo.schema` reads back).
pub fn build_formal_ext_info(
    config_type: &str,
    config_tags: &str,
    effect: &str,
    src_user: &str,
    desc: &str,
    use_: &str,
    schema: &str,
) -> String {
    let mut ext = serde_json::Map::new();
    for (key, value) in [
        ("type", config_type),
        ("config_tags", config_tags),
        ("effect", effect),
        ("src_user", src_user),
        ("c_desc", desc),
        ("c_use", use_),
        ("c_schema", schema),
    ] {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            ext.insert(
                key.to_string(),
                serde_json::Value::String(trimmed.to_string()),
            );
        }
    }
    serde_json::Value::Object(ext).to_string()
}

impl ConfigGrayStorageData {
    /// Returns the stored row id, or a stable positive synthetic id derived
    /// from the gray key for backends without auto-increment ids.
    ///
    /// Upstream `ConfigBasicInfo.id` is documented as an opaque row id whose
    /// value differs across datasources; a stable non-zero value keeps the
    /// embedded/Raft backends consistent with that contract.
    pub fn stable_id(&self) -> i64 {
        if self.id != 0 {
            return self.id;
        }
        let key = format!(
            "{}:{}:{}:{}",
            self.tenant, self.group, self.data_id, self.gray_name
        );
        // FNV-1a 64-bit over the key, masked to a positive i64.
        let mut hash: u64 = 0xcbf29ce484222325;
        for byte in key.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        (hash & i64::MAX as u64) as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use batata_consistency::raft::state_machine::StoredConfig;

    /// The typed conversion must be indistinguishable from the JSON path that
    /// the public wire API used before it (including `id = 0`).
    #[test]
    fn test_stored_config_to_config_storage_data_matches_json_path() {
        let mut stored = StoredConfig {
            data_id: "d".into(),
            group: "g".into(),
            tenant: "t".into(),
            content: "content".into(),
            md5: crate::content_md5("content"),
            config_type: Some("properties".into()),
            app_name: Some("app".into()),
            config_tags: Some("tag1,tag2".into()),
            desc: Some("desc".into()),
            r#use: Some("use".into()),
            effect: Some("effect".into()),
            schema: Some("schema".into()),
            encrypted_data_key: Some("key".into()),
            src_user: Some("alice".into()),
            src_ip: Some("127.0.0.1".into()),
            created_time: 1,
            modified_time: 2,
        };
        let json = serde_json::to_value(&stored).unwrap();
        // Reuse the same field-by-field defaults as the public JSON helper by
        // asserting against its output shape (the helper lives in embedded).
        let typed: ConfigStorageData = stored.clone().into();
        assert_eq!(typed.id, 0);
        assert_eq!(typed.data_id, json["data_id"].as_str().unwrap());
        assert_eq!(typed.group, json["group"].as_str().unwrap());
        assert_eq!(typed.tenant, json["tenant"].as_str().unwrap());
        assert_eq!(typed.content, json["content"].as_str().unwrap());
        assert_eq!(typed.md5, json["md5"].as_str().unwrap());
        assert_eq!(typed.config_type, json["config_type"].as_str().unwrap());
        assert_eq!(typed.app_name, json["app_name"].as_str().unwrap());
        assert_eq!(typed.config_tags, json["config_tags"].as_str().unwrap());
        assert_eq!(typed.desc, json["desc"].as_str().unwrap());
        assert_eq!(typed.r#use, json["use"].as_str().unwrap());
        assert_eq!(typed.effect, json["effect"].as_str().unwrap());
        assert_eq!(typed.schema, json["schema"].as_str().unwrap());
        assert_eq!(
            typed.encrypted_data_key,
            json["encrypted_data_key"].as_str().unwrap()
        );
        assert_eq!(typed.src_user, json["src_user"].as_str().unwrap());
        assert_eq!(typed.src_ip, json["src_ip"].as_str().unwrap());
        assert_eq!(typed.created_time, 1);
        assert_eq!(typed.modified_time, 2);

        // `None` and `Some("")` must both collapse to the empty string.
        stored.app_name = None;
        stored.config_type = Some(String::new());
        stored.desc = None;
        stored.r#use = Some(String::new());
        let typed: ConfigStorageData = stored.into();
        assert_eq!(typed.app_name, "");
        assert_eq!(typed.config_type, "");
        assert_eq!(typed.desc, "");
        assert_eq!(typed.r#use, "");
        assert_eq!(typed.id, 0);
    }

    #[test]
    fn test_storage_mode_display() {
        assert_eq!(StorageMode::ExternalDb.to_string(), "external_db");
        assert_eq!(
            StorageMode::StandaloneEmbedded.to_string(),
            "standalone_embedded"
        );
        assert_eq!(
            StorageMode::DistributedEmbedded.to_string(),
            "distributed_embedded"
        );
    }

    #[test]
    fn test_storage_mode_from_str() {
        assert_eq!(
            "external_db".parse::<StorageMode>().unwrap(),
            StorageMode::ExternalDb
        );
        assert_eq!(
            "standalone_embedded".parse::<StorageMode>().unwrap(),
            StorageMode::StandaloneEmbedded
        );
        assert_eq!(
            "distributed_embedded".parse::<StorageMode>().unwrap(),
            StorageMode::DistributedEmbedded
        );
        assert!("invalid".parse::<StorageMode>().is_err());
    }

    #[test]
    fn test_page_new() {
        let page = Page::<String>::new(100, 1, 10, vec!["a".to_string()]);
        assert_eq!(page.total_count, 100);
        assert_eq!(page.page_number, 1);
        assert_eq!(page.pages_available, 10);
        assert_eq!(page.page_items.len(), 1);
    }

    #[test]
    fn test_page_empty() {
        let page = Page::<String>::empty();
        assert_eq!(page.total_count, 0);
        assert!(page.page_items.is_empty());
    }

    #[test]
    fn test_page_with_items() {
        let items = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let page = Page::new(30, 2, 10, items);
        assert_eq!(page.total_count, 30);
        assert_eq!(page.page_number, 2);
        assert_eq!(page.pages_available, 3);
        assert_eq!(page.page_items.len(), 3);
    }

    #[test]
    fn test_page_rounding_up() {
        // 11 items with page size 5 = 3 pages (ceil(11/5))
        let page = Page::<String>::new(11, 1, 5, vec![]);
        assert_eq!(page.pages_available, 3);
    }

    #[test]
    fn test_page_single_page() {
        let page = Page::<String>::new(3, 1, 10, vec![]);
        assert_eq!(page.pages_available, 1);
    }

    #[test]
    fn test_page_large_dataset() {
        let page = Page::<String>::new(1_000_000, 100, 100, vec![]);
        assert_eq!(page.pages_available, 10_000);
    }

    #[test]
    fn test_page_serialization() {
        let page = Page::new(10, 1, 5, vec!["item1".to_string()]);
        let json = serde_json::to_string(&page).unwrap();
        assert!(json.contains("\"totalCount\":10"));
        assert!(json.contains("\"pageNumber\":1"));
        assert!(json.contains("\"pagesAvailable\":2"));
        assert!(json.contains("\"pageItems\":[\"item1\"]"));
    }

    #[test]
    fn test_page_deserialization() {
        let json = r#"{"totalCount":5,"pageNumber":1,"pagesAvailable":1,"pageItems":["a","b"]}"#;
        let page: Page<String> = serde_json::from_str(json).unwrap();
        assert_eq!(page.total_count, 5);
        assert_eq!(page.page_items.len(), 2);
    }

    #[test]
    fn test_storage_mode_invalid_from_str() {
        assert!("mysql".parse::<StorageMode>().is_err());
        assert!("ExternalDb".parse::<StorageMode>().is_err());
        assert!("".parse::<StorageMode>().is_err());
    }

    #[test]
    fn test_user_info_creation() {
        let user = UserInfo {
            username: "admin".to_string(),
            password: "hashed".to_string(),
            enabled: true,
            source: "local".to_string(),
        };
        assert_eq!(user.username, "admin");
        assert!(user.enabled);
    }

    #[test]
    fn test_user_info_serialization() {
        let user = UserInfo {
            username: "test".to_string(),
            password: "pass".to_string(),
            enabled: false,
            source: "local".to_string(),
        };
        let json = serde_json::to_string(&user).unwrap();
        assert!(json.contains("\"username\":\"test\""));
        assert!(json.contains("\"enabled\":false"));

        let deserialized: UserInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.username, "test");
        assert!(!deserialized.enabled);
    }

    #[test]
    fn test_role_info_serialization() {
        let role = RoleInfo {
            role: "ROLE_ADMIN".to_string(),
            username: "admin".to_string(),
        };
        let json = serde_json::to_string(&role).unwrap();
        assert!(json.contains("\"role\":\"ROLE_ADMIN\""));

        let deserialized: RoleInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.role, "ROLE_ADMIN");
    }

    #[test]
    fn test_permission_info_serialization() {
        let perm = PermissionInfo {
            role: "developer".to_string(),
            resource: "public:*:config/*".to_string(),
            action: "r".to_string(),
        };
        let json = serde_json::to_string(&perm).unwrap();
        let deserialized: PermissionInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.role, "developer");
        assert_eq!(deserialized.resource, "public:*:config/*");
    }

    #[test]
    fn test_namespace_info_default() {
        let ns = NamespaceInfo::default();
        assert!(ns.namespace_id.is_empty());
        assert!(ns.namespace_name.is_empty());
        assert!(ns.namespace_desc.is_empty());
        assert_eq!(ns.config_count, 0);
        assert_eq!(ns.quota, 0);
    }

    #[test]
    fn test_namespace_info_serialization() {
        let ns = NamespaceInfo {
            namespace_id: "prod".to_string(),
            namespace_name: "Production".to_string(),
            namespace_desc: "Production environment".to_string(),
            config_count: 42i64,
            quota: 200,
        };
        let json = serde_json::to_string(&ns).unwrap();
        assert!(json.contains("\"namespaceId\":\"prod\""));
        assert!(json.contains("\"namespaceName\":\"Production\""));
        assert!(json.contains("\"configCount\":42"));
    }

    #[test]
    fn test_config_storage_data_default() {
        let config = ConfigStorageData::default();
        assert_eq!(config.id, 0);
        assert!(config.data_id.is_empty());
        assert!(config.content.is_empty());
        assert!(config.md5.is_empty());
    }

    #[test]
    fn test_config_storage_data_serialization() {
        let config = ConfigStorageData {
            id: 1,
            data_id: "app.yaml".to_string(),
            group: "DEFAULT_GROUP".to_string(),
            tenant: "public".to_string(),
            content: "key: value".to_string(),
            md5: "abc123".to_string(),
            ..Default::default()
        };
        let json = serde_json::to_string(&config).unwrap();
        let deserialized: ConfigStorageData = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.data_id, "app.yaml");
        assert_eq!(deserialized.content, "key: value");
    }

    #[test]
    fn test_build_formal_ext_info_uses_upstream_keys() {
        let ext = build_formal_ext_info(
            "json",
            "t1,t2",
            "ON",
            "alice",
            "my desc",
            "app",
            "v1-schema",
        );
        let value: serde_json::Value = serde_json::from_str(&ext).unwrap();
        assert_eq!(value["type"], "json");
        assert_eq!(value["config_tags"], "t1,t2");
        assert_eq!(value["effect"], "ON");
        assert_eq!(value["src_user"], "alice");
        assert_eq!(value["c_desc"], "my desc");
        assert_eq!(value["c_use"], "app");
        assert_eq!(value["c_schema"], "v1-schema");
        assert!(value.get("desc").is_none());
        assert!(value.get("use").is_none());
        assert!(value.get("schema").is_none());

        // Blank values are omitted like upstream StringUtils.isNotBlank checks.
        let empty = build_formal_ext_info("", "", "", "", "  ", "", "");
        assert_eq!(empty, "{}");
    }

    #[test]
    fn test_config_gray_storage_data_stable_id_is_deterministic() {
        let gray = ConfigGrayStorageData {
            data_id: "app.yml".into(),
            group: "DEFAULT_GROUP".into(),
            tenant: "public".into(),
            gray_name: "beta".into(),
            ..Default::default()
        };
        assert!(gray.stable_id() > 0);
        assert_eq!(gray.stable_id(), gray.clone().stable_id());
        let mut other = gray.clone();
        other.gray_name = "beta2".into();
        assert_ne!(gray.stable_id(), other.stable_id());
        other.id = 77;
        assert_eq!(other.stable_id(), 77);
    }

    #[test]
    fn test_config_history_storage_data_default() {
        let history = ConfigHistoryStorageData::default();
        assert_eq!(history.id, 0);
        assert!(history.op_type.is_empty());
    }

    #[test]
    fn test_capacity_info_default() {
        let cap = CapacityInfo::default();
        assert!(cap.id.is_none());
        assert!(cap.identifier.is_empty());
        assert_eq!(cap.quota, 0);
        assert_eq!(cap.usage, 0);
    }

    #[test]
    fn test_capacity_info_serialization() {
        let cap = CapacityInfo {
            id: Some(1),
            identifier: "public".to_string(),
            quota: 200,
            usage: 50,
            max_size: 102400,
            max_aggr_count: 10000,
            max_aggr_size: 2097152,
            max_history_count: 24,
        };
        let json = serde_json::to_string(&cap).unwrap();
        let deserialized: CapacityInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.quota, 200);
        assert_eq!(deserialized.usage, 50);
    }

    #[test]
    fn test_config_gray_storage_data_default() {
        let gray = ConfigGrayStorageData::default();
        assert!(gray.data_id.is_empty());
        assert!(gray.gray_name.is_empty());
        assert!(gray.gray_rule.is_empty());
    }

    #[test]
    fn test_storage_mode_serialization() {
        let mode = StorageMode::ExternalDb;
        let json = serde_json::to_string(&mode).unwrap();
        let deserialized: StorageMode = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized, StorageMode::ExternalDb);
    }

    #[test]
    fn test_storage_mode_all_variants_roundtrip() {
        for mode in [
            StorageMode::ExternalDb,
            StorageMode::StandaloneEmbedded,
            StorageMode::DistributedEmbedded,
        ] {
            let s = mode.to_string();
            let parsed: StorageMode = s.parse().unwrap();
            assert_eq!(parsed, mode);
        }
    }
}
