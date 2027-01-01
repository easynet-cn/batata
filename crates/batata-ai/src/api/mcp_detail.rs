//! Upstream `McpServerDetailInfo` projection for `GET /v3/admin/ai/mcp`.
//!
//! Nacos 3.3.2's admin MCP detail endpoint answers with the legacy serving
//! projection `McpServerDetailInfo` (basic info + resolved endpoints +
//! published-version list), which is also the shape consumed by
//! `batata-maintainer-client::McpServerDetailInfo`. Batata's internal
//! `McpServer` is a storage-oriented model, so this module derives the
//! upstream wire shape without changing the stored layout.

use serde::Serialize;

use batata_common::model::ai::a2a::millis_to_rfc3339;
use batata_common::model::ai::mcp::{McpServer, McpServerVersionSummary};

/// Upstream `McpServerBasicInfo.versionDetail` / `allVersions[]` entry.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct ServerVersionDetail {
    pub version: String,
    pub is_latest: bool,
    pub release_date: String,
}

/// Upstream `McpEndpointInfo`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpEndpointInfo {
    pub protocol: String,
    pub address: String,
    pub port: i32,
    pub path: String,
    pub headers: Option<serde_json::Value>,
}

/// Upstream `FrontEndpointConfig` inside `McpServerRemoteServiceConfig`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontEndpointConfig {
    pub endpoint_data: String,
    pub endpoint_type: String,
    pub headers: Option<serde_json::Value>,
    pub path: String,
    pub protocol: String,
    #[serde(rename = "type")]
    pub transport_type: String,
}

/// Upstream `ServiceRef` inside `McpServerRemoteServiceConfig`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceRef {
    pub group_name: String,
    pub namespace_id: String,
    pub service_name: String,
    pub transport_protocol: String,
}

/// Upstream `McpServerRemoteServiceConfig`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteServerConfig {
    pub export_path: String,
    pub front_endpoint_config_list: Vec<FrontEndpointConfig>,
    pub service_ref: ServiceRef,
}

/// Upstream `McpServerDetailInfo`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdminMcpServerDetail {
    pub namespace_id: String,
    pub id: String,
    pub name: String,
    pub protocol: Option<String>,
    pub front_protocol: Option<String>,
    pub description: Option<String>,
    pub repository: Option<serde_json::Value>,
    pub packages: Vec<serde_json::Value>,
    pub icons: Option<serde_json::Value>,
    pub website_url: Option<String>,
    pub version_detail: Option<ServerVersionDetail>,
    pub version: String,
    pub remote_server_config: Option<RemoteServerConfig>,
    pub local_server_config: Option<serde_json::Value>,
    pub enabled: bool,
    pub status: String,
    pub capabilities: Vec<serde_json::Value>,
    pub backend_endpoints: Vec<McpEndpointInfo>,
    pub frontend_endpoints: Vec<McpEndpointInfo>,
    pub tool_spec: Option<serde_json::Value>,
    pub resource_spec: Option<serde_json::Value>,
    pub all_versions: Vec<ServerVersionDetail>,
}

struct UrlParts {
    protocol: String,
    address: String,
    port: i32,
    path: String,
}

fn parse_url(url: &str) -> Option<UrlParts> {
    let (protocol, rest) = url.split_once("://")?;
    let (host_part, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    let (address, port) = match host_part.rsplit_once(':') {
        Some((host, port_str)) => match port_str.parse::<i32>() {
            Ok(port) => (host.to_string(), port),
            Err(_) => (
                host_part.to_string(),
                if protocol.eq_ignore_ascii_case("https") {
                    443
                } else {
                    80
                },
            ),
        },
        None => (
            host_part.to_string(),
            if protocol.eq_ignore_ascii_case("https") {
                443
            } else {
                80
            },
        ),
    };
    Some(UrlParts {
        protocol: protocol.to_string(),
        address,
        port,
        path,
    })
}

/// Upstream `McpRegistryClient#generateMcpServerId`:
/// `UUID.nameUUIDFromBytes(name.getBytes(UTF_8))` (RFC 4122 v3 / MD5).
fn upstream_mcp_server_id(name: &str) -> String {
    use md5::{Digest, Md5};
    let mut digest = Md5::new();
    digest.update(name.as_bytes());
    let mut bytes = digest.finalize();
    bytes[6] = (bytes[6] & 0x0f) | 0x30;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes.into()).to_string()
}

fn version_detail(summary: &McpServerVersionSummary, latest: bool) -> ServerVersionDetail {
    let millis = summary
        .create_time
        .or(summary.update_time)
        .unwrap_or_default();
    ServerVersionDetail {
        version: summary.version.clone(),
        is_latest: latest,
        release_date: millis_to_rfc3339(millis),
    }
}

/// Project a stored `McpServer` and its published versions onto upstream's
/// `McpServerDetailInfo` wire contract.
pub fn from_server(
    server: &McpServer,
    versions: &[McpServerVersionSummary],
) -> AdminMcpServerDetail {
    let front_protocol = server
        .front_protocol
        .clone()
        .or_else(|| Some(server.server_type.as_front_protocol().to_string()));
    let protocol = front_protocol
        .clone()
        .or_else(|| Some(server.server_type.as_protocol().to_string()));
    let endpoint = parse_url(&server.endpoint);
    let endpoint_info = endpoint.as_ref().map(|parts| McpEndpointInfo {
        protocol: parts.protocol.clone(),
        address: parts.address.clone(),
        port: parts.port,
        path: parts.path.clone(),
        headers: None,
    });
    let remote_server_config = endpoint.as_ref().map(|parts| RemoteServerConfig {
        export_path: parts.path.clone(),
        front_endpoint_config_list: vec![FrontEndpointConfig {
            endpoint_data: format!("{}:{}", parts.address, parts.port),
            endpoint_type: "BACKEND".to_string(),
            headers: None,
            path: parts.path.clone(),
            protocol: parts.protocol.clone(),
            transport_type: if server.transport.transport_type.is_empty() {
                "streamable-http".to_string()
            } else {
                server.transport.transport_type.clone()
            },
        }],
        service_ref: ServiceRef {
            group_name: "mcp-endpoints".to_string(),
            namespace_id: server.namespace.clone(),
            service_name: format!("{}::{}", server.name, server.version),
            transport_protocol: parts.protocol.clone(),
        },
    });

    let latest_version = versions
        .iter()
        .find(|v| v.latest.unwrap_or(false))
        .map(|v| v.version.as_str())
        .unwrap_or(server.version.as_str());
    let all_versions: Vec<ServerVersionDetail> = versions
        .iter()
        .map(|v| version_detail(v, v.version == latest_version))
        .collect();
    let version_detail = versions
        .iter()
        .find(|v| v.version == server.version)
        .map(|v| version_detail(v, v.version == latest_version));

    let repository = server.metadata.get("repository").and_then(|url| {
        if url.is_empty() {
            None
        } else {
            Some(serde_json::json!({
                "id": null,
                "source": "github",
                "subfolder": null,
                "url": url,
            }))
        }
    });

    AdminMcpServerDetail {
        namespace_id: server.namespace.clone(),
        id: upstream_mcp_server_id(&server.name),
        name: server.name.clone(),
        protocol,
        front_protocol,
        description: Some(server.description.clone()),
        repository,
        packages: Vec::new(),
        icons: None,
        website_url: None,
        version_detail,
        version: server.version.clone(),
        remote_server_config,
        local_server_config: None,
        enabled: true,
        status: server
            .status
            .clone()
            .unwrap_or_else(|| "active".to_string()),
        capabilities: Vec::new(),
        backend_endpoints: endpoint_info.clone().into_iter().collect(),
        frontend_endpoints: endpoint_info.into_iter().collect(),
        tool_spec: None,
        resource_spec: None,
        all_versions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_id_matches_java_uuid_v3() {
        assert_eq!(
            upstream_mcp_server_id("ab-compat-import-mcp"),
            "c2255a8e-bb6e-3b39-b109-b8334cf1351f"
        );
    }

    #[test]
    fn url_parts_default_https_port() {
        let parts = parse_url("https://example.com/mcp").unwrap();
        assert_eq!(parts.protocol, "https");
        assert_eq!(parts.address, "example.com");
        assert_eq!(parts.port, 443);
        assert_eq!(parts.path, "/mcp");
    }
}
