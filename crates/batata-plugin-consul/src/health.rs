// Consul Health API HTTP handlers
// Implements Consul-compatible health check endpoints
// Uses InstanceCheckRegistry for unified health check management

use std::sync::Arc;
use std::time::Duration;

use actix_web::{HttpRequest, HttpResponse, web};

use batata_naming::healthcheck::registry::{
    CheckStatus, CheckType as RegistryCheckType, InstanceCheckConfig, InstanceCheckRegistry,
    build_instance_key, qualify_check_key,
};

/// Convert Consul status string to CheckStatus
fn check_status_from_consul(s: &str) -> CheckStatus {
    match s.to_lowercase().as_str() {
        "passing" => CheckStatus::Passing,
        "warning" => CheckStatus::Warning,
        "critical" => CheckStatus::Critical,
        _ => CheckStatus::Critical,
    }
}

/// Convert Consul check type string to RegistryCheckType
fn check_type_from_consul(s: &str) -> RegistryCheckType {
    RegistryCheckType::from_str_value(s)
}

use crate::acl::{AclService, ListAclFilter, ResourceType};
use crate::check_index::ConsulCheckIndex;
use crate::constants::CF_CONSUL_HEALTH_CHECKS;
use crate::consul_meta::{ConsulResponseMeta, consul_ok};
use crate::index_provider::{ConsulIndexProvider, ConsulTable};
use crate::model::{
    AgentService, AgentServiceRegistration, CONSUL_INTERNAL_CLUSTER, CONSUL_INTERNAL_GROUP,
    CONSUL_INTERNAL_NAMESPACE, CheckRegistration, CheckStatusUpdate, CheckUpdateParams,
    ConsulDatacenterConfig, ConsulError, ConsulErrorBody, HealthCheck, HealthQueryParams, Node,
    ServiceHealth, ServiceQueryParams,
};
use crate::naming_store::ConsulNamingStore;
use crate::peering::ConsulPeeringService;
use crate::plugin::{standalone_delete, standalone_put};
use crate::raft::{ConsulRaftRequest, ConsulRaftResponse};

/// Handle blocking query wait if `index` query parameter is set.
/// Returns once index advances past the target or timeout elapses.
async fn maybe_block(index_provider: &ConsulIndexProvider, index: Option<u64>, wait: Option<&str>) {
    if let Some(target_index) = index {
        let timeout = wait.and_then(ConsulIndexProvider::parse_wait_duration);
        index_provider
            .wait_for_change(ConsulTable::Catalog, target_index, timeout)
            .await;
    }
}

/// Service-scoped blocking wait for `/v1/health/service/{name}`.
/// Matches upstream's memdb watch on the queried service so a check flip on
/// another service does not wake thousands of unrelated long-polls.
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

/// Callback type for scheduling active health checks in the reactor.
pub type CheckScheduler = Arc<dyn Fn(&str) + Send + Sync>;

/// Minimal Raft seam for check-config writes. Production uses
/// `ConsulRaftWriter`; tests can record the exact requests emitted by the
/// check HTTP handlers without booting an openraft cluster.
#[async_trait::async_trait]
pub trait HealthCheckRaftSink: Send + Sync {
    /// Propose one Consul request and return the replicated response.
    async fn write(&self, request: ConsulRaftRequest) -> Result<ConsulRaftResponse, String>;
}

#[async_trait::async_trait]
impl HealthCheckRaftSink for crate::raft::ConsulRaftWriter {
    async fn write(&self, request: ConsulRaftRequest) -> Result<ConsulRaftResponse, String> {
        crate::raft::ConsulRaftWriter::write(self, request)
            .await
            .map_err(|e| e.to_string())
    }
}

/// Consul Health Check service backed by InstanceCheckRegistry.
/// All check operations delegate to the unified registry, which immediately
/// syncs health status changes to the naming service.
///
/// When a scheduler is set, active checks (HTTP/TCP/gRPC/Script/Docker) are
/// automatically scheduled for periodic execution upon registration.
///
/// Alias checks are registered as TTL checks and their status is mirrored
/// from the aliased service/node check via `sync_alias_checks()`.
#[derive(Clone)]
pub struct ConsulHealthService {
    registry: Arc<InstanceCheckRegistry>,
    check_index: Arc<ConsulCheckIndex>,
    /// Node name for this agent
    node_name: String,
    /// Optional callback for scheduling active health checks in the reactor.
    check_scheduler: Arc<std::sync::RwLock<Option<CheckScheduler>>>,
    /// Alias check mappings: alias_check_id → (aliased_service_id or aliased_node)
    alias_map: Arc<dashmap::DashMap<String, AliasTarget>>,
    /// Optional Raft sink for cluster-mode check-config writes. When present,
    /// register/deregister are authoritative only after the FSM applies them.
    raft_sink: Option<Arc<dyn HealthCheckRaftSink>>,
    /// Persistent RocksDB for embedded standalone check-config writes.
    standalone_db: Option<Arc<rocksdb::DB>>,
    /// Shared Consul naming store used to propagate a service's tags onto
    /// its checks, matching upstream `structs.HealthCheck.ServiceTags`.
    naming_store: Option<Arc<crate::naming_store::ConsulNamingStore>>,
}

/// Target of an alias check (either a service ID or a node name).
#[derive(Clone, Debug)]
pub enum AliasTarget {
    /// Alias to a service check by service ID.
    Service(String),
    /// Alias to a node's checks by node name.
    Node(String),
}

impl ConsulHealthService {
    /// The `new` associated function.
    pub fn new(registry: Arc<InstanceCheckRegistry>, check_index: Arc<ConsulCheckIndex>) -> Self {
        let node_name = hostname::get()
            .map(|h| h.to_string_lossy().to_string())
            .unwrap_or_else(|_| "batata-node".to_string());
        Self {
            registry,
            check_index,
            node_name,
            check_scheduler: Arc::new(std::sync::RwLock::new(None)),
            alias_map: Arc::new(dashmap::DashMap::new()),
            raft_sink: None,
            standalone_db: None,
            naming_store: None,
        }
    }

    /// The `with_node_name` method.
    pub fn with_node_name(mut self, node_name: String) -> Self {
        self.node_name = node_name;
        self
    }

    /// Attach the Raft sink used to replicate check-config writes in cluster
    /// mode. Tests pass a recording sink to assert the exact requests.
    pub fn with_raft_sink(mut self, sink: Arc<dyn HealthCheckRaftSink>) -> Self {
        self.raft_sink = Some(sink);
        self
    }

    /// Attach persistent embedded RocksDB for standalone check-config writes.
    pub fn with_standalone_rocks(mut self, db: Arc<rocksdb::DB>) -> Self {
        self.standalone_db = Some(db);
        self
    }

    /// Attach the shared naming store so service tags are propagated to
    /// checks on `/v1/agent/checks` and `/v1/health/*` responses.
    pub fn with_naming_store(
        mut self,
        naming_store: Arc<crate::naming_store::ConsulNamingStore>,
    ) -> Self {
        self.naming_store = Some(naming_store);
        self
    }

    /// Persist a check-config mutation through the FSM in cluster mode, or
    /// directly into the same RocksDB CF in embedded standalone mode. A
    /// rejected Raft apply is surfaced as an error so the leader cannot
    /// acknowledge a config that was never committed.
    async fn write_check_config(&self, request: ConsulRaftRequest) -> Result<(), String> {
        if let Some(ref sink) = self.raft_sink {
            let response = sink.write(request).await?;
            return if response.success {
                Ok(())
            } else {
                Err(response
                    .message
                    .unwrap_or_else(|| "Raft apply rejected the check write".to_string()))
            };
        }
        if let Some(ref db) = self.standalone_db {
            match request {
                ConsulRaftRequest::HealthCheckRegister {
                    check_id,
                    config_json,
                } => standalone_put(
                    db,
                    CF_CONSUL_HEALTH_CHECKS,
                    &check_id,
                    config_json.as_bytes(),
                ),
                ConsulRaftRequest::HealthCheckDeregister { check_id } => {
                    standalone_delete(db, CF_CONSUL_HEALTH_CHECKS, &check_id);
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Set a callback for scheduling active health checks.
    ///
    /// When set, registering an active check (HTTP/TCP/gRPC/MySQL) will
    /// automatically call this to schedule periodic execution.
    pub fn set_check_scheduler(&self, scheduler: CheckScheduler) {
        *self
            .check_scheduler
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(scheduler);
    }

    /// Get a reference to the check scheduler lock.
    ///
    /// Used by the agent reload endpoint to re-schedule all active checks.
    pub fn check_scheduler_lock(&self) -> &std::sync::RwLock<Option<CheckScheduler>> {
        &self.check_scheduler
    }

    /// Get registry reference
    pub fn registry(&self) -> &Arc<InstanceCheckRegistry> {
        &self.registry
    }

    /// Get check index reference
    pub fn check_index(&self) -> Arc<ConsulCheckIndex> {
        self.check_index.clone()
    }

    /// Registry key for a check id coming from this agent's API surface.
    ///
    /// Consul identifies a check by `(node, check_id)`, and the registry is
    /// keyed accordingly, so every agent-level lookup by bare id (what the
    /// HTTP API — `/v1/agent/check/pass/<id>`, `/v1/agent/check/deregister/<id>`
    /// — talks in) has to be qualified with the owning node first.
    pub fn check_key(&self, check_id: &str) -> String {
        qualify_check_key(&self.node_name, check_id)
    }

    /// Update check status (pass/warn/fail). Immediately syncs to NamingService.
    /// Also syncs alias checks so they mirror the updated status.
    pub async fn update_check_status_async(
        &self,
        check_id: &str,
        status: &str,
        output: Option<String>,
    ) -> Result<(), String> {
        let check_status = check_status_from_consul(status);
        let check_key = self.check_key(check_id);
        self.registry
            .ttl_update(&check_key, check_status, output)
            .await;
        // Sync alias checks after any status change
        self.sync_alias_checks().await;
        Ok(())
    }

    /// Register a health check via the unified registry.
    ///
    /// Supports all Consul check types: TTL, HTTP, TCP, gRPC, Script, Docker,
    /// and Alias. Alias checks are registered as TTL checks whose status is
    /// mirrored from the aliased service/node via `sync_alias_checks()`.
    pub async fn register_check(&self, registration: CheckRegistration) -> Result<(), String> {
        if let Err(rej) = registration.validate_supported() {
            return Err(rej.message().to_string());
        }

        let check_id = registration.effective_check_id();
        let check_type_str = registration.check_type();

        // Handle alias checks: store the mapping and register as TTL.
        // The actual status will be mirrored from the aliased check.
        let mut effective_check_type_str = check_type_str;
        if check_type_str == "alias" {
            if let Some(ref svc) = registration.alias_service {
                self.alias_map
                    .insert(check_id.clone(), AliasTarget::Service(svc.clone()));
            } else if let Some(ref node) = registration.alias_node {
                self.alias_map
                    .insert(check_id.clone(), AliasTarget::Node(node.clone()));
            }
            // Alias checks use TTL mechanism with the configured interval as TTL
            effective_check_type_str = "ttl";
        }

        let check_type = check_type_from_consul(effective_check_type_str);

        // Parse TTL if present
        let ttl = registration
            .ttl
            .as_ref()
            .and_then(|s| crate::consul_meta::parse_go_duration(s));

        // Parse interval
        let interval = registration
            .interval
            .as_ref()
            .and_then(|s| crate::consul_meta::parse_go_duration(s))
            .unwrap_or(Duration::from_secs(10));

        // Parse timeout. Upstream `structs.CheckDefinition.HealthCheck` echoes
        // the declared timeout (`"0s"` when omitted) while the active checker
        // applies its own fallback; keep both so execution stays bounded and
        // the wire projection matches Consul 2.1.1.
        let declared_timeout = registration
            .timeout
            .as_ref()
            .and_then(|s| crate::consul_meta::parse_go_duration(s));
        let timeout = declared_timeout.unwrap_or(Duration::from_secs(5));

        // Parse deregister critical after
        let deregister_critical_after = registration
            .deregister_critical_service_after
            .as_ref()
            .and_then(|s| crate::consul_meta::parse_go_duration(s));

        // Parse initial status
        let initial_status = registration
            .status
            .as_ref()
            .map(|s| check_status_from_consul(s))
            .unwrap_or(CheckStatus::Critical);

        let config = InstanceCheckConfig {
            check_id: check_id.clone(),
            name: registration.name.clone(),
            check_type,
            namespace: CONSUL_INTERNAL_NAMESPACE.to_string(),
            group_name: CONSUL_INTERNAL_GROUP.to_string(),
            service_name: registration
                .service_name
                .clone()
                .or_else(|| registration.service_id.clone())
                .unwrap_or_default(),
            ip: registration
                .ip
                .clone()
                .unwrap_or_else(|| "0.0.0.0".to_string()),
            port: registration.port.unwrap_or(0),
            cluster_name: CONSUL_INTERNAL_CLUSTER.to_string(),
            http_url: registration.http.clone(),
            tls_skip_verify: registration.tls_skip_verify.unwrap_or(false),
            tcp_addr: registration.tcp.clone(),
            grpc_addr: registration.grpc.clone(),
            db_url: None, // Consul doesn't use database health checks
            script: registration.script.clone(),
            args: registration.args.clone(),
            docker_container_id: registration.docker_container_id.clone(),
            interval,
            timeout,
            wire_timeout: declared_timeout,
            ttl,
            success_before_passing: 0,
            failures_before_critical: 0,
            deregister_critical_after,
            initial_status,
            notes: registration.notes.clone().unwrap_or_default(),
            service_tags: vec![],
            // Consul identifies a check by (node, check_id). Stamping the
            // owning node here makes the registry key node-qualified, which is
            // what keeps `serfHealth` on one agent from being overwritten by
            // `serfHealth` on another when status updates replicate through
            // Raft.
            node: self.node_name.clone(),
        };

        // Register in check index for service_id → instance lookup
        if let Some(ref svc_id) = registration.service_id
            && !svc_id.is_empty()
        {
            use batata_naming::healthcheck::registry::{
                build_check_service_key, build_instance_key,
            };
            let service_name = registration
                .service_name
                .as_deref()
                .or(registration.service_id.as_deref())
                .unwrap_or_default();
            let ip = registration.ip.as_deref().unwrap_or("0.0.0.0");
            let port = registration.port.unwrap_or(0);
            let svc_key = build_check_service_key(
                CONSUL_INTERNAL_NAMESPACE,
                CONSUL_INTERNAL_GROUP,
                service_name,
            );
            let inst_key = build_instance_key(
                CONSUL_INTERNAL_NAMESPACE,
                CONSUL_INTERNAL_GROUP,
                service_name,
                ip,
                port,
                CONSUL_INTERNAL_CLUSTER,
            );
            self.check_index.register(svc_id, &svc_key, &inst_key);
            // Register check_id → consul_service_id reverse mapping
            self.check_index.register_check(&check_id, svc_id);
        }

        let is_active = config.check_type.is_active();
        // The reactor keys tasks by the registry key, which is node-qualified.
        let check_key = config.registry_key();
        // Persist the config through the FSM in cluster mode, or into the
        // shared RocksDB in persistent embedded standalone mode, so every
        // path survives a restart with the same check definitions.
        let persisted_json = if self.raft_sink.is_some() || self.standalone_db.is_some() {
            Some(
                serde_json::to_string(&config)
                    .map_err(|e| format!("Failed to serialize health check config: {}", e))?,
            )
        } else {
            None
        };
        self.registry.register_check(config);
        if let Some(config_json) = persisted_json {
            self.write_check_config(ConsulRaftRequest::HealthCheckRegister {
                check_id: check_key.clone(),
                config_json,
            })
            .await?;
        }

        // Schedule active checks (HTTP/TCP/gRPC/MySQL) for periodic execution
        if is_active
            && let Some(scheduler) = self
                .check_scheduler
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
        {
            scheduler(&check_key);
        }

        Ok(())
    }

    /// Deregister a health check
    pub async fn deregister_check(&self, check_id: &str) -> Result<(), String> {
        let check_key = self.check_key(check_id);
        if !self.registry.has_check(&check_key) {
            return Err(format!("Check not found: {}", check_id));
        }
        self.check_index.remove_check(check_id);
        self.alias_map.remove(check_id);
        self.registry.deregister_check(&check_key);
        self.write_check_config(ConsulRaftRequest::HealthCheckDeregister {
            check_id: check_key,
        })
        .await?;
        Ok(())
    }

    /// Deregister all checks attached to an instance and replicate every
    /// removal through the FSM. Used by service/node deregistration so a
    /// follower does not resurrect stale check configs on restart.
    pub async fn deregister_instance_checks_replicated(
        &self,
        instance_key: &str,
    ) -> Result<(), String> {
        let check_keys = self.registry.get_check_keys_for_instance(instance_key);
        self.registry.deregister_all_instance_checks(instance_key);
        for check_key in check_keys {
            self.write_check_config(ConsulRaftRequest::HealthCheckDeregister {
                check_id: check_key,
            })
            .await?;
        }
        Ok(())
    }

    /// Sync all alias checks: read the aliased check's status and mirror it.
    ///
    /// Should be called periodically (e.g., by the plugin's background task)
    /// or whenever a check status changes. For each alias check, looks up the
    /// aliased service's checks or node's checks, computes the aggregate
    /// status (worst of all), and updates the alias check via TTL update.
    pub async fn sync_alias_checks(&self) {
        // Collect alias mappings to avoid holding the map lock across await points
        let mappings: Vec<(String, AliasTarget)> = self
            .alias_map
            .iter()
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect();

        for (alias_check_id, target) in mappings {
            let aliased_status = match &target {
                AliasTarget::Service(service_id) => {
                    // Get all checks for the aliased service and compute worst status
                    let checks = self.get_service_checks(service_id).await;
                    if checks.is_empty() {
                        // Aliased service has no checks → the alias stays
                        // healthy.
                        //
                        // Consul starts an alias at `HealthPassing` with the
                        // message "No checks found." and only degrades to
                        // critical when the aliased service does not exist at
                        // all (`agent/checks/alias.go:260-295`). A service with
                        // zero checks is healthy, so treating it as critical
                        // would additionally make `?passing` hide every
                        // check-less service.
                        batata_naming::healthcheck::registry::CheckStatus::Passing
                    } else {
                        // Worst status wins (critical > warning > passing)
                        let mut worst = batata_naming::healthcheck::registry::CheckStatus::Passing;
                        for c in &checks {
                            let s = check_status_from_consul(&c.status);
                            if matches!(
                                s,
                                batata_naming::healthcheck::registry::CheckStatus::Critical
                            ) {
                                worst = batata_naming::healthcheck::registry::CheckStatus::Critical;
                                break;
                            } else if matches!(
                                s,
                                batata_naming::healthcheck::registry::CheckStatus::Warning
                            ) && !matches!(
                                worst,
                                batata_naming::healthcheck::registry::CheckStatus::Critical
                            ) {
                                worst = batata_naming::healthcheck::registry::CheckStatus::Warning;
                            }
                        }
                        worst
                    }
                }
                AliasTarget::Node(node_name) => {
                    // Get all checks for the node and compute worst status
                    let all_checks = self.get_all_checks().await;
                    let node_checks: Vec<&HealthCheck> =
                        all_checks.iter().filter(|c| &c.node == node_name).collect();
                    if node_checks.is_empty() {
                        // Aliased node has no checks → the alias stays healthy.
                        // Same reasoning as the service branch above: Consul
                        // defaults an alias to passing and only reports
                        // critical when the aliased target does not exist.
                        batata_naming::healthcheck::registry::CheckStatus::Passing
                    } else {
                        let mut worst = batata_naming::healthcheck::registry::CheckStatus::Passing;
                        for c in &node_checks {
                            let s = check_status_from_consul(&c.status);
                            if matches!(
                                s,
                                batata_naming::healthcheck::registry::CheckStatus::Critical
                            ) {
                                worst = batata_naming::healthcheck::registry::CheckStatus::Critical;
                                break;
                            } else if matches!(
                                s,
                                batata_naming::healthcheck::registry::CheckStatus::Warning
                            ) && !matches!(
                                worst,
                                batata_naming::healthcheck::registry::CheckStatus::Critical
                            ) {
                                worst = batata_naming::healthcheck::registry::CheckStatus::Warning;
                            }
                        }
                        worst
                    }
                }
            };

            // Update the alias check's status via TTL
            self.registry
                .ttl_update(&self.check_key(&alias_check_id), aliased_status, None)
                .await;
        }
    }

    /// Whether `node` is this node.
    ///
    /// Checks carry the node that registered them; a config replicated from
    /// another cluster member must not be probed or rescheduled locally.
    /// An empty node (checks from facades without the node concept, or
    /// pre-#83 persisted data) counts as local.
    pub fn owns_check(&self, node: &str) -> bool {
        node.is_empty() || node == self.node_name
    }

    /// Get all checks for a service (by Consul service_id)
    pub async fn get_service_checks(&self, service_id: &str) -> Vec<HealthCheck> {
        let checks = match self.check_index.lookup(service_id) {
            Some((_, instance_key)) => self.registry.get_instance_checks(&instance_key),
            None => Vec::new(),
        };
        checks
            .into_iter()
            .map(|(config, status)| self.to_health_check(&config, &status, service_id))
            .collect()
    }

    /// Get checks attached to the instance identified by Consul coordinates.
    ///
    /// [`Self::get_service_checks`] resolves through `ConsulCheckIndex`,
    /// which is only populated on the node that received the registration —
    /// a replica would report zero checks for an instance registered
    /// elsewhere and then fall back to a synthetic healthy check. Rebuilding
    /// the instance key from the catalog entry works on every node because
    /// check configs are replicated through Raft.
    pub async fn get_instance_checks_by_coords(
        &self,
        service_name: &str,
        ip: &str,
        port: i32,
    ) -> Vec<HealthCheck> {
        let instance_key = build_instance_key(
            CONSUL_INTERNAL_NAMESPACE,
            CONSUL_INTERNAL_GROUP,
            service_name,
            ip,
            port,
            CONSUL_INTERNAL_CLUSTER,
        );
        self.registry
            .get_instance_checks(&instance_key)
            .into_iter()
            .map(|(config, status)| {
                let svc_id = self.resolve_service_id(&config);
                self.to_health_check(&config, &status, &svc_id)
            })
            .collect()
    }

    /// Get a check by ID
    pub async fn get_check(&self, check_id: &str) -> Option<HealthCheck> {
        let check_key = self.check_key(check_id);
        let (config, status) = self.registry.get_check(&check_key)?;
        let svc_id = self.resolve_service_id(&config);
        Some(self.to_health_check(&config, &status, &svc_id))
    }

    /// Get all checks
    pub async fn get_all_checks(&self) -> Vec<HealthCheck> {
        self.registry
            .get_all_checks()
            .into_iter()
            .map(|(config, status)| {
                let svc_id = self.resolve_service_id(&config);
                self.to_health_check(&config, &status, &svc_id)
            })
            .collect()
    }

    /// Get node-level checks (e.g. `serfHealth`) only.
    pub async fn get_node_checks(&self) -> Vec<HealthCheck> {
        self.registry
            .get_node_checks()
            .into_iter()
            .map(|(config, status)| {
                let svc_id = self.resolve_service_id(&config);
                self.to_health_check(&config, &status, &svc_id)
            })
            .collect()
    }

    /// Get all checks (sync version for non-async contexts)
    pub fn get_all_checks_sync(&self) -> Vec<HealthCheck> {
        self.registry
            .get_all_checks()
            .into_iter()
            .map(|(config, status)| {
                let svc_id = self.resolve_service_id(&config);
                self.to_health_check(&config, &status, &svc_id)
            })
            .collect()
    }

    /// Get checks by status
    pub async fn get_checks_by_status(&self, status: &str) -> Vec<HealthCheck> {
        let check_status = check_status_from_consul(status);
        self.registry
            .get_checks_by_status(&check_status)
            .into_iter()
            .map(|(config, s)| {
                let svc_id = self.resolve_service_id(&config);
                self.to_health_check(&config, &s, &svc_id)
            })
            .collect()
    }

    /// Resolve the Consul service_id for a check from the check_index reverse mapping
    /// Resolve the Consul service id a check belongs to.
    ///
    /// The index is only populated on the node that served the registration,
    /// so a check replicated from another node would resolve to "" and be
    /// mistaken for a node-level check — which would then be attached to
    /// every instance owned by that node. `config.service_name` survives
    /// replication and is empty for genuine node-level checks (serfHealth),
    /// so it is a safe fallback.
    fn resolve_service_id(&self, config: &InstanceCheckConfig) -> String {
        self.check_index
            .lookup_service_id(&config.check_id)
            .or_else(|| {
                if config.service_name.is_empty() {
                    None
                } else {
                    Some(config.service_name.clone())
                }
            })
            .unwrap_or_default()
    }

    /// Create a default health check for a service instance
    /// Create a default health check from a Consul-native service registration.
    ///
    /// Used as a fallback when no explicit checks are registered for a service instance.
    pub fn create_default_check(
        &self,
        reg: &AgentServiceRegistration,
        healthy: bool,
    ) -> HealthCheck {
        let service_id = reg.service_id();
        let status = if healthy { "passing" } else { "critical" };
        let output = if healthy {
            "Instance is healthy"
        } else {
            "Instance is unhealthy"
        };

        HealthCheck {
            node: self.node_name.clone(),
            check_id: format!("service:{}", service_id),
            name: format!("Service '{}' check", reg.name),
            status: status.to_string(),
            notes: String::new(),
            output: output.to_string(),
            service_id,
            service_name: reg.name.clone(),
            service_tags: reg.tags.clone().unwrap_or_default(),
            check_type: "ttl".to_string(),
            interval: None,
            timeout: None,
            exposed_port: 0,
            create_index: 1,
            modify_index: 1,
            definition: None,
        }
    }

    /// Upstream `structs.HealthCheck.ServiceTags` carries the owning service's
    /// tags even when the check registration did not repeat them
    /// (`agent/agent_endpoint.go:AgentChecks`).
    fn resolve_service_tags(&self, configured: &[String], service_id: &str) -> Vec<String> {
        if !configured.is_empty() || service_id.is_empty() {
            return configured.to_vec();
        }
        self.naming_store
            .as_ref()
            .and_then(|store| store.get_by_service_id_any_ns(service_id))
            .and_then(|bytes| {
                serde_json::from_slice::<crate::model::AgentServiceRegistration>(&bytes).ok()
            })
            .and_then(|reg| reg.tags)
            .unwrap_or_default()
    }

    /// Convert (InstanceCheckConfig, InstanceCheckStatus) to HealthCheck
    fn to_health_check(
        &self,
        config: &InstanceCheckConfig,
        status: &batata_naming::healthcheck::registry::InstanceCheckStatus,
        service_id: &str,
    ) -> HealthCheck {
        use batata_naming::healthcheck::registry::CheckType;

        // Node-level checks (e.g., serfHealth) have no interval/timeout/definition
        let is_node_check = config.check_type == CheckType::None;

        let interval_str = if !is_node_check && config.interval.as_secs() > 0 {
            Some(format!("{}s", config.interval.as_secs()))
        } else {
            None
        };

        // Upstream `structs.CheckDefinition.HealthCheck` echoes the declared
        // timeout via `c.Timeout.String()` (`"0s"` when omitted), independent
        // of the active checker's internal fallback in `timeout`.
        let timeout_str = if !is_node_check {
            Some(crate::model::go_duration_string(
                config.wire_timeout.unwrap_or_default().as_nanos() as u64,
            ))
        } else {
            None
        };

        // Upstream `structs.HealthCheck.Definition` stays zero (`{}`) on
        // `/v1/agent/checks` because `CheckDefinition.HealthCheck(node)` only
        // builds the check fields; the probe definition lives in `CheckType`.
        let definition = Some(crate::model::HealthCheckDefinition::default());

        HealthCheck {
            // Report the check's owning node, not always the local one: a check
            // whose node differs from this agent's must not be presented as
            // ours (see `build_service_health_results`, which matches node
            // checks against the node hosting the service instance).
            node: if config.node.is_empty() {
                self.node_name.clone()
            } else {
                config.node.clone()
            },
            check_id: config.check_id.clone(),
            name: config.name.clone(),
            status: status.status.as_str().to_string(),
            notes: config.notes.clone(),
            output: status.output.clone(),
            service_id: service_id.to_string(),
            service_name: config.service_name.clone(),
            service_tags: self.resolve_service_tags(&config.service_tags, service_id),
            check_type: config.check_type.as_str().to_string(),
            interval: interval_str,
            timeout: timeout_str,
            exposed_port: 0,
            create_index: 1,
            modify_index: 1,
            definition,
        }
    }
}

// ============================================================================
// HTTP Handlers
// ============================================================================

/// Resolve a cross-peer health query.
///
/// Consul streams remote service catalog/health through the peering
/// replication channel. Batata's Phase 1 data channel stores imported service
/// instances in `ConsulPeeringService`. The resolution logic is:
/// - If the peering does not exist or is not `Active`, return an empty list.
/// - If the peering is active but the service is not in
///   `stream_status.imported_services`, return an empty list.
/// - If the service is imported, convert the stored `PeeringImportedService`
///   instances into `ServiceHealth` entries and return them (filtered by
///   `passing_only` when set).
///
/// The returned response still carries `X-Consul-Effective-Datacenter` set to
/// the remote peer's datacenter (when known), matching Consul's header
/// semantics for cross-peer queries.
///
/// Returns a tuple of `(effective_datacenter, results)`.
fn resolve_cross_peer_health(
    peering_service: &ConsulPeeringService,
    peer_name: &str,
    service_name: &str,
    _namespace: &str,
    fallback_dc: &str,
    passing_only: bool,
) -> (String, Vec<ServiceHealth>) {
    let Some(peering) = peering_service.get_peering(peer_name) else {
        tracing::debug!(
            peer = peer_name,
            service = service_name,
            "cross-peer health query: peering not found"
        );
        return (fallback_dc.to_string(), Vec::new());
    };

    // Consul sets the effective datacenter to the remote peer's datacenter for
    // cross-peer queries; fall back to the local DC when it is unknown.
    let effective_dc = if peering.remote.datacenter.is_empty() {
        fallback_dc.to_string()
    } else {
        peering.remote.datacenter.clone()
    };

    if peering.state != crate::peering::PeeringState::Active {
        tracing::debug!(
            peer = peer_name,
            state = %peering.state,
            service = service_name,
            "cross-peer health query: peering is not active"
        );
        return (effective_dc, Vec::new());
    }

    let is_imported = peering
        .stream_status
        .imported_services
        .iter()
        .any(|s| s == service_name);

    if !is_imported {
        tracing::debug!(
            peer = peer_name,
            service = service_name,
            "cross-peer health query: service not imported from peer"
        );
        return (effective_dc, Vec::new());
    }

    // Convert imported service instances into ServiceHealth entries.
    let imported = peering_service.get_imported_service_instances(peer_name, service_name);
    if imported.is_empty() {
        tracing::debug!(
            peer = peer_name,
            service = service_name,
            remote_dc = %peering.remote.datacenter,
            "cross-peer health query: service imported but no replicated instances"
        );
        return (effective_dc, Vec::new());
    }

    let mut results = Vec::with_capacity(imported.len());
    for inst in &imported {
        let node_name = if inst.node.is_empty() {
            peer_name.to_string()
        } else {
            inst.node.clone()
        };
        let node_address = if inst.node_address.is_empty() {
            inst.address.clone()
        } else {
            inst.node_address.clone()
        };
        let node_dc = if inst.datacenter.is_empty() {
            effective_dc.clone()
        } else {
            inst.datacenter.clone()
        };

        let checks: Vec<crate::model::HealthCheck> = inst
            .checks
            .iter()
            .map(|c| crate::model::HealthCheck {
                node: node_name.clone(),
                check_id: c.check_id.clone(),
                name: c.name.clone(),
                status: c.status.clone(),
                notes: String::new(),
                output: c.output.clone(),
                service_id: inst.service_id.clone(),
                service_name: inst.service_name.clone(),
                service_tags: inst.tags.clone(),
                check_type: String::new(),
                exposed_port: 0,
                interval: None,
                timeout: None,
                definition: None,
                create_index: 1,
                modify_index: 1,
            })
            .collect();

        // When passing_only is set, skip instances whose checks include any
        // non-passing status.
        if passing_only && checks.iter().any(|c| c.status != "passing") {
            continue;
        }

        let service = crate::model::AgentService {
            id: inst.service_id.clone(),
            service: inst.service_name.clone(),
            tags: Some(inst.tags.clone()),
            port: inst.port as u16,
            address: inst.address.clone(),
            meta: if inst.meta.is_empty() {
                None
            } else {
                Some(inst.meta.clone())
            },
            enable_tag_override: false,
            weights: crate::model::Weights::default(),
            datacenter: Some(node_dc.clone()),
            kind: None,
            proxy: None,
            connect: None,
            tagged_addresses: None,
            namespace: None,
            peer_name: Some(peer_name.to_string()),
            create_index: None,
            modify_index: None,
            socket_path: None,
        };

        results.push(ServiceHealth {
            node: crate::model::Node {
                id: peer_name.to_string(),
                node: node_name,
                address: node_address,
                datacenter: node_dc,
                tagged_addresses: None,
                meta: None,
                create_index: 1,
                modify_index: 1,
            },
            service,
            checks,
        });
    }

    tracing::debug!(
        peer = peer_name,
        service = service_name,
        remote_dc = %peering.remote.datacenter,
        returned = results.len(),
        "cross-peer health query: returning imported instances"
    );
    (effective_dc, results)
}

/// Build the `Vec<ServiceHealth>` result set for a given service.
///
/// Extracted from [`get_service_health`] so it can be reused by both the
/// regular blocking-query endpoint and the SSE health-stream endpoint.
/// Performs ACL check and returns the assembled health entries (no HTTP
/// response wrapping, no blocking-query wait).
async fn build_service_health_results(
    req: &HttpRequest,
    naming_store: &ConsulNamingStore,
    health_service: &ConsulHealthService,
    dc_config: &ConsulDatacenterConfig,
    service_name: &str,
    query: &HealthQueryParams,
    config_entry_service: &crate::config_entry::ConsulConfigEntryService,
    coord_service: &crate::coordinate::ConsulCoordinateService,
    namespace: &str,
) -> Result<Vec<ServiceHealth>, String> {
    let passing_only = query.passing.unwrap_or(false);

    // Get service entries from ConsulNamingStore (Consul-native data)
    let entries = naming_store.get_service_entries(namespace, service_name);

    // Node-level checks (e.g. serfHealth) are shared by every instance on
    // the same node. Snapshot them once instead of cloning/converting the
    // entire check registry once per service instance: at 20K services with
    // hundreds of instances per service name, the per-instance full scan
    // turned `/v1/health/service/:name` into an O(instances * all_checks)
    // hot path and produced ~800ms p99 latency.
    let node_checks: Vec<HealthCheck> = health_service.get_node_checks().await;

    let mut results: Vec<ServiceHealth> = Vec::new();

    for entry_bytes in entries {
        let reg: AgentServiceRegistration = match serde_json::from_slice(&entry_bytes) {
            Ok(r) => r,
            Err(_) => continue,
        };

        let service_id = reg.service_id();
        let healthy =
            naming_store.is_healthy(&reg.effective_address(), reg.effective_port() as i32);

        // Filter by tag(s) — supports multiple ?tag= params with AND semantics
        // (matches Consul: all specified tags must be present)
        let tag_filters = crate::consul_meta::parse_multi_param(req, "tag");
        if !tag_filters.is_empty() {
            let service_tags = reg.tags.as_deref().unwrap_or_default();
            let all_match = tag_filters.iter().all(|t| service_tags.contains(t));
            if !all_match {
                continue;
            }
        }

        let agent_service = AgentService::from(&reg);

        // Get checks for this service instance from registry
        let mut checks = health_service.get_service_checks(&service_id).await;

        // Merge in checks found by instance coordinates. The index lookup
        // above only knows about registrations received by *this* node, so
        // an instance registered on another node would come back with no
        // checks and be reported healthy. Check configs are Raft-replicated,
        // so the coordinate lookup finds them here too.
        for check in health_service
            .get_instance_checks_by_coords(
                &reg.name,
                &reg.effective_address(),
                reg.effective_port() as i32,
            )
            .await
        {
            if !checks
                .iter()
                .any(|c| c.check_id == check.check_id && c.node == check.node)
            {
                checks.push(check);
            }
        }

        // Also include maintenance checks if they exist
        let maintenance_check_id = format!("_service_maintenance:{}", service_id);
        if let Some(maint_check) = health_service.get_check(&maintenance_check_id).await {
            checks.push(maint_check);
        }

        // Include node-level checks (e.g., serfHealth) — Consul always includes
        // node checks alongside service checks in health/service responses.
        // Node checks have empty ServiceID/ServiceName.
        //
        // Only that node's checks may be attached: upstream
        // `parseCheckServiceNodes` builds the health entry from the checks
        // registered on the node that hosts the service instance, so a node
        // check owned by another node is not part of this instance's health.
        // Without the filter, a remote node's critical serfHealth would mark
        // every local service instance unhealthy and `?passing` would return
        // nothing anywhere in the cluster.
        //
        // The owning node is derived from the instance's own checks (their
        // config carries the registering node); when the instance has no
        // replicated check yet we fall back to the local node.
        let owning_node = checks
            .iter()
            .find(|c| !c.service_id.is_empty() && !c.node.is_empty())
            .map(|c| c.node.clone())
            .unwrap_or_else(|| dc_config.node_name.clone());

        for check in &node_checks {
            if check.node == owning_node {
                // This is a node-level check (like serfHealth)
                let already_included = checks.iter().any(|c| c.check_id == check.check_id);
                if !already_included {
                    checks.push(check.clone());
                }
            }
        }

        // If no checks at all (no service checks AND no node checks), create a default
        if checks.is_empty() {
            checks.push(health_service.create_default_check(&reg, healthy));
        }

        // Update service info on service-level checks (NOT on node-level checks)
        for check in &mut checks {
            if !check.service_id.is_empty() {
                check.service_name = service_name.to_string();
                if let Some(tags) = &agent_service.tags {
                    check.service_tags = tags.clone();
                }
            }
        }

        // If passing_only is set, skip instances with any non-passing check
        // (matches Consul's HealthFilterIncludeOnlyPassing: excludes both warning AND critical)
        if passing_only && checks.iter().any(|c| c.status != "passing") {
            continue;
        }

        // Use real local IP for node address (not service address which may be empty)
        let node_ip = batata_api::local_ip();

        let mut node_tagged_addresses = std::collections::HashMap::new();
        node_tagged_addresses.insert("lan".to_string(), node_ip.clone());
        node_tagged_addresses.insert("lan_ipv4".to_string(), node_ip.clone());
        node_tagged_addresses.insert("wan".to_string(), node_ip.clone());
        node_tagged_addresses.insert("wan_ipv4".to_string(), node_ip.clone());

        let mut node_meta = std::collections::HashMap::new();
        node_meta.insert("consul-network-segment".to_string(), "".to_string());
        node_meta.insert("consul-version".to_string(), dc_config.full_version());

        results.push(ServiceHealth {
            node: Node {
                id: dc_config.node_id.clone(),
                node: dc_config.node_name.clone(),
                address: node_ip,
                datacenter: dc_config.resolve_dc(&query.dc),
                tagged_addresses: Some(node_tagged_addresses),
                meta: Some(node_meta),
                create_index: 1,
                modify_index: 1,
            },
            service: agent_service,
            checks,
        });
    }

    // Apply filter expression if specified. A malformed expression propagates
    // as an error so the endpoint can reject the request: returning the
    // unfiltered set would hand the client rows it explicitly excluded.
    let mut results = if let Some(ref filter) = query.filter {
        apply_service_health_filter(results, filter)?
    } else {
        results
    };

    // Filter by node-meta (supports multiple ?node-meta=key:value params)
    let node_meta_filters = crate::consul_meta::parse_multi_param(req, "node-meta");
    if !node_meta_filters.is_empty() {
        results.retain(|sh| {
            crate::consul_meta::matches_node_meta_filters(sh.node.meta.as_ref(), &node_meta_filters)
        });
    }

    // WAN address translation
    if crate::consul_meta::should_translate_wan(
        req,
        dc_config.translate_wan_addrs,
        &dc_config.datacenter,
        query.dc.as_deref(),
    ) {
        for sh in &mut results {
            sh.node.address = crate::consul_meta::translate_address(
                &sh.node.address,
                sh.node.tagged_addresses.as_ref(),
            );
        }
    }

    // merge-central-config: populate Proxy field with merged central config
    if query.merge_central_config.unwrap_or(false) {
        let service_defaults = config_entry_service.get_entry("service-defaults", service_name);
        let proxy_defaults = config_entry_service.get_entry("proxy-defaults", "global");
        for sh in &mut results {
            let mut proxy = sh
                .service
                .proxy
                .clone()
                .unwrap_or_else(|| serde_json::json!({}));
            if let Some(obj) = proxy.as_object_mut() {
                if let Some(ref pd) = proxy_defaults {
                    crate::catalog::merge_proxy_extra(obj, &pd.extra);
                }
                if let Some(ref sd) = service_defaults {
                    crate::catalog::merge_proxy_extra(obj, &sd.extra);
                }
            }
            sh.service.proxy = Some(proxy);
        }
    }

    // Sort by estimated RTT from the `near` node (Consul ?near= parameter).
    // Instances whose node has no coordinate are pushed to the end.
    if let Some(ref near_node) = query.near
        && !near_node.is_empty()
    {
        let near = if near_node == "_agent" {
            &dc_config.node_name
        } else {
            near_node.as_str()
        };
        results.sort_by(|a, b| {
            let rtt_a = coord_service.estimate_rtt(near, &a.node.node);
            let rtt_b = coord_service.estimate_rtt(near, &b.node.node);
            match (rtt_a, rtt_b) {
                (Some(ra), Some(rb)) => ra.partial_cmp(&rb).unwrap_or(std::cmp::Ordering::Equal),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            }
        });
    }

    Ok(results)
}

/// GET /v1/health/service/:service
/// Returns the health information for a service
#[allow(clippy::too_many_arguments)]
pub async fn get_service_health(
    req: HttpRequest,
    naming_store: web::Data<ConsulNamingStore>,
    health_service: web::Data<ConsulHealthService>,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    path: web::Path<String>,
    query: web::Query<HealthQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
    config_entry_service: web::Data<crate::config_entry::ConsulConfigEntryService>,
    peering_service: web::Data<ConsulPeeringService>,
    coord_service: web::Data<crate::coordinate::ConsulCoordinateService>,
) -> HttpResponse {
    let service_name = path.into_inner();
    let passing_only = query.passing.unwrap_or(false);
    let namespace = dc_config.resolve_ns(&query.ns);

    // peer-name and sameness-group are mutually exclusive
    if query.peer_name.is_some() && query.sameness_group.is_some() {
        crate::api_metrics::incr_endpoint("health_service", "error");
        return HttpResponse::BadRequest().consul_error(ConsulError::new(
            "cannot specify both peer-name and sameness-group",
        ));
    }

    // Check ACL authorization for service read
    let authz = acl_service
        .authorize_request(
            &req,
            ResourceType::Service,
            &service_name,
            false, // read access only
        )
        .await;
    if !authz.allowed {
        crate::api_metrics::incr_endpoint("health_service", "error");
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }
    crate::api_metrics::incr_endpoint("health_service", "success");

    // Cross-peer health query: resolve the peering and check whether the service
    // is imported from the remote peer. Consul streams service health from the
    // remote side; batata mirrors the imported service list from the peering's
    // stream_status. If the peering is missing/not active or the service is not
    // imported, an empty list is returned (matching Consul's behavior).
    if let Some(ref peer) = query.peer_name
        && !peer.is_empty()
    {
        let local_dc = dc_config.resolve_dc(&query.dc);
        let (effective_dc, results) = resolve_cross_peer_health(
            &peering_service,
            peer,
            &service_name,
            &namespace,
            &local_dc,
            passing_only,
        );

        let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
        return consul_ok(&meta)
            .insert_header(("X-Consul-Effective-Datacenter", effective_dc))
            .json(results);
    }

    let results = match build_service_health_results(
        &req,
        &naming_store,
        &health_service,
        &dc_config,
        &service_name,
        &query,
        &config_entry_service,
        &coord_service,
        &namespace,
    )
    .await
    {
        Ok(results) => results,
        Err(err) => {
            return HttpResponse::BadRequest().consul_error(ConsulError::new(format!(
                "Failed to compile filter expression: {err}"
            )));
        }
    };

    // Handle service-scoped blocking query wait
    maybe_block_service(
        &index_provider,
        &service_name,
        query.index,
        query.wait.as_deref(),
    )
    .await;

    // Upstream `filterCheckServiceNodes` drops instances on nodes the token
    // cannot read (node:read), after the service-level gate has passed.
    let mut list_filter = ListAclFilter::new(&acl_service, &req).await;
    let mut results = results;
    list_filter
        .retain_vec(&mut results, ResourceType::Node, |r| r.node.node.as_str())
        .await;

    let dc = dc_config.resolve_dc(&query.dc);
    let meta = list_filter.finish(ConsulResponseMeta::new(
        index_provider.current_index(ConsulTable::Catalog),
    ));
    consul_ok(&meta)
        .insert_header(("X-Consul-Effective-Datacenter", dc))
        .json(results)
}

/// Build an SSE stream that pushes service health changes to the client.
///
/// Implements Consul's `/v1/health/stream/:service` endpoint. The stream emits
/// an initial snapshot of the service's health, then pushes a fresh snapshot
/// whenever the catalog index advances (service registrations, check updates,
/// etc.). Each SSE event carries the current `X-Consul-Index` so clients can
/// resume from a known point.
///
/// The stream is backed by the existing `ConsulTable::Catalog` change
/// notification in [`ConsulIndexProvider`], so no separate broadcast channel
/// is required.
pub fn stream_service_health(
    req: HttpRequest,
    naming_store: web::Data<ConsulNamingStore>,
    health_service: web::Data<ConsulHealthService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    service_name: String,
    query: HealthQueryParams,
    config_entry_service: web::Data<crate::config_entry::ConsulConfigEntryService>,
    coord_service: web::Data<crate::coordinate::ConsulCoordinateService>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> impl futures::Stream<Item = Result<actix_web::web::Bytes, actix_web::Error>> {
    // Clone everything that needs to live inside the async stream state.
    // `HttpRequest` is cheap to clone (Rc-based) and keeps the query string.
    let req_clone = req.clone();
    let namespace = dc_config.resolve_ns(&query.ns);

    // Resolve the starting index: if the client passed ?index=, start *after*
    // it so we don't re-send data they already have. Otherwise start at 0 to
    // force an immediate snapshot.
    let start_index = query.index.unwrap_or(0);

    let state = (
        req_clone,
        naming_store,
        health_service,
        dc_config,
        service_name,
        query,
        config_entry_service,
        coord_service,
        index_provider,
        namespace,
        start_index,
        true, // first_iteration
    );

    futures::stream::unfold(state, move |state| async move {
        let (
            req,
            naming_store,
            health_service,
            dc_config,
            service_name,
            query,
            config_entry_service,
            coord_service,
            index_provider,
            namespace,
            mut last_index,
            first,
        ) = state;

        if !first {
            // Wait for the catalog index to advance past what we last sent.
            // Use a long timeout (10 min) so idle connections stay open; the
            // loop continues regardless of timeout result.
            let _ = index_provider
                .wait_for_change(
                    ConsulTable::Catalog,
                    last_index,
                    Some(Duration::from_secs(600)),
                )
                .await;
        }

        let current_index = index_provider.current_index(ConsulTable::Catalog);

        // Re-query the current health state. A malformed filter cannot be
        // reported mid-stream, so end the stream instead of pushing rows the
        // caller asked to exclude.
        let results = match build_service_health_results(
            &req,
            &naming_store,
            &health_service,
            &dc_config,
            &service_name,
            &query,
            &config_entry_service,
            &coord_service,
            &namespace,
        )
        .await
        {
            Ok(results) => results,
            Err(err) => {
                tracing::warn!("health stream: bad filter expression: {}", err);
                return None;
            }
        };

        let json = match serde_json::to_string(&results) {
            Ok(j) => j,
            Err(e) => {
                tracing::warn!("health stream: failed to serialize results: {}", e);
                return None;
            }
        };

        // Format as SSE: index comment line + data event.
        // Consul's health stream includes an `X-Consul-Index` comment so
        // clients can track the last-seen index for resumption.
        let sse = format!(": X-Consul-Index: {}\ndata: {}\n\n", current_index, json);
        last_index = current_index;

        Some((
            Ok::<_, actix_web::Error>(actix_web::web::Bytes::from(sse)),
            (
                req,
                naming_store,
                health_service,
                dc_config,
                service_name,
                query,
                config_entry_service,
                coord_service,
                index_provider,
                namespace,
                last_index,
                false,
            ),
        ))
    })
}

/// Apply Consul filter expression to service health results.
///
/// Uses the full filter parser in `crate::filter`, which supports:
/// - Comparisons: `==`, `!=`, `=~`, `!~`
/// - Membership: `"v" in Field`
/// - Substring: `Field contains "v"`
/// - Logical: `and`, `or`, `not`
/// - Grouping: `(expr)`
/// - Field paths: dotted, bracketed
fn apply_service_health_filter(
    results: Vec<ServiceHealth>,
    filter: &str,
) -> Result<Vec<ServiceHealth>, String> {
    let filter = filter.trim();
    if filter.is_empty() {
        return Ok(results);
    }
    // Consul surfaces a bad filter expression as an error rather than quietly
    // dropping it: returning the *unfiltered* set would hand the client rows it
    // explicitly asked to exclude, which is far worse than a 400.
    let expr = crate::filter::parse(filter)?;
    Ok(results
        .into_iter()
        .filter(|sh| crate::filter::evaluate(&expr, sh))
        .collect())
}

impl crate::filter::Filterable for ServiceHealth {
    fn resolve_field(&self, path: &str) -> Option<String> {
        // Top-level scalar fields
        match path {
            "Service" | "Service.Service" => return Some(self.service.service.clone()),
            "ServiceID" | "Service.ID" => return Some(self.service.id.clone()),
            "ServicePort" | "Service.Port" => return Some(self.service.port.to_string()),
            "ServiceAddress" | "Service.Address" => return Some(self.service.address.clone()),
            "ServiceKind" | "Service.Kind" => {
                return self.service.kind.clone();
            }
            "Node" | "Node.Node" => return Some(self.node.node.clone()),
            "Node.ID" => return Some(self.node.id.clone()),
            "Node.Address" => return Some(self.node.address.clone()),
            "Node.Datacenter" => return Some(self.node.datacenter.clone()),
            _ => {}
        }
        // Try dotted map access: e.g., ServiceMeta.env, Node.Meta.env
        if let Some(key) = path.strip_prefix("ServiceMeta.") {
            return self.service.meta.as_ref()?.get(key).cloned();
        }
        if let Some(key) = path.strip_prefix("Service.Meta.") {
            return self.service.meta.as_ref()?.get(key).cloned();
        }
        if let Some(key) = path.strip_prefix("Node.Meta.") {
            return self.node.meta.as_ref()?.get(key).cloned();
        }
        // Check field access: Checks.Status matches any check status
        if path == "Checks.Status" && !self.checks.is_empty() {
            return Some(self.checks[0].status.clone());
        }
        None
    }

    fn resolve_list(&self, path: &str) -> Vec<String> {
        match path {
            "ServiceTags" | "Service.Tags" => self.service.tags.clone().unwrap_or_default(),
            "Checks" | "Checks.Status" => self.checks.iter().map(|c| c.status.clone()).collect(),
            "Checks.CheckID" => self.checks.iter().map(|c| c.check_id.clone()).collect(),
            "Checks.Name" => self.checks.iter().map(|c| c.name.clone()).collect(),
            _ => Vec::new(),
        }
    }

    fn resolve_map(&self, path: &str) -> Option<&std::collections::HashMap<String, String>> {
        match path {
            "ServiceMeta" | "Service.Meta" => self.service.meta.as_ref(),
            "Node.Meta" => self.node.meta.as_ref(),
            _ => None,
        }
    }
}

/// GET /v1/health/checks/:service
/// Returns the checks for a service
#[allow(clippy::too_many_arguments)]
pub async fn get_service_checks(
    req: HttpRequest,
    naming_store: web::Data<ConsulNamingStore>,
    health_service: web::Data<ConsulHealthService>,
    acl_service: web::Data<AclService>,
    _dc_config: web::Data<ConsulDatacenterConfig>,
    path: web::Path<String>,
    query: web::Query<HealthQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let service_name = path.into_inner();
    let namespace = crate::namespace::DEFAULT_NAMESPACE; // health checks don't have namespace context yet

    // Check ACL authorization for service read
    let authz = acl_service
        .authorize_request(
            &req,
            ResourceType::Service,
            &service_name,
            false, // read access only
        )
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    // Handle blocking query wait
    maybe_block(&index_provider, query.index, query.wait.as_deref()).await;

    // Get service entries from ConsulNamingStore
    let entries = naming_store.get_service_entries(namespace, &service_name);

    let mut all_checks: Vec<HealthCheck> = Vec::new();

    for entry_bytes in entries {
        let reg: AgentServiceRegistration = match serde_json::from_slice(&entry_bytes) {
            Ok(r) => r,
            Err(_) => continue,
        };

        let service_id = reg.service_id();
        let healthy =
            naming_store.is_healthy(&reg.effective_address(), reg.effective_port() as i32);

        let mut checks = health_service.get_service_checks(&service_id).await;
        if checks.is_empty() {
            checks.push(health_service.create_default_check(&reg, healthy));
        }

        // Update service info
        for check in &mut checks {
            check.service_name = service_name.clone();
        }

        all_checks.extend(checks);
    }

    // ACL filtering (node:read + service:read) before bexpr filtering.
    let mut list_filter = ListAclFilter::new(&acl_service, &req).await;
    apply_health_check_acl_filter(&mut all_checks, &mut list_filter).await;

    // Apply filter expression if provided
    if let Some(ref filter) = query.filter {
        match apply_health_check_filter(all_checks, filter) {
            Ok(filtered) => all_checks = filtered,
            Err(err) => {
                return HttpResponse::BadRequest().consul_error(ConsulError::new(format!(
                    "Failed to compile filter expression: {err}"
                )));
            }
        }
    }

    let meta = list_filter.finish(ConsulResponseMeta::new(
        index_provider.current_index(ConsulTable::Catalog),
    ));
    consul_ok(&meta).json(all_checks)
}

/// GET /v1/health/state/:state
/// Returns the checks in the specified state
pub async fn get_checks_by_state(
    req: HttpRequest,
    health_service: web::Data<ConsulHealthService>,
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    query: web::Query<HealthQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let state = path.into_inner();

    // Upstream filters the state-wide check list per entry by node:read AND
    // service:read; a supplied invalid/expired token still fails closed.
    let mut list_filter = ListAclFilter::new(&acl_service, &req).await;
    if list_filter.invalid_token() {
        return HttpResponse::Forbidden()
            .consul_error(ConsulError::new("ACL token not found, expired, or invalid"));
    }

    // Handle blocking query wait
    maybe_block(&index_provider, query.index, query.wait.as_deref()).await;

    // Validate state. Consul accepts: passing, warning, critical, any.
    // Empty is treated as "any" to match Consul's router default.
    // Consul validates the state inside the state store: `maintenance` is a
    // real state, and anything unrecognized simply matches nothing (an empty
    // list), it is not a client error. Only an empty path segment is rejected.
    let known_states = ["passing", "warning", "critical", "maintenance", "any"];
    let effective_state = if state.is_empty() {
        "any"
    } else {
        state.as_str()
    };
    let checks = match effective_state {
        "any" => health_service.get_all_checks().await,
        // An unrecognized state filters everything out, matching Consul.
        other if !known_states.contains(&other) => Vec::new(),
        other => health_service.get_checks_by_status(other).await,
    };
    let mut checks = checks;

    // ACL filtering before bexpr filtering.
    apply_health_check_acl_filter(&mut checks, &mut list_filter).await;

    // Apply filter expression if provided
    if let Some(ref filter) = query.filter {
        match apply_health_check_filter(checks, filter) {
            Ok(filtered) => checks = filtered,
            Err(err) => {
                return HttpResponse::BadRequest().consul_error(ConsulError::new(format!(
                    "Failed to compile filter expression: {err}"
                )));
            }
        }
    }

    let meta = list_filter.finish(ConsulResponseMeta::new(
        index_provider.current_index(ConsulTable::Catalog),
    ));
    consul_ok(&meta).json(checks)
}

/// GET /v1/health/node/:node
/// Returns the checks on a specific node
pub async fn get_node_checks(
    req: HttpRequest,
    health_service: web::Data<ConsulHealthService>,
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    query: web::Query<HealthQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let node = path.into_inner();

    // Check ACL authorization for node read
    let authz = acl_service
        .authorize_request(&req, ResourceType::Node, &node, false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    // Handle blocking query wait
    maybe_block(&index_provider, query.index, query.wait.as_deref()).await;

    // Filter checks by node
    let mut checks: Vec<HealthCheck> = health_service
        .get_all_checks()
        .await
        .into_iter()
        .filter(|c| c.node == node)
        .collect();

    // Upstream `filterHealthChecks` also requires service:read per check.
    let mut list_filter = ListAclFilter::new(&acl_service, &req).await;
    apply_health_check_acl_filter(&mut checks, &mut list_filter).await;

    // Apply filter expression if provided
    if let Some(ref filter) = query.filter {
        match apply_health_check_filter(checks, filter) {
            Ok(filtered) => checks = filtered,
            Err(err) => {
                return HttpResponse::BadRequest().consul_error(ConsulError::new(format!(
                    "Failed to compile filter expression: {err}"
                )));
            }
        }
    }

    let meta = list_filter.finish(ConsulResponseMeta::new(
        index_provider.current_index(ConsulTable::Catalog),
    ));
    consul_ok(&meta).json(checks)
}

/// PUT /v1/agent/check/register
/// Register a new check
pub async fn register_check(
    req: HttpRequest,
    health_service: web::Data<ConsulHealthService>,
    acl_service: web::Data<AclService>,
    body: web::Json<CheckRegistration>,
) -> HttpResponse {
    let registration = body.into_inner();

    // Check ACL authorization for service write (check registration requires service write)
    let service_id = registration.service_id.as_deref().unwrap_or("");
    let authz = acl_service
        .authorize_request(
            &req,
            ResourceType::Service,
            service_id,
            true, // write access required
        )
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    match health_service.register_check(registration).await {
        Ok(()) => HttpResponse::Ok().finish(),
        Err(e) => HttpResponse::InternalServerError().consul_error(ConsulError::new(e)),
    }
}

/// PUT /v1/agent/check/deregister/:check_id
/// Deregister a check
pub async fn deregister_check(
    req: HttpRequest,
    health_service: web::Data<ConsulHealthService>,
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
) -> HttpResponse {
    let check_id = path.into_inner();

    // Check ACL authorization for service write
    let authz = acl_service
        .authorize_request(
            &req,
            ResourceType::Service,
            &check_id,
            true, // write access required
        )
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    match health_service.deregister_check(&check_id).await {
        Ok(()) => HttpResponse::Ok().finish(),
        Err(e) => HttpResponse::NotFound().consul_error(ConsulError::new(e)),
    }
}

/// PUT /v1/agent/check/pass/:check_id
/// Mark a check as passing
pub async fn pass_check(
    req: HttpRequest,
    health_service: web::Data<ConsulHealthService>,
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    query: web::Query<CheckUpdateParams>,
) -> HttpResponse {
    let check_id = path.into_inner();
    let output = query.note.clone();

    // Check ACL authorization for service write
    let authz = acl_service
        .authorize_request(&req, ResourceType::Service, &check_id, true)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    match health_service
        .update_check_status_async(&check_id, "passing", output)
        .await
    {
        Ok(()) => HttpResponse::Ok().finish(),
        Err(e) => HttpResponse::NotFound().consul_error(ConsulError::new(e)),
    }
}

/// PUT /v1/agent/check/warn/:check_id
/// Mark a check as warning
pub async fn warn_check(
    req: HttpRequest,
    health_service: web::Data<ConsulHealthService>,
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    query: web::Query<CheckUpdateParams>,
) -> HttpResponse {
    let check_id = path.into_inner();
    let output = query.note.clone();

    // Check ACL authorization for service write
    let authz = acl_service
        .authorize_request(&req, ResourceType::Service, &check_id, true)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    match health_service
        .update_check_status_async(&check_id, "warning", output)
        .await
    {
        Ok(()) => HttpResponse::Ok().finish(),
        Err(e) => HttpResponse::NotFound().consul_error(ConsulError::new(e)),
    }
}

/// PUT /v1/agent/check/fail/:check_id
/// Mark a check as failing
pub async fn fail_check(
    req: HttpRequest,
    health_service: web::Data<ConsulHealthService>,
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    query: web::Query<CheckUpdateParams>,
) -> HttpResponse {
    let check_id = path.into_inner();
    let output = query.note.clone();

    // Check ACL authorization for service write
    let authz = acl_service
        .authorize_request(&req, ResourceType::Service, &check_id, true)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    match health_service
        .update_check_status_async(&check_id, "critical", output)
        .await
    {
        Ok(()) => HttpResponse::Ok().finish(),
        Err(e) => HttpResponse::NotFound().consul_error(ConsulError::new(e)),
    }
}

/// PUT /v1/agent/check/update/:check_id
/// Update a check with custom status and output
pub async fn update_check(
    req: HttpRequest,
    health_service: web::Data<ConsulHealthService>,
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    body: web::Json<CheckStatusUpdate>,
) -> HttpResponse {
    let check_id = path.into_inner();
    let update = body.into_inner();

    // Check ACL authorization for service write
    let authz = acl_service
        .authorize_request(&req, ResourceType::Service, &check_id, true)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    let status = update.status.unwrap_or_else(|| "passing".to_string());

    match health_service
        .update_check_status_async(&check_id, &status, update.output)
        .await
    {
        Ok(()) => HttpResponse::Ok().finish(),
        Err(e) => HttpResponse::NotFound().consul_error(ConsulError::new(e)),
    }
}

/// GET /v1/agent/checks
/// Returns all checks registered with the local agent
pub async fn list_agent_checks(
    req: HttpRequest,
    health_service: web::Data<ConsulHealthService>,
    acl_service: web::Data<AclService>,
    query: web::Query<ServiceQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    // Upstream `filterHealthChecks` keeps a check only with node:read AND
    // service:read, and emits the filtered header when rows are removed for a
    // non-anonymous token.
    let mut list_filter = ListAclFilter::new(&acl_service, &req).await;
    if list_filter.invalid_token() {
        return HttpResponse::Forbidden()
            .consul_error(ConsulError::new("ACL token not found, expired, or invalid"));
    }

    let checks = health_service.get_all_checks().await;

    // Return as a map keyed by check ID
    let mut checks_map: std::collections::HashMap<String, HealthCheck> = checks
        .into_iter()
        .map(|c| (c.check_id.clone(), c))
        .collect();

    // ACL filtering before bexpr filtering.
    if list_filter.active() {
        let mut kept = std::collections::HashMap::with_capacity(checks_map.len());
        for (key, c) in checks_map {
            let allowed = list_filter.allows(ResourceType::Node, &c.node).await
                && list_filter
                    .allows(ResourceType::Service, &c.service_name)
                    .await;
            if allowed {
                kept.insert(key, c);
            } else {
                list_filter.mark_removed();
            }
        }
        checks_map = kept;
    }

    // Apply bexpr filter expression if present (?filter=)
    // Upstream Consul: ACL filtering happens BEFORE bexpr filtering (security:
    // prevents users from inferring properties of ACL-denied checks).
    if let Some(ref filter_expr) = query.filter {
        let filter_expr = filter_expr.trim();
        if !filter_expr.is_empty() {
            match crate::filter::parse(filter_expr) {
                Ok(expr) => {
                    checks_map.retain(|_, chk| crate::filter::evaluate(&expr, chk));
                }
                Err(err) => {
                    tracing::debug!("filter parse error '{}': {}", filter_expr, err);
                }
            }
        }
    }

    let meta = list_filter.finish(ConsulResponseMeta::new(
        index_provider.current_index(ConsulTable::Catalog),
    ));
    consul_ok(&meta).json(checks_map)
}

/// GET /v1/health/connect/:service
/// Returns health for Connect-enabled service instances (connect-proxy or native connect)
#[allow(clippy::too_many_arguments)]
pub async fn get_connect_health(
    req: HttpRequest,
    naming_store: web::Data<ConsulNamingStore>,
    health_service: web::Data<ConsulHealthService>,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    path: web::Path<String>,
    query: web::Query<HealthQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let service_name = path.into_inner();
    let passing_only = query.passing.unwrap_or(false);
    let namespace = dc_config.resolve_ns(&query.ns);

    let authz = acl_service
        .authorize_request(&req, ResourceType::Service, &service_name, false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    // Handle blocking query wait
    maybe_block(&index_provider, query.index, query.wait.as_deref()).await;

    // Scan all services to find Connect-enabled instances for this target service
    let all_service_names = naming_store.service_names(&namespace);

    let mut results: Vec<ServiceHealth> = Vec::new();

    for svc_name in all_service_names {
        let entries = naming_store.get_service_entries(&namespace, &svc_name);

        for entry_bytes in entries {
            let reg: AgentServiceRegistration = match serde_json::from_slice(&entry_bytes) {
                Ok(r) => r,
                Err(_) => continue,
            };

            if !is_connect_reg_for(&reg, &service_name) {
                continue;
            }

            let service_id = reg.service_id();
            let healthy =
                naming_store.is_healthy(&reg.effective_address(), reg.effective_port() as i32);

            let agent_service = AgentService::from(&reg);
            let mut checks = health_service.get_service_checks(&service_id).await;
            if checks.is_empty() {
                checks.push(health_service.create_default_check(&reg, healthy));
            }

            for check in &mut checks {
                check.service_name = svc_name.clone();
            }

            // Consul uses HealthFilterIncludeOnlyPassing: exclude anything not "passing"
            if passing_only && checks.iter().any(|c| c.status != "passing") {
                continue;
            }

            let ip = reg.effective_address();
            let mut node_tagged_addresses = std::collections::HashMap::new();
            node_tagged_addresses.insert("lan".to_string(), ip.clone());
            node_tagged_addresses.insert("wan".to_string(), ip.clone());

            results.push(ServiceHealth {
                node: Node {
                    id: dc_config.node_id.clone(),
                    node: dc_config.node_name.clone(),
                    address: ip,
                    datacenter: dc_config.resolve_dc(&query.dc),
                    tagged_addresses: Some(node_tagged_addresses),
                    meta: None,
                    create_index: 1,
                    modify_index: 1,
                },
                service: agent_service,
                checks,
            });
        }
    }

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
    consul_ok(&meta).json(results)
}

/// GET /v1/health/ingress/:service
/// Returns health for ingress gateway instances that expose the given service.
/// Consul's CheckIngressServiceNodes uses serviceGatewayNodes to find which ingress
/// gateways are associated with the target service via config entries.
#[allow(clippy::too_many_arguments)]
pub async fn get_ingress_health(
    req: HttpRequest,
    naming_store: web::Data<ConsulNamingStore>,
    health_service: web::Data<ConsulHealthService>,
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    config_entry_service: web::Data<crate::config_entry::ConsulConfigEntryService>,
    path: web::Path<String>,
    query: web::Query<HealthQueryParams>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let service_name = path.into_inner();
    let passing_only = query.passing.unwrap_or(false);
    let namespace = dc_config.resolve_ns(&query.ns);

    let authz = acl_service
        .authorize_request(&req, ResourceType::Service, &service_name, false)
        .await;
    if !authz.allowed {
        return HttpResponse::Forbidden().consul_error(ConsulError::new(&authz.reason));
    }

    // Handle blocking query wait
    maybe_block(&index_provider, query.index, query.wait.as_deref()).await;

    // Build a set of ingress gateway names that expose the target service
    // by scanning ingress-gateway config entries for Listeners[].Services[].Name
    let ingress_gateways_for_service =
        find_ingress_gateways_for_service(&config_entry_service, &service_name);

    // Scan all services to find matching ingress gateway instances
    let all_service_names = naming_store.service_names(&namespace);

    let mut results: Vec<ServiceHealth> = Vec::new();

    for svc_name in all_service_names {
        let entries = naming_store.get_service_entries(&namespace, &svc_name);

        for entry_bytes in entries {
            let reg: AgentServiceRegistration = match serde_json::from_slice(&entry_bytes) {
                Ok(r) => r,
                Err(_) => continue,
            };

            // Only include ingress-gateway instances
            if reg.kind.as_deref() != Some("ingress-gateway") {
                continue;
            }

            // Verify this gateway actually exposes the requested service
            let gw_name = reg.name.as_str();
            if !ingress_gateways_for_service.contains(gw_name) {
                continue;
            }

            let service_id = reg.service_id();
            let healthy =
                naming_store.is_healthy(&reg.effective_address(), reg.effective_port() as i32);

            let agent_service = AgentService::from(&reg);
            let mut checks = health_service.get_service_checks(&service_id).await;
            if checks.is_empty() {
                checks.push(health_service.create_default_check(&reg, healthy));
            }

            // Consul uses HealthFilterIncludeOnlyPassing: exclude anything not "passing"
            if passing_only && checks.iter().any(|c| c.status != "passing") {
                continue;
            }

            let ip = reg.effective_address();
            let mut node_tagged_addresses = std::collections::HashMap::new();
            node_tagged_addresses.insert("lan".to_string(), ip.clone());
            node_tagged_addresses.insert("wan".to_string(), ip.clone());

            results.push(ServiceHealth {
                node: Node {
                    id: dc_config.node_id.clone(),
                    node: dc_config.node_name.clone(),
                    address: ip,
                    datacenter: dc_config.resolve_dc(&query.dc),
                    tagged_addresses: Some(node_tagged_addresses),
                    meta: None,
                    create_index: 1,
                    modify_index: 1,
                },
                service: agent_service,
                checks,
            });
        }
    }

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::Catalog));
    consul_ok(&meta).json(results)
}

/// Find which ingress gateways expose the given service by scanning config entries.
/// Returns a set of gateway names that have the service in their Listeners[].Services[].
fn find_ingress_gateways_for_service(
    config_entry_service: &crate::config_entry::ConsulConfigEntryService,
    target_service: &str,
) -> std::collections::HashSet<String> {
    let mut gateways = std::collections::HashSet::new();

    // List all ingress-gateway config entries
    let entries = config_entry_service.list_entries("ingress-gateway");
    for entry in entries {
        let gw_name = &entry.name;
        // Check Listeners[].Services[].Name for a match
        if let Some(listeners) = entry.extra.get("Listeners").and_then(|v| v.as_array()) {
            for listener in listeners {
                if let Some(services) = listener.get("Services").and_then(|v| v.as_array()) {
                    for svc in services {
                        let svc_name = svc.get("Name").and_then(|v| v.as_str()).unwrap_or("");
                        // Consul supports wildcard "*" meaning all services
                        if svc_name == target_service || svc_name == "*" {
                            gateways.insert(gw_name.clone());
                        }
                    }
                }
            }
        }
    }

    gateways
}

/// Check if an AgentServiceRegistration is a Connect-enabled instance for the given target service.
fn is_connect_reg_for(reg: &AgentServiceRegistration, target_service: &str) -> bool {
    // Check if it's a connect-proxy targeting this service
    if reg.kind.as_deref() == Some("connect-proxy")
        && let Some(ref proxy) = reg.proxy
    {
        let dest = proxy
            .get("DestinationServiceName")
            .or_else(|| proxy.get("destination_service_name"))
            .and_then(|v| v.as_str());
        if dest == Some(target_service) {
            return true;
        }
    }

    // Check if it's a native Connect service with matching name
    if reg.name == target_service
        && let Some(ref connect) = reg.connect
    {
        let is_native = connect
            .get("Native")
            .or_else(|| connect.get("native"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if is_native {
            return true;
        }
    }

    false
}

// ============================================================================
// Helper functions
// ============================================================================

/// Parse a duration string like "30s", "5m", "1h" into seconds
#[cfg(test)]
fn parse_duration(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }

    let (num_str, unit) = if let Some(stripped) = s.strip_suffix("ms") {
        (stripped, "ms")
    } else if let Some(stripped) = s.strip_suffix('s') {
        (stripped, "s")
    } else if let Some(stripped) = s.strip_suffix('m') {
        (stripped, "m")
    } else if let Some(stripped) = s.strip_suffix('h') {
        (stripped, "h")
    } else {
        (s, "s") // default to seconds
    };

    let num: u64 = num_str.parse().ok()?;

    match unit {
        "ms" => Some(num / 1000),
        "s" => Some(num),
        "m" => Some(num * 60),
        "h" => Some(num * 3600),
        _ => None,
    }
}

/// Apply a Consul bexpr-style filter to health checks.
///
/// Supports basic expressions:
/// - `<Field> contains "<value>"`
/// - `<Field> == "<value>"`
/// - `<Field> != "<value>"`
///
/// Supported fields: Name, CheckID, Status, ServiceName, ServiceID.
/// Apply upstream-compatible per-entry ACL filtering to a health-check list:
/// a check is kept only with `node:read` AND `service:read`. Records whether
/// any rows were removed so the filtered-results header can be emitted.
async fn apply_health_check_acl_filter(checks: &mut Vec<HealthCheck>, f: &mut ListAclFilter<'_>) {
    if !f.active() {
        return;
    }
    let mut kept = Vec::with_capacity(checks.len());
    for c in checks.drain(..) {
        let allowed = f.allows(ResourceType::Node, &c.node).await
            && f.allows(ResourceType::Service, &c.service_name).await;
        if allowed {
            kept.push(c);
        } else {
            f.mark_removed();
        }
    }
    *checks = kept;
}

fn apply_health_check_filter(
    checks: Vec<HealthCheck>,
    filter: &str,
) -> Result<Vec<HealthCheck>, String> {
    let filter = filter.trim();
    if filter.is_empty() {
        return Ok(checks);
    }
    // Same parser as every other `?filter=`, so `and`/`or`/`not` and quoted or
    // unquoted values all behave alike. An unparseable expression is an error:
    // silently returning every check would hand back rows the caller excluded.
    let expr = crate::filter::parse(filter)?;
    Ok(checks
        .into_iter()
        .filter(|check| crate::filter::evaluate(&expr, check))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AgentServiceRegistration;
    use batata_naming::service::NamingService;

    /// Helper to create a ConsulHealthService for tests
    fn create_test_service() -> ConsulHealthService {
        let naming_service = Arc::new(NamingService::new());
        let registry = Arc::new(InstanceCheckRegistry::with_naming_service(
            naming_service.clone(),
        ));
        let check_index = Arc::new(ConsulCheckIndex::new());
        ConsulHealthService::new(registry, check_index)
    }

    #[test]
    fn test_to_health_check_echoes_declared_timeout_and_empty_definition() {
        // Upstream `CheckDefinition.HealthCheck(node)` echoes the declared
        // timeout (`"0s"` when omitted) and leaves `Definition` zero (`{}`),
        // regardless of the active checker's internal 5s fallback.
        let service = create_test_service();
        let config = InstanceCheckConfig {
            check_id: "sdkdiff-check".to_string(),
            name: "sdkdiff-check".to_string(),
            check_type: batata_naming::healthcheck::registry::CheckType::Http,
            namespace: crate::health::CONSUL_INTERNAL_NAMESPACE.to_string(),
            group_name: crate::health::CONSUL_INTERNAL_GROUP.to_string(),
            service_name: "sdkdiff-service".to_string(),
            ip: "127.0.0.1".to_string(),
            port: 18080,
            cluster_name: crate::health::CONSUL_INTERNAL_CLUSTER.to_string(),
            http_url: Some("http://127.0.0.1:18080/health".to_string()),
            tls_skip_verify: false,
            tcp_addr: None,
            grpc_addr: None,
            db_url: None,
            script: None,
            args: None,
            docker_container_id: None,
            interval: Duration::from_secs(30),
            timeout: Duration::from_secs(5),
            wire_timeout: None,
            ttl: None,
            success_before_passing: 0,
            failures_before_critical: 0,
            deregister_critical_after: None,
            initial_status: batata_naming::healthcheck::registry::CheckStatus::Critical,
            notes: String::new(),
            service_tags: vec![],
            node: "c1".to_string(),
        };
        let status = batata_naming::healthcheck::registry::InstanceCheckStatus {
            status: batata_naming::healthcheck::registry::CheckStatus::Passing,
            output: String::new(),
            last_updated: 0,
            consecutive_successes: 0,
            consecutive_failures: 0,
            critical_since: None,
            last_response_time_ms: 0,
        };
        let wire =
            serde_json::to_value(service.to_health_check(&config, &status, "sdkdiff-service"))
                .unwrap();
        assert_eq!(wire["Timeout"], serde_json::json!("0s"));
        assert_eq!(wire["Definition"], serde_json::json!({}));
    }

    #[test]
    fn test_parse_duration() {
        assert_eq!(parse_duration("30s"), Some(30));
        assert_eq!(parse_duration("5m"), Some(300));
        assert_eq!(parse_duration("1h"), Some(3600));
        assert_eq!(parse_duration("1000ms"), Some(1));
        assert_eq!(parse_duration("invalid"), None);
    }

    #[test]
    fn test_check_registration() {
        let reg = CheckRegistration {
            name: "test-check".to_string(),
            check_id: None,
            service_id: Some("web-1".to_string()),
            service_name: None,
            notes: None,
            ttl: Some("30s".to_string()),
            http: None,
            method: None,
            header: None,
            tcp: None,
            grpc: None,
            interval: None,
            timeout: None,
            deregister_critical_service_after: None,
            status: None,
            ..Default::default()
        };

        assert_eq!(reg.effective_check_id(), "service:web-1");
        assert_eq!(reg.check_type(), "ttl");
    }

    #[tokio::test]
    async fn test_consul_health_service() {
        let health_service = create_test_service();

        // Register a check
        let reg = CheckRegistration {
            name: "test-check".to_string(),
            check_id: Some("check-1".to_string()),
            service_id: Some("service-1".to_string()),
            service_name: None,
            notes: Some("Test notes".to_string()),
            ttl: Some("30s".to_string()),
            http: None,
            method: None,
            header: None,
            tcp: None,
            grpc: None,
            interval: None,
            timeout: None,
            deregister_critical_service_after: None,
            status: Some("passing".to_string()),
            ..Default::default()
        };

        health_service.register_check(reg).await.unwrap();

        // Get the check
        let check = health_service.get_check("check-1").await.unwrap();
        assert_eq!(check.name, "test-check");
        assert_eq!(check.status, "passing");

        // Update status
        health_service
            .update_check_status_async("check-1", "critical", Some("Failed".to_string()))
            .await
            .unwrap();
        let check = health_service.get_check("check-1").await.unwrap();
        assert_eq!(check.status, "critical");
        assert_eq!(check.output, "Failed");

        // Deregister
        health_service.deregister_check("check-1").await.unwrap();
        assert!(health_service.get_check("check-1").await.is_none());
    }

    fn make_check_reg(
        name: &str,
        check_id: Option<&str>,
        service_id: Option<&str>,
    ) -> CheckRegistration {
        CheckRegistration {
            name: name.to_string(),
            check_id: check_id.map(|s| s.to_string()),
            service_id: service_id.map(|s| s.to_string()),
            service_name: None,
            notes: None,
            ttl: Some("30s".to_string()),
            http: None,
            method: None,
            header: None,
            tcp: None,
            grpc: None,
            interval: None,
            timeout: None,
            deregister_critical_service_after: None,
            status: None,
            ..Default::default()
        }
    }

    #[test]
    fn test_auto_generate_check_id_from_service_id() {
        let reg = make_check_reg("my-check", None, Some("web-svc"));
        assert_eq!(reg.effective_check_id(), "service:web-svc");
    }

    #[test]
    fn test_auto_generate_check_id_from_name() {
        let reg = CheckRegistration {
            name: "my-check".to_string(),
            check_id: None,
            service_id: None,
            service_name: None,
            notes: None,
            ttl: None,
            http: None,
            method: None,
            header: None,
            tcp: None,
            grpc: None,
            interval: None,
            timeout: None,
            deregister_critical_service_after: None,
            status: None,
            ..Default::default()
        };
        assert_eq!(reg.effective_check_id(), "check:my-check");
    }

    #[test]
    fn test_check_type_detection() {
        // HTTP check
        let mut reg = make_check_reg("http-check", None, None);
        reg.ttl = None;
        reg.http = Some("http://localhost:8080/health".to_string());
        assert_eq!(reg.check_type(), "http");

        // TCP check
        let mut reg = make_check_reg("tcp-check", None, None);
        reg.ttl = None;
        reg.tcp = Some("localhost:8080".to_string());
        assert_eq!(reg.check_type(), "tcp");

        // gRPC check
        let mut reg = make_check_reg("grpc-check", None, None);
        reg.ttl = None;
        reg.grpc = Some("localhost:50051".to_string());
        assert_eq!(reg.check_type(), "grpc");

        // Default to ttl when no type specified
        let mut reg = make_check_reg("default-check", None, None);
        reg.ttl = None;
        assert_eq!(reg.check_type(), "ttl");
    }

    #[tokio::test]
    async fn test_default_status_is_critical() {
        let service = create_test_service();

        let reg = make_check_reg("crit-check", Some("crit-1"), None);
        service.register_check(reg).await.unwrap();

        let check = service.get_check("crit-1").await.unwrap();
        assert_eq!(check.status, "critical");
    }

    #[tokio::test]
    async fn test_deregister_nonexistent_check() {
        let service = create_test_service();

        let result = service.deregister_check("nonexistent").await;
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(
            err.contains("Check not found"),
            "Expected 'Check not found' error, got: {}",
            err
        );
        assert!(
            err.contains("nonexistent"),
            "Error should mention the check ID, got: {}",
            err
        );
    }

    #[tokio::test]
    async fn test_update_nonexistent_check() {
        let service = create_test_service();

        // Registry-based update silently ignores unknown checks (logs warning)
        let result = service
            .update_check_status_async("nonexistent", "passing", None)
            .await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_get_nonexistent_check() {
        let service = create_test_service();

        assert!(service.get_check("nonexistent").await.is_none());
    }

    #[tokio::test]
    async fn test_service_checks_mapping() {
        let service = create_test_service();

        // Register multiple checks for the same service
        let mut reg1 = make_check_reg("check-a", Some("svc-chk-a"), Some("svc-mapping"));
        reg1.status = Some("passing".to_string());
        service.register_check(reg1).await.unwrap();

        let mut reg2 = make_check_reg("check-b", Some("svc-chk-b"), Some("svc-mapping"));
        reg2.status = Some("warning".to_string());
        service.register_check(reg2).await.unwrap();

        let checks = service.get_service_checks("svc-mapping").await;
        assert_eq!(checks.len(), 2);

        let ids: Vec<&str> = checks.iter().map(|c| c.check_id.as_str()).collect();
        assert!(ids.contains(&"svc-chk-a"));
        assert!(ids.contains(&"svc-chk-b"));

        // Verify statuses and names
        let chk_a = checks.iter().find(|c| c.check_id == "svc-chk-a").unwrap();
        assert_eq!(chk_a.name, "check-a");
        assert_eq!(chk_a.status, "passing");
        assert_eq!(chk_a.service_id, "svc-mapping");

        let chk_b = checks.iter().find(|c| c.check_id == "svc-chk-b").unwrap();
        assert_eq!(chk_b.name, "check-b");
        assert_eq!(chk_b.status, "warning");
        assert_eq!(chk_b.service_id, "svc-mapping");
    }

    #[tokio::test]
    async fn test_service_checks_empty_for_unknown_service() {
        let service = create_test_service();

        let checks = service.get_service_checks("unknown-service").await;
        assert!(checks.is_empty());
    }

    #[tokio::test]
    async fn test_deregister_removes_from_service_mapping() {
        let service = create_test_service();

        let mut reg = make_check_reg("dereg-map", Some("dereg-chk"), Some("dereg-svc"));
        reg.status = Some("passing".to_string());
        service.register_check(reg).await.unwrap();

        assert_eq!(service.get_service_checks("dereg-svc").await.len(), 1);

        service.deregister_check("dereg-chk").await.unwrap();
        assert!(service.get_service_checks("dereg-svc").await.is_empty());
    }

    #[tokio::test]
    async fn test_get_all_checks() {
        let service = create_test_service();

        let reg1 = make_check_reg("all-a", Some("all-chk-1"), None);
        let reg2 = make_check_reg("all-b", Some("all-chk-2"), None);
        service.register_check(reg1).await.unwrap();
        service.register_check(reg2).await.unwrap();

        let all = service.get_all_checks().await;
        assert!(all.len() >= 2);
        let ids: Vec<&str> = all.iter().map(|c| c.check_id.as_str()).collect();
        assert!(ids.contains(&"all-chk-1"));
        assert!(ids.contains(&"all-chk-2"));

        // Verify check names and default status
        let chk1 = all.iter().find(|c| c.check_id == "all-chk-1").unwrap();
        assert_eq!(chk1.name, "all-a");
        assert_eq!(chk1.status, "critical"); // default status is critical

        let chk2 = all.iter().find(|c| c.check_id == "all-chk-2").unwrap();
        assert_eq!(chk2.name, "all-b");
        assert_eq!(chk2.status, "critical");
    }

    #[tokio::test]
    async fn test_get_checks_by_status() {
        let service = create_test_service();

        let mut reg1 = make_check_reg("stat-a", Some("stat-pass"), None);
        reg1.status = Some("passing".to_string());
        service.register_check(reg1).await.unwrap();

        let mut reg2 = make_check_reg("stat-b", Some("stat-warn"), None);
        reg2.status = Some("warning".to_string());
        service.register_check(reg2).await.unwrap();

        let mut reg3 = make_check_reg("stat-c", Some("stat-crit"), None);
        reg3.status = Some("critical".to_string());
        service.register_check(reg3).await.unwrap();

        let passing = service.get_checks_by_status("passing").await;
        assert!(passing.iter().any(|c| c.check_id == "stat-pass"));
        assert!(passing.iter().all(|c| c.status == "passing"));

        let warning = service.get_checks_by_status("warning").await;
        assert!(warning.iter().any(|c| c.check_id == "stat-warn"));
        assert!(warning.iter().all(|c| c.status == "warning"));

        let critical = service.get_checks_by_status("critical").await;
        assert!(critical.iter().any(|c| c.check_id == "stat-crit"));
        assert!(critical.iter().all(|c| c.status == "critical"));
    }

    #[tokio::test]
    async fn test_status_transitions() {
        let service = create_test_service();

        let mut reg = make_check_reg("trans", Some("trans-chk"), None);
        reg.status = Some("passing".to_string());
        service.register_check(reg).await.unwrap();

        // passing -> warning -> critical -> passing
        service
            .update_check_status_async("trans-chk", "warning", Some("Slow response".to_string()))
            .await
            .unwrap();
        let check = service.get_check("trans-chk").await.unwrap();
        assert_eq!(check.status, "warning");
        assert_eq!(check.output, "Slow response");

        service
            .update_check_status_async("trans-chk", "critical", Some("Down".to_string()))
            .await
            .unwrap();
        let check = service.get_check("trans-chk").await.unwrap();
        assert_eq!(check.status, "critical");

        service
            .update_check_status_async("trans-chk", "passing", None)
            .await
            .unwrap();
        let check = service.get_check("trans-chk").await.unwrap();
        assert_eq!(check.status, "passing");
    }

    #[tokio::test]
    async fn test_check_node_name() {
        let service = create_test_service();

        let reg = make_check_reg("node-chk", Some("node-chk-1"), None);
        service.register_check(reg).await.unwrap();

        let check = service.get_check("node-chk-1").await.unwrap();
        let expected_node = hostname::get()
            .map(|h| h.to_string_lossy().to_string())
            .unwrap_or_else(|_| "batata-node".to_string());
        assert_eq!(check.node, expected_node);
    }

    #[tokio::test]
    async fn test_check_notes_and_output() {
        let service = create_test_service();

        let mut reg = make_check_reg("noted", Some("noted-chk"), None);
        reg.notes = Some("Important check".to_string());
        reg.status = Some("passing".to_string());
        service.register_check(reg).await.unwrap();

        let check = service.get_check("noted-chk").await.unwrap();
        assert!(check.output.is_empty()); // output starts empty
        assert_eq!(check.notes, "Important check");
        assert_eq!(check.name, "noted");
        assert_eq!(check.status, "passing");
    }

    #[tokio::test]
    async fn test_ttl_and_deregister_timeout_parsing() {
        let service = create_test_service();

        let reg = CheckRegistration {
            name: "ttl-check".to_string(),
            check_id: Some("ttl-chk".to_string()),
            service_id: None,
            service_name: None,
            notes: None,
            ttl: Some("1m".to_string()),
            http: None,
            method: None,
            header: None,
            tcp: None,
            grpc: None,
            interval: None,
            timeout: None,
            deregister_critical_service_after: Some("5m".to_string()),
            status: None,
            ..Default::default()
        };
        service.register_check(reg).await.unwrap();

        // Verify the check was registered via the registry
        let (config, _status) = service
            .registry()
            .get_check(&service.check_key("ttl-chk"))
            .unwrap();
        assert_eq!(config.ttl, Some(Duration::from_secs(60)));
        assert_eq!(
            config.deregister_critical_after,
            Some(Duration::from_secs(300))
        );
    }

    #[tokio::test]
    async fn test_create_default_check_healthy() {
        let service = create_test_service();

        let reg = AgentServiceRegistration {
            id: Some("web-001".to_string()),
            name: "web".to_string(),
            address: Some("10.0.0.1".to_string()),
            port: Some(8080),
            ..Default::default()
        };

        let check = service.create_default_check(&reg, true);
        assert_eq!(check.status, "passing");
        assert_eq!(check.check_id, "service:web-001");
        assert!(check.name.contains("web"));
        assert_eq!(check.output, "Instance is healthy");
        assert_eq!(check.service_id, "web-001");
        assert_eq!(check.service_name, "web");
    }

    #[tokio::test]
    async fn test_create_default_check_unhealthy() {
        let service = create_test_service();

        let reg = AgentServiceRegistration {
            id: Some("web-002".to_string()),
            name: "web".to_string(),
            address: Some("10.0.0.2".to_string()),
            port: Some(8080),
            ..Default::default()
        };

        let check = service.create_default_check(&reg, false);
        assert_eq!(check.status, "critical");
        assert_eq!(check.output, "Instance is unhealthy");
    }

    #[tokio::test]
    async fn test_create_default_check_with_tags() {
        let service = create_test_service();

        let reg = AgentServiceRegistration {
            id: Some("tagged-001".to_string()),
            name: "tagged-svc".to_string(),
            address: Some("10.0.0.3".to_string()),
            port: Some(8080),
            tags: Some(vec!["v1".to_string(), "primary".to_string()]),
            ..Default::default()
        };

        let check = service.create_default_check(&reg, true);
        assert_eq!(
            check.service_tags,
            vec!["v1".to_string(), "primary".to_string()]
        );
    }

    #[tokio::test]
    async fn test_create_default_check_without_tags() {
        let service = create_test_service();

        let reg = AgentServiceRegistration {
            id: Some("notag-001".to_string()),
            name: "notag-svc".to_string(),
            address: Some("10.0.0.4".to_string()),
            port: Some(8080),
            ..Default::default()
        };

        let check = service.create_default_check(&reg, true);
        assert!(check.service_tags.is_empty());
    }

    #[test]
    fn test_parse_duration_edge_cases() {
        // Zero values
        assert_eq!(parse_duration("0s"), Some(0));
        assert_eq!(parse_duration("0m"), Some(0));
        assert_eq!(parse_duration("0h"), Some(0));

        // Large values
        assert_eq!(parse_duration("3600s"), Some(3600));
        assert_eq!(parse_duration("60m"), Some(3600));

        // Edge case: ms rounding
        assert_eq!(parse_duration("500ms"), Some(0));
        assert_eq!(parse_duration("1500ms"), Some(1));

        // No unit defaults to seconds
        assert_eq!(parse_duration("123"), Some(123));

        // Empty string
        assert_eq!(parse_duration(""), None);
    }

    #[tokio::test]
    async fn test_register_multiple_services_separate_checks() {
        let service = create_test_service();

        let reg1 = make_check_reg("chk-svc1", Some("multi-svc1-chk"), Some("multi-svc1"));
        let reg2 = make_check_reg("chk-svc2", Some("multi-svc2-chk"), Some("multi-svc2"));
        service.register_check(reg1).await.unwrap();
        service.register_check(reg2).await.unwrap();

        assert_eq!(service.get_service_checks("multi-svc1").await.len(), 1);
        assert_eq!(service.get_service_checks("multi-svc2").await.len(), 1);

        // Deregistering one doesn't affect the other
        service.deregister_check("multi-svc1-chk").await.unwrap();
        assert!(service.get_service_checks("multi-svc1").await.is_empty());
        assert_eq!(service.get_service_checks("multi-svc2").await.len(), 1);
    }

    #[tokio::test]
    async fn test_check_reregistration_overwrites() {
        let service = create_test_service();

        let mut reg = make_check_reg("overwrite", Some("ow-chk"), None);
        reg.status = Some("passing".to_string());
        service.register_check(reg).await.unwrap();

        let check = service.get_check("ow-chk").await.unwrap();
        assert_eq!(check.status, "passing");

        // Re-register with different status
        let mut reg2 = make_check_reg("overwrite-v2", Some("ow-chk"), None);
        reg2.status = Some("critical".to_string());
        service.register_check(reg2).await.unwrap();

        let check = service.get_check("ow-chk").await.unwrap();
        assert_eq!(check.name, "overwrite-v2");
        assert_eq!(check.status, "critical");
    }

    fn create_test_health_service_with_registry()
    -> (ConsulHealthService, Arc<InstanceCheckRegistry>) {
        let registry = Arc::new(InstanceCheckRegistry::with_naming_service(Arc::new(
            NamingService::new(),
        )));
        let check_index = Arc::new(ConsulCheckIndex::new());
        let service = ConsulHealthService::new(registry.clone(), check_index);
        (service, registry)
    }

    /// A check is identified by (node, check_id), so the registry key is
    /// node-qualified while the id stays bare on the wire.
    #[tokio::test]
    async fn check_keys_are_node_qualified_and_ids_stay_bare() {
        let service = ConsulHealthService::new(
            Arc::new(InstanceCheckRegistry::with_naming_service(Arc::new(
                NamingService::new(),
            ))),
            Arc::new(ConsulCheckIndex::new()),
        )
        .with_node_name("c2".to_string());
        let registry = service.registry();

        let reg = CheckRegistration {
            name: "svc-ttl".to_string(),
            check_id: Some("svc:web-1".to_string()),
            service_id: Some("web-1".to_string()),
            ttl: Some("30s".to_string()),
            ..Default::default()
        };
        service.register_check(reg).await.unwrap();

        assert_eq!(service.check_key("svc:web-1"), "c2#svc:web-1");
        assert!(registry.has_check("c2#svc:web-1"));

        // The agent-facing API keeps talking in bare ids.
        let (config, _) = registry.get_check(&service.check_key("svc:web-1")).unwrap();
        assert_eq!(config.check_id, "svc:web-1", "wire id must stay bare");
        assert_eq!(config.node, "c2", "config carries the owning node");

        let check = service.get_check("svc:web-1").await.expect("check visible");
        assert_eq!(check.check_id, "svc:web-1");
        assert_eq!(check.node, "c2", "health response reports the owning node");
    }

    /// A status change on one node must not touch another node's check.
    #[tokio::test]
    async fn status_updates_do_not_cross_node_boundaries() {
        let registry = Arc::new(InstanceCheckRegistry::with_naming_service(Arc::new(
            NamingService::new(),
        )));
        let check_index = Arc::new(ConsulCheckIndex::new());
        let node1 = ConsulHealthService::new(registry.clone(), check_index.clone())
            .with_node_name("c1".to_string());
        let node2 = ConsulHealthService::new(registry.clone(), check_index)
            .with_node_name("c2".to_string());

        let mk = |id: &str| CheckRegistration {
            name: id.to_string(),
            check_id: Some(id.to_string()),
            ttl: Some("30s".to_string()),
            status: Some("passing".to_string()),
            ..Default::default()
        };
        node1.register_check(mk("serfHealth")).await.unwrap();
        node2.register_check(mk("serfHealth")).await.unwrap();
        assert_eq!(
            node1.get_check("serfHealth").await.unwrap().status,
            "passing"
        );
        assert_eq!(
            node2.get_check("serfHealth").await.unwrap().status,
            "passing"
        );

        // Failing the check on c1 must leave c2's identically-named check
        // untouched — that is what the node qualifier buys us (before it, the
        // two collapsed into one entry and the whole cluster went critical).
        node1
            .update_check_status_async("serfHealth", "critical", Some("c1 down".into()))
            .await
            .unwrap();

        assert_eq!(
            node1.get_check("serfHealth").await.unwrap().status,
            "critical"
        );
        assert_eq!(
            node2.get_check("serfHealth").await.unwrap().status,
            "passing",
            "c2's serfHealth must be unaffected by c1"
        );

        // …and the reverse direction is independent too.
        node2
            .update_check_status_async("serfHealth", "warning", Some("c2 warn".into()))
            .await
            .unwrap();
        assert_eq!(
            node1.get_check("serfHealth").await.unwrap().status,
            "critical"
        );
        assert_eq!(
            node2.get_check("serfHealth").await.unwrap().status,
            "warning"
        );
    }

    #[tokio::test]
    async fn replicated_checks_are_visible_by_instance_coordinates() {
        // A check registered through another node's agent API reaches this
        // node only as a replicated config. `ConsulCheckIndex` is populated
        // solely on the node that handled the registration, so the
        // index-driven lookup cannot see it and the instance would be
        // reported healthy regardless of the owning node's probe result.
        let service = ConsulHealthService::new(
            Arc::new(InstanceCheckRegistry::with_naming_service(Arc::new(
                NamingService::new(),
            ))),
            Arc::new(ConsulCheckIndex::new()),
        )
        .with_node_name("c1".to_string());
        let registry = service.registry();

        let reg = CheckRegistration {
            name: "svc-health".to_string(),
            check_id: Some("svc:web-1".to_string()),
            service_id: Some("web-1".to_string()),
            ttl: Some("30s".to_string()),
            ..Default::default()
        };
        service.register_check(reg).await.unwrap();

        let (mut remote, _) = registry.get_check("c1#svc:web-1").unwrap();
        let (name, ip, port) = (remote.service_name.clone(), remote.ip.clone(), remote.port);
        remote.node = "c2".to_string(); // pretend this arrived from node c2
        registry.restore_check(remote);

        let found = service
            .get_instance_checks_by_coords(&name, &ip, port)
            .await;
        assert_eq!(
            found.len(),
            2,
            "both the local copy and the replicated one are visible"
        );
        assert!(
            found.iter().any(|c| c.node == "c2"),
            "the replicated copy keeps reporting its owning node"
        );
        let replicated = found.iter().find(|c| c.node == "c2").unwrap();
        assert!(
            !replicated.service_id.is_empty(),
            "a replicated service check must still resolve a service id, \
             otherwise the health aggregation treats it as node-level and \
             attaches it to every instance of that node"
        );
    }

    #[test]
    fn test_health_service_creation() {
        let (service, _) = create_test_health_service_with_registry();
        let expected_node = hostname::get()
            .map(|h| h.to_string_lossy().to_string())
            .unwrap_or_else(|_| "batata-node".to_string());
        assert_eq!(service.node_name, expected_node);
    }

    #[test]
    fn test_health_service_registry_access() {
        let (_service, registry) = create_test_health_service_with_registry();
        // Registry should be accessible and empty
        let checks = registry.get_all_checks();
        assert!(checks.is_empty(), "Registry should start empty");
    }

    #[test]
    fn test_check_status_from_consul_string() {
        assert_eq!(check_status_from_consul("passing"), CheckStatus::Passing);
        assert_eq!(check_status_from_consul("warning"), CheckStatus::Warning);
        assert_eq!(check_status_from_consul("critical"), CheckStatus::Critical);
        assert_eq!(check_status_from_consul("unknown"), CheckStatus::Critical); // default
    }

    #[test]
    fn test_check_type_from_consul_string() {
        assert_eq!(check_type_from_consul("tcp"), RegistryCheckType::Tcp);
        assert_eq!(check_type_from_consul("http"), RegistryCheckType::Http);
        assert_eq!(check_type_from_consul("ttl"), RegistryCheckType::Ttl);
        assert_eq!(check_type_from_consul("grpc"), RegistryCheckType::Grpc);
        assert_eq!(check_type_from_consul("unknown"), RegistryCheckType::None);
    }

    #[tokio::test]
    async fn test_register_check_accepts_script() {
        let (service, registry) = create_test_health_service_with_registry();
        let reg = CheckRegistration {
            name: "script-check".to_string(),
            check_id: Some("svc:script-1".to_string()),
            script: Some("/bin/check.sh".to_string()),
            interval: Some("10s".to_string()),
            ..Default::default()
        };
        service
            .register_check(reg)
            .await
            .expect("script check should be accepted");
        let (config, _) = registry
            .get_check(&service.check_key("svc:script-1"))
            .expect("check should be registered");
        assert_eq!(config.check_type, RegistryCheckType::Script);
        assert_eq!(config.script.as_deref(), Some("/bin/check.sh"));
    }

    #[tokio::test]
    async fn test_register_check_accepts_args_script() {
        let (service, registry) = create_test_health_service_with_registry();
        let reg = CheckRegistration {
            name: "args-check".to_string(),
            check_id: Some("svc:args-1".to_string()),
            args: Some(vec!["/bin/ping".into(), "-c".into(), "1".into()]),
            interval: Some("10s".to_string()),
            ..Default::default()
        };
        service
            .register_check(reg)
            .await
            .expect("args check should be accepted");
        let (config, _) = registry
            .get_check(&service.check_key("svc:args-1"))
            .expect("check should be registered");
        assert_eq!(config.check_type, RegistryCheckType::Script);
        assert_eq!(
            config.args.as_deref(),
            Some(&["/bin/ping".to_string(), "-c".to_string(), "1".to_string()][..])
        );
    }

    #[tokio::test]
    async fn test_register_check_accepts_docker() {
        let (service, registry) = create_test_health_service_with_registry();
        let reg = CheckRegistration {
            name: "docker-check".to_string(),
            check_id: Some("svc:docker-1".to_string()),
            docker_container_id: Some("abc123".to_string()),
            args: Some(vec!["/health.sh".into()]),
            interval: Some("10s".to_string()),
            ..Default::default()
        };
        service
            .register_check(reg)
            .await
            .expect("docker check should be accepted");
        let (config, _) = registry
            .get_check(&service.check_key("svc:docker-1"))
            .expect("check should be registered");
        assert_eq!(config.check_type, RegistryCheckType::Docker);
        assert_eq!(config.docker_container_id.as_deref(), Some("abc123"));
    }

    #[tokio::test]
    async fn test_register_check_accepts_alias() {
        let (service, registry) = create_test_health_service_with_registry();
        let reg = CheckRegistration {
            name: "alias-check".to_string(),
            check_id: Some("svc:alias-1".to_string()),
            alias_service: Some("web".to_string()),
            ..Default::default()
        };
        service
            .register_check(reg)
            .await
            .expect("alias check should be accepted");
        // Alias checks are registered internally as TTL checks
        let (config, _) = registry
            .get_check(&service.check_key("svc:alias-1"))
            .expect("check should be registered");
        assert_eq!(config.check_type, RegistryCheckType::Ttl);
    }

    #[tokio::test]
    async fn test_alias_check_syncs_status_from_service() {
        let (service, registry) = create_test_health_service_with_registry();

        // Register a service check (TCP) that the alias will point to.
        // Start it passing so the alias mirrors passing after sync.
        let svc_check = CheckRegistration {
            name: "web-check".to_string(),
            check_id: Some("svc:web-1".to_string()),
            service_id: Some("web".to_string()),
            service_name: Some("web".to_string()),
            tcp: Some("127.0.0.1:8080".to_string()),
            interval: Some("10s".to_string()),
            status: Some("passing".to_string()),
            ..Default::default()
        };
        service
            .register_check(svc_check)
            .await
            .expect("service check should register");

        // Register an alias check pointing to service "web"
        let alias_reg = CheckRegistration {
            name: "alias-web".to_string(),
            check_id: Some("alias:web".to_string()),
            alias_service: Some("web".to_string()),
            ..Default::default()
        };
        service
            .register_check(alias_reg)
            .await
            .expect("alias check should register");

        // Sync alias checks so the alias mirrors the (passing) service check
        service.sync_alias_checks().await;
        let (_, alias_status) = registry
            .get_check(&service.check_key("alias:web"))
            .expect("alias check exists");
        assert_eq!(alias_status.status, CheckStatus::Passing);

        // Update the service check to critical — update_check_status_async
        // calls sync_alias_checks internally.
        service
            .update_check_status_async("svc:web-1", "critical", None)
            .await
            .expect("update should succeed");

        let (_, alias_status) = registry
            .get_check(&service.check_key("alias:web"))
            .expect("alias check exists");
        assert_eq!(alias_status.status, CheckStatus::Critical);

        // Update the service check back to passing
        service
            .update_check_status_async("svc:web-1", "passing", None)
            .await
            .expect("update should succeed");

        let (_, alias_status) = registry
            .get_check(&service.check_key("alias:web"))
            .expect("alias check exists");
        assert_eq!(alias_status.status, CheckStatus::Passing);
    }

    #[tokio::test]
    async fn test_alias_check_is_passing_when_target_has_no_checks() {
        let (service, registry) = create_test_health_service_with_registry();

        // Alias to a service that has no checks at all, and to a node that has
        // none either. Consul starts an alias at passing ("No checks found.")
        // and only degrades to critical when the aliased target does not exist,
        // so a check-less target must not be mirrored as critical — otherwise
        // `?passing` would hide every service that registers no checks.
        for (check_id, alias_reg) in [
            (
                "alias:empty-svc",
                CheckRegistration {
                    name: "alias-empty-svc".to_string(),
                    check_id: Some("alias:empty-svc".to_string()),
                    alias_service: Some("no-checks-svc".to_string()),
                    ..Default::default()
                },
            ),
            (
                "alias:empty-node",
                CheckRegistration {
                    name: "alias-empty-node".to_string(),
                    check_id: Some("alias:empty-node".to_string()),
                    alias_node: Some("no-checks-node".to_string()),
                    ..Default::default()
                },
            ),
        ] {
            service
                .register_check(alias_reg)
                .await
                .expect("alias check should register");

            service.sync_alias_checks().await;
            let (_, alias_status) = registry
                .get_check(&service.check_key(check_id))
                .expect("alias check exists");
            assert_eq!(
                alias_status.status,
                CheckStatus::Passing,
                "alias {check_id} to a check-less target must stay passing"
            );
        }
    }

    #[tokio::test]
    async fn test_alias_check_syncs_warning_status() {
        let (service, registry) = create_test_health_service_with_registry();

        let svc_check = CheckRegistration {
            name: "warn-check".to_string(),
            check_id: Some("svc:warn-1".to_string()),
            service_id: Some("warnsvc".to_string()),
            service_name: Some("warnsvc".to_string()),
            tcp: Some("127.0.0.1:8081".to_string()),
            interval: Some("10s".to_string()),
            ..Default::default()
        };
        service
            .register_check(svc_check)
            .await
            .expect("service check should register");

        let alias_reg = CheckRegistration {
            name: "alias-warn".to_string(),
            check_id: Some("alias:warn".to_string()),
            alias_service: Some("warnsvc".to_string()),
            ..Default::default()
        };
        service
            .register_check(alias_reg)
            .await
            .expect("alias check should register");

        service
            .update_check_status_async("svc:warn-1", "warning", None)
            .await
            .expect("update should succeed");

        let (_, alias_status) = registry
            .get_check(&service.check_key("alias:warn"))
            .expect("alias check exists");
        assert_eq!(alias_status.status, CheckStatus::Warning);
    }

    #[tokio::test]
    async fn test_register_check_accepts_regular_http() {
        let (service, registry) = create_test_health_service_with_registry();
        let reg = CheckRegistration {
            name: "http-ok".to_string(),
            check_id: Some("svc:http-1".to_string()),
            http: Some("http://127.0.0.1:8080/health".to_string()),
            interval: Some("10s".to_string()),
            ..Default::default()
        };
        service.register_check(reg).await.unwrap();
        assert!(
            registry.has_check(&service.check_key("svc:http-1")),
            "registry should contain accepted HTTP check"
        );
    }

    #[tokio::test]
    async fn test_register_and_query_ttl_check() {
        let (_service, registry) = create_test_health_service_with_registry();

        let config = InstanceCheckConfig {
            check_id: "svc:web-1".to_string(),
            name: "Web health".to_string(),
            check_type: RegistryCheckType::Ttl,
            namespace: "public".to_string(),
            group_name: "DEFAULT_GROUP".to_string(),
            service_name: "web".to_string(),
            ip: "10.0.0.1".to_string(),
            port: 8080,
            cluster_name: "DEFAULT".to_string(),
            http_url: None,
            tls_skip_verify: false,
            tcp_addr: None,
            grpc_addr: None,
            db_url: None,
            script: None,
            args: None,
            docker_container_id: None,
            interval: Duration::from_secs(10),
            timeout: Duration::from_secs(5),
            wire_timeout: None,
            ttl: Some(Duration::from_secs(30)),
            success_before_passing: 0,
            failures_before_critical: 0,
            deregister_critical_after: None,
            initial_status: CheckStatus::Critical,
            notes: String::new(),
            service_tags: vec![],
            node: String::new(),
        };
        registry.register_check(config);

        // Check should be registered
        let check = registry.get_check("svc:web-1");
        assert!(check.is_some(), "Check should be registered");
        let (config, status) = check.unwrap();
        assert_eq!(config.check_type, RegistryCheckType::Ttl);
        assert_eq!(status.status, CheckStatus::Critical); // initial

        // Update via TTL
        registry
            .ttl_update(
                "svc:web-1",
                CheckStatus::Passing,
                Some("all good".to_string()),
            )
            .await;
        let (_, status) = registry.get_check("svc:web-1").unwrap();
        assert_eq!(status.status, CheckStatus::Passing);
        assert_eq!(status.output, "all good");
    }

    #[tokio::test]
    async fn test_pass_warn_fail_cycle() {
        let (_service, registry) = create_test_health_service_with_registry();

        let config = InstanceCheckConfig {
            check_id: "cycle-check".to_string(),
            name: "Cycle test".to_string(),
            check_type: RegistryCheckType::Ttl,
            namespace: "public".to_string(),
            group_name: "DEFAULT_GROUP".to_string(),
            service_name: "cycle-svc".to_string(),
            ip: "10.0.0.1".to_string(),
            port: 8080,
            cluster_name: "DEFAULT".to_string(),
            http_url: None,
            tls_skip_verify: false,
            tcp_addr: None,
            grpc_addr: None,
            db_url: None,
            script: None,
            args: None,
            docker_container_id: None,
            interval: Duration::from_secs(10),
            timeout: Duration::from_secs(5),
            wire_timeout: None,
            ttl: Some(Duration::from_secs(30)),
            success_before_passing: 0,
            failures_before_critical: 0,
            deregister_critical_after: None,
            initial_status: CheckStatus::Passing,
            notes: String::new(),
            service_tags: vec![],
            node: String::new(),
        };
        registry.register_check(config);

        // Pass
        registry
            .ttl_update("cycle-check", CheckStatus::Passing, Some("ok".to_string()))
            .await;
        assert_eq!(
            registry.get_check("cycle-check").unwrap().1.status,
            CheckStatus::Passing
        );

        // Warn
        registry
            .ttl_update(
                "cycle-check",
                CheckStatus::Warning,
                Some("degraded".to_string()),
            )
            .await;
        let (_, status) = registry.get_check("cycle-check").unwrap();
        assert_eq!(status.status, CheckStatus::Warning);
        assert!(
            status.status.is_healthy(),
            "Warning should still be healthy"
        );

        // Fail
        registry
            .ttl_update(
                "cycle-check",
                CheckStatus::Critical,
                Some("down".to_string()),
            )
            .await;
        let (_, status) = registry.get_check("cycle-check").unwrap();
        assert_eq!(status.status, CheckStatus::Critical);
        assert!(
            !status.status.is_healthy(),
            "Critical should not be healthy"
        );
        assert!(
            status.critical_since.is_some(),
            "Critical should set critical_since"
        );

        // Pass again — should clear critical_since
        registry
            .ttl_update(
                "cycle-check",
                CheckStatus::Passing,
                Some("recovered".to_string()),
            )
            .await;
        let (_, status) = registry.get_check("cycle-check").unwrap();
        assert_eq!(status.status, CheckStatus::Passing);
    }

    #[tokio::test]
    async fn test_scheduler_invoked_for_active_checks() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let health_service = create_test_service();

        // Track scheduler invocations
        let call_count = Arc::new(AtomicUsize::new(0));
        let scheduled_ids = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));

        let count_clone = call_count.clone();
        let ids_clone = scheduled_ids.clone();
        health_service.set_check_scheduler(Arc::new(move |check_key| {
            count_clone.fetch_add(1, Ordering::SeqCst);
            ids_clone.lock().unwrap().push(check_key.to_string());
        }));

        // Register a TCP check (active) — should invoke scheduler
        let tcp_reg = CheckRegistration {
            name: "tcp-active".to_string(),
            check_id: Some("tcp-active-1".to_string()),
            service_id: Some("web-1".to_string()),
            service_name: Some("web".to_string()),
            tcp: Some("127.0.0.1:8080".to_string()),
            interval: Some("10s".to_string()),
            ..Default::default()
        };
        health_service.register_check(tcp_reg).await.unwrap();

        // Register an HTTP check (active) — should invoke scheduler
        let http_reg = CheckRegistration {
            name: "http-active".to_string(),
            check_id: Some("http-active-1".to_string()),
            service_id: Some("api-1".to_string()),
            service_name: Some("api".to_string()),
            http: Some("http://127.0.0.1:8080/health".to_string()),
            interval: Some("5s".to_string()),
            ..Default::default()
        };
        health_service.register_check(http_reg).await.unwrap();

        // Register a TTL check (passive) — should NOT invoke scheduler
        let ttl_reg = CheckRegistration {
            name: "ttl-passive".to_string(),
            check_id: Some("ttl-passive-1".to_string()),
            service_id: Some("db-1".to_string()),
            service_name: Some("db".to_string()),
            ttl: Some("30s".to_string()),
            ..Default::default()
        };
        health_service.register_check(ttl_reg).await.unwrap();

        // Verify scheduler was called exactly 2 times (TCP + HTTP, not TTL)
        assert_eq!(
            call_count.load(Ordering::SeqCst),
            2,
            "Scheduler should be invoked for active checks (TCP, HTTP) but not TTL"
        );

        let ids = scheduled_ids.lock().unwrap();
        assert!(
            ids.contains(&health_service.check_key("tcp-active-1")),
            "TCP check should be scheduled"
        );
        assert!(
            ids.contains(&health_service.check_key("http-active-1")),
            "HTTP check should be scheduled"
        );
        assert!(
            !ids.contains(&health_service.check_key("ttl-passive-1")),
            "TTL check should NOT be scheduled"
        );
    }

    // ========================================================================
    // Cross-peer health resolution tests
    // ========================================================================

    use crate::peering::{Peering, PeeringRemoteInfo, PeeringState, PeeringStreamStatus};

    fn make_peering(
        name: &str,
        state: PeeringState,
        remote_dc: &str,
        imported: &[&str],
    ) -> Peering {
        Peering {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.to_string(),
            partition: String::new(),
            state,
            peer_id: uuid::Uuid::new_v4().to_string(),
            peer_server_name: String::new(),
            peer_server_addresses: Vec::new(),
            peer_ca_pems: Vec::new(),
            meta: Default::default(),
            stream_status: PeeringStreamStatus {
                imported_services: imported.iter().map(|s| s.to_string()).collect(),
                exported_services: Vec::new(),
                last_heartbeat: None,
                last_receive: None,
                last_send: None,
            },
            create_index: 1,
            modify_index: 1,
            remote: PeeringRemoteInfo {
                partition: "default".to_string(),
                datacenter: remote_dc.to_string(),
            },
            deleted_at: None,
        }
    }

    #[test]
    fn cross_peer_unknown_peering_returns_empty_with_fallback_dc() {
        let peering_service = crate::peering::ConsulPeeringService::new();
        let (dc, results) = resolve_cross_peer_health(
            &peering_service,
            "unknown-peer",
            "web",
            "default",
            "dc1",
            false,
        );
        assert!(results.is_empty());
        assert_eq!(dc, "dc1"); // falls back to local DC
    }

    #[test]
    fn cross_peer_inactive_peering_returns_empty() {
        let peering_service = crate::peering::ConsulPeeringService::new();
        let peering = make_peering("pending-peer", PeeringState::Pending, "dc-remote", &["web"]);
        peering_service
            .peerings_for_test()
            .insert("pending-peer".to_string(), peering);

        let (dc, results) = resolve_cross_peer_health(
            &peering_service,
            "pending-peer",
            "web",
            "default",
            "dc1",
            false,
        );
        assert!(results.is_empty());
        // effective DC is still the remote DC (peering exists)
        assert_eq!(dc, "dc-remote");
    }

    #[test]
    fn cross_peer_service_not_imported_returns_empty() {
        let peering_service = crate::peering::ConsulPeeringService::new();
        let peering = make_peering("active-peer", PeeringState::Active, "dc-remote", &["api"]);
        peering_service
            .peerings_for_test()
            .insert("active-peer".to_string(), peering);

        let (_dc, results) = resolve_cross_peer_health(
            &peering_service,
            "active-peer",
            "web",
            "default",
            "dc1",
            false,
        );
        assert!(results.is_empty());
    }

    #[test]
    fn cross_peer_imported_service_returns_empty_no_replication() {
        let peering_service = crate::peering::ConsulPeeringService::new();
        let peering = make_peering("active-peer", PeeringState::Active, "dc-remote", &["web"]);
        peering_service
            .peerings_for_test()
            .insert("active-peer".to_string(), peering);

        let (dc, results) = resolve_cross_peer_health(
            &peering_service,
            "active-peer",
            "web",
            "default",
            "dc1",
            false,
        );
        // Service is imported but remote instances are not replicated yet.
        assert!(results.is_empty());
        assert_eq!(dc, "dc-remote");
    }

    #[test]
    fn cross_peer_imported_service_with_instances_returns_them() {
        use crate::peering::{PeeringImportedCheck, PeeringImportedService};

        let peering_service = crate::peering::ConsulPeeringService::new();
        let peering = make_peering("active-peer", PeeringState::Active, "dc-remote", &["web"]);
        peering_service
            .peerings_for_test()
            .insert("active-peer".to_string(), peering);

        // Seed imported instances directly.
        let instances = vec![PeeringImportedService {
            service_name: "web".to_string(),
            service_id: "web-1".to_string(),
            address: "10.0.0.10".to_string(),
            port: 8080,
            tags: vec!["v1".to_string()],
            meta: Default::default(),
            datacenter: "dc-remote".to_string(),
            node: "remote-node".to_string(),
            node_address: "10.0.0.10".to_string(),
            checks: vec![PeeringImportedCheck {
                check_id: "check-web-1".to_string(),
                name: "web check".to_string(),
                status: "passing".to_string(),
                output: String::new(),
            }],
            imported_at: "2026-01-01T00:00:00Z".to_string(),
        }];
        peering_service
            .imported_instances_for_test()
            .insert("active-peer".to_string(), instances);

        let (dc, results) = resolve_cross_peer_health(
            &peering_service,
            "active-peer",
            "web",
            "default",
            "dc1",
            false,
        );
        assert_eq!(dc, "dc-remote");
        assert_eq!(results.len(), 1);

        let sh = &results[0];
        assert_eq!(sh.service.id, "web-1");
        assert_eq!(sh.service.service, "web");
        assert_eq!(sh.service.address, "10.0.0.10");
        assert_eq!(sh.service.port, 8080);
        assert_eq!(sh.service.peer_name.as_deref(), Some("active-peer"));
        assert_eq!(sh.service.datacenter.as_deref(), Some("dc-remote"));
        assert_eq!(sh.node.node, "remote-node");
        assert_eq!(sh.node.address, "10.0.0.10");
        assert_eq!(sh.node.datacenter, "dc-remote");
        assert_eq!(sh.checks.len(), 1);
        assert_eq!(sh.checks[0].status, "passing");
    }

    #[test]
    fn cross_peer_passing_only_filters_critical_instances() {
        use crate::peering::{PeeringImportedCheck, PeeringImportedService};

        let peering_service = crate::peering::ConsulPeeringService::new();
        let peering = make_peering("active-peer", PeeringState::Active, "dc-remote", &["web"]);
        peering_service
            .peerings_for_test()
            .insert("active-peer".to_string(), peering);

        let passing = PeeringImportedService {
            service_name: "web".to_string(),
            service_id: "web-1".to_string(),
            address: "10.0.0.10".to_string(),
            port: 8080,
            tags: vec![],
            meta: Default::default(),
            datacenter: "dc-remote".to_string(),
            node: "n1".to_string(),
            node_address: "10.0.0.10".to_string(),
            checks: vec![PeeringImportedCheck {
                check_id: "c1".to_string(),
                name: "c1".to_string(),
                status: "passing".to_string(),
                output: String::new(),
            }],
            imported_at: "2026-01-01T00:00:00Z".to_string(),
        };
        let critical = PeeringImportedService {
            service_name: "web".to_string(),
            service_id: "web-2".to_string(),
            address: "10.0.0.11".to_string(),
            port: 8080,
            tags: vec![],
            meta: Default::default(),
            datacenter: "dc-remote".to_string(),
            node: "n2".to_string(),
            node_address: "10.0.0.11".to_string(),
            checks: vec![PeeringImportedCheck {
                check_id: "c2".to_string(),
                name: "c2".to_string(),
                status: "critical".to_string(),
                output: String::new(),
            }],
            imported_at: "2026-01-01T00:00:00Z".to_string(),
        };
        peering_service
            .imported_instances_for_test()
            .insert("active-peer".to_string(), vec![passing, critical]);

        // passing_only=false returns both.
        let (_, all) = resolve_cross_peer_health(
            &peering_service,
            "active-peer",
            "web",
            "default",
            "dc1",
            false,
        );
        assert_eq!(all.len(), 2);

        // passing_only=true returns only the passing instance.
        let (_, filtered) = resolve_cross_peer_health(
            &peering_service,
            "active-peer",
            "web",
            "default",
            "dc1",
            true,
        );
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].service.id, "web-1");
    }

    // ---- Raft-backed check-config replication guards ----

    /// Records the requests a check write emits, and can be configured to
    /// reject or fail so tests exercise fail-closed behaviour.
    struct RecordingCheckSink {
        requests: std::sync::Mutex<Vec<ConsulRaftRequest>>,
        mode: std::sync::Mutex<SinkMode>,
    }

    #[derive(Clone, Copy, PartialEq)]
    enum SinkMode {
        Accept,
        Reject,
        Fail,
    }

    impl RecordingCheckSink {
        fn new() -> Arc<Self> {
            Self::with_mode(SinkMode::Accept)
        }

        fn with_mode(mode: SinkMode) -> Arc<Self> {
            Arc::new(Self {
                requests: std::sync::Mutex::new(Vec::new()),
                mode: std::sync::Mutex::new(mode),
            })
        }

        fn op_types(&self) -> Vec<&'static str> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .map(|r| r.op_type())
                .collect()
        }
    }

    #[async_trait::async_trait]
    impl HealthCheckRaftSink for RecordingCheckSink {
        async fn write(&self, request: ConsulRaftRequest) -> Result<ConsulRaftResponse, String> {
            let mode = *self.mode.lock().unwrap();
            self.requests.lock().unwrap().push(request);
            match mode {
                SinkMode::Accept => Ok(ConsulRaftResponse::success()),
                SinkMode::Reject => Ok(ConsulRaftResponse::failure("apply rejected".to_string())),
                SinkMode::Fail => Err("no leader".to_string()),
            }
        }
    }

    fn service_with_sink(sink: Arc<dyn HealthCheckRaftSink>) -> ConsulHealthService {
        let naming_service = Arc::new(NamingService::new());
        let registry = Arc::new(InstanceCheckRegistry::with_naming_service(naming_service));
        let check_index = Arc::new(ConsulCheckIndex::new());
        ConsulHealthService::new(registry, check_index)
            .with_node_name("node-a".to_string())
            .with_raft_sink(sink)
    }

    #[tokio::test]
    async fn check_register_and_deregister_emit_raft_requests() {
        let sink = RecordingCheckSink::new();
        let service = service_with_sink(sink.clone());
        let reg = make_check_reg("web-health", Some("web-1-check"), Some("web-1"));

        service.register_check(reg).await.unwrap();
        service.deregister_check("web-1-check").await.unwrap();

        assert_eq!(
            sink.op_types(),
            vec!["HealthCheckRegister", "HealthCheckDeregister"]
        );
        // The persisted key must be node-qualified so FSM restore matches.
        let requests = sink.requests.lock().unwrap();
        match &requests[0] {
            ConsulRaftRequest::HealthCheckRegister {
                check_id,
                config_json,
            } => {
                assert_eq!(check_id, "node-a#web-1-check");
                assert!(config_json.contains("web-1-check"));
            }
            other => panic!("unexpected request: {:?}", other),
        }
    }

    #[tokio::test]
    async fn check_register_fails_closed_on_rejected_or_failed_apply() {
        for mode in [SinkMode::Reject, SinkMode::Fail] {
            let sink = RecordingCheckSink::with_mode(mode);
            let service = service_with_sink(sink.clone());
            let reg = make_check_reg("web-health", Some("web-1-check"), Some("web-1"));
            assert!(service.register_check(reg).await.is_err());
        }
    }

    #[tokio::test]
    async fn check_deregister_fails_closed_on_rejected_apply() {
        // Register locally via a standalone service (no sink), then rebind the
        // same registry into a service whose sink rejects the removal.
        let naming_service = Arc::new(NamingService::new());
        let registry = Arc::new(InstanceCheckRegistry::with_naming_service(naming_service));
        let check_index = Arc::new(ConsulCheckIndex::new());
        let bootstrap = ConsulHealthService::new(registry.clone(), check_index.clone())
            .with_node_name("node-a".to_string());
        bootstrap
            .register_check(make_check_reg(
                "web-health",
                Some("web-1-check"),
                Some("web-1"),
            ))
            .await
            .unwrap();

        let sink = RecordingCheckSink::with_mode(SinkMode::Reject);
        let service = ConsulHealthService::new(registry, check_index)
            .with_node_name("node-a".to_string())
            .with_raft_sink(sink);
        assert!(service.deregister_check("web-1-check").await.is_err());
    }

    #[tokio::test]
    async fn standalone_check_write_emits_no_raft_request() {
        let service = create_test_service();
        service
            .register_check(make_check_reg(
                "web-health",
                Some("web-1-check"),
                Some("web-1"),
            ))
            .await
            .unwrap();
        service.deregister_check("web-1-check").await.unwrap();
        // No sink attached => both writes succeed locally with no Raft traffic.
        assert!(service.get_check("web-1-check").await.is_none());
    }

    #[tokio::test]
    async fn bulk_check_deregister_replicates_every_check() {
        let sink = RecordingCheckSink::new();
        let service = service_with_sink(sink.clone());
        let reg1 = make_check_reg("c1", Some("inst-c1"), Some("web-1"));
        let reg2 = make_check_reg("c2", Some("inst-c2"), Some("web-1"));
        service.register_check(reg1).await.unwrap();
        service.register_check(reg2).await.unwrap();
        sink.requests.lock().unwrap().clear();

        // Derive the actual instance key from a registered config.
        let cfg = service
            .registry()
            .get_check_config(&service.check_key("inst-c1"))
            .unwrap();
        let real_instance_key = format!(
            "{}#{}#{}#{}#{}#{}",
            cfg.namespace, cfg.group_name, cfg.service_name, cfg.ip, cfg.port, cfg.cluster_name
        );
        service
            .deregister_instance_checks_replicated(&real_instance_key)
            .await
            .unwrap();
        assert_eq!(
            sink.op_types(),
            vec!["HealthCheckDeregister", "HealthCheckDeregister"]
        );
    }
}
