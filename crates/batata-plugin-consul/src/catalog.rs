// Consul Catalog API HTTP handlers
// Implements Consul-compatible service catalog endpoints

use std::collections::HashMap;
use std::sync::Arc;

use actix_web::{HttpRequest, HttpResponse, web};
use serde::{Deserialize, Serialize};

use crate::acl::{AclService, ListAclFilter, ResourceType};
use crate::config_entry::ConsulConfigEntryService;
use crate::constants::CF_CONSUL_CATALOG;
use crate::consul_meta::{ConsulResponseMeta, consul_ok};
use crate::index_provider::{ConsulIndexProvider, ConsulTable};
use crate::plugin::{standalone_delete, standalone_put};
use crate::raft::{ConsulRaftRequest, ConsulRaftResponse, ConsulRaftWriter};
use rocksdb::DB;

/// Handle blocking query wait if `index` query parameter is set.
async fn maybe_block(index_provider: &ConsulIndexProvider, index: Option<u64>, wait: Option<&str>) {
    if let Some(target_index) = index {
        let timeout = wait.and_then(ConsulIndexProvider::parse_wait_duration);
        index_provider
            .wait_for_change(ConsulTable::Catalog, target_index, timeout)
            .await;
    }
}

/// Service-scoped blocking wait for `/v1/catalog/service/{name}`.
async fn maybe_block_service(
    index_provider: &ConsulIndexProvider,
    service: &str,
    index: Option<u64>,
    wait: Option<&str>,
) {
    if let Some(target_index) = index {
        let timeout = wait.and_then(ConsulIndexProvider::parse_wait_duration);
        index_provider
            .wait_for_catalog_service_change(service, target_index, timeout)
            .await;
    }
}
use crate::model::{AgentService, ConsulDatacenterConfig, ConsulError, ConsulErrorBody, Weights};

// ============================================================================
// Catalog Models
// ============================================================================

/// Catalog service entry (response for /v1/catalog/service/:service)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CatalogService {
    #[serde(rename = "ID")]
    /// The `id` field.
    pub id: String,

    /// The `node` field.
    pub node: String,

    /// The `address` field.
    pub address: String,

    /// The `datacenter` field.
    pub datacenter: String,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `tagged_addresses` field.
    pub tagged_addresses: Option<HashMap<String, String>>,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `node_meta` field.
    pub node_meta: Option<HashMap<String, String>>,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `service_kind` field.
    pub service_kind: Option<String>,

    #[serde(rename = "ServiceID")]
    /// The `service_id` field.
    pub service_id: String,

    /// The `service_name` field.
    pub service_name: String,

    /// Consul always returns `[]` for empty tags, never `null`.
    #[serde(default)]
    pub service_tags: Vec<String>,

    /// The `service_address` field.
    pub service_address: String,

    /// The `service_weights` field.
    pub service_weights: Weights,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `service_meta` field.
    pub service_meta: Option<HashMap<String, String>>,

    /// The `service_port` field.
    pub service_port: u16,

    /// The `service_enable_tag_override` field.
    pub service_enable_tag_override: bool,

    /// Proxy configuration (populated when MergeCentralConfig is requested
    /// or when the service registers as `connect-proxy`/`mesh-gateway`).
    /// Matches Consul's `NodeService.Proxy` JSON shape.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_proxy: Option<serde_json::Value>,

    /// Connect configuration for service-mesh-enabled services.
    /// Matches Consul's `NodeService.Connect` JSON shape.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_connect: Option<serde_json::Value>,

    /// The `create_index` field.
    pub create_index: u64,

    /// The `modify_index` field.
    pub modify_index: u64,
}

/// Apply central config (service-defaults + proxy-defaults) onto a CatalogService.
///
/// Mirrors Consul's `agent/configentry.MergeServiceConfig()` semantics:
/// - Proxy.Config merged from proxy-defaults.config + service-defaults.config
/// - Proxy.MeshGateway.Mode: service override takes precedence
/// - Proxy.Mode: service override takes precedence
/// - Proxy.TransparentProxy: merged per-field
/// - Proxy.Expose: merged
/// - Proxy.AccessLogs: merged
/// - Proxy.EnvoyExtensions: from defaults
///
/// The merged result is written to `svc.service_proxy` as a JSON object that
/// matches Consul's wire format.
pub fn apply_central_config(
    svc: &mut CatalogService,
    service_defaults: Option<&crate::config_entry::ConfigEntry>,
    proxy_defaults: Option<&crate::config_entry::ConfigEntry>,
) {
    // Start from the existing service_proxy JSON (if any), or an empty object.
    let mut proxy = svc
        .service_proxy
        .clone()
        .unwrap_or_else(|| serde_json::json!({}));

    // `Proxy` comes from an unvalidated service registration. A non-object
    // value must not panic here: even with `panic = "unwind"`, a malformed
    // registration must not turn into a handler panic. Skip the merge
    // and preserve the original value instead of silently discarding it.
    let Some(proxy_obj) = proxy.as_object_mut() else {
        tracing::warn!(
            service = %svc.service_name,
            "skipping central-config merge: Service.Proxy is not a JSON object"
        );
        return;
    };

    // Merge proxy-defaults first (lower precedence).
    if let Some(pd) = proxy_defaults {
        merge_proxy_extra(proxy_obj, &pd.extra);
    }
    // Then service-defaults (higher precedence).
    if let Some(sd) = service_defaults {
        merge_proxy_extra(proxy_obj, &sd.extra);
    }

    svc.service_proxy = Some(proxy);
}

/// Merge selected fields from a config entry's extra map into a proxy object.
///
/// The fields mirror Consul's ServiceConfigResponse shape:
///   Config, Expose, AccessLogs, EnvoyExtensions, MeshGateway,
///   Mode, TransparentProxy, MutualTLSMode
pub fn merge_proxy_extra(
    proxy: &mut serde_json::Map<String, serde_json::Value>,
    extra: &HashMap<String, serde_json::Value>,
) {
    // "Config" merges at the key level (deep merge of maps)
    if let Some(cfg) = extra.get("Config").or_else(|| extra.get("config")) {
        let dest = proxy
            .entry("Config".to_string())
            .or_insert(serde_json::json!({}));
        if let (Some(dest_map), Some(src_map)) = (dest.as_object_mut(), cfg.as_object()) {
            for (k, v) in src_map {
                dest_map.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }

    // Pass-through fields: only set if not already set (service override wins)
    for field in [
        "Expose",
        "AccessLogs",
        "EnvoyExtensions",
        "MeshGateway",
        "Mode",
        "TransparentProxy",
        "MutualTLSMode",
        "Upstreams",
    ] {
        let lower = field.to_lowercase();
        if let Some(v) = extra.get(field).or_else(|| extra.get(lower.as_str())) {
            proxy.entry(field.to_string()).or_insert_with(|| v.clone());
        }
    }
}

impl CatalogService {
    /// Create from an AgentServiceRegistration
    pub fn from_registration(
        reg: &crate::model::AgentServiceRegistration,
        node_name: &str,
        node_id: &str,
        datacenter: &str,
        index: u64,
    ) -> Self {
        let ip = reg.effective_address();

        // Use the actual node name from the catalog service
        let instance_node = node_name.to_string();

        // Filter out internal metadata keys for service_meta
        let service_meta: Option<HashMap<String, String>> = reg.meta.as_ref().map(|m| {
            m.iter()
                .filter(|(k, _)| !k.starts_with("consul_") && k.as_str() != "enable_tag_override")
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        });
        let service_meta = service_meta.filter(|m| !m.is_empty());

        let weight = reg.weight().max(1.0) as i32;

        Self {
            id: node_id.to_string(),
            node: instance_node,
            address: ip.clone(),
            datacenter: datacenter.to_string(),
            tagged_addresses: None,
            node_meta: None,
            service_kind: reg.kind.clone(),
            service_id: reg.service_id(),
            service_name: reg.name.clone(),
            service_tags: reg.tags.clone().unwrap_or_default(),
            service_address: ip,
            service_weights: reg.weights.clone().unwrap_or(Weights {
                passing: weight,
                warning: 1,
            }),
            service_meta,
            service_port: reg.effective_port(),
            service_enable_tag_override: reg.enable_tag_override.unwrap_or(false),
            service_proxy: reg.proxy.clone(),
            service_connect: reg.connect.clone(),
            create_index: index,
            modify_index: index,
        }
    }
}

/// Catalog node entry
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CatalogNode {
    #[serde(rename = "ID")]
    /// The `id` field.
    pub id: String,

    /// The `node` field.
    pub node: String,

    /// The `address` field.
    pub address: String,

    /// The `datacenter` field.
    pub datacenter: String,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `tagged_addresses` field.
    pub tagged_addresses: Option<HashMap<String, String>>,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `meta` field.
    pub meta: Option<HashMap<String, String>>,

    /// The `create_index` field.
    pub create_index: u64,

    /// The `modify_index` field.
    pub modify_index: u64,
}

/// Service kind
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ServiceKind {
    /// The `Typical` variant.
    Typical,
    /// The `ConnectProxy` variant.
    ConnectProxy,
    /// The `ConnectGateway` variant.
    ConnectGateway,
    /// The `ConnectSidecar` variant.
    ConnectSidecar,
    /// The `TerminatingGateway` variant.
    TerminatingGateway,
    /// The `IngressGateway` variant.
    IngressGateway,
    /// The `MeshGateway` variant.
    MeshGateway,
    /// The `ApiGateway` variant.
    ApiGateway,
    /// The `ConnectNative` variant.
    ConnectNative,
}

/// Gateway configuration
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub struct GatewayConfig {
    /// The `associated_service_count` field.
    pub associated_service_count: i32,
}

/// Gateway-service association entry (response for /v1/catalog/gateway-services/:gateway)
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct GatewayServiceEntry {
    /// The `gateway` field.
    pub gateway: GatewayServiceName,
    /// The `service` field.
    pub service: GatewayServiceName,
    /// The `gateway_kind` field.
    pub gateway_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `port` field.
    pub port: Option<i32>,
    /// The `protocol` field.
    pub protocol: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `hosts` field.
    pub hosts: Option<Vec<String>>,
    /// The `from_wildcard` field.
    pub from_wildcard: bool,
    /// The `create_index` field.
    pub create_index: u64,
    /// The `modify_index` field.
    pub modify_index: u64,
}

/// Service name within a gateway service entry
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct GatewayServiceName {
    /// The `name` field.
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `namespace` field.
    pub namespace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `partition` field.
    pub partition: Option<String>,
}

/// Service summary for UI
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ServiceSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `kind` field.
    pub kind: Option<ServiceKind>,

    /// The `name` field.
    pub name: String,

    /// The `datacenter` field.
    pub datacenter: String,

    /// The `tags` field.
    pub tags: Vec<String>,

    /// The `nodes` field.
    pub nodes: Vec<String>,

    /// The `external_sources` field.
    pub external_sources: Vec<String>,

    /// The `instance_count` field.
    pub instance_count: i32,

    /// The `checks_passing` field.
    pub checks_passing: i32,

    /// The `checks_warning` field.
    pub checks_warning: i32,

    /// The `checks_critical` field.
    pub checks_critical: i32,

    /// The `gateway_config` field.
    pub gateway_config: GatewayConfig,

    /// The `transparent_proxy` field.
    pub transparent_proxy: bool,
}

/// Service listing summary for UI (extends ServiceSummary)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceListingSummary {
    #[serde(flatten)]
    /// The `service_summary` field.
    pub service_summary: ServiceSummary,

    #[serde(rename = "ConnectedWithProxy")]
    /// The `connected_with_proxy` field.
    pub connected_with_proxy: bool,

    #[serde(rename = "ConnectedWithGateway")]
    /// The `connected_with_gateway` field.
    pub connected_with_gateway: bool,
}

/// Node detail with services
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct NodeServices {
    /// The `node` field.
    pub node: CatalogNode,

    /// The `services` field.
    pub services: HashMap<String, AgentService>,
}

/// Node detail with services as array (for /v1/catalog/node-services/:node)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct NodeServiceList {
    /// The `node` field.
    pub node: CatalogNode,

    /// The `services` field.
    pub services: Vec<AgentService>,
}

/// Catalog registration request
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CatalogRegistration {
    #[serde(rename = "ID", skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<String>,

    /// The `node` field.
    pub node: String,

    /// The `address` field.
    pub address: String,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `datacenter` field.
    pub datacenter: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `tagged_addresses` field.
    pub tagged_addresses: Option<HashMap<String, String>>,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `node_meta` field.
    pub node_meta: Option<HashMap<String, String>>,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `service` field.
    pub service: Option<CatalogServiceRegistration>,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `check` field.
    pub check: Option<CatalogCheck>,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `checks` field.
    pub checks: Option<Vec<CatalogCheck>>,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `skip_node_update` field.
    pub skip_node_update: Option<bool>,
}

/// Service registration in catalog
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CatalogServiceRegistration {
    #[serde(rename = "ID", skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<String>,

    /// The `service` field.
    pub service: String,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `tags` field.
    pub tags: Option<Vec<String>>,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `address` field.
    pub address: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `meta` field.
    pub meta: Option<HashMap<String, String>>,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `port` field.
    pub port: Option<u16>,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `weights` field.
    pub weights: Option<Weights>,
}

/// Check in catalog registration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CatalogCheck {
    #[serde(rename = "CheckID", skip_serializing_if = "Option::is_none")]
    /// The `check_id` field.
    pub check_id: Option<String>,

    /// The `name` field.
    pub name: String,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `status` field.
    pub status: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `notes` field.
    pub notes: Option<String>,

    #[serde(rename = "ServiceID", skip_serializing_if = "Option::is_none")]
    /// The `service_id` field.
    pub service_id: Option<String>,
}

/// Catalog deregistration request
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CatalogDeregistration {
    /// The `node` field.
    pub node: String,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `datacenter` field.
    pub datacenter: Option<String>,

    #[serde(rename = "CheckID", skip_serializing_if = "Option::is_none")]
    /// The `check_id` field.
    pub check_id: Option<String>,

    #[serde(rename = "ServiceID", skip_serializing_if = "Option::is_none")]
    /// The `service_id` field.
    pub service_id: Option<String>,
}

/// Query parameters for catalog endpoints
#[derive(Debug, Clone, Deserialize, Default)]
pub struct CatalogQueryParams {
    /// Filter by tag
    pub tag: Option<String>,

    /// Datacenter
    pub dc: Option<String>,

    /// Namespace (Enterprise)
    pub ns: Option<String>,

    /// Node metadata filter
    pub node_meta: Option<String>,

    /// Filter expression
    pub filter: Option<String>,

    /// Near node for sorting
    pub near: Option<String>,

    /// Cluster peering name for cross-peer queries
    #[serde(alias = "peer-name")]
    pub peer_name: Option<String>,

    /// Sameness group name (locality-aware service lookup)
    #[serde(alias = "sameness-group")]
    pub sameness_group: Option<String>,

    /// Merge service-defaults/proxy-defaults from config entries
    #[serde(alias = "merge-central-config")]
    pub merge_central_config: Option<bool>,

    /// Blocking query: minimum index to wait for (X-Consul-Index)
    pub index: Option<u64>,

    /// Blocking query: maximum wait time (e.g. "5m", "30s")
    pub wait: Option<String>,
}

// ============================================================================
// Consul Catalog Service
// ============================================================================

/// Metadata key carrying the node a registered service belongs to.
///
/// `AgentServiceRegistration` has no node field, so catalog registrations
/// keep it here. Keys prefixed with `consul_` are stripped from every API
/// response (see `AgentService::from` / `CatalogService::from_registration`),
/// so it stays internal bookkeeping.
pub const NODE_NAME_META_KEY: &str = "consul_node_name";

/// Resolve the Consul node a registered service lives on.
///
/// Precedence: the recorded node name, then the address-derived name used for
/// services registered straight through the agent API.
fn node_of(reg: &crate::model::AgentServiceRegistration) -> String {
    let ip = reg.effective_address();
    reg.meta
        .as_ref()
        .and_then(|m| m.get(NODE_NAME_META_KEY))
        .map(|n| n.trim())
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| derived_node_name(&ip))
}

/// Node name implied by an address when nothing was recorded explicitly.
fn derived_node_name(ip: &str) -> String {
    format!("node-{}", ip.replace('.', "-"))
}

/// Whether a registered service lives on `node`.
///
/// Services registered before the node name was recorded are still reachable
/// under their address-derived name, so both spellings resolve.
fn node_matches(reg: &crate::model::AgentServiceRegistration, node: &str) -> bool {
    let ip = reg.effective_address();
    node_of(reg) == node || derived_node_name(&ip) == node || ip == node
}

/// Minimal Raft surface needed by catalog write handlers.
///
/// The trait exists so route/service tests can record the exact requests the
/// handlers emit without booting an openraft cluster. Production uses
/// `ConsulRaftWriter`; every write is replayed by the FSM on all nodes.
#[async_trait::async_trait]
pub trait CatalogRaftSink: Send + Sync {
    /// Propose one Consul request and return the replicated response.
    async fn write(&self, request: ConsulRaftRequest) -> Result<ConsulRaftResponse, String>;
    /// Whether this node can accept linearizable reads.
    fn is_leader(&self) -> bool;
    /// Address of the current leader, when known.
    fn leader_addr(&self) -> Option<String>;
    /// Wait until all commits known at call time are applied.
    async fn linearizable_read(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;
}

#[async_trait::async_trait]
impl CatalogRaftSink for ConsulRaftWriter {
    async fn write(&self, request: ConsulRaftRequest) -> Result<ConsulRaftResponse, String> {
        ConsulRaftWriter::write(self, request)
            .await
            .map_err(|e| e.to_string())
    }

    fn is_leader(&self) -> bool {
        self.is_leader()
    }

    fn leader_addr(&self) -> Option<String> {
        self.leader_addr()
    }

    async fn linearizable_read(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.linearizable_read().await
    }
}

/// Prebuilt catalog entry shared by standalone and Raft write paths.
struct PreparedCatalogRegistration {
    key: String,
    service_id: String,
    data: bytes::Bytes,
}

/// Consul Catalog service
/// Provides catalog operations using ConsulNamingStore as backend
#[derive(Clone)]
pub struct ConsulCatalogService {
    naming_store: Arc<crate::naming_store::ConsulNamingStore>,
    node_name: String,
    node_id: String,
    local_ip: String,
    datacenter: String,
    index_provider: ConsulIndexProvider,
    /// Optional Raft writer for cluster-mode replication. When present,
    /// catalog writes are authoritative only after the FSM applies them.
    raft_node: Option<Arc<dyn CatalogRaftSink>>,
    /// Persistent RocksDB for embedded standalone catalog writes.
    standalone_db: Option<Arc<DB>>,
}

impl ConsulCatalogService {
    /// The `new` associated function.
    pub fn new(naming_store: Arc<crate::naming_store::ConsulNamingStore>) -> Self {
        Self {
            naming_store,
            node_name: hostname::get()
                .map(|h| h.to_string_lossy().to_string())
                .unwrap_or_else(|_| "batata-node".to_string()),
            node_id: uuid::Uuid::new_v4().to_string(),
            local_ip: batata_api::local_ip(),
            datacenter: "dc1".to_string(),
            index_provider: ConsulIndexProvider::default(),
            raft_node: None,
            standalone_db: None,
        }
    }

    /// Create from ConsulDatacenterConfig (preferred -- uses stable node_id/node_name)
    pub fn with_dc_config(
        naming_store: Arc<crate::naming_store::ConsulNamingStore>,
        dc_config: &ConsulDatacenterConfig,
    ) -> Self {
        Self {
            naming_store,
            node_name: dc_config.node_name.clone(),
            node_id: dc_config.node_id.clone(),
            local_ip: batata_api::local_ip(),
            datacenter: dc_config.datacenter.clone(),
            index_provider: ConsulIndexProvider::default(),
            raft_node: None,
            standalone_db: None,
        }
    }

    /// Create a catalog service with Raft-replicated storage (cluster mode).
    pub fn with_raft(
        naming_store: Arc<crate::naming_store::ConsulNamingStore>,
        dc_config: &ConsulDatacenterConfig,
        raft_node: Arc<dyn CatalogRaftSink>,
    ) -> Self {
        Self {
            naming_store,
            node_name: dc_config.node_name.clone(),
            node_id: dc_config.node_id.clone(),
            local_ip: batata_api::local_ip(),
            datacenter: dc_config.datacenter.clone(),
            index_provider: ConsulIndexProvider::default(),
            raft_node: Some(raft_node),
            standalone_db: None,
        }
    }

    /// Attach persistent embedded RocksDB for standalone catalog writes.
    pub fn with_standalone_rocks(mut self, db: Arc<DB>) -> Self {
        self.standalone_db = Some(db);
        self
    }

    /// Remove one service in standalone mode from both memory and RocksDB.
    fn remove_standalone_service(&self, namespace: &str, service_id: &str) -> bool {
        let key = self
            .naming_store
            .find_key_by_service_id(namespace, service_id);
        let removed = self
            .naming_store
            .remove_by_service_id(namespace, service_id);
        if removed && let (Some(db), Some(key)) = (self.standalone_db.as_deref(), key) {
            standalone_delete(db, CF_CONSUL_CATALOG, &key);
        }
        removed
    }

    /// The `with_index_provider` method.
    pub fn with_index_provider(mut self, index_provider: ConsulIndexProvider) -> Self {
        self.index_provider = index_provider;
        self
    }

    /// Whether writes are replicated through Raft.
    pub fn is_cluster(&self) -> bool {
        self.raft_node.is_some()
    }

    async fn write_raft_request(
        raft: &Arc<dyn CatalogRaftSink>,
        request: ConsulRaftRequest,
    ) -> Result<(), String> {
        let response = raft.write(request).await?;
        if response.success {
            Ok(())
        } else {
            Err(response
                .message
                .unwrap_or_else(|| "Raft apply rejected the catalog write".to_string()))
        }
    }

    /// Register a service through the authoritative write path.
    ///
    /// Cluster mode proposes the entry (plus a stale-key deregistration on
    /// rename) and lets the FSM hook update every node's naming store.
    /// Standalone mode still writes the local store directly.
    pub async fn register_replicated(
        &self,
        registration: &CatalogRegistration,
        namespace: &str,
    ) -> Result<bool, String> {
        let Some(prepared) = self.prepare_registration(registration, namespace) else {
            return Ok(true);
        };
        let Some(ref raft) = self.raft_node else {
            let stale = self.naming_store.upsert_by_service_id(
                namespace,
                &prepared.key,
                &prepared.service_id,
                prepared.data.clone(),
            );
            if let Some(db) = self.standalone_db.as_deref() {
                if let Some(stale) = stale {
                    standalone_delete(db, CF_CONSUL_CATALOG, &stale);
                }
                standalone_put(db, CF_CONSUL_CATALOG, &prepared.key, &prepared.data);
            }
            return Ok(true);
        };

        let stale = self
            .naming_store
            .find_key_by_service_id(namespace, &prepared.service_id)
            .filter(|key| key != &prepared.key);
        if let Some(stale_key) = stale {
            Self::write_raft_request(
                raft,
                ConsulRaftRequest::CatalogDeregister { key: stale_key },
            )
            .await?;
        }
        let registration_json = String::from_utf8_lossy(&prepared.data).to_string();
        Self::write_raft_request(
            raft,
            ConsulRaftRequest::CatalogRegister {
                key: prepared.key,
                registration_json,
            },
        )
        .await?;
        Ok(true)
    }

    /// Deregister one service through the authoritative write path.
    pub async fn deregister_service_replicated(
        &self,
        namespace: &str,
        service_id: &str,
    ) -> Result<bool, String> {
        let key = self
            .naming_store
            .find_key_by_service_id(namespace, service_id);
        let Some(key) = key else {
            return Ok(false);
        };
        if let Some(ref raft) = self.raft_node {
            Self::write_raft_request(raft, ConsulRaftRequest::CatalogDeregister { key }).await?;
            Ok(true)
        } else {
            Ok(self.remove_standalone_service(namespace, service_id))
        }
    }

    /// Deregister every service owned by a node through Raft.
    pub async fn remove_node_services_replicated(
        &self,
        namespace: &str,
        node: &str,
    ) -> Result<Vec<String>, String> {
        let mut keys = Vec::new();
        let mut service_ids = Vec::new();
        for service_name in self.naming_store.service_names(namespace) {
            for entry_bytes in self
                .naming_store
                .get_service_entries(namespace, &service_name)
            {
                let Ok(reg) =
                    serde_json::from_slice::<crate::model::AgentServiceRegistration>(&entry_bytes)
                else {
                    continue;
                };
                if !node_matches(&reg, node) {
                    continue;
                }
                let service_id = reg.service_id();
                if let Some(key) = self
                    .naming_store
                    .find_key_by_service_id(namespace, &service_id)
                {
                    keys.push(key);
                    service_ids.push(service_id);
                }
            }
        }

        if let Some(ref raft) = self.raft_node {
            for key in keys {
                Self::write_raft_request(raft, ConsulRaftRequest::CatalogDeregister { key })
                    .await?;
            }
        } else {
            for (idx, service_id) in service_ids.iter().enumerate() {
                self.naming_store
                    .remove_by_service_id(namespace, service_id);
                if let Some(db) = self.standalone_db.as_deref() {
                    standalone_delete(db, CF_CONSUL_CATALOG, &keys[idx]);
                }
            }
        }
        Ok(service_ids)
    }

    /// Remove a check config through the same FSM path used by agent checks.
    pub async fn deregister_check_replicated(&self, check_key: &str) -> Result<(), String> {
        if let Some(ref raft) = self.raft_node {
            Self::write_raft_request(
                raft,
                ConsulRaftRequest::HealthCheckDeregister {
                    check_id: check_key.to_string(),
                },
            )
            .await?;
        }
        Ok(())
    }

    /// Advance the local watch index only for standalone writes. In cluster
    /// mode the FSM stamps the shared table index with the Raft log index.
    pub fn catalog_index_after_write(
        &self,
        index_provider: &ConsulIndexProvider,
        service: Option<&str>,
    ) -> u64 {
        if !self.is_cluster() {
            index_provider.increment_catalog_for_service(service);
        }
        index_provider.current_index(ConsulTable::Catalog)
    }

    /// Satisfy a linearizable read guarantee for `?consistent` mode.
    /// See `ConsulKVService::ensure_linearizable_read` for details. No-op
    /// on standalone. Returns `NotLeader` on follower so the handler can
    /// emit a 503 with leader hint.
    pub async fn ensure_linearizable_read(
        &self,
    ) -> Result<(), crate::consul_meta::LinearizableReadError> {
        let Some(ref raft) = self.raft_node else {
            return Ok(());
        };
        if !raft.is_leader() {
            return Err(crate::consul_meta::LinearizableReadError::NotLeader {
                leader_addr: raft.leader_addr(),
            });
        }
        raft.linearizable_read().await.map_err(|e| {
            crate::consul_meta::LinearizableReadError::Other(format!(
                "linearizable_read failed: {}",
                e
            ))
        })
    }

    /// Get all unique service names with their tags
    pub fn get_services(&self, namespace: &str) -> HashMap<String, Vec<String>> {
        self.naming_store.service_names_with_tags(namespace)
    }

    /// Get all instances for a service.
    ///
    /// `tag_filters` supports multiple tags with AND semantics (all must match),
    /// matching the original Consul behavior for `?tag=a&tag=b`.
    pub fn get_service_instances(
        &self,
        namespace: &str,
        service_name: &str,
        tag_filters: &[String],
    ) -> Vec<CatalogService> {
        let index = self.index_provider.current_index(ConsulTable::Catalog);
        self.naming_store
            .get_service_entries(namespace, service_name)
            .into_iter()
            .filter_map(|entry_bytes| {
                serde_json::from_slice::<crate::model::AgentServiceRegistration>(&entry_bytes).ok()
            })
            .filter(|reg| {
                if !tag_filters.is_empty() {
                    let service_tags = reg.tags.as_deref().unwrap_or_default();
                    tag_filters.iter().all(|t| service_tags.contains(t))
                } else {
                    true
                }
            })
            .map(|reg| {
                CatalogService::from_registration(
                    &reg,
                    &self.node_name,
                    &self.node_id,
                    &self.datacenter,
                    index,
                )
            })
            .collect()
    }

    /// Get all nodes (for simplicity, we return one node per unique IP)
    /// Get all catalog nodes.
    ///
    /// In Consul, nodes are a global concept — not scoped to a namespace.
    /// This scans all known namespaces to collect nodes from all registered services.
    /// The local node (from `dc_config`) is always included (matching Consul's
    /// Serf-based auto-registration).
    pub fn get_nodes(&self, _namespace: &str) -> Vec<CatalogNode> {
        let index = self.index_provider.current_index(ConsulTable::Catalog);
        let mut nodes: HashMap<String, CatalogNode> = HashMap::new();

        // Always include the local node (Consul registers itself via Serf)
        nodes.insert(
            self.node_name.clone(),
            CatalogNode {
                id: self.node_id.clone(),
                node: self.node_name.clone(),
                address: self.local_ip.clone(),
                datacenter: self.datacenter.clone(),
                tagged_addresses: None,
                meta: None,
                create_index: 1,
                modify_index: index,
            },
        );

        // Scan all namespaces to find nodes from registered services.
        // In Consul, nodes are global — not scoped to namespace.
        let all_ns = self.naming_store.all_namespaces();
        for ns in &all_ns {
            for service_name in self.naming_store.service_names(ns) {
                for entry_bytes in self.naming_store.get_service_entries(ns, &service_name) {
                    let Ok(reg) = serde_json::from_slice::<crate::model::AgentServiceRegistration>(
                        &entry_bytes,
                    ) else {
                        continue;
                    };
                    let ip = reg.effective_address();
                    if ip.is_empty() {
                        continue;
                    }
                    let node_name = node_of(&reg);
                    if let std::collections::hash_map::Entry::Vacant(e) =
                        nodes.entry(node_name.clone())
                    {
                        e.insert(CatalogNode {
                            // Use self node_id for local node, derive stable ID from name for others
                            id: if node_name == self.node_name {
                                self.node_id.clone()
                            } else {
                                use std::hash::{Hash, Hasher};
                                let mut hasher = std::hash::DefaultHasher::new();
                                node_name.hash(&mut hasher);
                                let h = hasher.finish();
                                format!(
                                    "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
                                    (h >> 32) as u32,
                                    (h >> 16) as u16,
                                    h as u16,
                                    0x4000u16 | ((h >> 48) as u16 & 0x0fff),
                                    h & 0xffffffffffff
                                )
                            },
                            node: node_name,
                            address: ip,
                            datacenter: self.datacenter.clone(),
                            tagged_addresses: None,
                            meta: None,
                            create_index: index,
                            modify_index: index,
                        });
                    }
                }
            }
        }

        nodes.into_values().collect()
    }

    /// Canonical node dump: one entry per catalog node with the services
    /// registered on it, ordered by node name.
    ///
    /// Upstream Consul serves `/v1/internal/ui/nodes` from the catalog node
    /// dump (`agent/ui_endpoint.go:UINodes` -> `Internal.NodeDump`), not from
    /// Serf members. This keeps the UI node identity identical to
    /// `/v1/catalog/nodes`: names come from `get_nodes()` and services are
    /// grouped with the exact same `node_of()` rule used to build it.
    pub fn node_dump(&self) -> Vec<(CatalogNode, Vec<AgentService>)> {
        let mut nodes = self.get_nodes("");
        nodes.sort_by(|a, b| a.node.cmp(&b.node));

        let mut services_by_node: HashMap<String, Vec<AgentService>> = nodes
            .iter()
            .map(|node| (node.node.clone(), Vec::new()))
            .collect();

        for ns in self.naming_store.all_namespaces() {
            for service_name in self.naming_store.service_names(&ns) {
                for entry_bytes in self.naming_store.get_service_entries(&ns, &service_name) {
                    let Ok(reg) = serde_json::from_slice::<crate::model::AgentServiceRegistration>(
                        &entry_bytes,
                    ) else {
                        continue;
                    };
                    if let Some(services) = services_by_node.get_mut(&node_of(&reg)) {
                        services.push(AgentService::from(&reg));
                    }
                }
            }
        }

        nodes
            .into_iter()
            .map(|node| {
                let services = services_by_node.remove(&node.node).unwrap_or_default();
                (node, services)
            })
            .collect()
    }

    /// Get node details with services.
    ///
    /// Searches across all namespaces (nodes are global in Consul).
    /// Matches by: configured node_name, hostname, generated node name, or raw IP.
    pub fn get_node(&self, _namespace: &str, node_name: &str) -> Option<NodeServices> {
        let index = self.index_provider.current_index(ConsulTable::Catalog);
        let mut node: Option<CatalogNode> = None;
        let mut services: HashMap<String, AgentService> = HashMap::new();

        // Check if this is the local node
        let is_local_node = node_name == self.node_name;

        // Scan all namespaces (nodes are global, not scoped to namespace)
        for ns in self.naming_store.all_namespaces() {
            for service_name in self.naming_store.service_names(&ns) {
                for entry_bytes in self.naming_store.get_service_entries(&ns, &service_name) {
                    let Ok(reg) = serde_json::from_slice::<crate::model::AgentServiceRegistration>(
                        &entry_bytes,
                    ) else {
                        continue;
                    };
                    let ip = reg.effective_address();
                    // Match by: self.node_name, recorded node name, generated
                    // "node-{ip}", raw IP
                    if is_local_node || node_matches(&reg, node_name) {
                        if node.is_none() {
                            node = Some(CatalogNode {
                                id: self.node_id.clone(),
                                node: node_name.to_string(),
                                address: if is_local_node {
                                    self.local_ip.clone()
                                } else {
                                    ip
                                },
                                datacenter: self.datacenter.clone(),
                                tagged_addresses: None,
                                meta: None,
                                create_index: index,
                                modify_index: index,
                            });
                        }

                        let agent_service = AgentService::from(&reg);
                        services.insert(agent_service.id.clone(), agent_service);
                    }
                }
            }
        }

        // If local node name matches but no services found, still return the node
        if node.is_none() && is_local_node {
            node = Some(CatalogNode {
                id: self.node_id.clone(),
                node: node_name.to_string(),
                address: self.local_ip.clone(),
                datacenter: self.datacenter.clone(),
                tagged_addresses: None,
                meta: None,
                create_index: index,
                modify_index: index,
            });
        }

        node.map(|n| NodeServices { node: n, services })
    }

    /// Build the authoritative catalog entry without mutating local state.
    ///
    /// In cluster mode the request is proposed first and the FSM hook updates
    /// the local naming store only after the entry is committed.
    fn prepare_registration(
        &self,
        registration: &CatalogRegistration,
        namespace: &str,
    ) -> Option<PreparedCatalogRegistration> {
        let svc = registration.service.as_ref()?;
        let service_id = svc.id.clone().unwrap_or_else(|| svc.service.clone());
        let address = svc
            .address
            .clone()
            .unwrap_or_else(|| registration.address.clone());

        let mut reg = crate::model::AgentServiceRegistration {
            name: svc.service.clone(),
            id: Some(service_id.clone()),
            tags: svc.tags.clone(),
            address: Some(address),
            port: svc.port,
            meta: svc.meta.clone(),
            weights: svc.weights.clone(),
            check: None,
            checks: None,
            kind: None,
            proxy: None,
            connect: None,
            enable_tag_override: None,
            tagged_addresses: None,
            namespace: None,
            socket_path: None,
        };

        // Record the node so `/v1/catalog/nodes`, `/v1/catalog/node/<n>`
        // and node-scoped deregistration resolve to the name the caller
        // registered with, not an address-derived guess.
        if !registration.node.is_empty() {
            reg.meta
                .get_or_insert_with(Default::default)
                .insert(NODE_NAME_META_KEY.to_string(), registration.node.clone());
        }

        let data = bytes::Bytes::from(serde_json::to_vec(&reg).ok()?);
        let key =
            crate::naming_store::ConsulNamingStore::build_key(namespace, &svc.service, &service_id);
        Some(PreparedCatalogRegistration {
            key,
            service_id,
            data,
        })
    }

    /// Register a service via catalog in standalone mode.
    pub fn register(&self, registration: &CatalogRegistration, namespace: &str) -> bool {
        let Some(prepared) = self.prepare_registration(registration, namespace) else {
            // Bare node registration: upstream tracks nodes separately;
            // batata derives them from services and has nothing to store.
            return true;
        };
        let stale = self.naming_store.upsert_by_service_id(
            namespace,
            &prepared.key,
            &prepared.service_id,
            prepared.data.clone(),
        );
        if let Some(db) = self.standalone_db.as_deref() {
            if let Some(stale) = stale {
                standalone_delete(db, CF_CONSUL_CATALOG, &stale);
            }
            standalone_put(db, CF_CONSUL_CATALOG, &prepared.key, &prepared.data);
        }
        true
    }

    /// Deregister a service via catalog.
    ///
    /// Mirrors the precedence of Consul's `DeregisterRequest` handling
    /// (`Catalog.Deregister` → `FSM.applyDeregister`): a `ServiceID` wins over
    /// a `CheckID`, which wins over a bare node deregistration. Callers must
    /// therefore never fall through to the node branch when only a check was
    /// named — deleting the whole node would take every service down with it.
    pub fn deregister_service(&self, namespace: &str, service_id: &str) -> bool {
        self.remove_standalone_service(namespace, service_id)
    }

    /// Remove every service registered on `node`, returning their service IDs.
    ///
    /// Upstream drops the whole node along with its services and checks, so
    /// the caller is responsible for tearing the checks down too.
    pub fn remove_node_services(&self, namespace: &str, node: &str) -> Vec<String> {
        let mut removed = Vec::new();

        for service_name in self.naming_store.service_names(namespace) {
            for entry_bytes in self
                .naming_store
                .get_service_entries(namespace, &service_name)
            {
                let Ok(reg) =
                    serde_json::from_slice::<crate::model::AgentServiceRegistration>(&entry_bytes)
                else {
                    continue;
                };
                if node_matches(&reg, node) {
                    let service_id = reg.service_id();
                    if self.remove_standalone_service(namespace, &service_id) {
                        removed.push(service_id);
                    }
                }
            }
        }

        removed
    }

    /// Deregister a service via catalog.
    ///
    /// Kept for callers that only care about the service / node cases; use
    /// [`Self::deregister_service`] and [`Self::remove_node_services`] when
    /// the `CheckID` branch has to be distinguished.
    pub fn deregister(&self, deregistration: &CatalogDeregistration, namespace: &str) -> bool {
        if let Some(ref service_id) = deregistration.service_id {
            self.deregister_service(namespace, service_id)
        } else if deregistration.check_id.is_some() {
            // A check-only deregistration removes nothing from the catalog's
            // service view; the handler tears the check down instead.
            false
        } else {
            !self
                .remove_node_services(namespace, &deregistration.node)
                .is_empty()
        }
    }

    /// Get service summary for UI
    /// Returns a list of service summaries with health check information
    pub fn get_service_summary(&self, namespace: &str) -> Vec<ServiceListingSummary> {
        let mut summaries: Vec<ServiceListingSummary> = Vec::new();

        for service_name in self.naming_store.service_names(namespace) {
            let regs: Vec<crate::model::AgentServiceRegistration> = self
                .naming_store
                .get_service_entries(namespace, &service_name)
                .into_iter()
                .filter_map(|b| serde_json::from_slice(&b).ok())
                .collect();

            if regs.is_empty() {
                continue;
            }

            let mut all_tags: Vec<String> = Vec::new();
            let mut all_nodes: Vec<String> = Vec::new();
            let mut external_sources: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut checks_passing = 0;
            let checks_warning = 0;
            let mut checks_critical = 0;

            for reg in &regs {
                // Collect tags
                if let Some(ref tags) = reg.tags {
                    for tag in tags {
                        if !all_tags.contains(tag) {
                            all_tags.push(tag.clone());
                        }
                    }
                }

                // Collect nodes (unique)
                let ip = reg.effective_address();
                let node_name = format!("node-{}", ip.replace('.', "-"));
                if !all_nodes.contains(&node_name) {
                    all_nodes.push(node_name);
                }

                // Collect external sources from meta
                if let Some(ext) = reg
                    .meta
                    .as_ref()
                    .and_then(|m| m.get("external_source"))
                    .cloned()
                {
                    external_sources.insert(ext);
                }

                // Count health checks based on store health status
                if self
                    .naming_store
                    .is_healthy(&ip, reg.effective_port() as i32)
                {
                    checks_passing += 1;
                } else {
                    checks_critical += 1;
                }
            }

            // Detect service kind from registrations
            let kind = Self::detect_service_kind(&regs);
            let has_proxy = regs
                .iter()
                .any(|r| r.kind.as_deref() == Some("connect-proxy"));
            let has_connect = regs.iter().any(|r| {
                r.connect
                    .as_ref()
                    .and_then(|v| v.get("Native").and_then(|n| n.as_bool()))
                    .unwrap_or(false)
            });
            let transparent_proxy = regs.iter().any(|r| {
                r.proxy
                    .as_ref()
                    .and_then(|v| {
                        v.get("Mode")
                            .and_then(|m| m.as_str())
                            .map(|m| m == "transparent")
                    })
                    .unwrap_or(false)
            });

            summaries.push(ServiceListingSummary {
                service_summary: ServiceSummary {
                    kind,
                    name: service_name.clone(),
                    datacenter: self.datacenter.clone(),
                    tags: all_tags,
                    nodes: all_nodes,
                    external_sources: external_sources.into_iter().collect(),
                    instance_count: regs.len() as i32,
                    checks_passing,
                    checks_warning,
                    checks_critical,
                    gateway_config: GatewayConfig::default(),
                    transparent_proxy,
                },
                connected_with_proxy: has_proxy,
                connected_with_gateway: has_connect,
            });
        }

        // Sort by name for consistent output
        summaries.sort_by(|a, b| a.service_summary.name.cmp(&b.service_summary.name));

        summaries
    }

    /// Detect service kind from the first registration's kind field
    fn detect_service_kind(regs: &[crate::model::AgentServiceRegistration]) -> Option<ServiceKind> {
        for reg in regs {
            if let Some(ref kind_str) = reg.kind {
                return match kind_str.as_str() {
                    "connect-proxy" => Some(ServiceKind::ConnectProxy),
                    "mesh-gateway" => Some(ServiceKind::MeshGateway),
                    "ingress-gateway" => Some(ServiceKind::IngressGateway),
                    "terminating-gateway" => Some(ServiceKind::TerminatingGateway),
                    "api-gateway" => Some(ServiceKind::ApiGateway),
                    _ => None,
                };
            }
        }
        None
    }

    /// Get Connect-enabled service instances for a target service.
    /// Returns connect-proxy instances targeting this service, or native-connect instances.
    pub fn get_connect_service_instances(
        &self,
        namespace: &str,
        target_service: &str,
    ) -> Vec<CatalogService> {
        let index = self.index_provider.current_index(ConsulTable::Catalog);
        let mut results = Vec::new();

        for service_name in self.naming_store.service_names(namespace) {
            for entry_bytes in self
                .naming_store
                .get_service_entries(namespace, &service_name)
            {
                let Ok(reg) =
                    serde_json::from_slice::<crate::model::AgentServiceRegistration>(&entry_bytes)
                else {
                    continue;
                };
                if Self::is_connect_registration_for(&reg, target_service) {
                    results.push(CatalogService::from_registration(
                        &reg,
                        &self.node_name,
                        &self.node_id,
                        &self.datacenter,
                        index,
                    ));
                }
            }
        }

        results
    }

    /// Check if a registration is a Connect-enabled instance for the given target service.
    /// A service is Connect-enabled if:
    /// 1. It's a connect-proxy with DestinationServiceName matching the target
    /// 2. It has Connect.Native=true and the service name matches
    fn is_connect_registration_for(
        reg: &crate::model::AgentServiceRegistration,
        target_service: &str,
    ) -> bool {
        // Check if it's a connect-proxy targeting this service
        if reg.kind.as_deref() == Some("connect-proxy")
            && let Some(proxy_val) = &reg.proxy
            && let Some(dest) = proxy_val
                .get("DestinationServiceName")
                .or_else(|| proxy_val.get("destination_service_name"))
                .and_then(|v| v.as_str())
        {
            return dest == target_service;
        }

        // Check if it's a native Connect service with matching name
        if reg.name == target_service
            && let Some(connect_val) = &reg.connect
            && connect_val
                .get("Native")
                .or_else(|| connect_val.get("native"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        {
            return true;
        }

        false
    }

    /// Get gateway service entries from config entries (ingress-gateway, terminating-gateway)
    pub fn get_gateway_services_from_config(
        &self,
        gateway_name: &str,
        config_entry_service: &ConsulConfigEntryService,
    ) -> Vec<GatewayServiceEntry> {
        let mut entries = Vec::new();

        // Check ingress-gateway config entries
        if let Some(entry) = config_entry_service.get_entry("ingress-gateway", gateway_name) {
            entries.extend(Self::extract_gateway_services(
                gateway_name,
                "ingress-gateway",
                &entry.extra,
                entry.create_index,
                entry.modify_index,
            ));
        }

        // Check terminating-gateway config entries
        if let Some(entry) = config_entry_service.get_entry("terminating-gateway", gateway_name) {
            entries.extend(Self::extract_gateway_services(
                gateway_name,
                "terminating-gateway",
                &entry.extra,
                entry.create_index,
                entry.modify_index,
            ));
        }

        // Check api-gateway config entries
        if let Some(entry) = config_entry_service.get_entry("api-gateway", gateway_name) {
            entries.extend(Self::extract_gateway_services(
                gateway_name,
                "api-gateway",
                &entry.extra,
                entry.create_index,
                entry.modify_index,
            ));
        }

        entries
    }

    /// Extract service associations from a gateway config entry
    fn extract_gateway_services(
        gateway_name: &str,
        gateway_kind: &str,
        extra: &HashMap<String, serde_json::Value>,
        create_index: u64,
        modify_index: u64,
    ) -> Vec<GatewayServiceEntry> {
        let mut entries = Vec::new();

        // For ingress-gateway, services are in "Listeners[].Services[]"
        if gateway_kind == "ingress-gateway"
            && let Some(listeners) = extra.get("Listeners").and_then(|v| v.as_array())
        {
            for listener in listeners {
                let protocol = listener
                    .get("Protocol")
                    .and_then(|v| v.as_str())
                    .unwrap_or("tcp")
                    .to_string();
                let port = listener
                    .get("Port")
                    .and_then(|v| v.as_i64())
                    .map(|p| p as i32);

                if let Some(services) = listener.get("Services").and_then(|v| v.as_array()) {
                    for svc in services {
                        let svc_name = svc
                            .get("Name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        if svc_name.is_empty() {
                            continue;
                        }
                        let hosts: Option<Vec<String>> = svc
                            .get("Hosts")
                            .and_then(|v| serde_json::from_value(v.clone()).ok());
                        let from_wildcard = svc_name == "*";

                        entries.push(GatewayServiceEntry {
                            gateway: GatewayServiceName {
                                name: gateway_name.to_string(),
                                namespace: None,
                                partition: None,
                            },
                            service: GatewayServiceName {
                                name: svc_name,
                                namespace: None,
                                partition: None,
                            },
                            gateway_kind: gateway_kind.to_string(),
                            port,
                            protocol: protocol.clone(),
                            hosts,
                            from_wildcard,
                            create_index,
                            modify_index,
                        });
                    }
                }
            }
        }

        // For terminating-gateway, services are in "Services[]"
        if gateway_kind == "terminating-gateway"
            && let Some(services) = extra.get("Services").and_then(|v| v.as_array())
        {
            for svc in services {
                let svc_name = svc
                    .get("Name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if svc_name.is_empty() {
                    continue;
                }
                entries.push(GatewayServiceEntry {
                    gateway: GatewayServiceName {
                        name: gateway_name.to_string(),
                        namespace: None,
                        partition: None,
                    },
                    service: GatewayServiceName {
                        name: svc_name,
                        namespace: None,
                        partition: None,
                    },
                    gateway_kind: gateway_kind.to_string(),
                    port: None,
                    protocol: "tcp".to_string(),
                    hosts: None,
                    from_wildcard: false,
                    create_index,
                    modify_index,
                });
            }
        }

        // For api-gateway, services are in "Listeners[]"
        if gateway_kind == "api-gateway"
            && let Some(listeners) = extra.get("Listeners").and_then(|v| v.as_array())
        {
            for listener in listeners {
                let protocol = listener
                    .get("Protocol")
                    .and_then(|v| v.as_str())
                    .unwrap_or("tcp")
                    .to_string();
                let port = listener
                    .get("Port")
                    .and_then(|v| v.as_i64())
                    .map(|p| p as i32);
                let listener_name = listener
                    .get("Name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("default");

                entries.push(GatewayServiceEntry {
                    gateway: GatewayServiceName {
                        name: gateway_name.to_string(),
                        namespace: None,
                        partition: None,
                    },
                    service: GatewayServiceName {
                        name: listener_name.to_string(),
                        namespace: None,
                        partition: None,
                    },
                    gateway_kind: gateway_kind.to_string(),
                    port,
                    protocol,
                    hosts: None,
                    from_wildcard: false,
                    create_index,
                    modify_index,
                });
            }
        }

        entries
    }
}

// ============================================================================
// HTTP Handlers
// ============================================================================

/// GET /v1/catalog/services
/// Returns a list of all known services
pub async fn list_services(
    req: HttpRequest,
    catalog: web::Data<ConsulCatalogService>,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    query: web::Query<CatalogQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    // Upstream filters the service list per entry (`filterServices`): a token
    // with read on a subset of services sees only that subset. A supplied but
    // invalid/expired token still fails closed.
    let mut list_filter = ListAclFilter::new(&acl_service, &req).await;
    if list_filter.invalid_token() {
        crate::api_metrics::incr_endpoint("catalog_list_services", "error");
        return HttpResponse::Forbidden()
            .consul_error(ConsulError::new("ACL token not found, expired, or invalid"));
    }
    crate::api_metrics::incr_endpoint("catalog_list_services", "success");

    let dc = dc_config.resolve_dc(&query.dc);
    let namespace = dc_config.resolve_ns(&query.ns);

    // Handle blocking query wait
    maybe_block(&index_provider, query.index, query.wait.as_deref()).await;

    // Consistency is handled centrally by `ConsulReadConsistency` on the /v1
    // scope; no per-handler ReadIndex barrier is needed here.

    let mut services = catalog.get_services(&namespace);
    list_filter
        .retain_map(&mut services, ResourceType::Service)
        .await;
    let meta = list_filter.finish(ConsulResponseMeta::new(
        index_provider.current_index(ConsulTable::Catalog),
    ));
    consul_ok(&meta)
        .insert_header(("X-Consul-Effective-Datacenter", dc))
        .json(services)
}

/// GET /v1/catalog/service/:service
/// Returns the nodes providing a specific service
#[allow(clippy::too_many_arguments)]
pub async fn get_service(
    req: HttpRequest,
    catalog: web::Data<ConsulCatalogService>,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    path: web::Path<String>,
    query: web::Query<CatalogQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
    config_entry_service: web::Data<crate::config_entry::ConsulConfigEntryService>,
    coord_service: web::Data<crate::coordinate::ConsulCoordinateService>,
) -> HttpResponse {
    let service_name = path.into_inner();
    let namespace = dc_config.resolve_ns(&query.ns);
    let tag_filters = crate::consul_meta::parse_multi_param(&req, "tag");
    let dc = dc_config.resolve_dc(&query.dc);

    // peer-name and sameness-group are mutually exclusive (matches Consul)
    if query.peer_name.is_some() && query.sameness_group.is_some() {
        return HttpResponse::BadRequest().consul_error(ConsulError::new(
            "cannot specify both peer-name and sameness-group",
        ));
    }

    // Check ACL authorization for service read
    let authz = acl_service
        .authorize_request(&req, ResourceType::Service, &service_name, false)
        .await;
    if !authz.allowed {
        crate::api_metrics::incr_endpoint("catalog_get_service", "error");
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }
    crate::api_metrics::incr_endpoint("catalog_get_service", "success");

    // Cross-peer query: if peer-name is specified and the peer is not ACTIVE,
    // return empty (matches Consul's behavior of returning empty for
    // non-existent/dormant peers rather than 404).
    if let Some(ref peer) = query.peer_name {
        if !peer.is_empty() {
            // We only implement same-DC peering lookups; report empty for remote peers
            tracing::debug!(
                "catalog/service peer-name='{}' — cross-peer queries return empty \
                 until full peering catalog replication is implemented",
                peer
            );
            let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
            return consul_ok(&meta)
                .insert_header(("X-Consul-Effective-Datacenter", dc))
                .json(Vec::<CatalogService>::new());
        }
    }

    // Handle service-scoped blocking query wait
    maybe_block_service(
        &index_provider,
        &service_name,
        query.index,
        query.wait.as_deref(),
    )
    .await;

    // Consistency is handled centrally by `ConsulReadConsistency` on the /v1
    // scope; no per-handler ReadIndex barrier is needed here.

    let mut services = catalog.get_service_instances(&namespace, &service_name, &tag_filters);

    // Upstream `filterServiceNodes` drops instances on nodes the token cannot
    // read (`node:read`) after the service-level gate has passed.
    let mut list_filter = ListAclFilter::new(&acl_service, &req).await;
    list_filter
        .retain_vec(&mut services, ResourceType::Node, |svc| svc.node.as_str())
        .await;

    // Override datacenter with resolved DC from query params
    for svc in &mut services {
        svc.datacenter = dc.clone();
    }

    // Filter by node-meta
    let node_meta_filters = crate::consul_meta::parse_multi_param(&req, "node-meta");
    if !node_meta_filters.is_empty() {
        services.retain(|svc| {
            crate::consul_meta::matches_node_meta_filters(
                svc.node_meta.as_ref(),
                &node_meta_filters,
            )
        });
    }

    // WAN address translation: if client is from another DC and translation is
    // enabled, swap node Address to the WAN tagged address.
    if crate::consul_meta::should_translate_wan(
        &req,
        dc_config.translate_wan_addrs,
        &dc_config.datacenter,
        query.dc.as_deref(),
    ) {
        for svc in &mut services {
            svc.address =
                crate::consul_meta::translate_address(&svc.address, svc.tagged_addresses.as_ref());
        }
    }

    // merge-central-config: look up service-defaults and proxy-defaults from
    // config entries, and merge their fields into each service's ServiceProxy
    // field — matching Consul's agent/configentry.MergeServiceConfig() output.
    if query.merge_central_config.unwrap_or(false) {
        let service_defaults = config_entry_service.get_entry("service-defaults", &service_name);
        let proxy_defaults = config_entry_service.get_entry("proxy-defaults", "global");

        for svc in &mut services {
            apply_central_config(svc, service_defaults.as_ref(), proxy_defaults.as_ref());
        }
    }

    // Sort by estimated RTT from the `near` node (Consul ?near= parameter).
    if let Some(ref near_node) = query.near
        && !near_node.is_empty()
    {
        let near = if near_node == "_agent" {
            &dc_config.node_name
        } else {
            near_node.as_str()
        };
        services.sort_by(|a, b| {
            let rtt_a = coord_service.estimate_rtt(near, &a.node);
            let rtt_b = coord_service.estimate_rtt(near, &b.node);
            match (rtt_a, rtt_b) {
                (Some(ra), Some(rb)) => ra.partial_cmp(&rb).unwrap_or(std::cmp::Ordering::Equal),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            }
        });
    }

    let meta = list_filter.finish(ConsulResponseMeta::new(
        index_provider.current_index(ConsulTable::Catalog),
    ));
    if services.is_empty() {
        consul_ok(&meta)
            .insert_header(("X-Consul-Effective-Datacenter", dc))
            .json(Vec::<CatalogService>::new())
    } else {
        consul_ok(&meta)
            .insert_header(("X-Consul-Effective-Datacenter", dc))
            .json(services)
    }
}

/// GET /v1/catalog/nodes
/// Returns a list of all known nodes
pub async fn list_nodes(
    req: HttpRequest,
    catalog: web::Data<ConsulCatalogService>,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    query: web::Query<CatalogQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    // Upstream filters the node list per entry (`filterNodes`) by node:read.
    let mut list_filter = ListAclFilter::new(&acl_service, &req).await;
    if list_filter.invalid_token() {
        return HttpResponse::Forbidden()
            .consul_error(ConsulError::new("ACL token not found, expired, or invalid"));
    }

    let dc = dc_config.resolve_dc(&query.dc);
    let namespace = dc_config.resolve_ns(&query.ns);

    // Handle blocking query wait
    maybe_block(&index_provider, query.index, query.wait.as_deref()).await;

    let mut nodes = catalog.get_nodes(&namespace);

    // Override datacenter with resolved DC from query params
    for node in &mut nodes {
        node.datacenter = dc.clone();
    }

    // Filter by node-meta (supports multiple ?node-meta=key:value params)
    let node_meta_filters = crate::consul_meta::parse_multi_param(&req, "node-meta");
    if !node_meta_filters.is_empty() {
        nodes.retain(|node| {
            crate::consul_meta::matches_node_meta_filters(node.meta.as_ref(), &node_meta_filters)
        });
    }

    list_filter
        .retain_vec(&mut nodes, ResourceType::Node, |n| n.node.as_str())
        .await;
    let meta = list_filter.finish(ConsulResponseMeta::new(
        index_provider.current_index(ConsulTable::Catalog),
    ));
    consul_ok(&meta)
        .insert_header(("X-Consul-Effective-Datacenter", dc))
        .json(nodes)
}

/// GET /v1/catalog/node/:node
/// Returns the node's services
pub async fn get_node(
    req: HttpRequest,
    catalog: web::Data<ConsulCatalogService>,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    path: web::Path<String>,
    query: web::Query<CatalogQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let node_name = path.into_inner();
    let namespace = dc_config.resolve_ns(&query.ns);

    // Check ACL authorization for node read
    let authz = acl_service
        .authorize_request(&req, ResourceType::Node, &node_name, false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    // Handle blocking query wait
    maybe_block(&index_provider, query.index, query.wait.as_deref()).await;

    // Upstream `filterNodeServices` drops services the token cannot read.
    let mut list_filter = ListAclFilter::new(&acl_service, &req).await;
    let mut node_services = catalog.get_node(&namespace, &node_name);
    let mut removed = false;
    if let Some(ref mut ns) = node_services {
        let before = ns.services.len();
        list_filter
            .retain_map_by(&mut ns.services, ResourceType::Service, |_, svc| {
                svc.service.clone()
            })
            .await;
        removed = ns.services.len() < before;
    }
    if removed {
        list_filter.mark_removed();
    }
    let meta = list_filter.finish(ConsulResponseMeta::new(
        index_provider.current_index(ConsulTable::Catalog),
    ));
    // Consul returns 200 with null body when node not found (not 404)
    match node_services {
        Some(node_services) => consul_ok(&meta).json(node_services),
        None => consul_ok(&meta).json(serde_json::Value::Null),
    }
}

/// PUT /v1/catalog/register
/// Register a node, service, or check
pub async fn register(
    req: HttpRequest,
    catalog: web::Data<ConsulCatalogService>,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    query: web::Query<CatalogQueryParams>,
    body: web::Json<CatalogRegistration>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let namespace = dc_config.resolve_ns(&query.ns);
    let mut registration = body.into_inner();

    // Use resolved DC if registration doesn't specify one
    if registration.datacenter.is_none() {
        registration.datacenter = Some(dc_config.resolve_dc(&query.dc));
    }

    // Check ACL authorization for service write
    let service_name = registration
        .service
        .as_ref()
        .map(|s| s.service.as_str())
        .unwrap_or("");
    let authz = acl_service
        .authorize_request(&req, ResourceType::Service, service_name, true)
        .await;
    if !authz.allowed {
        crate::api_metrics::incr_endpoint("catalog_register", "error");
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    match catalog.register_replicated(&registration, &namespace).await {
        Ok(true) => {
            crate::api_metrics::incr_endpoint("catalog_register", "success");
            let idx = catalog.catalog_index_after_write(&index_provider, Some(service_name));
            let meta = ConsulResponseMeta::new(idx);
            consul_ok(&meta).json(true)
        }
        Ok(false) => {
            crate::api_metrics::incr_endpoint("catalog_register", "error");
            HttpResponse::InternalServerError()
                .consul_error(ConsulError::new("Registration failed"))
        }
        Err(e) => {
            crate::api_metrics::incr_endpoint("catalog_register", "error");
            HttpResponse::ServiceUnavailable()
                .consul_error(ConsulError::new(format!("Raft write failed: {}", e)))
        }
    }
}

/// Remove the checks owned by a service that was just dropped.
///
/// Consul drops a service's checks along with the service, whether the
/// removal came from an explicit deregistration or from a node going away.
async fn drop_service_checks(
    health_service: &crate::health::ConsulHealthService,
    service_id: &str,
) -> Result<(), String> {
    let check_index = health_service.check_index();
    if let Some((_, instance_key)) = check_index.lookup(service_id) {
        health_service
            .deregister_instance_checks_replicated(&instance_key)
            .await?;
    }
    check_index.remove(service_id);
    Ok(())
}

/// PUT /v1/catalog/deregister
/// Deregister a node, service, or check
pub async fn deregister(
    req: HttpRequest,
    catalog: web::Data<ConsulCatalogService>,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    health_service: web::Data<crate::health::ConsulHealthService>,
    query: web::Query<CatalogQueryParams>,
    body: web::Json<CatalogDeregistration>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let namespace = dc_config.resolve_ns(&query.ns);
    let deregistration = body.into_inner();

    // Check ACL authorization for service/node write
    let resource = deregistration
        .service_id
        .as_deref()
        .or(deregistration.check_id.as_deref())
        .or(Some(&deregistration.node))
        .unwrap_or("");
    let resource_type = if deregistration.service_id.is_some() {
        ResourceType::Service
    } else {
        ResourceType::Node
    };
    let authz = acl_service
        .authorize_request(&req, resource_type, resource, true)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    // Consul resolves a deregistration in a fixed order — service, then
    // check, then the whole node (FSM.applyDeregister). Collapsing the check
    // case into the node case would take every service on the node down.
    let outcome: Result<bool, String> = if let Some(ref service_id) = deregistration.service_id {
        match catalog
            .deregister_service_replicated(&namespace, service_id)
            .await
        {
            Ok(true) => match drop_service_checks(&health_service, service_id).await {
                Ok(()) => Ok(true),
                Err(e) => Err(e),
            },
            other => other,
        }
    } else if let Some(ref check_id) = deregistration.check_id {
        let check_key = health_service.check_key(check_id);
        match catalog.deregister_check_replicated(&check_key).await {
            Ok(()) => {
                health_service.registry().deregister_check(&check_key);
                health_service.check_index().remove_check(check_id);
                health_service.check_index().remove(check_id);
                Ok(true)
            }
            Err(e) => Err(e),
        }
    } else {
        match catalog
            .remove_node_services_replicated(&namespace, &deregistration.node)
            .await
        {
            Ok(removed) => {
                let mut result = Ok(!removed.is_empty());
                for service_id in &removed {
                    if let Err(e) = drop_service_checks(&health_service, service_id).await {
                        result = Err(e);
                        break;
                    }
                }
                result
            }
            Err(e) => Err(e),
        }
    };

    match outcome {
        Ok(true) => {
            let idx = catalog.catalog_index_after_write(&index_provider, None);
            let meta = ConsulResponseMeta::new(idx);
            consul_ok(&meta).json(true)
        }
        Ok(false) => {
            let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
            consul_ok(&meta).json(false)
        }
        Err(e) => HttpResponse::ServiceUnavailable()
            .consul_error(ConsulError::new(format!("Raft write failed: {}", e))),
    }
}

/// GET /v1/catalog/datacenters
/// Returns a list of all known datacenters, including those known from peering relationships
pub async fn list_datacenters(
    dc_config: web::Data<ConsulDatacenterConfig>,
    peering_service: web::Data<crate::peering::ConsulPeeringService>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let mut datacenters = vec![dc_config.datacenter.clone()];

    // Add datacenters known from peering relationships
    for peering in peering_service.list_peerings() {
        if !peering.remote.datacenter.is_empty()
            && !datacenters.contains(&peering.remote.datacenter)
        {
            datacenters.push(peering.remote.datacenter.clone());
        }
    }

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
    consul_ok(&meta).json(datacenters)
}

/// GET /v1/internal/ui/services
/// Returns service summary for UI
pub async fn ui_services(
    req: HttpRequest,
    catalog: web::Data<ConsulCatalogService>,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    query: web::Query<CatalogQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    // Check ACL authorization for service read
    let authz = acl_service
        .authorize_request(&req, ResourceType::Service, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    let namespace = dc_config.resolve_ns(&query.ns);
    let summaries = catalog.get_service_summary(&namespace);

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
    consul_ok(&meta).json(summaries)
}

/// GET /v1/catalog/connect/:service
/// Returns Connect-enabled service instances (connect-proxy targeting this service, or native connect)
pub async fn get_connect_service(
    req: HttpRequest,
    catalog: web::Data<ConsulCatalogService>,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    path: web::Path<String>,
    query: web::Query<CatalogQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let service_name = path.into_inner();
    let namespace = dc_config.resolve_ns(&query.ns);
    let dc = dc_config.resolve_dc(&query.dc);

    let authz = acl_service
        .authorize_request(&req, ResourceType::Service, &service_name, false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    // Handle blocking query wait
    maybe_block(&index_provider, query.index, query.wait.as_deref()).await;

    let mut services = catalog.get_connect_service_instances(&namespace, &service_name);

    // Override datacenter with resolved DC from query params
    for svc in &mut services {
        svc.datacenter = dc.clone();
    }

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
    consul_ok(&meta).json(services)
}

/// GET /v1/catalog/node-services/:node
/// Returns the services for a specific node (array format)
pub async fn get_node_services(
    req: HttpRequest,
    catalog: web::Data<ConsulCatalogService>,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    path: web::Path<String>,
    query: web::Query<CatalogQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let node_name = path.into_inner();
    let namespace = dc_config.resolve_ns(&query.ns);
    let dc = dc_config.resolve_dc(&query.dc);

    let authz = acl_service
        .authorize_request(&req, ResourceType::Node, &node_name, false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    // Handle blocking query wait
    maybe_block(&index_provider, query.index, query.wait.as_deref()).await;

    match catalog.get_node(&namespace, &node_name) {
        Some(node_services) => {
            let mut node = node_services.node;
            // Override datacenter with resolved DC from query params
            node.datacenter = dc;
            let list = NodeServiceList {
                node,
                services: node_services.services.into_values().collect(),
            };
            let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
            consul_ok(&meta).json(list)
        }
        // Consul returns 200 with null body when node not found (not 404)
        None => {
            let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
            consul_ok(&meta).json(serde_json::Value::Null)
        }
    }
}

/// GET /v1/catalog/gateway-services/:gateway
/// Returns services associated with a gateway (ingress, terminating, mesh, api)
pub async fn get_gateway_services(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    catalog: web::Data<ConsulCatalogService>,
    config_entry_service: web::Data<ConsulConfigEntryService>,
    path: web::Path<String>,
    query: web::Query<CatalogQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let gateway_name = path.into_inner();

    let authz = acl_service
        .authorize_request(&req, ResourceType::Service, &gateway_name, false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    // Handle blocking query wait
    maybe_block(&index_provider, query.index, query.wait.as_deref()).await;

    let gateway_services =
        catalog.get_gateway_services_from_config(&gateway_name, &config_entry_service);
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
    consul_ok(&meta).json(gateway_services)
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AgentServiceRegistration;
    use crate::naming_store::ConsulNamingStore;
    use batata_plugin::PluginNamingStore;

    fn make_store() -> Arc<ConsulNamingStore> {
        Arc::new(ConsulNamingStore::new())
    }

    fn register_reg(store: &ConsulNamingStore, reg: &AgentServiceRegistration) {
        let service_id = reg.service_id();
        let key = ConsulNamingStore::build_key(
            crate::namespace::DEFAULT_NAMESPACE,
            &reg.name,
            &service_id,
        );
        let data = bytes::Bytes::from(serde_json::to_vec(reg).unwrap());
        store.register(&key, data).unwrap();
    }

    /// Mutant check: restoring `proxy.as_object_mut().expect(...)` panics on
    /// this input. A malformed `Proxy` must be preserved and skipped, not abort.
    #[test]
    fn apply_central_config_skips_non_object_proxy() {
        let reg = simple_reg("web", "web-1", "127.0.0.1", 8080);
        let mut svc = CatalogService::from_registration(&reg, "node-1", "node-id", "dc1", 1);
        let invalid = serde_json::json!(42);
        svc.service_proxy = Some(invalid.clone());

        apply_central_config(&mut svc, None, None);

        assert_eq!(
            svc.service_proxy,
            Some(invalid),
            "the invalid proxy must be preserved, not overwritten"
        );
    }

    /// Success path: an object proxy is merged and written back. Guards against
    /// an "always bail out" mutant of the new check.
    #[test]
    fn apply_central_config_merges_object_proxy() {
        let reg = simple_reg("web", "web-1", "127.0.0.1", 8080);
        let mut svc = CatalogService::from_registration(&reg, "node-1", "node-id", "dc1", 1);
        svc.service_proxy = Some(serde_json::json!({"MeshGateway": {"Mode": "local"}}));

        apply_central_config(&mut svc, None, None);

        let proxy = svc.service_proxy.expect("proxy is still present");
        assert!(proxy.is_object());
        assert_eq!(proxy["MeshGateway"]["Mode"], "local");
    }

    fn simple_reg(name: &str, id: &str, ip: &str, port: u16) -> AgentServiceRegistration {
        AgentServiceRegistration {
            name: name.to_string(),
            id: Some(id.to_string()),
            tags: None,
            address: Some(ip.to_string()),
            port: Some(port),
            meta: None,
            weights: None,
            check: None,
            checks: None,
            kind: None,
            proxy: None,
            connect: None,
            enable_tag_override: None,
            tagged_addresses: None,
            namespace: None,
            ..Default::default()
        }
    }

    struct RecordingRaftSink {
        requests: std::sync::Mutex<Vec<ConsulRaftRequest>>,
        fail: bool,
        reject: bool,
    }

    impl RecordingRaftSink {
        fn new() -> Arc<Self> {
            Self::with_modes(false, false)
        }

        fn with_failure(fail: bool) -> Arc<Self> {
            Self::with_modes(fail, false)
        }

        fn with_rejection(reject: bool) -> Arc<Self> {
            Self::with_modes(false, reject)
        }

        fn with_modes(fail: bool, reject: bool) -> Arc<Self> {
            Arc::new(Self {
                requests: std::sync::Mutex::new(Vec::new()),
                fail,
                reject,
            })
        }

        fn requests(&self) -> Vec<ConsulRaftRequest> {
            self.requests.lock().expect("request log lock").clone()
        }
    }

    #[async_trait::async_trait]
    impl CatalogRaftSink for RecordingRaftSink {
        async fn write(&self, request: ConsulRaftRequest) -> Result<ConsulRaftResponse, String> {
            if self.fail {
                return Err("no leader".to_string());
            }
            if self.reject {
                return Ok(ConsulRaftResponse::failure("apply rejected".to_string()));
            }
            self.requests
                .lock()
                .expect("request log lock")
                .push(request);
            Ok(ConsulRaftResponse::success())
        }

        fn is_leader(&self) -> bool {
            true
        }

        fn leader_addr(&self) -> Option<String> {
            Some("127.0.0.1:8300".to_string())
        }

        async fn linearizable_read(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            Ok(())
        }
    }

    fn catalog_with_sink(
        store: Arc<ConsulNamingStore>,
        sink: Arc<dyn CatalogRaftSink>,
    ) -> ConsulCatalogService {
        let dc = ConsulDatacenterConfig::new("dc1".to_string());
        ConsulCatalogService::with_raft(store, &dc, sink)
            .with_index_provider(ConsulIndexProvider::default())
    }

    fn catalog_registration(service: &str, id: &str, node: &str) -> CatalogRegistration {
        CatalogRegistration {
            id: None,
            node: node.to_string(),
            address: "127.0.0.1".to_string(),
            datacenter: None,
            tagged_addresses: None,
            node_meta: None,
            service: Some(CatalogServiceRegistration {
                id: Some(id.to_string()),
                service: service.to_string(),
                tags: None,
                address: None,
                meta: None,
                port: None,
                weights: None,
            }),
            check: None,
            checks: None,
            skip_node_update: None,
        }
    }

    fn node_reg(name: &str, id: &str, node: &str) -> AgentServiceRegistration {
        let mut reg = simple_reg(name, id, "127.0.0.1", 8080);
        reg.meta
            .get_or_insert_with(Default::default)
            .insert(NODE_NAME_META_KEY.to_string(), node.to_string());
        reg
    }

    #[tokio::test]
    async fn catalog_register_proposes_without_local_prewrite() {
        let store = make_store();
        let sink = RecordingRaftSink::new();
        let catalog = catalog_with_sink(store.clone(), sink.clone());

        assert!(
            catalog
                .register_replicated(&catalog_registration("web", "web-1", "node-1"), "")
                .await
                .expect("register")
        );
        let requests = sink.requests();
        assert_eq!(requests.len(), 1);
        match &requests[0] {
            ConsulRaftRequest::CatalogRegister {
                key,
                registration_json,
            } => {
                assert_eq!(key, "default/web/web-1");
                assert!(registration_json.contains("\"Name\":\"web\""));
            }
            other => panic!("unexpected request: {other:?}"),
        }
        // The FSM hook, not the HTTP handler, owns the local store in cluster mode.
        assert!(store.find_key_by_service_id("", "web-1").is_none());
        assert!(catalog.is_cluster());
    }

    #[tokio::test]
    async fn catalog_rename_proposes_stale_deregister_before_register() {
        let store = make_store();
        register_reg(&store, &simple_reg("old", "web-1", "127.0.0.1", 8080));
        let sink = RecordingRaftSink::new();
        let catalog = catalog_with_sink(store, sink.clone());

        catalog
            .register_replicated(&catalog_registration("new", "web-1", "node-1"), "")
            .await
            .expect("rename");
        let requests = sink.requests();
        assert_eq!(requests.len(), 2);
        assert!(matches!(
            &requests[0],
            ConsulRaftRequest::CatalogDeregister { key } if key == "default/old/web-1"
        ));
        assert!(matches!(
            &requests[1],
            ConsulRaftRequest::CatalogRegister { key, .. } if key == "default/new/web-1"
        ));
    }

    #[tokio::test]
    async fn catalog_service_deregister_proposes_delete() {
        let store = make_store();
        register_reg(&store, &simple_reg("web", "web-1", "127.0.0.1", 8080));
        let sink = RecordingRaftSink::new();
        let catalog = catalog_with_sink(store, sink.clone());

        assert!(
            catalog
                .deregister_service_replicated("", "web-1")
                .await
                .expect("deregister")
        );
        let requests = sink.requests();
        assert_eq!(requests.len(), 1);
        assert!(matches!(
            &requests[0],
            ConsulRaftRequest::CatalogDeregister { key } if key == "default/web/web-1"
        ));
    }

    #[tokio::test]
    async fn catalog_node_deregister_proposes_every_service_delete() {
        let store = make_store();
        register_reg(&store, &node_reg("web", "web-1", "node-1"));
        register_reg(&store, &node_reg("api", "api-1", "node-1"));
        register_reg(&store, &node_reg("db", "db-1", "other-node"));
        let sink = RecordingRaftSink::new();
        let catalog = catalog_with_sink(store, sink.clone());

        let removed = catalog
            .remove_node_services_replicated("", "node-1")
            .await
            .expect("node deregister");
        assert_eq!(removed.len(), 2);
        let requests = sink.requests();
        assert_eq!(requests.len(), 2);
        assert!(
            requests
                .iter()
                .all(|request| matches!(request, ConsulRaftRequest::CatalogDeregister { .. }))
        );
    }

    #[tokio::test]
    async fn catalog_write_failure_does_not_touch_local_store() {
        let store = make_store();
        let sink = RecordingRaftSink::with_failure(true);
        let catalog = catalog_with_sink(store.clone(), sink);

        let err = catalog
            .register_replicated(&catalog_registration("web", "web-1", "node-1"), "")
            .await
            .expect_err("raft failure");
        assert!(err.contains("no leader"));
        assert!(store.find_key_by_service_id("", "web-1").is_none());
    }

    #[tokio::test]
    async fn catalog_rejected_raft_apply_is_reported() {
        let sink = RecordingRaftSink::with_rejection(true);
        let catalog = catalog_with_sink(make_store(), sink);

        let err = catalog
            .register_replicated(&catalog_registration("web", "web-1", "node-1"), "")
            .await
            .expect_err("rejected apply");
        assert!(err.contains("apply rejected"));
    }

    #[tokio::test]
    async fn catalog_check_deregister_uses_health_check_raft_request() {
        let store = make_store();
        let sink = RecordingRaftSink::new();
        let catalog = catalog_with_sink(store, sink.clone());

        catalog
            .deregister_check_replicated("node-1/check-1")
            .await
            .expect("check deregister");
        let requests = sink.requests();
        assert_eq!(requests.len(), 1);
        assert!(matches!(
            &requests[0],
            ConsulRaftRequest::HealthCheckDeregister { check_id }
                if check_id == "node-1/check-1"
        ));
    }

    #[test]
    fn catalog_index_is_stamped_by_fsm_only_in_cluster_mode() {
        let standalone = ConsulCatalogService::new(make_store());
        let standalone_index = ConsulIndexProvider::new();
        let standalone_before = standalone_index.current_index(ConsulTable::Catalog);
        assert_eq!(
            standalone.catalog_index_after_write(&standalone_index, Some("web")),
            standalone_before + 1
        );

        let cluster = catalog_with_sink(make_store(), RecordingRaftSink::new());
        let cluster_index = ConsulIndexProvider::new();
        let cluster_before = cluster_index.current_index(ConsulTable::Catalog);
        assert_eq!(
            cluster.catalog_index_after_write(&cluster_index, Some("web")),
            cluster_before
        );
    }

    #[test]
    fn test_catalog_service_from_registration() {
        let reg = AgentServiceRegistration {
            name: "web".to_string(),
            id: Some("web-1".to_string()),
            tags: Some(vec!["http".to_string(), "api".to_string()]),
            address: Some("192.168.1.100".to_string()),
            port: Some(8080),
            meta: None,
            weights: None,
            check: None,
            checks: None,
            kind: None,
            proxy: None,
            connect: None,
            enable_tag_override: None,
            tagged_addresses: None,
            namespace: None,
            ..Default::default()
        };

        let catalog_service =
            CatalogService::from_registration(&reg, "node1", "test-node-id", "dc1", 1);

        assert_eq!(catalog_service.service_name, "web");
        assert_eq!(catalog_service.service_port, 8080);
        assert_eq!(catalog_service.service_address, "192.168.1.100");
        assert_eq!(catalog_service.service_id, "web-1");
        assert!(!catalog_service.service_tags.is_empty());
        assert_eq!(catalog_service.service_tags.len(), 2);
    }

    #[test]
    fn test_catalog_service_operations() {
        let store = make_store();
        let catalog = ConsulCatalogService::new(store);

        // Register a service via catalog
        let registration = CatalogRegistration {
            id: None,
            node: "node1".to_string(),
            address: "192.168.1.100".to_string(),
            datacenter: Some("dc1".to_string()),
            tagged_addresses: None,
            node_meta: None,
            service: Some(CatalogServiceRegistration {
                id: Some("web-1".to_string()),
                service: "web".to_string(),
                tags: Some(vec!["http".to_string()]),
                address: Some("192.168.1.100".to_string()),
                meta: None,
                port: Some(8080),
                weights: None,
            }),
            check: None,
            checks: None,
            skip_node_update: None,
        };

        assert!(catalog.register(&registration, "public"));

        // Get services
        let services = catalog.get_services("public");
        assert!(services.contains_key("web"));

        // Get service instances
        let instances = catalog.get_service_instances("public", "web", &Vec::new());
        assert_eq!(instances.len(), 1);
        assert_eq!(instances[0].service_id, "web-1");

        // Deregister
        let deregistration = CatalogDeregistration {
            node: "node1".to_string(),
            datacenter: None,
            check_id: None,
            service_id: Some("web-1".to_string()),
        };

        assert!(catalog.deregister(&deregistration, "public"));

        // Verify deregistered
        let instances = catalog.get_service_instances("public", "web", &Vec::new());
        assert!(instances.is_empty());
    }

    #[test]
    fn test_catalog_nodes() {
        let store = make_store();
        let catalog = ConsulCatalogService::new(store.clone());

        // Register services on different IPs
        register_reg(&store, &simple_reg("web", "web-1", "192.168.1.100", 8080));
        register_reg(&store, &simple_reg("web", "web-2", "192.168.1.101", 8080));

        // Get nodes — includes local node + 2 registered service nodes
        let nodes = catalog.get_nodes("default");
        assert!(
            nodes.len() >= 2,
            "Should have at least 2 nodes (may include local node)"
        );

        // Verify registered service nodes exist
        let node_names: Vec<&str> = nodes.iter().map(|n| n.node.as_str()).collect();
        assert!(node_names.contains(&"node-192-168-1-100"));
        assert!(node_names.contains(&"node-192-168-1-101"));

        let node1 = nodes
            .iter()
            .find(|n| n.node == "node-192-168-1-100")
            .unwrap();
        assert_eq!(node1.address, "192.168.1.100");

        let node2 = nodes
            .iter()
            .find(|n| n.node == "node-192-168-1-101")
            .unwrap();
        assert_eq!(node2.address, "192.168.1.101");
    }

    #[test]
    fn test_service_summary() {
        let store = make_store();
        let catalog = ConsulCatalogService::new(store.clone());

        // Register a healthy web service (default: healthy in store)
        let web_reg = AgentServiceRegistration {
            name: "web".to_string(),
            id: Some("web-1".to_string()),
            tags: Some(vec!["http".to_string(), "api".to_string()]),
            address: Some("192.168.1.100".to_string()),
            port: Some(8080),
            meta: None,
            weights: None,
            check: None,
            checks: None,
            kind: None,
            proxy: None,
            connect: None,
            enable_tag_override: None,
            tagged_addresses: None,
            namespace: None,
            ..Default::default()
        };
        register_reg(&store, &web_reg);

        // Register a db service and mark it unhealthy
        let db_reg = AgentServiceRegistration {
            name: "db".to_string(),
            id: Some("db-1".to_string()),
            tags: Some(vec!["db".to_string()]),
            address: Some("192.168.1.101".to_string()),
            port: Some(3306),
            meta: None,
            weights: None,
            check: None,
            checks: None,
            kind: None,
            proxy: None,
            connect: None,
            enable_tag_override: None,
            tagged_addresses: None,
            namespace: None,
            ..Default::default()
        };
        register_reg(&store, &db_reg);
        // Mark db instance as unhealthy
        store.update_health("192.168.1.101", 3306, false);

        // Get service summary
        let summaries = catalog.get_service_summary("default");
        assert_eq!(summaries.len(), 2);

        // Find the web service summary
        let web_summary = summaries
            .iter()
            .find(|s| s.service_summary.name == "web")
            .unwrap();
        assert_eq!(web_summary.service_summary.datacenter, "dc1");
        assert_eq!(
            web_summary.service_summary.nodes,
            vec!["node-192-168-1-100"]
        );
        assert_eq!(web_summary.service_summary.instance_count, 1);
        assert_eq!(web_summary.service_summary.checks_passing, 1);
        assert_eq!(web_summary.service_summary.checks_critical, 0);
        assert_eq!(
            web_summary.service_summary.tags,
            vec!["http".to_string(), "api".to_string()]
        );
        assert!(!web_summary.connected_with_proxy);
        assert!(!web_summary.connected_with_gateway);

        // Find the db service summary
        let db_summary = summaries
            .iter()
            .find(|s| s.service_summary.name == "db")
            .unwrap();
        assert_eq!(db_summary.service_summary.instance_count, 1);
        assert_eq!(db_summary.service_summary.checks_passing, 0);
        assert_eq!(db_summary.service_summary.checks_critical, 1);
    }
}
