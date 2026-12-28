// Consul Operator API implementation
// Provides cluster operator endpoints for Raft, Autopilot, Keyring management
//
// Endpoints:
// - GET  /v1/operator/raft/configuration - Get Raft configuration
// - POST /v1/operator/raft/transfer-leader - Transfer leadership
// - DELETE /v1/operator/raft/peer - Remove a Raft peer
// - GET  /v1/operator/autopilot/configuration - Get Autopilot configuration
// - PUT  /v1/operator/autopilot/configuration - Set Autopilot configuration
// - GET  /v1/operator/autopilot/health - Get Autopilot health
// - GET  /v1/operator/autopilot/state - Get Autopilot state
// - GET/POST/PUT/DELETE /v1/operator/keyring - Keyring management

use actix_web::{HttpRequest, HttpResponse, web};
use batata_common::datetime::DateTimeExt;
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine;

use crate::acl::{AclService, ResourceType};
use crate::catalog::ConsulCatalogService;
use crate::consul_meta::{ConsulResponseMeta, consul_ok};
use crate::model::{ConsulError, ConsulErrorBody};

use rand::Rng as _;

// ============================================================================
// Models
// ============================================================================

/// Raft server information
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RaftServer {
    #[serde(rename = "ID")]
    /// The `id` field.
    pub id: String,
    /// The `node` field.
    pub node: String,
    /// The `address` field.
    pub address: String,
    /// The `leader` field.
    pub leader: bool,
    /// The `voter` field.
    pub voter: bool,
    /// The `protocol_version` field.
    pub protocol_version: String,
    /// The `last_index` field.
    pub last_index: u64,
}

/// Raft configuration response
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RaftConfigurationResponse {
    /// The `servers` field.
    pub servers: Vec<RaftServer>,
    /// The `index` field.
    pub index: u64,
}

/// Transfer leader response.
///
/// Consul's upstream response is `{"Success": bool}`. Batata additionally
/// carries a `Warning` field when the leader transfer could not be completed
/// within the timeout window — the election was triggered but the leader
/// did not change in time.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TransferLeaderResponse {
    /// The `success` field.
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `warning` field.
    pub warning: Option<String>,
}

/// Query parameters for raft peer removal
#[derive(Debug, Clone, Deserialize, Default)]
pub struct RaftPeerParams {
    /// The `id` field.
    pub id: Option<String>,
    /// The `address` field.
    pub address: Option<String>,
    /// The `dc` field.
    pub dc: Option<String>,
}

/// Query parameters for transfer-leader
#[derive(Debug, Clone, Deserialize, Default)]
pub struct TransferLeaderParams {
    /// The `id` field.
    pub id: Option<String>,
}

/// Autopilot configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AutopilotConfiguration {
    /// The `cleanup_dead_servers` field.
    pub cleanup_dead_servers: bool,
    /// The `last_contact_threshold` field.
    pub last_contact_threshold: String,
    /// The `max_trailing_logs` field.
    pub max_trailing_logs: u64,
    /// The `min_quorum` field.
    pub min_quorum: u64,
    /// The `server_stabilization_time` field.
    pub server_stabilization_time: String,
    /// The `redundancy_zone_tag` field.
    pub redundancy_zone_tag: String,
    /// The `disable_upgrade_migration` field.
    pub disable_upgrade_migration: bool,
    /// The `upgrade_version_tag` field.
    pub upgrade_version_tag: String,
    /// The `create_index` field.
    pub create_index: u64,
    /// The `modify_index` field.
    pub modify_index: u64,
}

impl Default for AutopilotConfiguration {
    fn default() -> Self {
        Self {
            cleanup_dead_servers: true,
            last_contact_threshold: "200ms".to_string(),
            max_trailing_logs: 250,
            min_quorum: 0,
            server_stabilization_time: "10s".to_string(),
            redundancy_zone_tag: String::new(),
            disable_upgrade_migration: false,
            upgrade_version_tag: String::new(),
            create_index: 1,
            modify_index: 1,
        }
    }
}

/// Query parameters for autopilot configuration PUT
#[derive(Debug, Clone, Deserialize, Default)]
pub struct AutopilotConfigParams {
    /// The `cas` field.
    pub cas: Option<u64>,
    /// The `dc` field.
    pub dc: Option<String>,
}

/// Autopilot health response
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AutopilotHealthResponse {
    /// The `healthy` field.
    pub healthy: bool,
    /// The `failure_tolerance` field.
    pub failure_tolerance: i32,
    /// The `servers` field.
    pub servers: Vec<AutopilotServerHealth>,
}

/// Autopilot server health
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AutopilotServerHealth {
    #[serde(rename = "ID")]
    /// The `id` field.
    pub id: String,
    /// The `name` field.
    pub name: String,
    /// The `address` field.
    pub address: String,
    /// The `serf_status` field.
    pub serf_status: String,
    /// The `version` field.
    pub version: String,
    /// The `leader` field.
    pub leader: bool,
    /// The `last_contact` field.
    pub last_contact: String,
    /// The `last_term` field.
    pub last_term: u64,
    /// The `last_index` field.
    pub last_index: u64,
    /// The `healthy` field.
    pub healthy: bool,
    /// The `voter` field.
    pub voter: bool,
    /// The `stable_since` field.
    pub stable_since: String,
}

/// Autopilot state response
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AutopilotStateResponse {
    /// The `healthy` field.
    pub healthy: bool,
    /// The `failure_tolerance` field.
    pub failure_tolerance: i32,
    /// The `leader` field.
    pub leader: String,
    /// The `voters` field.
    pub voters: Vec<String>,
    /// The `servers` field.
    pub servers: HashMap<String, AutopilotServerHealth>,
}

/// Keyring request body
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct KeyringRequest {
    /// The `key` field.
    pub key: String,
}

/// Keyring response
/// Consul-compatible keyring response describing the state of a WAN or LAN keyring.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct KeyringResponse {
    #[serde(rename = "WAN")]
    /// The `wan` field.
    pub wan: bool,
    /// The `datacenter` field.
    pub datacenter: String,
    /// The `segment` field.
    pub segment: String,
    /// The partition name (a Consul Enterprise feature; empty string in OSS).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub partition: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `messages` field.
    pub messages: Option<HashMap<String, String>>,
    /// `key` -> number of nodes holding that key.
    pub keys: HashMap<String, i32>,
    /// Current primary key -> number of nodes.
    pub primary_keys: HashMap<String, i32>,
    /// The `num_nodes` field.
    pub num_nodes: i32,
}

/// Keyring response container.
/// Consul's JSON field name is "Responses" (PascalCase).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct KeyringResponses {
    /// The `responses` field.
    pub responses: Vec<KeyringResponse>,
}

/// Query parameters for keyring operations.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct KeyringParams {
    /// `relay-factor`: 0-5, controls how many nodes forward the request via gossip relay.
    #[serde(rename = "relay-factor")]
    pub relay_factor: Option<u8>,
    /// `local-only`: only supported by GET/list operations; returns only the local node's keyring info.
    #[serde(rename = "local-only")]
    pub local_only: Option<String>,
}

/// Query parameters for operator endpoints
#[derive(Debug, Clone, Deserialize, Default)]
pub struct OperatorQueryParams {
    /// The `dc` field.
    pub dc: Option<String>,
    /// The `stale` field.
    pub stale: Option<String>,
}

/// Validates the key format: must be 32 bytes of base64-encoded data (an AES-256 key).
/// Consul encrypts gossip traffic with AES-256-GCM using a 32-byte key, transmitted base64-encoded.
fn validate_key_format(key: &str) -> Result<Vec<u8>, String> {
    // Decode base64.
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(key)
        .map_err(|e| format!("Invalid base64 key: {}", e))?;
    // Verify the length is 32 bytes (AES-256).
    if decoded.len() != 32 {
        return Err(format!(
            "Key must be 32 bytes (AES-256), got {} bytes",
            decoded.len()
        ));
    }
    Ok(decoded)
}

/// Parses the `local_only` query parameter into a boolean.
/// Consul treats "true"/"1"/"yes" etc. as true and anything else as false.
fn parse_local_only(value: &Option<String>) -> bool {
    match value {
        Some(v) => matches!(v.to_lowercase().as_str(), "true" | "1" | "yes" | "on"),
        None => false,
    }
}

/// Validates the `relay_factor` range (0-5); returns an error message if out of range.
fn validate_relay_factor(relay_factor: Option<u8>) -> Result<(), String> {
    if let Some(rf) = relay_factor
        && rf > 5
    {
        return Err(format!("relay-factor must be between 0 and 5, got {}", rf));
    }
    Ok(())
}

// ============================================================================
// Operator Service (ClusterManager-backed)
// ============================================================================

/// Extract the host part of an `ip:port` address, tolerating IPv6 literals.
fn address_host(address: &str) -> &str {
    if let Some(rest) = address.strip_prefix('[') {
        return rest.split_once(']').map_or(address, |(host, _)| host);
    }
    address.rsplit_once(':').map_or(address, |(host, _)| host)
}

/// Rewrite an `ip:port` address so it carries `port + delta`.
///
/// Used to map a Raft listener address (`ip:7848`) onto the member HTTP
/// address space (`ip:8848`); see [`leader_member_index`].
fn with_port_offset(address: &str, delta: u16) -> Option<String> {
    let (host, port) = address.rsplit_once(':')?;
    let host = host.strip_prefix('[').unwrap_or(host);
    let host = host.strip_suffix(']').unwrap_or(host);
    let port: u16 = port.parse().ok()?;
    if host.contains(':') {
        Some(format!("[{}]:{}", host, port.saturating_add(delta)))
    } else {
        Some(format!("{}:{}", host, port.saturating_add(delta)))
    }
}

/// Resolve which cluster member the Raft leader corresponds to.
///
/// [`ClusterManager::leader_address`] reports the leader by its **Raft
/// listener** address (`ip:7848`) while member addresses carry the HTTP port
/// (`ip:8848`), so the two never compare equal directly. Resolution order:
///
/// 1. exact address match (deployment publishes member-space addresses);
/// 2. match after shifting the leader's port by
///    [`Member::DEFAULT_RAFT_OFFSET_PORT`] back into HTTP space — this is how
///    the bundled cluster config derives Raft ports, and it keeps a
///    single-host topology (`127.0.0.1:8848/8858/8868`) unambiguous;
/// 3. host-only match, but **only when it is unique**. Every member of a
///    single-host cluster shares the same host, and an unconditional host
///    match would mark *all* of them as leader — which makes Consul clients
///    conclude there is no eligible transfer target. Reporting "no leader" is
///    the lesser evil there, and never worse than "every node is the leader".
fn leader_member_index(
    members: &[batata_common::ExtendedMemberInfo],
    leader: Option<&str>,
) -> Option<usize> {
    let leader = leader?;
    if let Some(idx) = members.iter().position(|m| m.address == leader) {
        return Some(idx);
    }
    if let Some(http_addr) =
        with_port_offset(leader, batata_api::model::Member::DEFAULT_RAFT_OFFSET_PORT)
        && let Some(idx) = members.iter().position(|m| m.address == http_addr)
    {
        return Some(idx);
    }
    let leader_host = address_host(leader);
    let mut matched = None;
    for (idx, member) in members.iter().enumerate() {
        if address_host(&member.address) == leader_host {
            if matched.is_some() {
                // Ambiguous: several members share the leader's host and none
                // matched exactly, so leadership cannot be attributed.
                return None;
            }
            matched = Some(idx);
        }
    }
    matched
}

/// Cluster operator service backed by a `ClusterManager`.
///
/// Surfaces Raft configuration, autopilot, and keyring endpoints derived from
/// the live cluster membership reported by `ClusterManager`. In standalone
/// mode the `ClusterManager` reports a single member, so the same code path
/// works without any parallel in-memory variant.
pub struct ConsulOperatorService {
    pub(crate) member_manager: Arc<dyn batata_common::ClusterManager>,
    pub(crate) raft_node: Option<Arc<batata_consistency::RaftNode>>,
    autopilot_config: Arc<tokio::sync::RwLock<AutopilotConfiguration>>,
    keyring: Arc<DashMap<String, i32>>,
    /// Synchronous lock on purpose: `list_keys` is called from both sync and
    /// async callers, so it cannot await a `tokio::sync::RwLock`. The old
    /// fail-open read silently returned an empty `primary_keys` map while
    /// a writer held the slot, i.e. a wrong answer instead of a short wait.
    /// Critical sections here are a single `Option<String>` read/write with
    /// no `.await` inside, so a blocking lock is safe on the async runtime.
    primary_key: Arc<std::sync::RwLock<Option<String>>>,
    index: Arc<AtomicU64>,
    pub(crate) datacenter: String,
}

impl ConsulOperatorService {
    /// The `new` associated function.
    pub fn new(member_manager: Arc<dyn batata_common::ClusterManager>) -> Self {
        Self::with_datacenter(member_manager, "dc1".to_string())
    }

    /// The `with_datacenter` associated function.
    pub fn with_datacenter(
        member_manager: Arc<dyn batata_common::ClusterManager>,
        datacenter: String,
    ) -> Self {
        // Seed a default gossip key so `keyring_list` never returns empty.
        // Matches Consul which always reports at least the primary gossip
        // encryption key (or a placeholder in dev mode).
        // Use 32 random bytes as the AES-256 key (44 chars after base64 encoding).
        let keyring = Arc::new(DashMap::new());
        let member_count = member_manager.member_count() as i32;
        let mut default_key_bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut default_key_bytes);
        let default_key = base64::engine::general_purpose::STANDARD.encode(default_key_bytes);
        keyring.insert(default_key.clone(), member_count.max(1));

        Self {
            member_manager,
            raft_node: None,
            autopilot_config: Arc::new(tokio::sync::RwLock::new(AutopilotConfiguration::default())),
            keyring,
            primary_key: Arc::new(std::sync::RwLock::new(Some(default_key))),
            index: Arc::new(AtomicU64::new(1)),
            datacenter,
        }
    }

    /// Create an operator service with a RaftNode handle for leader transfer.
    ///
    /// In cluster mode the `RaftNode` is used by the `transfer_leader` handler
    /// to trigger elections on follower nodes. In standalone mode `raft_node`
    /// is `None` and the handler returns a no-op success.
    pub fn with_datacenter_and_raft(
        member_manager: Arc<dyn batata_common::ClusterManager>,
        datacenter: String,
        raft_node: Option<Arc<batata_consistency::RaftNode>>,
    ) -> Self {
        let mut svc = Self::with_datacenter(member_manager, datacenter);
        svc.raft_node = raft_node;
        svc
    }

    /// The `get_raft_configuration` method.
    pub fn get_raft_configuration(&self) -> RaftConfigurationResponse {
        let members = self.member_manager.all_members_extended();
        let leader = self.member_manager.leader_address();
        let leader_idx = leader_member_index(&members, leader.as_deref());
        let servers: Vec<RaftServer> = members
            .iter()
            .enumerate()
            .map(|(idx, m)| RaftServer {
                id: m.address.clone(),
                node: m.address.clone(),
                address: m.address.clone(),
                // The Raft group elects its own leader; member order does not
                // imply leadership. When no leader has been observed yet every
                // server is reported as a follower, which is what Consul does
                // (`Leader: false` across the board) until an election settles.
                leader: leader_idx == Some(idx),
                voter: true,
                protocol_version: "3".to_string(),
                last_index: self.index.load(Ordering::SeqCst),
            })
            .collect();
        let index = self.index.load(Ordering::SeqCst);
        RaftConfigurationResponse { servers, index }
    }

    /// The `get_autopilot_health` method.
    pub fn get_autopilot_health(&self) -> AutopilotHealthResponse {
        use batata_common::MemberState;

        let members = self.member_manager.all_members_extended();
        let current_index = self.index.load(Ordering::SeqCst);
        let mut healthy_voters = 0i32;
        let leader = self.member_manager.leader_address();
        let leader_idx = leader_member_index(&members, leader.as_deref());

        let servers: Vec<AutopilotServerHealth> = members
            .iter()
            .enumerate()
            .map(|(idx, m)| {
                let is_healthy = m.state == MemberState::Up;
                let serf_status = match m.state {
                    MemberState::Up => "alive",
                    MemberState::Down => "failed",
                    MemberState::Suspicious => "leaving",
                };
                if is_healthy {
                    healthy_voters += 1;
                }
                let last_contact = "0ms".to_string();
                AutopilotServerHealth {
                    id: m.address.clone(),
                    name: m.address.clone(),
                    address: m.address.clone(),
                    serf_status: serf_status.to_string(),
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    leader: leader_idx == Some(idx),
                    last_contact,
                    last_term: 1,
                    last_index: current_index,
                    healthy: is_healthy,
                    voter: true,
                    stable_since: batata_common::datetime::Utc::now().to_rfc3339(),
                }
            })
            .collect();

        let total = servers.len() as i32;
        let quorum_needed = total / 2 + 1;
        let failure_tolerance = (healthy_voters - quorum_needed).max(0);
        let all_healthy = healthy_voters == total;

        AutopilotHealthResponse {
            healthy: all_healthy && healthy_voters >= quorum_needed,
            failure_tolerance,
            servers,
        }
    }

    /// The `get_autopilot_state` method.
    pub fn get_autopilot_state(&self) -> AutopilotStateResponse {
        let health = self.get_autopilot_health();
        let leader = health
            .servers
            .iter()
            .find(|s| s.leader)
            .map(|s| s.id.clone())
            .unwrap_or_default();
        let voters: Vec<String> = health
            .servers
            .iter()
            .filter(|s| s.voter)
            .map(|s| s.id.clone())
            .collect();
        let servers_map: HashMap<String, AutopilotServerHealth> = health
            .servers
            .into_iter()
            .map(|s| (s.id.clone(), s))
            .collect();

        AutopilotStateResponse {
            healthy: health.healthy,
            failure_tolerance: health.failure_tolerance,
            leader,
            voters,
            servers: servers_map,
        }
    }

    /// The `get_autopilot_config` method.
    pub async fn get_autopilot_config(&self) -> AutopilotConfiguration {
        self.autopilot_config.read().await.clone()
    }

    /// The `set_autopilot_config` method.
    pub async fn set_autopilot_config(
        &self,
        config: AutopilotConfiguration,
        cas: Option<u64>,
    ) -> Result<bool, String> {
        let mut current = self.autopilot_config.write().await;
        if let Some(cas_index) = cas
            && current.modify_index != cas_index
        {
            return Ok(false);
        }
        let new_index = self.index.fetch_add(1, Ordering::SeqCst) + 1;
        let mut new_config = config;
        new_config.modify_index = new_index;
        new_config.create_index = current.create_index;
        *current = new_config;
        Ok(true)
    }

    /// Lists all keys in the keyring.
    /// Returns `KeyringResponses` (both LAN and WAN responses, or only LAN if `local_only=true`).
    /// batata has no gossip/serf, so WAN is a copy of LAN (for Consul API compatibility).
    pub fn list_keys(&self, local_only: bool) -> KeyringResponses {
        let num_nodes = self.member_manager.member_count() as i32;
        let keys: HashMap<String, i32> = self
            .keyring
            .iter()
            .map(|r| (r.key().clone(), *r.value()))
            .collect();

        // primary_keys contains only the currently active primary key.
        let primary_key_guard = {
            let guard = self
                .primary_key
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (*guard).clone()
        };
        let primary_keys: HashMap<String, i32> = primary_key_guard
            .iter()
            .filter_map(|pk| keys.get(pk).map(|&count| (pk.clone(), count)))
            .collect();

        // LAN response
        let lan_resp = KeyringResponse {
            wan: false,
            datacenter: self.datacenter.clone(),
            segment: String::new(),
            partition: String::new(),
            messages: None,
            keys: keys.clone(),
            primary_keys: primary_keys.clone(),
            num_nodes,
        };

        if local_only {
            // When local_only=true, return only the LAN response.
            return KeyringResponses {
                responses: vec![lan_resp],
            };
        }

        // WAN response (in batata WAN is a copy of LAN since there is no gossip/serf).
        let wan_resp = KeyringResponse {
            wan: true,
            datacenter: self.datacenter.clone(),
            segment: String::new(),
            partition: String::new(),
            messages: None,
            keys,
            primary_keys,
            num_nodes,
        };

        KeyringResponses {
            responses: vec![lan_resp, wan_resp],
        }
    }

    /// Installs a new key into the keyring.
    /// Validates the key format (32 bytes base64-encoded); succeeds idempotently if the key already exists.
    pub fn install_key(&self, key: &str) -> Result<KeyringResponses, String> {
        // Validate the key format.
        validate_key_format(key)?;

        // If the key already exists, return success (idempotent, matching Consul behavior).
        if self.keyring.contains_key(key) {
            return Ok(self.list_keys(false));
        }

        // Add to the keyring.
        let member_count = self.member_manager.member_count() as i32;
        self.keyring.insert(key.to_string(), member_count.max(1));

        Ok(self.list_keys(false))
    }

    /// Switches the primary key.
    /// Validates the key format, checks it is in the keyring, then sets it as the new primary key.
    pub async fn use_key(&self, key: &str) -> Result<KeyringResponses, String> {
        // Validate the key format.
        validate_key_format(key)?;

        // Check whether the key is in the keyring.
        if !self.keyring.contains_key(key) {
            return Err(format!("Key '{}' not found in keyring", key));
        }

        // Set as the new primary key.
        let mut primary = self
            .primary_key
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *primary = Some(key.to_string());
        drop(primary);

        Ok(self.list_keys(false))
    }

    /// Removes a key from the keyring.
    /// Validates the key format, checks it is in the keyring, and checks it is not the primary key.
    pub async fn remove_key(&self, key: &str) -> Result<KeyringResponses, String> {
        // Validate the key format.
        validate_key_format(key)?;

        // Check whether the key is in the keyring.
        if !self.keyring.contains_key(key) {
            return Err(format!("Key '{}' not found in keyring", key));
        }

        // Check it is not the primary key (cannot remove the currently used primary key).
        let primary = self
            .primary_key
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if primary.as_deref() == Some(key) {
            return Err("Cannot remove primary key".to_string());
        }
        drop(primary);

        // Remove from the keyring.
        self.keyring.remove(key);

        Ok(self.list_keys(false))
    }
}

// ============================================================================
// Usage / Utilization Models
// ============================================================================

/// Service usage statistics
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct ServiceUsage {
    /// The `nodes` field.
    pub nodes: i64,
    /// The `services` field.
    pub services: i64,
    /// The `service_instances` field.
    pub service_instances: i64,
    /// The `connect_service_instances` field.
    pub connect_service_instances: HashMap<String, i64>,
}

/// Operator usage response
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct OperatorUsageResponse {
    /// The `usage` field.
    pub usage: HashMap<String, ServiceUsage>,
}

// ============================================================================
// HTTP Handlers
// ============================================================================

/// GET /v1/operator/raft/configuration
pub async fn get_raft_configuration(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    operator_service: web::Data<ConsulOperatorService>,
    _query: web::Query<OperatorQueryParams>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Agent, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let config = operator_service.get_raft_configuration();
    let meta = ConsulResponseMeta::new(config.index);
    consul_ok(&meta).json(config)
}

/// POST /v1/operator/raft/transfer-leader
///
/// Transfers Raft cluster leadership to another node. If a target node ID
/// is specified, leadership is transferred to that node; otherwise, the
/// leader picks the most suitable follower.
///
/// openraft 0.10 provides a native handover through `Trigger::transfer_leader()`:
/// the serving leader authorizes the successor to campaign under its lease, so
/// the transfer does not introduce a leaderless window. Requests received on a
/// follower are forwarded to the leader. A leaderless group falls back to the
/// bounded recovery election helper.
pub async fn transfer_leader(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    operator_service: web::Data<ConsulOperatorService>,
    query: web::Query<TransferLeaderParams>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Agent, "", true)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    // Get the RaftNode handle
    let raft_node = match &operator_service.raft_node {
        Some(node) => node.clone(),
        None => {
            // Standalone mode — no transfer possible
            return HttpResponse::Ok().json(TransferLeaderResponse {
                success: true,
                warning: Some("Standalone mode: no transfer needed".to_string()),
            });
        }
    };

    // Leadership transfer may be requested against any node. Consul forwards
    // the operation to the leader before applying it; here we achieve the same
    // effect by triggering an election directly on the target voter from the
    // node that received the request (valid for followers and leaders alike).
    let current_leader = raft_node.leader_id();

    // Get all cluster members
    let members = operator_service.member_manager.all_members_extended();

    // Determine the target node for transfer
    let target_addr = if let Some(ref target_id) = query.id {
        if !target_id.is_empty() {
            // Find the target by address or IP. `RaftGetConfiguration` reports
            // each server's `ID` as its member address, so the Consul Go SDK
            // passes that address back as the transfer target.
            let found = members
                .iter()
                .find(|m| m.address == *target_id || m.ip == *target_id);
            match found {
                Some(m) => Some(m.address.clone()),
                None => {
                    return HttpResponse::InternalServerError().consul_error(ConsulError::new(
                        format!(
                            "Leadership transfer target {} is not in the current Raft configuration",
                            target_id
                        ),
                    ));
                }
            }
        } else {
            // Empty target — pick the first non-leader voter
            pick_transfer_target(&members, &raft_node)
        }
    } else {
        // No target specified — pick the first non-leader voter
        pick_transfer_target(&members, &raft_node)
    };

    let Some(target_addr) = target_addr else {
        return HttpResponse::InternalServerError().consul_error(ConsulError::new(
            "No suitable follower found for leadership transfer",
        ));
    };

    // Native handover while a leader is serving. The old openraft 0.9
    // approximation called `trigger().elect()` on a follower under an active
    // lease: the vote was rejected, the old leader stepped down, and every
    // replicated write failed until a new election completed.
    if let Some(old_leader) = current_leader {
        let Some(target_id) = resolve_transfer_target_id(&raft_node, &target_addr) else {
            return HttpResponse::InternalServerError().consul_error(ConsulError::new(format!(
                "Leadership transfer target {} is not a known Raft voter",
                target_addr
            )));
        };
        if let Err(e) = raft_node.request_transfer_leader(target_id).await {
            tracing::error!(target = %target_addr, error = %e, "Native leader transfer failed");
            return HttpResponse::Ok().json(TransferLeaderResponse {
                success: false,
                warning: Some(e),
            });
        }

        // `trigger().transfer_leader()` only queues the handover. Observe the
        // result in metrics with a bounded wait rather than assuming success.
        let timeout =
            std::time::Duration::from_millis(raft_node.raft().config().election_timeout_max * 2);
        let moved = raft_node
            .raft()
            .wait(Some(timeout))
            .metrics(
                |m| m.current_leader.is_some() && m.current_leader != Some(old_leader),
                "leadership moved",
            )
            .await;
        return match moved {
            Ok(m) if m.current_leader == Some(target_id) => {
                tracing::info!(target_id, "Leadership transferred");
                HttpResponse::Ok().json(TransferLeaderResponse {
                    success: true,
                    warning: None,
                })
            }
            Ok(m) => HttpResponse::Ok().json(TransferLeaderResponse {
                success: false,
                warning: Some(format!(
                    "Leadership moved to {:?} instead of {}",
                    m.current_leader, target_id
                )),
            }),
            Err(e) => HttpResponse::Ok().json(TransferLeaderResponse {
                success: false,
                warning: Some(format!("Leadership transfer not observed: {e}")),
            }),
        };
    }

    // Already leaderless: no leader can authorize a transfer, so restore
    // service with the bounded recovery election instead.
    ensure_leader_elected(&raft_node, &members).await;
    let restored = raft_node.leader_id().is_some();
    HttpResponse::Ok().json(TransferLeaderResponse {
        success: restored,
        warning: if restored {
            None
        } else {
            Some("Could not restore a Raft leader after the transfer request".to_string())
        },
    })
}

/// Resolve a Consul member address (or a raw node id) to a Raft voter id.
/// Consul reports the HTTP address; Raft uses the same host with a port 1000
/// lower, which is how `ensure_leader_elected` already maps the two.
fn resolve_transfer_target_id(
    raft_node: &batata_consistency::RaftNode,
    target: &str,
) -> Option<u64> {
    if let Ok(id) = target.parse::<u64>() {
        return Some(id);
    }
    let metrics = raft_node.metrics();
    let membership = metrics.membership_config.membership();
    membership.voter_ids().find(|id| {
        membership
            .get_node(id)
            .is_some_and(|node| raft_addr_matches_target(&node.addr, target))
    })
}

fn raft_addr_matches_target(raft_addr: &str, target: &str) -> bool {
    raft_addr == target || http_addr_from_raft_addr(raft_addr).as_deref() == Some(target)
}

fn http_addr_from_raft_addr(addr: &str) -> Option<String> {
    let (host, port) = addr.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    Some(format!("{}:{}", host, port.checked_add(1000)?))
}

/// Restore a leader when the Raft group is already leaderless.
///
/// Batata no longer forces an election while a leader is serving (see
/// `transfer_leader`): a remote `elect()` against an active leader lease makes
/// every voter reject the vote and drops the group into a leaderless window.
/// This helper is now recovery-only. Nudge the nodes in turn until someone
/// wins, and stop as soon as a leader reappears.
async fn ensure_leader_elected(
    raft_node: &std::sync::Arc<batata_consistency::RaftNode>,
    members: &[batata_common::ExtendedMemberInfo],
) {
    if raft_node.leader_id().is_some() {
        return;
    }

    let mut candidates: Vec<String> = vec![raft_node.addr().to_string()];
    for m in members {
        let addr = match m.address.split_once(':') {
            Some((host, port_str)) => {
                let port: u16 = port_str.parse().unwrap_or(0);
                format!("{}:{}", host, port.saturating_sub(1000))
            }
            None => m.address.clone(),
        };
        if !candidates.contains(&addr) {
            candidates.push(addr);
        }
    }

    for candidate in candidates {
        if raft_node.leader_id().is_some() {
            return;
        }
        tracing::warn!(
            candidate = %candidate,
            "Leader transfer left the group without a leader; triggering election"
        );
        let _ = raft_node.trigger_remote_election(&candidate).await;
        if raft_node
            .wait_for_leader_change(0, raft_node.leader_change_wait())
            .await
            .is_ok()
        {
            tracing::info!(leader = ?raft_node.leader_id(), "Leader restored after transfer");
            // `/v1/status/leader` is answered from the member manager's
            // cached Raft view, which is refreshed on a short interval.
            // Give it one interval so a client polling the endpoint right
            // after the transfer observes the restored leader instead of
            // an empty string.
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            return;
        }
    }
}

/// Pick the best follower node for leader transfer.
///
/// Only healthy voters that are neither the receiving node nor the serving
/// leader are eligible: the old implementation excluded only `local_addr`, so
/// a transfer request landing on a follower could choose the serving leader
/// itself; openraft then waited for a handover that never happened and the
/// old leader re-campaigned after its transfer timeout.
///
/// Among eligible voters, prefer the one whose matched log is furthest ahead
/// in `RaftMetrics::replication`, as openraft's leadership guide recommends:
/// it catches up fastest. Metrics are leader-only, so a follower receiving the
/// request falls back to the first eligible voter.
fn pick_transfer_target(
    members: &[batata_common::ExtendedMemberInfo],
    raft_node: &batata_consistency::RaftNode,
) -> Option<String> {
    let metrics = raft_node.metrics();
    let membership = metrics.membership_config.membership();
    let leader_addr = raft_node
        .leader_id()
        .and_then(|id| membership.get_node(&id))
        .map(|node| node.addr.clone());
    let matched: HashMap<String, Option<batata_consistency::raft::types::LogId>> = metrics
        .replication
        .as_ref()
        .map(|replication| {
            replication
                .iter()
                .filter_map(|(id, log_id)| {
                    membership
                        .get_node(id)
                        .map(|node| (node.addr.clone(), *log_id))
                })
                .collect()
        })
        .unwrap_or_default();
    select_transfer_target_with_matched(members, raft_node.addr(), leader_addr.as_deref(), &matched)
}

fn select_transfer_target_with_matched(
    members: &[batata_common::ExtendedMemberInfo],
    local_addr: &str,
    leader_addr: Option<&str>,
    matched: &HashMap<String, Option<batata_consistency::raft::types::LogId>>,
) -> Option<String> {
    use batata_common::MemberState;
    let mut best: Option<(
        &batata_common::ExtendedMemberInfo,
        Option<&batata_consistency::raft::types::LogId>,
    )> = None;
    for member in members.iter().filter(|m| {
        m.state == MemberState::Up
            && m.address != local_addr
            && !leader_addr.is_some_and(|addr| raft_addr_matches_target(addr, &m.address))
    }) {
        let matched_log = matched
            .iter()
            .find(|(addr, _)| raft_addr_matches_target(addr, &member.address))
            .and_then(|(_, log_id)| log_id.as_ref());
        let better = best.is_none_or(|(_, best_log)| matched_log > best_log);
        if better {
            best = Some((member, matched_log));
        }
    }
    best.map(|(member, _)| member.address.clone())
}

/// DELETE /v1/operator/raft/peer
pub async fn remove_raft_peer(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    operator_service: web::Data<ConsulOperatorService>,
    query: web::Query<RaftPeerParams>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Agent, "", true)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    if query.id.is_some() && query.address.is_some() {
        return HttpResponse::BadRequest().consul_error(ConsulError::new(
            "Must specify either id or address, not both",
        ));
    }
    if query.id.is_none() && query.address.is_none() {
        return HttpResponse::BadRequest()
            .consul_error(ConsulError::new("Must specify either id or address"));
    }

    // Validate the peer actually exists before claiming success — matches
    // Consul behavior (autopilot/Raft returns an error for unknown peers).
    let members = operator_service.member_manager.all_members_extended();
    let peer_found = match (&query.id, &query.address) {
        (Some(id), _) => members.iter().any(|m| m.address == *id || m.ip == *id),
        (_, Some(addr)) => members.iter().any(|m| m.address == *addr || m.ip == *addr),
        _ => false,
    };
    if !peer_found {
        // Upstream operator_raft_endpoint.go distinguishes the two selectors:
        // `address %q was not found...` / `id %q was not found...`.
        let message = if let Some(id) = query.id.as_deref() {
            format!("id {:?} was not found in the Raft configuration", id)
        } else {
            let address = query.address.as_deref().unwrap_or("");
            format!(
                "address {:?} was not found in the Raft configuration",
                address
            )
        };
        return HttpResponse::InternalServerError().consul_error(ConsulError::new(message));
    }

    // Peer removal in Raft membership is a no-op in current implementation.
    HttpResponse::Ok().finish()
}

/// GET /v1/operator/autopilot/configuration
pub async fn get_autopilot_configuration(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    operator_service: web::Data<ConsulOperatorService>,
    _query: web::Query<OperatorQueryParams>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Agent, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let config = operator_service.get_autopilot_config().await;
    HttpResponse::Ok().json(config)
}

/// PUT /v1/operator/autopilot/configuration
pub async fn set_autopilot_configuration(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    operator_service: web::Data<ConsulOperatorService>,
    query: web::Query<AutopilotConfigParams>,
    body: web::Json<AutopilotConfiguration>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Agent, "", true)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    match operator_service
        .set_autopilot_config(body.into_inner(), query.cas)
        .await
    {
        Ok(success) => HttpResponse::Ok().json(success),
        Err(e) => HttpResponse::InternalServerError().consul_error(ConsulError::new(e)),
    }
}

/// GET /v1/operator/autopilot/health
pub async fn get_autopilot_health(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    operator_service: web::Data<ConsulOperatorService>,
    _query: web::Query<OperatorQueryParams>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Agent, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let health = operator_service.get_autopilot_health();
    if health.healthy {
        HttpResponse::Ok().json(health)
    } else {
        HttpResponse::TooManyRequests().json(health)
    }
}

/// GET /v1/operator/autopilot/state
pub async fn get_autopilot_state(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    operator_service: web::Data<ConsulOperatorService>,
    _query: web::Query<OperatorQueryParams>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Agent, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let state = operator_service.get_autopilot_state();
    HttpResponse::Ok().json(state)
}

/// GET /v1/operator/keyring
/// Lists all keys in the keyring, returning a `KeyringResponses`.
pub async fn keyring_list(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    operator_service: web::Data<ConsulOperatorService>,
    query: web::Query<KeyringParams>,
) -> HttpResponse {
    // Keyring list requires the KeyringRead permission (read operation).
    let authz = acl_service
        .authorize_request(&req, ResourceType::Keyring, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    // Validate the relay_factor range (0-5).
    if let Err(e) = validate_relay_factor(query.relay_factor) {
        return HttpResponse::BadRequest().consul_error(ConsulError::new(e));
    }

    // Parse the local_only parameter (only supported by list operations).
    let local_only = parse_local_only(&query.local_only);

    let responses = operator_service.list_keys(local_only);
    // Consul's `GET /v1/operator/keyring` returns a bare JSON array of keyring
    // entries; the `{"Responses": [...]}` envelope belongs to the write
    // operations. Returning the envelope here made every client that follows
    // the upstream shape (including our own batata-consul-client) fail to
    // decode the body.
    HttpResponse::Ok().json(responses.responses)
}

/// POST /v1/operator/keyring
/// Installs a new key into the keyring.
pub async fn keyring_install(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    operator_service: web::Data<ConsulOperatorService>,
    query: web::Query<KeyringParams>,
    body: web::Json<KeyringRequest>,
) -> HttpResponse {
    // Keyring install requires the KeyringWrite permission (write operation).
    let authz = acl_service
        .authorize_request(&req, ResourceType::Keyring, "", true)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    // Validate the relay_factor range (0-5).
    if let Err(e) = validate_relay_factor(query.relay_factor) {
        return HttpResponse::BadRequest().consul_error(ConsulError::new(e));
    }

    // local_only is only supported by list operations; other operations return 400.
    if query.local_only.is_some() {
        return HttpResponse::BadRequest().consul_error(ConsulError::new(
            "local-only parameter is only valid for list (GET) operations",
        ));
    }

    match operator_service.install_key(&body.key) {
        Ok(responses) => HttpResponse::Ok().json(responses),
        Err(e) => HttpResponse::BadRequest().consul_error(ConsulError::new(e)),
    }
}

/// PUT /v1/operator/keyring
/// Switches the primary key.
pub async fn keyring_use(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    operator_service: web::Data<ConsulOperatorService>,
    query: web::Query<KeyringParams>,
    body: web::Json<KeyringRequest>,
) -> HttpResponse {
    // Keyring use requires the KeyringWrite permission (write operation).
    let authz = acl_service
        .authorize_request(&req, ResourceType::Keyring, "", true)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    // Validate the relay_factor range (0-5).
    if let Err(e) = validate_relay_factor(query.relay_factor) {
        return HttpResponse::BadRequest().consul_error(ConsulError::new(e));
    }

    // local_only is only supported by list operations; other operations return 400.
    if query.local_only.is_some() {
        return HttpResponse::BadRequest().consul_error(ConsulError::new(
            "local-only parameter is only valid for list (GET) operations",
        ));
    }

    match operator_service.use_key(&body.key).await {
        Ok(responses) => HttpResponse::Ok().json(responses),
        Err(e) => HttpResponse::BadRequest().consul_error(ConsulError::new(e)),
    }
}

/// DELETE /v1/operator/keyring
/// Removes a key from the keyring.
pub async fn keyring_remove(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    operator_service: web::Data<ConsulOperatorService>,
    query: web::Query<KeyringParams>,
    body: web::Json<KeyringRequest>,
) -> HttpResponse {
    // Keyring remove requires the KeyringWrite permission (write operation).
    let authz = acl_service
        .authorize_request(&req, ResourceType::Keyring, "", true)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    // Validate the relay_factor range (0-5).
    if let Err(e) = validate_relay_factor(query.relay_factor) {
        return HttpResponse::BadRequest().consul_error(ConsulError::new(e));
    }

    // local_only is only supported by list operations; other operations return 400.
    if query.local_only.is_some() {
        return HttpResponse::BadRequest().consul_error(ConsulError::new(
            "local-only parameter is only valid for list (GET) operations",
        ));
    }

    match operator_service.remove_key(&body.key).await {
        Ok(responses) => HttpResponse::Ok().json(responses),
        Err(e) => HttpResponse::BadRequest().consul_error(ConsulError::new(e)),
    }
}

/// GET /v1/operator/usage - Get cluster usage statistics
pub async fn get_operator_usage(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    operator_service: web::Data<ConsulOperatorService>,
    catalog_service: web::Data<ConsulCatalogService>,
    _query: web::Query<OperatorQueryParams>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Operator, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    let members = operator_service.member_manager.all_members_extended();

    // Get real service counts from catalog
    let services = catalog_service.get_services("public");
    let service_count = services.len() as i64;
    let instance_count: i64 = services
        .values()
        .map(|tags| std::cmp::max(tags.len(), 1) as i64)
        .sum();

    let mut usage = HashMap::new();
    usage.insert(
        operator_service.datacenter.clone(),
        ServiceUsage {
            nodes: members.len() as i64,
            services: service_count,
            service_instances: instance_count,
            connect_service_instances: HashMap::new(),
        },
    );

    HttpResponse::Ok().json(OperatorUsageResponse { usage })
}

/// Error body returned for Enterprise-only operator endpoints.
///
/// Consul OSS surfaces the utilization endpoint with HTTP 501 and this exact
/// body so SDK callers can do `strings.Contains(err.Error(), "Enterprise")`.
pub const UTILIZATION_ENTERPRISE_BODY: &str =
    "utilization endpoint is only available in Consul Enterprise";

/// GET /v1/operator/utilization - Enterprise-only endpoint.
///
/// Matches Consul OSS behavior: returns 501 Not Implemented with an explicit
/// "Enterprise" body. The Consul Go SDK's `Operator().Utilization()` call will
/// propagate the body so callers can branch on the Enterprise marker.
pub async fn get_operator_utilization(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    _query: web::Query<OperatorQueryParams>,
) -> HttpResponse {
    let authz = acl_service
        .authorize_request(&req, ResourceType::Operator, "", false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(authz.reason));
    }

    HttpResponse::NotImplemented()
        .content_type("text/plain; charset=utf-8")
        .body(UTILIZATION_ENTERPRISE_BODY)
}

#[cfg(test)]
mod tests {
    #[test]
    fn transfer_target_matches_raft_or_http_address() {
        // Consul sends the HTTP address; openraft membership stores the Raft
        // address with a port 1000 lower. Both must resolve to the same voter.
        assert!(super::raft_addr_matches_target(
            "127.0.0.1:7848",
            "127.0.0.1:8848"
        ));
        assert!(super::raft_addr_matches_target(
            "127.0.0.1:7848",
            "127.0.0.1:7848"
        ));
        assert!(!super::raft_addr_matches_target(
            "127.0.0.1:7848",
            "127.0.0.1:8849"
        ));
        assert_eq!(
            super::http_addr_from_raft_addr("bad-address"),
            None,
            "a malformed address must not resolve to a transfer target"
        );
    }

    #[test]
    fn transfer_target_never_selects_the_serving_leader() {
        let member = |address: &str| ExtendedMemberInfo {
            ip: "127.0.0.1".to_string(),
            port: 8848,
            address: address.to_string(),
            state: MemberState::Up,
            extend_info: Default::default(),
        };
        let members = vec![
            member("127.0.0.1:8848"), // serving leader (raft addr 7848)
            member("127.0.0.1:8858"),
            member("127.0.0.1:8868"),
        ];

        // Request landed on a follower: the old code picked node1 (the leader)
        // and openraft waited four seconds for a handover that never started.
        assert_eq!(
            super::select_transfer_target_with_matched(
                &members,
                "127.0.0.1:8858",
                Some("127.0.0.1:7848"),
                &HashMap::new(),
            ),
            Some("127.0.0.1:8868".to_string())
        );
        // Request landed on the leader: still skip it and pick a follower.
        assert_eq!(
            super::select_transfer_target_with_matched(
                &members,
                "127.0.0.1:8848",
                Some("127.0.0.1:7848"),
                &HashMap::new(),
            ),
            Some("127.0.0.1:8858".to_string())
        );
        // No leader known: only the receiving node is excluded.
        assert_eq!(
            super::select_transfer_target_with_matched(
                &members,
                "127.0.0.1:8848",
                None,
                &HashMap::new(),
            ),
            Some("127.0.0.1:8858".to_string())
        );
    }

    #[test]
    fn transfer_target_prefers_the_most_up_to_date_voter() {
        use batata_consistency::raft::types::{CommittedLeaderId, LogId};

        let member = |address: &str| ExtendedMemberInfo {
            ip: "127.0.0.1".to_string(),
            port: 8848,
            address: address.to_string(),
            state: MemberState::Up,
            extend_info: Default::default(),
        };
        let members = vec![
            member("127.0.0.1:8848"), // receiving leader
            member("127.0.0.1:8858"),
            member("127.0.0.1:8868"),
        ];
        let log_id = |index| {
            LogId::new(
                CommittedLeaderId {
                    term: 1,
                    node_id: 1,
                },
                index,
            )
        };
        let mut matched = HashMap::new();
        matched.insert("127.0.0.1:7858".to_string(), Some(log_id(10)));
        matched.insert("127.0.0.1:7868".to_string(), Some(log_id(20)));

        assert_eq!(
            super::select_transfer_target_with_matched(
                &members,
                "127.0.0.1:8848",
                Some("127.0.0.1:7848"),
                &matched,
            ),
            Some("127.0.0.1:8868".to_string()),
            "the follower with the greatest matched log must win"
        );

        matched.insert("127.0.0.1:7858".to_string(), Some(log_id(30)));
        assert_eq!(
            super::select_transfer_target_with_matched(
                &members,
                "127.0.0.1:8848",
                Some("127.0.0.1:7848"),
                &matched,
            ),
            Some("127.0.0.1:8858".to_string()),
            "preference must follow the metrics, not member ordering"
        );
        assert_eq!(
            super::select_transfer_target_with_matched(
                &members,
                "127.0.0.1:8848",
                Some("127.0.0.1:7848"),
                &HashMap::new(),
            ),
            Some("127.0.0.1:8858".to_string()),
            "followers without replication metrics keep the deterministic fallback"
        );
    }

    use super::*;
    use batata_common::{ClusterHealthSummary, ClusterManager, ExtendedMemberInfo, MemberState};

    /// Minimal in-test ClusterManager stub. Reports a single healthy member,
    /// matching `ServerMemberManager::new()` in standalone mode.
    struct TestClusterManager {
        address: String,
    }

    impl TestClusterManager {
        fn new() -> Self {
            Self {
                address: "127.0.0.1:8848".to_string(),
            }
        }
        fn member(&self) -> ExtendedMemberInfo {
            ExtendedMemberInfo {
                ip: "127.0.0.1".to_string(),
                port: 8848,
                address: self.address.clone(),
                state: MemberState::Up,
                extend_info: std::collections::BTreeMap::new(),
            }
        }
    }

    impl ClusterManager for TestClusterManager {
        fn is_standalone(&self) -> bool {
            true
        }
        fn is_leader(&self) -> bool {
            true
        }
        fn is_cluster_healthy(&self) -> bool {
            true
        }
        fn leader_address(&self) -> Option<String> {
            Some(self.address.clone())
        }
        fn local_address(&self) -> &str {
            &self.address
        }
        fn member_count(&self) -> usize {
            1
        }
        fn all_members_extended(&self) -> Vec<ExtendedMemberInfo> {
            vec![self.member()]
        }
        fn healthy_members_extended(&self) -> Vec<ExtendedMemberInfo> {
            vec![self.member()]
        }
        fn get_member(&self, address: &str) -> Option<ExtendedMemberInfo> {
            (address == self.address).then(|| self.member())
        }
        fn get_self_member(&self) -> ExtendedMemberInfo {
            self.member()
        }
        fn health_summary(&self) -> ClusterHealthSummary {
            ClusterHealthSummary {
                total: 1,
                up: 1,
                ..Default::default()
            }
        }
        fn refresh_self(&self) {}
        fn is_self(&self, address: &str) -> bool {
            address == self.address
        }
        fn update_member_state(&self, _address: &str, _state: &str) -> Result<String, String> {
            Ok("UP".to_string())
        }
    }

    fn test_service() -> ConsulOperatorService {
        let cm: Arc<dyn ClusterManager> = Arc::new(TestClusterManager::new());
        ConsulOperatorService::new(cm)
    }

    #[test]
    fn test_raft_configuration_default() {
        let service = test_service();
        let config = service.get_raft_configuration();
        assert_eq!(config.servers.len(), 1);
        let server = &config.servers[0];
        assert!(server.leader);
        assert!(server.voter);
        assert!(!server.id.is_empty());
        assert!(!server.node.is_empty());
        assert!(!server.address.is_empty());
        assert!(
            server.address.contains(':'),
            "Address should be host:port format"
        );
    }

    #[tokio::test]
    async fn test_autopilot_config_cas() {
        let service = test_service();
        let config = service.get_autopilot_config().await;
        assert!(config.cleanup_dead_servers);
        assert!(!config.last_contact_threshold.is_empty());
        assert!(config.create_index > 0);

        // CAS with wrong index should fail
        let result = service
            .set_autopilot_config(config.clone(), Some(999))
            .await;
        assert!(!result.unwrap());

        // CAS with correct index should succeed
        let result = service
            .set_autopilot_config(config.clone(), Some(config.modify_index))
            .await;
        assert!(result.unwrap());
    }

    #[test]
    fn test_autopilot_health() {
        let service = test_service();
        let health = service.get_autopilot_health();
        assert!(health.healthy);
        assert_eq!(health.servers.len(), 1);
        let server = &health.servers[0];
        assert!(server.healthy);
        assert!(!server.id.is_empty());
        assert!(!server.name.is_empty());
        assert!(health.failure_tolerance >= 0);
    }

    /// Generates a valid AES-256 key (32 bytes base64-encoded), for tests.
    fn make_valid_key(seed: u8) -> String {
        base64::engine::general_purpose::STANDARD.encode([seed; 32])
    }

    #[test]
    fn test_keyring_validate_key_format() {
        // Valid key: 32 bytes base64-encoded.
        let valid_key = make_valid_key(0xAA);
        let result = validate_key_format(&valid_key);
        assert!(result.is_ok());
        assert_eq!(result.unwrap().len(), 32);

        // Invalid base64.
        let result = validate_key_format("not-valid-base64!!!");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Invalid base64 key"));

        // Length too short (16 bytes = AES-128, not accepted).
        let short_key = base64::engine::general_purpose::STANDARD.encode([0u8; 16]);
        let result = validate_key_format(&short_key);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("32 bytes"));

        // Length too long (64 bytes).
        let long_key = base64::engine::general_purpose::STANDARD.encode([0u8; 64]);
        let result = validate_key_format(&long_key);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("32 bytes"));
    }

    #[test]
    fn test_keyring_install_invalid_key() {
        let service = test_service();

        // Invalid key format should return an error.
        let result = service.install_key("invalid-key");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Invalid base64 key"));

        // Key with wrong length.
        let short_key = base64::engine::general_purpose::STANDARD.encode([0u8; 16]);
        let result = service.install_key(&short_key);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("32 bytes"));
    }

    #[test]
    fn test_keyring_relay_factor_validation() {
        // relay_factor 0-5 is valid.
        assert!(validate_relay_factor(None).is_ok());
        assert!(validate_relay_factor(Some(0)).is_ok());
        assert!(validate_relay_factor(Some(3)).is_ok());
        assert!(validate_relay_factor(Some(5)).is_ok());

        // relay_factor > 5 is invalid.
        let result = validate_relay_factor(Some(6));
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .contains("relay-factor must be between 0 and 5")
        );
    }

    #[test]
    fn test_keyring_local_only_only_for_list() {
        // Parse the local_only parameter.
        assert!(!parse_local_only(&None));
        assert!(parse_local_only(&Some("true".to_string())));
        assert!(parse_local_only(&Some("1".to_string())));
        assert!(parse_local_only(&Some("yes".to_string())));
        assert!(!parse_local_only(&Some("false".to_string())));
        assert!(!parse_local_only(&Some("".to_string())));
    }

    #[test]
    fn test_keyring_list_returns_keyring_responses() {
        let service = test_service();

        // By default return both LAN and WAN responses.
        let responses = service.list_keys(false);
        assert_eq!(responses.responses.len(), 2);

        // LAN response (WAN=false)
        let lan = &responses.responses[0];
        assert!(!lan.wan);
        assert_eq!(lan.datacenter, "dc1");
        assert_eq!(lan.num_nodes, 1);
        assert!(!lan.keys.is_empty());
        assert!(!lan.primary_keys.is_empty());

        // WAN response (WAN=true)
        let wan = &responses.responses[1];
        assert!(wan.wan);
        assert_eq!(wan.datacenter, "dc1");
        assert_eq!(wan.num_nodes, 1);
        assert!(!wan.keys.is_empty());
        assert!(!wan.primary_keys.is_empty());

        // When local_only=true, return only the LAN response.
        let responses = service.list_keys(true);
        assert_eq!(responses.responses.len(), 1);
        assert!(!responses.responses[0].wan);
    }

    /// `list_keys` used to resolve the primary key with `try_read().ok()`,
    /// which returned an empty `primary_keys` map whenever a writer held the
    /// slot — a wrong answer instead of a short wait. Hold the write lock and
    /// prove the reader blocks and then still reports the primary key.
    #[test]
    fn test_keyring_list_waits_for_a_contended_primary_key_slot() {
        use std::time::Duration;

        let service = test_service();
        let write_guard = service
            .primary_key
            .write()
            .expect("primary key slot uncontended before the test");

        let responses = std::thread::scope(|scope| {
            let reader = scope.spawn(|| service.list_keys(false));
            std::thread::sleep(Duration::from_millis(50));
            assert!(
                !reader.is_finished(),
                "list_keys must wait for the writer, not fail open on try_read"
            );
            drop(write_guard);
            reader.join().expect("list_keys thread")
        });
        assert!(
            !responses.responses[0].primary_keys.is_empty(),
            "contention must not silently produce an answer without a primary key"
        );
    }

    /// Architecture guard: reintroducing a fail-open read or an async lock
    /// that a sync `list_keys` cannot await must turn this test red.
    #[test]
    fn test_primary_key_read_is_not_fail_open() {
        let src = include_str!("operator.rs");
        let tests_start = src
            .find("#[cfg(test)]\nmod tests")
            .expect("tests module must exist");
        let production = &src[..tests_start];
        assert!(
            !production.contains("try_read().ok()"),
            "a contended primary-key read must not silently return None"
        );
        assert!(
            production.contains("primary_key: Arc<std::sync::RwLock<Option<String>>>"),
            "the primary-key slot must stay synchronously readable from list_keys"
        );
        assert!(
            production.contains("poisoned.into_inner()"),
            "primary-key reads must be blocking and poison-tolerant"
        );
    }

    #[test]
    fn test_keyring_install_duplicate_key() {
        let service = test_service();
        let key = make_valid_key(0x42);

        // First install.
        let result = service.install_key(&key);
        assert!(result.is_ok());

        // Installing the same key a second time should not error (idempotent).
        let result = service.install_key(&key);
        assert!(result.is_ok());

        // The key should exist only once.
        let responses = service.list_keys(false);
        let count = responses.responses[0].keys.get(&key).copied().unwrap_or(0);
        assert_eq!(
            count, 1,
            "duplicate install should not create a second entry"
        );
    }

    #[tokio::test]
    async fn test_keyring_full_rotation() {
        let service = test_service();

        // Get the initial primary key.
        let initial = service.list_keys(false);
        let initial_primary = initial.responses[0]
            .primary_keys
            .keys()
            .next()
            .cloned()
            .expect("should have an initial primary key");

        // Step 1: install a new key.
        let new_key = make_valid_key(0x99);
        let result = service.install_key(&new_key);
        assert!(result.is_ok(), "install should succeed");

        // Confirm the new key is in the keyring.
        let responses = service.list_keys(false);
        assert!(
            responses.responses[0].keys.contains_key(&new_key),
            "new key should be in keyring after install"
        );

        // Step 2: use the new key (switch primary).
        let result = service.use_key(&new_key).await;
        assert!(result.is_ok(), "use should succeed");

        // Confirm the primary key has switched.
        let responses = service.list_keys(false);
        let current_primary = responses.responses[0]
            .primary_keys
            .keys()
            .next()
            .cloned()
            .expect("should have a primary key");
        assert_eq!(
            current_primary, new_key,
            "primary key should be the new key after use"
        );

        // Step 3: remove the old key.
        let result = service.remove_key(&initial_primary).await;
        assert!(result.is_ok(), "remove old key should succeed");

        // Confirm the old key has been removed.
        let responses = service.list_keys(false);
        assert!(
            !responses.responses[0].keys.contains_key(&initial_primary),
            "old key should be removed"
        );
        assert!(
            responses.responses[0].keys.contains_key(&new_key),
            "new key should still be present"
        );
    }

    #[tokio::test]
    async fn test_keyring_remove_primary_fails() {
        let service = test_service();
        let key = make_valid_key(0x77);
        service.install_key(&key).unwrap();
        service.use_key(&key).await.unwrap();

        // Removing the primary key should return an error.
        let result = service.remove_key(&key).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Cannot remove primary key"));
    }

    #[tokio::test]
    async fn test_keyring_use_nonexistent_fails() {
        let service = test_service();
        let valid_key = make_valid_key(0xEE);

        // Using a valid key not in the keyring should return an error.
        let result = service.use_key(&valid_key).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("not found in keyring"));
    }

    #[test]
    fn test_keyring_install_multiple() {
        let service = test_service();

        let key_a = make_valid_key(0x01);
        let key_b = make_valid_key(0x02);
        let key_c = make_valid_key(0x03);

        service.install_key(&key_a).unwrap();
        service.install_key(&key_b).unwrap();
        service.install_key(&key_c).unwrap();

        let responses = service.list_keys(false);
        assert!(responses.responses[0].keys.len() >= 3);
        assert!(responses.responses[0].keys.contains_key(&key_a));
        assert!(responses.responses[0].keys.contains_key(&key_b));
        assert!(responses.responses[0].keys.contains_key(&key_c));
    }

    #[tokio::test]
    async fn test_keyring_use_and_remove() {
        let service = test_service();

        let key_1 = make_valid_key(0x11);
        let key_2 = make_valid_key(0x22);

        service.install_key(&key_1).unwrap();
        service.install_key(&key_2).unwrap();

        // Set key-1 as primary
        service.use_key(&key_1).await.unwrap();

        // Remove key-2 (non-primary) should succeed
        assert!(service.remove_key(&key_2).await.is_ok());

        // key-1 should remain
        let responses = service.list_keys(false);
        assert!(responses.responses[0].keys.contains_key(&key_1));
        assert!(!responses.responses[0].keys.contains_key(&key_2));
    }

    #[test]
    fn test_autopilot_state() {
        let service = test_service();
        let state = service.get_autopilot_state();
        assert!(state.healthy);
        assert_eq!(state.servers.len(), 1);
        assert!(!state.leader.is_empty());
        assert!(!state.voters.is_empty());
        assert!(state.failure_tolerance >= 0);
        let server = state.servers.values().next().unwrap();
        assert!(server.healthy);
        assert!(!server.id.is_empty());
    }

    #[tokio::test]
    async fn test_autopilot_config_update_without_cas() {
        let service = test_service();
        let mut config = service.get_autopilot_config().await;

        config.cleanup_dead_servers = false;
        config.last_contact_threshold = "500ms".to_string();

        let result = service.set_autopilot_config(config.clone(), None).await;
        assert!(result.unwrap());

        let updated = service.get_autopilot_config().await;
        assert!(!updated.cleanup_dead_servers);
        assert_eq!(updated.last_contact_threshold, "500ms");
    }

    #[actix_web::test]
    async fn test_transfer_leader_standalone_returns_success() {
        use actix_web::{App, test};

        // In standalone mode (no raft_node), transfer-leader returns
        // success with a "Standalone mode" warning — no actual transfer
        // is needed because there is only one node.
        let cm: Arc<dyn ClusterManager> = Arc::new(TestClusterManager::new());
        let operator_service = web::Data::new(ConsulOperatorService::new(cm));
        let acl_service = web::Data::new(AclService::disabled());

        let app = test::init_service(
            App::new()
                .app_data(operator_service.clone())
                .app_data(acl_service.clone())
                .route(
                    "/v1/operator/raft/transfer-leader",
                    web::post().to(transfer_leader),
                ),
        )
        .await;

        let req = test::TestRequest::post()
            .uri("/v1/operator/raft/transfer-leader")
            .to_request();
        let resp = test::call_service(&app, req).await;
        assert!(resp.status().is_success());

        let body: TransferLeaderResponse = test::read_body_json(resp).await;
        assert!(
            body.success,
            "transfer-leader should report success in standalone mode"
        );
        let warning = body
            .warning
            .as_deref()
            .expect("standalone mode should include a warning");
        assert!(
            warning.contains("Standalone mode"),
            "warning should mention standalone mode, got: {}",
            warning
        );
    }

    #[actix_web::test]
    async fn test_transfer_leader_standalone_with_target_returns_success() {
        use actix_web::{App, test};

        // Even with a target ID specified, standalone mode short-circuits
        // to success because there is no RaftNode to perform the transfer.
        let cm: Arc<dyn ClusterManager> = Arc::new(TestClusterManager::new());
        let operator_service = web::Data::new(ConsulOperatorService::new(cm));
        let acl_service = web::Data::new(AclService::disabled());

        let app = test::init_service(
            App::new()
                .app_data(operator_service.clone())
                .app_data(acl_service.clone())
                .route(
                    "/v1/operator/raft/transfer-leader",
                    web::post().to(transfer_leader),
                ),
        )
        .await;

        let req = test::TestRequest::post()
            .uri("/v1/operator/raft/transfer-leader?id=127.0.0.1:8848")
            .to_request();
        let resp = test::call_service(&app, req).await;
        assert!(
            resp.status().is_success(),
            "standalone mode should succeed regardless of target"
        );

        let body: TransferLeaderResponse = test::read_body_json(resp).await;
        assert!(body.success);
    }

    #[actix_web::test]
    async fn test_operator_utilization_returns_501_enterprise_body() {
        use actix_web::{App, test};

        let acl_service = web::Data::new(AclService::disabled());

        let app = test::init_service(App::new().app_data(acl_service.clone()).route(
            "/v1/operator/utilization",
            web::put().to(get_operator_utilization),
        ))
        .await;

        let req = test::TestRequest::put()
            .uri("/v1/operator/utilization")
            .to_request();
        let resp = test::call_service(&app, req).await;
        assert_eq!(
            resp.status().as_u16(),
            501,
            "utilization must return HTTP 501 Not Implemented on OSS"
        );

        let body_bytes = test::read_body(resp).await;
        let body_str = std::str::from_utf8(&body_bytes).expect("utf-8 body");
        assert_eq!(body_str, UTILIZATION_ENTERPRISE_BODY);
        assert!(
            body_str.contains("Enterprise"),
            "body must contain the Enterprise marker for SDK branching",
        );
    }

    #[test]
    fn test_raft_configuration_has_valid_data() {
        let service = test_service();
        let config = service.get_raft_configuration();

        let server = &config.servers[0];
        assert!(!server.id.is_empty());
        assert!(!server.node.is_empty());
        assert!(!server.address.is_empty());
        assert!(server.address.contains(':')); // host:port format
    }

    /// Multi-member stub whose Raft leader is deliberately **not** the first
    /// member, so a member-order shortcut cannot satisfy the assertions below.
    struct MultiNodeClusterManager {
        members: Vec<ExtendedMemberInfo>,
        leader: Option<String>,
    }

    fn member_at(ip: &str) -> ExtendedMemberInfo {
        ExtendedMemberInfo {
            ip: ip.to_string(),
            port: 8848,
            address: format!("{}:8848", ip),
            state: MemberState::Up,
            extend_info: std::collections::BTreeMap::new(),
        }
    }

    fn member_at_port(ip: &str, port: u16) -> ExtendedMemberInfo {
        ExtendedMemberInfo {
            ip: ip.to_string(),
            port,
            address: format!("{}:{}", ip, port),
            state: MemberState::Up,
            extend_info: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn test_leader_member_index_prefers_exact_match_on_shared_host() {
        // Single-host topology: every member shares `127.0.0.1`, so a host-only
        // match would mark all three of them as leader.
        let members = vec![
            member_at_port("127.0.0.1", 8848),
            member_at_port("127.0.0.1", 8858),
            member_at_port("127.0.0.1", 8868),
        ];
        assert_eq!(
            leader_member_index(&members, Some("127.0.0.1:8858")),
            Some(1)
        );
        assert_eq!(leader_member_index(&members, None), None);
        // Raft listener address (`7858` = `8858 - 1000`) maps back onto the
        // second member instead of matching every member by host.
        assert_eq!(
            leader_member_index(&members, Some("127.0.0.1:7858")),
            Some(1)
        );
        // Neither an exact nor a shifted match, and the host is ambiguous, so
        // no member is marked rather than every member being marked.
        assert_eq!(leader_member_index(&members, Some("127.0.0.1:7999")), None);
    }

    impl ClusterManager for MultiNodeClusterManager {
        fn is_standalone(&self) -> bool {
            false
        }
        fn is_leader(&self) -> bool {
            self.leader
                .as_deref()
                .is_some_and(|l| address_host(l) == address_host(&self.members[0].address))
        }
        fn is_cluster_healthy(&self) -> bool {
            true
        }
        fn leader_address(&self) -> Option<String> {
            self.leader.clone()
        }
        fn local_address(&self) -> &str {
            &self.members[0].address
        }
        fn member_count(&self) -> usize {
            self.members.len()
        }
        fn all_members_extended(&self) -> Vec<ExtendedMemberInfo> {
            self.members.clone()
        }
        fn healthy_members_extended(&self) -> Vec<ExtendedMemberInfo> {
            self.members.clone()
        }
        fn get_member(&self, address: &str) -> Option<ExtendedMemberInfo> {
            self.members.iter().find(|m| m.address == address).cloned()
        }
        fn get_self_member(&self) -> ExtendedMemberInfo {
            self.members[0].clone()
        }
        fn health_summary(&self) -> ClusterHealthSummary {
            let total = self.members.len();
            ClusterHealthSummary {
                total,
                up: total,
                ..Default::default()
            }
        }
        fn refresh_self(&self) {}
        fn is_self(&self, address: &str) -> bool {
            address == self.members[0].address
        }
        fn update_member_state(&self, _address: &str, _state: &str) -> Result<String, String> {
            Ok("UP".to_string())
        }
    }

    fn multi_node_service(leader: Option<&str>) -> ConsulOperatorService {
        let cm: Arc<dyn ClusterManager> = Arc::new(MultiNodeClusterManager {
            members: vec![
                member_at("10.0.0.1"),
                member_at("10.0.0.2"),
                member_at("10.0.0.3"),
            ],
            leader: leader.map(str::to_string),
        });
        ConsulOperatorService::new(cm)
    }

    #[test]
    fn test_address_host_strips_port_and_ipv6_brackets() {
        assert_eq!(address_host("10.0.0.1:8848"), "10.0.0.1");
        assert_eq!(address_host("10.0.0.1:7848"), "10.0.0.1");
        assert_eq!(address_host("[::1]:8848"), "::1");
        assert_eq!(address_host("host-without-port"), "host-without-port");
    }

    #[test]
    fn test_raft_configuration_marks_observed_raft_leader() {
        // The leader is the third member and arrives as a Raft listener
        // address (`ip:7848`) while members carry the HTTP port (`ip:8848`).
        let config = multi_node_service(Some("10.0.0.3:7848")).get_raft_configuration();
        assert_eq!(config.servers.len(), 3);
        assert!(
            !config.servers[0].leader,
            "member order implies no leadership"
        );
        assert!(!config.servers[1].leader);
        assert!(config.servers[2].leader);
        assert_eq!(config.servers.iter().filter(|s| s.leader).count(), 1);
    }

    #[test]
    fn test_raft_configuration_reports_no_leader_before_election() {
        let config = multi_node_service(None).get_raft_configuration();
        assert!(config.servers.iter().all(|s| !s.leader));
    }

    #[test]
    fn test_autopilot_health_and_state_follow_raft_leader() {
        let service = multi_node_service(Some("10.0.0.3:7848"));
        let health = service.get_autopilot_health();
        assert_eq!(health.servers.iter().filter(|s| s.leader).count(), 1);
        assert!(health.servers[2].leader);

        let state = service.get_autopilot_state();
        assert_eq!(state.leader, "10.0.0.3:8848");
    }

    #[test]
    fn test_autopilot_state_leader_is_empty_without_leader() {
        let state = multi_node_service(None).get_autopilot_state();
        assert_eq!(state.leader, "");
    }
}
