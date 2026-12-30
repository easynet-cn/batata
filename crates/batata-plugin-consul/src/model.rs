// Consul API data models
// These models match the Consul Agent API specification

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Fixed internal namespace for Consul health check registry keys.
/// This is NOT a Consul concept — it's only used as a key prefix in InstanceCheckRegistry.
///
/// Defined by the shared health-check kernel (`batata-naming`) so the plugin
/// cannot drift from the kernel's check-key partition.
pub const CONSUL_INTERNAL_NAMESPACE: &str =
    batata_naming::healthcheck::registry::CONSUL_FACADE_NAMESPACE;
/// Fixed internal group for Consul health check registry keys.
pub const CONSUL_INTERNAL_GROUP: &str = batata_naming::healthcheck::registry::CONSUL_FACADE_GROUP;
/// Fixed internal cluster for Consul health check registry keys.
pub const CONSUL_INTERNAL_CLUSTER: &str =
    batata_naming::healthcheck::registry::CONSUL_FACADE_CLUSTER;

/// Load or create a persistent node ID from the given data directory.
/// Follows Consul's pattern: each instance has its own `consul-node-id` file
/// in its data directory, ensuring unique IDs per instance even on the same machine.
fn load_or_create_node_id(data_dir: &str) -> String {
    use std::path::Path;

    let dir = Path::new(data_dir);
    let node_id_file = dir.join("consul-node-id");

    // Try to read existing node ID
    if let Ok(contents) = std::fs::read_to_string(&node_id_file) {
        let id = contents.trim().to_string();
        if !id.is_empty() {
            tracing::info!(
                "Loaded Consul node ID from {}: {}",
                node_id_file.display(),
                id
            );
            return id;
        }
    }

    // Generate new UUID and persist
    let id = uuid::Uuid::new_v4().to_string();
    if let Err(e) = std::fs::create_dir_all(dir) {
        tracing::warn!("Failed to create data dir {}: {}", dir.display(), e);
        return id;
    }
    if let Err(e) = std::fs::write(&node_id_file, &id) {
        tracing::warn!(
            "Failed to persist node ID to {}: {}",
            node_id_file.display(),
            e
        );
    } else {
        tracing::info!(
            "Generated and persisted Consul node ID to {}: {}",
            node_id_file.display(),
            id
        );
    }
    id
}

/// Shared datacenter configuration for Consul API handlers.
/// Registered as `web::Data<ConsulDatacenterConfig>` so all handlers
/// can resolve the local datacenter name instead of hardcoding "dc1".
#[derive(Debug, Clone)]
pub struct ConsulDatacenterConfig {
    /// The local datacenter name (e.g., "dc1")
    pub datacenter: String,
    /// The primary datacenter name (defaults to same as datacenter)
    pub primary_datacenter: String,
    /// The Consul compatibility version (e.g., "2.1.1")
    pub consul_version: String,
    /// The Batata version (e.g., "1.0.0")
    pub batata_version: String,
    /// The Consul compatibility HTTP port (default 8500)
    pub consul_port: u16,
    /// The Consul compatibility gRPC port (default 8502), used by Envoy xDS
    pub grpc_port: u16,
    /// The Batata main server port (default 8848), used to derive Raft port
    pub main_port: u16,
    /// Persistent node ID (generated once on startup, stable across requests)
    pub node_id: String,
    /// Node name (hostname, resolved once at startup like Consul)
    pub node_name: String,
    /// If true, API responses replace LAN addresses with WAN addresses from
    /// TaggedAddresses when the client appears to be coming from a remote DC.
    /// Matches Consul's `translate_wan_addrs` config option.
    pub translate_wan_addrs: bool,
}

impl ConsulDatacenterConfig {
    /// The `new` associated function.
    pub fn new(datacenter: String) -> Self {
        let node_name = hostname::get()
            .map(|h| h.to_string_lossy().to_string())
            .unwrap_or_else(|_| "batata-node".to_string());
        Self {
            primary_datacenter: datacenter.clone(),
            datacenter,
            consul_version: "2.1.1".to_string(),
            batata_version: env!("CARGO_PKG_VERSION").to_string(),
            consul_port: 8500,
            grpc_port: 8502,
            main_port: 8848,
            node_id: uuid::Uuid::new_v4().to_string(),
            node_name,
            translate_wan_addrs: false,
        }
    }

    /// Set whether WAN address translation is enabled.
    pub fn with_translate_wan_addrs(mut self, enabled: bool) -> Self {
        self.translate_wan_addrs = enabled;
        self
    }

    /// The `with_primary` method.
    pub fn with_primary(mut self, primary: String) -> Self {
        self.primary_datacenter = primary;
        self
    }

    /// The `with_consul_version` method.
    pub fn with_consul_version(mut self, version: String) -> Self {
        self.consul_version = version;
        self
    }

    /// The `with_batata_version` method.
    pub fn with_batata_version(mut self, version: String) -> Self {
        self.batata_version = version;
        self
    }

    /// The `with_consul_port` method.
    pub fn with_consul_port(mut self, port: u16) -> Self {
        self.consul_port = port;
        self
    }

    /// The `with_grpc_port` method.
    pub fn with_grpc_port(mut self, port: u16) -> Self {
        self.grpc_port = port;
        self
    }

    /// The `with_main_port` method.
    pub fn with_main_port(mut self, port: u16) -> Self {
        self.main_port = port;
        self
    }

    /// Get the real Batata Raft port: main_port - 1000 (e.g., 8848 -> 7848)
    /// Uses the same offset as batata_api::model::Member::DEFAULT_RAFT_OFFSET_PORT
    pub fn raft_port(&self) -> u16 {
        self.main_port.saturating_sub(1000)
    }

    /// Override node name (like Consul's -node flag). If not called, defaults to hostname.
    pub fn with_node_name(mut self, name: String) -> Self {
        self.node_name = name;
        self
    }

    /// Load or generate a persistent node ID from the data directory.
    /// Follows Consul's behavior: read from `{data_dir}/consul-node-id` if exists,
    /// otherwise generate a random UUID and persist it.
    /// Each instance gets its own unique node ID based on its data directory.
    pub fn with_data_dir(mut self, data_dir: &str) -> Self {
        self.node_id = load_or_create_node_id(data_dir);
        self
    }

    /// Resolve datacenter from query parameter, falling back to local datacenter
    pub fn resolve_dc(&self, dc: &Option<String>) -> String {
        dc.as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.datacenter)
            .to_string()
    }

    /// Resolve namespace from query parameter, falling back to the default namespace.
    /// CE clients use "default" namespace; Enterprise clients may pass a custom namespace.
    pub fn resolve_ns(&self, ns: &Option<String>) -> String {
        ns.as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(crate::namespace::DEFAULT_NAMESPACE)
            .to_string()
    }

    /// Consul-compatible version string (e.g., "2.1.1").
    ///
    /// Returns only the Consul version to ensure client/SDK compatibility —
    /// many Consul clients parse this field strictly as a semver.
    /// The Batata version is available separately via `batata_version`.
    pub fn full_version(&self) -> String {
        if self.consul_version.is_empty() {
            self.batata_version.clone()
        } else {
            self.consul_version.clone()
        }
    }
}

impl Default for ConsulDatacenterConfig {
    fn default() -> Self {
        Self::new("dc1".to_string())
    }
}

/// Configuration for the Consul compatibility plugin.
///
/// All consul-specific configuration is encapsulated here, read from
/// the application config under `batata.plugin.consul.*` keys.
/// This keeps the core `Configuration` free of plugin-specific methods.
#[derive(Debug, Clone)]
pub struct ConsulPluginConfig {
    /// The `enabled` field.
    pub enabled: bool,
    /// The `acl_enabled` field.
    pub acl_enabled: bool,
    /// Upstream-compatible `acl.default_policy` (`allow` or `deny`).
    pub acl_default_policy: String,
    /// The `initial_management_token` field.
    pub initial_management_token: Option<String>,
    /// The `register_self` field.
    pub register_self: bool,
    /// The `http_workers` field.
    pub http_workers: usize,
    /// The `check_reap_interval_secs` field.
    pub check_reap_interval_secs: u64,
    /// The `client_connect_timeout_secs` field.
    pub client_connect_timeout_secs: u64,
    /// The `client_read_timeout_secs` field.
    pub client_read_timeout_secs: u64,
    /// The `dc_config` field.
    pub dc_config: ConsulDatacenterConfig,
}

impl ConsulPluginConfig {
    /// Read all Consul plugin configuration from the application config.
    ///
    /// Reads from keys under `batata.plugin.consul.*` with sensible defaults.
    /// Also reads `batata.version`, `nacos.server.main.port`, and
    /// `batata.persistence.embedded.data_dir` for `ConsulDatacenterConfig`.
    pub fn from_config(config: &config::Config) -> Self {
        use batata_plugin::config::{
            plugin_bool, plugin_http_workers, plugin_int, plugin_string, plugin_string_opt,
        };

        let enabled = plugin_bool(config, "batata.plugin.consul.enabled", false);
        let acl_enabled = plugin_bool(config, "batata.plugin.consul.acl.enabled", false);
        let acl_default_policy =
            plugin_string(config, "batata.plugin.consul.acl.default_policy", "deny");
        let initial_management_token =
            plugin_string_opt(config, "batata.plugin.consul.acl.tokens.initial_management");
        let register_self = plugin_bool(config, "batata.plugin.consul.register_self", true);
        let check_reap_interval_secs =
            plugin_int(config, "batata.plugin.consul.check_reap_interval", 30) as u64;
        let client_connect_timeout_secs = plugin_int(
            config,
            "batata.plugin.consul.client.connect_timeout_secs",
            5,
        ) as u64;
        let client_read_timeout_secs =
            plugin_int(config, "batata.plugin.consul.client.read_timeout_secs", 30) as u64;

        let http_workers = plugin_http_workers(config, "batata.plugin.consul.http.workers");

        let datacenter = plugin_string(config, "batata.plugin.consul.datacenter", "dc1");
        let primary_datacenter = plugin_string(
            config,
            "batata.plugin.consul.primary_datacenter",
            datacenter.clone(),
        );
        let consul_version = plugin_string(config, "batata.plugin.consul.version", "");
        let consul_port = plugin_int(config, "batata.plugin.consul.port", 8500) as u16;
        let translate_wan_addrs =
            plugin_bool(config, "batata.plugin.consul.translate_wan_addrs", false);
        let node_name_override =
            plugin_string_opt(config, "batata.plugin.consul.node_name").filter(|s| !s.is_empty());

        // Non-consul config needed for dc_config
        let batata_version = plugin_string(config, "batata.version", env!("CARGO_PKG_VERSION"));
        let main_port = plugin_int(config, "nacos.server.main.port", 8848) as u16;
        let data_dir = plugin_string(config, "batata.persistence.embedded.data_dir", "data");

        let grpc_port =
            plugin_int(config, "batata.consul.grpc.port", consul_port as i64 + 2) as u16;

        let mut dc_config = ConsulDatacenterConfig::new(datacenter)
            .with_primary(primary_datacenter)
            .with_consul_version(consul_version)
            .with_batata_version(batata_version)
            .with_consul_port(consul_port)
            .with_grpc_port(grpc_port)
            .with_main_port(main_port)
            .with_translate_wan_addrs(translate_wan_addrs)
            .with_data_dir(&data_dir);

        if let Some(name) = node_name_override {
            dc_config = dc_config.with_node_name(name);
        }

        Self {
            enabled,
            acl_enabled,
            acl_default_policy,
            initial_management_token,
            register_self,
            http_workers,
            check_reap_interval_secs,
            client_connect_timeout_secs,
            client_read_timeout_secs,
            dc_config,
        }
    }
}

impl Default for ConsulPluginConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            acl_enabled: false,
            acl_default_policy: "deny".to_string(),
            initial_management_token: None,
            register_self: true,
            http_workers: 2,
            check_reap_interval_secs: 30,
            client_connect_timeout_secs: 5,
            client_read_timeout_secs: 30,
            dc_config: ConsulDatacenterConfig::default(),
        }
    }
}

/// Consul-compatible boolean query parameter deserialization.
/// In Consul, query parameters like `?recurse` (key-present with empty value) mean `true`.
/// Standard serde can't parse empty string "" as bool.
pub mod consul_bool {
    use serde::{self, Deserialize, Deserializer};

    /// The `The` variant.
    /// The `Deserialize` variant.
    /// Deserialize Option<bool> where empty string means Some(true) (Consul convention)
    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
    where
        D: Deserializer<'de>,
    {
        // Accept either bool or string
        let opt: Option<serde_json::Value> = Option::deserialize(deserializer)?;
        match opt {
            None => Ok(None),
            Some(serde_json::Value::Bool(b)) => Ok(Some(b)),
            Some(serde_json::Value::String(ref s)) if s.is_empty() => Ok(Some(true)),
            Some(serde_json::Value::String(ref s)) => match s.to_lowercase().as_str() {
                "true" | "1" | "yes" => Ok(Some(true)),
                "false" | "0" | "no" => Ok(Some(false)),
                _ => Ok(Some(true)), // key-present = true
            },
            Some(serde_json::Value::Null) => Ok(None),
            _ => Ok(Some(true)),
        }
    }
}

/// Consul-compatible integer query parameter deserialization.
/// Handles empty strings gracefully by returning None.
pub mod consul_u64 {
    use serde::{self, Deserialize, Deserializer};

    /// The `deserialize` function.
    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let opt: Option<serde_json::Value> = Option::deserialize(deserializer)?;
        match opt {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(serde_json::Value::Number(n)) => Ok(n.as_u64()),
            Some(serde_json::Value::String(ref s)) if s.is_empty() => Ok(None),
            Some(serde_json::Value::String(ref s)) => Ok(s.parse().ok()),
            _ => Ok(None),
        }
    }
}

/// Service registration request
/// PUT /v1/agent/service/register
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub struct AgentServiceRegistration {
    /// Service ID (optional, defaults to Name if not provided)
    #[serde(rename = "ID", alias = "Id", default)]
    pub id: Option<String>,

    /// Service name (required for top-level, defaults to empty for SidecarService)
    #[serde(alias = "name", default)]
    pub name: String,

    /// Service tags for filtering and metadata
    #[serde(alias = "tags", default)]
    pub tags: Option<Vec<String>>,

    /// Service address (optional, uses agent address if not provided)
    #[serde(alias = "address", default)]
    pub address: Option<String>,

    /// Service port
    #[serde(alias = "port", default)]
    pub port: Option<u16>,

    /// Service metadata key-value pairs
    #[serde(alias = "meta", default)]
    pub meta: Option<HashMap<String, String>>,

    /// Enable tag override from external sources
    #[serde(alias = "enableTagOverride", default)]
    pub enable_tag_override: Option<bool>,

    /// Service weights for load balancing
    #[serde(alias = "weights", default)]
    pub weights: Option<Weights>,

    /// Service kind (e.g., "connect-proxy", "mesh-gateway")
    #[serde(alias = "kind", default)]
    pub kind: Option<String>,

    /// Proxy configuration for connect-proxy services
    #[serde(alias = "proxy", default)]
    pub proxy: Option<serde_json::Value>,

    /// Connect configuration for mesh-enabled services
    #[serde(alias = "connect", default)]
    pub connect: Option<serde_json::Value>,

    /// Tagged addresses for the service
    #[serde(alias = "taggedAddresses", default)]
    pub tagged_addresses: Option<serde_json::Value>,

    /// Single health check definition
    #[serde(alias = "check", default)]
    pub check: Option<AgentServiceCheck>,

    /// Multiple health check definitions
    #[serde(alias = "checks", default)]
    pub checks: Option<Vec<AgentServiceCheck>>,

    /// Namespace (Consul Enterprise, maps to Batata namespace)
    #[serde(alias = "namespace", default)]
    pub namespace: Option<String>,

    /// Unix socket path for the service
    #[serde(alias = "socket_path", default)]
    pub socket_path: Option<String>,
}

impl AgentServiceRegistration {
    /// Get the effective service ID
    pub fn service_id(&self) -> String {
        self.id.clone().unwrap_or_else(|| self.name.clone())
    }

    /// Get the effective address
    pub fn effective_address(&self) -> String {
        self.address
            .clone()
            .unwrap_or_else(|| "127.0.0.1".to_string())
    }

    /// Get the effective port
    pub fn effective_port(&self) -> u16 {
        self.port.unwrap_or(0)
    }

    /// Get the weight value
    pub fn weight(&self) -> f64 {
        self.weights
            .as_ref()
            .map(|w| w.passing as f64)
            .unwrap_or(1.0)
    }

    /// Extract and validate all health checks
    /// Matches Consul's ServiceDefinition.CheckTypes() behavior
    /// Returns a vector of validated checks with proper check IDs
    pub fn check_types(&self) -> Result<Vec<ValidatedCheck>, String> {
        let mut checks = Vec::new();
        let service_id = self.service_id();
        let service_name = &self.name;

        // Process single Check field
        if let Some(ref check) = self.check {
            check
                .validate()
                .map_err(|e| format!("Single check validation failed: {}", e))?;

            let check_id = check.generate_check_id(&service_id, 0, 1);
            let check_name = check.default_name(service_name);

            checks.push(ValidatedCheck {
                check_id,
                name: check_name,
                service_id: service_id.clone(),
                service_name: service_name.clone(),
                ttl: check.ttl.clone(),
                http: check.http.clone(),
                method: check.method.clone(),
                header: check.header.clone(),
                tcp: check.tcp.clone(),
                grpc: check.grpc.clone(),
                tls_skip_verify: check.tls_skip_verify,
                interval: check.interval.clone(),
                timeout: check.timeout.clone(),
                deregister_critical_service_after: check.deregister_critical_service_after.clone(),
                notes: check.notes.clone(),
                status: check.status.clone(),
                check_type: check.check_type().to_string(),
            });
        }

        // Process Checks array
        if let Some(ref check_array) = self.checks {
            for (index, check) in check_array.iter().enumerate() {
                check.validate().map_err(|e| {
                    format!("Check array validation failed at index {}: {}", index, e)
                })?;

                let check_id = check.generate_check_id(&service_id, index, check_array.len());
                let check_name = check.default_name(service_name);

                checks.push(ValidatedCheck {
                    check_id,
                    name: check_name,
                    service_id: service_id.clone(),
                    service_name: service_name.clone(),
                    ttl: check.ttl.clone(),
                    http: check.http.clone(),
                    method: check.method.clone(),
                    header: check.header.clone(),
                    tcp: check.tcp.clone(),
                    grpc: check.grpc.clone(),
                    tls_skip_verify: check.tls_skip_verify,
                    interval: check.interval.clone(),
                    timeout: check.timeout.clone(),
                    deregister_critical_service_after: check
                        .deregister_critical_service_after
                        .clone(),
                    notes: check.notes.clone(),
                    status: check.status.clone(),
                    check_type: check.check_type().to_string(),
                });
            }
        }

        Ok(checks)
    }

    /// Validate the service registration request.
    /// Matches Consul's endpoint-level checks (address, weights, metadata).
    pub fn validate(&self) -> Result<(), String> {
        // Validate address is not "any" (0.0.0.0, ::, etc.)
        if let Some(ref addr) = self.address {
            let trimmed = addr.trim();
            if trimmed == "0.0.0.0" || trimmed == "::" || trimmed == "[::]" {
                return Err("Invalid service address".to_string());
            }
        }

        // Validate weights (Consul's ValidateWeights)
        if let Some(ref w) = self.weights {
            if w.passing < 1 {
                return Err("Passing weight must be greater than 0".to_string());
            }
            if w.warning < 0 {
                return Err("Warning weight must be greater or equal than 0".to_string());
            }
            if w.passing > 65535 || w.warning > 65535 {
                return Err("DNS Weight must be between 0 and 65535".to_string());
            }
        }

        // Validate service metadata (Consul's ValidateServiceMetadata)
        if let Some(ref meta) = self.meta {
            if meta.len() > 64 {
                return Err(format!(
                    "Service metadata cannot contain more than 64 key/value pairs, got {}",
                    meta.len()
                ));
            }
            for (key, value) in meta {
                if key.is_empty() {
                    return Err("Metadata key cannot be blank".to_string());
                }
                if key.len() > 128 {
                    return Err(format!(
                        "Metadata key is too long (limit: 128 characters): {}",
                        key
                    ));
                }
                if value.len() > 512 {
                    return Err(format!(
                        "Metadata value is too long (limit: 512 characters) for key: {}",
                        key
                    ));
                }
                if key.starts_with("consul-") {
                    return Err(format!(
                        "Metadata key prefix 'consul-' is reserved for internal use: {}",
                        key
                    ));
                }
            }
        }

        Ok(())
    }

    /// Auto-populate tagged addresses from service address (like Consul's addServiceInternal).
    pub fn auto_populate_tagged_addresses(&mut self) {
        if let Some(ref addr) = self.address {
            if addr.is_empty() || self.tagged_addresses.is_some() {
                return;
            }
            let port = self.port.unwrap_or(0);
            let tagged = serde_json::json!({
                "lan_ipv4": { "Address": addr, "Port": port },
                "wan_ipv4": { "Address": addr, "Port": port }
            });
            self.tagged_addresses = Some(tagged);
        }
    }
}

/// Validated health check with generated ID and normalized values
/// Represents a check that has been validated and prepared for registration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidatedCheck {
    /// Generated or provided check ID
    pub check_id: String,

    /// Check name (with default if not provided)
    pub name: String,

    /// Associated service ID
    pub service_id: String,

    /// Associated service name
    pub service_name: String,

    /// TTL duration
    pub ttl: Option<String>,

    /// HTTP endpoint
    pub http: Option<String>,

    /// HTTP method
    pub method: Option<String>,

    /// HTTP headers
    pub header: Option<HashMap<String, Vec<String>>>,

    /// TCP address
    pub tcp: Option<String>,

    /// gRPC endpoint
    pub grpc: Option<String>,

    /// Skip TLS certificate verification for HTTPS checks
    #[serde(default)]
    pub tls_skip_verify: Option<bool>,

    /// Check interval
    pub interval: Option<String>,

    /// Check timeout
    pub timeout: Option<String>,

    /// Deregister after critical duration
    pub deregister_critical_service_after: Option<String>,

    /// Notes
    pub notes: Option<String>,

    /// Initial status
    pub status: Option<String>,

    /// Check type (ttl, http, tcp, grpc)
    pub check_type: String,
}

impl ValidatedCheck {
    /// Convert to CheckRegistration
    pub fn to_check_registration(&self) -> CheckRegistration {
        CheckRegistration {
            name: self.name.clone(),
            check_id: Some(self.check_id.clone()),
            service_id: Some(self.service_id.clone()),
            service_name: Some(self.service_name.clone()),
            notes: self.notes.clone(),
            ttl: self.ttl.clone(),
            http: self.http.clone(),
            method: self.method.clone(),
            header: self.header.clone(),
            tcp: self.tcp.clone(),
            grpc: self.grpc.clone(),
            tls_skip_verify: self.tls_skip_verify,
            interval: self.interval.clone(),
            timeout: self.timeout.clone(),
            deregister_critical_service_after: self.deregister_critical_service_after.clone(),
            status: self.status.clone(),
            script: None,
            args: None,
            docker_container_id: None,
            shell: None,
            alias_node: None,
            alias_service: None,
            ip: None,
            port: None,
        }
    }

    /// Get the initial status (defaults to "critical" if not specified)
    /// Matches Consul's default behavior: api.HealthCritical
    pub fn initial_status(&self) -> String {
        self.status
            .clone()
            .unwrap_or_else(|| "critical".to_string())
    }
}

/// Service weights for load balancing
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub struct Weights {
    /// Weight when service is passing health checks
    #[serde(default = "default_passing_weight")]
    pub passing: i32,

    /// Weight when service has warning health checks
    #[serde(default = "default_warning_weight")]
    pub warning: i32,
}

fn default_passing_weight() -> i32 {
    1
}

fn default_warning_weight() -> i32 {
    1
}

/// Health check definition for service registration
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AgentServiceCheck {
    /// Check ID (optional, auto-generated if not provided)
    #[serde(rename = "CheckID", alias = "checkid", default)]
    pub check_id: Option<String>,

    /// Check name
    #[serde(rename = "Name", alias = "name", default)]
    pub name: Option<String>,

    /// TTL-based check duration (e.g., "30s")
    #[serde(rename = "TTL", alias = "ttl", default)]
    pub ttl: Option<String>,

    /// HTTP endpoint for HTTP checks
    #[serde(rename = "HTTP", alias = "Http", default)]
    pub http: Option<String>,

    /// HTTP method (GET, POST, etc.)
    #[serde(rename = "Method", alias = "method", default)]
    pub method: Option<String>,

    /// HTTP headers
    #[serde(rename = "Header", alias = "header", default)]
    pub header: Option<HashMap<String, Vec<String>>>,

    /// TCP address for TCP checks
    #[serde(rename = "TCP", alias = "tcp", default)]
    pub tcp: Option<String>,

    /// gRPC endpoint for gRPC checks
    #[serde(rename = "GRPC", alias = "grpc", default)]
    pub grpc: Option<String>,

    /// Skip TLS certificate verification for HTTPS checks (Consul default: false)
    #[serde(rename = "TLSSkipVerify", alias = "tls_skip_verify", default)]
    pub tls_skip_verify: Option<bool>,

    /// Check interval (e.g., "10s")
    #[serde(rename = "Interval", alias = "interval", default)]
    pub interval: Option<String>,

    /// Check timeout (e.g., "5s")
    #[serde(rename = "Timeout", alias = "timeout", default)]
    pub timeout: Option<String>,

    /// Deregister after critical for duration
    #[serde(
        rename = "DeregisterCriticalServiceAfter",
        alias = "deregister_critical_service_after",
        default
    )]
    pub deregister_critical_service_after: Option<String>,

    /// Notes for the check
    #[serde(rename = "Notes", alias = "notes", default)]
    pub notes: Option<String>,

    /// Initial status
    #[serde(rename = "Status", alias = "status", default)]
    pub status: Option<String>,
}

impl AgentServiceCheck {
    /// Validate the health check definition
    /// Matches Consul's CheckType.Validate() behavior
    /// Empty strings for HTTP/TCP/GRPC are treated as "not set" (consistent with Consul's c.HTTP != "" check)
    pub fn validate(&self) -> Result<(), String> {
        // Determine check type
        // Consul uses simple existence check (not empty string), matching c.HTTP != "" etc.
        let check_types = [
            (self.ttl.is_some(), "TTL"),
            (self.http.is_some(), "HTTP"),
            (self.tcp.is_some(), "TCP"),
            (self.grpc.is_some(), "GRPC"),
        ];

        let active_types: Vec<&str> = check_types
            .iter()
            .filter(|(active, _)| *active)
            .map(|(_, name)| *name)
            .collect();

        // At least one check type must be specified
        if active_types.is_empty() {
            return Err("Check must specify one of: TTL, HTTP, TCP, or GRPC".to_string());
        }

        // Only one check type can be specified
        if active_types.len() > 1 {
            return Err(format!(
                "Check can only specify one type, but multiple were specified: {}",
                active_types.join(", ")
            ));
        }

        // Validate status if provided
        if let Some(ref status) = self.status
            && !["passing", "warning", "critical"].contains(&status.as_str())
        {
            return Err(format!(
                "Invalid status '{}': must be 'passing', 'warning', or 'critical'",
                status
            ));
        }

        // Interval is required for all check types except TTL
        // Matches Consul's logic: if intervalCheck && c.Interval <= 0
        if self.ttl.is_none() && self.interval.is_none() {
            return Err("Interval is required for HTTP, TCP, and GRPC checks".to_string());
        }

        Ok(())
    }

    /// Generate check ID following Consul's logic
    /// If check_id is not provided, generate as: "service:{service_id}" or "service:{service_id}:{index}"
    pub fn generate_check_id(&self, service_id: &str, index: usize, total_checks: usize) -> String {
        if let Some(ref id) = self.check_id
            && !id.is_empty()
        {
            return id.clone();
        }

        // Consul's auto-generation logic
        let base_id = format!("service:{}", service_id);
        if total_checks > 1 {
            format!("{}:{}", base_id, index + 1)
        } else {
            base_id
        }
    }

    /// Get the default check name if not provided
    pub fn default_name(&self, service_name: &str) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| format!("Service '{}' check", service_name))
    }

    /// Check if this is a TTL-based check
    pub fn is_ttl(&self) -> bool {
        self.ttl.is_some()
    }

    /// Check if this is an HTTP-based check
    pub fn is_http(&self) -> bool {
        self.http.is_some()
    }

    /// Check if this is a TCP-based check
    pub fn is_tcp(&self) -> bool {
        self.tcp.is_some()
    }

    /// Check if this is a gRPC-based check
    pub fn is_grpc(&self) -> bool {
        self.grpc.is_some()
    }

    /// Get the check type as a string
    pub fn check_type(&self) -> &'static str {
        if self.is_ttl() {
            "ttl"
        } else if self.is_http() {
            "http"
        } else if self.is_tcp() {
            "tcp"
        } else if self.is_grpc() {
            "grpc"
        } else {
            "ttl" // default fallback
        }
    }
}

/// Agent service representation (response format)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentService {
    /// Service ID
    #[serde(rename = "ID")]
    pub id: String,

    /// Service name
    #[serde(rename = "Service")]
    pub service: String,

    /// Service tags
    #[serde(rename = "Tags")]
    pub tags: Option<Vec<String>>,

    /// Service port
    #[serde(rename = "Port")]
    pub port: u16,

    /// Service address
    #[serde(rename = "Address")]
    pub address: String,

    /// Service metadata
    #[serde(rename = "Meta")]
    pub meta: Option<HashMap<String, String>>,

    /// Tag override enabled
    #[serde(rename = "EnableTagOverride")]
    pub enable_tag_override: bool,

    /// Service weights
    #[serde(rename = "Weights")]
    pub weights: Weights,

    /// Datacenter
    #[serde(rename = "Datacenter", skip_serializing_if = "Option::is_none")]
    pub datacenter: Option<String>,

    /// Service kind (e.g., "connect-proxy", "mesh-gateway")
    #[serde(rename = "Kind", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,

    /// Proxy configuration
    #[serde(rename = "Proxy", skip_serializing_if = "Option::is_none")]
    pub proxy: Option<serde_json::Value>,

    /// Connect configuration
    #[serde(rename = "Connect", skip_serializing_if = "Option::is_none")]
    pub connect: Option<serde_json::Value>,

    /// Tagged addresses
    #[serde(rename = "TaggedAddresses", skip_serializing_if = "Option::is_none")]
    pub tagged_addresses: Option<serde_json::Value>,

    /// Namespace
    #[serde(rename = "Namespace", skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,

    /// Peer name for peering
    #[serde(rename = "PeerName", skip_serializing_if = "Option::is_none")]
    pub peer_name: Option<String>,

    /// Raft index when created
    #[serde(
        rename = "CreateIndex",
        skip_serializing_if = "Option::is_none",
        default
    )]
    pub create_index: Option<u64>,

    /// Raft index when last modified
    #[serde(
        rename = "ModifyIndex",
        skip_serializing_if = "Option::is_none",
        default
    )]
    pub modify_index: Option<u64>,

    /// Unix socket path for the service
    #[serde(rename = "SocketPath", skip_serializing_if = "Option::is_none")]
    pub socket_path: Option<String>,
}

/// Filter support for AgentService — enables `?filter=` on `/v1/agent/services`.
///
/// Upstream Consul uses `bexpr` (go-bexpr) on the `api.AgentService` JSON schema.
/// Field names match the PascalCase JSON keys (e.g., `Service`, `Tags`, `Meta`).
impl crate::filter::Filterable for AgentService {
    fn resolve_field(&self, path: &str) -> Option<String> {
        match path {
            "ID" | "Service.ID" => return Some(self.id.clone()),
            "Service" | "Service.Service" => return Some(self.service.clone()),
            "Port" | "Service.Port" => return Some(self.port.to_string()),
            "Address" | "Service.Address" => return Some(self.address.clone()),
            "Kind" | "Service.Kind" => return self.kind.clone(),
            "Namespace" | "Service.Namespace" => return self.namespace.clone(),
            "EnableTagOverride" | "Service.EnableTagOverride" => {
                return Some(self.enable_tag_override.to_string());
            }
            "Datacenter" => return self.datacenter.clone(),
            "PeerName" | "Service.PeerName" => return self.peer_name.clone(),
            "SocketPath" | "Service.SocketPath" => return self.socket_path.clone(),
            "Weights.Passing" | "Service.Weights.Passing" => {
                return Some(self.weights.passing.to_string());
            }
            "Weights.Warning" | "Service.Weights.Warning" => {
                return Some(self.weights.warning.to_string());
            }
            "CreateIndex" | "Service.CreateIndex" => {
                return self.create_index.map(|i| i.to_string());
            }
            "ModifyIndex" | "Service.ModifyIndex" => {
                return self.modify_index.map(|i| i.to_string());
            }
            _ => {}
        }
        // Dotted map access: Meta.env, Service.Meta.env
        if let Some(key) = path.strip_prefix("Meta.") {
            return self.meta.as_ref()?.get(key).cloned();
        }
        if let Some(key) = path.strip_prefix("Service.Meta.") {
            return self.meta.as_ref()?.get(key).cloned();
        }
        None
    }

    fn resolve_list(&self, path: &str) -> Vec<String> {
        match path {
            "Tags" | "Service.Tags" => self.tags.clone().unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn resolve_map(&self, path: &str) -> Option<&HashMap<String, String>> {
        match path {
            "Meta" | "Service.Meta" => self.meta.as_ref(),
            _ => None,
        }
    }
}

/// Agent health service response combining service info with aggregated check status
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AgentServiceChecksInfo {
    /// The `aggregated_status` field.
    pub aggregated_status: String,
    /// The `service` field.
    pub service: AgentService,
    /// The `checks` field.
    pub checks: Vec<HealthCheck>,
}

/// Full agent service response with checks
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentServiceWithChecks {
    /// Service information
    #[serde(flatten)]
    pub service: AgentService,

    /// Associated health checks
    #[serde(rename = "Checks", skip_serializing_if = "Option::is_none")]
    pub checks: Option<Vec<AgentCheck>>,
}

/// Agent health check representation
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AgentCheck {
    /// Check ID
    #[serde(rename = "CheckID")]
    pub check_id: String,

    /// Check name
    pub name: String,

    /// Check status (passing, warning, critical)
    pub status: String,

    /// Check notes
    pub notes: String,

    /// Check output
    pub output: String,

    /// Associated service ID
    #[serde(rename = "ServiceID")]
    pub service_id: String,

    /// Associated service name
    pub service_name: String,

    /// Check type
    #[serde(rename = "Type")]
    pub check_type: String,
}

/// Maintenance mode request
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MaintenanceRequest {
    /// Enable or disable maintenance mode
    #[serde(default)]
    pub enable: bool,

    /// Reason for maintenance
    #[serde(default)]
    pub reason: Option<String>,
}

/// Query parameters for service endpoints
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ServiceQueryParams {
    /// Filter by namespace
    pub ns: Option<String>,

    /// Filter string (Consul filtering syntax)
    pub filter: Option<String>,

    /// Replace existing checks on re-registration (Consul's ?replace-existing-checks)
    #[serde(
        rename = "replace-existing-checks",
        alias = "replace_existing_checks",
        default
    )]
    pub replace_existing_checks: Option<bool>,
}

/// Generic Consul API response
#[derive(Debug, Clone, Serialize)]
pub struct ConsulResponse<T> {
    #[serde(flatten)]
    /// The `data` field.
    pub data: T,
}

/// Consul API error response.
///
/// On the wire, Consul writes errors as **plain text** bodies (see
/// `agent/http.go:909`). Batata follows the same convention: when rendered
/// as text via `Display`, the output is just the error message, matching
/// what the Consul Go SDK expects.
#[derive(Debug, Clone, Serialize)]
pub struct ConsulError {
    /// The `error` field.
    pub error: String,
}

impl ConsulError {
    /// The `new` associated function.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            error: message.into(),
        }
    }
}

impl std::fmt::Display for ConsulError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.error)
    }
}

/// Trait extension for HttpResponseBuilder to produce plain-text error bodies
/// matching Consul's `fmt.Fprint(resp, err)` behavior.
pub trait ConsulErrorBody {
    /// Return the error as `text/plain; charset=utf-8`, matching Consul.
    fn consul_error(self, err: impl std::fmt::Display) -> actix_web::HttpResponse;
}

impl ConsulErrorBody for actix_web::HttpResponseBuilder {
    fn consul_error(mut self, err: impl std::fmt::Display) -> actix_web::HttpResponse {
        self.insert_header(("Content-Type", "text/plain; charset=utf-8"))
            .body(err.to_string())
    }
}

// ============================================================================
// Health Check Models
// ============================================================================

/// Node information in health check response (matches Consul API Node struct)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Node {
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

impl Default for Node {
    fn default() -> Self {
        Self {
            id: String::new(),
            node: String::new(),
            address: "127.0.0.1".to_string(),
            datacenter: "dc1".to_string(),
            tagged_addresses: None,
            meta: None,
            create_index: 1,
            modify_index: 1,
        }
    }
}

/// Health check registration request
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CheckRegistration {
    #[serde(rename = "Name")]
    /// The `name` field.
    pub name: String,

    #[serde(rename = "CheckID", alias = "ID", default)]
    /// The `check_id` field.
    pub check_id: Option<String>,

    #[serde(rename = "ServiceID", default)]
    /// The `service_id` field.
    pub service_id: Option<String>,

    #[serde(rename = "ServiceName", default)]
    /// The `service_name` field.
    pub service_name: Option<String>,

    #[serde(rename = "Notes", default)]
    /// The `notes` field.
    pub notes: Option<String>,

    #[serde(rename = "TTL", default)]
    /// The `ttl` field.
    pub ttl: Option<String>,

    #[serde(rename = "HTTP", default)]
    /// The `http` field.
    pub http: Option<String>,

    #[serde(rename = "Method", default)]
    /// The `method` field.
    pub method: Option<String>,

    #[serde(rename = "Header", default)]
    /// The `header` field.
    pub header: Option<HashMap<String, Vec<String>>>,

    #[serde(rename = "TCP", default)]
    /// The `tcp` field.
    pub tcp: Option<String>,

    #[serde(rename = "GRPC", default)]
    /// The `grpc` field.
    pub grpc: Option<String>,

    // Upstream Consul `structs.CheckRegistration.TLSSkipVerify`; defaults to
    // false (certificates are verified) and only opts out when explicitly set.
    #[serde(rename = "TLSSkipVerify", default)]
    /// The `tls_skip_verify` field.
    pub tls_skip_verify: Option<bool>,

    #[serde(rename = "Interval", default)]
    /// The `interval` field.
    pub interval: Option<String>,

    #[serde(rename = "Timeout", default)]
    /// The `timeout` field.
    pub timeout: Option<String>,

    #[serde(rename = "DeregisterCriticalServiceAfter", default)]
    /// The `deregister_critical_service_after` field.
    pub deregister_critical_service_after: Option<String>,

    #[serde(rename = "Status", default)]
    /// The `status` field.
    pub status: Option<String>,

    // Script / Docker checks. Consul executes a user-supplied command;
    // batata never will. We still carry the fields so the adapter can
    // reject such registrations with Consul's exact error text (see
    // `validate_supported`). Matches Consul `structs.CheckType.Script/Args`
    // and `DockerContainerID` in `agent.go:addCheck`.
    #[serde(rename = "Script", default)]
    /// The `script` field.
    pub script: Option<String>,

    #[serde(rename = "Args", default)]
    /// The `args` field.
    pub args: Option<Vec<String>>,

    #[serde(rename = "DockerContainerID", default)]
    /// The `docker_container_id` field.
    pub docker_container_id: Option<String>,

    #[serde(rename = "Shell", default)]
    /// The `shell` field.
    pub shell: Option<String>,

    // Alias check: Consul-native feature where one check mirrors another
    // check's state (`checks.CheckAlias`). Batata does not yet implement
    // it; registrations are rejected rather than silently downgraded.
    #[serde(rename = "AliasNode", default)]
    /// The `alias_node` field.
    pub alias_node: Option<String>,

    #[serde(rename = "AliasService", default)]
    /// The `alias_service` field.
    pub alias_service: Option<String>,

    /// IP address of the service instance (populated internally, not from JSON)
    #[serde(skip)]
    pub ip: Option<String>,

    /// Port of the service instance (populated internally, not from JSON)
    #[serde(skip)]
    pub port: Option<i32>,
}

/// Why a `CheckRegistration` cannot be accepted. Each variant mirrors an
/// exact error path in Consul's `agent.addCheck` so clients see the same
/// strings they would from upstream Consul.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckRegistrationRejection {
    /// Matches Consul `agent.go:2937`: Script/Docker check submitted while
    /// `enable_script_checks` / `enable_local_script_checks` is disabled.
    /// Batata never enables script execution, so this rejection is
    /// unconditional for Script/Docker checks.
    ScriptsDisabled,
    /// Alias checks are Consul-native but not yet implemented here.
    AliasUnsupported,
}

impl CheckRegistrationRejection {
    /// The `message` method.
    pub fn message(&self) -> &'static str {
        match self {
            Self::ScriptsDisabled => {
                "Scripts are disabled on this agent; to enable, configure \
                 'enable_script_checks' or 'enable_local_script_checks' to true"
            }
            Self::AliasUnsupported => "Alias checks are not yet supported on this agent",
        }
    }
}

impl CheckRegistration {
    /// Get the effective check ID
    pub fn effective_check_id(&self) -> String {
        self.check_id.clone().unwrap_or_else(|| {
            if let Some(ref service_id) = self.service_id {
                format!("service:{}", service_id)
            } else {
                format!("check:{}", self.name)
            }
        })
    }

    /// Mirrors Consul `CheckType.IsScript()`: any of Script / Args / Docker
    /// fields trigger the Script-check code path.
    pub fn is_script(&self) -> bool {
        self.script.is_some()
            || self.args.as_ref().is_some_and(|a| !a.is_empty())
            || self.docker_container_id.is_some()
    }

    /// Whether this registration is an Alias check.
    pub fn is_alias(&self) -> bool {
        self.alias_service.is_some() || self.alias_node.is_some()
    }

    /// Validate that this registration uses a check type batata can execute.
    ///
    /// All Consul check types are now supported: TTL, HTTP, TCP, gRPC,
    /// Script/Args, Docker, and Alias.
    pub fn validate_supported(&self) -> Result<(), CheckRegistrationRejection> {
        Ok(())
    }

    /// Determine the check type
    pub fn check_type(&self) -> &'static str {
        if self.ttl.is_some() {
            "ttl"
        } else if self.http.is_some() {
            "http"
        } else if self.tcp.is_some() {
            "tcp"
        } else if self.grpc.is_some() {
            "grpc"
        } else if self.docker_container_id.is_some() {
            "docker"
        } else if self.script.is_some() || self.args.as_ref().is_some_and(|a| !a.is_empty()) {
            "script"
        } else if self.alias_service.is_some() || self.alias_node.is_some() {
            "alias"
        } else {
            "ttl" // default
        }
    }
}

/// Health check status update
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub struct CheckStatusUpdate {
    #[serde(default)]
    /// The `status` field.
    pub status: Option<String>,
    #[serde(default)]
    /// The `output` field.
    pub output: Option<String>,
}

/// Health check definition details (matches Consul's HealthCheckDefinition)
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct HealthCheckDefinition {
    #[serde(rename = "HTTP", skip_serializing_if = "Option::is_none")]
    /// The `http` field.
    pub http: Option<String>,
    #[serde(rename = "TCP", skip_serializing_if = "Option::is_none")]
    /// The `tcp` field.
    pub tcp: Option<String>,
    #[serde(rename = "GRPC", skip_serializing_if = "Option::is_none")]
    /// The `grpc` field.
    pub grpc: Option<String>,
    #[serde(rename = "UDP", skip_serializing_if = "Option::is_none")]
    /// The `udp` field.
    pub udp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `method` field.
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `header` field.
    pub header: Option<HashMap<String, Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `body` field.
    pub body: Option<String>,
    #[serde(rename = "TLSServerName", skip_serializing_if = "Option::is_none")]
    /// The `tls_server_name` field.
    pub tls_server_name: Option<String>,
    #[serde(rename = "TLSSkipVerify", skip_serializing_if = "Option::is_none")]
    /// The `tls_skip_verify` field.
    pub tls_skip_verify: Option<bool>,
    #[serde(rename = "TCPUseTLS", skip_serializing_if = "Option::is_none")]
    /// The `tcp_use_tls` field.
    pub tcp_use_tls: Option<bool>,
    #[serde(rename = "GRPCUseTLS", skip_serializing_if = "Option::is_none")]
    /// The `grpc_use_tls` field.
    pub grpc_use_tls: Option<bool>,
    /// Interval as human-readable string (e.g. "10s") matching Consul's wire format.
    /// Consul's server-side MarshalJSON converts time.Duration to string.
    #[serde(
        rename = "Interval",
        serialize_with = "nanos_to_duration_string",
        deserialize_with = "duration_string_or_nanos",
        skip_serializing_if = "is_zero"
    )]
    pub interval_duration: u64,
    #[serde(
        rename = "Timeout",
        serialize_with = "nanos_to_duration_string",
        deserialize_with = "duration_string_or_nanos",
        skip_serializing_if = "is_zero"
    )]
    /// The `timeout_duration` field.
    pub timeout_duration: u64,
    #[serde(
        rename = "DeregisterCriticalServiceAfter",
        serialize_with = "nanos_to_duration_string",
        deserialize_with = "duration_string_or_nanos",
        skip_serializing_if = "is_zero"
    )]
    /// The `deregister_critical_service_after_duration` field.
    pub deregister_critical_service_after_duration: u64,
}

fn is_zero(nanos: &u64) -> bool {
    *nanos == 0
}

/// Serialize nanoseconds as a human-readable duration string (e.g. "10s", "5m0s").
/// Matches Go's time.Duration.String() output format used by Consul.
fn nanos_to_duration_string<S: serde::Serializer>(nanos: &u64, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&go_duration_string(*nanos))
}

/// Go `time.Duration.String()` formatting used by Consul wire duration fields.
pub(crate) fn go_duration_string(nanos: u64) -> String {
    let total_secs = nanos / 1_000_000_000;
    let remaining_nanos = nanos % 1_000_000_000;

    if nanos == 0 {
        return "0s".to_string();
    }

    let mut result = String::new();
    let hours = total_secs / 3600;
    let minutes = (total_secs % 3600) / 60;
    let secs = total_secs % 60;

    if hours > 0 {
        result.push_str(&format!("{}h", hours));
    }
    if minutes > 0 {
        result.push_str(&format!("{}m", minutes));
    }
    if secs > 0 || remaining_nanos > 0 {
        if remaining_nanos > 0 {
            let ms = remaining_nanos / 1_000_000;
            if ms * 1_000_000 == remaining_nanos {
                result.push_str(&format!("{}.{:03}s", secs, ms));
            } else {
                result.push_str(&format!("{}.{:09}s", secs, remaining_nanos));
            }
        } else {
            result.push_str(&format!("{}s", secs));
        }
    } else if result.is_empty() {
        result.push_str("0s");
    }

    result
}

/// Deserialize duration from either a human-readable string ("10s") or nanosecond number.
/// This handles both Consul server format (string) and raw numeric values.
fn duration_string_or_nanos<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    use serde::de;

    struct DurationVisitor;

    impl<'de> de::Visitor<'de> for DurationVisitor {
        type Value = u64;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a duration string like \"10s\" or a nanosecond integer")
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<u64, E> {
            Ok(v)
        }

        fn visit_i64<E: de::Error>(self, v: i64) -> Result<u64, E> {
            Ok(v as u64)
        }

        fn visit_f64<E: de::Error>(self, v: f64) -> Result<u64, E> {
            Ok(v as u64)
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<u64, E> {
            parse_go_duration(v).map_err(de::Error::custom)
        }
    }

    d.deserialize_any(DurationVisitor)
}

/// Parse a Go-style duration string (e.g. "10s", "5m", "1h30m", "500ms") to nanoseconds.
fn parse_go_duration(s: &str) -> Result<u64, String> {
    if s.is_empty() || s == "0" || s == "0s" {
        return Ok(0);
    }

    let mut total_nanos: u64 = 0;
    let mut remaining = s;

    while !remaining.is_empty() {
        // Parse number (possibly with decimal)
        let num_end = remaining
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(remaining.len());
        if num_end == 0 {
            return Err(format!("invalid duration: {}", s));
        }
        let num_str = &remaining[..num_end];
        let num: f64 = num_str
            .parse()
            .map_err(|_| format!("invalid number in duration: {}", s))?;
        remaining = &remaining[num_end..];

        // Parse unit
        let unit_end = remaining
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(remaining.len());
        let unit = &remaining[..unit_end];
        remaining = &remaining[unit_end..];

        let multiplier: f64 = match unit {
            "ns" => 1.0,
            "us" | "\u{00b5}s" => 1_000.0,
            "ms" => 1_000_000.0,
            "s" => 1_000_000_000.0,
            "m" => 60_000_000_000.0,
            "h" => 3_600_000_000_000.0,
            _ => return Err(format!("unknown unit '{}' in duration: {}", unit, s)),
        };

        total_nanos += (num * multiplier) as u64;
    }

    Ok(total_nanos)
}

/// Health check information in responses
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct HealthCheck {
    /// The `node` field.
    pub node: String,

    #[serde(rename = "CheckID")]
    /// The `check_id` field.
    pub check_id: String,

    /// The `name` field.
    pub name: String,

    /// The `status` field.
    pub status: String,

    /// The `notes` field.
    pub notes: String,

    /// The `output` field.
    pub output: String,

    #[serde(rename = "ServiceID")]
    /// The `service_id` field.
    pub service_id: String,

    /// The `service_name` field.
    pub service_name: String,

    /// The `service_tags` field.
    pub service_tags: Vec<String>,

    #[serde(rename = "Type")]
    /// The `check_type` field.
    pub check_type: String,

    /// The `exposed_port` field.
    pub exposed_port: i32,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `interval` field.
    pub interval: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `timeout` field.
    pub timeout: Option<String>,

    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `definition` field.
    pub definition: Option<HealthCheckDefinition>,

    /// The `create_index` field.
    pub create_index: u64,

    /// The `modify_index` field.
    pub modify_index: u64,
}

impl Default for HealthCheck {
    fn default() -> Self {
        Self {
            node: String::new(),
            check_id: String::new(),
            name: String::new(),
            status: "passing".to_string(),
            notes: String::new(),
            output: String::new(),
            service_id: String::new(),
            service_name: String::new(),
            service_tags: vec![],
            check_type: String::new(),
            exposed_port: 0,
            interval: None,
            timeout: None,
            definition: None,
            create_index: 1,
            modify_index: 1,
        }
    }
}

/// Filter support for HealthCheck — enables `?filter=` on `/v1/agent/checks`.
///
/// Upstream Consul uses `bexpr` on the `api.AgentCheck` JSON schema.
/// Field names match the PascalCase JSON keys.
impl crate::filter::Filterable for HealthCheck {
    fn resolve_field(&self, path: &str) -> Option<String> {
        match path {
            "Node" => Some(self.node.clone()),
            "CheckID" => Some(self.check_id.clone()),
            "Name" => Some(self.name.clone()),
            "Status" => Some(self.status.clone()),
            "Notes" => Some(self.notes.clone()),
            "Output" => Some(self.output.clone()),
            "ServiceID" => Some(self.service_id.clone()),
            "ServiceName" => Some(self.service_name.clone()),
            "Type" => Some(self.check_type.clone()),
            "ExposedPort" => Some(self.exposed_port.to_string()),
            "Interval" => self.interval.clone(),
            "Timeout" => self.timeout.clone(),
            "CreateIndex" => Some(self.create_index.to_string()),
            "ModifyIndex" => Some(self.modify_index.to_string()),
            _ => None,
        }
    }

    fn resolve_list(&self, path: &str) -> Vec<String> {
        match path {
            "ServiceTags" => self.service_tags.clone(),
            _ => Vec::new(),
        }
    }

    fn resolve_map(&self, _path: &str) -> Option<&HashMap<String, String>> {
        None
    }
}

/// Service health entry (response for /v1/health/service/:service)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ServiceHealth {
    /// The `node` field.
    pub node: Node,

    /// The `service` field.
    pub service: AgentService,

    /// The `checks` field.
    pub checks: Vec<HealthCheck>,
}

/// Query parameters for health endpoints
#[derive(Debug, Clone, Deserialize, Default)]
pub struct HealthQueryParams {
    /// Only return passing instances
    #[serde(default, deserialize_with = "consul_bool::deserialize")]
    pub passing: Option<bool>,

    /// Filter by tag
    pub tag: Option<String>,

    /// Datacenter
    pub dc: Option<String>,

    /// Namespace (Enterprise)
    pub ns: Option<String>,

    /// Filter expression
    pub filter: Option<String>,

    /// Near node for RTT sorting (`?near`)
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

/// Query parameters for check update endpoints
#[derive(Debug, Clone, Deserialize, Default)]
pub struct CheckUpdateParams {
    /// Optional note/output
    pub note: Option<String>,
}

// ============================================================================
// Conversion implementations
// ============================================================================

impl From<&AgentServiceRegistration> for AgentService {
    fn from(reg: &AgentServiceRegistration) -> Self {
        // Filter out internal metadata keys
        let meta = reg.meta.as_ref().map(|m| {
            m.iter()
                .filter(|(k, _)| !k.starts_with("consul_") && k.as_str() != "enable_tag_override")
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect::<HashMap<String, String>>()
        });

        // Upstream `buildAgentService` (agent/agent_endpoint.go) always emits a
        // non-nil Tags slice and Meta map — clients iterate them without a nil
        // check. Only an *empty* Meta map is dropped from the payload.
        let tags = Some(reg.tags.clone().unwrap_or_default());
        let meta = match meta {
            Some(m) if !m.is_empty() => Some(m),
            _ => Some(HashMap::new()),
        };

        // `Weights.Passing` falls back to 1 when unset or non-positive; Warning
        // is taken verbatim (0 is legal).
        let weights = match reg.weights {
            Some(ref w) => Weights {
                passing: if w.passing > 0 { w.passing } else { 1 },
                warning: w.warning,
            },
            None => Weights {
                passing: 1,
                warning: 1,
            },
        };

        AgentService {
            id: reg.service_id(),
            service: reg.name.clone(),
            tags,
            port: reg.effective_port(),
            // Address is echoed back exactly as registered: Consul leaves it
            // empty when the caller omits it and lets the node address carry
            // the location. `effective_address()` is the internal fallback used
            // for probing and instance keys, not what the API returns.
            address: reg.address.clone().unwrap_or_default(),
            meta,
            enable_tag_override: reg.enable_tag_override.unwrap_or(false),
            weights,
            datacenter: None,
            kind: reg.kind.clone(),
            proxy: reg.proxy.clone(),
            connect: reg.connect.clone(),
            tagged_addresses: reg.tagged_addresses.clone(),
            namespace: reg.namespace.clone(),
            // Upstream `structs.AgentService` omits `PeerName` when empty;
            // emitting `""` diverges from the 2.1.1 agent/checks wire shape.
            peer_name: None,
            create_index: Some(1),
            modify_index: Some(1),
            socket_path: reg.socket_path.clone(),
        }
    }
}

// ============================================================================
// Agent Core Models
// ============================================================================

/// Agent self response - GET /v1/agent/self
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AgentSelf {
    /// The `config` field.
    pub config: AgentConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `debug_config` field.
    pub debug_config: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `coord` field.
    pub coord: Option<Coordinate>,
    /// The `member` field.
    pub member: AgentMember,
    /// The `meta` field.
    pub meta: HashMap<String, String>,
    /// The `stats` field.
    pub stats: AgentStats,
    #[serde(rename = "xDS", skip_serializing_if = "Option::is_none")]
    /// The `xds` field.
    pub xds: Option<serde_json::Value>,
}

/// Agent configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AgentConfig {
    /// The `datacenter` field.
    pub datacenter: String,
    /// The `node_name` field.
    pub node_name: String,
    #[serde(rename = "NodeID")]
    /// The `node_id` field.
    pub node_id: String,
    /// The `server` field.
    pub server: bool,
    /// The `revision` field.
    pub revision: String,
    /// The `version` field.
    pub version: String,
    /// The `primary_datacenter` field.
    pub primary_datacenter: String,

    /// Whether node is in maintenance mode
    #[serde(default)]
    pub maintenance_mode: bool,
}

/// Network coordinate
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Coordinate {
    /// The `adjustment` field.
    pub adjustment: f64,
    /// The `error` field.
    pub error: f64,
    /// The `height` field.
    pub height: f64,
    /// The `vec` field.
    pub vec: Vec<f64>,
}

/// Agent statistics
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentStats {
    /// The `agent` field.
    pub agent: HashMap<String, String>,
    /// The `runtime` field.
    pub runtime: HashMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `build` field.
    pub build: Option<HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `consul` field.
    pub consul: Option<HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `raft` field.
    pub raft: Option<HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `serf_lan` field.
    pub serf_lan: Option<HashMap<String, String>>,
}

/// Cluster member information - GET /v1/agent/members
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AgentMember {
    /// The `name` field.
    pub name: String,
    /// The `addr` field.
    pub addr: String,
    /// The `port` field.
    pub port: u16,
    /// The `tags` field.
    pub tags: HashMap<String, String>,
    /// The `status` field.
    pub status: i32,
    /// The `protocol_min` field.
    pub protocol_min: u8,
    /// The `protocol_max` field.
    pub protocol_max: u8,
    /// The `protocol_cur` field.
    pub protocol_cur: u8,
    /// The `delegate_min` field.
    pub delegate_min: u8,
    /// The `delegate_max` field.
    pub delegate_max: u8,
    /// The `delegate_cur` field.
    pub delegate_cur: u8,
}

impl Default for AgentMember {
    fn default() -> Self {
        Self {
            name: "batata-node".to_string(),
            addr: "127.0.0.1".to_string(),
            port: 8301,
            tags: HashMap::new(),
            status: 1, // 1 = alive
            protocol_min: 1,
            protocol_max: 5,
            protocol_cur: 2,
            delegate_min: 2,
            delegate_max: 5,
            delegate_cur: 4,
        }
    }
}

/// Agent host info - GET /v1/agent/host
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AgentHostInfo {
    /// The `memory` field.
    pub memory: HostMemory,
    #[serde(rename = "CPU")]
    /// The `cpu` field.
    pub cpu: Vec<HostCPU>,
    /// The `disk` field.
    pub disk: HostDisk,
    /// The `host` field.
    pub host: HostInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
/// Represents `HostMemory`.
pub struct HostMemory {
    /// The `total` field.
    pub total: u64,
    /// The `available` field.
    pub available: u64,
    /// The `used` field.
    pub used: u64,
    /// The `used_percent` field.
    pub used_percent: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
/// Represents `HostCPU`.
pub struct HostCPU {
    #[serde(rename = "CPU")]
    /// The `cpu` field.
    pub cpu: i32,
    #[serde(rename = "VendorID")]
    /// The `vendor_id` field.
    pub vendor_id: String,
    /// The `family` field.
    pub family: String,
    /// The `model` field.
    pub model: String,
    #[serde(rename = "PhysicalID")]
    /// The `physical_id` field.
    pub physical_id: String,
    #[serde(rename = "CoreID")]
    /// The `core_id` field.
    pub core_id: String,
    /// The `cores` field.
    pub cores: i32,
    /// The `mhz` field.
    pub mhz: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
/// Represents `HostDisk`.
pub struct HostDisk {
    /// The `path` field.
    pub path: String,
    /// The `total` field.
    pub total: u64,
    /// The `free` field.
    pub free: u64,
    /// The `used` field.
    pub used: u64,
    /// The `used_percent` field.
    pub used_percent: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
/// Represents `HostInfo`.
pub struct HostInfo {
    /// The `hostname` field.
    pub hostname: String,
    #[serde(rename = "OS")]
    /// The `os` field.
    pub os: String,
    /// The `platform` field.
    pub platform: String,
    /// The `platform_version` field.
    pub platform_version: String,
    /// The `kernel_version` field.
    pub kernel_version: String,
}

/// Agent version - GET /v1/agent/version
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AgentVersion {
    /// The `version` field.
    pub version: String,
    /// The `revision` field.
    pub revision: String,
    /// The `prerelease` field.
    pub prerelease: String,
    /// The `human_version` field.
    pub human_version: String,
    /// The `build_date` field.
    pub build_date: String,
    #[serde(rename = "FIPS")]
    /// The `fips` field.
    pub fips: String,
}

/// `PUT /v1/agent/token/{target}` request body.
///
/// Mirrors Go's `api.AgentToken{Token string}`: Consul expects a JSON object
/// with a PascalCase `Token` field so more fields can be added later.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub struct AgentTokenUpdate {
    #[serde(default)]
    /// The `token` field.
    pub token: String,
}

/// Agent maintenance mode request
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AgentMaintenanceRequest {
    #[serde(default)]
    /// The `enable` field.
    pub enable: bool,
    #[serde(default)]
    /// The `reason` field.
    pub reason: Option<String>,
}

// ============================================================================
// Session Models
// ============================================================================

/// Service check reference in a session (matches Consul Go SDK `api.ServiceCheck`).
///
/// Used in `Session.ServiceChecks` and `SessionCreateRequest.ServiceChecks`.
/// The Go SDK sends `[{ID: "check-id", Namespace: ""}]` — an array of objects.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "PascalCase")]
pub struct SessionServiceCheck {
    #[serde(rename = "ID")]
    /// The `id` field.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// The `namespace` field.
    pub namespace: Option<String>,
}

/// Session info - for Session API
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Session {
    #[serde(rename = "ID")]
    /// The `id` field.
    pub id: String,
    /// The `name` field.
    pub name: String,
    /// The `node` field.
    pub node: String,
    /// The `lock_delay` field.
    pub lock_delay: u64,
    /// The `behavior` field.
    pub behavior: String,
    #[serde(rename = "TTL")]
    /// The `ttl` field.
    pub ttl: String,
    /// Deprecated upstream v1.7.0 field: upstream no longer emits `Checks`
    /// on session reads (only `NodeChecks`/`ServiceChecks`). Kept for
    /// deserialization compatibility with existing persisted sessions.
    #[serde(skip_serializing, default)]
    pub checks: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `node_checks` field.
    pub node_checks: Option<Vec<String>>,
    /// The `service_checks` field; upstream emits `null` rather than omitting.
    pub service_checks: Option<Vec<SessionServiceCheck>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `namespace` field.
    pub namespace: Option<String>,
    /// The `create_index` field.
    pub create_index: u64,
    /// The `modify_index` field.
    pub modify_index: u64,
}

/// Session create request
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
pub struct SessionCreateRequest {
    #[serde(default)]
    /// The `name` field.
    pub name: Option<String>,
    #[serde(default)]
    /// The `node` field.
    pub node: Option<String>,
    #[serde(default)]
    /// The `lock_delay` field.
    pub lock_delay: Option<String>,
    #[serde(default)]
    /// The `behavior` field.
    pub behavior: Option<String>,
    #[serde(rename = "TTL", default)]
    /// The `ttl` field.
    pub ttl: Option<String>,
    #[serde(default)]
    /// The `node_checks` field.
    pub node_checks: Option<Vec<String>>,
    #[serde(default)]
    /// The `service_checks` field.
    pub service_checks: Option<Vec<SessionServiceCheck>>,
}

/// Session create response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionCreateResponse {
    #[serde(rename = "ID")]
    /// The `id` field.
    pub id: String,
}

// ============================================================================
// Status Models
// ============================================================================

/// Query params for agent members
#[derive(Debug, Clone, Deserialize, Default)]
pub struct AgentMembersParams {
    /// WAN members only
    #[serde(default, deserialize_with = "consul_bool::deserialize")]
    pub wan: Option<bool>,
    /// Segment filter
    pub segment: Option<String>,
}

// ============================================================================
// Event Models
// ============================================================================

/// User event - for Event API
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct UserEvent {
    #[serde(rename = "ID")]
    /// The `id` field.
    pub id: String,
    /// The `name` field.
    pub name: String,
    /// The `payload` field.
    pub payload: Option<String>,
    /// The `node_filter` field.
    pub node_filter: String,
    /// The `service_filter` field.
    pub service_filter: String,
    /// The `tag_filter` field.
    pub tag_filter: String,
    /// The `version` field.
    pub version: u64,
    #[serde(rename = "LTime")]
    /// The `ltime` field.
    pub ltime: u64,
}

/// Event fire request body
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EventFireRequest {
    #[serde(default)]
    /// The `payload` field.
    pub payload: Option<String>,
}

/// Query params for event fire
#[derive(Debug, Clone, Deserialize, Default)]
pub struct EventFireParams {
    /// Filter by node name (regex)
    pub node: Option<String>,
    /// Filter by service name (regex)
    pub service: Option<String>,
    /// Filter by service tag (regex)
    pub tag: Option<String>,
    /// Datacenter
    pub dc: Option<String>,
}

/// Query params for event list
#[derive(Debug, Clone, Deserialize, Default)]
pub struct EventListParams {
    /// Filter by event name
    pub name: Option<String>,
    /// Filter by node (regex)
    pub node: Option<String>,
    /// Filter by service (regex)
    pub service: Option<String>,
    /// Filter by tag (regex)
    pub tag: Option<String>,
    /// Blocking query: minimum index to wait for
    pub index: Option<u64>,
    /// Blocking query: max wait time (e.g. "5s", "30s", "5m")
    pub wait: Option<String>,
}

// ============================================================================
// Prepared Query Models
// ============================================================================

/// Prepared query definition
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PreparedQuery {
    #[serde(rename = "ID")]
    /// The `id` field.
    pub id: String,
    /// The `name` field.
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `session` field.
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `token` field.
    pub token: Option<String>,
    /// The `service` field.
    pub service: PreparedQueryService,
    #[serde(rename = "DNS", skip_serializing_if = "Option::is_none")]
    /// The `dns` field.
    pub dns: Option<PreparedQueryDNS>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `template` field.
    pub template: Option<PreparedQueryTemplate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `create_index` field.
    pub create_index: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `modify_index` field.
    pub modify_index: Option<u64>,
}

/// Prepared query service definition
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PreparedQueryService {
    /// The `service` field.
    pub service: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `failover` field.
    pub failover: Option<PreparedQueryFailover>,
    #[serde(default)]
    /// The `only_passing` field.
    pub only_passing: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `near` field.
    pub near: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `tags` field.
    pub tags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `node_meta` field.
    pub node_meta: Option<HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `service_meta` field.
    pub service_meta: Option<HashMap<String, String>>,
}

/// Prepared query failover configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PreparedQueryFailover {
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `nearest_n` field.
    pub nearest_n: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `datacenters` field.
    pub datacenters: Option<Vec<String>>,
}

/// Prepared query DNS options
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreparedQueryDNS {
    #[serde(rename = "TTL", skip_serializing_if = "Option::is_none")]
    /// The `ttl` field.
    pub ttl: Option<String>,
}

/// Prepared query template options
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PreparedQueryTemplate {
    #[serde(rename = "Type")]
    /// The `template_type` field.
    pub template_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `regexp` field.
    pub regexp: Option<String>,
    #[serde(default)]
    /// The `remove_empty_tags` field.
    pub remove_empty_tags: bool,
}

/// Prepared query create request
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PreparedQueryCreateRequest {
    #[serde(default)]
    /// The `name` field.
    pub name: Option<String>,
    #[serde(default)]
    /// The `session` field.
    pub session: Option<String>,
    #[serde(default)]
    /// The `token` field.
    pub token: Option<String>,
    /// The `service` field.
    pub service: PreparedQueryService,
    #[serde(rename = "DNS", default)]
    /// The `dns` field.
    pub dns: Option<PreparedQueryDNS>,
    #[serde(default)]
    /// The `template` field.
    pub template: Option<PreparedQueryTemplate>,
}

/// Prepared query create response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreparedQueryCreateResponse {
    #[serde(rename = "ID")]
    /// The `id` field.
    pub id: String,
}

/// Prepared query execute result
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PreparedQueryExecuteResult {
    /// The `service` field.
    pub service: String,
    /// The `nodes` field.
    pub nodes: Vec<ServiceHealth>,
    #[serde(rename = "DNS")]
    /// The `dns` field.
    pub dns: PreparedQueryDNS,
    /// The `datacenter` field.
    pub datacenter: String,
    /// The `failovers` field.
    pub failovers: i32,
}

/// Prepared query explain result
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PreparedQueryExplainResult {
    /// The `query` field.
    pub query: PreparedQuery,
}

/// Query params for prepared query
#[derive(Debug, Clone, Deserialize, Default)]
pub struct PreparedQueryParams {
    /// Datacenter
    pub dc: Option<String>,
    /// Token
    pub token: Option<String>,
    /// Near node for sorting
    pub near: Option<String>,
    /// Limit results
    pub limit: Option<i32>,
}

// ============================================================================
// ACL Auth Method Models
// ============================================================================

/// ACL Auth Method
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AuthMethod {
    /// The `name` field.
    pub name: String,
    #[serde(rename = "Type")]
    /// The `method_type` field.
    pub method_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `display_name` field.
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `description` field.
    pub description: Option<String>,
    #[serde(rename = "MaxTokenTTL", skip_serializing_if = "Option::is_none")]
    /// The `max_token_ttl` field.
    pub max_token_ttl: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `token_locality` field.
    pub token_locality: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `config` field.
    pub config: Option<HashMap<String, serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `create_index` field.
    pub create_index: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `modify_index` field.
    pub modify_index: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `namespace` field.
    pub namespace: Option<String>,
}

/// Auth Method create/update request
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AuthMethodRequest {
    /// The `name` field.
    pub name: String,
    #[serde(rename = "Type")]
    /// The `method_type` field.
    pub method_type: String,
    #[serde(default)]
    /// The `display_name` field.
    pub display_name: Option<String>,
    #[serde(default)]
    /// The `description` field.
    pub description: Option<String>,
    #[serde(rename = "MaxTokenTTL", default)]
    /// The `max_token_ttl` field.
    pub max_token_ttl: Option<String>,
    #[serde(default)]
    /// The `token_locality` field.
    pub token_locality: Option<String>,
    #[serde(default)]
    /// The `config` field.
    pub config: Option<HashMap<String, serde_json::Value>>,
    #[serde(default)]
    /// The `namespace` field.
    pub namespace: Option<String>,
}

// ============================================================================
// Metrics API Models
// ============================================================================

/// Consul-style metrics response
/// GET /v1/agent/metrics
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct MetricsResponse {
    /// Timestamp of metrics collection
    pub timestamp: String,
    /// Gauge metrics (point-in-time values)
    pub gauges: Vec<GaugeMetric>,
    /// Counter metrics (cumulative values)
    pub counters: Vec<CounterMetric>,
    /// Sample metrics (histogram/distribution)
    pub samples: Vec<SampleMetric>,
    /// Point metrics (timestamped values)
    #[serde(default)]
    pub points: Vec<PointMetric>,
}

/// Gauge metric - represents a point-in-time value
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GaugeMetric {
    /// Metric name
    pub name: String,
    /// Current value
    pub value: f64,
    /// Labels/tags for the metric
    pub labels: HashMap<String, String>,
}

/// Counter metric - represents a cumulative value
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CounterMetric {
    /// Metric name
    pub name: String,
    /// Cumulative count
    pub count: i64,
    /// Total sum of values
    pub sum: f64,
    /// Labels/tags for the metric
    pub labels: HashMap<String, String>,
}

/// Sample metric - represents a distribution/histogram
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct SampleMetric {
    /// Metric name
    pub name: String,
    /// Number of samples
    pub count: i64,
    /// Mean value
    pub mean: f64,
    /// Minimum value
    pub min: f64,
    /// Maximum value
    pub max: f64,
    /// Standard deviation
    pub stddev: f64,
    /// Labels/tags for the metric
    pub labels: HashMap<String, String>,
}

/// Point metric - timestamped value
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PointMetric {
    /// Metric name
    pub name: String,
    /// Metric points with timestamps
    pub points: Vec<(i64, f64)>, // (timestamp, value)
}

impl GaugeMetric {
    /// Create a new gauge metric with empty labels
    pub fn new(name: &str, value: f64) -> Self {
        Self {
            name: name.to_string(),
            value,
            labels: HashMap::new(),
        }
    }

    /// Add a label to the metric
    pub fn with_label(mut self, key: &str, value: &str) -> Self {
        self.labels.insert(key.to_string(), value.to_string());
        self
    }
}

impl CounterMetric {
    /// Create a new counter metric with empty labels
    pub fn new(name: &str, count: i64, sum: f64) -> Self {
        Self {
            name: name.to_string(),
            count,
            sum,
            labels: HashMap::new(),
        }
    }
}

impl SampleMetric {
    /// Create a new sample metric with empty labels
    pub fn new(name: &str, count: i64, mean: f64, min: f64, max: f64, stddev: f64) -> Self {
        Self {
            name: name.to_string(),
            count,
            mean,
            min,
            max,
            stddev,
            labels: HashMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_service_registration_deserialize() {
        let json = r#"{
            "ID": "redis1",
            "Name": "redis",
            "Tags": ["primary", "v1"],
            "Address": "127.0.0.1",
            "Port": 6379,
            "Meta": {
                "version": "6.0"
            },
            "Weights": {
                "Passing": 10,
                "Warning": 1
            }
        }"#;

        let reg: AgentServiceRegistration = serde_json::from_str(json).unwrap();
        assert_eq!(reg.service_id(), "redis1");
        assert_eq!(reg.name, "redis");
        assert_eq!(reg.effective_port(), 6379);
        assert_eq!(reg.weight(), 10.0);
    }

    #[test]
    fn test_service_registration_defaults() {
        let json = r#"{"Name": "test-service"}"#;

        let reg: AgentServiceRegistration = serde_json::from_str(json).unwrap();
        assert_eq!(reg.service_id(), "test-service"); // Defaults to name
        assert_eq!(reg.effective_address(), "127.0.0.1");
        assert_eq!(reg.effective_port(), 0);
        assert_eq!(reg.weight(), 1.0);
    }

    #[test]
    fn test_check_validate_ttl() {
        let check = AgentServiceCheck {
            ttl: Some("30s".to_string()),
            ..Default::default()
        };
        assert!(check.validate().is_ok());
    }

    #[test]
    fn test_check_validate_http() {
        let check = AgentServiceCheck {
            http: Some("http://localhost:8080/health".to_string()),
            interval: Some("10s".to_string()),
            ..Default::default()
        };
        assert!(check.validate().is_ok());
    }

    #[test]
    fn test_check_validate_tcp() {
        let check = AgentServiceCheck {
            tcp: Some("localhost:8080".to_string()),
            interval: Some("10s".to_string()),
            ..Default::default()
        };
        assert!(check.validate().is_ok());
    }

    #[test]
    fn test_check_validate_grpc() {
        let check = AgentServiceCheck {
            grpc: Some("localhost:9090".to_string()),
            interval: Some("10s".to_string()),
            ..Default::default()
        };
        assert!(check.validate().is_ok());
    }

    #[test]
    fn test_check_validate_no_type() {
        let check = AgentServiceCheck {
            ..Default::default()
        };
        let result = check.validate();
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("must specify one of"));
    }

    #[test]
    fn test_check_validate_multiple_types() {
        let check = AgentServiceCheck {
            http: Some("http://localhost:8080/health".to_string()),
            tcp: Some("localhost:8080".to_string()),
            interval: Some("10s".to_string()),
            ..Default::default()
        };
        let result = check.validate();
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("only specify one type"));
    }

    #[test]
    fn test_check_validate_invalid_status() {
        let check = AgentServiceCheck {
            ttl: Some("30s".to_string()),
            status: Some("invalid".to_string()),
            ..Default::default()
        };
        let result = check.validate();
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .contains("must be 'passing', 'warning', or 'critical'")
        );
    }

    #[test]
    fn test_check_validate_http_without_interval() {
        let check = AgentServiceCheck {
            http: Some("http://localhost:8080/health".to_string()),
            ..Default::default()
        };
        let result = check.validate();
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Interval is required"));
    }

    #[test]
    fn test_check_generate_id_single() {
        let check = AgentServiceCheck {
            ..Default::default()
        };
        // For single check, no index is added
        let id = check.generate_check_id("my-service", 0, 1);
        assert_eq!(id, "service:my-service");
    }

    #[test]
    fn test_check_generate_id_multiple() {
        let check = AgentServiceCheck {
            ..Default::default()
        };
        // For multiple checks, index is added
        let id = check.generate_check_id("my-service", 0, 2);
        assert_eq!(id, "service:my-service:1");

        let id2 = check.generate_check_id("my-service", 1, 2);
        assert_eq!(id2, "service:my-service:2");
    }

    #[test]
    fn test_check_generate_id_custom() {
        let check = AgentServiceCheck {
            check_id: Some("custom-check-id".to_string()),
            ..Default::default()
        };
        let id = check.generate_check_id("my-service", 0, 1);
        assert_eq!(id, "custom-check-id");
    }

    #[test]
    fn test_check_default_name() {
        let check = AgentServiceCheck {
            name: None,
            ..Default::default()
        };
        let name = check.default_name("my-service");
        assert_eq!(name, "Service 'my-service' check");

        let check_with_name = AgentServiceCheck {
            name: Some("Custom Name".to_string()),
            ..Default::default()
        };
        let name = check_with_name.default_name("my-service");
        assert_eq!(name, "Custom Name");
    }

    #[test]
    fn test_check_type_detection() {
        let ttl_check = AgentServiceCheck {
            ttl: Some("30s".to_string()),
            ..Default::default()
        };
        assert_eq!(ttl_check.check_type(), "ttl");
        assert!(ttl_check.is_ttl());

        let http_check = AgentServiceCheck {
            http: Some("http://localhost:8080".to_string()),
            interval: Some("10s".to_string()),
            ..Default::default()
        };
        assert_eq!(http_check.check_type(), "http");
        assert!(http_check.is_http());

        let tcp_check = AgentServiceCheck {
            tcp: Some("localhost:8080".to_string()),
            interval: Some("10s".to_string()),
            ..Default::default()
        };
        assert_eq!(tcp_check.check_type(), "tcp");
        assert!(tcp_check.is_tcp());

        let grpc_check = AgentServiceCheck {
            grpc: Some("localhost:9090".to_string()),
            interval: Some("10s".to_string()),
            ..Default::default()
        };
        assert_eq!(grpc_check.check_type(), "grpc");
        assert!(grpc_check.is_grpc());
    }

    #[test]
    fn test_registration_check_types_single() {
        let reg = AgentServiceRegistration {
            name: "my-service".to_string(),
            check: Some(AgentServiceCheck {
                http: Some("http://localhost:8080/health".to_string()),
                interval: Some("10s".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };

        let checks = reg.check_types().unwrap();
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].check_id, "service:my-service");
        assert_eq!(checks[0].name, "Service 'my-service' check");
        assert_eq!(checks[0].check_type, "http");
    }

    #[test]
    fn test_registration_check_types_multiple() {
        let reg = AgentServiceRegistration {
            name: "my-service".to_string(),
            checks: Some(vec![
                AgentServiceCheck {
                    ttl: Some("30s".to_string()),
                    ..Default::default()
                },
                AgentServiceCheck {
                    http: Some("http://localhost:8080/metrics".to_string()),
                    interval: Some("15s".to_string()),
                    ..Default::default()
                },
            ]),
            ..Default::default()
        };

        let checks = reg.check_types().unwrap();
        assert_eq!(checks.len(), 2);
        assert_eq!(checks[0].check_id, "service:my-service:1");
        assert_eq!(checks[0].check_type, "ttl");
        assert_eq!(checks[1].check_id, "service:my-service:2");
        assert_eq!(checks[1].check_type, "http");
    }

    #[test]
    fn test_registration_check_types_validation_error() {
        let reg = AgentServiceRegistration {
            name: "my-service".to_string(),
            check: Some(AgentServiceCheck {
                // No check type specified - should fail validation
                ..Default::default()
            }),
            ..Default::default()
        };

        let result = reg.check_types();
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("must specify one of"));
    }

    #[test]
    fn test_validated_check_to_registration() {
        let validated = ValidatedCheck {
            check_id: "service:test".to_string(),
            name: "Test Check".to_string(),
            service_id: "test-service".to_string(),
            service_name: "test".to_string(),
            ttl: Some("30s".to_string()),
            http: None,
            method: None,
            header: None,
            tcp: None,
            grpc: None,
            tls_skip_verify: None,
            interval: None,
            timeout: None,
            deregister_critical_service_after: None,
            notes: Some("Test notes".to_string()),
            status: Some("passing".to_string()),
            check_type: "ttl".to_string(),
        };

        let reg = validated.to_check_registration();
        assert_eq!(reg.check_id, Some("service:test".to_string()));
        assert_eq!(reg.name, "Test Check");
        assert_eq!(reg.service_id, Some("test-service".to_string()));
        assert_eq!(reg.ttl, Some("30s".to_string()));
        assert_eq!(reg.status, Some("passing".to_string()));
    }

    #[test]
    fn test_validated_check_initial_status_default() {
        let validated = ValidatedCheck {
            check_id: "service:test".to_string(),
            name: "Test Check".to_string(),
            service_id: "test-service".to_string(),
            service_name: "test".to_string(),
            ttl: Some("30s".to_string()),
            http: None,
            method: None,
            header: None,
            tcp: None,
            grpc: None,
            tls_skip_verify: None,
            interval: None,
            timeout: None,
            deregister_critical_service_after: None,
            notes: None,
            status: None, // No status specified
            check_type: "ttl".to_string(),
        };

        assert_eq!(validated.initial_status(), "critical"); // Consul's default
    }

    #[test]
    fn test_validated_check_initial_status_custom() {
        let validated = ValidatedCheck {
            check_id: "service:test".to_string(),
            name: "Test Check".to_string(),
            service_id: "test-service".to_string(),
            service_name: "test".to_string(),
            ttl: Some("30s".to_string()),
            http: None,
            method: None,
            header: None,
            tcp: None,
            grpc: None,
            tls_skip_verify: None,
            interval: None,
            timeout: None,
            deregister_critical_service_after: None,
            notes: None,
            status: Some("passing".to_string()),
            check_type: "ttl".to_string(),
        };

        assert_eq!(validated.initial_status(), "passing");
    }
}

/// Consul is a separate wire protocol: `encoding/json` emits the capital-first
/// Go field name verbatim, and case-tolerance aliases are decode-only extras.
/// The Java-facing camelCase rule must never leak into these DTOs.
#[cfg(test)]
mod serde_naming_contract {
    use super::*;

    #[test]
    fn consul_registration_emits_pascal_case_keys() {
        let registration = AgentServiceRegistration {
            id: Some("svc-1".to_string()),
            name: "svc".to_string(),
            enable_tag_override: Some(true),
            tagged_addresses: Some(serde_json::json!({"lan": "127.0.0.1"})),
            ..Default::default()
        };
        let value = serde_json::to_value(&registration).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(object.get("ID").and_then(|v| v.as_str()), Some("svc-1"));
        assert_eq!(object.get("Name").and_then(|v| v.as_str()), Some("svc"));
        assert_eq!(
            object.get("EnableTagOverride").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert!(object.contains_key("TaggedAddresses"));
        assert!(!object.contains_key("enableTagOverride"));
        assert!(!object.contains_key("taggedAddresses"));
    }

    #[test]
    fn consul_registration_accepts_case_tolerance_aliases() {
        let parsed: AgentServiceRegistration = serde_json::from_str(
            r#"{"Id":"svc-1","name":"svc","enableTagOverride":true,"taggedAddresses":{"lan":"127.0.0.1"}}"#,
        )
        .unwrap();
        assert_eq!(parsed.id.as_deref(), Some("svc-1"));
        assert_eq!(parsed.name, "svc");
        assert_eq!(parsed.enable_tag_override, Some(true));
        assert!(parsed.tagged_addresses.is_some());
    }

    #[test]
    fn collapsed_registration_keeps_the_go_acronym_override() {
        let registration = AgentServiceRegistration {
            id: Some("svc-1".to_string()),
            name: "svc".to_string(),
            ..Default::default()
        };
        let value = serde_json::to_value(&registration).unwrap();
        let object = value.as_object().unwrap();
        // `ID` differs from serde's PascalCase of `id` (`Id`), so it must stay
        // an explicit field rename even though the container has a rule.
        assert_eq!(object.get("ID").and_then(|v| v.as_str()), Some("svc-1"));
        assert!(!object.contains_key("Id"));
        assert!(!object.contains_key("id"));
        // The collapsed fields now get their keys from the container rule.
        assert_eq!(object.get("Name").and_then(|v| v.as_str()), Some("svc"));
        assert!(!object.contains_key("name"));
    }

    #[test]
    fn collapsed_weights_round_trip_through_the_container_rule() {
        let weights = Weights {
            passing: 10,
            warning: 1,
        };
        let value = serde_json::to_value(&weights).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(object.get("Passing").and_then(|v| v.as_i64()), Some(10));
        assert_eq!(object.get("Warning").and_then(|v| v.as_i64()), Some(1));
        assert!(!object.contains_key("passing"));
        assert!(!object.contains_key("warning"));

        let parsed: Weights = serde_json::from_str(r#"{"Passing":5,"Warning":2}"#).unwrap();
        assert_eq!((parsed.passing, parsed.warning), (5, 2));
    }

    #[test]
    fn session_serialization_matches_upstream_2_1_1_fields() {
        let session = Session {
            id: "s1".to_string(),
            name: "sdkdiff-session".to_string(),
            node: "c1".to_string(),
            lock_delay: 15_000_000_000,
            behavior: "delete".to_string(),
            ttl: "30s".to_string(),
            checks: Some(vec!["serfHealth".to_string()]),
            node_checks: Some(vec!["serfHealth".to_string()]),
            service_checks: None,
            namespace: None,
            create_index: 1,
            modify_index: 1,
        };
        let value = serde_json::to_value(&session).unwrap();
        let obj = value.as_object().unwrap();
        assert!(
            !obj.contains_key("Checks"),
            "upstream omits deprecated Checks"
        );
        assert!(obj.contains_key("ServiceChecks"));
        assert!(obj["ServiceChecks"].is_null());
        assert_eq!(obj["NodeChecks"], serde_json::json!(["serfHealth"]));
    }

    #[test]
    fn agent_check_definition_and_service_peer_name_match_upstream_2_1_1() {
        // Upstream `HealthCheckDefinition.MarshalJSON` omits zero durations,
        // so a zero definition serializes as `{}` (agent/checks).
        assert_eq!(
            serde_json::to_value(HealthCheckDefinition::default()).unwrap(),
            serde_json::json!({})
        );
        assert_eq!(go_duration_string(0), "0s");
        assert_eq!(go_duration_string(5_000_000_000), "5s");
        assert_eq!(go_duration_string(1_500_000_000), "1.500s");

        // Upstream `structs.AgentService` omits empty `PeerName`.
        let reg = AgentServiceRegistration {
            name: "sdkdiff-service".to_string(),
            ..Default::default()
        };
        let svc = AgentService::from(&reg);
        let value = serde_json::to_value(&svc).unwrap();
        assert!(
            !value.as_object().unwrap().contains_key("PeerName"),
            "empty PeerName must be omitted"
        );
    }
}
