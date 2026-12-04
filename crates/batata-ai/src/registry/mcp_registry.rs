//! MCP Registry API (Official MCP Registry OpenAPI)
//!
//! This module implements the official MCP Registry OpenAPI spec
//! (`GET /v0/servers`, `GET /v0/servers/{id}`), exposing registered MCP servers
//! in the standardized format from `https://static.modelcontextprotocol.io/`.
//!
//! This is served on a separate port (default 9080) and enabled via
//! `batata.ai.mcp.registry.enabled` or the `serverWithMcp` deployment type.

use std::sync::Arc;

use actix_web::{HttpResponse, get, web};
use batata_common::datetime::DateTimeExt;
use serde::{Deserialize, Serialize};

use crate::model::McpServer;
use crate::registry::mcp::McpServerRegistry;

// =============================================================================
// MCP Registry OpenAPI Response Models
// =============================================================================

const MCP_SERVER_SCHEMA: &str =
    "https://static.modelcontextprotocol.io/schemas/2025-07-09/server.schema.json";

/// Top-level response for `GET /v0/servers`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpRegistryServerList {
    /// List of servers matching the query.
    pub servers: Vec<McpRegistryServerDetail>,
    /// Optional pagination metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<ListMetadata>,
}

/// Pagination metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListMetadata {
    /// Cursor for fetching the next page of results.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// Total number of items in the current page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
}

/// Detail for a single MCP server (matches official schema)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpRegistryServerDetail {
    /// JSON schema reference for this server entry.
    #[serde(rename = "$schema", skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// Server name (identifier).
    pub name: String,
    /// Optional human-readable description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional lifecycle status (e.g. `"active"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Optional version string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Optional source repository information.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<Repository>,
    /// Optional list of distributable packages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub packages: Option<Vec<Package>>,
    /// Optional list of remote connection endpoints.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remotes: Option<Vec<Remote>>,
    /// Optional official metadata.
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<OfficialMeta>,
}

/// Remote connection info
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Remote {
    /// Transport type (e.g. `"http"`, `"sse"`, `"stdio"`).
    #[serde(rename = "type")]
    pub remote_type: String,
    /// Connection URL.
    pub url: String,
    /// Optional headers required to connect.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<std::collections::HashMap<String, String>>,
}

/// Repository info
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Repository {
    /// Optional repository URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Optional source identifier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Optional repository id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// Package info
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Package {
    /// Optional registry type (e.g. `"npm"`, `"pip"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registry_type: Option<String>,
    /// Optional package identifier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    /// Optional package version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// Official metadata
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OfficialMeta {
    /// Lifecycle status (`active` / `deprecated` / `deleted`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Optional creation timestamp (RFC3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    /// Optional last-update timestamp (RFC3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// Optional server id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    /// Optional version id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_id: Option<String>,
    /// Optional flag indicating the latest version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_latest: Option<bool>,
}

/// Error response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpErrorResponse {
    /// Human-readable error message.
    pub error: String,
}

// =============================================================================
// Query Parameters
// =============================================================================

/// Query parameters for `GET /v0/servers`
#[derive(Debug, Clone, Deserialize)]
pub struct ListServersQuery {
    /// Optional pagination cursor.
    pub cursor: Option<String>,
    /// Optional maximum number of results.
    pub limit: Option<u32>,
}

/// Query parameters for `GET /v0/servers/{id}`
#[derive(Debug, Clone, Deserialize)]
pub struct GetServerQuery {
    /// Optional specific version to fetch.
    pub version: Option<String>,
}

// =============================================================================
// Conversion
// =============================================================================

fn millis_to_rfc3339(millis: i64) -> Option<String> {
    batata_common::datetime::from_millis(millis).map(|dt| dt.to_rfc3339())
}

/// Upstream `buildRemotes()`: the registry transport is derived from the
/// front protocol, falling back to the server's backend protocol. Only
/// streamable and SSE are exposed as official remotes.
fn registry_front_protocol(server: &McpServer) -> Option<&str> {
    if let Some(front) = server
        .front_protocol
        .as_deref()
        .filter(|front| !front.trim().is_empty())
    {
        return Some(front);
    }
    // Upstream falls back to `protocol`, not to an inferred front transport.
    Some(server.server_type.as_protocol())
}

fn front_protocol_to_remote_type(front_protocol: &str) -> Option<&'static str> {
    match front_protocol {
        "mcp-streamable" => Some("streamable-http"),
        "mcp-sse" => Some("sse"),
        _ => None,
    }
}

/// Endpoint URLs in the registry must carry a protocol; upstream defaults a
/// blank protocol to `http` and a null path to the empty string.
fn registry_endpoint_url(endpoint: &str) -> String {
    if endpoint.contains("://") {
        endpoint.to_string()
    } else {
        format!("http://{endpoint}")
    }
}

fn convert_to_registry_detail(server: &McpServer) -> McpRegistryServerDetail {
    let remotes = registry_front_protocol(server)
        .and_then(front_protocol_to_remote_type)
        .map(|remote_type| {
            vec![Remote {
                remote_type: remote_type.to_string(),
                url: registry_endpoint_url(&server.endpoint),
                headers: if server.transport.headers.is_empty() {
                    None
                } else {
                    Some(server.transport.headers.clone())
                },
            }]
        });

    McpRegistryServerDetail {
        schema: Some(MCP_SERVER_SCHEMA.to_string()),
        name: server.name.clone(),
        description: if server.description.is_empty() {
            None
        } else {
            Some(server.description.clone())
        },
        status: None,
        version: Some(server.version.clone()),
        repository: None,
        packages: None,
        remotes,
        meta: Some(OfficialMeta {
            status: Some(
                server
                    .status
                    .clone()
                    .unwrap_or_else(|| "active".to_string()),
            ),
            created_at: millis_to_rfc3339(server.registered_at),
            updated_at: millis_to_rfc3339(server.updated_at),
            server_id: Some(server.id.clone()),
            version_id: Some(format!("{}:{}", server.id, server.version)),
            is_latest: Some(true),
        }),
    }
}

// =============================================================================
// Handlers
// =============================================================================

/// List all registered MCP servers
///
/// `GET /v0/servers`
#[get("/v0/servers")]
async fn list_servers(
    query: web::Query<ListServersQuery>,
    registry: web::Data<Arc<McpServerRegistry>>,
) -> HttpResponse {
    let offset: usize = query
        .cursor
        .as_deref()
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);

    let limit = query.limit.unwrap_or(30).min(100) as usize;

    // Get all servers sorted by name
    let all_servers = registry.list_all_servers();
    let total = all_servers.len();

    let page: Vec<McpRegistryServerDetail> = all_servers
        .iter()
        .skip(offset)
        .take(limit)
        .map(convert_to_registry_detail)
        .collect();

    let next_cursor = if offset + limit < total {
        Some((offset + limit).to_string())
    } else {
        None
    };

    HttpResponse::Ok().json(McpRegistryServerList {
        servers: page,
        metadata: Some(ListMetadata {
            next_cursor,
            count: Some(total as u32),
        }),
    })
}

/// Get a specific MCP server by ID
///
/// `GET /v0/servers/{id}`
#[get("/v0/servers/{id}")]
async fn get_server(
    path: web::Path<String>,
    _query: web::Query<GetServerQuery>,
    registry: web::Data<Arc<McpServerRegistry>>,
) -> HttpResponse {
    let id = path.into_inner();

    match registry.get_by_id(&id) {
        Some(server) => HttpResponse::Ok().json(convert_to_registry_detail(&server)),
        None => HttpResponse::NotFound().json(McpErrorResponse {
            error: format!("Server '{}' not found", id),
        }),
    }
}

// =============================================================================
// Route Configuration
// =============================================================================

/// Configure MCP Registry routes
pub fn configure_mcp_registry(cfg: &mut web::ServiceConfig) {
    cfg.service(list_servers).service(get_server);
}

/// Wrap the registry for `App::app_data`, in the shape the two handlers above
/// extract it.
///
/// actix keys application data by the *whole* `Data<T>` type, so the return
/// type here is load-bearing: `Data::from(arc)` would produce
/// `Data<McpServerRegistry>` instead of `Data<Arc<McpServerRegistry>>`, the
/// extractor would miss, and every request would answer 500 with "Requested
/// application data is not configured correctly". Naming the concrete type
/// keeps registration and extraction in step — callers cannot pick the wrong
/// form without failing to compile.
pub fn registry_app_data(registry: Arc<McpServerRegistry>) -> web::Data<Arc<McpServerRegistry>> {
    web::Data::new(registry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{McpCapabilities, McpServerType, McpTransport};
    use std::collections::HashMap;

    fn make_test_server() -> McpServer {
        McpServer {
            id: "test-id-123".to_string(),
            name: "test-mcp-server".to_string(),
            display_name: "Test MCP Server".to_string(),
            description: "A test server".to_string(),
            namespace: "default".to_string(),
            version: "1.0.0".to_string(),
            status: None,
            front_protocol: Some("mcp-streamable".to_string()),
            endpoint: "http://localhost:9090".to_string(),
            server_type: McpServerType::Http,
            transport: McpTransport::default(),
            capabilities: McpCapabilities::default(),
            tools: vec![],
            resources: vec![],
            prompts: vec![],
            metadata: HashMap::new(),
            tags: vec![],
            health_status: crate::model::HealthStatus::Unknown,
            registered_at: 1700000000000,
            last_health_check: None,
            updated_at: 1700000000000,
        }
    }

    #[test]
    fn test_convert_to_registry_detail() {
        let server = make_test_server();
        let detail = convert_to_registry_detail(&server);

        assert_eq!(detail.name, "test-mcp-server");
        assert_eq!(detail.schema.unwrap(), MCP_SERVER_SCHEMA);
        // Upstream 3.3.1 moved lifecycle status into `_meta.official`, so the
        // top-level `status` field is no longer populated by the adaptor.
        assert!(detail.status.is_none());
        assert_eq!(detail.version.unwrap(), "1.0.0");
        assert_eq!(detail.description.unwrap(), "A test server");

        let remotes = detail.remotes.unwrap();
        assert_eq!(remotes.len(), 1);
        assert_eq!(remotes[0].remote_type, "streamable-http");
        assert_eq!(remotes[0].url, "http://localhost:9090");
        assert!(remotes[0].headers.is_none());

        let meta = detail.meta.unwrap();
        assert_eq!(meta.status.as_deref(), Some("active"));
        assert_eq!(meta.server_id.unwrap(), "test-id-123");
        assert!(meta.created_at.is_some());
        assert!(meta.updated_at.is_some());
        assert!(meta.is_latest.unwrap());
    }

    #[test]
    fn test_convert_official_meta_status_uses_server_status() {
        let mut server = make_test_server();
        server.status = Some("deprecated".to_string());
        let detail = convert_to_registry_detail(&server);
        assert_eq!(detail.meta.unwrap().status.as_deref(), Some("deprecated"));
    }

    #[test]
    fn test_convert_empty_description() {
        let mut server = make_test_server();
        server.description = String::new();
        let detail = convert_to_registry_detail(&server);
        assert!(detail.description.is_none());
    }

    #[test]
    fn test_front_protocol_to_remote_type() {
        assert_eq!(
            front_protocol_to_remote_type("mcp-streamable"),
            Some("streamable-http")
        );
        assert_eq!(front_protocol_to_remote_type("mcp-sse"), Some("sse"));
        // Upstream matches the constants literally; a blank or raw protocol
        // is not silently promoted to a remote transport.
        assert_eq!(front_protocol_to_remote_type("http"), None);
        assert_eq!(front_protocol_to_remote_type("stdio"), None);
        assert_eq!(front_protocol_to_remote_type("mcp-streamable "), None);
    }

    #[test]
    fn test_registry_front_protocol_prefers_explicit_value() {
        let mut server = make_test_server();
        server.front_protocol = Some("mcp-sse".to_string());
        assert_eq!(registry_front_protocol(&server), Some("mcp-sse"));
    }

    #[test]
    fn test_registry_front_protocol_falls_back_to_server_protocol() {
        let mut server = make_test_server();
        server.front_protocol = None;
        assert_eq!(registry_front_protocol(&server), Some("http"));
        server.server_type = McpServerType::Sse;
        assert_eq!(registry_front_protocol(&server), Some("sse"));
        server.front_protocol = Some("   ".to_string());
        assert_eq!(registry_front_protocol(&server), Some("sse"));
    }

    #[test]
    fn test_unsupported_front_protocol_omits_remotes() {
        let mut server = make_test_server();
        server.front_protocol = Some("http".to_string());
        let detail = convert_to_registry_detail(&server);
        assert!(detail.remotes.is_none());
    }

    #[test]
    fn test_endpoint_without_scheme_gets_http() {
        let mut server = make_test_server();
        server.endpoint = "host.docker.internal:3001".to_string();
        let detail = convert_to_registry_detail(&server);
        let remotes = detail.remotes.unwrap();
        assert_eq!(remotes[0].url, "http://host.docker.internal:3001");
    }

    #[test]
    fn test_millis_to_rfc3339() {
        let result = millis_to_rfc3339(1700000000000);
        assert!(result.is_some());
        assert!(result.unwrap().contains("2023"));
    }

    #[test]
    fn test_transport_headers_included() {
        let mut server = make_test_server();
        server
            .transport
            .headers
            .insert("Authorization".to_string(), "Bearer token".to_string());
        let detail = convert_to_registry_detail(&server);
        let remotes = detail.remotes.unwrap();
        assert!(remotes[0].headers.is_some());
        let headers = remotes[0].headers.as_ref().unwrap();
        assert_eq!(headers.get("Authorization").unwrap(), "Bearer token");
    }
}
