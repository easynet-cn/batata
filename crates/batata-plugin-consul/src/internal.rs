//! Consul Internal/UI API endpoints
//!
//! Provides handlers for `/v1/internal/*` endpoints used by the Consul UI
//! and internal operations (federation, VIP, ACL authorize).

use std::collections::{HashMap, HashSet};

use actix_web::{HttpRequest, HttpResponse, web};
use serde::{Deserialize, Serialize};

use crate::acl::{AclService, ResourceType};
use crate::catalog::ConsulCatalogService;
use crate::config_entry::ConsulConfigEntryService;
use crate::connect::ConsulConnectService;
use crate::connect_ca::ConsulConnectCAService;
use crate::consul_meta::{ConsulResponseMeta, consul_ok};
use crate::health::ConsulHealthService;
use crate::index_provider::{ConsulIndexProvider, ConsulTable};
use crate::model::{
    AgentServiceRegistration, ConsulDatacenterConfig, ConsulError, ConsulErrorBody,
};
use crate::naming_store::ConsulNamingStore;

// ============================================================================
// UI Models
// ============================================================================

/// Node info for UI (matches Consul's NodeInfo struct)
#[derive(Debug, Clone, Serialize)]
pub struct UINode {
    #[serde(rename = "ID")]
    /// The `id` field.
    pub id: String,
    #[serde(rename = "Node")]
    /// The `node` field.
    pub node: String,
    #[serde(rename = "Address")]
    /// The `address` field.
    pub address: String,
    #[serde(rename = "TaggedAddresses")]
    /// The `tagged_addresses` field.
    pub tagged_addresses: HashMap<String, String>,
    #[serde(rename = "Meta")]
    /// The `meta` field.
    pub meta: HashMap<String, String>,
    #[serde(rename = "Services")]
    /// The `services` field.
    pub services: Vec<crate::model::AgentService>,
    #[serde(rename = "Checks")]
    /// The `checks` field.
    pub checks: Vec<crate::model::HealthCheck>,
}

/// Query parameters for UI node list
#[derive(Debug, Deserialize)]
pub struct UINodeQueryParams {
    /// The `dc` field.
    pub dc: Option<String>,
}

/// Query parameters for UI exported services
#[derive(Debug, Deserialize)]
pub struct UIExportedServicesQueryParams {
    /// The `dc` field.
    pub dc: Option<String>,
}

/// Service topology for UI
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct ServiceTopology {
    /// The `protocol` field.
    pub protocol: String,
    /// The `transparent_proxy` field.
    pub transparent_proxy: bool,
    /// The `upstreams` field.
    pub upstreams: Vec<ServiceTopologySummary>,
    /// The `downstreams` field.
    pub downstreams: Vec<ServiceTopologySummary>,
    #[serde(rename = "FilteredByACLs")]
    /// The `filtered_by_acls` field.
    pub filtered_by_acls: bool,
}

/// Service topology summary entry
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct ServiceTopologySummary {
    /// The `name` field.
    pub name: String,
    /// The `datacenter` field.
    pub datacenter: String,
    /// The `namespace` field.
    pub namespace: String,
    /// The `intention` field.
    pub intention: ServiceTopologyIntention,
}

/// Service topology intention
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct ServiceTopologyIntention {
    /// The `allowed` field.
    pub allowed: bool,
    /// The `has_permissions` field.
    pub has_permissions: bool,
    /// The `external_source` field.
    pub external_source: String,
}

/// Query parameters for service topology
#[derive(Debug, Deserialize)]
pub struct UIServiceTopologyQueryParams {
    /// The `dc` field.
    pub dc: Option<String>,
    /// The `kind` field.
    pub kind: Option<String>,
}

/// Catalog summary for UI
#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct CatalogSummary {
    /// The `nodes` field.
    pub nodes: CatalogCountSummary,
    /// The `services` field.
    pub services: CatalogCountSummary,
    /// The `checks` field.
    pub checks: CatalogCountSummary,
}

/// Category count in catalog summary
#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct CatalogCountSummary {
    /// The `total` field.
    pub total: i64,
    /// The `passing` field.
    pub passing: i64,
    /// The `warning` field.
    pub warning: i64,
    /// The `critical` field.
    pub critical: i64,
}

/// Federation state
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct FederationState {
    /// The `datacenter` field.
    pub datacenter: String,
    /// The `mesh_gateways` field.
    pub mesh_gateways: Vec<serde_json::Value>,
    /// The `primary_datacenter` field.
    pub primary_datacenter: String,
    #[serde(rename = "PrimaryModifyIndex")]
    /// The `primary_modifyindex` field.
    pub primary_modifyindex: u64,
}

/// Assign service VIPs request
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AssignServiceVIPsRequest {
    /// The `service_name` field.
    pub service_name: String,
}

/// Assign service VIPs response
#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct AssignServiceVIPsResponse {
    /// The `service_name` field.
    pub service_name: String,
    /// The `found` field.
    pub found: bool,
}

/// Query parameters for UI catalog overview
#[derive(Debug, Deserialize)]
pub struct UICatalogOverviewQueryParams {
    /// The `dc` field.
    pub dc: Option<String>,
}

// ============================================================================
// UI Handlers
// ============================================================================

/// Build the canonical UI node dump shared by `/ui/nodes` and
/// `/ui/node/{node}`.
///
/// Node names, ids and addresses come from `ConsulCatalogService::get_nodes()`,
/// which is also the source for `/v1/catalog/nodes`. Deriving names from
/// member IPs here used to make every cluster member sharing a loopback
/// address collapse into a single `node-127-0-0-1`, and produced names the
/// catalog never heard of. Services and checks are grouped by that same
/// canonical node so the two endpoints cannot disagree about node identity.
fn build_ui_nodes(
    catalog: &ConsulCatalogService,
    health_service: &ConsulHealthService,
    dc_config: &ConsulDatacenterConfig,
) -> Vec<UINode> {
    let all_checks = health_service.get_all_checks_sync();

    catalog
        .node_dump()
        .into_iter()
        .map(|(node, services)| {
            let address = node.address.clone();
            let mut tagged = node.tagged_addresses.clone().unwrap_or_default();
            for key in ["lan", "lan_ipv4", "wan", "wan_ipv4"] {
                tagged
                    .entry(key.to_string())
                    .or_insert_with(|| address.clone());
            }

            let mut meta = node.meta.clone().unwrap_or_default();
            meta.entry("consul-network-segment".to_string())
                .or_insert_with(String::new);
            meta.entry("consul-version".to_string())
                .or_insert_with(|| dc_config.full_version());

            // Only checks owned by this node belong on this node's UI entry.
            // The registry also holds check configs replicated from the other
            // cluster members, so match on the check's node name first and
            // fall back to the services assigned to this node.
            let service_ids: HashSet<&str> = services.iter().map(|s| s.id.as_str()).collect();
            let checks: Vec<_> = all_checks
                .iter()
                .filter(|check| {
                    check.node == node.node
                        || (!check.service_id.is_empty()
                            && service_ids.contains(check.service_id.as_str()))
                })
                .cloned()
                .map(|mut check| {
                    if check.definition.is_none() {
                        check.definition = Some(crate::model::HealthCheckDefinition::default());
                    }
                    check
                })
                .collect();

            UINode {
                id: node.id,
                node: node.node,
                address,
                tagged_addresses: tagged,
                meta,
                services,
                checks,
            }
        })
        .collect()
}

/// GET /v1/internal/ui/nodes - List nodes for UI
///
/// Upstream Consul serves this endpoint from the catalog node dump
/// (`agent/ui_endpoint.go:UINodes` -> `Internal.NodeDump`), not from Serf
/// members. Returning catalog nodes keeps the UI list consistent with
/// `/v1/catalog/nodes` even when several cluster members share one IP.
pub async fn ui_nodes(
    req: HttpRequest,
    catalog: web::Data<ConsulCatalogService>,
    health_service: web::Data<ConsulHealthService>,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    _query: web::Query<UINodeQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Node, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let index = index_provider.current_index(ConsulTable::Catalog);
    let nodes = build_ui_nodes(&catalog, &health_service, &dc_config);
    let meta = ConsulResponseMeta::new(index);
    consul_ok(&meta).json(nodes)
}

/// GET /v1/internal/ui/node/{node} - Get node info for UI
///
/// Resolves against the same canonical catalog node names as `/ui/nodes` and
/// `/v1/catalog/nodes`. An address or node id is accepted as an alias so
/// older deep links keep working.
pub async fn ui_node_info(
    req: HttpRequest,
    catalog: web::Data<ConsulCatalogService>,
    health_service: web::Data<ConsulHealthService>,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    path: web::Path<String>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Node, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let node_name = path.into_inner();
    let index = index_provider.current_index(ConsulTable::Catalog);

    if let Some(node) = build_ui_nodes(&catalog, &health_service, &dc_config)
        .into_iter()
        .find(|node| node.node == node_name || node.address == node_name || node.id == node_name)
    {
        let meta = ConsulResponseMeta::new(index);
        return consul_ok(&meta).json(node);
    }

    HttpResponse::NotFound()
        .consul_error(ConsulError::new(format!("Node '{}' not found", node_name)))
}

/// GET /v1/internal/ui/exported-services - List exported services for UI
pub async fn ui_exported_services(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    connect_service: web::Data<ConsulConnectService>,
    _query: web::Query<UIExportedServicesQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Service, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
    consul_ok(&meta).json(connect_service.list_exported_services())
}

/// GET /v1/internal/ui/catalog-overview - Get catalog overview for UI
pub async fn ui_catalog_overview(
    req: HttpRequest,
    catalog: web::Data<ConsulCatalogService>,
    naming_store: web::Data<ConsulNamingStore>,
    health_service: web::Data<ConsulHealthService>,
    acl_service: web::Data<AclService>,
    _dc_config: web::Data<ConsulDatacenterConfig>,
    _query: web::Query<UICatalogOverviewQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Service, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let service_names = naming_store.service_names(crate::namespace::DEFAULT_NAMESPACE);
    let service_count = service_names.len();

    // Count the same canonical nodes the catalog and the UI node list expose.
    // Deriving node names from service addresses here made cluster members on
    // the same IP collapse into one `node-127-0-0-1`.
    let node_count = catalog.get_nodes("").len();

    let mut total_checks: i64 = 0;
    let mut passing_checks: i64 = 0;
    let mut warning_checks: i64 = 0;
    let mut critical_checks: i64 = 0;

    for service_name in &service_names {
        let entries =
            naming_store.get_service_entries(crate::namespace::DEFAULT_NAMESPACE, service_name);
        for entry_bytes in &entries {
            if let Ok(reg) = serde_json::from_slice::<AgentServiceRegistration>(entry_bytes) {
                let service_id = reg.service_id();
                let checks = health_service.get_service_checks(&service_id).await;
                for check in &checks {
                    total_checks += 1;
                    match check.status.as_str() {
                        "passing" => passing_checks += 1,
                        "warning" => warning_checks += 1,
                        "critical" => critical_checks += 1,
                        _ => {}
                    }
                }
            }
        }
    }

    let summary = CatalogSummary {
        nodes: CatalogCountSummary {
            total: node_count as i64,
            passing: node_count as i64,
            warning: 0,
            critical: 0,
        },
        services: CatalogCountSummary {
            total: service_count as i64,
            passing: service_count as i64,
            warning: 0,
            critical: 0,
        },
        checks: CatalogCountSummary {
            total: total_checks,
            passing: passing_checks,
            warning: warning_checks,
            critical: critical_checks,
        },
    };

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
    consul_ok(&meta).json(summary)
}

/// GET /v1/internal/ui/gateway-services-nodes/{gateway} - List gateway service nodes
pub async fn ui_gateway_services_nodes(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    catalog: web::Data<ConsulCatalogService>,
    config_entry_service: web::Data<ConsulConfigEntryService>,
    path: web::Path<String>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Service, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let gateway_name = path.into_inner();
    let gateway_services =
        catalog.get_gateway_services_from_config(&gateway_name, &config_entry_service);

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
    consul_ok(&meta).json(gateway_services)
}

/// GET /v1/internal/ui/gateway-intentions/{gateway} - List gateway intentions
pub async fn ui_gateway_intentions(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    ca_service: web::Data<ConsulConnectCAService>,
    path: web::Path<String>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Service, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let gateway = path.into_inner();
    let matched = ca_service.match_intentions("destination", &gateway);
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
    consul_ok(&meta).json(matched)
}

/// GET /v1/internal/ui/service-topology/{service} - Get service topology
#[allow(clippy::too_many_arguments)]
pub async fn ui_service_topology(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    ca_service: web::Data<ConsulConnectCAService>,
    naming_store: web::Data<ConsulNamingStore>,
    path: web::Path<String>,
    query: web::Query<UIServiceTopologyQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Service, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let service_name = path.into_inner();
    let dc = dc_config.resolve_dc(&query.dc);

    let mut upstreams = Vec::new();
    let mut downstreams = Vec::new();

    // Get all intentions where this service is the source (upstreams)
    let source_intentions = ca_service.match_intentions("source", &service_name);
    for intention in &source_intentions {
        upstreams.push(ServiceTopologySummary {
            name: intention.destination_name.clone(),
            datacenter: dc.clone(),
            namespace: "default".to_string(),
            intention: ServiceTopologyIntention {
                allowed: intention.action == crate::connect_ca::IntentionAction::Allow,
                has_permissions: !intention.permissions.is_empty(),
                external_source: String::new(),
            },
        });
    }

    // Get all intentions where this service is the destination (downstreams)
    let dest_intentions = ca_service.match_intentions("destination", &service_name);
    for intention in &dest_intentions {
        downstreams.push(ServiceTopologySummary {
            name: intention.source_name.clone(),
            datacenter: dc.clone(),
            namespace: "default".to_string(),
            intention: ServiceTopologyIntention {
                allowed: intention.action == crate::connect_ca::IntentionAction::Allow,
                has_permissions: !intention.permissions.is_empty(),
                external_source: String::new(),
            },
        });
    }

    // Also check proxy config for upstream dependencies
    for (_key, data) in naming_store.scan_ns(crate::namespace::DEFAULT_NAMESPACE) {
        if let Ok(reg) = serde_json::from_slice::<AgentServiceRegistration>(&data)
            && reg.kind.as_deref() == Some("connect-proxy")
            && let Some(ref proxy) = reg.proxy
        {
            let dest = proxy
                .get("DestinationServiceName")
                .or_else(|| proxy.get("destination_service_name"))
                .and_then(|v| v.as_str());
            if dest == Some(&service_name)
                && let Some(upstream_arr) = proxy
                    .get("Upstreams")
                    .or_else(|| proxy.get("upstreams"))
                    .and_then(|v| v.as_array())
            {
                for upstream in upstream_arr {
                    let upstream_name = upstream
                        .get("DestinationName")
                        .or_else(|| upstream.get("destination_name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if !upstream_name.is_empty()
                        && !upstreams.iter().any(|u| u.name == upstream_name)
                    {
                        upstreams.push(ServiceTopologySummary {
                            name: upstream_name,
                            datacenter: dc.clone(),
                            namespace: "default".to_string(),
                            intention: ServiceTopologyIntention {
                                allowed: true,
                                has_permissions: false,
                                external_source: String::new(),
                            },
                        });
                    }
                }
            }
        }
    }

    let protocol = query.kind.as_deref().unwrap_or("tcp").to_string();

    let topology = ServiceTopology {
        protocol,
        transparent_proxy: false,
        upstreams,
        downstreams,
        filtered_by_acls: false,
    };

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
    consul_ok(&meta).json(topology)
}

/// GET /v1/internal/ui/metrics-proxy/{path:.*} - Proxy metrics requests
///
/// Consul proxies to an external metrics provider (e.g., Prometheus).
/// Batata's metrics are available at the main server's `/prometheus` endpoint.
/// This proxy returns a redirect to the main server's metrics endpoint.
pub async fn ui_metrics_proxy(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Operator, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    // Return a helpful JSON response pointing to the actual metrics endpoint
    let main_port = dc_config.main_port;
    HttpResponse::Ok().json(serde_json::json!({
        "error": null,
        "message": "Metrics available at the main server's /prometheus endpoint",
        "metrics_url": format!("http://localhost:{}/nacos/prometheus", main_port),
    }))
}

// ============================================================================
// Federation State Helpers
// ============================================================================

/// Collect mesh-gateway service instances as JSON values for federation state
fn collect_mesh_gateways(
    naming_store: &ConsulNamingStore,
    datacenter: &str,
) -> Vec<serde_json::Value> {
    let mut gateways = Vec::new();

    for (_key, data) in naming_store.scan_ns(crate::namespace::DEFAULT_NAMESPACE) {
        if let Ok(reg) = serde_json::from_slice::<AgentServiceRegistration>(&data)
            && reg.kind.as_deref() == Some("mesh-gateway")
        {
            let ip = reg.effective_address();
            let port = reg.effective_port();
            let svc_id = reg.service_id();
            let node_name = format!("node-{}", ip.replace('.', "-"));
            gateways.push(serde_json::json!({
                "WAN": { "Address": ip, "Port": port },
                "LAN": { "Address": ip, "Port": port },
                "Service": {
                    "ID": svc_id,
                    "Service": reg.name,
                    "Address": ip,
                    "Port": port,
                    "Meta": {},
                    "Datacenter": datacenter
                },
                "Node": {
                    "Node": node_name,
                    "Address": ip,
                    "Datacenter": datacenter
                }
            }));
        }
    }

    gateways
}

// ============================================================================
// Federation State Handlers
// ============================================================================

/// GET /v1/internal/federation-states - List federation states
pub async fn federation_state_list(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    naming_store: web::Data<ConsulNamingStore>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Operator, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let mesh_gateways = collect_mesh_gateways(&naming_store, &dc_config.datacenter);

    let state = FederationState {
        datacenter: dc_config.datacenter.clone(),
        mesh_gateways,
        primary_datacenter: dc_config.primary_datacenter.clone(),
        primary_modifyindex: 1,
    };

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
    consul_ok(&meta).json(vec![state])
}

/// GET /v1/internal/federation-states/mesh-gateways - List mesh gateway federation states
pub async fn federation_state_mesh_gateways(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    naming_store: web::Data<ConsulNamingStore>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Operator, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let mut gateways_by_dc: HashMap<String, Vec<serde_json::Value>> = HashMap::new();

    for (_key, data) in naming_store.scan_ns(crate::namespace::DEFAULT_NAMESPACE) {
        if let Ok(reg) = serde_json::from_slice::<AgentServiceRegistration>(&data)
            && reg.kind.as_deref() == Some("mesh-gateway")
        {
            let dc = dc_config.datacenter.clone();
            let entry = serde_json::json!({
                "Address": reg.effective_address(),
                "Port": reg.effective_port(),
                "Service": reg.name,
            });
            gateways_by_dc.entry(dc).or_default().push(entry);
        }
    }

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
    consul_ok(&meta).json(gateways_by_dc)
}

/// GET /v1/internal/federation-state/{dc} - Get federation state for a datacenter
pub async fn federation_state_get(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    naming_store: web::Data<ConsulNamingStore>,
    path: web::Path<String>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Operator, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let dc = path.into_inner();
    let mesh_gateways = if dc == dc_config.datacenter {
        collect_mesh_gateways(&naming_store, &dc)
    } else {
        Vec::new()
    };

    let state = FederationState {
        datacenter: dc,
        mesh_gateways,
        primary_datacenter: dc_config.primary_datacenter.clone(),
        primary_modifyindex: 1,
    };

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
    consul_ok(&meta).json(state)
}

// ============================================================================
// Service Virtual IP Handler
// ============================================================================

/// PUT /v1/internal/service-virtual-ip - Assign service virtual IPs
pub async fn assign_service_virtual_ip(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    naming_store: web::Data<ConsulNamingStore>,
    body: web::Json<AssignServiceVIPsRequest>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Operator, "", true)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let request = body.into_inner();
    let found = !naming_store
        .get_service_entries(crate::namespace::DEFAULT_NAMESPACE, &request.service_name)
        .is_empty();

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
    consul_ok(&meta).json(AssignServiceVIPsResponse {
        service_name: request.service_name,
        found,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_catalog_count_summary_serialization() {
        let summary = CatalogCountSummary {
            total: 10,
            passing: 8,
            warning: 1,
            critical: 1,
        };
        let json = serde_json::to_value(&summary).unwrap();
        assert_eq!(json["Total"], 10);
        assert_eq!(json["Passing"], 8);
    }

    #[test]
    fn test_federation_state_serialization() {
        let state = FederationState {
            datacenter: "dc1".to_string(),
            mesh_gateways: Vec::new(),
            primary_datacenter: "dc1".to_string(),
            primary_modifyindex: 1,
        };
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["Datacenter"], "dc1");
        assert_eq!(json["PrimaryDatacenter"], "dc1");
    }

    #[test]
    fn test_assign_vip_response() {
        let resp = AssignServiceVIPsResponse {
            service_name: "web".to_string(),
            found: false,
        };
        let json = serde_json::to_value(&resp).unwrap();
        assert_eq!(json["ServiceName"], "web");
        assert_eq!(json["Found"], false);
    }

    #[test]
    fn test_service_topology_serialization() {
        let topology = ServiceTopology {
            protocol: "http".to_string(),
            transparent_proxy: false,
            upstreams: Vec::new(),
            downstreams: Vec::new(),
            filtered_by_acls: false,
        };
        let json = serde_json::to_value(&topology).unwrap();
        assert_eq!(json["Protocol"], "http");
        assert_eq!(json["FilteredByACLs"], false);
    }

    #[test]
    fn test_ui_node_serialization() {
        let node = UINode {
            id: "test-id".to_string(),
            node: "node-1".to_string(),
            address: "10.0.0.1".to_string(),
            tagged_addresses: HashMap::new(),
            meta: HashMap::new(),
            services: vec![],
            checks: vec![],
        };
        let json = serde_json::to_value(&node).unwrap();
        assert_eq!(json["ID"], "test-id");
        assert_eq!(json["Node"], "node-1");
        assert_eq!(json["Address"], "10.0.0.1");
        assert!(json["Services"].is_array());
        assert!(json["Checks"].is_array());
    }

    #[test]
    fn test_ui_node_with_meta() {
        let node = UINode {
            id: uuid::Uuid::new_v4().to_string(),
            node: "member-node-1".to_string(),
            address: "192.168.1.100".to_string(),
            tagged_addresses: HashMap::from([("lan".to_string(), "192.168.1.100".to_string())]),
            meta: HashMap::from([("consul-version".to_string(), "2.1.1".to_string())]),
            services: vec![],
            checks: vec![],
        };
        let json = serde_json::to_value(&node).unwrap();
        assert_eq!(json["Node"], "member-node-1");
        let tagged = json["TaggedAddresses"].as_object().unwrap();
        assert_eq!(tagged["lan"], "192.168.1.100");
        let meta = json["Meta"].as_object().unwrap();
        assert_eq!(meta["consul-version"], "2.1.1");
    }
}
