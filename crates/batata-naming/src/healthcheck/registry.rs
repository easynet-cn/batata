//! Unified health check registry
//!
//! InstanceCheckRegistry provides a single source of truth for all health checks.
//! It:
//! - Stores check configs and runtime statuses
//! - Indexes checks by instance and service for fast lookup
//! - Aggregates multiple checks per instance into a single healthy/unhealthy decision
//! - Immediately syncs health status changes via HealthCheckResultHandler

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dashmap::DashMap;
use tracing::{debug, info, warn};

use batata_plugin::HealthCheckResultHandler;

/// Cluster-mode replication side-channel for health-check status.
///
/// Implementations decide whether a status update should be written
/// through Raft (cluster leader) or simply forwarded:
/// * `true`  — replicator took ownership; registry MUST NOT apply locally.
///             The Raft apply path will write into the registry on every
///             node via `HealthCheckApplyHook` (including this one).
/// * `false` — registry should fall through to its in-process apply.
///
/// The methods are async because the cluster impl awaits a Raft write
/// (which transparently forwards to the leader if this node is a
/// follower and waits for local apply, giving read-your-write semantics
/// even when an HTTP request lands on a follower).
///
/// In standalone mode no replicator is registered and `update_check_result`
/// always applies locally — preserving the original single-node behavior.
#[async_trait::async_trait]
pub trait HealthStatusReplicator: Send + Sync {
    /// Performs the `replicate_status` operation.
    async fn replicate_status(
        &self,
        check_key: &str,
        success: bool,
        output: &str,
        response_time_ms: u64,
    ) -> bool;

    /// Performs the `replicate_ttl` operation.
    async fn replicate_ttl(&self, check_key: &str, status: &str, output: Option<&str>) -> bool;
}

/// Tri-state health check status
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CheckStatus {
    /// Healthy
    Passing,
    /// Degraded but still healthy
    Warning,
    /// Unhealthy
    Critical,
}

impl CheckStatus {
    /// String representation of the status
    pub fn as_str(&self) -> &str {
        match self {
            Self::Passing => "passing",
            Self::Warning => "warning",
            Self::Critical => "critical",
        }
    }

    /// Whether this status is considered healthy
    pub fn is_healthy(&self) -> bool {
        matches!(self, Self::Passing | Self::Warning)
    }
}

/// Health check type
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CheckType {
    /// No active health check
    None,
    /// TCP connection test
    Tcp,
    /// HTTP GET request
    Http,
    /// TTL-based passive check
    Ttl,
    /// gRPC health protocol
    Grpc,
    /// MySQL/Database health check
    Mysql,
    /// External script/command execution (Consul-compatible)
    Script,
    /// Execute command inside a Docker container (Consul-compatible)
    Docker,
}

impl CheckType {
    /// Performs the `as_str` operation.
    pub fn as_str(&self) -> &str {
        match self {
            Self::None => "",
            Self::Tcp => "tcp",
            Self::Http => "http",
            Self::Ttl => "ttl",
            Self::Grpc => "grpc",
            Self::Mysql => "mysql",
            Self::Script => "script",
            Self::Docker => "docker",
        }
    }

    /// Parse from string
    pub fn from_str_value(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "tcp" => Self::Tcp,
            "http" => Self::Http,
            "ttl" => Self::Ttl,
            "grpc" => Self::Grpc,
            "mysql" => Self::Mysql,
            "script" => Self::Script,
            "docker" => Self::Docker,
            "none" | "" => Self::None,
            _ => Self::None,
        }
    }

    /// Whether this check type requires active (outbound) checking
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Tcp | Self::Http | Self::Grpc | Self::Mysql | Self::Script | Self::Docker
        )
    }
}

/// Check configuration (static after registration)
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct InstanceCheckConfig {
    /// Unique check ID
    pub check_id: String,
    /// Human-readable name
    pub name: String,
    /// Check protocol type
    pub check_type: CheckType,
    // Location coordinates
    /// The `namespace` value.
    pub namespace: String,
    /// The `group_name` value.
    pub group_name: String,
    /// The `service_name` value.
    pub service_name: String,
    /// The `ip` value.
    pub ip: String,
    /// The `port` value.
    pub port: i32,
    /// The `cluster_name` value.
    pub cluster_name: String,
    // Active check params
    /// The `http_url` value.
    pub http_url: Option<String>,
    /// Skip TLS certificate verification for HTTPS checks (Consul `TLSSkipVerify`,
    /// default false to match upstream Consul).
    #[serde(default)]
    pub tls_skip_verify: bool,
    /// The `tcp_addr` value.
    pub tcp_addr: Option<String>,
    /// The `grpc_addr` value.
    pub grpc_addr: Option<String>,
    /// Database connection URL for database health check (MySQL/PostgreSQL/SQLite)
    pub db_url: Option<String>,
    /// Script command string (Consul-compatible script check)
    pub script: Option<String>,
    /// Script arguments array (Consul-compatible args check)
    pub args: Option<Vec<String>>,
    /// Docker container ID for docker exec checks (Consul-compatible)
    pub docker_container_id: Option<String>,
    /// The `interval` value.
    pub interval: Duration,
    /// The `timeout` value.
    pub timeout: Duration,
    /// Timeout declared by the client on the wire (Consul `CheckDefinition.Timeout`).
    /// `timeout` above is the effective execution timeout with a fallback, while
    /// Consul 2.1.1's `HealthCheck.Timeout` echoes the declared duration ("0s"
    /// when omitted). `None` means this config was created by a facade without
    /// a declared timeout or predates this field.
    #[serde(default)]
    pub wire_timeout: Option<Duration>,
    // TTL params
    /// The `ttl` value.
    pub ttl: Option<Duration>,
    // Thresholds
    /// Consecutive successes before transitioning to Passing (default: 0 = immediate)
    pub success_before_passing: u32,
    /// Consecutive failures before transitioning to Critical (default: 0 = immediate; Nacos uses 3)
    pub failures_before_critical: u32,
    // Auto-deregistration
    /// The `deregister_critical_after` value.
    pub deregister_critical_after: Option<Duration>,
    /// Initial status when check is registered
    pub initial_status: CheckStatus,
    /// Notes / maintenance reason
    pub notes: String,
    /// Service tags (carried from service registration for health check responses)
    #[cfg_attr(test, allow(dead_code))]
    pub service_tags: Vec<String>,
    /// Owning node of the check, in the Consul sense (a check is identified
    /// by `(node, check_id)`, see `structs.go` `CheckID` / `HealthCheck`).
    ///
    /// Empty for facades that have no node concept (the Nacos side), in which
    /// case [`Self::registry_key`] degrades to the bare `check_id` and nothing
    /// changes for them.
    ///
    /// Why it lives in the config rather than beside it: the registry key is
    /// derived from the config, so the identity has to travel with the config
    /// — including through snapshots and through the Raft status-replication
    /// payload, which carries the key and is applied on every node. Two nodes
    /// that register an identically-named check (the canonical case is
    /// `serfHealth`, which every Consul agent registers) otherwise collapse
    /// into one entry and a status change on either node overwrites the other.
    #[serde(default)]
    pub node: String,
}

impl InstanceCheckConfig {
    /// Registry key for this check.
    ///
    /// `node#check_id` when the check belongs to a node, bare `check_id`
    /// otherwise. This is the identity used everywhere — including the Raft
    /// health-status replication payload — so a node-scoped status update can
    /// never land on another node's entry.
    pub fn registry_key(&self) -> String {
        qualify_check_key(&self.node, &self.check_id)
    }
}

/// Build the registry key for a check owned by `node`.
///
/// `node` may be empty (facades without nodes), in which case the bare
/// `check_id` is returned unchanged.
pub fn qualify_check_key(node: &str, check_id: &str) -> String {
    if node.is_empty() {
        check_id.to_string()
    } else {
        format!("{node}#{check_id}")
    }
}

/// Split a qualified check key back into `(node, check_id)`.
///
/// Returns `(None, key)` for keys that carry no node qualifier. Note that the
/// split is by the *first* `#`, because check ids themselves may contain `#`
/// (Consul service check ids look like `service:<id>`).
pub fn split_check_key(key: &str) -> (Option<&str>, &str) {
    match key.find('#') {
        Some(idx) if idx > 0 => (Some(&key[..idx]), &key[idx + 1..]),
        _ => (None, key),
    }
}

/// Check runtime status (updated frequently)
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct InstanceCheckStatus {
    /// Current check status
    pub status: CheckStatus,
    /// Last check output message
    pub output: String,
    /// Timestamp in milliseconds
    pub last_updated: i64,
    /// Consecutive successes
    pub consecutive_successes: u32,
    /// Consecutive failures
    pub consecutive_failures: u32,
    /// Timestamp when entered Critical state (for auto-deregistration)
    pub critical_since: Option<i64>,
    /// Last response time in milliseconds
    pub last_response_time_ms: u64,
}

impl InstanceCheckStatus {
    /// Create a new status with the given initial state
    fn new(initial_status: CheckStatus) -> Self {
        let now = current_timestamp_ms();
        let critical_since = if initial_status == CheckStatus::Critical {
            Some(now)
        } else {
            None
        };
        Self {
            status: initial_status,
            output: String::new(),
            last_updated: now,
            consecutive_successes: 0,
            consecutive_failures: 0,
            critical_since,
            last_response_time_ms: 0,
        }
    }
}

/// Location coordinates reserved for the Consul facade.
///
/// The shared health-check kernel is protocol-agnostic: `namespace`,
/// `group_name` and `cluster_name` are only indexing coordinates. Consul has
/// none of these concepts, so its checks are registered under fixed ones.
///
/// These constants live in the kernel rather than in the Consul plugin because
/// the kernel owns the check-key space: keeping the partition here means (a) the
/// plugin cannot drift from the kernel's key format, and (b) the kernel can
/// recognise facade-owned keys without depending on any plugin — the
/// prerequisite for prefix-based dispatch if a second owner ever joins this
/// Raft channel (see `RaftNode::register_health_check_hook`).
pub const CONSUL_FACADE_NAMESPACE: &str = "consul";
/// Group coordinate reserved for the Consul facade (see [`CONSUL_FACADE_NAMESPACE`]).
pub const CONSUL_FACADE_GROUP: &str = "CONSUL_GROUP";
/// Cluster coordinate reserved for the Consul facade (see [`CONSUL_FACADE_NAMESPACE`]).
pub const CONSUL_FACADE_CLUSTER: &str = "DEFAULT";

/// Build an instance key from location coordinates
pub fn build_instance_key(
    namespace: &str,
    group_name: &str,
    service_name: &str,
    ip: &str,
    port: i32,
    cluster_name: &str,
) -> String {
    format!(
        "{}#{}#{}#{}#{}#{}",
        namespace, group_name, service_name, ip, port, cluster_name
    )
}

/// Build a service key from location coordinates
pub fn build_check_service_key(namespace: &str, group_name: &str, service_name: &str) -> String {
    format!("{}#{}#{}", namespace, group_name, service_name)
}

/// Unified health check registry
///
/// Central store for all health check configurations and their runtime statuses.
/// Indexes checks by instance and service for fast lookup, aggregates multiple
/// checks per instance into a single healthy/unhealthy decision, and syncs
/// health status changes via the result handler.
pub struct InstanceCheckRegistry {
    // Primary storage: check_key → config/status
    configs: DashMap<String, InstanceCheckConfig>,
    statuses: DashMap<String, InstanceCheckStatus>,

    // Index: instance_key → [check_key]
    instance_checks: DashMap<String, Vec<String>>,

    // Index: service_key → {instance_key}
    service_instances: DashMap<String, HashSet<String>>,

    // Result handler — called when health status changes.
    result_handler: Arc<dyn HealthCheckResultHandler>,

    /// Cluster-mode Raft replicator. Set once at startup by the cluster
    /// wiring code (see `project_health_status_raft_sync_plan.md`). When
    /// `Some`, `update_check_result` / `ttl_update` route through the
    /// replicator instead of mutating local state directly. The Raft apply
    /// path then calls `apply_status_local` / `apply_ttl_local` on every
    /// node so all registries converge.
    replicator: OnceLock<Arc<dyn HealthStatusReplicator>>,

    // --- amortization counters ------------------------------------------
    //
    // "Responsibility sharding + edge-triggered de-duplication saves work" was
    // asserted in unit tests but never measured, so it was impossible to tell
    // a 2x saving from a 20x one, or to notice a regression that silently
    // turned the de-dup off. These three counters make the claim falsifiable:
    // they answer "how many probes ran on this node" versus "how many of them
    // turned into a Raft entry".
    //
    // They are plain relaxed atomics on purpose: they are diagnostics, not
    // state, so no ordering is required and nothing may block a probe on them.
    probes_recorded: AtomicU64,
    raft_writes: AtomicU64,
    deduped_writes: AtomicU64,
}

impl InstanceCheckRegistry {
    /// Number of probe results this node has recorded since the last reset.
    pub fn probes_recorded(&self) -> u64 {
        self.probes_recorded.load(Ordering::Relaxed)
    }

    /// Number of probe results that actually produced a Raft write.
    pub fn raft_writes(&self) -> u64 {
        self.raft_writes.load(Ordering::Relaxed)
    }

    /// Number of probe results suppressed by the unchanged-status guard.
    pub fn deduped_writes(&self) -> u64 {
        self.deduped_writes.load(Ordering::Relaxed)
    }

    /// Zeroes the amortization counters.
    ///
    /// Tests call this between phases so each measurement starts clean instead
    /// of accumulating across the whole run.
    pub fn reset_amortization_counters(&self) {
        self.probes_recorded.store(0, Ordering::Relaxed);
        self.raft_writes.store(0, Ordering::Relaxed);
        self.deduped_writes.store(0, Ordering::Relaxed);
    }
}

impl InstanceCheckRegistry {
    /// Create a new registry with the given result handler.
    pub fn new(result_handler: Arc<dyn HealthCheckResultHandler>) -> Self {
        Self {
            configs: DashMap::new(),
            statuses: DashMap::new(),
            instance_checks: DashMap::new(),
            service_instances: DashMap::new(),
            result_handler,
            replicator: OnceLock::new(),
            probes_recorded: AtomicU64::new(0),
            raft_writes: AtomicU64::new(0),
            deduped_writes: AtomicU64::new(0),
        }
    }

    /// Install the cluster-mode Raft replicator. Idempotent — calling more
    /// than once is a no-op (the first replicator wins).
    pub fn set_replicator(&self, replicator: Arc<dyn HealthStatusReplicator>) {
        let _ = self.replicator.set(replicator);
    }

    /// Convenience constructor for the core Batata naming service.
    ///
    /// Creates a `CoreResultHandler` wrapping the given NamingServiceProvider,
    /// so health status changes are synced to the NamingService.
    pub fn with_naming_service(
        naming_service: Arc<dyn batata_api::naming::NamingServiceProvider>,
    ) -> Self {
        let handler: Arc<dyn HealthCheckResultHandler> = Arc::new(
            super::result_handler::CoreResultHandler::new(naming_service),
        );
        Self::new(handler)
    }

    /// Register a new health check. Returns the check key.
    ///
    /// The key is [`InstanceCheckConfig::registry_key`] — node-qualified for
    /// facades that own a node concept, so two nodes registering the same
    /// check id (e.g. Consul's `serfHealth`) get independent entries.
    pub fn register_check(&self, config: InstanceCheckConfig) -> String {
        let check_key = config.registry_key();
        let instance_key = build_instance_key(
            &config.namespace,
            &config.group_name,
            &config.service_name,
            &config.ip,
            config.port,
            &config.cluster_name,
        );
        let service_key =
            build_check_service_key(&config.namespace, &config.group_name, &config.service_name);

        // Initialize status
        let status = InstanceCheckStatus::new(config.initial_status.clone());
        self.statuses.insert(check_key.clone(), status);

        // Update instance_checks index
        self.instance_checks
            .entry(instance_key.clone())
            .or_default()
            .push(check_key.clone());

        // Update service_instances index
        self.service_instances
            .entry(service_key)
            .or_default()
            .insert(instance_key);

        // Store config
        self.configs.insert(check_key.clone(), config);

        info!("Registered health check: {}", check_key);
        check_key
    }

    /// Upsert a check configuration without resetting its runtime status.
    ///
    /// Used where the same config can already be present — the Raft apply
    /// path (leader replays its own entry) and restart recovery. Unlike
    /// `register_check` this never overwrites a committed status with
    /// `initial_status`, never duplicates the key in `instance_checks`, and
    /// never schedules a probe: only the node that owns a check executes it,
    /// so a replica must not start probing the same target on its own.
    pub fn restore_check(&self, config: InstanceCheckConfig) -> String {
        let check_key = config.registry_key();
        let instance_key = build_instance_key(
            &config.namespace,
            &config.group_name,
            &config.service_name,
            &config.ip,
            config.port,
            &config.cluster_name,
        );
        let service_key =
            build_check_service_key(&config.namespace, &config.group_name, &config.service_name);

        self.statuses
            .entry(check_key.clone())
            .or_insert_with(|| InstanceCheckStatus::new(config.initial_status.clone()));

        {
            let mut keys = self
                .instance_checks
                .entry(instance_key.clone())
                .or_default();
            if !keys.contains(&check_key) {
                keys.push(check_key.clone());
            }
        }

        self.service_instances
            .entry(service_key)
            .or_default()
            .insert(instance_key);

        self.configs.insert(check_key.clone(), config);
        check_key
    }

    /// Deregister a health check by check_key
    pub fn deregister_check(&self, check_key: &str) {
        if let Some((_, config)) = self.configs.remove(check_key) {
            self.statuses.remove(check_key);

            // Remove from instance_checks index
            let instance_key = build_instance_key(
                &config.namespace,
                &config.group_name,
                &config.service_name,
                &config.ip,
                config.port,
                &config.cluster_name,
            );
            if let Some(mut checks) = self.instance_checks.get_mut(&instance_key) {
                checks.retain(|k| k != check_key);
                if checks.is_empty() {
                    drop(checks);
                    self.instance_checks.remove(&instance_key);
                    // Also clean up service_instances index
                    let service_key = build_check_service_key(
                        &config.namespace,
                        &config.group_name,
                        &config.service_name,
                    );
                    if let Some(mut instances) = self.service_instances.get_mut(&service_key) {
                        instances.remove(&instance_key);
                        if instances.is_empty() {
                            drop(instances);
                            self.service_instances.remove(&service_key);
                        }
                    }
                }
            }

            debug!("Deregistered health check: {}", check_key);
        }
    }

    /// Deregister all checks for a given instance
    pub fn deregister_all_instance_checks(&self, instance_key: &str) {
        if let Some((_, check_keys)) = self.instance_checks.remove(instance_key) {
            for check_key in &check_keys {
                if let Some((_, _config)) = self.configs.remove(check_key) {
                    self.statuses.remove(check_key);
                }
            }

            // Clean up service_instances index - find the service key from any removed config
            // We need to iterate check_keys since configs are already removed
            // Use the instance_key format: namespace#group#service#ip#port#cluster
            let parts: Vec<&str> = instance_key.splitn(6, '#').collect();
            if parts.len() >= 3 {
                let service_key = format!("{}#{}#{}", parts[0], parts[1], parts[2]);
                if let Some(mut instances) = self.service_instances.get_mut(&service_key) {
                    instances.remove(instance_key);
                    if instances.is_empty() {
                        drop(instances);
                        self.service_instances.remove(&service_key);
                    }
                }
            }

            debug!(
                "Deregistered {} checks for instance: {}",
                check_keys.len(),
                instance_key
            );
        }
    }

    /// Update check result from an active check execution.
    /// Handles threshold counting and aggregation + sync.
    ///
    /// In cluster mode (replicator installed) this routes the update
    /// through Raft instead of mutating local state — the Raft apply path
    /// will call back into [`Self::apply_status_local`] on every node so
    /// the in-memory registries on leader and followers stay in lock-step.
    /// Async because the cluster path awaits a Raft write (forwarded to
    /// leader if necessary, blocked on local apply).
    pub async fn update_check_result(
        &self,
        check_key: &str,
        success: bool,
        output: String,
        response_time_ms: u64,
    ) {
        self.probes_recorded.fetch_add(1, Ordering::Relaxed);
        let desired = if success {
            CheckStatus::Passing
        } else {
            CheckStatus::Critical
        };

        // Edge-triggered replication. The probe runs on every interval, but
        // the status only flips occasionally — replicating an unchanged status
        // would append a Raft entry per probe per node for an outcome nobody
        // can observe. Nacos avoids the same waste by only writing once the
        // check actually flips (its `checkTimes` threshold).
        let unchanged = self
            .statuses
            .get(check_key)
            .is_some_and(|s| s.status == desired);

        if unchanged {
            self.deduped_writes.fetch_add(1, Ordering::Relaxed);
            self.refresh_probe_metadata(check_key, output, response_time_ms);
            return;
        }

        self.raft_writes.fetch_add(1, Ordering::Relaxed);
        if let Some(replicator) = self.replicator.get()
            && replicator
                .replicate_status(check_key, success, &output, response_time_ms)
                .await
        {
            return;
        }
        self.apply_status_local(check_key, success, output, response_time_ms);
    }

    /// Refresh the bookkeeping fields of a check whose status did not change.
    ///
    /// Deliberately bypasses [`Self::apply_status_local`]: that path
    /// re-aggregates and notifies the result handler, which would wake
    /// blocking queries even though the health state is identical.
    fn refresh_probe_metadata(&self, check_key: &str, output: String, response_time_ms: u64) {
        if let Some(mut status) = self.statuses.get_mut(check_key) {
            status.last_updated = current_timestamp_ms();
            status.last_response_time_ms = response_time_ms;
            status.output = output;
        }
    }

    /// Update a check result with an explicit tri-state status (passing/warning/critical).
    ///
    /// Used by Consul-compatible Script and Docker checks where the exit code
    /// maps to three states: 0 → passing, 1 → warning, other → critical.
    /// For checks that only need binary pass/fail, use [`Self::update_check_result`].
    pub async fn update_check_result_with_status(
        &self,
        check_key: &str,
        status: CheckStatus,
        output: String,
        response_time_ms: u64,
    ) {
        // In cluster mode the replicator forwards the raw status string via
        // replicate_ttl for full fidelity. Otherwise apply locally.
        //
        // Same edge-trigger guard as [`Self::update_check_result`]: a Script /
        // Docker check is executed every interval, and re-replicating an
        // identical status only adds Raft traffic.
        self.probes_recorded.fetch_add(1, Ordering::Relaxed);
        let unchanged = self
            .statuses
            .get(check_key)
            .is_some_and(|s| s.status == status);

        if unchanged {
            self.deduped_writes.fetch_add(1, Ordering::Relaxed);
            self.refresh_probe_metadata(check_key, output, response_time_ms);
            return;
        }

        self.raft_writes.fetch_add(1, Ordering::Relaxed);
        if let Some(replicator) = self.replicator.get()
            && replicator
                .replicate_ttl(check_key, status.as_str(), Some(output.as_str()))
                .await
        {
            return;
        }
        self.apply_status_local_with_status(check_key, status, output, response_time_ms);
    }

    /// Local-only apply with explicit tri-state status.
    ///
    /// Unlike [`Self::apply_status_local`] which derives status from a boolean
    /// success flag, this method sets the status directly. Used for
    /// Consul-compatible Script/Docker checks that produce warning state.
    pub fn apply_status_local_with_status(
        &self,
        check_key: &str,
        status: CheckStatus,
        output: String,
        response_time_ms: u64,
    ) {
        let config = match self.configs.get(check_key) {
            Some(c) => c.clone(),
            None => return,
        };

        if let Some(mut s) = self.statuses.get_mut(check_key) {
            let now = current_timestamp_ms();
            s.last_updated = now;
            s.last_response_time_ms = response_time_ms;
            s.output = output;

            match status {
                CheckStatus::Passing => {
                    s.consecutive_successes += 1;
                    s.consecutive_failures = 0;
                    s.status = CheckStatus::Passing;
                    s.critical_since = None;
                }
                CheckStatus::Warning => {
                    s.status = CheckStatus::Warning;
                }
                CheckStatus::Critical => {
                    s.consecutive_failures += 1;
                    s.consecutive_successes = 0;
                    if s.status != CheckStatus::Critical {
                        s.status = CheckStatus::Critical;
                        s.critical_since = Some(now);
                        self.result_handler.on_check_critical(check_key);
                    }
                }
            }
        }

        self.aggregate_and_sync(&config);
    }

    /// Local-only apply path. Called either directly from
    /// [`Self::update_check_result`] (standalone mode) or from the Raft
    /// state-machine `HealthCheckApplyHook` after a status update has
    /// been replicated through consensus (cluster mode).
    pub fn apply_status_local(
        &self,
        check_key: &str,
        success: bool,
        output: String,
        response_time_ms: u64,
    ) {
        let config = match self.configs.get(check_key) {
            Some(c) => c.clone(),
            None => return,
        };

        if let Some(mut status) = self.statuses.get_mut(check_key) {
            let now = current_timestamp_ms();
            status.last_updated = now;
            status.last_response_time_ms = response_time_ms;
            status.output = output;

            if success {
                status.consecutive_successes += 1;
                status.consecutive_failures = 0;

                // Apply threshold: only transition to Passing after enough successes
                if status.consecutive_successes > config.success_before_passing
                    && (status.status == CheckStatus::Critical
                        || status.status == CheckStatus::Warning)
                {
                    status.status = CheckStatus::Passing;
                    status.critical_since = None;
                    debug!(
                        "Check {} transitioned to Passing after {} successes",
                        check_key, status.consecutive_successes
                    );
                }
            } else {
                status.consecutive_failures += 1;
                status.consecutive_successes = 0;

                // Apply threshold: only transition to Critical after enough failures
                if status.consecutive_failures > config.failures_before_critical
                    && status.status != CheckStatus::Critical
                {
                    status.status = CheckStatus::Critical;
                    status.critical_since = Some(now);
                    debug!(
                        "Check {} transitioned to Critical after {} failures",
                        check_key, status.consecutive_failures
                    );
                    // Notify handler of individual check failure (e.g., Consul session invalidation)
                    self.result_handler.on_check_critical(check_key);
                }
            }
        }

        // Aggregate and sync to NamingService
        self.aggregate_and_sync(&config);
    }

    /// Update check status from a TTL update (manual pass/warn/fail).
    /// No thresholds — immediate status change.
    ///
    /// In cluster mode (replicator installed) this routes the update
    /// through Raft, same as [`Self::update_check_result`]. Async for the
    /// same reason — the cluster path awaits a forwarded Raft write.
    ///
    /// Note the deliberate absence of the unchanged-status guard that
    /// [`Self::update_check_result`] has: a TTL renewal carrying the same
    /// status still has to refresh `last_updated`, because `TtlMonitor`
    /// decides expiry from that timestamp alone. De-duplicating here would
    /// make every other node see the check as expired.
    pub async fn ttl_update(&self, check_key: &str, status: CheckStatus, output: Option<String>) {
        self.raft_writes.fetch_add(1, Ordering::Relaxed);
        if let Some(replicator) = self.replicator.get()
            && replicator
                .replicate_ttl(check_key, status.as_str(), output.as_deref())
                .await
        {
            return;
        }
        self.apply_ttl_local(check_key, status, output);
    }

    /// Local-only TTL apply. See [`Self::apply_status_local`] for the full
    /// dual-path rationale.
    pub fn apply_ttl_local(&self, check_key: &str, status: CheckStatus, output: Option<String>) {
        let config = match self.configs.get(check_key) {
            Some(c) => c.clone(),
            None => {
                warn!("TTL update for unknown check: {}", check_key);
                return;
            }
        };

        if let Some(mut check_status) = self.statuses.get_mut(check_key) {
            let now = current_timestamp_ms();
            check_status.last_updated = now;
            if let Some(output) = output {
                check_status.output = output;
            }

            let was_critical = check_status.status == CheckStatus::Critical;
            check_status.status = status.clone();

            match status {
                CheckStatus::Critical => {
                    check_status.consecutive_failures += 1;
                    check_status.consecutive_successes = 0;
                    if !was_critical {
                        check_status.critical_since = Some(now);
                        // Notify handler of individual check failure
                        self.result_handler.on_check_critical(check_key);
                    }
                }
                CheckStatus::Passing => {
                    check_status.consecutive_successes += 1;
                    check_status.consecutive_failures = 0;
                    check_status.critical_since = None;
                }
                CheckStatus::Warning => {
                    check_status.consecutive_successes += 1;
                    check_status.consecutive_failures = 0;
                    check_status.critical_since = None;
                }
            }
        }

        // Aggregate and sync to NamingService
        self.aggregate_and_sync(&config);
    }

    /// Get all checks for a given instance
    pub fn get_instance_checks(
        &self,
        instance_key: &str,
    ) -> Vec<(InstanceCheckConfig, InstanceCheckStatus)> {
        let check_keys = match self.instance_checks.get(instance_key) {
            Some(keys) => keys.clone(),
            None => return Vec::new(),
        };

        let mut result = Vec::new();
        for key in &check_keys {
            if let Some(config) = self.configs.get(key)
                && let Some(status) = self.statuses.get(key)
            {
                result.push((config.clone(), status.clone()));
            }
        }
        result
    }

    /// Get all registered checks
    pub fn get_all_checks(&self) -> Vec<(InstanceCheckConfig, InstanceCheckStatus)> {
        // Collect keys first to release configs lock before accessing statuses.
        // This prevents holding locks on two DashMaps simultaneously.
        let keys: Vec<String> = self.configs.iter().map(|e| e.key().clone()).collect();
        // --- configs lock released ---

        let mut result = Vec::new();
        for key in &keys {
            if let Some(config) = self.configs.get(key)
                && let Some(status) = self.statuses.get(key)
            {
                result.push((config.clone(), status.clone()));
            }
        }
        result
    }

    /// Get node-level checks (checks without a service association, e.g.
    /// Consul's `serfHealth`).
    ///
    /// Unlike [`Self::get_all_checks`], which clones every check config and
    /// status in the registry, this scans configs for node-level entries and
    /// only clones those. Health queries attach node checks to every returned
    /// instance, so at tens of thousands of service checks, cloning the full
    /// registry on each query dominates latency.
    pub fn get_node_checks(&self) -> Vec<(InstanceCheckConfig, InstanceCheckStatus)> {
        let keys: Vec<String> = self
            .configs
            .iter()
            .filter(|e| e.value().service_name.is_empty())
            .map(|e| e.key().clone())
            .collect();
        // --- configs lock released ---
        let mut result = Vec::new();
        for key in &keys {
            if let Some(config) = self.configs.get(key)
                && let Some(status) = self.statuses.get(key)
            {
                result.push((config.clone(), status.clone()));
            }
        }
        result
    }

    /// Get checks filtered by status
    pub fn get_checks_by_status(
        &self,
        status: &CheckStatus,
    ) -> Vec<(InstanceCheckConfig, InstanceCheckStatus)> {
        // Collect matching keys first to release statuses lock before accessing configs.
        // This prevents holding locks on two DashMaps simultaneously and avoids
        // reverse lock ordering (statuses→configs) vs get_all_checks (configs→statuses).
        let matching_keys: Vec<(String, InstanceCheckStatus)> = self
            .statuses
            .iter()
            .filter(|e| &e.value().status == status)
            .map(|e| (e.key().clone(), e.value().clone()))
            .collect();
        // --- statuses lock released ---

        let mut result = Vec::new();
        for (key, check_status) in matching_keys {
            if let Some(config) = self.configs.get(&key) {
                result.push((config.clone(), check_status));
            }
        }
        result
    }

    /// Visit every (config, status) pair without deep-cloning the maps.
    ///
    /// Monitor sweeps used to call `get_all_checks()`, which cloned every
    /// config and status into a `Vec` on each tick. This visits the pairs in
    /// place with borrowed references, so the caller only clones the small
    /// amount of data it actually acts on. The closure must NOT mutate the
    /// registry (a DashMap shard read guard is held for the visit); defer any
    /// mutation until after this call returns.
    pub fn for_each_check<F>(&self, mut f: F)
    where
        F: FnMut(&InstanceCheckConfig, &InstanceCheckStatus),
    {
        for config in self.configs.iter() {
            if let Some(status) = self.statuses.get(config.key()) {
                f(config.value(), status.value());
            }
        }
    }

    /// Like [`Self::for_each_check`] but only visits checks whose status equals
    /// `status`. Used by the deregister monitor: only `Critical` checks are
    /// relevant, so non-matching checks are never even handed to the closure.
    pub fn for_each_check_with_status<F>(&self, status: &CheckStatus, mut f: F)
    where
        F: FnMut(&InstanceCheckConfig, &InstanceCheckStatus),
    {
        for config in self.configs.iter() {
            if let Some(s) = self.statuses.get(config.key())
                && &s.value().status == status
            {
                f(config.value(), s.value());
            }
        }
    }

    /// Get a single check (config + status) by check_key
    pub fn get_check(&self, check_key: &str) -> Option<(InstanceCheckConfig, InstanceCheckStatus)> {
        let config = self.configs.get(check_key)?.clone();
        let status = self.statuses.get(check_key)?.clone();
        Some((config, status))
    }

    /// Get a single check config by check_key
    pub fn get_check_config(&self, check_key: &str) -> Option<InstanceCheckConfig> {
        self.configs.get(check_key).map(|c| c.clone())
    }

    /// Get a single check status by check_key
    pub fn get_check_status(&self, check_key: &str) -> Option<InstanceCheckStatus> {
        self.statuses.get(check_key).map(|s| s.clone())
    }

    /// Check if a check_key exists in the registry
    pub fn has_check(&self, check_key: &str) -> bool {
        self.configs.contains_key(check_key)
    }

    /// Get the number of registered checks
    pub fn check_count(&self) -> usize {
        self.configs.len()
    }

    /// Get count of active (HTTP/TCP/gRPC) checks (check_monitors in Consul stats)
    pub fn active_check_count(&self) -> usize {
        self.configs
            .iter()
            .filter(|e| e.value().check_type.is_active())
            .count()
    }

    /// Get count of TTL checks
    pub fn ttl_check_count(&self) -> usize {
        self.configs
            .iter()
            .filter(|e| matches!(e.value().check_type, super::CheckType::Ttl))
            .count()
    }

    /// Get all check keys for a given instance
    pub fn get_check_keys_for_instance(&self, instance_key: &str) -> Vec<String> {
        self.instance_checks
            .get(instance_key)
            .map(|keys| keys.clone())
            .unwrap_or_default()
    }

    /// Get the result handler reference
    pub fn result_handler(&self) -> &Arc<dyn HealthCheckResultHandler> {
        &self.result_handler
    }

    // --- Internal methods ---

    /// Aggregate all checks for an instance and sync to NamingService
    fn aggregate_and_sync(&self, config: &InstanceCheckConfig) {
        let instance_key = build_instance_key(
            &config.namespace,
            &config.group_name,
            &config.service_name,
            &config.ip,
            config.port,
            &config.cluster_name,
        );

        let healthy = self.aggregate_instance_health(&instance_key);

        // Sync via result handler
        self.result_handler.on_health_changed(
            &config.namespace,
            &config.group_name,
            &config.service_name,
            &config.ip,
            config.port,
            &config.cluster_name,
            healthy,
        );

        {
            debug!(
                "Synced instance health: {}:{}@{}/{}/{} healthy={}",
                config.ip,
                config.port,
                config.namespace,
                config.group_name,
                config.service_name,
                healthy,
            );
        }
    }

    /// Aggregate instance health: healthy = !any_check_critical
    fn aggregate_instance_health(&self, instance_key: &str) -> bool {
        let check_keys = match self.instance_checks.get(instance_key) {
            Some(keys) => keys.clone(),
            None => return true, // No checks = default healthy
        };

        if check_keys.is_empty() {
            return true; // No checks = default healthy
        }

        for key in &check_keys {
            if let Some(status) = self.statuses.get(key)
                && status.status == CheckStatus::Critical
            {
                return false;
            }
        }

        true
    }

    // ============================================================================
    // Snapshot / Restore for persistence
    // ============================================================================

    /// Snapshot all check configs for persistence. Returns serializable data.
    ///
    /// Only configs are snapshotted — runtime status is transient and will be
    /// re-established by active check execution after restore.
    pub fn snapshot_configs(&self) -> Vec<InstanceCheckConfig> {
        self.configs.iter().map(|e| e.value().clone()).collect()
    }

    /// Restore check configs from persisted data.
    ///
    /// Registers each config into the registry with its initial status.
    /// Active checks should be scheduled after restore by the caller.
    pub fn restore_configs(&self, configs: Vec<InstanceCheckConfig>) {
        let count = configs.len();
        for config in configs {
            self.register_check(config);
        }
        info!("Restored {} health check configs from snapshot", count);
    }
}

fn current_timestamp_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_naming_service() -> Arc<crate::service::NamingService> {
        Arc::new(crate::service::NamingService::new())
    }

    /// Replicator that records every call and reports "I took ownership"
    /// (returns `true`), simulating the cluster path where the leader
    /// proposes the Raft entry and followers drop the local apply.
    struct CapturingReplicator {
        calls: std::sync::Mutex<Vec<(String, bool, String)>>,
    }
    #[async_trait::async_trait]
    impl HealthStatusReplicator for CapturingReplicator {
        async fn replicate_status(
            &self,
            check_key: &str,
            success: bool,
            output: &str,
            _ms: u64,
        ) -> bool {
            self.calls
                .lock()
                .unwrap()
                .push((check_key.to_string(), success, output.to_string()));
            true
        }
        async fn replicate_ttl(
            &self,
            check_key: &str,
            status: &str,
            _output: Option<&str>,
        ) -> bool {
            self.calls.lock().unwrap().push((
                check_key.to_string(),
                status == "passing",
                status.to_string(),
            ));
            true
        }
    }

    #[tokio::test]
    async fn replicator_owns_apply_in_cluster_mode() {
        let registry = Arc::new(InstanceCheckRegistry::with_naming_service(
            test_naming_service(),
        ));
        registry.register_check(make_config("rcl-1", CheckType::Tcp, CheckStatus::Passing));

        let rep = Arc::new(CapturingReplicator {
            calls: std::sync::Mutex::new(Vec::new()),
        });
        registry.set_replicator(rep.clone());

        // Initial status: Passing. Failure should NOT mutate locally because
        // replicator returned true (cluster path: Raft will eventually call
        // apply_status_local on every node, including this one).
        registry
            .update_check_result("rcl-1", false, "down".into(), 50)
            .await;

        let (_cfg, status) = registry.get_check("rcl-1").unwrap();
        assert_eq!(
            status.status,
            CheckStatus::Passing,
            "local state must not change when replicator owns apply"
        );
        let calls = rep.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "rcl-1");
        assert!(!calls[0].1);
    }

    #[tokio::test]
    async fn unchanged_probe_result_is_not_replicated() {
        let registry = Arc::new(InstanceCheckRegistry::with_naming_service(
            test_naming_service(),
        ));
        registry.register_check(make_config("edge-1", CheckType::Tcp, CheckStatus::Passing));

        let rep = Arc::new(CapturingReplicator {
            calls: std::sync::Mutex::new(Vec::new()),
        });
        registry.set_replicator(rep.clone());

        // Three passing probes against an already-passing check: nothing
        // flipped, so none of them may reach Raft.
        for _ in 0..3 {
            registry
                .update_check_result("edge-1", true, "ok".into(), 10)
                .await;
        }
        assert!(
            rep.calls.lock().unwrap().is_empty(),
            "an unchanged status must not be replicated"
        );

        // The first failing probe flips the status → exactly one Raft write.
        registry
            .update_check_result("edge-1", false, "down".into(), 20)
            .await;
        assert_eq!(rep.calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn unchanged_tri_state_result_is_not_replicated() {
        let registry = Arc::new(InstanceCheckRegistry::with_naming_service(
            test_naming_service(),
        ));
        registry.register_check(make_config(
            "edge-2",
            CheckType::Script,
            CheckStatus::Warning,
        ));

        let rep = Arc::new(CapturingReplicator {
            calls: std::sync::Mutex::new(Vec::new()),
        });
        registry.set_replicator(rep.clone());

        // Same warning as the current status → no Raft write.
        registry
            .update_check_result_with_status("edge-2", CheckStatus::Warning, "still warn".into(), 5)
            .await;
        assert!(rep.calls.lock().unwrap().is_empty());

        // Transition to critical → one Raft write.
        registry
            .update_check_result_with_status("edge-2", CheckStatus::Critical, "boom".into(), 5)
            .await;
        assert_eq!(rep.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn replicator_apply_local_works_after_routing() {
        // Verify the local apply path that the Raft state machine will call
        // via HealthCheckApplyHook actually mutates state — this is what
        // converges leader and followers.
        let registry = Arc::new(InstanceCheckRegistry::with_naming_service(
            test_naming_service(),
        ));
        registry.register_check(make_config("rcl-2", CheckType::Tcp, CheckStatus::Passing));

        registry.apply_status_local("rcl-2", false, "down".into(), 50);
        let (_cfg, status) = registry.get_check("rcl-2").unwrap();
        assert_eq!(status.status, CheckStatus::Critical);
        assert_eq!(status.output, "down");
    }

    #[tokio::test]
    async fn no_replicator_falls_through_to_local() {
        // Standalone case: no replicator → update_check_result must apply
        // locally (preserves existing single-node behavior).
        let registry = Arc::new(InstanceCheckRegistry::with_naming_service(
            test_naming_service(),
        ));
        registry.register_check(make_config("rcl-3", CheckType::Tcp, CheckStatus::Passing));

        registry
            .update_check_result("rcl-3", false, "down".into(), 50)
            .await;
        let (_cfg, status) = registry.get_check("rcl-3").unwrap();
        assert_eq!(status.status, CheckStatus::Critical);
    }

    #[test]
    fn qualify_and_split_check_key_roundtrip() {
        assert_eq!(qualify_check_key("", "serfHealth"), "serfHealth");
        assert_eq!(qualify_check_key("c1", "serfHealth"), "c1#serfHealth");

        assert_eq!(split_check_key("serfHealth"), (None, "serfHealth"));
        assert_eq!(
            split_check_key("c1#serfHealth"),
            (Some("c1"), "serfHealth"),
            "split must be by the FIRST '#': check ids may contain one too"
        );
        assert_eq!(
            split_check_key("c1#service:a#b"),
            (Some("c1"), "service:a#b")
        );
    }

    #[tokio::test]
    async fn same_check_id_on_different_nodes_stays_independent() {
        // Every Consul agent registers a check called `serfHealth`. Without the
        // node qualifier these collapse into one entry and a status update from
        // either node overwrites the other (see #83).
        let registry = InstanceCheckRegistry::with_naming_service(test_naming_service());

        let mut c1 = make_config("serfHealth", CheckType::None, CheckStatus::Passing);
        c1.node = "c1".to_string();
        let mut c2 = make_config("serfHealth", CheckType::None, CheckStatus::Passing);
        c2.node = "c2".to_string();

        assert_eq!(registry.register_check(c1), "c1#serfHealth");
        assert_eq!(registry.register_check(c2), "c2#serfHealth");
        assert_eq!(registry.check_count(), 2, "both nodes keep their own entry");

        // `check_id` stays the user-facing identity.
        let (cfg, _) = registry.get_check("c1#serfHealth").unwrap();
        assert_eq!(cfg.check_id, "serfHealth");

        registry.apply_ttl_local(
            "c2#serfHealth",
            CheckStatus::Critical,
            Some("node c2 down".to_string()),
        );

        assert_eq!(
            registry.get_check_status("c1#serfHealth").unwrap().status,
            CheckStatus::Passing,
            "node c1's serfHealth must not be affected by node c2"
        );
        assert_eq!(
            registry.get_check_status("c2#serfHealth").unwrap().status,
            CheckStatus::Critical
        );
    }

    #[test]
    fn checks_without_a_node_keep_the_bare_check_id_as_key() {
        // Facades with no node concept (Nacos) must be unaffected.
        let registry = InstanceCheckRegistry::with_naming_service(test_naming_service());
        let config = make_config("nacos-check", CheckType::Tcp, CheckStatus::Passing);
        assert_eq!(config.registry_key(), "nacos-check");
        assert_eq!(registry.register_check(config), "nacos-check");
        assert!(registry.has_check("nacos-check"));
    }

    #[tokio::test]
    async fn restore_check_keeps_a_committed_status() {
        // Raft replays every node's own entry back through the apply hook, so
        // the upsert path must not reset a status that was already committed
        // — otherwise a probe result would be silently reverted to the
        // config's `initial_status` the moment registration is replayed.
        let registry = InstanceCheckRegistry::with_naming_service(test_naming_service());
        let mut cfg = make_config("svc:http-1", CheckType::Http, CheckStatus::Passing);
        cfg.node = "c1".to_string();
        registry.register_check(cfg.clone());
        registry.apply_ttl_local("c1#svc:http-1", CheckStatus::Critical, None);

        // The config still advertises Passing as its initial status.
        registry.restore_check(cfg);

        assert_eq!(
            registry.get_check_status("c1#svc:http-1").unwrap().status,
            CheckStatus::Critical,
            "a replayed registration must not revive a critical check"
        );
    }

    #[test]
    fn restore_check_is_idempotent_in_the_instance_index() {
        let registry = InstanceCheckRegistry::with_naming_service(test_naming_service());
        let mut cfg = make_config("svc:http-1", CheckType::Http, CheckStatus::Passing);
        cfg.node = "c1".to_string();
        registry.restore_check(cfg.clone());
        registry.restore_check(cfg);

        let instance_key = "public#DEFAULT_GROUP#test-service#127.0.0.1#8080#DEFAULT";
        assert_eq!(
            registry.get_instance_checks(instance_key).len(),
            1,
            "replaying a registration must not duplicate the index entry"
        );
        assert_eq!(registry.check_count(), 1);
    }

    fn make_config(
        check_id: &str,
        check_type: CheckType,
        initial_status: CheckStatus,
    ) -> InstanceCheckConfig {
        InstanceCheckConfig {
            check_id: check_id.to_string(),
            name: check_id.to_string(),
            check_type,
            namespace: "public".to_string(),
            group_name: "DEFAULT_GROUP".to_string(),
            service_name: "test-service".to_string(),
            ip: "127.0.0.1".to_string(),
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
            ttl: None,
            success_before_passing: 0,
            failures_before_critical: 0,
            deregister_critical_after: None,
            initial_status,
            notes: String::new(),
            service_tags: vec![],
            node: String::new(),
        }
    }

    #[test]
    fn test_register_and_deregister_check() {
        let ns = test_naming_service();
        let registry = InstanceCheckRegistry::with_naming_service(ns);

        let config = make_config("check-1", CheckType::Tcp, CheckStatus::Passing);
        let key = registry.register_check(config);
        assert_eq!(key, "check-1");
        assert_eq!(registry.check_count(), 1);

        registry.deregister_check("check-1");
        assert_eq!(registry.check_count(), 0);
    }

    #[test]
    fn test_instance_with_two_checks_one_critical() {
        let ns = test_naming_service();
        let registry = InstanceCheckRegistry::with_naming_service(ns);

        // Register two checks for the same instance
        let config1 = make_config("check-1", CheckType::Tcp, CheckStatus::Passing);
        let config2 = make_config("check-2", CheckType::Http, CheckStatus::Critical);
        registry.register_check(config1);
        registry.register_check(config2);

        // Instance should be unhealthy because one check is Critical
        let instance_key = build_instance_key(
            "public",
            "DEFAULT_GROUP",
            "test-service",
            "127.0.0.1",
            8080,
            "DEFAULT",
        );
        assert!(!registry.aggregate_instance_health(&instance_key));
    }

    #[test]
    fn test_instance_with_two_checks_passing_and_warning() {
        let ns = test_naming_service();
        let registry = InstanceCheckRegistry::with_naming_service(ns);

        // Register two checks for the same instance
        let config1 = make_config("check-1", CheckType::Tcp, CheckStatus::Passing);
        let mut config2 = make_config("check-2", CheckType::Http, CheckStatus::Passing);
        config2.initial_status = CheckStatus::Warning;
        registry.register_check(config1);
        registry.register_check(config2);

        // Instance should be healthy (passing + warning = healthy)
        let instance_key = build_instance_key(
            "public",
            "DEFAULT_GROUP",
            "test-service",
            "127.0.0.1",
            8080,
            "DEFAULT",
        );
        assert!(registry.aggregate_instance_health(&instance_key));
    }

    #[tokio::test]
    async fn test_update_check_result_immediate() {
        let ns = test_naming_service();
        let registry = InstanceCheckRegistry::with_naming_service(ns);

        let config = make_config("check-1", CheckType::Tcp, CheckStatus::Passing);
        registry.register_check(config);

        // Fail the check (threshold=0, immediate)
        registry
            .update_check_result("check-1", false, "Connection refused".to_string(), 50)
            .await;

        let status = registry.get_check_status("check-1").unwrap();
        assert_eq!(status.status, CheckStatus::Critical);
        assert_eq!(status.consecutive_failures, 1);
        assert!(status.critical_since.is_some());
    }

    #[tokio::test]
    async fn test_update_check_result_with_threshold() {
        let ns = test_naming_service();
        let registry = InstanceCheckRegistry::with_naming_service(ns);

        let mut config = make_config("check-1", CheckType::Tcp, CheckStatus::Passing);
        config.failures_before_critical = 3; // Need 4 failures (> 3)
        registry.register_check(config);

        // First 3 failures should not transition to Critical
        for i in 0..3 {
            registry
                .update_check_result("check-1", false, format!("fail {}", i), 50)
                .await;
            let status = registry.get_check_status("check-1").unwrap();
            assert_eq!(
                status.status,
                CheckStatus::Passing,
                "should still be passing after {} failures",
                i + 1
            );
        }

        // 4th failure should transition to Critical
        registry
            .update_check_result("check-1", false, "fail 3".to_string(), 50)
            .await;
        let status = registry.get_check_status("check-1").unwrap();
        assert_eq!(status.status, CheckStatus::Critical);
    }

    #[tokio::test]
    async fn test_ttl_update() {
        let ns = test_naming_service();
        let registry = InstanceCheckRegistry::with_naming_service(ns);

        let config = make_config("check-1", CheckType::Ttl, CheckStatus::Critical);
        registry.register_check(config);

        // TTL pass — immediate, no threshold
        registry
            .ttl_update("check-1", CheckStatus::Passing, Some("alive".to_string()))
            .await;

        let status = registry.get_check_status("check-1").unwrap();
        assert_eq!(status.status, CheckStatus::Passing);
        assert_eq!(status.output, "alive");
        assert!(status.critical_since.is_none());
    }

    #[test]
    fn test_deregister_all_instance_checks() {
        let ns = test_naming_service();
        let registry = InstanceCheckRegistry::with_naming_service(ns);

        let config1 = make_config("check-1", CheckType::Tcp, CheckStatus::Passing);
        let config2 = make_config("check-2", CheckType::Http, CheckStatus::Passing);
        registry.register_check(config1);
        registry.register_check(config2);
        assert_eq!(registry.check_count(), 2);

        let instance_key = build_instance_key(
            "public",
            "DEFAULT_GROUP",
            "test-service",
            "127.0.0.1",
            8080,
            "DEFAULT",
        );
        registry.deregister_all_instance_checks(&instance_key);
        assert_eq!(registry.check_count(), 0);
    }

    #[test]
    fn test_get_all_checks() {
        let ns = test_naming_service();
        let registry = InstanceCheckRegistry::with_naming_service(ns);

        let config1 = make_config("check-1", CheckType::Tcp, CheckStatus::Passing);
        let mut config2 = make_config("check-2", CheckType::Http, CheckStatus::Critical);
        config2.ip = "10.0.0.1".to_string(); // Different instance
        registry.register_check(config1);
        registry.register_check(config2);

        let all = registry.get_all_checks();
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn test_get_node_checks_excludes_service_checks() {
        let ns = test_naming_service();
        let registry = InstanceCheckRegistry::with_naming_service(ns);

        let mut node = make_config("serfHealth", CheckType::None, CheckStatus::Passing);
        node.node = "c1".to_string();
        node.service_name.clear();
        registry.register_check(node);
        // Node-level TTL check (e.g. /v1/agent/check/register without a ServiceID)
        // also has an empty service_name but a non-None check_type.
        let mut node_ttl = make_config("node-ttl-chk-1", CheckType::Ttl, CheckStatus::Passing);
        node_ttl.node = "c1".to_string();
        node_ttl.service_name.clear();
        registry.register_check(node_ttl);
        for i in 0..64 {
            let mut svc = make_config(
                &format!("service:svc-{i}"),
                CheckType::Ttl,
                CheckStatus::Passing,
            );
            svc.service_name = format!("svc-{i}");
            registry.register_check(svc);
        }

        let all = registry.get_all_checks();
        assert_eq!(all.len(), 66);
        let node_checks = registry.get_node_checks();
        assert_eq!(node_checks.len(), 2);
        assert!(
            node_checks
                .iter()
                .any(|(c, _)| c.check_id == "serfHealth" && c.node == "c1")
        );
        assert!(
            node_checks
                .iter()
                .any(|(c, _)| c.check_id == "node-ttl-chk-1")
        );
    }

    #[test]
    fn test_get_checks_by_status() {
        let ns = test_naming_service();
        let registry = InstanceCheckRegistry::with_naming_service(ns);

        let config1 = make_config("check-1", CheckType::Tcp, CheckStatus::Passing);
        let config2 = make_config("check-2", CheckType::Http, CheckStatus::Critical);
        registry.register_check(config1);
        registry.register_check(config2);

        let critical = registry.get_checks_by_status(&CheckStatus::Critical);
        assert_eq!(critical.len(), 1);
        assert_eq!(critical[0].0.check_id, "check-2");
    }

    #[test]
    fn test_check_status_healthy_mapping() {
        assert!(CheckStatus::Passing.is_healthy());
        assert!(CheckStatus::Warning.is_healthy());
        assert!(!CheckStatus::Critical.is_healthy());
    }

    #[test]
    fn test_check_type_active() {
        assert!(CheckType::Tcp.is_active());
        assert!(CheckType::Http.is_active());
        assert!(CheckType::Grpc.is_active());
        assert!(!CheckType::Ttl.is_active());
        assert!(!CheckType::None.is_active());
    }

    #[test]
    fn test_no_checks_default_healthy() {
        let ns = test_naming_service();
        let registry = InstanceCheckRegistry::with_naming_service(ns);

        // An instance with no checks should be considered healthy
        assert!(registry.aggregate_instance_health("nonexistent#instance"));
    }

    // ============== Concurrent Stress Tests ==============

    fn make_stress_config(check_id: &str, service_name: &str, ip: &str) -> InstanceCheckConfig {
        InstanceCheckConfig {
            check_id: check_id.to_string(),
            name: check_id.to_string(),
            check_type: CheckType::Ttl,
            namespace: "public".to_string(),
            group_name: "DEFAULT_GROUP".to_string(),
            service_name: service_name.to_string(),
            ip: ip.to_string(),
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
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_concurrent_register_and_get_all_checks() {
        let ns = test_naming_service();
        let registry = Arc::new(InstanceCheckRegistry::with_naming_service(ns));
        let barrier = Arc::new(tokio::sync::Barrier::new(4));

        let mut handles = Vec::new();

        // 2 writers: register checks
        for i in 0..2 {
            let registry = registry.clone();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                for j in 0..30 {
                    let config = make_stress_config(
                        &format!("check-{}-{}", i, j),
                        &format!("svc-{}", i),
                        &format!("10.0.{}.{}", i, j),
                    );
                    registry.register_check(config);
                    tokio::task::yield_now().await;
                }
            }));
        }

        // 2 readers: get all checks
        for _ in 0..2 {
            let registry = registry.clone();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                for _ in 0..30 {
                    let _ = registry.get_all_checks();
                    tokio::task::yield_now().await;
                }
            }));
        }

        let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            for h in handles {
                h.await.unwrap();
            }
        })
        .await;

        assert!(
            result.is_ok(),
            "Deadlock detected: concurrent register + get_all_checks timed out"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_concurrent_update_status_and_get_by_status() {
        let ns = test_naming_service();
        let registry = Arc::new(InstanceCheckRegistry::with_naming_service(ns));

        // Pre-register checks
        for i in 0..20 {
            let config = make_stress_config(
                &format!("upd-check-{}", i),
                "upd-svc",
                &format!("10.1.0.{}", i),
            );
            registry.register_check(config);
        }

        let barrier = Arc::new(tokio::sync::Barrier::new(4));
        let mut handles = Vec::new();

        // 2 writers: update statuses
        for t in 0..2 {
            let registry = registry.clone();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                for round in 0..20 {
                    let idx = (t * 10 + round) % 20;
                    let success = round % 2 != 0;
                    registry
                        .update_check_result(
                            &format!("upd-check-{}", idx),
                            success,
                            format!("round-{}", round),
                            1,
                        )
                        .await;
                    tokio::task::yield_now().await;
                }
            }));
        }

        // 2 readers: get by status
        for _ in 0..2 {
            let registry = registry.clone();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                for _ in 0..20 {
                    let _ = registry.get_checks_by_status(&CheckStatus::Passing);
                    let _ = registry.get_checks_by_status(&CheckStatus::Critical);
                    tokio::task::yield_now().await;
                }
            }));
        }

        let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            for h in handles {
                h.await.unwrap();
            }
        })
        .await;

        assert!(
            result.is_ok(),
            "Deadlock detected: concurrent update_status + get_by_status timed out"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn test_concurrent_register_deregister_and_queries() {
        let ns = test_naming_service();
        let registry = Arc::new(InstanceCheckRegistry::with_naming_service(ns));

        // Pre-register checks
        for i in 0..20 {
            let config = make_stress_config(
                &format!("cd-check-{}", i),
                "cd-svc",
                &format!("10.2.0.{}", i),
            );
            registry.register_check(config);
        }

        let barrier = Arc::new(tokio::sync::Barrier::new(6));
        let mut handles = Vec::new();

        // 2 deregister threads
        for t in 0..2 {
            let registry = registry.clone();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                for j in 0..10 {
                    let idx = t * 10 + j;
                    registry.deregister_check(&format!("cd-check-{}", idx));
                    tokio::task::yield_now().await;
                }
            }));
        }

        // 2 reader threads: get all checks + get by status
        for _ in 0..2 {
            let registry = registry.clone();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                for _ in 0..20 {
                    let _ = registry.get_all_checks();
                    let _ = registry.get_checks_by_status(&CheckStatus::Passing);
                    tokio::task::yield_now().await;
                }
            }));
        }

        // 2 aggregate health queries
        for _ in 0..2 {
            let registry = registry.clone();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                for i in 0..20 {
                    let instance_key = build_instance_key(
                        "public",
                        "DEFAULT_GROUP",
                        "cd-svc",
                        &format!("10.2.0.{}", i),
                        8080,
                        "DEFAULT",
                    );
                    let _ = registry.aggregate_instance_health(&instance_key);
                    tokio::task::yield_now().await;
                }
            }));
        }

        let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            for h in handles {
                h.await.unwrap();
            }
        })
        .await;

        assert!(
            result.is_ok(),
            "Deadlock detected: concurrent register + deregister + queries timed out"
        );
    }

    #[test]
    fn test_snapshot_configs_returns_all_checks() {
        let ns = test_naming_service();
        let registry = InstanceCheckRegistry::with_naming_service(ns);

        registry.register_check(make_config(
            "snap-1",
            CheckType::Http,
            CheckStatus::Critical,
        ));
        registry.register_check(make_config("snap-2", CheckType::Tcp, CheckStatus::Passing));
        registry.register_check(make_config("snap-3", CheckType::Ttl, CheckStatus::Warning));

        let snapshot = registry.snapshot_configs();
        assert_eq!(snapshot.len(), 3, "Should snapshot all 3 check configs");

        let ids: Vec<&str> = snapshot.iter().map(|c| c.check_id.as_str()).collect();
        assert!(ids.contains(&"snap-1"));
        assert!(ids.contains(&"snap-2"));
        assert!(ids.contains(&"snap-3"));
    }

    #[test]
    fn test_restore_configs_repopulates_registry() {
        let ns = test_naming_service();
        let registry = InstanceCheckRegistry::with_naming_service(ns.clone());

        // Register and snapshot
        registry.register_check(make_config(
            "restore-1",
            CheckType::Http,
            CheckStatus::Critical,
        ));
        registry.register_check(make_config(
            "restore-2",
            CheckType::Tcp,
            CheckStatus::Passing,
        ));
        let snapshot = registry.snapshot_configs();

        // Create a fresh registry and restore
        let registry2 = InstanceCheckRegistry::with_naming_service(ns);
        assert_eq!(registry2.check_count(), 0);

        registry2.restore_configs(snapshot);
        assert_eq!(registry2.check_count(), 2, "Should have restored 2 checks");

        // Verify individual checks
        let c1 = registry2.get_check_config("restore-1");
        assert!(c1.is_some(), "restore-1 should exist after restore");
        assert_eq!(c1.unwrap().check_type, CheckType::Http);

        let c2 = registry2.get_check_config("restore-2");
        assert!(c2.is_some(), "restore-2 should exist after restore");
        assert_eq!(c2.unwrap().check_type, CheckType::Tcp);
    }

    #[test]
    fn test_snapshot_configs_serializable() {
        let ns = test_naming_service();
        let registry = InstanceCheckRegistry::with_naming_service(ns);

        let mut config = make_config("serial-1", CheckType::Http, CheckStatus::Critical);
        config.http_url = Some("http://localhost:8080/health".into());
        config.deregister_critical_after = Some(Duration::from_secs(90));
        registry.register_check(config);

        let snapshot = registry.snapshot_configs();

        // Verify JSON serialization roundtrip
        let json = serde_json::to_string(&snapshot).expect("Should serialize");
        let deserialized: Vec<InstanceCheckConfig> =
            serde_json::from_str(&json).expect("Should deserialize");
        assert_eq!(deserialized.len(), 1);
        assert_eq!(deserialized[0].check_id, "serial-1");
        assert_eq!(
            deserialized[0].http_url,
            Some("http://localhost:8080/health".into())
        );
        assert_eq!(
            deserialized[0].deregister_critical_after,
            Some(Duration::from_secs(90))
        );
    }

    #[test]
    fn test_for_each_check_visits_all_pairs() {
        let registry = InstanceCheckRegistry::with_naming_service(test_naming_service());
        registry.register_check(make_config("c1", CheckType::Ttl, CheckStatus::Passing));
        registry.register_check(make_config("c2", CheckType::Tcp, CheckStatus::Warning));
        registry.register_check(make_config("c3", CheckType::Http, CheckStatus::Critical));

        let mut seen = std::collections::HashSet::new();
        let mut pairs = 0usize;
        registry.for_each_check(|config, status| {
            // Borrowed values (no deep clone of the whole map): the live status
            // still matches the config's seeded initial status.
            assert_eq!(status.status, config.initial_status);
            seen.insert(config.check_id.clone());
            pairs += 1;
        });
        assert_eq!(pairs, 3);
        assert_eq!(seen.len(), 3);
        assert!(seen.contains("c1") && seen.contains("c2") && seen.contains("c3"));
    }

    #[test]
    fn test_for_each_check_with_status_only_visits_matching() {
        let registry = InstanceCheckRegistry::with_naming_service(test_naming_service());
        registry.register_check(make_config("passing", CheckType::Tcp, CheckStatus::Passing));
        registry.register_check(make_config(
            "critical-a",
            CheckType::Tcp,
            CheckStatus::Critical,
        ));
        registry.register_check(make_config("warning", CheckType::Tcp, CheckStatus::Warning));
        registry.register_check(make_config(
            "critical-b",
            CheckType::Tcp,
            CheckStatus::Critical,
        ));

        let mut visited = Vec::new();
        registry.for_each_check_with_status(&CheckStatus::Critical, |config, status| {
            // A regression that drops the status filter would hand non-critical
            // checks to this closure and fail the assertion.
            assert_eq!(status.status, CheckStatus::Critical);
            visited.push(config.check_id.clone());
        });
        visited.sort();
        assert_eq!(
            visited,
            vec!["critical-a".to_string(), "critical-b".to_string()]
        );
    }
}
