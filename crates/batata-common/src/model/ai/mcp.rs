//! MCP (Model Content Protocol) Server Models

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::{
    HealthStatus, VersionDetail, default_namespace, default_page, default_page_size, default_true,
    default_version,
};

// =============================================================================
// MCP (Model Content Protocol) Server Models
// =============================================================================

/// MCP Server registration request
///
/// Aligned with Nacos McpServerBasicInfo: all fields are nullable in Java (no required fields).
/// The name may be filled from the form-level `mcpName` parameter when not present in
/// the serverSpecification JSON.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerRegistration {
    /// Server name (unique identifier) -- may be empty, filled from form mcpName
    #[serde(default)]
    pub name: String,

    /// Server display name
    #[serde(default)]
    pub display_name: String,

    /// Server description
    #[serde(default)]
    pub description: String,

    /// Namespace for the server
    #[serde(default = "default_namespace")]
    pub namespace: String,

    /// Server version
    #[serde(default = "default_version")]
    pub version: String,

    /// Server endpoint URL (may be empty for stdio/local servers)
    #[serde(default)]
    pub endpoint: String,

    /// Server type (e.g., "stdio", "http", "sse")
    #[serde(default = "default_server_type")]
    pub server_type: McpServerType,

    /// Transport type
    #[serde(default)]
    pub transport: McpTransport,

    /// Server capabilities
    #[serde(default)]
    pub capabilities: McpCapabilities,

    /// Tools provided by the server
    #[serde(default)]
    pub tools: Vec<McpTool>,

    /// Resources provided by the server
    #[serde(default)]
    pub resources: Vec<McpResource>,

    /// Prompts provided by the server
    #[serde(default)]
    pub prompts: Vec<McpPrompt>,

    /// Server metadata
    #[serde(default)]
    pub metadata: HashMap<String, String>,

    /// Tags for categorization
    #[serde(default)]
    pub tags: Vec<String>,

    /// Whether to auto-fetch tools from the server
    #[serde(default)]
    pub auto_fetch_tools: bool,

    /// Health check configuration
    #[serde(default)]
    pub health_check: Option<HealthCheck>,

    /// Upstream `McpToolSpecification.securitySchemes` (forwarded verbatim).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_schemes: Option<Vec<serde_json::Value>>,

    /// Upstream `McpToolSpecification.toolsMeta` (forwarded verbatim).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_meta: Option<HashMap<String, serde_json::Value>>,

    /// Upstream `McpToolSpecification.extensions` (forwarded verbatim).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<HashMap<String, serde_json::Value>>,
}

fn default_server_type() -> McpServerType {
    McpServerType::Http
}

/// MCP Server type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpServerType {
    /// Standard I/O server (command line)
    Stdio,
    /// HTTP server
    #[default]
    Http,
    /// Server-Sent Events
    Sse,
    /// WebSocket server
    WebSocket,
}

impl McpServerType {
    /// Batata's coarse server type normalized to the upstream `frontProtocol`
    /// wire values. HTTP is the streamable MCP transport, matching the
    /// registry adaptor's `mcp-streamable` constant.
    pub fn as_front_protocol(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http | Self::WebSocket => "mcp-streamable",
            Self::Sse => "mcp-sse",
        }
    }

    /// Raw protocol value used when an older stored server has no explicit
    /// `frontProtocol`. Upstream falls back to `protocol`; only the canonical
    /// front values produce official registry remotes.
    pub fn as_protocol(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
            Self::Sse => "sse",
            Self::WebSocket => "websocket",
        }
    }
}

/// MCP Transport configuration
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTransport {
    /// Transport type (e.g., "stdio", "http", "sse")
    #[serde(default)]
    pub transport_type: String,

    /// Command for stdio transport
    pub command: Option<String>,

    /// Arguments for stdio transport
    #[serde(default)]
    pub args: Vec<String>,

    /// Environment variables for stdio transport
    #[serde(default)]
    pub env: HashMap<String, String>,

    /// HTTP URL for HTTP transport
    pub url: Option<String>,

    /// HTTP headers
    #[serde(default)]
    pub headers: HashMap<String, String>,

    /// Timeout in milliseconds
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
}

fn default_timeout() -> u64 {
    30000
}

/// MCP Server capabilities
/// MCP Server capability enum -- aligned with Nacos McpCapability.
/// Marks what the MCP server supports (tools, prompts, resources).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum McpCapability {
    /// The `Tool` variant.
    Tool,
    /// The `Prompt` variant.
    Prompt,
    /// The `Resource` variant.
    Resource,
}

/// Legacy McpCapabilities struct -- kept as type alias for backward compatibility.
/// New code should use `Vec<McpCapability>` directly.
pub type McpCapabilities = Vec<McpCapability>;

/// MCP Tool definition
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTool {
    /// Tool name
    pub name: String,

    /// Tool description
    #[serde(default)]
    pub description: String,

    /// Input schema (JSON Schema)
    #[serde(default)]
    pub input_schema: serde_json::Value,
}

/// MCP Resource definition
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpResource {
    /// Resource URI
    pub uri: String,

    /// Resource name
    pub name: String,

    /// Resource description
    #[serde(default)]
    pub description: String,

    /// MIME type
    #[serde(default)]
    pub mime_type: String,
}

/// MCP Prompt definition
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpPrompt {
    /// Prompt name
    pub name: String,

    /// Prompt description
    #[serde(default)]
    pub description: String,

    /// Prompt arguments
    #[serde(default)]
    pub arguments: Vec<McpPromptArgument>,
}

/// MCP Prompt argument
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpPromptArgument {
    /// Argument name
    pub name: String,

    /// Argument description
    #[serde(default)]
    pub description: String,

    /// Whether the argument is required
    #[serde(default)]
    pub required: bool,
}

/// Health check configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCheck {
    /// Health check type
    pub check_type: HealthCheckType,

    /// Health check interval in seconds
    #[serde(default = "default_health_interval")]
    pub interval_seconds: u64,

    /// Health check timeout in seconds
    #[serde(default = "default_health_timeout")]
    pub timeout_seconds: u64,

    /// Health check path (for HTTP)
    #[serde(default)]
    pub path: String,
}

fn default_health_interval() -> u64 {
    30
}

fn default_health_timeout() -> u64 {
    5
}

/// Health check type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HealthCheckType {
    /// No health check
    #[default]
    None,
    /// TCP connection check
    Tcp,
    /// HTTP health check
    Http,
    /// MCP ping check
    Mcp,
}

/// Registered MCP Server
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServer {
    /// Server ID (auto-generated)
    pub id: String,

    /// Server name
    pub name: String,

    /// Server display name
    pub display_name: String,

    /// Server description
    pub description: String,

    /// Namespace
    pub namespace: String,

    /// Server version
    pub version: String,

    /// Lifecycle status reported by upstream (`active` / `deprecated` / `deleted`).
    #[serde(default)]
    pub status: Option<String>,

    /// Front protocol advertised by the registry adaptor.
    #[serde(default)]
    pub front_protocol: Option<String>,

    /// Server endpoint URL
    pub endpoint: String,

    /// Server type
    pub server_type: McpServerType,

    /// Transport configuration
    pub transport: McpTransport,

    /// Server capabilities
    pub capabilities: McpCapabilities,

    /// Tools provided by the server
    pub tools: Vec<McpTool>,

    /// Resources provided by the server
    pub resources: Vec<McpResource>,

    /// Prompts provided by the server
    pub prompts: Vec<McpPrompt>,

    /// Server metadata
    pub metadata: HashMap<String, String>,

    /// Tags for categorization
    pub tags: Vec<String>,

    /// Health status
    pub health_status: HealthStatus,

    /// Registration timestamp (milliseconds)
    pub registered_at: i64,

    /// Last health check timestamp (milliseconds)
    pub last_health_check: Option<i64>,

    /// Last updated timestamp (milliseconds)
    pub updated_at: i64,
}

/// MCP Server query parameters
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerQuery {
    /// Filter by namespace
    pub namespace: Option<String>,

    /// Filter by name pattern (supports wildcards)
    pub name_pattern: Option<String>,

    /// Filter by tags (any match)
    pub tags: Option<Vec<String>>,

    /// Filter by server type
    pub server_type: Option<McpServerType>,

    /// Filter by health status
    pub health_status: Option<HealthStatus>,

    /// Filter by capability
    pub has_tools: Option<bool>,

    /// Filter by capability
    pub has_resources: Option<bool>,

    /// Filter by capability
    pub has_prompts: Option<bool>,

    /// Page number (1-indexed)
    #[serde(default = "default_page")]
    pub page: u32,

    /// Page size
    #[serde(default = "default_page_size")]
    pub page_size: u32,
}

impl Default for McpServerQuery {
    fn default() -> Self {
        Self {
            namespace: None,
            name_pattern: None,
            tags: None,
            server_type: None,
            health_status: None,
            has_tools: None,
            has_resources: None,
            has_prompts: None,
            page: default_page(),
            page_size: default_page_size(),
        }
    }
}

/// MCP Server basic info -- lightweight summary for list responses.
/// Aligned with Nacos `McpServerBasicInfo` Java class.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerBasicInfo {
    #[serde(default)]
    /// The `namespace_id` field.
    pub namespace_id: String,
    #[serde(default)]
    /// The `id` field.
    pub id: String,
    #[serde(default)]
    /// The `name` field.
    pub name: String,
    #[serde(default)]
    /// The `protocol` field.
    pub protocol: String,
    #[serde(default)]
    /// The `description` field.
    pub description: String,
    #[serde(default)]
    /// The `version` field.
    pub version: String,
    #[serde(default)]
    /// The `enabled` field.
    pub enabled: bool,
    #[serde(default = "default_mcp_status")]
    /// The `status` field.
    pub status: String,
    #[serde(default)]
    /// The `capabilities` field.
    pub capabilities: McpCapabilities,
}

fn default_mcp_status() -> String {
    "ACTIVE".to_string()
}

/// Nacos-compatible MCP detail query params
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpDetailQuery {
    /// Namespace ID (defaults to "public")
    pub namespace_id: Option<String>,
    /// MCP server ID
    pub mcp_id: Option<String>,
    /// MCP server name
    pub mcp_name: Option<String>,
    /// Version
    pub version: Option<String>,
}

/// Query params for listing the versions of one MCP server
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpVersionsQuery {
    /// Namespace ID (defaults to "public")
    pub namespace_id: Option<String>,
    /// MCP server name
    pub mcp_name: Option<String>,
    /// Filter by version status: `draft`, `reviewing`, `reviewed`, `online`
    /// or `offline`.
    ///
    /// Upstream validates this against its five statuses and lower-cases it;
    /// anything else is a client error rather than an empty page.
    pub status: Option<String>,
    /// Page number (1-based, defaults to 1)
    pub page_no: Option<u64>,
    /// Page size (defaults to 20)
    pub page_size: Option<u64>,
}

/// Query params for creating a draft version
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpDraftCreateQuery {
    /// Namespace ID (defaults to "public")
    pub namespace_id: Option<String>,
    /// Overwrite the draft if one already exists
    pub overwrite: Option<bool>,
}

/// Request body for replacing the version labels
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct McpLabelsRequest {
    /// Label name -> version
    pub labels: std::collections::HashMap<String, String>,
}

/// Query params for enabling or disabling a server
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpStatusQuery {
    /// Namespace ID (defaults to "public")
    pub namespace_id: Option<String>,
    /// MCP server name
    pub mcp_name: Option<String>,
    /// Upstream's `McpServerStatusForm.enabled`, and the parameter the
    /// maintainer client actually sends.
    pub enabled: Option<bool>,
    /// The console's spelling, `enable` or `disable`.
    pub status: Option<String>,
}

/// Query params for keyword search over the MCP search index
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSearchQuery {
    /// Namespace ID (defaults to "public")
    pub namespace_id: Option<String>,
    /// Free-text query
    pub query: Option<String>,
    /// Page number (1-based, defaults to 1)
    pub page_no: Option<u64>,
    /// Page size (defaults to 20, capped at 100 like upstream)
    pub page_size: Option<u64>,
}

/// Query params for changing the visibility scope
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpScopeQuery {
    /// Namespace ID (defaults to "public")
    pub namespace_id: Option<String>,
    /// MCP server name
    pub mcp_name: Option<String>,
    /// `PUBLIC` or `PRIVATE`
    pub scope: Option<String>,
}

/// Nacos-compatible MCP list query params
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpListQuery {
    /// Namespace ID
    pub namespace_id: Option<String>,
    /// MCP server name
    pub mcp_name: Option<String>,
    /// Search type: "accurate" or "blur"
    pub search: Option<String>,
    /// Page number (1-indexed)
    pub page_no: Option<u32>,
    /// Page size
    pub page_size: Option<u32>,
}

/// Nacos-compatible MCP delete query params
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpDeleteQuery {
    /// Namespace ID
    pub namespace_id: Option<String>,
    /// MCP server ID
    pub mcp_id: Option<String>,
    /// MCP server name
    pub mcp_name: Option<String>,
    /// Version
    pub version: Option<String>,
}

/// Import tools from MCP query params
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportToolsQuery {
    /// Transport type (e.g., "sse", "http")
    pub transport_type: String,
    /// Base URL
    pub base_url: String,
    /// Endpoint path
    pub endpoint: String,
    /// Authentication token
    pub auth_token: Option<String>,
}

/// MCP import validate request
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpImportValidateRequest {
    /// Content to validate (JSON string)
    pub content: String,
    /// Namespace the servers would be imported into (defaults to `public`)
    pub namespace_id: Option<String>,
}

/// MCP import validate response
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpImportValidateResponse {
    /// Whether the content is valid
    pub valid: bool,
    /// Validation error message
    #[serde(default)]
    pub message: String,
    /// Number of servers found in the import
    pub server_count: u32,
    /// Valid servers count
    #[serde(default)]
    pub valid_count: u32,
    /// Invalid servers count
    #[serde(default)]
    pub invalid_count: u32,
    /// Duplicate servers count
    #[serde(default)]
    pub duplicate_count: u32,
    /// Per-server verdicts
    #[serde(default)]
    pub servers: Vec<McpServerValidationItem>,
}

impl From<McpServerImportValidationResult> for McpImportValidateResponse {
    fn from(result: McpServerImportValidationResult) -> Self {
        Self {
            valid: result.valid,
            message: result.errors.join("; "),
            server_count: result.total_count,
            valid_count: result.valid_count,
            invalid_count: result.invalid_count,
            duplicate_count: result.duplicate_count,
            servers: result.servers,
        }
    }
}

/// Validation statuses for an MCP import item
pub mod validation_status {
    /// The server passed every check.
    pub const VALID: &str = "valid";
    /// The server failed at least one check.
    pub const INVALID: &str = "invalid";
    /// The server duplicates another one in the batch or already exists.
    pub const DUPLICATE: &str = "duplicate";
}

/// Protocols accepted for an MCP server, mirroring `AiConstants.Mcp`
/// (`McpServerValidationService.isValidProtocol`).
pub const VALID_MCP_PROTOCOLS: [&str; 5] = ["stdio", "sse", "streamable", "http", "dubbo"];

/// One server parsed out of an import payload.
///
/// Mirrors the fields `McpServerValidationService` reads from
/// `McpServerBasicInfo` / `McpServerDetailInfo`. Everything is optional so a
/// malformed payload produces validation errors rather than a parse failure.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerImportItem {
    /// Server name.
    pub name: Option<String>,
    /// Server ID, when the payload carries one.
    pub id: Option<String>,
    /// Protocol, one of [`VALID_MCP_PROTOCOLS`].
    pub protocol: Option<String>,
    /// Description.
    pub description: Option<String>,
    /// Version, when it is carried outside `versionDetail`.
    pub version: Option<String>,
    /// Version detail holding the version.
    pub version_detail: Option<McpImportVersionDetail>,
    /// `localServerConfig`; required for the `stdio` protocol.
    pub local_server_config: Option<serde_json::Value>,
    /// Packages; an alternative to `localServerConfig` for `stdio`.
    pub packages: Option<Vec<serde_json::Value>>,
    /// `remoteServerConfig`; required for every non-`stdio` protocol.
    pub remote_server_config: Option<serde_json::Value>,
    /// Tool specification, validated when present.
    pub tool_spec: Option<McpImportToolSpec>,
}

impl McpServerImportItem {
    /// The version of this server, preferring `versionDetail.version`.
    pub fn version(&self) -> &str {
        self.version_detail
            .as_ref()
            .and_then(|d| d.version.as_deref())
            .or(self.version.as_deref())
            .unwrap_or_default()
    }
}

/// The `versionDetail` object of an import payload.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpImportVersionDetail {
    /// Version string.
    pub version: Option<String>,
}

/// The `toolSpec` object of an import payload.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpImportToolSpec {
    /// Declared tools.
    pub tools: Option<Vec<serde_json::Value>>,
}

/// The validation verdict for one server in an import batch.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerValidationItem {
    /// Server name.
    pub server_name: Option<String>,
    /// Server ID.
    pub server_id: Option<String>,
    /// One of the `validation_status::*` constants.
    pub status: String,
    /// Per-server validation errors.
    #[serde(default)]
    pub errors: Vec<String>,
    /// Whether this server already exists in the namespace.
    #[serde(default)]
    pub exists: bool,
    /// Whether the item is selected for import.
    #[serde(default = "default_selected")]
    pub selected: bool,
}

fn default_selected() -> bool {
    true
}

/// Result statuses for one imported server, mirroring
/// `McpImportResultStatusEnum`.
pub mod import_result_status {
    /// The server was created or updated.
    pub const SUCCESS: &str = "success";
    /// The import threw; `errorMessage` carries the reason.
    pub const FAILED: &str = "failed";
    /// The server already existed and overwrite was not requested.
    pub const SKIPPED: &str = "skipped";
}

/// Why an item was skipped, mirroring upstream's `conflictType`.
pub const CONFLICT_EXISTING: &str = "existing";

/// The outcome of importing a single server.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerImportResult {
    /// Server name.
    pub server_name: Option<String>,
    /// Server ID.
    pub server_id: Option<String>,
    /// One of the `import_result_status::*` constants.
    pub status: String,
    /// Set to [`CONFLICT_EXISTING`] when an existing server was skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict_type: Option<String>,
    /// Populated when the import failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

/// The outcome of importing one batch.
///
/// Mirrors upstream `McpServerImportResponse`: `success` is
/// `failedCount == 0`, so skips do not fail the batch.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerImportResponse {
    /// Whether every importable item succeeded (skips do not count).
    pub success: bool,
    /// Items attempted.
    pub total_count: u32,
    /// Imported successfully.
    pub success_count: u32,
    /// Failed to import.
    pub failed_count: u32,
    /// Skipped because they already exist.
    pub skipped_count: u32,
    /// Batch-level error, used when the whole import is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// Per-server outcomes.
    #[serde(default)]
    pub results: Vec<McpServerImportResult>,
}

impl McpServerImportResponse {
    /// A batch-level refusal: nothing was attempted.
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            success: false,
            total_count: 0,
            success_count: 0,
            failed_count: 0,
            skipped_count: 0,
            error_message: Some(message.into()),
            results: Vec::new(),
        }
    }
}

/// The result of validating one import batch.
///
/// Mirrors upstream `McpServerImportValidationResult`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerImportValidationResult {
    /// Whether the batch is valid. Upstream sets this to
    /// `invalidCount == 0`; duplicates are counted separately and do **not**
    /// make the batch invalid.
    pub valid: bool,
    /// Parsed servers count.
    pub total_count: u32,
    /// Valid servers count.
    pub valid_count: u32,
    /// Invalid servers count.
    pub invalid_count: u32,
    /// Duplicate servers count.
    pub duplicate_count: u32,
    /// Per-server verdicts.
    #[serde(default)]
    pub servers: Vec<McpServerValidationItem>,
    /// Batch-level errors.
    #[serde(default)]
    pub errors: Vec<String>,
}

/// MCP import execute request
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpImportExecuteRequest {
    /// Content to import (JSON string)
    pub content: String,
    /// Namespace to import into
    #[serde(default = "default_namespace")]
    pub namespace: String,
    /// Whether to overwrite existing servers
    #[serde(default)]
    pub overwrite: bool,
    /// Import the usable entries even when the batch as a whole is invalid
    #[serde(default)]
    pub skip_invalid: bool,
    /// Limit the import to these server ids; empty means every usable entry
    #[serde(default)]
    pub selected_servers: Vec<String>,
}

/// MCP-specific fields kept in `ai_resource.ext`.
/// Aligned with Nacos `com.alibaba.nacos.ai.model.mcp.McpResourceExt`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpResourceExt {
    /// Storage schema version of this extension payload.
    #[serde(default)]
    pub schema_version: Option<i32>,

    /// Stable MCP server id assigned at registration.
    #[serde(default)]
    pub mcp_id: String,
}

/// MCP Server config (claude_desktop_config.json format)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerConfig {
    /// Command to run
    pub command: Option<String>,

    /// Arguments
    #[serde(default)]
    pub args: Vec<String>,

    /// Environment variables
    #[serde(default)]
    pub env: HashMap<String, String>,

    /// URL for HTTP transport
    pub url: Option<String>,
}

// =============================================================================
// Config-Backed Storage Models (Nacos 3.x aligned) - MCP
// =============================================================================

/// MCP server version index (stored in config group `mcp-server-versions`)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerVersionInfo {
    /// Server ID (UUID)
    pub id: String,

    /// Server name (unique within namespace)
    pub name: String,

    /// Protocol type (e.g., "mcp")
    #[serde(default = "default_mcp_protocol")]
    pub protocol: String,

    /// Server description
    #[serde(default)]
    pub description: String,

    /// Server capabilities summary
    #[serde(default)]
    pub capabilities: McpCapabilities,

    /// Latest published version string
    #[serde(default)]
    pub latest_published_version: String,

    /// All known version details
    #[serde(default)]
    pub version_details: Vec<VersionDetail>,
}

fn default_mcp_protocol() -> String {
    "mcp".to_string()
}

/// MCP server per-version spec (stored in config group `mcp-server`)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerStorageInfo {
    /// Server ID
    pub id: String,

    /// Server name
    pub name: String,

    /// Protocol type
    #[serde(default = "default_mcp_protocol")]
    pub protocol: String,

    /// Whether this version is enabled
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Remote server configuration
    #[serde(default)]
    pub remote_server_config: Option<RemoteServerConfig>,

    /// Reference to the tools data ID
    #[serde(default)]
    pub tools_description_ref: String,

    /// Version detail for this specific version
    #[serde(default)]
    pub version_detail: Option<VersionDetail>,

    /// Full server registration data (Batata extension)
    #[serde(default)]
    pub server_data: Option<McpServerRegistration>,
}

/// Encrypted payload carrier. Aligned with Nacos `EncryptObject`.
///
/// When a specification's `specification_type` indicates encryption, the server
/// persists this object as-is and skips parsing the plaintext fields.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EncryptObject {
    /// Ciphertext or encoded payload.
    #[serde(default)]
    pub data: String,

    /// Additional encryption metadata, e.g. alg, iv, keyId, version.
    #[serde(default)]
    pub encrypt_info: HashMap<String, String>,
}

/// MCP tool specification. Aligned with Nacos `McpToolSpecification`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolSpecification {
    /// Storage type: `"normal"` for plaintext, `"encrypted"` (or a
    /// vendor-specific value such as `"encrypt-kms"`) for ciphertext.
    #[serde(default)]
    pub specification_type: Option<String>,

    /// Encrypted payload when `specification_type` indicates encryption.
    #[serde(default)]
    pub encrypt_data: Option<EncryptObject>,

    /// Declared tools.
    #[serde(default)]
    pub tools: Vec<McpTool>,

    /// Per-tool invocation metadata (`McpToolSpecification.toolsMeta`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_meta: Option<HashMap<String, serde_json::Value>>,

    /// Declared security schemes (`McpToolSpecification.securitySchemes`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_schemes: Option<Vec<serde_json::Value>>,

    /// Vendor extensions (`McpToolSpecification.extensions`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<HashMap<String, serde_json::Value>>,
}

/// MCP resource specification. Aligned with Nacos `McpResourceSpecification`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpResourceSpecification {
    /// Storage type, see [`McpToolSpecification::specification_type`].
    #[serde(default)]
    pub specification_type: Option<String>,

    /// Encrypted payload when `specification_type` indicates encryption.
    #[serde(default)]
    pub encrypt_data: Option<EncryptObject>,

    /// Declared resources.
    #[serde(default)]
    pub resources: Vec<serde_json::Value>,
}

/// MCP server version summary. Aligned with Nacos `McpServerVersionSummary`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerVersionSummary {
    /// Version string.
    #[serde(default)]
    pub version: String,

    /// Version lifecycle status.
    #[serde(default)]
    pub status: String,

    /// Serialized publish pipeline metadata.
    #[serde(default)]
    pub publish_pipeline_info: Option<String>,

    /// Author of the version.
    #[serde(default)]
    pub author: Option<String>,

    /// Description of the version.
    #[serde(default)]
    pub description: Option<String>,

    /// Whether this is the latest published version.
    #[serde(default)]
    pub latest: Option<bool>,

    /// Creation time in epoch millis.
    #[serde(default)]
    pub create_time: Option<i64>,

    /// Last update time in epoch millis.
    #[serde(default)]
    pub update_time: Option<i64>,
}

/// MCP server version detail. Aligned with Nacos `McpServerVersionDetail`,
/// which extends `McpServerVersionSummary`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerVersionDetail {
    /// Inherited version summary fields.
    #[serde(flatten)]
    pub summary: McpServerVersionSummary,

    /// Namespace ID.
    #[serde(default)]
    pub namespace_id: String,

    /// MCP server name.
    #[serde(default)]
    pub mcp_name: String,

    /// Server specification.
    #[serde(default)]
    pub server_specification: Option<McpServerBasicInfo>,

    /// Tool specification.
    #[serde(default)]
    pub tool_specification: Option<McpToolSpecification>,

    /// Resource specification.
    #[serde(default)]
    pub resource_specification: Option<McpResourceSpecification>,

    /// Resource-level status (`enable` / `disable`).
    #[serde(default)]
    pub resource_status: Option<String>,

    /// Owner username.
    #[serde(default)]
    pub owner: Option<String>,

    /// Visibility scope (`PUBLIC` / `PRIVATE`).
    #[serde(default)]
    pub scope: Option<String>,

    /// Version labels.
    #[serde(default)]
    pub labels: Option<HashMap<String, String>>,

    /// Version currently being edited.
    #[serde(default)]
    pub editing_version: Option<String>,

    /// Version currently under review.
    #[serde(default)]
    pub reviewing_version: Option<String>,

    /// Number of online versions.
    #[serde(default)]
    pub online_count: Option<i32>,

    /// Whether the caller may modify this version.
    #[serde(default)]
    pub writable: bool,
}

/// Remote server configuration for NamingService integration
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteServerConfig {
    /// Service reference for NamingService lookup
    #[serde(default)]
    pub service_ref: Option<ServiceRef>,

    /// Front endpoint configuration list
    #[serde(default)]
    pub front_endpoint_config_list: Vec<FrontEndpointConfig>,
}

/// Reference to a naming service entry
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceRef {
    /// Namespace ID
    #[serde(default)]
    pub namespace_id: String,

    /// Group name
    #[serde(default)]
    pub group_name: String,

    /// Service name
    #[serde(default)]
    pub service_name: String,

    /// Transport protocol
    #[serde(default)]
    pub transport_protocol: String,
}

/// Front endpoint configuration
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontEndpointConfig {
    /// Endpoint address
    #[serde(default)]
    pub address: String,

    /// Endpoint port
    #[serde(default)]
    pub port: u16,

    /// Whether TLS is supported
    #[serde(default)]
    pub support_tls: bool,

    /// URL path
    #[serde(default)]
    pub path: String,
}

/// MCP Registry statistics
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpRegistryStats {
    /// The `total_servers` field.
    pub total_servers: u32,
    /// The `healthy_servers` field.
    pub healthy_servers: u32,
    /// The `unhealthy_servers` field.
    pub unhealthy_servers: u32,
    /// The `by_namespace` field.
    pub by_namespace: HashMap<String, u32>,
    /// The `by_type` field.
    pub by_type: HashMap<String, u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_type_maps_to_upstream_front_protocol() {
        assert_eq!(McpServerType::Stdio.as_front_protocol(), "stdio");
        assert_eq!(McpServerType::Http.as_front_protocol(), "mcp-streamable");
        assert_eq!(
            McpServerType::WebSocket.as_front_protocol(),
            "mcp-streamable"
        );
        assert_eq!(McpServerType::Sse.as_front_protocol(), "mcp-sse");
    }

    #[test]
    fn server_type_protocol_fallback_matches_upstream_constants() {
        assert_eq!(McpServerType::Stdio.as_protocol(), "stdio");
        assert_eq!(McpServerType::Http.as_protocol(), "http");
        assert_eq!(McpServerType::WebSocket.as_protocol(), "websocket");
        assert_eq!(McpServerType::Sse.as_protocol(), "sse");
    }

    /// The wire format must match Nacos, which uses camelCase JSON keys.
    #[test]
    fn version_summary_uses_nacos_field_names() {
        let summary = McpServerVersionSummary {
            version: "1.0.0".to_string(),
            status: "online".to_string(),
            publish_pipeline_info: Some("{}".to_string()),
            author: Some("alice".to_string()),
            description: Some("desc".to_string()),
            latest: Some(true),
            create_time: Some(1_700_000_000_000),
            update_time: Some(1_700_000_000_001),
        };

        let value = serde_json::to_value(&summary).unwrap();
        assert_eq!(value["version"], "1.0.0");
        assert_eq!(value["status"], "online");
        assert_eq!(value["publishPipelineInfo"], "{}");
        assert_eq!(value["author"], "alice");
        assert_eq!(value["latest"], true);
        assert_eq!(value["createTime"], 1_700_000_000_000i64);
        assert_eq!(value["updateTime"], 1_700_000_000_001i64);
        // No snake_case key must leak onto the wire.
        assert!(value.get("publish_pipeline_info").is_none());
        assert!(value.get("create_time").is_none());
    }

    /// `McpServerVersionDetail` extends the summary in Nacos, which we model by
    /// flattening the summary into the detail object.
    #[test]
    fn version_detail_flattens_summary_and_uses_nacos_field_names() {
        let mut labels = HashMap::new();
        labels.insert("env".to_string(), "prod".to_string());

        let detail = McpServerVersionDetail {
            summary: McpServerVersionSummary {
                version: "2.0.0".to_string(),
                status: "draft".to_string(),
                ..Default::default()
            },
            namespace_id: "public".to_string(),
            mcp_name: "my-server".to_string(),
            labels: Some(labels),
            editing_version: Some("2.0.0".to_string()),
            online_count: Some(1),
            writable: true,
            ..Default::default()
        };

        let value = serde_json::to_value(&detail).unwrap();
        // Summary fields are inlined, not nested.
        assert_eq!(value["version"], "2.0.0");
        assert_eq!(value["status"], "draft");
        assert!(value.get("summary").is_none());
        // Detail fields use camelCase.
        assert_eq!(value["namespaceId"], "public");
        assert_eq!(value["mcpName"], "my-server");
        assert_eq!(value["editingVersion"], "2.0.0");
        assert_eq!(value["onlineCount"], 1);
        assert_eq!(value["writable"], true);
        assert_eq!(value["labels"]["env"], "prod");
    }

    #[test]
    fn encrypt_object_and_specifications_round_trip() {
        let mut encrypt_info = HashMap::new();
        encrypt_info.insert("alg".to_string(), "AES".to_string());
        encrypt_info.insert("keyId".to_string(), "k-1".to_string());

        let tool_spec = McpToolSpecification {
            specification_type: Some("encrypted".to_string()),
            encrypt_data: Some(EncryptObject {
                data: "cipher-text".to_string(),
                encrypt_info,
            }),
            tools: vec![McpTool {
                name: "tool-a".to_string(),
                description: "does a thing".to_string(),
                input_schema: serde_json::json!({"type": "object"}),
            }],
            ..Default::default()
        };

        let json = serde_json::to_string(&tool_spec).unwrap();
        assert!(json.contains("\"specificationType\":\"encrypted\""));
        assert!(json.contains("\"encryptData\""));
        assert!(json.contains("\"encryptInfo\""));
        assert!(json.contains("\"keyId\":\"k-1\""));

        let parsed: McpToolSpecification = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.specification_type.as_deref(), Some("encrypted"));
        assert_eq!(parsed.encrypt_data.as_ref().unwrap().data, "cipher-text");
        assert_eq!(parsed.tools.len(), 1);
        assert_eq!(parsed.tools[0].name, "tool-a");

        let resource_spec = McpResourceSpecification {
            specification_type: Some("normal".to_string()),
            encrypt_data: None,
            resources: vec![serde_json::json!({"uri": "file:///tmp/a"})],
        };
        let json = serde_json::to_string(&resource_spec).unwrap();
        assert!(json.contains("\"specificationType\":\"normal\""));
        assert!(json.contains("\"encryptData\":null"));
        let parsed: McpResourceSpecification = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.resources.len(), 1);
    }
}

/// Query DTOs used to accept camelCase only through per-field aliases while
/// still emitting snake_case. The unified rule declares `rename_all` once on
/// the container, so both directions are camelCase.
#[cfg(test)]
mod serde_naming_contract {
    use super::*;

    #[test]
    fn mcp_queries_emit_camel_case_keys() {
        let query = McpVersionsQuery {
            namespace_id: Some("ns-1".to_string()),
            mcp_name: Some("server-1".to_string()),
            status: None,
            page_no: Some(3),
            page_size: Some(25),
        };
        let value = serde_json::to_value(&query).unwrap();
        let object = value.as_object().unwrap();
        assert!(object.contains_key("namespaceId"));
        assert!(object.contains_key("mcpName"));
        assert!(object.contains_key("pageNo"));
        assert!(object.contains_key("pageSize"));
        assert!(!object.contains_key("namespace_id"));
        assert!(!object.contains_key("page_no"));
    }

    #[test]
    fn mcp_queries_accept_only_camel_case_input() {
        let query: McpVersionsQuery = serde_json::from_str(
            r#"{"namespaceId":"ns","mcpName":"svc","pageNo":2,"pageSize":10}"#,
        )
        .unwrap();
        assert_eq!(query.namespace_id.as_deref(), Some("ns"));
        assert_eq!(query.mcp_name.as_deref(), Some("svc"));
        assert_eq!(query.page_no, Some(2));
        assert_eq!(query.page_size, Some(10));

        // snake_case spellings are no longer accepted; serde ignores unknown
        // fields, so every field stays at its default.
        let legacy: McpVersionsQuery = serde_json::from_str(
            r#"{"namespace_id":"ns","mcp_name":"svc","page_no":2,"page_size":10}"#,
        )
        .unwrap();
        assert!(legacy.namespace_id.is_none());
        assert!(legacy.mcp_name.is_none());
        assert!(legacy.page_no.is_none());
        assert!(legacy.page_size.is_none());
    }

    #[test]
    fn mcp_detail_query_still_accepts_camel_case() {
        let query: McpDetailQuery = serde_json::from_str(
            r#"{"namespaceId":"ns","mcpId":"id-1","mcpName":"svc","version":"1"}"#,
        )
        .unwrap();
        assert_eq!(query.namespace_id.as_deref(), Some("ns"));
        assert_eq!(query.mcp_id.as_deref(), Some("id-1"));
        assert_eq!(query.mcp_name.as_deref(), Some("svc"));
    }
}
