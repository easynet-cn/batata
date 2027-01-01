//! AgentSpec model types — aligned with Nacos 3.x AgentSpec API
//!
//! AgentSpecs are stored in ai_resource / ai_resource_version tables with type = "agentspec".
//! Follows the same lifecycle as Skills (draft → reviewing → online/offline).
//! Main file: manifest.json (vs Skills' SKILL.md).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// AI resource type constant for agentspecs
pub const AGENTSPEC_TYPE: &str = "agentspec";

/// Default namespace
pub const AGENTSPEC_DEFAULT_NAMESPACE: &str = "public";

/// Default source
pub const AGENTSPEC_DEFAULT_FROM: &str = "local";

/// Default initial version
pub const AGENTSPEC_DEFAULT_VERSION: &str = "0.0.1";

/// Max upload ZIP size (50 MB — larger than Skills' 10MB)
pub const MAX_UPLOAD_ZIP_BYTES: u64 = 50 * 1024 * 1024;

/// Main file name in ZIP
pub const AGENTSPEC_MAIN_FILE: &str = "manifest.json";

/// Binary file extensions encoded as Base64 by upstream `ResourceContentEncoder`.
pub const AGENTSPEC_BINARY_EXTENSIONS: &[&str] = &[
    "ttf", "otf", "woff", "woff2", "eot", "png", "jpg", "jpeg", "gif", "webp", "ico", "cur", "pdf",
    "bin",
];

/// Encode a ZIP resource body, mirroring upstream `ResourceContentEncoder`.
pub fn encode_agent_spec_resource_content(
    bytes: &[u8],
    resource_name: &str,
) -> (String, HashMap<String, serde_json::Value>) {
    let ext = resource_name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_lowercase();
    if AGENTSPEC_BINARY_EXTENSIONS.contains(&ext.as_str()) {
        use base64::Engine;
        let mut metadata = HashMap::new();
        metadata.insert("encoding".to_string(), serde_json::json!("base64"));
        (
            base64::engine::general_purpose::STANDARD.encode(bytes),
            metadata,
        )
    } else {
        (String::from_utf8_lossy(bytes).to_string(), HashMap::new())
    }
}

/// Mirror upstream `AgentSpecUtils.generateResourceId(type, name)`: the wire
/// resource-map key replaces the final `.ext` separator with `__` and prefixes
/// `{type}_` (with `/` in type replaced by `.`).
pub fn generate_agent_spec_resource_id(resource_type: &str, name: &str) -> String {
    if name.trim().is_empty() {
        return String::new();
    }
    let processed_name = match name.rfind('.') {
        Some(dot) if dot > 0 && name[dot + 1..].chars().all(|c| c.is_ascii_alphanumeric()) => {
            format!("{}__{}", &name[..dot], &name[dot + 1..])
        }
        _ => name.to_string(),
    };
    if !resource_type.trim().is_empty() {
        format!(
            "{}_{}",
            resource_type.trim().replace('/', "."),
            processed_name
        )
    } else {
        processed_name
    }
}

// Re-use version/status/scope constants from skill module
pub use super::skill::{
    RESOURCE_STATUS_DISABLE, RESOURCE_STATUS_ENABLE, SCOPE_PRIVATE, SCOPE_PUBLIC,
    VERSION_STATUS_DRAFT, VERSION_STATUS_OFFLINE, VERSION_STATUS_ONLINE, VERSION_STATUS_REVIEWING,
};

// Re-use version utilities from skill module
pub use super::skill::{compare_versions, next_patch_version, parse_semver};

// ============================================================================
// Domain models
// ============================================================================

/// Full AgentSpec content (for editing/viewing a specific version)
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSpec {
    #[serde(default)]
    /// The `namespace_id` field.
    pub namespace_id: String,
    #[serde(default)]
    /// The `name` field.
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `description` field.
    pub description: Option<String>,
    /// manifest.json content
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// The `biz_tags` field (upstream Jackson emits null when unset).
    pub biz_tags: Option<String>,
    /// Resources: key = upstream `AgentSpecUtils.generateResourceId(type, name)`.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub resource: HashMap<String, AgentSpecResource>,
}

/// A resource within an agentspec.
///
/// Upstream `AgentSpecResource` is a Jackson bean with a computed
/// `getResourceIdentifier()` getter, so `resourceIdentifier` is emitted on the
/// wire alongside `name`, `type`, `content`, and `metadata`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSpecResource {
    /// The `name` field.
    pub name: String,
    #[serde(rename = "type")]
    /// The `resource_type` field.
    pub resource_type: String,
    /// The `content` field.
    pub content: Option<String>,
    #[serde(default)]
    /// The `metadata` field.
    pub metadata: HashMap<String, serde_json::Value>,
}

impl serde::Serialize for AgentSpecResource {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire<'a> {
            name: &'a str,
            #[serde(rename = "type")]
            resource_type: &'a str,
            content: &'a Option<String>,
            metadata: &'a HashMap<String, serde_json::Value>,
            resource_identifier: String,
        }
        Wire {
            name: &self.name,
            resource_type: &self.resource_type,
            content: &self.content,
            metadata: &self.metadata,
            resource_identifier: self.resource_identifier(),
        }
        .serialize(serializer)
    }
}

impl AgentSpecResource {
    /// Upstream `AgentSpecResource.getResourceIdentifier()`.
    pub fn resource_identifier(&self) -> String {
        if self.resource_type.trim().is_empty() {
            self.name.clone()
        } else {
            format!("{}::{}", self.resource_type, self.name)
        }
    }

    /// Upstream `AgentSpecUtils.generateResourceId(type, name)`: the key used
    /// for entries in `AgentSpec.resource`.
    pub fn resource_map_key(&self) -> String {
        generate_agent_spec_resource_id(&self.resource_type, &self.name)
    }
}

#[cfg(test)]
mod agentspec_resource_tests {
    use super::*;

    #[test]
    fn resource_map_key_matches_upstream_generator() {
        let r = AgentSpecResource {
            name: "AGENTS.md".to_string(),
            resource_type: "config".to_string(),
            ..Default::default()
        };
        assert_eq!(r.resource_map_key(), "config_AGENTS__md");
        assert_eq!(r.resource_identifier(), "config::AGENTS.md");
    }

    #[test]
    fn resource_serialization_emits_resource_identifier() {
        let r = AgentSpecResource {
            name: "jobs.json".to_string(),
            resource_type: "crons".to_string(),
            content: Some("[]".to_string()),
            metadata: HashMap::new(),
        };
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["resourceIdentifier"], "crons::jobs.json");
        assert_eq!(v["type"], "crons");
    }
}

fn default_writable() -> bool {
    true
}

/// AgentSpec metadata with governance info + version summaries (admin detail view).
///
/// Upstream Java DTOs (`AgentSpecMeta` / `AgentSpecSummary`) serialize every
/// declared field, emitting `null` for unset optional values.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSpecMeta {
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `name` field.
    pub name: String,
    /// The `description` field.
    pub description: Option<String>,
    /// The `update_time` field.
    pub update_time: Option<i64>,
    #[serde(default)]
    /// The `enable` field.
    pub enable: bool,
    /// The `biz_tags` field.
    pub biz_tags: Option<String>,
    /// The `from` field.
    pub from: Option<String>,
    /// The `scope` field.
    pub scope: Option<String>,
    /// The `labels` field.
    pub labels: HashMap<String, String>,
    /// The `editing_version` field.
    pub editing_version: Option<String>,
    /// The `reviewing_version` field.
    pub reviewing_version: Option<String>,
    /// The `online_cnt` field.
    pub online_cnt: i64,
    /// The `download_count` field.
    pub download_count: i64,
    /// The `owner` field (upstream `AgentSpecSummary.owner`).
    #[serde(default)]
    pub owner: String,
    /// The `writable` field derived from visibility.
    #[serde(default = "default_writable")]
    pub writable: bool,
    #[serde(default)]
    /// The `versions` field.
    pub versions: Vec<AgentSpecVersionSummary>,
}

/// AgentSpec summary for list views
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSpecSummary {
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `name` field.
    pub name: String,
    /// The `description` field.
    pub description: Option<String>,
    /// The `update_time` field.
    pub update_time: Option<i64>,
    #[serde(default)]
    /// The `enable` field.
    pub enable: bool,
    /// The `biz_tags` field.
    pub biz_tags: Option<String>,
    /// The `from` field.
    pub from: Option<String>,
    /// The `scope` field.
    pub scope: Option<String>,
    /// The `labels` field.
    pub labels: HashMap<String, String>,
    /// The `editing_version` field.
    pub editing_version: Option<String>,
    /// The `reviewing_version` field.
    pub reviewing_version: Option<String>,
    /// The `online_cnt` field.
    pub online_cnt: i64,
    /// The `download_count` field.
    pub download_count: i64,
    /// The `owner` field.
    #[serde(default)]
    pub owner: String,
    /// The `writable` field derived from visibility.
    #[serde(default = "default_writable")]
    pub writable: bool,
}

/// Version summary
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSpecVersionSummary {
    /// The `version` field.
    pub version: String,
    /// The `status` field.
    pub status: String,
    /// The `author` field.
    pub author: Option<String>,
    /// The `description` field.
    pub description: Option<String>,
    /// The `create_time` field.
    pub create_time: Option<i64>,
    /// The `update_time` field.
    pub update_time: Option<i64>,
    /// The `publish_pipeline_info` field.
    pub publish_pipeline_info: Option<String>,
    /// The `download_count` field.
    pub download_count: i64,
}

/// Internal JSON stored in ai_resource.version_info (same structure as Skills)
pub use super::skill::SkillVersionInfo as AgentSpecVersionInfo;

/// AgentSpec basic info (for client search results)
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSpecBasicInfo {
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `name` field.
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `description` field.
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `update_time` field.
    pub update_time: Option<i64>,
}

// ============================================================================
// Storage model (JSON in ai_resource_version.storage)
// ============================================================================

/// Storage info for an agentspec version
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSpecStorage {
    #[serde(default)]
    /// The `files` field.
    pub files: Vec<AgentSpecStorageFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `storage_key` field.
    pub storage_key: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `AgentSpecStorageFile` struct.
pub struct AgentSpecStorageFile {
    /// The `name` field.
    pub name: String,
    #[serde(rename = "type")]
    /// The `file_type` field.
    pub file_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `content` field.
    pub content: Option<String>,
}

// ============================================================================
// Request forms
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `AgentSpecForm` struct.
pub struct AgentSpecForm {
    #[serde(default)]
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `agent_spec_name` field.
    pub agent_spec_name: Option<String>,
    /// The `version` field.
    pub version: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `AgentSpecListForm` struct.
pub struct AgentSpecListForm {
    #[serde(default)]
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `agent_spec_name` field.
    pub agent_spec_name: Option<String>,
    /// The `search` field.
    pub search: Option<String>,
    #[serde(default = "default_page_no")]
    /// The `page_no` field.
    pub page_no: u64,
    #[serde(default = "default_page_size")]
    /// The `page_size` field.
    pub page_size: u64,
}

/// Draft create form (POST body)
///
/// `agentSpecName` may be optional when creating new (can be in agentSpecCard JSON).
/// Required when `basedOnVersion` is set (forking).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSpecDraftCreateForm {
    #[serde(default)]
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `agent_spec_name` field.
    pub agent_spec_name: Option<String>,
    /// The `based_on_version` field.
    pub based_on_version: Option<String>,
    /// The `target_version` field.
    pub target_version: Option<String>,
    /// The `agent_spec_card` field.
    pub agent_spec_card: Option<String>,
}

/// AgentSpec update form (PUT body)
///
/// Aligned with Nacos AgentSpecUpdateForm (extends AgentSpecDetailForm):
/// - `agentSpecName` is optional — can be resolved from `agentSpecCard` JSON content.
/// - `agentSpecCard` is required.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSpecUpdateForm {
    #[serde(default)]
    /// The `namespace_id` field.
    pub namespace_id: String,
    #[serde(default)]
    /// The `agent_spec_name` field.
    pub agent_spec_name: Option<String>,
    /// The `version` field.
    pub version: Option<String>,
    /// The `agent_spec_card` field.
    pub agent_spec_card: Option<String>,
    #[serde(default)]
    /// The `set_as_latest` field.
    pub set_as_latest: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `AgentSpecSubmitForm` struct.
pub struct AgentSpecSubmitForm {
    #[serde(default)]
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `agent_spec_name` field.
    pub agent_spec_name: String,
    /// The `version` field.
    pub version: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `AgentSpecPublishForm` struct.
pub struct AgentSpecPublishForm {
    #[serde(default)]
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `agent_spec_name` field.
    pub agent_spec_name: String,
    /// The `version` field.
    pub version: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `AgentSpecLabelsUpdateForm` struct.
pub struct AgentSpecLabelsUpdateForm {
    #[serde(default)]
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `agent_spec_name` field.
    pub agent_spec_name: String,
    /// The `labels` field.
    pub labels: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `AgentSpecBizTagsUpdateForm` struct.
pub struct AgentSpecBizTagsUpdateForm {
    #[serde(default)]
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `agent_spec_name` field.
    pub agent_spec_name: String,
    /// The `biz_tags` field.
    pub biz_tags: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `AgentSpecOnlineForm` struct.
pub struct AgentSpecOnlineForm {
    #[serde(default)]
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `agent_spec_name` field.
    pub agent_spec_name: String,
    /// The `scope` field.
    pub scope: Option<String>,
    /// The `version` field.
    pub version: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `AgentSpecScopeForm` struct.
pub struct AgentSpecScopeForm {
    #[serde(default)]
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `agent_spec_name` field.
    pub agent_spec_name: String,
    /// The `scope` field.
    pub scope: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `AgentSpecQueryForm` struct.
pub struct AgentSpecQueryForm {
    #[serde(default)]
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `name` field.
    pub name: String,
    /// The `version` field.
    pub version: Option<String>,
    /// The `label` field.
    pub label: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `AgentSpecSearchForm` struct.
pub struct AgentSpecSearchForm {
    #[serde(default)]
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `keyword` field.
    pub keyword: Option<String>,
    #[serde(default = "default_page_no")]
    /// The `page_no` field.
    pub page_no: u64,
    #[serde(default = "default_page_size")]
    /// The `page_size` field.
    pub page_size: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `AgentSpecUploadQuery` struct.
pub struct AgentSpecUploadQuery {
    #[serde(default)]
    /// The `namespace_id` field.
    pub namespace_id: String,
    #[serde(default)]
    /// The `overwrite` field.
    pub overwrite: bool,
}

fn default_page_no() -> u64 {
    1
}
fn default_page_size() -> u64 {
    10
}
