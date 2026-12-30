// Consul ACL (Access Control List) implementation
// Provides token-based authentication and authorization for Consul API endpoints
// Supports both in-memory storage and persistent storage via ConfigService

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::RwLock;

use actix_web::{HttpRequest, HttpResponse, web};
use base64::Engine;
use moka::sync::Cache;
use rocksdb::DB;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tracing::{debug, error, info, warn};

use crate::acl_selector::{SelectorContext, matches_selector, validate_selector};
use crate::acl_store::AclStore;
use crate::consul_meta::{ConsulResponseMeta, consul_ok};
use crate::index_provider::{ConsulIndexProvider, ConsulTable};
use crate::model::{ConsulDatacenterConfig, ConsulError, ConsulErrorBody};
use crate::raft::{ConsulRaftRequest, ConsulRaftWriter};

// ACL Token header name
/// The `X_CONSUL_TOKEN` constant.
pub const X_CONSUL_TOKEN: &str = "X-Consul-Token";
/// The `CONSUL_TOKEN_QUERY` constant.
pub const CONSUL_TOKEN_QUERY: &str = "token";
/// Well-known accessor ID for the bootstrap management token
pub const BOOTSTRAP_ACCESSOR_ID: &str = "00000000-0000-0000-0000-000000000001";
/// Well-known accessor ID for Consul's anonymous token.
pub const ANONYMOUS_ACCESSOR_ID: &str = "00000000-0000-0000-0000-000000000002";
/// Well-known secret ID for Consul's anonymous token.
pub const ANONYMOUS_SECRET: &str = "anonymous";
/// Placeholder returned instead of secrets when the caller lacks `acl:write`.
/// Matches upstream `aclfilter.RedactedToken`.
pub const ACL_REDACTED_SECRET: &str = "<hidden>";

/// Upstream Consul marshals Go `time.Time` as RFC3339Nano in UTC (`Z` suffix).
fn go_rfc3339_nano() -> String {
    batata_common::datetime::rfc3339_z(
        batata_common::datetime::Utc::now(),
        batata_common::datetime::Precision::Auto,
    )
}

/// Canonical agent ACL token targets for `PUT /v1/agent/token/{target}`.
///
/// Mirrors the target switch in Consul's `agent/agent_endpoint.go:AgentToken`.
pub const AGENT_TOKEN_TARGETS: &[&str] = &[
    "default",
    "agent",
    "agent_recovery",
    "replication",
    "config_file_service_registration",
    "dns",
];

/// Resolve a wire target (including legacy aliases) to its canonical name.
///
/// Returns `None` for unknown targets, which Consul rejects with 404.
pub fn canonical_agent_token_target(target: &str) -> Option<&'static str> {
    match target {
        "acl_token" | "default" => Some("default"),
        "acl_agent_token" | "agent" => Some("agent"),
        "acl_agent_master_token" | "agent_master" | "agent_recovery" => Some("agent_recovery"),
        "acl_replication_token" | "replication" => Some("replication"),
        "config_file_service_registration" => Some("config_file_service_registration"),
        "dns_token" | "dns" => Some("dns"),
        _ => None,
    }
}

// Cache for validated tokens (60-second TTL, cluster-safe default)
static TOKEN_CACHE: LazyLock<Cache<String, AclToken>> = LazyLock::new(|| {
    Cache::builder()
        .time_to_live(Duration::from_secs(60))
        .max_capacity(10_000)
        .build()
});

// Cache for parsed policy rules (avoids re-parsing rule strings on every authorize() call)
// Key: policy_id, Value: parsed rules. Invalidated by TTL when policy is updated.
static PARSED_RULES_CACHE: LazyLock<Cache<String, ParsedRules>> = LazyLock::new(|| {
    Cache::builder()
        .time_to_live(Duration::from_secs(60))
        .max_capacity(1_000)
        .build()
});

// Cache for policy lookups (avoids double/triple RocksDB reads on name-based lookups)
static POLICY_CACHE: LazyLock<Cache<String, AclPolicy>> = LazyLock::new(|| {
    Cache::builder()
        .time_to_live(Duration::from_secs(30))
        .max_capacity(1_000)
        .build()
});

/// Clear every ACL cache.
///
/// Called by the Consul Raft apply hook whenever a committed ACL write
/// (token/policy/role/auth-method/binding-rule set or delete) lands on
/// the local node, so followers see policy changes immediately instead
/// of waiting up to 60 s for the moka TTL to expire.
///
/// This is a blunt invalidation — it clears all entries in all three
/// caches rather than trying to identify which specific token/policy
/// changed. The cost is one cold-read per active token/policy after the
/// apply, which is cheap compared to the correctness hazard of stale
/// authorization decisions. Consul itself also rebuilds the full cache
/// on ACL change notifications.
pub fn invalidate_all_caches() {
    TOKEN_CACHE.invalidate_all();
    PARSED_RULES_CACHE.invalidate_all();
    POLICY_CACHE.invalidate_all();
    tracing::debug!("ACL caches invalidated (token + parsed_rules + policy)");
}

/// Expanded ACL token with resolved policies and roles
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AclTokenExpanded {
    /// The `expanded_policies` field.
    pub expanded_policies: Vec<AclPolicy>,
    /// The `expanded_roles` field.
    pub expanded_roles: Vec<AclRole>,
    #[serde(flatten)]
    /// The `token` field.
    pub token: AclToken,
}

/// ACL Token structure
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AclToken {
    /// Optional human-readable token name; upstream omits it when empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The `accessor_id` field.
    #[serde(rename = "AccessorID")]
    pub accessor_id: String,
    #[serde(skip_serializing_if = "Option::is_none", rename = "SecretID")]
    /// The `secret_id` field.
    pub secret_id: Option<String>,
    /// The `description` field.
    pub description: String,
    /// The `policies` field.
    pub policies: Vec<PolicyLink>,
    /// The `roles` field.
    pub roles: Vec<RoleLink>,
    /// Service identities granted by auth-method binding rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_identities: Option<Vec<ServiceIdentity>>,
    /// Node identities granted by auth-method binding rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_identities: Option<Vec<NodeIdentity>>,
    /// Templated policies granted by auth-method binding rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub templated_policies: Option<Vec<TemplatedPolicyLink>>,
    /// The `local` field.
    pub local: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `expiration_time` field.
    pub expiration_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "ExpirationTTL")]
    /// The `expiration_ttl` field.
    pub expiration_ttl: Option<u64>,
    /// The `create_time` field.
    pub create_time: String,
    /// The `modify_time` field.
    pub modify_time: String,
}

/// Policy link in token
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PolicyLink {
    #[serde(rename = "ID", default)]
    /// The `id` field.
    pub id: String,
    #[serde(default)]
    /// The `name` field.
    pub name: String,
}

/// Role link in token
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RoleLink {
    #[serde(rename = "ID", default)]
    /// The `id` field.
    pub id: String,
    #[serde(default)]
    /// The `name` field.
    pub name: String,
}

/// ACL Policy structure
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AclPolicy {
    #[serde(rename = "ID")]
    /// The `id` field.
    pub id: String,
    /// The `name` field.
    pub name: String,
    /// The `description` field.
    pub description: String,
    /// The `rules` field.
    pub rules: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `datacenters` field.
    pub datacenters: Option<Vec<String>>,
    /// The `create_time` field.
    pub create_time: String,
    /// The `modify_time` field.
    pub modify_time: String,
}

/// Upstream `structs.ACLPolicyListStub` (`agent/structs/acl.go`): the list
/// endpoint returns policy stubs without `Rules` or timestamp fields.
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct AclPolicyListStub {
    /// Policy ID.
    #[serde(rename = "ID")]
    pub id: String,
    /// Policy name.
    pub name: String,
    /// Policy description.
    pub description: String,
    /// Optional datacenter scope.
    pub datacenters: Option<Vec<String>>,
}

impl From<AclPolicy> for AclPolicyListStub {
    fn from(policy: AclPolicy) -> Self {
        Self {
            id: policy.id,
            name: policy.name,
            description: policy.description,
            datacenters: policy.datacenters,
        }
    }
}

/// Upstream `structs.ACLTokenListStub` (`agent/structs/acl.go`): the list
/// endpoint keeps `Name` and `CreateTime` while omitting `ModifyTime` and
/// empty `Roles`/`Policies`.
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct AclTokenListStub {
    /// Optional token name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Accessor ID.
    #[serde(rename = "AccessorID")]
    pub accessor_id: String,
    /// Secret ID, or upstream redaction marker.
    #[serde(rename = "SecretID")]
    pub secret_id: String,
    /// Token description.
    pub description: String,
    /// Attached policy links.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub policies: Vec<PolicyLink>,
    /// Attached role links.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<RoleLink>,
    /// Whether the token is local to this datacenter.
    pub local: bool,
    /// Optional expiration timestamp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiration_time: Option<String>,
    /// Creation timestamp.
    pub create_time: String,
}

impl From<AclToken> for AclTokenListStub {
    fn from(token: AclToken) -> Self {
        Self {
            name: token.name.filter(|s| !s.is_empty()),
            accessor_id: token.accessor_id,
            secret_id: token.secret_id.unwrap_or_default(),
            description: token.description,
            policies: token.policies,
            roles: token.roles,
            local: token.local,
            expiration_time: token.expiration_time,
            create_time: token.create_time,
        }
    }
}

/// ACL Role structure
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AclRole {
    #[serde(rename = "ID")]
    /// The `id` field.
    pub id: String,
    /// The `name` field.
    pub name: String,
    /// The `description` field.
    pub description: String,
    /// The `policies` field.
    pub policies: Vec<PolicyLink>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `service_identities` field.
    pub service_identities: Option<Vec<ServiceIdentity>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `node_identities` field.
    pub node_identities: Option<Vec<NodeIdentity>>,
    /// The `create_time` field.
    pub create_time: String,
    /// The `modify_time` field.
    pub modify_time: String,
}

/// Service identity for role
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ServiceIdentity {
    /// The `service_name` field.
    pub service_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `datacenters` field.
    pub datacenters: Option<Vec<String>>,
}

/// Node identity for role
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct NodeIdentity {
    /// The `node_name` field.
    pub node_name: String,
    /// The `datacenter` field.
    pub datacenter: String,
}

/// ACL Auth Method structure
#[derive(Clone, Debug, Serialize, Deserialize)]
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
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `max_token_ttl` field.
    pub max_token_ttl: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `token_locality` field.
    pub token_locality: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `config` field.
    pub config: Option<HashMap<String, serde_json::Value>>,
    /// The `create_index` field.
    pub create_index: u64,
    /// The `modify_index` field.
    pub modify_index: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `namespace` field.
    pub namespace: Option<String>,
}

/// Parsed ACL rules for authorization checks.
///
/// Exact and prefix rules are kept in the same vec but tagged by
/// `ResourceRule::exact`; authorization follows Consul's two-level semantics:
/// merge all policies per rule key, then prefer exact over longest prefix.
#[derive(Clone, Debug, Default)]
pub struct ParsedRules {
    /// The `agent_rules` field.
    pub agent_rules: Vec<ResourceRule>,
    /// The `key_rules` field.
    pub key_rules: Vec<ResourceRule>,
    /// The `node_rules` field.
    pub node_rules: Vec<ResourceRule>,
    /// The `service_rules` field.
    pub service_rules: Vec<ResourceRule>,
    /// The `session_rules` field.
    pub session_rules: Vec<ResourceRule>,
    /// The `query_rules` field.
    pub query_rules: Vec<ResourceRule>,
    /// The `event_rules` field.
    pub event_rules: Vec<ResourceRule>,
    /// The `identity_rules` field.
    pub identity_rules: Vec<ResourceRule>,
    /// Scalar `operator = "..."`.
    pub operator_rules: Vec<ResourceRule>,
    /// Scalar `keyring = "..."`.
    pub keyring_rules: Vec<ResourceRule>,
    /// Scalar `mesh = "..."`.
    pub mesh_rules: Vec<ResourceRule>,
    /// Scalar `peering = "..."`.
    pub peering_rules: Vec<ResourceRule>,
    /// Scalar `namespace = "..."`.
    pub namespace_rules: Vec<ResourceRule>,
    /// ACL administration rules (`acl = "write"` / `acl = "read"`).
    /// Guards `/v1/acl/**` control-plane endpoints.
    pub acl_rules: Vec<ResourceRule>,
    /// Policy strings that are not valid Consul access levels.
    pub invalid_policy_values: Vec<String>,
}

/// Single resource rule
#[derive(Clone, Debug)]
pub struct ResourceRule {
    /// The `prefix` field.
    pub prefix: String,
    /// The `policy` field.
    pub policy: RulePolicy,
    /// Whether this is an exact match (true) or prefix match (false).
    pub exact: bool,
}

/// Rule policy type, matching upstream Consul's four access levels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RulePolicy {
    /// Explicit denial; wins over other policies on the same rule key.
    Deny,
    /// Read-only access.
    Read,
    /// Read + list access (Consul's `list` policy).
    List,
    /// Read + list + write access.
    Write,
}

impl RulePolicy {
    /// Parse an access level using upstream's exact vocabulary.
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "deny" => Ok(Self::Deny),
            "read" => Ok(Self::Read),
            "list" => Ok(Self::List),
            "write" => Ok(Self::Write),
            other => Err(format!("{:?} is not a valid access level", other)),
        }
    }

    /// Parse the configurable default policy (`allow` maps to full access).
    pub fn parse_default(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "allow" => Ok(Self::Write),
            "deny" => Ok(Self::Deny),
            other => Self::parse(other),
        }
    }

    /// Upstream precedence among two rules with the same key:
    /// `deny > write > list > read`.
    pub fn precedence(self) -> u8 {
        match self {
            Self::Deny => 4,
            Self::Write => 3,
            Self::List => 2,
            Self::Read => 1,
        }
    }

    /// Choose the winning policy for one rule key across all linked policies.
    pub fn stronger(self, other: Self) -> Self {
        if self.precedence() >= other.precedence() {
            self
        } else {
            other
        }
    }

    /// Read access is granted by read, list and write.
    pub fn allows_read(self) -> bool {
        matches!(self, Self::Read | Self::List | Self::Write)
    }

    /// List access is granted by list and write.
    pub fn allows_list(self) -> bool {
        matches!(self, Self::List | Self::Write)
    }

    /// Write access is granted only by write.
    pub fn allows_write(self) -> bool {
        matches!(self, Self::Write)
    }
}

impl std::str::FromStr for RulePolicy {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        // Lenient fallback preserves callers that historically treated an
        // unknown policy as deny; rule validation uses `parse()` to reject it.
        Ok(Self::parse(s).unwrap_or(Self::Deny))
    }
}

/// Resource types for authorization
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResourceType {
    /// The `Agent` variant.
    Agent,
    /// The `Key` variant.
    Key,
    /// The `Keyring` variant.
    Keyring,
    /// The `Node` variant.
    Node,
    /// The `Operator` variant.
    Operator,
    /// The `Service` variant.
    Service,
    /// The `Session` variant.
    Session,
    /// The `Query` variant.
    Query,
    /// The `Event` variant.
    Event,
    /// The `Identity` variant.
    Identity,
    /// The `Namespace` variant.
    Namespace,
    /// The `Peering` variant.
    Peering,
    /// The `Mesh` variant.
    Mesh,
    /// ACL control-plane administration (token/policy/role CRUD).
    Acl,
}

/// Access level required by an operation, mirroring upstream AccessLevel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessLevel {
    /// Read a single object.
    Read,
    /// List objects (implies read).
    List,
    /// Create/update/delete.
    Write,
}

/// ACL authorization result
#[derive(Clone, Debug)]
pub struct AuthzResult {
    /// The `allowed` field.
    pub allowed: bool,
    /// The `reason` field.
    pub reason: String,
}

impl AuthzResult {
    /// The `allowed` associated function.
    pub fn allowed() -> Self {
        Self {
            allowed: true,
            reason: String::new(),
        }
    }

    /// The `denied` associated function.
    pub fn denied(reason: &str) -> Self {
        Self {
            allowed: false,
            reason: reason.to_string(),
        }
    }
}

/// Per-request ACL filter for Consul list endpoints.
///
/// Upstream Consul enforces ACLs per result element on list endpoints (see
/// `agent/structs/aclfilter/filter.go`): each node/service/key/session/check is
/// kept only when the resolved token has `Read` access to that specific name.
/// When at least one element is dropped, the HTTP layer emits
/// `X-Consul-Results-Filtered-By-ACLs: true`; the header is suppressed for
/// anonymous requests (`maskResultsFilteredByACLs` in `agent/consul/rpc.go`).
///
/// This replaces the previous blanket allow/deny gate on list endpoints, so a
/// token that may read only a subset no longer receives 403 for the whole
/// request — it receives the subset it is allowed to see.
pub struct ListAclFilter<'a> {
    acl: &'a AclService,
    enabled: bool,
    token: Option<AclToken>,
    removed: bool,
    anonymous: bool,
    invalid: bool,
}

impl<'a> ListAclFilter<'a> {
    /// Resolve the request token once and build a per-element filter.
    ///
    /// Token precedence matches [`AclService::resolve_request_token`]. When no
    /// token is supplied the anonymous token is used, mirroring upstream's
    /// `ResolveToken("")`. An explicitly supplied but unknown/expired token is
    /// flagged invalid so callers can fail closed with 403.
    pub async fn new(acl: &'a AclService, req: &HttpRequest) -> Self {
        if !acl.is_enabled() {
            return Self {
                acl,
                enabled: false,
                token: None,
                removed: false,
                anonymous: false,
                invalid: false,
            };
        }
        let supplied = AclService::extract_token(req)
            .or_else(|| acl.agent_token("default").filter(|t| !t.is_empty()));
        let token = match &supplied {
            Some(secret) => acl.get_token(secret).await,
            None => acl.get_token(ANONYMOUS_SECRET).await,
        };
        let invalid = supplied.is_some() && token.is_none();
        let anonymous = token
            .as_ref()
            .map(|t| {
                t.accessor_id == ANONYMOUS_ACCESSOR_ID
                    || t.secret_id.as_deref() == Some(ANONYMOUS_SECRET)
            })
            .unwrap_or(true);
        Self {
            acl,
            enabled: true,
            token,
            removed: false,
            anonymous,
            invalid,
        }
    }

    /// True when an explicitly supplied token is unknown or expired; list
    /// handlers must reject such requests with 403 (upstream ResolveToken error).
    pub fn invalid_token(&self) -> bool {
        self.invalid
    }

    /// True when per-element ACL filtering is active.
    pub fn active(&self) -> bool {
        self.enabled
    }

    /// Check `Read` access for a single result element.
    pub async fn allows(&self, resource: ResourceType, name: &str) -> bool {
        self.allows_at(resource, name, AccessLevel::Read).await
    }

    /// Check an explicit access level for a single result element. Used by
    /// endpoints whose filter semantics differ from plain read (e.g. upstream
    /// prepared-query filtering checks `acl:write` for management tokens).
    pub async fn allows_at(&self, resource: ResourceType, name: &str, access: AccessLevel) -> bool {
        if !self.enabled {
            return true;
        }
        match &self.token {
            Some(token) => {
                self.acl
                    .authorize_with_level(token, resource, name, access)
                    .await
                    .allowed
            }
            None => false,
        }
    }

    /// Retain vector elements the token may read, tracking whether any were
    /// dropped so the response header can be set.
    pub async fn retain_vec<T, F>(&mut self, items: &mut Vec<T>, resource: ResourceType, name: F)
    where
        F: Fn(&T) -> &str,
    {
        if !self.enabled {
            return;
        }
        let mut kept = Vec::with_capacity(items.len());
        for item in items.drain(..) {
            if self.allows(resource.clone(), name(&item)).await {
                kept.push(item);
            } else {
                self.removed = true;
            }
        }
        *items = kept;
    }

    /// Record that at least one element was removed by a caller-driven filter
    /// (for endpoints whose result shape is not handled by `retain_vec`/`retain_map`).
    pub fn mark_removed(&mut self) {
        self.removed = true;
    }

    /// Retain hash-map entries the token may read (map key = resource name).
    pub async fn retain_map<V>(&mut self, items: &mut HashMap<String, V>, resource: ResourceType) {
        self.retain_map_by(items, resource, |name, _| name.to_string())
            .await;
    }

    /// Retain hash-map entries by a resource name derived from key/value.
    /// Used when the map key is not the ACL resource name (e.g. agent services
    /// are keyed by service ID but authorized by service name).
    pub async fn retain_map_by<V, F>(
        &mut self,
        items: &mut HashMap<String, V>,
        resource: ResourceType,
        name: F,
    ) where
        F: Fn(&str, &V) -> String,
    {
        if !self.enabled {
            return;
        }
        let mut kept = HashMap::with_capacity(items.len());
        for (k, v) in items.drain() {
            if self.allows(resource.clone(), &name(&k, &v)).await {
                kept.insert(k, v);
            } else {
                self.removed = true;
            }
        }
        *items = kept;
    }

    /// Apply upstream filtered-results header semantics to response metadata.
    /// The header is emitted only when ACLs are active, rows were actually
    /// removed, and the request token is not anonymous.
    pub fn finish(self, meta: ConsulResponseMeta) -> ConsulResponseMeta {
        if self.enabled && self.removed && !self.anonymous {
            meta.with_acl_filtered()
        } else {
            meta
        }
    }
}

/// ACL Service for managing tokens and policies.
///
/// Storage is handled by `AclStore`:
/// - `AclStore::Memory`: instance-level DashMaps (no global state)
/// - `AclStore::Persistent`: RocksDB as single source of truth
#[derive(Clone)]
pub struct AclService {
    enabled: bool,
    default_policy: RulePolicy,
    /// Storage backend (Memory or Persistent/RocksDB)
    store: AclStore,
    /// Optional Raft writer for cluster-mode replication
    raft_node: Option<Arc<ConsulRaftWriter>>,
    /// Runtime agent ACL tokens set through `PUT /v1/agent/token/{target}`.
    ///
    /// Wrapped in `Arc` so clones of the service (actix `web::Data`, Raft
    /// helpers) share the same values as the authorization path.
    agent_tokens: Arc<RwLock<HashMap<String, String>>>,
    /// Serializes first-bootstrap creation across request handlers.
    bootstrap_lock: Arc<tokio::sync::Mutex<()>>,
}

impl Default for AclService {
    fn default() -> Self {
        Self::empty_memory()
    }
}

impl AclService {
    /// Build an enabled memory-backed service without bootstrapping.
    fn empty_memory() -> Self {
        Self {
            enabled: true,
            default_policy: RulePolicy::Deny,
            store: AclStore::memory(),
            raft_node: None,
            agent_tokens: Arc::new(RwLock::new(HashMap::new())),
            bootstrap_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// The `new` associated function.
    pub async fn new() -> Self {
        let svc = Self::empty_memory();
        svc.init_bootstrap(None).await;
        svc
    }

    /// Create an enabled ACL service with a pre-configured initial management token.
    /// Similar to Consul's `acl.tokens.initial_management` config.
    pub async fn with_initial_management_token(token: String) -> Self {
        let store = AclStore::memory();
        let svc = Self {
            enabled: true,
            default_policy: RulePolicy::Deny,
            store,
            raft_node: None,
            agent_tokens: Arc::new(RwLock::new(HashMap::new())),
            bootstrap_lock: Arc::new(tokio::sync::Mutex::new(())),
        };
        svc.init_bootstrap(Some(token)).await;
        svc
    }

    /// The `disabled` associated function.
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            default_policy: RulePolicy::Write,
            store: AclStore::memory(),
            raft_node: None,
            agent_tokens: Arc::new(RwLock::new(HashMap::new())),
            bootstrap_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// Override `default_policy`, matching upstream `acl.default_policy`.
    pub fn with_default_policy(mut self, policy: RulePolicy) -> Self {
        self.default_policy = policy;
        self
    }

    /// Upstream `IntentionDefaultAllow` (`agent/agent_endpoint.go:1918`): when no
    /// intention matches, Connect authorization falls back to the ACL default
    /// policy (`acl.staticAuthorizer.IntentionDefaultAllow`). With ACLs off or an
    /// allow default, connections are allowed; with `default_policy = deny` they
    /// are denied even if the caller holds a management token.
    pub fn intention_default_allow(&self) -> bool {
        !self.enabled || self.default_policy != RulePolicy::Deny
    }

    /// Create an enabled ACL service that has not been bootstrapped yet.
    ///
    /// Upstream only creates the management token on the first
    /// `PUT /v1/acl/bootstrap` unless `initial_management` is configured.
    pub async fn unbootstrapped() -> Self {
        let store = AclStore::memory();
        let svc = Self {
            enabled: true,
            default_policy: RulePolicy::Deny,
            store,
            raft_node: None,
            agent_tokens: Arc::new(RwLock::new(HashMap::new())),
            bootstrap_lock: Arc::new(tokio::sync::Mutex::new(())),
        };
        svc.ensure_anonymous_token().await;
        svc
    }

    /// Create an enabled ACL service with RocksDB as single source of truth.
    ///
    /// If the bootstrap token is not already in RocksDB, it is created and persisted.
    pub async fn with_rocks(db: Arc<DB>) -> Self {
        Self::with_rocks_and_token(db, None).await
    }

    /// The `with_rocks_and_token` associated function.
    pub async fn with_rocks_and_token(
        db: Arc<DB>,
        initial_management_token: Option<String>,
    ) -> Self {
        Self::from_store(AclStore::persistent(db), initial_management_token).await
    }

    /// Create an enabled ACL service backed by an external [`ConsulStore`]
    /// (`ExternalDb` standalone mode).
    pub async fn with_store_and_token(
        store: Arc<dyn crate::store::ConsulStore>,
        initial_management_token: Option<String>,
    ) -> Self {
        Self::from_store(AclStore::persistent_store(store), initial_management_token).await
    }

    async fn from_store(store: AclStore, initial_management_token: Option<String>) -> Self {
        // Check if bootstrap token already exists in persistent storage
        let loaded_bootstrap = store.has_token_by_accessor(BOOTSTRAP_ACCESSOR_ID).await;

        let svc = Self {
            enabled: true,
            default_policy: RulePolicy::Deny,
            store,
            raft_node: None,
            agent_tokens: Arc::new(RwLock::new(HashMap::new())),
            bootstrap_lock: Arc::new(tokio::sync::Mutex::new(())),
        };

        svc.ensure_anonymous_token().await;
        // Only create the management token eagerly when an operator supplied
        // `initial_management`; otherwise the first bootstrap request mints it.
        if !loaded_bootstrap && let Some(token) = initial_management_token {
            svc.init_bootstrap(Some(token)).await;
        }

        let counts = svc.store_counts().await;
        info!(
            "ACL store initialized (RocksDB): {} tokens, {} policies, {} roles, {} auth methods, {} binding rules",
            counts.0, counts.1, counts.2, counts.3, counts.4
        );

        svc
    }

    /// Create an enabled ACL service with Raft-replicated storage (cluster mode).
    pub async fn with_raft(db: Arc<DB>, raft_node: Arc<ConsulRaftWriter>) -> Self {
        let mut svc = Self::with_rocks(db).await;
        svc.raft_node = Some(raft_node);
        svc
    }

    /// The `with_raft_and_token` associated function.
    pub async fn with_raft_and_token(
        db: Arc<DB>,
        raft_node: Arc<ConsulRaftWriter>,
        initial_management_token: Option<String>,
    ) -> Self {
        let mut svc = Self::with_rocks_and_token(db, initial_management_token).await;
        svc.raft_node = Some(raft_node);
        svc
    }

    /// Count entities in the store (for logging at startup).
    async fn store_counts(&self) -> (usize, usize, usize, usize, usize) {
        (
            self.store.list_tokens().await.len(),
            self.store.list_policies().await.len(),
            self.store.list_roles().await.len(),
            self.store.list_auth_methods().await.len(),
            self.store.list_binding_rules().await.len(),
        )
    }

    /// Get a reference to the underlying store (for callers that need direct access).
    pub fn store(&self) -> &AclStore {
        &self.store
    }

    /// Store the runtime token for a canonical agent token target.
    ///
    /// An empty token clears the entry, matching Consul's ability to unset an
    /// agent token through the same endpoint.
    pub fn set_agent_token(&self, target: &str, token: &str) {
        let Some(canonical) = canonical_agent_token_target(target) else {
            return;
        };
        let mut guard = self.agent_tokens.write().unwrap_or_else(|e| e.into_inner());
        if token.is_empty() {
            guard.remove(canonical);
        } else {
            guard.insert(canonical.to_string(), token.to_string());
        }
    }

    /// Read the runtime token for a canonical agent token target.
    pub fn agent_token(&self, target: &str) -> Option<String> {
        let canonical = canonical_agent_token_target(target)?;
        self.agent_tokens
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(canonical)
            .cloned()
    }

    /// Ensure Consul's anonymous token exists. It carries no policies, so
    /// unauthenticated requests still fall through to `default_policy`.
    pub async fn ensure_anonymous_token(&self) {
        if self
            .store
            .has_token_by_accessor(ANONYMOUS_ACCESSOR_ID)
            .await
        {
            return;
        }
        let now = go_rfc3339_nano();
        let token = AclToken {
            name: None,
            accessor_id: ANONYMOUS_ACCESSOR_ID.to_string(),
            secret_id: Some(ANONYMOUS_SECRET.to_string()),
            description: "Anonymous Token".to_string(),
            policies: vec![],
            roles: vec![],
            service_identities: None,
            node_identities: None,
            templated_policies: None,
            local: false,
            expiration_time: None,
            expiration_ttl: None,
            create_time: now.clone(),
            modify_time: now,
        };
        self.store.put_token(ANONYMOUS_SECRET, &token).await;
    }

    /// Create the initial management token, or return the persisted one.
    /// Serialized so concurrent bootstrap requests cannot mint two tokens.
    pub async fn ensure_bootstrap(&self) -> Option<AclToken> {
        if let Some(token) = self.find_bootstrap_token().await {
            return Some(token);
        }
        if !self.enabled {
            return None;
        }
        let created = {
            let _guard = self.bootstrap_lock.lock().await;
            if let Some(token) = self.find_bootstrap_token().await {
                return Some(token);
            }
            self.init_bootstrap(None).await;
            self.find_bootstrap_token().await
        };
        if let Some(token) = &created {
            self.replicate_bootstrap(token).await;
        }
        created
    }

    /// Replicate the lazily created management policy/token so followers can
    /// authenticate with the returned SecretID immediately.
    async fn replicate_bootstrap(&self, token: &AclToken) {
        let Some(raft) = &self.raft_node else {
            return;
        };
        if let Some(policy) = self.get_policy("global-management").await {
            let policy_json = serde_json::to_string(&policy).unwrap_or_default();
            if let Err(e) = raft
                .write(ConsulRaftRequest::ACLPolicySet {
                    id: policy.id.clone(),
                    policy_json,
                })
                .await
            {
                error!("Raft ACL bootstrap policy replication failed: {}", e);
            }
        }
        let token_json = serde_json::to_string(token).unwrap_or_default();
        if let Err(e) = raft
            .write(ConsulRaftRequest::ACLTokenSet {
                accessor_id: token.accessor_id.clone(),
                token_json,
            })
            .await
        {
            error!("Raft ACL bootstrap token replication failed: {}", e);
        }
    }

    async fn init_bootstrap(&self, initial_management_token: Option<String>) {
        self.ensure_anonymous_token().await;
        // Create global-management policy
        let mgmt_policy = AclPolicy {
            id: "00000000-0000-0000-0000-000000000001".to_string(),
            name: "global-management".to_string(),
            description: "Builtin global management policy".to_string(),
            rules: r#"
acl = "write"
agent_prefix "" { policy = "write" }
key_prefix "" { policy = "write" }
node_prefix "" { policy = "write" }
service_prefix "" { policy = "write" }
session_prefix "" { policy = "write" }
query_prefix "" { policy = "write" }
event_prefix "" { policy = "write" }
identity_prefix "" { policy = "write" }
namespace = "write"
operator = "write"
keyring = "write"
mesh = "write"
peering = "write"
"#
            .to_string(),
            datacenters: None,
            create_time: go_rfc3339_nano(),
            modify_time: go_rfc3339_nano(),
        };
        self.store.put_policy(&mgmt_policy).await;

        // Use configured initial management token or generate a random UUID
        let bootstrap_secret =
            initial_management_token.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        // Never log the bootstrap secret: it is the highest-privilege token in
        // the cluster. Log only the well-known accessor id and a redacted marker.
        info!(
            "ACL bootstrap token created (accessor_id={}, secret_id=[REDACTED])",
            BOOTSTRAP_ACCESSOR_ID
        );
        let bootstrap_token = AclToken {
            name: None,
            accessor_id: BOOTSTRAP_ACCESSOR_ID.to_string(),
            secret_id: Some(bootstrap_secret.clone()),
            description: "Bootstrap Token (Management)".to_string(),
            policies: vec![PolicyLink {
                id: "00000000-0000-0000-0000-000000000001".to_string(),
                name: "global-management".to_string(),
            }],
            roles: vec![],
            service_identities: None,
            node_identities: None,
            templated_policies: None,
            local: false,
            expiration_time: None,
            expiration_ttl: None,
            create_time: go_rfc3339_nano(),
            modify_time: go_rfc3339_nano(),
        };
        self.store
            .put_token(&bootstrap_secret, &bootstrap_token)
            .await;
    }

    /// Find the bootstrap token by its well-known accessor ID (O(1) via index).
    pub async fn find_bootstrap_token(&self) -> Option<AclToken> {
        self.store
            .get_token_by_accessor(BOOTSTRAP_ACCESSOR_ID)
            .await
    }

    /// Check if the bootstrap token has already been created (O(1) via index).
    pub async fn is_bootstrapped(&self) -> bool {
        self.store
            .has_token_by_accessor(BOOTSTRAP_ACCESSOR_ID)
            .await
    }

    /// Check if ACL is enabled
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Check if RAFT replication is active (cluster mode).
    pub fn is_raft_enabled(&self) -> bool {
        self.raft_node.is_some()
    }

    /// Extract token from request.
    ///
    /// Follows the original Consul precedence order (`agent/http.go:parseToken`):
    /// 1. `X-Consul-Token` header
    /// 2. `Authorization: Bearer <token>` header
    /// 3. `?token=` query parameter
    pub fn extract_token(req: &HttpRequest) -> Option<String> {
        // 1. X-Consul-Token header (highest priority)
        if let Some(token) = req.headers().get(X_CONSUL_TOKEN)
            && let Ok(token_str) = token.to_str()
            && !token_str.is_empty()
        {
            return Some(token_str.to_string());
        }

        // 2. Authorization: Bearer <token>
        if let Some(auth) = req.headers().get("Authorization")
            && let Ok(auth_str) = auth.to_str()
            && let Some(token) = auth_str.strip_prefix("Bearer ")
        {
            let token = token.trim();
            if !token.is_empty() {
                return Some(token.to_string());
            }
        }

        // 3. ?token= query parameter
        let query = web::Query::<HashMap<String, String>>::from_query(req.query_string()).ok()?;
        query
            .get(CONSUL_TOKEN_QUERY)
            .filter(|t| !t.is_empty())
            .cloned()
    }

    /// Validate and get token. Expired tokens are treated as absent so every
    /// authorization path fails closed (upstream `acl_endpoint.go:494,726`).
    pub async fn get_token(&self, secret_id: &str) -> Option<AclToken> {
        // Check hot-path cache first
        if let Some(token) = TOKEN_CACHE.get(secret_id) {
            return (!Self::is_token_expired(&token)).then_some(token);
        }

        // Read from store (Memory DashMap or RocksDB)
        let token = self.store.get_token(secret_id).await?;
        if Self::is_token_expired(&token) {
            return None;
        }
        TOKEN_CACHE.insert(secret_id.to_string(), token.clone());
        Some(token)
    }

    /// Create a new token without auth-method identity bindings.
    pub async fn create_token(
        &self,
        description: &str,
        policies: Vec<String>,
        roles: Vec<String>,
        local: bool,
        expiration_ttl: Option<&str>,
    ) -> AclToken {
        self.create_token_named(None, description, policies, roles, local, expiration_ttl)
            .await
    }

    /// Create a named token, preserving the upstream `Name` field on the
    /// stored token and its list stub.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_token_named(
        &self,
        name: Option<&str>,
        description: &str,
        policies: Vec<String>,
        roles: Vec<String>,
        local: bool,
        expiration_ttl: Option<&str>,
    ) -> AclToken {
        self.create_token_with_bindings_named(
            name,
            description,
            policies,
            roles,
            None,
            None,
            None,
            local,
            expiration_ttl,
        )
        .await
    }

    /// Create a token with policy, role, service/node identity and templated
    /// policy bindings produced by an auth-method login.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_token_with_bindings(
        &self,
        description: &str,
        policies: Vec<String>,
        roles: Vec<String>,
        service_identities: Option<Vec<ServiceIdentity>>,
        node_identities: Option<Vec<NodeIdentity>>,
        templated_policies: Option<Vec<TemplatedPolicyLink>>,
        local: bool,
        expiration_ttl: Option<&str>,
    ) -> AclToken {
        self.create_token_with_bindings_named(
            None,
            description,
            policies,
            roles,
            service_identities,
            node_identities,
            templated_policies,
            local,
            expiration_ttl,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_token_with_bindings_named(
        &self,
        name: Option<&str>,
        description: &str,
        policies: Vec<String>,
        roles: Vec<String>,
        service_identities: Option<Vec<ServiceIdentity>>,
        node_identities: Option<Vec<NodeIdentity>>,
        templated_policies: Option<Vec<TemplatedPolicyLink>>,
        local: bool,
        expiration_ttl: Option<&str>,
    ) -> AclToken {
        let now = batata_common::datetime::Utc::now();
        let now_str = go_rfc3339_nano();
        let accessor_id = uuid::Uuid::new_v4().to_string();
        let secret_id = uuid::Uuid::new_v4().to_string();

        let mut policy_links = Vec::new();
        for p in &policies {
            if let Some(policy) = self.store.get_policy(p).await {
                policy_links.push(PolicyLink {
                    id: policy.id.clone(),
                    name: policy.name.clone(),
                });
            }
        }

        let mut role_links = Vec::new();
        for r in &roles {
            if let Some(role) = self.store.get_role(r).await {
                role_links.push(RoleLink {
                    id: role.id.clone(),
                    name: role.name.clone(),
                });
            }
        }

        // Parse expiration TTL (Go duration format: "1h", "30m", "24h", etc.)
        let (expiration_time, expiration_ttl_nanos) =
            if let Some(ttl_str) = expiration_ttl.filter(|s| !s.is_empty()) {
                if let Some(std_dur) = parse_duration(ttl_str) {
                    let chrono_dur = batata_common::datetime::Duration::new(
                        std_dur.as_secs() as i64,
                        std_dur.subsec_nanos() as i32,
                    );
                    let exp = now + chrono_dur;
                    (
                        Some(batata_common::datetime::rfc3339_z(
                            exp,
                            batata_common::datetime::Precision::Auto,
                        )),
                        Some(std_dur.as_nanos() as u64),
                    )
                } else {
                    (None, None)
                }
            } else {
                (None, None)
            };

        let token = AclToken {
            name: name.filter(|s| !s.is_empty()).map(str::to_owned),
            accessor_id,
            secret_id: Some(secret_id.clone()),
            description: description.to_string(),
            policies: policy_links,
            roles: role_links,
            service_identities: service_identities.filter(|ids| !ids.is_empty()),
            node_identities: node_identities.filter(|ids| !ids.is_empty()),
            templated_policies: templated_policies.filter(|links| !links.is_empty()),
            local,
            expiration_time,
            expiration_ttl: expiration_ttl_nanos,
            create_time: now_str.clone(),
            modify_time: now_str,
        };

        self.store.put_token(&secret_id, &token).await;
        if let Some(ref raft) = self.raft_node {
            let token_json = serde_json::to_string(&token).unwrap_or_default();
            match raft
                .write(ConsulRaftRequest::ACLTokenSet {
                    accessor_id: token.accessor_id.clone(),
                    token_json,
                })
                .await
            {
                Ok(r) if !r.success => {
                    error!("Raft ACLTokenSet rejected: {:?}", r.message);
                }
                Err(e) => {
                    error!("Raft ACLTokenSet failed: {}", e);
                }
                _ => {}
            }
        }
        token
    }

    /// Delete a token
    pub async fn delete_token(&self, accessor_id: &str) -> bool {
        let removed = self
            .store
            .retain_tokens(|_, token| token.accessor_id != accessor_id)
            .await;
        if removed.is_empty() {
            return false;
        }
        // Invalidate token cache for removed tokens
        for (secret_id, _) in &removed {
            TOKEN_CACHE.invalidate(secret_id);
        }
        if let Some(ref raft) = self.raft_node {
            match raft
                .write(ConsulRaftRequest::ACLTokenDelete {
                    accessor_id: accessor_id.to_string(),
                })
                .await
            {
                Ok(r) if !r.success => {
                    error!("Raft ACLTokenDelete rejected: {:?}", r.message);
                }
                Err(e) => {
                    error!("Raft ACLTokenDelete failed: {}", e);
                }
                _ => {}
            }
        }
        true
    }

    /// List all tokens
    /// List tokens with their stored secret IDs.
    ///
    /// Redaction is an HTTP response concern: the handler hides `SecretID` from
    /// callers without `acl:write`, matching upstream `aclfilter.filterTokens`.
    pub async fn list_tokens(&self) -> Vec<AclToken> {
        self.store.list_tokens().await
    }

    /// Create a new ACL policy.
    ///
    /// Returns `Err` if a policy with the same name already exists
    /// (Consul enforces unique policy names).
    pub async fn create_policy(
        &self,
        name: &str,
        description: &str,
        rules: &str,
        datacenters: Option<Vec<String>>,
    ) -> Result<AclPolicy, String> {
        // Upstream validates HCL rules before persisting a policy.
        self.validate_rules(rules)?;

        // Consul enforces unique policy names
        if self.store.policy_name_exists(name).await {
            return Err(format!(
                "Invalid Policy: A Policy with Name \"{}\" already exists",
                name
            ));
        }

        let now = go_rfc3339_nano();
        let policy_id = uuid::Uuid::new_v4().to_string();

        let policy = AclPolicy {
            id: policy_id,
            name: name.to_string(),
            description: description.to_string(),
            rules: rules.to_string(),
            datacenters,
            create_time: now.clone(),
            modify_time: now,
        };

        self.store.put_policy(&policy).await;
        if let Some(ref raft) = self.raft_node {
            let policy_json = serde_json::to_string(&policy).unwrap_or_default();
            match raft
                .write(ConsulRaftRequest::ACLPolicySet {
                    id: policy.id.clone(),
                    policy_json,
                })
                .await
            {
                Ok(r) if !r.success => {
                    error!("Raft ACLPolicySet rejected: {:?}", r.message);
                }
                Err(e) => {
                    error!("Raft ACLPolicySet failed: {}", e);
                }
                _ => {}
            }
        }
        Ok(policy)
    }

    /// Delete a policy by ID
    pub async fn delete_policy(&self, id: &str) -> bool {
        if let Some(policy) = self.store.remove_policy(id).await {
            // Invalidate caches
            POLICY_CACHE.invalidate(id);
            POLICY_CACHE.invalidate(&policy.name);
            PARSED_RULES_CACHE.invalidate(id);

            if let Some(ref raft) = self.raft_node {
                match raft
                    .write(ConsulRaftRequest::ACLPolicyDelete { id: id.to_string() })
                    .await
                {
                    Ok(r) if !r.success => {
                        error!("Raft ACLPolicyDelete rejected: {:?}", r.message);
                    }
                    Err(e) => {
                        error!("Raft ACLPolicyDelete failed: {}", e);
                    }
                    _ => {}
                }
            }
            true
        } else {
            false
        }
    }

    /// Get a policy by ID or name (cached for hot-path authorization)
    pub async fn get_policy(&self, id_or_name: &str) -> Option<AclPolicy> {
        if let Some(cached) = POLICY_CACHE.get(id_or_name) {
            return Some(cached);
        }
        let policy = self.store.get_policy(id_or_name).await?;
        POLICY_CACHE.insert(id_or_name.to_string(), policy.clone());
        // Also cache by the other key (if looked up by name, cache by id too)
        if id_or_name != policy.id {
            POLICY_CACHE.insert(policy.id.clone(), policy.clone());
        }
        if id_or_name != policy.name {
            POLICY_CACHE.insert(policy.name.clone(), policy.clone());
        }
        Some(policy)
    }

    /// List all policies
    pub async fn list_policies(&self) -> Vec<AclPolicy> {
        self.store.list_policies().await
    }

    /// Create a new role
    pub async fn create_role(
        &self,
        name: &str,
        description: &str,
        policies: Vec<String>,
        service_identities: Option<Vec<ServiceIdentity>>,
        node_identities: Option<Vec<NodeIdentity>>,
    ) -> AclRole {
        let now = go_rfc3339_nano();
        let role_id = uuid::Uuid::new_v4().to_string();

        let mut policy_links = Vec::new();
        for p in &policies {
            if let Some(policy) = self.store.get_policy(p).await {
                policy_links.push(PolicyLink {
                    id: policy.id.clone(),
                    name: policy.name.clone(),
                });
            }
        }

        let role = AclRole {
            id: role_id,
            name: name.to_string(),
            description: description.to_string(),
            policies: policy_links,
            service_identities,
            node_identities,
            create_time: now.clone(),
            modify_time: now,
        };

        self.store.put_role(&role).await;
        if let Some(ref raft) = self.raft_node {
            let role_json = serde_json::to_string(&role).unwrap_or_default();
            match raft
                .write(ConsulRaftRequest::ACLRoleSet {
                    id: role.id.clone(),
                    role_json,
                })
                .await
            {
                Ok(r) if !r.success => {
                    error!("Raft ACLRoleSet rejected: {:?}", r.message);
                }
                Err(e) => {
                    error!("Raft ACLRoleSet failed: {}", e);
                }
                _ => {}
            }
        }
        role
    }

    /// Get a role by ID or name
    pub async fn get_role(&self, id_or_name: &str) -> Option<AclRole> {
        self.store.get_role(id_or_name).await
    }

    /// Update a role
    pub async fn update_role(
        &self,
        id: &str,
        name: Option<&str>,
        description: Option<&str>,
        policies: Option<Vec<String>>,
        service_identities: Option<Vec<ServiceIdentity>>,
        node_identities: Option<Vec<NodeIdentity>>,
    ) -> Option<AclRole> {
        let mut role = self.get_role(id).await?;
        let now = go_rfc3339_nano();

        // Remove old name mapping if name is changing
        if let Some(new_name) = name
            && new_name != role.name
        {
            self.store.remove_role_name_index(&role.name).await;
            role.name = new_name.to_string();
        }

        if let Some(desc) = description {
            role.description = desc.to_string();
        }

        if let Some(policy_names) = policies {
            let mut policy_links = Vec::new();
            for p in &policy_names {
                if let Some(policy) = self.store.get_policy(p).await {
                    policy_links.push(PolicyLink {
                        id: policy.id.clone(),
                        name: policy.name.clone(),
                    });
                }
            }
            role.policies = policy_links;
        }

        if service_identities.is_some() {
            role.service_identities = service_identities;
        }

        if node_identities.is_some() {
            role.node_identities = node_identities;
        }

        role.modify_time = now;

        self.store.put_role(&role).await;
        if let Some(ref raft) = self.raft_node {
            let role_json = serde_json::to_string(&role).unwrap_or_default();
            match raft
                .write(ConsulRaftRequest::ACLRoleSet {
                    id: role.id.clone(),
                    role_json,
                })
                .await
            {
                Ok(r) if !r.success => {
                    error!("Raft ACLRoleSet rejected: {:?}", r.message);
                }
                Err(e) => {
                    error!("Raft ACLRoleSet failed: {}", e);
                }
                _ => {}
            }
        }
        Some(role)
    }

    /// Delete a role
    pub async fn delete_role(&self, id: &str) -> bool {
        if self.store.remove_role(id).await.is_some() {
            if let Some(ref raft) = self.raft_node {
                match raft
                    .write(ConsulRaftRequest::ACLRoleDelete { id: id.to_string() })
                    .await
                {
                    Ok(r) if !r.success => {
                        error!("Raft ACLRoleDelete rejected: {:?}", r.message);
                    }
                    Err(e) => {
                        error!("Raft ACLRoleDelete failed: {}", e);
                    }
                    _ => {}
                }
            }
            true
        } else {
            false
        }
    }

    /// List all roles
    pub async fn list_roles(&self) -> Vec<AclRole> {
        self.store.list_roles().await
    }

    /// Create a new auth method
    #[allow(clippy::too_many_arguments)]
    pub async fn create_auth_method(
        &self,
        name: &str,
        method_type: &str,
        display_name: Option<&str>,
        description: Option<&str>,
        max_token_ttl: Option<&str>,
        token_locality: Option<&str>,
        config: Option<HashMap<String, serde_json::Value>>,
    ) -> AuthMethod {
        use std::sync::atomic::{AtomicU64, Ordering};
        static AUTH_METHOD_INDEX: AtomicU64 = AtomicU64::new(1);

        let index = AUTH_METHOD_INDEX.fetch_add(1, Ordering::SeqCst);

        let method = AuthMethod {
            name: name.to_string(),
            method_type: method_type.to_string(),
            display_name: display_name.map(|s| s.to_string()),
            description: description.map(|s| s.to_string()),
            max_token_ttl: max_token_ttl.map(|s| s.to_string()),
            token_locality: token_locality.map(|s| s.to_string()),
            config,
            create_index: index,
            modify_index: index,
            namespace: None,
        };

        self.store.put_auth_method(&method).await;
        if let Some(ref raft) = self.raft_node {
            let method_json = serde_json::to_string(&method).unwrap_or_default();
            match raft
                .write(ConsulRaftRequest::ACLAuthMethodSet {
                    name: name.to_string(),
                    method_json,
                })
                .await
            {
                Ok(r) if !r.success => {
                    error!("Raft ACLAuthMethodSet rejected: {:?}", r.message);
                }
                Err(e) => {
                    error!("Raft ACLAuthMethodSet failed: {}", e);
                }
                _ => {}
            }
        }
        method
    }

    /// Get an auth method by name
    pub async fn get_auth_method(&self, name: &str) -> Option<AuthMethod> {
        self.store.get_auth_method(name).await
    }

    /// Update an auth method
    #[allow(clippy::too_many_arguments)]
    pub async fn update_auth_method(
        &self,
        name: &str,
        method_type: Option<&str>,
        display_name: Option<&str>,
        description: Option<&str>,
        max_token_ttl: Option<&str>,
        token_locality: Option<&str>,
        config: Option<HashMap<String, serde_json::Value>>,
    ) -> Option<AuthMethod> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static AUTH_METHOD_INDEX: AtomicU64 = AtomicU64::new(1);

        let mut method = self.store.get_auth_method(name).await?;
        let index = AUTH_METHOD_INDEX.fetch_add(1, Ordering::SeqCst);

        if let Some(t) = method_type {
            method.method_type = t.to_string();
        }
        if let Some(dn) = display_name {
            method.display_name = Some(dn.to_string());
        }
        if let Some(d) = description {
            method.description = Some(d.to_string());
        }
        if let Some(ttl) = max_token_ttl {
            method.max_token_ttl = Some(ttl.to_string());
        }
        if let Some(loc) = token_locality {
            method.token_locality = Some(loc.to_string());
        }
        if config.is_some() {
            method.config = config;
        }
        method.modify_index = index;

        self.store.put_auth_method(&method).await;
        if let Some(ref raft) = self.raft_node {
            let method_json = serde_json::to_string(&method).unwrap_or_default();
            match raft
                .write(ConsulRaftRequest::ACLAuthMethodSet {
                    name: name.to_string(),
                    method_json,
                })
                .await
            {
                Ok(r) if !r.success => {
                    error!("Raft ACLAuthMethodSet rejected: {:?}", r.message);
                }
                Err(e) => {
                    error!("Raft ACLAuthMethodSet failed: {}", e);
                }
                _ => {}
            }
        }
        Some(method)
    }

    /// Delete an auth method
    pub async fn delete_auth_method(&self, name: &str) -> bool {
        let removed = self.store.remove_auth_method(name).await;
        if removed && let Some(ref raft) = self.raft_node {
            match raft
                .write(ConsulRaftRequest::ACLAuthMethodDelete {
                    name: name.to_string(),
                })
                .await
            {
                Ok(r) if !r.success => {
                    error!("Raft ACLAuthMethodDelete rejected: {:?}", r.message);
                }
                Err(e) => {
                    error!("Raft ACLAuthMethodDelete failed: {}", e);
                }
                _ => {}
            }
        }
        removed
    }

    /// List all auth methods
    pub async fn list_auth_methods(&self) -> Vec<AuthMethod> {
        self.store.list_auth_methods().await
    }

    /// Read a double-quoted value at `i`, advancing past the closing quote.
    fn read_quoted(cleaned: &str, bytes: &[u8], i: &mut usize) -> Option<String> {
        while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
            *i += 1;
        }
        if *i >= bytes.len() || bytes[*i] != b'"' {
            return None;
        }
        *i += 1;
        let start = *i;
        while *i < bytes.len() && bytes[*i] != b'"' {
            *i += 1;
        }
        if *i >= bytes.len() {
            return None;
        }
        let value = cleaned[start..*i].to_string();
        *i += 1;
        Some(value)
    }

    /// Extract `policy = "value"` from a rule block body.
    fn extract_policy(body: &str) -> Option<&str> {
        let at = body.find("policy")? + "policy".len();
        let rest = body.get(at..)?;
        let eq = rest.find('=')?;
        let value = rest.get(eq + 1..)?.trim_start();
        value.strip_prefix('"')?.split('"').next()
    }

    /// Route a parsed rule to its resource bucket.
    fn push_rule(parsed: &mut ParsedRules, ident: &str, rule: ResourceRule) {
        match ident {
            "agent" => parsed.agent_rules.push(rule),
            "key" => parsed.key_rules.push(rule),
            "node" => parsed.node_rules.push(rule),
            "service" => parsed.service_rules.push(rule),
            "session" => parsed.session_rules.push(rule),
            "query" => parsed.query_rules.push(rule),
            "event" => parsed.event_rules.push(rule),
            "identity" => parsed.identity_rules.push(rule),
            "operator" => parsed.operator_rules.push(rule),
            "keyring" => parsed.keyring_rules.push(rule),
            "mesh" => parsed.mesh_rules.push(rule),
            "peering" => parsed.peering_rules.push(rule),
            "namespace" => parsed.namespace_rules.push(rule),
            "acl" => parsed.acl_rules.push(rule),
            _ => {}
        }
    }

    /// Parse policy rules into structured format.
    ///
    /// Supports Consul's brace blocks (`service "web" { policy = "write" }`)
    /// and global scalar rules (`acl = "write"`, `operator = "read"`, ...).
    /// Invalid access levels are recorded in `invalid_policy_values` so policy
    /// creation can reject them like upstream `PolicyRules.Validate()`.
    pub fn parse_rules(&self, rules: &str) -> ParsedRules {
        let mut parsed = ParsedRules::default();

        // Strip comments while preserving quoted names.
        let cleaned: String = rules
            .lines()
            .map(|line| {
                let mut out = String::new();
                let mut in_string = false;
                let mut prev = '\0';
                for ch in line.chars() {
                    if ch == '"' {
                        in_string = !in_string;
                        out.push(ch);
                    } else if !in_string && (ch == '#' || (ch == '/' && prev == '/')) {
                        break;
                    } else {
                        out.push(ch);
                    }
                    prev = ch;
                }
                out
            })
            .collect::<Vec<_>>()
            .join("\n");

        let bytes = cleaned.as_bytes();
        let mut i = 0;

        while i < bytes.len() {
            while i < bytes.len() && (bytes[i] as char).is_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }

            let ident_start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if i == ident_start || i >= bytes.len() {
                i += 1;
                continue;
            }
            let ident = &cleaned[ident_start..i];

            while i < bytes.len() && (bytes[i] as char).is_whitespace() {
                i += 1;
            }

            // Global scalar rule: `acl = "write"` / `keyring = "read"` / ...
            if i < bytes.len() && bytes[i] == b'=' {
                i += 1;
                let Some(value) = Self::read_quoted(&cleaned, bytes, &mut i) else {
                    parsed
                        .invalid_policy_values
                        .push("<missing policy>".to_string());
                    continue;
                };
                let policy = match RulePolicy::parse(&value) {
                    Ok(p) => p,
                    Err(_) => {
                        parsed.invalid_policy_values.push(value);
                        RulePolicy::Deny
                    }
                };
                if policy == RulePolicy::List {
                    // Upstream only allows `list` on key_prefix rules.
                    parsed.invalid_policy_values.push("list".to_string());
                }
                Self::push_rule(
                    &mut parsed,
                    ident,
                    ResourceRule {
                        prefix: String::new(),
                        policy,
                        exact: true,
                    },
                );
                continue;
            }

            let prefix = Self::read_quoted(&cleaned, bytes, &mut i).unwrap_or_default();

            while i < bytes.len() && (bytes[i] as char).is_whitespace() {
                i += 1;
            }
            if i >= bytes.len() || bytes[i] != b'{' {
                i += 1;
                continue;
            }
            i += 1;

            let body_start = i;
            let mut depth = 1;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'{' {
                    depth += 1;
                } else if bytes[i] == b'}' {
                    depth -= 1;
                }
                if depth > 0 {
                    i += 1;
                }
            }
            let body = &cleaned[body_start..i];
            if i < bytes.len() {
                i += 1;
            }

            let policy = match Self::extract_policy(body) {
                Some(value) => match RulePolicy::parse(value) {
                    Ok(p) => p,
                    Err(_) => {
                        parsed.invalid_policy_values.push(value.to_string());
                        RulePolicy::Deny
                    }
                },
                None => {
                    parsed
                        .invalid_policy_values
                        .push("<missing policy>".to_string());
                    RulePolicy::Deny
                }
            };

            let (resource_type, exact) = match ident.strip_suffix("_prefix") {
                Some(rt) => (rt, false),
                None => (ident, true),
            };
            if policy == RulePolicy::List && !(resource_type == "key" && !exact) {
                parsed.invalid_policy_values.push("list".to_string());
            }
            Self::push_rule(
                &mut parsed,
                resource_type,
                ResourceRule {
                    prefix,
                    policy,
                    exact,
                },
            );
        }

        parsed
    }

    /// Reject rules upstream would reject (invalid access level or missing policy).
    pub fn validate_rules(&self, rules: &str) -> Result<(), String> {
        let parsed = self.parse_rules(rules);
        match parsed.invalid_policy_values.first() {
            Some(value) => Err(format!(
                "Invalid ACL rules: {:?} is not a valid access level",
                value
            )),
            None => Ok(()),
        }
    }

    /// Check authorization for a resource (read or write).
    pub async fn authorize(
        &self,
        token: &AclToken,
        resource_type: ResourceType,
        resource_name: &str,
        write: bool,
    ) -> AuthzResult {
        let access = if write {
            AccessLevel::Write
        } else {
            AccessLevel::Read
        };
        self.authorize_with_level(token, resource_type, resource_name, access)
            .await
    }

    /// Merge all linked policies for one rule key, then select exact over
    /// longest prefix, matching upstream `policy_merger.go` + `getPolicy`.
    fn effective_policy(rules: &[ResourceRule], resource_name: &str) -> Option<RulePolicy> {
        let mut exact: Option<RulePolicy> = None;
        let mut prefix: Option<RulePolicy> = None;
        let mut prefix_len = 0usize;

        for rule in rules {
            if rule.exact {
                if rule.prefix == resource_name {
                    exact = Some(exact.map_or(rule.policy, |p| p.stronger(rule.policy)));
                }
            } else if resource_name.starts_with(&rule.prefix) {
                if rule.prefix.len() > prefix_len {
                    prefix_len = rule.prefix.len();
                    prefix = Some(rule.policy);
                } else if rule.prefix.len() == prefix_len {
                    prefix = Some(prefix.map_or(rule.policy, |p| p.stronger(rule.policy)));
                }
            }
        }

        exact.or(prefix)
    }

    /// Check authorization for a resource at a specific access level.
    pub async fn authorize_with_level(
        &self,
        token: &AclToken,
        resource_type: ResourceType,
        resource_name: &str,
        access: AccessLevel,
    ) -> AuthzResult {
        if !self.enabled {
            return AuthzResult::allowed();
        }
        if Self::is_token_expired(token) {
            return AuthzResult::denied("ACL token expired");
        }

        // Collect all rules: token policies + role policies + identity rules.
        let mut all_rules = ParsedRules::default();

        for policy_link in &token.policies {
            self.append_policy_rules(&policy_link.id, &mut all_rules)
                .await;
        }

        for role_link in &token.roles {
            if let Some(role) = self.get_role(&role_link.id).await {
                for policy_link in &role.policies {
                    self.append_policy_rules(&policy_link.id, &mut all_rules)
                        .await;
                }
                Self::append_identity_rules(
                    &mut all_rules,
                    role.service_identities.as_deref(),
                    role.node_identities.as_deref(),
                );
            }
        }

        Self::append_identity_rules(
            &mut all_rules,
            token.service_identities.as_deref(),
            token.node_identities.as_deref(),
        );
        for link in token.templated_policies.iter().flatten() {
            if let Some(parsed) = render_templated_policy_rules(self, link) {
                append_parsed_rules(&parsed, &mut all_rules);
            }
        }

        let rules = match resource_type {
            ResourceType::Agent => &all_rules.agent_rules,
            ResourceType::Key => &all_rules.key_rules,
            ResourceType::Node => &all_rules.node_rules,
            ResourceType::Service => &all_rules.service_rules,
            ResourceType::Session => &all_rules.session_rules,
            ResourceType::Query => &all_rules.query_rules,
            ResourceType::Event => &all_rules.event_rules,
            ResourceType::Identity => &all_rules.identity_rules,
            ResourceType::Operator => &all_rules.operator_rules,
            ResourceType::Keyring => &all_rules.keyring_rules,
            ResourceType::Mesh => &all_rules.mesh_rules,
            ResourceType::Peering => &all_rules.peering_rules,
            ResourceType::Namespace => &all_rules.namespace_rules,
            ResourceType::Acl => &all_rules.acl_rules,
        };

        // Global resources have no name segment upstream; their scalar rules
        // are stored with an empty key and must match regardless of the
        // placeholder passed by callers.
        let rule_name = match resource_type {
            ResourceType::Operator
            | ResourceType::Keyring
            | ResourceType::Mesh
            | ResourceType::Peering
            | ResourceType::Namespace
            | ResourceType::Acl => "",
            _ => resource_name,
        };
        let policy = Self::effective_policy(rules, rule_name).unwrap_or(self.default_policy);
        let granted = match access {
            AccessLevel::Read => policy.allows_read(),
            AccessLevel::List => policy.allows_list(),
            AccessLevel::Write => policy.allows_write(),
        };

        if granted {
            AuthzResult::allowed()
        } else {
            // Match upstream `acl.PermissionDeniedError.Error()`
            // (`acl/errors.go:88`): include the accessor, resource:access and
            // (when named) the quoted resource ID.
            let resource = format!("{:?}", resource_type).to_ascii_lowercase();
            let level = format!("{:?}", access).to_ascii_lowercase();
            let anonymous = token.accessor_id == ANONYMOUS_ACCESSOR_ID;
            let subject = if anonymous {
                "anonymous token".to_string()
            } else {
                format!("token with AccessorID '{}'", token.accessor_id)
            };
            let mut reason = format!(
                "Permission denied: {} lacks permission '{}:{}'",
                subject, resource, level
            );
            if !resource_name.is_empty() {
                reason.push_str(&format!(" on \"{}\"", resource_name));
            }
            if anonymous {
                reason.push_str(
                    ". The anonymous token is used implicitly when a request does not specify a token.",
                );
            }
            AuthzResult::denied(&reason)
        }
    }

    /// Append parsed rules of a policy (by id or name) into the accumulated rules.
    async fn append_policy_rules(&self, policy_id: &str, all_rules: &mut ParsedRules) {
        if let Some(policy) = self.get_policy(policy_id).await {
            let parsed = if let Some(cached) = PARSED_RULES_CACHE.get(&policy.id) {
                cached
            } else {
                let fresh = self.parse_rules(&policy.rules);
                PARSED_RULES_CACHE.insert(policy.id.clone(), fresh.clone());
                fresh
            };
            all_rules.agent_rules.extend(parsed.agent_rules);
            all_rules.key_rules.extend(parsed.key_rules);
            all_rules.node_rules.extend(parsed.node_rules);
            all_rules.service_rules.extend(parsed.service_rules);
            all_rules.session_rules.extend(parsed.session_rules);
            all_rules.query_rules.extend(parsed.query_rules);
            all_rules.event_rules.extend(parsed.event_rules);
            all_rules.identity_rules.extend(parsed.identity_rules);
            all_rules.operator_rules.extend(parsed.operator_rules);
            all_rules.keyring_rules.extend(parsed.keyring_rules);
            all_rules.mesh_rules.extend(parsed.mesh_rules);
            all_rules.peering_rules.extend(parsed.peering_rules);
            all_rules.namespace_rules.extend(parsed.namespace_rules);
            all_rules.acl_rules.extend(parsed.acl_rules);
        }
    }

    /// Expand service/node identities into the same rules upstream grants to
    /// identity-bound tokens: write on the identity itself and read elsewhere.
    fn append_identity_rules(
        all_rules: &mut ParsedRules,
        service_ids: Option<&[ServiceIdentity]>,
        node_ids: Option<&[NodeIdentity]>,
    ) {
        for identity in service_ids.unwrap_or_default() {
            all_rules.service_rules.push(ResourceRule {
                prefix: identity.service_name.clone(),
                policy: RulePolicy::Write,
                exact: true,
            });
            all_rules.service_rules.push(ResourceRule {
                prefix: String::new(),
                policy: RulePolicy::Read,
                exact: false,
            });
        }
        for identity in node_ids.unwrap_or_default() {
            all_rules.node_rules.push(ResourceRule {
                prefix: identity.node_name.clone(),
                policy: RulePolicy::Write,
                exact: true,
            });
            all_rules.node_rules.push(ResourceRule {
                prefix: String::new(),
                policy: RulePolicy::Read,
                exact: false,
            });
            all_rules.service_rules.push(ResourceRule {
                prefix: String::new(),
                policy: RulePolicy::Read,
                exact: false,
            });
        }
    }

    /// Authorize from request
    pub async fn authorize_request(
        &self,
        req: &HttpRequest,
        resource_type: ResourceType,
        resource_name: &str,
        write: bool,
    ) -> AuthzResult {
        if !self.enabled {
            return AuthzResult::allowed();
        }

        let token = match self.resolve_request_token(req).await {
            Some(t) => t,
            None => return AuthzResult::denied("ACL token required, not found, or expired"),
        };

        self.authorize(&token, resource_type, resource_name, write)
            .await
    }

    /// Return true when a token has passed its `expiration_time`.
    ///
    /// Upstream Consul checks token expiry on every use (`acl_endpoint.go:326,
    /// 494, 726`) and reaps expired tokens in the background. Batata stored the
    /// field but never enforced it; this is the shared fail-closed check.
    /// An unparseable timestamp is treated as expired rather than granting
    /// access forever.
    pub fn is_token_expired(token: &AclToken) -> bool {
        let Some(exp) = token.expiration_time.as_deref() else {
            return false;
        };
        match batata_common::datetime::parse_rfc3339(exp) {
            Ok(exp) => exp <= batata_common::datetime::Utc::now(),
            Err(_) => true,
        }
    }

    /// Resolve the token carried by a request, honouring the configured
    /// `default` agent token fallback. Returns `None` for a missing, unknown,
    /// or expired token.
    pub async fn resolve_request_token(&self, req: &HttpRequest) -> Option<AclToken> {
        let secret_id = match Self::extract_token(req) {
            Some(t) => t,
            None => match self.agent_token("default") {
                Some(t) if !t.is_empty() => t,
                _ => return None,
            },
        };
        let token = self.get_token(&secret_id).await?;
        if Self::is_token_expired(&token) {
            return None;
        }
        Some(token)
    }

    /// Authorize an ACL control-plane (`/v1/acl/**`) request.
    ///
    /// Upstream Consul gates ACL administration behind `acl:read` for reads and
    /// `acl:write` for writes (`agent/consul/acl_endpoint.go:482,555,599,…`).
    /// When ACL is disabled every check is allowed, preserving the default
    /// compatibility posture (upstream returns `aclDisabled`, but batata's
    /// SDK matrix runs ACL off and depends on these routes being reachable).
    pub async fn authorize_acl_admin(&self, req: &HttpRequest, write: bool) -> AuthzResult {
        if !self.enabled {
            return AuthzResult::allowed();
        }
        let token = match self.resolve_request_token(req).await {
            Some(t) => t,
            None => return AuthzResult::denied("ACL token required, not found, or expired"),
        };
        self.authorize(&token, ResourceType::Acl, "", write).await
    }

    /// Check whether the caller may see secret fields (`SecretID`,
    /// `OIDCClientSecret`). Upstream redacts these unless the caller holds
    /// `acl:write`.
    pub async fn can_reveal_acl_secrets(&self, req: &HttpRequest) -> bool {
        self.authorize_acl_admin(req, true).await.allowed
    }
}

/// Merge parsed rules into the accumulated rule set.
fn append_parsed_rules(parsed: &ParsedRules, all_rules: &mut ParsedRules) {
    all_rules
        .agent_rules
        .extend(parsed.agent_rules.iter().cloned());
    all_rules.key_rules.extend(parsed.key_rules.iter().cloned());
    all_rules
        .node_rules
        .extend(parsed.node_rules.iter().cloned());
    all_rules
        .service_rules
        .extend(parsed.service_rules.iter().cloned());
    all_rules
        .session_rules
        .extend(parsed.session_rules.iter().cloned());
    all_rules
        .query_rules
        .extend(parsed.query_rules.iter().cloned());
    all_rules
        .event_rules
        .extend(parsed.event_rules.iter().cloned());
    all_rules
        .identity_rules
        .extend(parsed.identity_rules.iter().cloned());
    all_rules
        .operator_rules
        .extend(parsed.operator_rules.iter().cloned());
    all_rules
        .keyring_rules
        .extend(parsed.keyring_rules.iter().cloned());
    all_rules
        .mesh_rules
        .extend(parsed.mesh_rules.iter().cloned());
    all_rules
        .peering_rules
        .extend(parsed.peering_rules.iter().cloned());
    all_rules
        .namespace_rules
        .extend(parsed.namespace_rules.iter().cloned());
    all_rules.acl_rules.extend(parsed.acl_rules.iter().cloned());
}

/// Render a templated policy link back into rules and parse them.
///
/// Upstream stores the template name and variables on the token, not the
/// rendered rules. Re-rendering on authorization keeps the wire shape exact
/// while still enforcing the generated policy.
fn render_templated_policy_rules(
    service: &AclService,
    link: &TemplatedPolicyLink,
) -> Option<ParsedRules> {
    let (_, schema, template, _) = builtin_templates()
        .into_iter()
        .find(|(name, _, _, _)| *name == link.template_name)?;
    let variables = link
        .template_variables
        .clone()
        .unwrap_or(TemplatedPolicyVariables { name: None });
    validate_template_variables(&link.template_name, schema, &variables).ok()?;
    let rules = render_template(template, variables.name.as_deref());
    Some(service.parse_rules(&rules))
}

// ============================================================================
// ACL Bootstrap Response
// ============================================================================

/// Bootstrap response with the initial management token
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct BootstrapResponse {
    #[serde(rename = "ID")]
    /// The `id` field.
    pub id: String,
    #[serde(rename = "AccessorID")]
    /// The `accessor_id` field.
    pub accessor_id: String,
    #[serde(rename = "SecretID")]
    /// The `secret_id` field.
    pub secret_id: String,
    /// The `description` field.
    pub description: String,
    /// The `policies` field.
    pub policies: Vec<PolicyLink>,
    /// The `local` field.
    pub local: bool,
    /// The `create_time` field.
    pub create_time: String,
    /// The `hash` field.
    pub hash: String,
}

// ============================================================================
// ACL Login Request/Response
// ============================================================================

/// Login request with auth method
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct LoginRequest {
    /// The `auth_method` field.
    pub auth_method: String,
    /// The `bearer_token` field.
    pub bearer_token: Option<String>,
    /// The `meta` field.
    pub meta: Option<HashMap<String, String>>,
}

/// Login response with token
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct LoginResponse {
    #[serde(rename = "AccessorID")]
    /// The `accessor_id` field.
    pub accessor_id: String,
    #[serde(rename = "SecretID")]
    /// The `secret_id` field.
    pub secret_id: String,
    /// The `description` field.
    pub description: String,
    /// The `policies` field.
    pub policies: Vec<PolicyLink>,
    /// The `roles` field.
    pub roles: Vec<RoleLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// The `service_identities` field.
    pub service_identities: Option<Vec<ServiceIdentity>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// The `node_identities` field.
    pub node_identities: Option<Vec<NodeIdentity>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// The `templated_policies` field.
    pub templated_policies: Option<Vec<TemplatedPolicyLink>>,
    /// The `local` field.
    pub local: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `auth_method` field.
    pub auth_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `expiration_time` field.
    pub expiration_time: Option<String>,
    /// The `create_time` field.
    pub create_time: String,
}

// ============================================================================
// Token Clone Request
// ============================================================================

/// Clone token request
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CloneTokenRequest {
    /// The `description` field.
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `namespace` field.
    pub namespace: Option<String>,
}

/// ACL error response
#[derive(Debug, Clone, Serialize)]
struct AclError {
    error: String,
}

impl AclError {
    fn new(msg: impl Into<String>) -> Self {
        Self { error: msg.into() }
    }
}

/// Hide token secrets from callers without `acl:write`, matching upstream
/// `aclfilter.filterToken` (`agent/structs/aclfilter/filter.go:648`).
fn redact_token_secret(token: &mut AclToken, reveal: bool) {
    if !reveal && token.secret_id.is_some() {
        token.secret_id = Some(ACL_REDACTED_SECRET.to_string());
    }
}

/// Hide OIDC client secrets from callers without `acl:write`, matching
/// upstream auth-method response filtering.
fn redact_auth_method_secret(method: &mut AuthMethod, reveal: bool) {
    if reveal {
        return;
    }
    if let Some(config) = method.config.as_mut()
        && let Some(secret) = config.get_mut("OIDCClientSecret")
    {
        *secret = serde_json::Value::String(ACL_REDACTED_SECRET.to_string());
    }
}

// ============================================================================
// ACL API Endpoints
// ============================================================================

/// GET /v1/acl/tokens
/// List all tokens
pub async fn list_tokens(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let reveal = acl_service.can_reveal_acl_secrets(&req).await;
    let mut tokens = acl_service.list_tokens().await;
    for token in &mut tokens {
        redact_token_secret(token, reveal);
    }
    let stubs: Vec<AclTokenListStub> = tokens.into_iter().map(AclTokenListStub::from).collect();
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    consul_ok(&meta).json(stubs)
}

/// GET /v1/acl/token/{accessor_id}
pub async fn get_token(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let accessor_id = path.into_inner();

    // Check if expanded=true is in query string
    let expanded = req
        .uri()
        .query()
        .map(|q| q.contains("expanded=true"))
        .unwrap_or(false);

    // Find token by accessor_id
    let token = acl_service
        .store()
        .find_token_by_accessor(&accessor_id)
        .await
        .map(|(_, t)| t);

    match token {
        Some(mut t) => {
            let reveal = acl_service.can_reveal_acl_secrets(&req).await;
            redact_token_secret(&mut t, reveal);
            let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
            if expanded {
                // Resolve policies and roles for expanded response
                let mut expanded_policies = Vec::new();
                for pl in &t.policies {
                    let key = if !pl.id.is_empty() { &pl.id } else { &pl.name };
                    if let Some(policy) = acl_service.get_policy(key).await {
                        expanded_policies.push(policy);
                    }
                }

                let mut expanded_roles = Vec::new();
                for rl in &t.roles {
                    let key = if !rl.id.is_empty() { &rl.id } else { &rl.name };
                    if let Some(role) = acl_service.get_role(key).await {
                        expanded_roles.push(role);
                    }
                }

                let response = AclTokenExpanded {
                    expanded_policies,
                    expanded_roles,
                    token: t,
                };
                consul_ok(&meta).json(response)
            } else {
                consul_ok(&meta).json(t)
            }
        }
        // Upstream `ACL.TokenRead` returns `token does not exist: ACL not found`
        // (wrapping `acl.ErrNotFound`), which the HTTP layer maps to 403 via
        // `isForbidden` (`agent/http.go:505`). Only an explicit HTTPError in
        // `ACLTokenGet` would yield 404, and that branch is unreachable.
        None => HttpResponse::Forbidden().consul_error("token does not exist: ACL not found"),
    }
}

/// Token creation request
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CreateTokenRequest {
    /// Upstream `ACLToken.Name`, omitted when unset.
    pub name: Option<String>,
    /// The `description` field.
    pub description: Option<String>,
    /// The `policies` field.
    pub policies: Option<Vec<PolicyLink>>,
    /// The `roles` field.
    pub roles: Option<Vec<RoleLink>>,
    /// The `local` field.
    pub local: Option<bool>,
    #[serde(default, rename = "ExpirationTTL")]
    /// The `expiration_ttl` field.
    pub expiration_ttl: Option<serde_json::Value>,
}

/// PUT /v1/acl/token
/// Create a new token
pub async fn create_token(
    acl_service: web::Data<AclService>,
    body: web::Json<CreateTokenRequest>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    // Collect policy identifiers - prefer ID, fallback to name
    let policies: Vec<String> = body
        .policies
        .as_ref()
        .map(|p| {
            p.iter()
                .map(|pl| {
                    if !pl.id.is_empty() {
                        pl.id.clone()
                    } else {
                        pl.name.clone()
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    // Collect role identifiers - prefer ID, fallback to name
    let roles: Vec<String> = body
        .roles
        .as_ref()
        .map(|r| {
            r.iter()
                .map(|rl| {
                    if !rl.id.is_empty() {
                        rl.id.clone()
                    } else {
                        rl.name.clone()
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let local = body.local.unwrap_or(false);

    // ExpirationTTL can be a number (nanoseconds from Go SDK) or string ("1h")
    let expiration_ttl_str: Option<String> = body.expiration_ttl.as_ref().and_then(|v| match v {
        serde_json::Value::Number(n) => {
            // Go's time.Duration serializes as nanoseconds
            n.as_u64().map(|ns| format!("{}s", ns / 1_000_000_000))
        }
        serde_json::Value::String(s) => Some(s.clone()),
        _ => None,
    });

    let token = acl_service
        .create_token_named(
            body.name.as_deref(),
            body.description.as_deref().unwrap_or(""),
            policies,
            roles,
            local,
            expiration_ttl_str.as_deref(),
        )
        .await;

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    consul_ok(&meta).json(token)
}

/// DELETE /v1/acl/token/{accessor_id}
pub async fn delete_token(
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let accessor_id = path.into_inner();

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    if acl_service.delete_token(&accessor_id).await {
        consul_ok(&meta).json(true)
    } else {
        HttpResponse::NotFound().consul_error("Token not found")
    }
}

/// GET /v1/acl/token/self
/// Returns the token associated with the current request
pub async fn get_token_self(
    acl_service: web::Data<AclService>,
    req: HttpRequest,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let secret_id = match AclService::extract_token(&req) {
        Some(t) => t,
        None => return HttpResponse::Forbidden().consul_error("ACL token required"),
    };

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    let reveal = acl_service.can_reveal_acl_secrets(&req).await;
    match acl_service.get_token(&secret_id).await {
        Some(mut token) => {
            redact_token_secret(&mut token, reveal);
            consul_ok(&meta).json(token)
        }
        None => HttpResponse::Forbidden().consul_error("ACL token not found or invalid"),
    }
}

/// PUT /v1/acl/token/{accessor_id}/clone
/// Clone an existing token
pub async fn clone_token(
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    body: web::Json<CloneTokenRequest>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let accessor_id = path.into_inner();

    // Find the token to clone
    let source_token = acl_service
        .store()
        .find_token_by_accessor(&accessor_id)
        .await
        .map(|(_, t)| t);

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    match source_token {
        Some(source) => {
            // Create a new token with the same policies
            let policies: Vec<String> = source.policies.iter().map(|p| p.name.clone()).collect();
            let description = body
                .description
                .clone()
                .unwrap_or_else(|| format!("Clone of {}", source.description));
            let roles: Vec<String> = source.roles.iter().map(|r| r.name.clone()).collect();
            let new_token = acl_service
                .create_token(&description, policies, roles, source.local, None)
                .await;
            consul_ok(&meta).json(new_token)
        }
        None => HttpResponse::NotFound().consul_error("Token not found"),
    }
}

/// PUT /v1/acl/bootstrap
/// Bootstrap the ACL system (creates initial management token)
pub async fn acl_bootstrap(
    acl_service: web::Data<AclService>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    // Check if already bootstrapped - return 403 error like Consul does
    if acl_service.is_bootstrapped().await {
        return HttpResponse::Forbidden().json(AclError::new(
            "ACL bootstrap no longer allowed (reset index: 0)",
        ));
    }

    // First bootstrap mints the management token lazily, matching upstream
    // when `acl.tokens.initial_management` is not configured.
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    if let Some(token) = acl_service.ensure_bootstrap().await {
        let response = BootstrapResponse {
            id: token.accessor_id.clone(),
            accessor_id: token.accessor_id,
            secret_id: token.secret_id.unwrap_or_default(),
            description: token.description,
            policies: token.policies,
            local: token.local,
            create_time: token.create_time,
            hash: base64::engine::general_purpose::STANDARD.encode("bootstrap"),
        };
        consul_ok(&meta).json(response)
    } else {
        HttpResponse::InternalServerError().consul_error("Failed to bootstrap ACL")
    }
}

/// Bindings resolved from an auth method's matching binding rules.
#[derive(Debug, Default)]
struct LoginBindings {
    policies: Vec<String>,
    roles: Vec<String>,
    service_identities: Vec<ServiceIdentity>,
    node_identities: Vec<NodeIdentity>,
    templated_policies: Vec<TemplatedPolicyLink>,
}

/// POST /v1/acl/login
/// Login with an auth method to get a token
pub async fn acl_login(
    acl_service: web::Data<AclService>,
    body: web::Json<LoginRequest>,
    index_provider: web::Data<ConsulIndexProvider>,
    dc_config: web::Data<ConsulDatacenterConfig>,
) -> HttpResponse {
    // Check if auth method exists
    let auth_method = match acl_service.get_auth_method(&body.auth_method).await {
        Some(m) => m,
        None => {
            return HttpResponse::NotFound()
                .consul_error(format!("Auth method '{}' not found", body.auth_method));
        }
    };

    // Upstream loads a validator for the auth method and calls ValidateLogin
    // before minting a token. Keep the ACL-disabled posture permissive so the
    // default compatibility matrix still works; enforce it whenever ACLs are
    // actually enabled.
    let claims = if acl_service.is_enabled() {
        let method_type = auth_method.method_type.trim().to_ascii_lowercase();
        if !matches!(method_type.as_str(), "jwt" | "oidc") {
            return HttpResponse::BadRequest().consul_error(format!(
                "ACL auth method type '{}' is not supported for login",
                auth_method.method_type
            ));
        }
        match crate::oidc::validate_login_jwt(
            &auth_method.config,
            body.bearer_token.as_deref().unwrap_or(""),
        )
        .await
        {
            Ok(claims) => claims,
            Err(e) => {
                warn!(
                    auth_method = %body.auth_method,
                    error = %e,
                    "ACL login rejected: bearer token validation failed"
                );
                return HttpResponse::Unauthorized()
                    .consul_error(format!("ACL login failed: {}", e));
            }
        }
    } else {
        HashMap::new()
    };

    // Apply binding rules: map the auth method's rules to all five upstream
    // binding types. With ACLs on, verified claims drive selectors and `${...}`
    // interpolation. With ACLs off, retain the legacy compatibility path.
    let bindings = if acl_service.is_enabled() {
        apply_oidc_binding_rules(
            acl_service.as_ref(),
            &auth_method,
            &claims,
            &dc_config.datacenter,
        )
        .await
    } else {
        let mut policies = Vec::new();
        let mut roles = Vec::new();
        let binding_rules = acl_service
            .list_binding_rules()
            .await
            .into_iter()
            .filter(|r| r.auth_method == body.auth_method);
        for br in binding_rules {
            match br.bind_type.as_str() {
                "policy" => {
                    if let Some(policy) = acl_service.get_policy(&br.bind_name).await {
                        policies.push(if !policy.id.is_empty() {
                            policy.id
                        } else {
                            policy.name
                        });
                    }
                }
                "role" => {
                    if let Some(role) = acl_service.get_role(&br.bind_name).await {
                        roles.push(if !role.id.is_empty() {
                            role.id
                        } else {
                            role.name
                        });
                    }
                }
                "service" => {
                    // Legacy compatibility: resolve a service identity to a
                    // policy with the same name when one exists.
                    if let Some(policy) = acl_service.get_policy(&br.bind_name).await {
                        policies.push(if !policy.id.is_empty() {
                            policy.id
                        } else {
                            policy.name
                        });
                    }
                }
                _ => {}
            }
        }
        LoginBindings {
            policies,
            roles,
            ..Default::default()
        }
    };

    // Mint through create_token_with_bindings so cluster mode replicates the
    // token via Raft and the auth method's max_token_ttl is applied uniformly.
    let description = format!("Login token via {}", body.auth_method);
    let token = acl_service
        .create_token_with_bindings(
            &description,
            bindings.policies,
            bindings.roles,
            Some(bindings.service_identities),
            Some(bindings.node_identities),
            Some(bindings.templated_policies),
            auth_method.token_locality.as_deref() == Some("local"),
            auth_method.max_token_ttl.as_deref(),
        )
        .await;

    let response = LoginResponse {
        accessor_id: token.accessor_id.clone(),
        secret_id: token.secret_id.clone().unwrap_or_default(),
        description: token.description.clone(),
        policies: token.policies.clone(),
        roles: token.roles.clone(),
        service_identities: token.service_identities.clone(),
        node_identities: token.node_identities.clone(),
        templated_policies: token.templated_policies.clone(),
        local: token.local,
        auth_method: Some(body.auth_method.clone()),
        expiration_time: token.expiration_time.clone(),
        create_time: token.create_time.clone(),
    };

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    consul_ok(&meta).json(response)
}

/// POST /v1/acl/logout
/// Logout and invalidate the current token
pub async fn acl_logout(
    acl_service: web::Data<AclService>,
    req: HttpRequest,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let secret_id = match AclService::extract_token(&req) {
        Some(t) => t,
        None => return HttpResponse::Forbidden().consul_error("ACL token required"),
    };

    // Don't allow logging out the bootstrap token
    if let Some(token) = acl_service.get_token(&secret_id).await
        && token.accessor_id == BOOTSTRAP_ACCESSOR_ID
    {
        return HttpResponse::Forbidden().consul_error("Cannot logout bootstrap token");
    }

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));

    // Find and delete the token
    if let Some(token) = acl_service.get_token(&secret_id).await
        && acl_service.delete_token(&token.accessor_id).await
    {
        consul_ok(&meta).json(true)
    } else {
        HttpResponse::NotFound().consul_error("Token not found")
    }
}

/// Helper function to parse duration strings in Go format.
/// Supports simple formats like "1h", "30m", "24h" and compound formats like "1h0m0s", "2h30m15s".
fn parse_duration(s: &str) -> Option<std::time::Duration> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }

    // Try compound Go duration format: e.g. "1h0m0s", "2h30m", "45s", "1h30s"
    let mut total_secs: u64 = 0;
    let mut current_num = String::new();
    let mut matched_any = false;

    for ch in s.chars() {
        if ch.is_ascii_digit() || ch == '.' {
            current_num.push(ch);
        } else {
            if current_num.is_empty() {
                return None;
            }
            let num: f64 = current_num.parse().ok()?;
            current_num.clear();
            matched_any = true;
            match ch {
                'h' | 'H' => total_secs += (num * 3600.0) as u64,
                'm' | 'M' => total_secs += (num * 60.0) as u64,
                's' | 'S' => total_secs += num as u64,
                _ => return None,
            }
        }
    }

    // If there is a trailing number with no unit, treat it as seconds
    if !current_num.is_empty() {
        let num: u64 = current_num.parse().ok()?;
        total_secs += num;
        matched_any = true;
    }

    if matched_any {
        Some(std::time::Duration::from_secs(total_secs))
    } else {
        None
    }
}

/// GET /v1/acl/policies
/// List all policies
pub async fn list_policies(
    acl_service: web::Data<AclService>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let policies = acl_service.list_policies().await;
    let stubs: Vec<AclPolicyListStub> = policies.into_iter().map(AclPolicyListStub::from).collect();
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    consul_ok(&meta).json(stubs)
}

/// GET /v1/acl/policy/{id}
pub async fn get_policy(
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let id = path.into_inner();

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    match acl_service.get_policy(&id).await {
        Some(policy) => consul_ok(&meta).json(policy),
        // Upstream `acl.ACLResourceNotExistError("policy", ...)`.
        None => {
            HttpResponse::NotFound().consul_error("Requested policy does not exist: ACL not found")
        }
    }
}

/// DELETE /v1/acl/policy/{id}
pub async fn delete_policy(
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let id = path.into_inner();

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    if acl_service.delete_policy(&id).await {
        consul_ok(&meta).json(true)
    } else {
        HttpResponse::NotFound().consul_error("Policy not found")
    }
}

/// Policy creation request
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CreatePolicyRequest {
    /// The `name` field.
    pub name: String,
    /// The `description` field.
    pub description: Option<String>,
    /// The `rules` field.
    pub rules: String,
    /// The `datacenters` field.
    pub datacenters: Option<Vec<String>>,
}

/// PUT /v1/acl/policy
/// Create a new policy
pub async fn create_policy(
    acl_service: web::Data<AclService>,
    body: web::Json<CreatePolicyRequest>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    match acl_service
        .create_policy(
            &body.name,
            body.description.as_deref().unwrap_or(""),
            &body.rules,
            body.datacenters.clone(),
        )
        .await
    {
        Ok(policy) => {
            let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
            consul_ok(&meta).json(policy)
        }
        Err(e) if e.starts_with("Invalid ACL rules") => {
            HttpResponse::BadRequest().consul_error(ConsulError::new(&e))
        }
        Err(e) => HttpResponse::InternalServerError().consul_error(ConsulError::new(&e)),
    }
}

// ============================================================================
// ACL Role API Endpoints
// ============================================================================

/// Role creation/update request
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RoleRequest {
    /// The `name` field.
    pub name: String,
    /// The `description` field.
    pub description: Option<String>,
    /// The `policies` field.
    pub policies: Option<Vec<PolicyLink>>,
    /// The `service_identities` field.
    pub service_identities: Option<Vec<ServiceIdentity>>,
    /// The `node_identities` field.
    pub node_identities: Option<Vec<NodeIdentity>>,
}

/// GET /v1/acl/roles
/// List all roles
pub async fn list_roles(
    acl_service: web::Data<AclService>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let roles = acl_service.list_roles().await;
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    consul_ok(&meta).json(roles)
}

/// PUT /v1/acl/role
/// Create a new role
pub async fn create_role(
    acl_service: web::Data<AclService>,
    body: web::Json<RoleRequest>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let policies: Vec<String> = body
        .policies
        .as_ref()
        .map(|p| {
            p.iter()
                .map(|pl| {
                    if !pl.id.is_empty() {
                        pl.id.clone()
                    } else {
                        pl.name.clone()
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let role = acl_service
        .create_role(
            &body.name,
            body.description.as_deref().unwrap_or(""),
            policies,
            body.service_identities.clone(),
            body.node_identities.clone(),
        )
        .await;

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    consul_ok(&meta).json(role)
}

/// GET /v1/acl/role/{id}
/// Get a role by ID or name
pub async fn get_role(
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let id = path.into_inner();

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    match acl_service.get_role(&id).await {
        Some(role) => consul_ok(&meta).json(role),
        None => {
            HttpResponse::NotFound().consul_error("Requested role does not exist: ACL not found")
        }
    }
}

/// PUT /v1/acl/role/{id}
/// Update an existing role
pub async fn update_role(
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    body: web::Json<RoleRequest>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let id = path.into_inner();

    let policies: Option<Vec<String>> = body
        .policies
        .as_ref()
        .map(|p| p.iter().map(|pl| pl.name.clone()).collect());

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    match acl_service
        .update_role(
            &id,
            Some(&body.name),
            body.description.as_deref(),
            policies,
            body.service_identities.clone(),
            body.node_identities.clone(),
        )
        .await
    {
        Some(role) => consul_ok(&meta).json(role),
        None => HttpResponse::NotFound().consul_error("Role not found"),
    }
}

/// DELETE /v1/acl/role/{id}
/// Delete a role
pub async fn delete_role(
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let id = path.into_inner();

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    if acl_service.delete_role(&id).await {
        consul_ok(&meta).json(true)
    } else {
        HttpResponse::NotFound().consul_error("Role not found")
    }
}

// ============================================================================
// ACL Auth Method API Endpoints
// ============================================================================

/// Auth method creation/update request
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AuthMethodRequest {
    /// The `name` field.
    pub name: String,
    #[serde(rename = "Type")]
    /// The `method_type` field.
    pub method_type: String,
    /// The `display_name` field.
    pub display_name: Option<String>,
    /// The `description` field.
    pub description: Option<String>,
    /// The `max_token_ttl` field.
    pub max_token_ttl: Option<String>,
    /// The `token_locality` field.
    pub token_locality: Option<String>,
    /// The `config` field.
    pub config: Option<HashMap<String, serde_json::Value>>,
}

/// GET /v1/acl/auth-methods
/// List all auth methods
pub async fn list_auth_methods(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let reveal = acl_service.can_reveal_acl_secrets(&req).await;
    let mut methods = acl_service.list_auth_methods().await;
    for method in &mut methods {
        redact_auth_method_secret(method, reveal);
    }
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    consul_ok(&meta).json(methods)
}

/// PUT /v1/acl/auth-method
/// Create a new auth method
pub async fn create_auth_method(
    acl_service: web::Data<AclService>,
    body: web::Json<AuthMethodRequest>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let method = acl_service
        .create_auth_method(
            &body.name,
            &body.method_type,
            body.display_name.as_deref(),
            body.description.as_deref(),
            body.max_token_ttl.as_deref(),
            body.token_locality.as_deref(),
            body.config.clone(),
        )
        .await;

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    consul_ok(&meta).json(method)
}

/// GET /v1/acl/auth-method/{name}
/// Get an auth method by name
pub async fn get_auth_method(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let name = path.into_inner();

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    let reveal = acl_service.can_reveal_acl_secrets(&req).await;
    match acl_service.get_auth_method(&name).await {
        Some(mut method) => {
            redact_auth_method_secret(&mut method, reveal);
            consul_ok(&meta).json(method)
        }
        None => HttpResponse::NotFound().consul_error("Auth method not found"),
    }
}

/// PUT /v1/acl/auth-method/{name}
/// Update an existing auth method
pub async fn update_auth_method(
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    body: web::Json<AuthMethodRequest>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let name = path.into_inner();

    match acl_service
        .update_auth_method(
            &name,
            Some(&body.method_type),
            body.display_name.as_deref(),
            body.description.as_deref(),
            body.max_token_ttl.as_deref(),
            body.token_locality.as_deref(),
            body.config.clone(),
        )
        .await
    {
        Some(method) => {
            let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
            consul_ok(&meta).json(method)
        }
        None => HttpResponse::NotFound().consul_error("Auth method not found"),
    }
}

/// DELETE /v1/acl/auth-method/{name}
/// Delete an auth method
pub async fn delete_auth_method(
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let name = path.into_inner();

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    if acl_service.delete_auth_method(&name).await {
        consul_ok(&meta).json(true)
    } else {
        HttpResponse::NotFound().consul_error("Auth method not found")
    }
}

/// ACL Binding Rule structure
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct BindingRule {
    #[serde(rename = "ID")]
    /// The `id` field.
    pub id: String,
    /// The `description` field.
    pub description: String,
    /// The `auth_method` field.
    pub auth_method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `selector` field.
    pub selector: Option<String>,
    /// The `bind_type` field.
    pub bind_type: String,
    /// The `bind_name` field.
    pub bind_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `bind_vars` field.
    pub bind_vars: Option<HashMap<String, String>>,
    /// The `create_index` field.
    pub create_index: u64,
    /// The `modify_index` field.
    pub modify_index: u64,
}

/// Binding Rule create/update request
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct BindingRuleRequest {
    #[serde(default)]
    /// The `description` field.
    pub description: Option<String>,
    /// The `auth_method` field.
    pub auth_method: String,
    #[serde(default)]
    /// The `selector` field.
    pub selector: Option<String>,
    /// The `bind_type` field.
    pub bind_type: String,
    /// The `bind_name` field.
    pub bind_name: String,
    #[serde(default)]
    /// The `bind_vars` field.
    pub bind_vars: Option<HashMap<String, String>>,
}

/// ACL Replication status
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AclReplicationStatus {
    /// The `enabled` field.
    pub enabled: bool,
    /// The `running` field.
    pub running: bool,
    /// The `source_datacenter` field.
    pub source_datacenter: String,
    /// The `replication_type` field.
    pub replication_type: String,
    /// The `replicated_index` field.
    pub replicated_index: u64,
    /// The `replicated_role_index` field.
    pub replicated_role_index: u64,
    /// The `replicated_token_index` field.
    pub replicated_token_index: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `last_success` field.
    pub last_success: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `last_error` field.
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `last_error_message` field.
    pub last_error_message: Option<String>,
}

/// Templated policy response — matches Consul's `ACLTemplatedPolicyResponse`.
///
/// All fields are always serialized (even when empty) to match Consul
/// behavior, where `Schema`/`Template`/`Description` are plain `string`
/// fields without `omitempty`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TemplatedPolicy {
    /// The `template_name` field.
    pub template_name: String,
    /// The `schema` field.
    pub schema: String,
    /// The `template` field.
    pub template: String,
    /// The `description` field.
    pub description: String,
}

/// Templated policy variables — matches Consul's `ACLTemplatedPolicyVariables`.
///
/// Sent as the request body to the preview endpoint. `Name` is optional:
/// templates without a JSON schema (dns, nomad-server, nomad-client) do not
/// require it. The JSON field is lowercase `name` to match Consul's
/// `json:"name,omitempty"` tag.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TemplatedPolicyVariables {
    #[serde(rename = "name", skip_serializing_if = "Option::is_none")]
    /// The `name` field.
    pub name: Option<String>,
}

/// Templated policy attached to a token by a binding rule.
///
/// Mirrors Consul's `api.ACLTemplatedPolicy` wire fields. Rules are rendered on
/// demand from the built-in template, so no synthetic policy needs to be
/// persisted in the policy store.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TemplatedPolicyLink {
    /// The `template_name` field.
    pub template_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `template_variables` field.
    pub template_variables: Option<TemplatedPolicyVariables>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `datacenters` field.
    pub datacenters: Option<Vec<String>>,
}

/// Synthetic policy — matches the `ACLPolicy` returned by Consul's preview
/// endpoint. Only the fields populated by `SyntheticPolicy()` are included.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct SyntheticPolicy {
    #[serde(rename = "ID")]
    /// The `id` field.
    pub id: String,
    /// The `name` field.
    pub name: String,
    /// The `description` field.
    pub description: String,
    /// The `rules` field.
    pub rules: String,
}

// ============================================================================
// Built-in templated policy templates (byte-identical to Consul's .hcl files)
// ============================================================================

/// JSON schema for templated policies that require a `name` variable
/// (service, node, api-gateway). Byte-identical to Consul's embedded
/// `service.json` / `node.json` / `api-gateway.json` schema files.
const NAME_VARIABLE_SCHEMA: &str = "{\n\t\"type\": \"object\",\n\t\"properties\": {\n\t\t\"name\": { \"type\": \"string\", \"$ref\": \"#/definitions/min-length-one\" }\n\t},\n\t\"required\": [\"name\"],\n\t\"definitions\": {\n\t\t\"min-length-one\": {\n\t\t\t\t\"type\": \"string\",\n\t\t\t\t\"minLength\": 1\n\t\t}\n\t}\n}";

/// builtin/service template — byte-identical to Consul's `service.hcl`.
const SERVICE_TEMPLATE: &str = "\nservice \"{{.Name}}\" {\n\tpolicy = \"write\"\n}\nservice \"{{.Name}}-sidecar-proxy\" {\n\tpolicy = \"write\"\n}\nservice_prefix \"\" {\n\tpolicy = \"read\"\n}\nnode_prefix \"\" {\n\tpolicy = \"read\"\n}";
const SERVICE_DESCRIPTION: &str = "Gives the token or role permissions to register a service and discover services in the Consul catalog. It also gives the specified service's sidecar proxy the permission to discover and route traffic to other services.";

/// builtin/node template — byte-identical to Consul's `node.hcl`.
const NODE_TEMPLATE: &str = "\nnode \"{{.Name}}\" {\n\tpolicy = \"write\"\n}\nservice_prefix \"\" {\n\tpolicy = \"read\"\n}";
const NODE_DESCRIPTION: &str = "Gives the token or role permissions for a register an agent/node into the catalog. A node is typically a consul agent but can also be a physical server, cloud instance or a container.";

/// builtin/dns template — byte-identical to Consul's `dns.hcl`.
const DNS_TEMPLATE: &str = "\nnode_prefix \"\" {\n\tpolicy = \"read\"\n}\nservice_prefix \"\" {\n\tpolicy = \"read\"\n}\nquery_prefix \"\" {\n\tpolicy = \"read\"\n}";
const DNS_DESCRIPTION: &str =
    "Gives the token or role permissions for the Consul DNS to query services in the network.";

/// builtin/nomad-server template — byte-identical to Consul's `nomad-server.hcl`.
const NOMAD_SERVER_TEMPLATE: &str = "\nacl = \"write\"\nagent_prefix \"\" {\n  policy = \"read\"\n}\nnode_prefix \"\" {\n  policy = \"read\"\n}\nservice_prefix \"\" {\n  policy = \"write\"\n}";
const NOMAD_SERVER_DESCRIPTION: &str =
    "Gives the token or role permissions required for integration with a nomad server.";

/// builtin/api-gateway template — byte-identical to Consul's `api-gateway.hcl`.
const API_GATEWAY_TEMPLATE: &str = "mesh = \"read\"\nnode_prefix \"\" {\n\tpolicy = \"read\"\n}\nservice_prefix \"\" {\n\tpolicy = \"read\"\n}\nservice \"{{.Name}}\" {\n\tpolicy = \"write\"\n}";
const API_GATEWAY_DESCRIPTION: &str =
    "Gives the token or role permissions for a Consul api gateway";

/// builtin/nomad-client template — byte-identical to Consul's `nomad-client.hcl`.
const NOMAD_CLIENT_TEMPLATE: &str = "agent_prefix \"\" {\n  policy = \"read\"\n}\nnode_prefix \"\" {\n  policy = \"read\"\n}\nservice_prefix \"\" {\n  policy = \"write\"\n}\nkey_prefix \"\" {\n  policy = \"read\"\n}";
const NOMAD_CLIENT_DESCRIPTION: &str =
    "Gives the token or role permissions required for integration with a nomad client.";

/// Returns all 6 built-in templated policies as `(template_name, schema,
/// template, description)` tuples, matching Consul's
/// `aclTemplatedPoliciesList` map.
fn builtin_templates() -> Vec<(&'static str, &'static str, &'static str, &'static str)> {
    vec![
        (
            "builtin/service",
            NAME_VARIABLE_SCHEMA,
            SERVICE_TEMPLATE,
            SERVICE_DESCRIPTION,
        ),
        (
            "builtin/node",
            NAME_VARIABLE_SCHEMA,
            NODE_TEMPLATE,
            NODE_DESCRIPTION,
        ),
        ("builtin/dns", "", DNS_TEMPLATE, DNS_DESCRIPTION),
        (
            "builtin/nomad-server",
            "",
            NOMAD_SERVER_TEMPLATE,
            NOMAD_SERVER_DESCRIPTION,
        ),
        (
            "builtin/api-gateway",
            NAME_VARIABLE_SCHEMA,
            API_GATEWAY_TEMPLATE,
            API_GATEWAY_DESCRIPTION,
        ),
        (
            "builtin/nomad-client",
            "",
            NOMAD_CLIENT_TEMPLATE,
            NOMAD_CLIENT_DESCRIPTION,
        ),
    ]
}

/// Render a template by substituting `{{.Name}}` with the provided name.
///
/// Mirrors Consul's Go `text/template` execution: when no name is supplied
/// the template is returned verbatim (the `{{.Name}}` placeholder is left
/// untouched for schema-less templates that never reference it).
fn render_template(template: &str, name: Option<&str>) -> String {
    match name {
        Some(n) => template.replace("{{.Name}}", n),
        None => template.to_string(),
    }
}

/// Validate templated policy variables against the template's JSON schema.
///
/// Mirrors Consul's `ACLTemplatedPolicy.ValidateTemplatedPolicy`:
/// - Empty schema → no validation required.
/// - Non-empty schema requires `name` (minLength 1).
/// - `builtin/service` and `builtin/node` additionally require a valid
///   identity name (lowercase alphanumeric, `-` and `_` only).
fn validate_template_variables(
    template_name: &str,
    schema: &str,
    variables: &TemplatedPolicyVariables,
) -> Result<(), String> {
    if schema.is_empty() {
        return Ok(());
    }

    let name = variables.name.as_deref().unwrap_or("");
    if name.is_empty() {
        return Err("name is required".to_string());
    }

    // Additional identity-name validation for service and node templates.
    // Only lowercase alphanumeric characters, '-' and '_' are allowed.
    if (template_name == "builtin/service" || template_name == "builtin/node")
        && !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        let kind = if template_name == "builtin/service" {
            "service"
        } else {
            "node"
        };
        return Err(format!(
            "{} identity \"{}\" has an invalid name. Only lowercase alphanumeric characters, '-' and '_' are allowed",
            kind, name
        ));
    }

    Ok(())
}

/// Generate a deterministic synthetic policy ID from the rendered rules.
///
/// Consul uses FNV-128a; batata uses SHA-256 (first 32 hex chars) since a
/// 128-bit FNV implementation is not readily available. The ID only needs to
/// be deterministic for a given rules string, not byte-compatible with
/// Consul.
fn synthetic_policy_id(rules: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(rules.as_bytes());
    let result = hasher.finalize();
    result.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Token update request
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TokenUpdateRequest {
    #[serde(skip_serializing_if = "Option::is_none", rename = "AccessorID")]
    /// The `accessor_id` field.
    pub accessor_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `description` field.
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `policies` field.
    pub policies: Option<Vec<PolicyLink>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `roles` field.
    pub roles: Option<Vec<RoleLink>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `local` field.
    pub local: Option<bool>,
}

/// Policy update request
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PolicyUpdateRequest {
    #[serde(rename = "ID", skip_serializing_if = "Option::is_none")]
    /// The `id` field.
    pub id: Option<String>,
    /// The `name` field.
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `description` field.
    pub description: Option<String>,
    /// The `rules` field.
    pub rules: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// The `datacenters` field.
    pub datacenters: Option<Vec<String>>,
}

// ============================================================================
// Missing ACL Service methods (in-memory)
// ============================================================================

impl AclService {
    /// Update an existing token
    pub async fn update_token(
        &self,
        accessor_id: &str,
        update: TokenUpdateRequest,
    ) -> Option<AclToken> {
        let now = go_rfc3339_nano();
        let (secret_key, mut token) = self.store.find_token_by_accessor(accessor_id).await?;

        if let Some(desc) = update.description {
            token.description = desc;
        }
        if let Some(policies) = update.policies {
            token.policies = policies;
        }
        if let Some(roles) = update.roles {
            token.roles = roles;
        }
        if let Some(local) = update.local {
            token.local = local;
        }
        token.modify_time = now;

        self.store.put_token(&secret_key, &token).await;
        TOKEN_CACHE.invalidate(&secret_key);

        if let Some(ref raft) = self.raft_node {
            let token_json = serde_json::to_string(&token).unwrap_or_default();
            match raft
                .write(ConsulRaftRequest::ACLTokenSet {
                    accessor_id: token.accessor_id.clone(),
                    token_json,
                })
                .await
            {
                Ok(r) if !r.success => {
                    error!("Raft ACLTokenSet (update) rejected: {:?}", r.message);
                }
                Err(e) => {
                    error!("Raft ACLTokenSet (update) failed: {}", e);
                }
                _ => {}
            }
        }
        Some(token)
    }

    /// Update an existing policy
    pub async fn update_policy(
        &self,
        id: &str,
        update: PolicyUpdateRequest,
    ) -> Result<AclPolicy, String> {
        self.validate_rules(&update.rules)?;
        let now = go_rfc3339_nano();
        let mut policy = self
            .store
            .get_policy(id)
            .await
            .ok_or_else(|| format!("Policy not found: {}", id))?;

        let old_name = policy.name.clone();
        policy.name = update.name;
        if let Some(desc) = update.description {
            policy.description = desc;
        }
        policy.rules = update.rules;
        policy.datacenters = update.datacenters;
        policy.modify_time = now;

        // Update name mapping if name changed
        if old_name != policy.name {
            self.store.remove_policy_name_index(&old_name).await;
            POLICY_CACHE.invalidate(&old_name);
        }
        self.store.put_policy(&policy).await;
        // Invalidate caches for this policy
        POLICY_CACHE.invalidate(&policy.id);
        POLICY_CACHE.invalidate(&policy.name);
        PARSED_RULES_CACHE.invalidate(&policy.id);

        if let Some(ref raft) = self.raft_node {
            let policy_json = serde_json::to_string(&policy).unwrap_or_default();
            match raft
                .write(ConsulRaftRequest::ACLPolicySet {
                    id: policy.id.clone(),
                    policy_json,
                })
                .await
            {
                Ok(r) if !r.success => {
                    error!("Raft ACLPolicySet (update) rejected: {:?}", r.message);
                }
                Err(e) => {
                    error!("Raft ACLPolicySet (update) failed: {}", e);
                }
                _ => {}
            }
        }
        Ok(policy)
    }

    /// Create a binding rule
    pub async fn create_binding_rule(&self, req: BindingRuleRequest) -> BindingRule {
        let rule = BindingRule {
            id: uuid::Uuid::new_v4().to_string(),
            description: req.description.unwrap_or_default(),
            auth_method: req.auth_method,
            selector: req.selector,
            bind_type: req.bind_type,
            bind_name: req.bind_name,
            bind_vars: req.bind_vars,
            create_index: 1,
            modify_index: 1,
        };
        self.store.put_binding_rule(&rule).await;

        if let Some(ref raft) = self.raft_node {
            let rule_json = serde_json::to_string(&rule).unwrap_or_default();
            match raft
                .write(ConsulRaftRequest::ACLBindingRuleSet {
                    id: rule.id.clone(),
                    rule_json,
                })
                .await
            {
                Ok(r) if !r.success => {
                    error!("Raft ACLBindingRuleSet rejected: {:?}", r.message);
                }
                Err(e) => {
                    error!("Raft ACLBindingRuleSet failed: {}", e);
                }
                _ => {}
            }
        }
        rule
    }

    /// Get a binding rule by ID
    pub async fn get_binding_rule(&self, id: &str) -> Option<BindingRule> {
        self.store.get_binding_rule(id).await
    }

    /// Update a binding rule
    pub async fn update_binding_rule(
        &self,
        id: &str,
        req: BindingRuleRequest,
    ) -> Option<BindingRule> {
        let mut rule = self.store.get_binding_rule(id).await?;
        if let Some(desc) = req.description {
            rule.description = desc;
        }
        rule.auth_method = req.auth_method;
        rule.selector = req.selector;
        rule.bind_type = req.bind_type;
        rule.bind_name = req.bind_name;
        rule.bind_vars = req.bind_vars;
        rule.modify_index += 1;
        self.store.put_binding_rule(&rule).await;

        if let Some(ref raft) = self.raft_node {
            let rule_json = serde_json::to_string(&rule).unwrap_or_default();
            match raft
                .write(ConsulRaftRequest::ACLBindingRuleSet {
                    id: rule.id.clone(),
                    rule_json,
                })
                .await
            {
                Ok(r) if !r.success => {
                    error!("Raft ACLBindingRuleSet (update) rejected: {:?}", r.message);
                }
                Err(e) => {
                    error!("Raft ACLBindingRuleSet (update) failed: {}", e);
                }
                _ => {}
            }
        }
        Some(rule)
    }

    /// Delete a binding rule
    pub async fn delete_binding_rule(&self, id: &str) -> bool {
        let removed = self.store.remove_binding_rule(id).await;
        if removed && let Some(ref raft) = self.raft_node {
            match raft
                .write(ConsulRaftRequest::ACLBindingRuleDelete { id: id.to_string() })
                .await
            {
                Ok(r) if !r.success => {
                    error!("Raft ACLBindingRuleDelete rejected: {:?}", r.message);
                }
                Err(e) => {
                    error!("Raft ACLBindingRuleDelete failed: {}", e);
                }
                _ => {}
            }
        }
        removed
    }

    /// List binding rules
    pub async fn list_binding_rules(&self) -> Vec<BindingRule> {
        self.store.list_binding_rules().await
    }
}

// ============================================================================
// Missing ACL HTTP handlers (in-memory)
// ============================================================================

/// PUT /v1/acl/token/{id} - Update token
pub async fn update_token(
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    body: web::Json<TokenUpdateRequest>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let accessor_id = path.into_inner();
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    match acl_service
        .update_token(&accessor_id, body.into_inner())
        .await
    {
        Some(token) => consul_ok(&meta).json(token),
        None => HttpResponse::NotFound().consul_error("Token not found"),
    }
}

/// PUT /v1/acl/policy/{id} - Update policy
pub async fn update_policy(
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    body: web::Json<PolicyUpdateRequest>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let id = path.into_inner();
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    match acl_service.update_policy(&id, body.into_inner()).await {
        Ok(policy) => consul_ok(&meta).json(policy),
        Err(e) if e.starts_with("Policy not found") => HttpResponse::NotFound().consul_error(&e),
        Err(e) => HttpResponse::BadRequest().consul_error(&e),
    }
}

/// GET /v1/acl/policy/name/{name} - Get policy by name
pub async fn get_policy_by_name(
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let name = path.into_inner();
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    match acl_service.get_policy(&name).await {
        Some(policy) => consul_ok(&meta).json(policy),
        None => {
            HttpResponse::NotFound().consul_error("Requested policy does not exist: ACL not found")
        }
    }
}

/// GET /v1/acl/role/name/{name} - Get role by name
pub async fn get_role_by_name(
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let name = path.into_inner();
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    match acl_service.get_role(&name).await {
        Some(role) => consul_ok(&meta).json(role),
        None => {
            HttpResponse::NotFound().consul_error("Requested role does not exist: ACL not found")
        }
    }
}

/// GET /v1/acl/replication - ACL replication status
pub async fn acl_replication(
    acl_service: web::Data<AclService>,
    dc_config: web::Data<ConsulDatacenterConfig>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let raft_enabled = acl_service.is_raft_enabled();
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    consul_ok(&meta).json(AclReplicationStatus {
        enabled: raft_enabled,
        running: raft_enabled,
        source_datacenter: dc_config.primary_datacenter.clone(),
        replication_type: "tokens".to_string(),
        replicated_index: index_provider.current_index(ConsulTable::ACL),
        replicated_role_index: 0,
        replicated_token_index: index_provider.current_index(ConsulTable::ACL),
        last_success: None,
        last_error: None,
        last_error_message: None,
    })
}

/// GET /v1/acl/binding-rules - List binding rules
pub async fn list_binding_rules(
    acl_service: web::Data<AclService>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    consul_ok(&meta).json(acl_service.list_binding_rules().await)
}

/// Validate a binding rule at the API boundary, mirroring upstream
/// `auth.IsValidBindingRule` and `BindingRule.Validate`.
fn validate_binding_rule_request(req: &BindingRuleRequest) -> Result<(), String> {
    let bind_type = req.bind_type.trim();
    if !matches!(
        bind_type,
        "policy" | "role" | "service" | "node" | "templated-policy"
    ) {
        return Err(format!("invalid BindType {bind_type:?}"));
    }
    if req.bind_name.trim().is_empty() {
        return Err("BindName must not be empty".to_string());
    }
    // Upstream `auth.IsValidBindingRule` interpolates `${...}` with fake
    // projected variables ("fake") before checking the computed name.
    let fake_vars = fake_projected_vars(
        std::iter::once(req.bind_name.as_str())
            .chain(req.selector.as_deref())
            .chain(
                req.bind_vars
                    .as_ref()
                    .into_iter()
                    .flat_map(|vars| vars.values().map(String::as_str)),
            ),
    );
    if matches!(bind_type, "service" | "node") {
        let name = interpolate_hil(&req.bind_name, &fake_vars)
            .map_err(|error| format!("invalid {} identity name: {}", bind_type, error))?;
        if !is_valid_identity_name(&name) {
            return Err(format!("invalid {} identity name: {}", bind_type, name));
        }
    }
    if let Some(selector) = req.selector.as_deref() {
        validate_selector(selector)?;
    }
    if bind_type == "templated-policy" {
        let name = req
            .bind_vars
            .as_ref()
            .and_then(bind_var_name)
            .map(|value| interpolate_hil(value, &fake_vars))
            .transpose()?;
        let variables = TemplatedPolicyVariables { name };
        let schema = builtin_templates()
            .into_iter()
            .find(|(name, _, _, _)| *name == req.bind_name)
            .map(|(_, schema, _, _)| schema)
            .ok_or_else(|| format!("templated policy {:?} does not exist", req.bind_name))?;
        validate_template_variables(&req.bind_name, schema, &variables)?;
    }
    Ok(())
}

/// PUT /v1/acl/binding-rule - Create binding rule
pub async fn create_binding_rule(
    acl_service: web::Data<AclService>,
    body: web::Json<BindingRuleRequest>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let request = body.into_inner();
    if let Err(error) = validate_binding_rule_request(&request) {
        return HttpResponse::BadRequest().consul_error(error);
    }
    let rule = acl_service.create_binding_rule(request).await;
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    consul_ok(&meta).json(rule)
}

/// GET /v1/acl/binding-rule/{id} - Get binding rule
pub async fn get_binding_rule(
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let id = path.into_inner();
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    match acl_service.get_binding_rule(&id).await {
        Some(rule) => consul_ok(&meta).json(rule),
        None => HttpResponse::NotFound().consul_error("Binding rule not found"),
    }
}

/// PUT /v1/acl/binding-rule/{id} - Update binding rule
pub async fn update_binding_rule(
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    body: web::Json<BindingRuleRequest>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let id = path.into_inner();
    let request = body.into_inner();
    if let Err(error) = validate_binding_rule_request(&request) {
        return HttpResponse::BadRequest().consul_error(error);
    }
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    match acl_service.update_binding_rule(&id, request).await {
        Some(rule) => consul_ok(&meta).json(rule),
        None => HttpResponse::NotFound().consul_error("Binding rule not found"),
    }
}

/// DELETE /v1/acl/binding-rule/{id} - Delete binding rule
pub async fn delete_binding_rule(
    acl_service: web::Data<AclService>,
    path: web::Path<String>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let id = path.into_inner();
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    if acl_service.delete_binding_rule(&id).await {
        consul_ok(&meta).json(true)
    } else {
        HttpResponse::NotFound().consul_error("Binding rule not found")
    }
}

/// GET /v1/acl/templated-policies - List templated policies
///
/// Returns a `map[string]ACLTemplatedPolicyResponse` with all 6 built-in
/// templates, matching Consul's `ACLTemplatedPolicyList` handler.
pub async fn list_templated_policies(
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let mut policies = HashMap::new();
    for (name, schema, template, description) in builtin_templates() {
        policies.insert(
            name.to_string(),
            TemplatedPolicy {
                template_name: name.to_string(),
                schema: schema.to_string(),
                template: template.to_string(),
                description: description.to_string(),
            },
        );
    }
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    consul_ok(&meta).json(policies)
}

/// GET /v1/acl/templated-policy/name/{name} - Get templated policy by name
///
/// Returns a single `ACLTemplatedPolicyResponse` with `TemplateName`,
/// `Schema`, `Template`, and `Description` (all strings, even when empty).
pub async fn get_templated_policy(
    path: web::Path<String>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let name = path.into_inner();
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));

    for (tpl_name, schema, template, description) in builtin_templates() {
        if tpl_name == name {
            return consul_ok(&meta).json(TemplatedPolicy {
                template_name: tpl_name.to_string(),
                schema: schema.to_string(),
                template: template.to_string(),
                description: description.to_string(),
            });
        }
    }

    HttpResponse::BadRequest().consul_error(format!("Invalid templated policy Name: {}", name))
}

/// POST /v1/acl/templated-policy/preview/{name} - Preview rendered template
///
/// Validates the supplied variables against the template's JSON schema,
/// renders the template, and returns a synthetic `ACLPolicy` with a
/// deterministic ID derived from the rendered rules.
pub async fn preview_templated_policy(
    path: web::Path<String>,
    body: web::Json<TemplatedPolicyVariables>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let template_name = path.into_inner();
    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));

    // Find the template by name.
    let (schema, template, _description) = match builtin_templates()
        .iter()
        .find(|(n, _, _, _)| *n == template_name)
    {
        Some(&(_, schema, template, desc)) => (schema, template, desc),
        None => {
            return HttpResponse::BadRequest().consul_error(format!(
                "templated policy \"{}\" does not exist",
                template_name
            ));
        }
    };

    // Validate template variables against the schema.
    if let Err(err) = validate_template_variables(&template_name, schema, &body) {
        return HttpResponse::BadRequest().consul_error(format!(
            "validation error for templated policy: \"{}\": {}",
            template_name, err
        ));
    }

    // Render the template by substituting {{.Name}}.
    let rules = render_template(template, body.name.as_deref());

    // Generate the synthetic policy.
    let id = synthetic_policy_id(&rules);
    let policy = SyntheticPolicy {
        id: id.clone(),
        name: format!("synthetic-policy-{}", id),
        description: format!(
            "synthetic policy generated from templated policy: {}",
            template_name
        ),
        rules,
    };

    consul_ok(&meta).json(policy)
}

// ============================================================================
// ACL Authorize Endpoint
// ============================================================================

/// ACL authorization check request
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AclAuthorizationCheck {
    /// The `resource` field.
    pub resource: String,
    #[serde(default)]
    /// The `segment` field.
    pub segment: Option<String>,
    /// The `access` field.
    pub access: String,
}

/// ACL authorization response
#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct AclAuthorizationResponse {
    /// The `allow` field.
    pub allow: bool,
    /// The `resource` field.
    pub resource: String,
    /// The `access` field.
    pub access: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    /// The `error` field.
    pub error: String,
}

/// POST /v1/acl/authorize - Authorize a batch of ACL checks
/// POST /v1/internal/acl/authorize - Same endpoint on internal path
pub async fn acl_authorize(
    req: HttpRequest,
    acl_service: web::Data<AclService>,
    body: web::Json<Vec<AclAuthorizationCheck>>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    let checks = body.into_inner();

    // Max 64 checks per request
    if checks.len() > 64 {
        return HttpResponse::BadRequest()
            .json(AclError::new("Too many authorization checks (max 64)"));
    }

    let mut responses = Vec::with_capacity(checks.len());
    for check in checks {
        let resource_type = match check.resource.as_str() {
            "service" => ResourceType::Service,
            "node" | "agent" => ResourceType::Agent,
            "key" => ResourceType::Key,
            "operator" => ResourceType::Operator,
            "session" => ResourceType::Session,
            "query" => ResourceType::Query,
            _ => ResourceType::Agent,
        };
        let read_only = check.access == "read";
        let authz = acl_service
            .authorize_request(
                &req,
                resource_type,
                check.segment.as_deref().unwrap_or(""),
                !read_only,
            )
            .await;

        responses.push(AclAuthorizationResponse {
            allow: authz.allowed,
            resource: check.resource,
            access: check.access,
            error: if authz.allowed {
                String::new()
            } else {
                authz.reason
            },
        });
    }

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    consul_ok(&meta).json(responses)
}

// ============================================================================
// OIDC authentication endpoints.
// ============================================================================

/// `POST /v1/acl/oidc/auth-url` request body.
///
/// Corresponds to Consul's `ACLOIDCAuthURLParams` struct.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct OidcAuthUrlRequest {
    /// The auth method name (must be an auth method of type `oidc`).
    pub auth_method: String,
    /// The callback URI (must be in the auth method's configured `AllowedRedirectURIs`).
    #[serde(rename = "RedirectURI")]
    pub redirect_uri: String,
    /// The client nonce (optional, used for extra request validation).
    #[serde(default)]
    pub client_nonce: Option<String>,
    /// Client metadata (optional).
    #[serde(default)]
    pub meta: Option<HashMap<String, String>>,
}

/// `POST /v1/acl/oidc/auth-url` response body.
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct OidcAuthUrlResponse {
    /// The generated OIDC authorization URL.
    #[serde(rename = "AuthURL")]
    pub auth_url: String,
}

/// `POST /v1/acl/oidc/callback` request body.
///
/// Corresponds to Consul's `ACLOIDCCallbackParams` struct.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct OidcCallbackRequest {
    /// The auth method name.
    pub auth_method: String,
    /// The state returned with the authorization URL.
    pub state: String,
    /// The authorization code returned by the OIDC provider.
    pub code: String,
    /// The client nonce (optional, must match the one provided in the auth-url request).
    #[serde(default)]
    pub client_nonce: Option<String>,
}

/// POST /v1/acl/oidc/auth-url
/// Generates the OIDC authorization URL.
///
/// Steps:
/// 1. Look up the auth method and verify its type is oidc.
/// 2. Create or get the cached `OidcAuthenticator` from the auth method config.
/// 3. Call `authenticator.get_auth_url` to generate the authorization URL.
/// 4. Return the AuthURL.
pub async fn oidc_auth_url(
    acl_service: web::Data<AclService>,
    body: web::Json<OidcAuthUrlRequest>,
    index_provider: web::Data<ConsulIndexProvider>,
) -> HttpResponse {
    // Look up the auth method.
    let auth_method = match acl_service.get_auth_method(&body.auth_method).await {
        Some(m) => m,
        None => {
            return HttpResponse::NotFound()
                .consul_error(format!("Auth method '{}' not found", body.auth_method));
        }
    };

    // Verify the type is oidc.
    if auth_method.method_type != "oidc" {
        return HttpResponse::BadRequest().consul_error(format!(
            "Auth method '{}' is not of type 'oidc' (got '{}')",
            body.auth_method, auth_method.method_type
        ));
    }

    // Create or get the cached OidcAuthenticator from the config.
    let authenticator =
        match crate::oidc::get_or_create_authenticator(&body.auth_method, &auth_method.config) {
            Ok(a) => a,
            Err(e) => {
                warn!(
                    "Failed to create OIDC authenticator for '{}': {}",
                    body.auth_method, e
                );
                return HttpResponse::BadRequest().consul_error(format!(
                    "Invalid OIDC configuration for auth method '{}': {}",
                    body.auth_method, e
                ));
            }
        };

    // Generate the authorization URL.
    match authenticator
        .get_auth_url(
            &body.redirect_uri,
            &body.auth_method,
            body.client_nonce.as_deref(),
            body.meta.clone(),
        )
        .await
    {
        Ok(auth_url) => {
            let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
            consul_ok(&meta).json(OidcAuthUrlResponse { auth_url })
        }
        Err(e) => {
            warn!(
                "Failed to generate OIDC auth URL for '{}': {}",
                body.auth_method, e
            );
            HttpResponse::BadRequest().consul_error(e)
        }
    }
}

/// POST /v1/acl/oidc/callback
/// Exchanges the authorization code for a token.
///
/// Steps:
/// 1. Look up the auth method and verify its type is oidc.
/// 2. Create or get the cached `OidcAuthenticator` from the config.
/// 3. Call `authenticator.exchange_code` to exchange the authorization code.
/// 4. Verify the `client_nonce` (if provided in the request).
/// 5. Apply binding rules to determine policies and roles.
/// 6. Create the ACL token.
/// 7. Return the token.
pub async fn oidc_callback(
    acl_service: web::Data<AclService>,
    body: web::Json<OidcCallbackRequest>,
    index_provider: web::Data<ConsulIndexProvider>,
    dc_config: web::Data<ConsulDatacenterConfig>,
) -> HttpResponse {
    // Validate required fields.
    if body.state.is_empty() {
        return HttpResponse::BadRequest().consul_error("State parameter is required");
    }
    if body.code.is_empty() {
        return HttpResponse::BadRequest().consul_error("Code parameter is required");
    }

    // Look up the auth method.
    let auth_method = match acl_service.get_auth_method(&body.auth_method).await {
        Some(m) => m,
        None => {
            return HttpResponse::NotFound()
                .consul_error(format!("Auth method '{}' not found", body.auth_method));
        }
    };

    // Verify the type is oidc.
    if auth_method.method_type != "oidc" {
        return HttpResponse::BadRequest().consul_error(format!(
            "Auth method '{}' is not of type 'oidc' (got '{}')",
            body.auth_method, auth_method.method_type
        ));
    }

    // Create or get the cached OidcAuthenticator from the config.
    let authenticator =
        match crate::oidc::get_or_create_authenticator(&body.auth_method, &auth_method.config) {
            Ok(a) => a,
            Err(e) => {
                warn!(
                    "Failed to create OIDC authenticator for '{}': {}",
                    body.auth_method, e
                );
                return HttpResponse::BadRequest().consul_error(format!(
                    "Invalid OIDC configuration for auth method '{}': {}",
                    body.auth_method, e
                ));
            }
        };

    // Exchanges the authorization code for claims.
    let oidc_claims = match authenticator.exchange_code(&body.state, &body.code).await {
        Ok(claims) => claims,
        Err(e) => {
            warn!(
                "OIDC code exchange failed for '{}': {}",
                body.auth_method, e
            );
            return HttpResponse::BadRequest().consul_error(e);
        }
    };

    // Verify the `client_nonce` (if provided in the request).
    if let Some(ref request_nonce) = body.client_nonce
        && oidc_claims.client_nonce.as_ref() != Some(request_nonce)
    {
        return HttpResponse::BadRequest().consul_error("Client nonce mismatch");
    }

    // Apply the same binding rules as direct JWT login.
    let bindings = apply_oidc_binding_rules(
        &acl_service,
        &auth_method,
        &oidc_claims.claims,
        &dc_config.datacenter,
    )
    .await;

    // Compute the token expiry time.
    let expiration_ttl = auth_method.max_token_ttl.as_deref();

    // Determine the token locality.
    let local = auth_method.token_locality.as_deref() == Some("local");

    // Create the ACL token.
    let token = acl_service
        .create_token_with_bindings(
            &format!("OIDC token via {}", body.auth_method),
            bindings.policies,
            bindings.roles,
            Some(bindings.service_identities),
            Some(bindings.node_identities),
            Some(bindings.templated_policies),
            local,
            expiration_ttl,
        )
        .await;

    let meta = ConsulResponseMeta::new(index_provider.current_index(ConsulTable::ACL));
    consul_ok(&meta).json(token)
}

/// Applies auth-method binding rules to build all upstream binding types.
///
/// Mirrors `agent/consul/auth/binder.go`: selectors are evaluated against
/// `value.*` / `list.*` selectable fields, `BindName` is interpolated with
/// projected claim variables (lowercased HIL), and service/node identities
/// and templated policies are attached to the minted token.
async fn apply_oidc_binding_rules(
    acl_service: &AclService,
    auth_method: &AuthMethod,
    claims: &HashMap<String, serde_json::Value>,
    datacenter: &str,
) -> LoginBindings {
    let mut bindings = LoginBindings::default();
    let context = SelectorContext::from_claims(claims, &auth_method.config);
    let projected_vars = context.projected_vars();

    let rules = acl_service
        .list_binding_rules()
        .await
        .into_iter()
        .filter(|rule| rule.auth_method == auth_method.name);

    for rule in rules {
        if !matches_selector(rule.selector.as_deref(), &context) {
            continue;
        }

        // Upstream interpolates BindName for policy/role/service/node, but
        // templated-policy uses the literal template name and interpolates
        // only its `name` variable.
        let bind_name = if rule.bind_type == "templated-policy" {
            rule.bind_name.clone()
        } else {
            match interpolate_hil(&rule.bind_name, &projected_vars) {
                Ok(name) => name,
                Err(error) => {
                    warn!(
                        binding_rule = %rule.id,
                        error = %error,
                        "ACL binding rule BindName interpolation failed, skipping"
                    );
                    continue;
                }
            }
        };

        match rule.bind_type.as_str() {
            "policy" => {
                if let Some(policy) = acl_service.get_policy(&bind_name).await {
                    bindings.policies.push(if policy.id.is_empty() {
                        policy.name
                    } else {
                        policy.id
                    });
                }
            }
            "role" => {
                if let Some(role) = acl_service.get_role(&bind_name).await {
                    bindings.roles.push(if role.id.is_empty() {
                        role.name
                    } else {
                        role.id
                    });
                }
            }
            "service" if is_valid_identity_name(&bind_name) => {
                bindings.service_identities.push(ServiceIdentity {
                    service_name: bind_name,
                    datacenters: None,
                });
            }
            "node" if is_valid_identity_name(&bind_name) => {
                bindings.node_identities.push(NodeIdentity {
                    node_name: bind_name,
                    datacenter: datacenter.to_string(),
                });
            }
            "templated-policy" => {
                let variable = rule
                    .bind_vars
                    .as_ref()
                    .and_then(bind_var_name)
                    .map(|name| interpolate_hil(name, &projected_vars))
                    .transpose();
                let name = match variable {
                    Ok(name) => name,
                    Err(error) => {
                        warn!(
                            binding_rule = %rule.id,
                            error = %error,
                            "ACL binding rule BindVars interpolation failed, skipping"
                        );
                        continue;
                    }
                };
                let variables = TemplatedPolicyVariables { name };
                let schema = builtin_templates()
                    .into_iter()
                    .find(|(template, _, _, _)| *template == bind_name)
                    .map(|(_, schema, _, _)| schema);
                if let Some(schema) = schema
                    && validate_template_variables(&bind_name, schema, &variables).is_ok()
                {
                    bindings.templated_policies.push(TemplatedPolicyLink {
                        template_name: bind_name,
                        template_variables: Some(variables),
                        datacenters: None,
                    });
                }
            }
            other => {
                debug!(
                    "OIDC binding rule bind_type '{}' is invalid, skipping",
                    other
                );
            }
        }
    }

    bindings
}

/// Upstream `template.InterpolateHIL` with `lowercase = true`: only `${name}`
/// variables from the identity's projected vars are substituted.
fn interpolate_hil(input: &str, vars: &HashMap<String, String>) -> Result<String, String> {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        output.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after
            .find('}')
            .ok_or_else(|| format!("unterminated interpolation in bind name: {input:?}"))?;
        let name = &after[..end];
        let value = vars
            .get(name)
            .ok_or_else(|| format!("unknown interpolation variable: {name}"))?;
        output.push_str(&value.to_lowercase());
        rest = &after[end + 1..];
    }
    output.push_str(rest);
    Ok(output)
}

/// Build upstream-style fake projected variables for binding-rule validation.
/// Every `${name}` found in the rule is mapped to `"fake"`, mirroring
/// `auth.IsValidBindingRule`'s `fakeVarMap`.
fn fake_projected_vars<'a>(inputs: impl Iterator<Item = &'a str>) -> HashMap<String, String> {
    let mut vars = HashMap::new();
    for input in inputs {
        let mut rest = input;
        while let Some(start) = rest.find("${") {
            let after = &rest[start + 2..];
            let Some(end) = after.find('}') else {
                break;
            };
            vars.insert(after[..end].to_string(), "fake".to_string());
            rest = &after[end + 1..];
        }
    }
    vars
}

/// Read the templated-policy name from binding rule variables. The Go SDK
/// marshals `ACLTemplatedPolicyVariables.Name` as `Name`, while some internal
/// callers use lowercase `name`; both spellings are accepted.
fn bind_var_name(vars: &HashMap<String, String>) -> Option<&str> {
    vars.get("name")
        .or_else(|| vars.get("Name"))
        .map(String::as_str)
}

fn is_valid_identity_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_acl_timestamps_use_go_rfc3339_nano_utc() {
        let stamped = go_rfc3339_nano();
        assert!(
            stamped.ends_with('Z'),
            "upstream Go time.Time marshals UTC with Z suffix: {stamped}"
        );
        assert!(
            !stamped.contains("+00:00"),
            "upstream never emits +00:00: {stamped}"
        );
        assert!(batata_common::datetime::parse_rfc3339(&stamped).is_ok());
    }

    #[tokio::test]
    async fn test_acl_service_creation() {
        let service = AclService::new().await;
        assert!(service.is_enabled());
    }

    #[test]
    fn test_acl_service_disabled() {
        let service = AclService::disabled();
        assert!(!service.is_enabled());
    }

    #[tokio::test]
    async fn test_bootstrap_token() {
        let service = AclService::new().await;
        let token = service.find_bootstrap_token().await;
        assert!(token.is_some());
        let token = token.unwrap();
        assert_eq!(token.description, "Bootstrap Token (Management)");
        assert!(!token.policies.is_empty());
        // Secret ID should be a UUID, not "root"
        let secret_id = token.secret_id.unwrap();
        assert_ne!(secret_id, "root");
        assert!(uuid::Uuid::parse_str(&secret_id).is_ok());
    }

    #[tokio::test]
    async fn test_global_management_policy() {
        let service = AclService::new().await;
        let policy = service.get_policy("global-management").await;
        assert!(policy.is_some());
        let policy = policy.unwrap();
        assert_eq!(policy.name, "global-management");
        assert!(policy.rules.contains("service_prefix"));
    }

    #[tokio::test]
    async fn test_parse_rules() {
        let service = AclService::new().await;
        let rules = r#"
            service_prefix "" { policy = "read" }
            service_prefix "web-" { policy = "write" }
            key_prefix "config/" { policy = "read" }
        "#;

        let parsed = service.parse_rules(rules);
        assert_eq!(parsed.service_rules.len(), 2);
        assert_eq!(parsed.key_rules.len(), 1);
        assert_eq!(parsed.key_rules[0].prefix, "config/");
    }

    #[test]
    fn test_rule_policy() {
        assert!(RulePolicy::Write.allows_read());
        assert!(RulePolicy::Write.allows_write());
        assert!(RulePolicy::Read.allows_read());
        assert!(!RulePolicy::Read.allows_write());
        assert!(!RulePolicy::Deny.allows_read());
        assert!(!RulePolicy::Deny.allows_write());
    }

    #[tokio::test]
    async fn test_authorize_with_bootstrap_token() {
        let service = AclService::new().await;
        let token = service.find_bootstrap_token().await.unwrap();

        // Bootstrap token should have full access
        let result = service
            .authorize(&token, ResourceType::Service, "any-service", true)
            .await;
        assert!(result.allowed);

        let result = service
            .authorize(&token, ResourceType::Key, "any/key", true)
            .await;
        assert!(result.allowed);
    }

    #[tokio::test]
    async fn test_create_token() {
        let service = AclService::new().await;
        let token = service
            .create_token(
                "Test token",
                vec!["global-management".to_string()],
                vec![],
                false,
                None,
            )
            .await;

        assert!(!token.accessor_id.is_empty());
        assert!(token.secret_id.is_some());
        assert_eq!(token.description, "Test token");
        assert!(!token.policies.is_empty());
        assert_eq!(token.policies[0].name, "global-management");
        assert!(!token.local);
        assert!(token.roles.is_empty());
        assert!(!token.create_time.is_empty());
        assert!(!token.modify_time.is_empty());
    }

    #[tokio::test]
    async fn test_create_policy() {
        let service = AclService::new().await;
        let policy = service
            .create_policy(
                "test-policy",
                "A test policy",
                r#"service_prefix "test-" { policy = "write" }"#,
                None,
            )
            .await
            .unwrap();

        assert!(!policy.id.is_empty());
        assert_eq!(policy.name, "test-policy");
        assert_eq!(policy.description, "A test policy");
        assert!(policy.rules.contains("service_prefix"));
        assert!(policy.rules.contains("test-"));
        assert!(!policy.create_time.is_empty());
        assert!(!policy.modify_time.is_empty());

        // Verify we can retrieve it
        let retrieved = service.get_policy("test-policy").await;
        assert!(retrieved.is_some());
        let retrieved = retrieved.unwrap();
        assert_eq!(retrieved.name, "test-policy");
        assert_eq!(retrieved.description, "A test policy");
    }

    #[tokio::test]
    async fn test_authz_result() {
        let allowed = AuthzResult::allowed();
        assert!(allowed.allowed);
        assert!(allowed.reason.is_empty());

        let denied = AuthzResult::denied("No permission");
        assert!(!denied.allowed);
        assert_eq!(denied.reason, "No permission");
    }

    #[tokio::test]
    async fn test_delete_token() {
        let service = AclService::new().await;
        let token = service
            .create_token(
                "to-delete",
                vec!["global-management".to_string()],
                vec![],
                false,
                None,
            )
            .await;
        assert!(service.delete_token(&token.accessor_id).await);
        // Deleting again should return false
        assert!(!service.delete_token(&token.accessor_id).await);
        // Verify token is no longer retrievable by looking up in list
        let tokens = service.list_tokens().await;
        assert!(
            !tokens.iter().any(|t| t.accessor_id == token.accessor_id),
            "Deleted token should not appear in list"
        );
    }

    #[tokio::test]
    async fn test_list_tokens_keeps_secret_for_http_redaction() {
        let service = AclService::new().await;
        let tokens = service.list_tokens().await;
        assert!(
            !tokens.is_empty(),
            "Should have at least the bootstrap token"
        );
        // The HTTP layer redacts based on acl:write; the service returns the
        // stored value so management callers can see it.
        for t in &tokens {
            assert!(t.secret_id.is_some());
            assert!(!t.accessor_id.is_empty());
        }
    }

    #[tokio::test]
    async fn test_create_and_delete_policy() {
        let service = AclService::new().await;
        let policy = service
            .create_policy(
                "acl-test-del-policy",
                "For deletion test",
                r#"key_prefix "" { policy = "read" }"#,
                None,
            )
            .await
            .unwrap();

        let fetched = service.get_policy(&policy.id).await;
        assert!(fetched.is_some());
        assert_eq!(fetched.unwrap().description, "For deletion test");
        assert!(service.delete_policy(&policy.id).await);
        assert!(service.get_policy(&policy.id).await.is_none());
        // Also verify get by name returns None after deletion
        assert!(service.get_policy("acl-test-del-policy").await.is_none());
    }

    #[tokio::test]
    async fn test_delete_nonexistent_policy() {
        let service = AclService::new().await;
        assert!(!service.delete_policy("nonexistent-policy-id").await);
    }

    #[tokio::test]
    async fn test_role_crud() {
        let service = AclService::new().await;

        // Create policy first (roles link to policies)
        let policy = service
            .create_policy(
                "acl-role-test-policy",
                "Test",
                r#"service_prefix "" { policy = "read" }"#,
                None,
            )
            .await
            .unwrap();

        // Create role
        let role = service
            .create_role(
                "acl-test-role",
                "Test role",
                vec![policy.name.clone()],
                None,
                None,
            )
            .await;
        assert_eq!(role.name, "acl-test-role");
        assert_eq!(role.description, "Test role");
        assert!(!role.id.is_empty());
        assert!(!role.policies.is_empty());
        assert_eq!(role.policies[0].name, policy.name);
        assert!(!role.create_time.is_empty());
        assert!(!role.modify_time.is_empty());

        // Get by ID
        let fetched = service.get_role(&role.id).await;
        assert!(fetched.is_some());
        assert_eq!(fetched.unwrap().name, "acl-test-role");

        // Get by name
        let by_name = service.get_role("acl-test-role").await;
        assert!(by_name.is_some());

        // Update
        let updated = service
            .update_role(
                &role.id,
                Some("acl-renamed-role"),
                Some("Updated desc"),
                None,
                None,
                None,
            )
            .await;
        assert!(updated.is_some());
        assert_eq!(updated.unwrap().name, "acl-renamed-role");

        // Delete
        assert!(service.delete_role(&role.id).await);
        assert!(service.get_role(&role.id).await.is_none());
    }

    #[tokio::test]
    async fn test_delete_nonexistent_role() {
        let service = AclService::new().await;
        assert!(!service.delete_role("nonexistent-role-id").await);
    }

    #[tokio::test]
    async fn test_auth_method_crud() {
        let service = AclService::new().await;

        let method = service
            .create_auth_method(
                "acl-test-kubernetes",
                "kubernetes",
                Some("K8s Auth"),
                Some("Kubernetes auth method"),
                Some("5m"),
                Some("local"),
                None,
            )
            .await;
        assert_eq!(method.name, "acl-test-kubernetes");
        assert_eq!(method.method_type, "kubernetes");
        assert_eq!(method.display_name.as_deref(), Some("K8s Auth"));
        assert_eq!(
            method.description.as_deref(),
            Some("Kubernetes auth method")
        );

        // Get
        let fetched = service.get_auth_method("acl-test-kubernetes").await;
        assert!(fetched.is_some());
        let fetched = fetched.unwrap();
        assert_eq!(fetched.name, "acl-test-kubernetes");
        assert_eq!(fetched.method_type, "kubernetes");

        // Get nonexistent
        assert!(
            service
                .get_auth_method("nonexistent-method")
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn test_authorize_with_custom_policy() {
        let service = AclService::new().await;

        // Create a read-only policy for services
        let policy = service
            .create_policy(
                "acl-test-readonly-svc",
                "Read only",
                r#"service_prefix "" { policy = "read" }"#,
                None,
            )
            .await
            .unwrap();

        // Create token with this policy
        let token = service
            .create_token(
                "readonly-token",
                vec![policy.name.clone()],
                vec![],
                false,
                None,
            )
            .await;

        // Read should be allowed
        let result = service
            .authorize(&token, ResourceType::Service, "web", false)
            .await;
        assert!(result.allowed);

        // Write should be denied
        let result = service
            .authorize(&token, ResourceType::Service, "web", true)
            .await;
        assert!(!result.allowed);
    }

    #[tokio::test]
    async fn test_authorize_deny_policy() {
        let service = AclService::new().await;

        let policy = service
            .create_policy(
                "acl-test-deny-policy",
                "Deny",
                r#"key_prefix "secret/" { policy = "deny" }"#,
                None,
            )
            .await
            .unwrap();

        let token = service
            .create_token("deny-token", vec![policy.name.clone()], vec![], false, None)
            .await;

        // Should be denied for both read and write on secret/
        let result = service
            .authorize(&token, ResourceType::Key, "secret/data", false)
            .await;
        assert!(!result.allowed);
    }

    #[tokio::test]
    async fn test_disabled_acl_allows_all() {
        let service = AclService::disabled();

        let token = AclToken::default();
        let result = service
            .authorize(&token, ResourceType::Service, "anything", true)
            .await;
        assert!(result.allowed);
    }

    #[tokio::test]
    async fn test_parse_rules_node_and_session() {
        let service = AclService::new().await;
        let rules = r#"
            node_prefix "web-" { policy = "write" }
            session_prefix "" { policy = "read" }
            query_prefix "q-" { policy = "write" }
        "#;

        let parsed = service.parse_rules(rules);
        assert_eq!(parsed.node_rules.len(), 1);
        assert_eq!(parsed.session_rules.len(), 1);
        assert_eq!(parsed.query_rules.len(), 1);
    }

    #[tokio::test]
    async fn test_resource_type_coverage() {
        // Ensure all resource types can be used in authorization
        let service = AclService::new().await;
        let token = service.find_bootstrap_token().await.unwrap();

        let types = vec![
            ResourceType::Service,
            ResourceType::Key,
            ResourceType::Keyring,
            ResourceType::Node,
            ResourceType::Session,
            ResourceType::Query,
            ResourceType::Agent,
            ResourceType::Operator,
        ];

        for rt in types {
            let result = service.authorize(&token, rt, "test", false).await;
            assert!(
                result.allowed,
                "Root token should access all resource types"
            );
        }
    }

    #[tokio::test]
    async fn test_binding_rule_crud_lifecycle() {
        let service = AclService::new().await;

        // Create
        let rule = service
            .create_binding_rule(BindingRuleRequest {
                description: Some("Test binding rule".into()),
                auth_method: "kubernetes".into(),
                selector: Some("serviceaccount.name==web".into()),
                bind_type: "service".into(),
                bind_name: "web-${serviceaccount.name}".into(),
                bind_vars: None,
            })
            .await;
        assert!(!rule.id.is_empty(), "Rule ID should be generated");
        assert_eq!(rule.auth_method, "kubernetes");
        assert_eq!(rule.bind_type, "service");
        assert_eq!(rule.bind_name, "web-${serviceaccount.name}");
        assert_eq!(rule.description, "Test binding rule");
        assert_eq!(rule.selector, Some("serviceaccount.name==web".into()));

        // Read
        let fetched = service.get_binding_rule(&rule.id).await;
        assert!(fetched.is_some(), "Should find created rule");
        assert_eq!(fetched.unwrap().bind_name, "web-${serviceaccount.name}");

        // List
        let rules = service.list_binding_rules().await;
        assert!(
            rules.iter().any(|r| r.id == rule.id),
            "List should contain created rule"
        );

        // Update
        let updated = service
            .update_binding_rule(
                &rule.id,
                BindingRuleRequest {
                    description: Some("Updated description".into()),
                    auth_method: "kubernetes".into(),
                    selector: None,
                    bind_type: "role".into(),
                    bind_name: "admin".into(),
                    bind_vars: None,
                },
            )
            .await;
        assert!(updated.is_some());
        let updated = updated.unwrap();
        assert_eq!(updated.bind_type, "role");
        assert_eq!(updated.bind_name, "admin");
        assert_eq!(updated.description, "Updated description");
        assert_eq!(updated.modify_index, rule.modify_index + 1);

        // Delete
        assert!(service.delete_binding_rule(&rule.id).await);
        assert!(
            service.get_binding_rule(&rule.id).await.is_none(),
            "Rule should be deleted"
        );
    }

    #[tokio::test]
    async fn test_binding_rule_delete_nonexistent() {
        let service = AclService::new().await;
        assert!(
            !service.delete_binding_rule("nonexistent-id").await,
            "Deleting nonexistent rule should return false"
        );
    }

    #[tokio::test]
    async fn test_binding_rule_update_nonexistent() {
        let service = AclService::new().await;
        let result = service
            .update_binding_rule(
                "nonexistent-id",
                BindingRuleRequest {
                    description: None,
                    auth_method: "test".into(),
                    selector: None,
                    bind_type: "service".into(),
                    bind_name: "test".into(),
                    bind_vars: None,
                },
            )
            .await;
        assert!(
            result.is_none(),
            "Updating nonexistent rule should return None"
        );
    }

    #[tokio::test]
    async fn test_binding_rule_multiple_rules() {
        let service = AclService::new().await;

        let rule1 = service
            .create_binding_rule(BindingRuleRequest {
                description: None,
                auth_method: "kubernetes".into(),
                selector: None,
                bind_type: "service".into(),
                bind_name: "web".into(),
                bind_vars: None,
            })
            .await;
        let rule2 = service
            .create_binding_rule(BindingRuleRequest {
                description: None,
                auth_method: "jwt".into(),
                selector: None,
                bind_type: "role".into(),
                bind_name: "admin".into(),
                bind_vars: None,
            })
            .await;

        let rules = service.list_binding_rules().await;
        assert!(rules.len() >= 2, "Should have at least 2 binding rules");
        assert!(rules.iter().any(|r| r.id == rule1.id));
        assert!(rules.iter().any(|r| r.id == rule2.id));

        // Delete one, verify other remains
        service.delete_binding_rule(&rule1.id).await;
        let rules = service.list_binding_rules().await;
        assert!(
            !rules.iter().any(|r| r.id == rule1.id),
            "Deleted rule should be gone"
        );
        assert!(
            rules.iter().any(|r| r.id == rule2.id),
            "Other rule should remain"
        );
    }

    #[tokio::test]
    async fn test_parse_rules_multiline_hcl() {
        let service = AclService::new().await;
        let rules = r#"
service "web" {
  policy = "write"
}
service_prefix "" {
  policy = "read"
}
key "foo/bar" {
  policy = "read"
}
node_prefix "" {
  policy = "read"
}
"#;
        let parsed = service.parse_rules(rules);
        // service "web" exact + service_prefix "" prefix = 2 service rules
        assert_eq!(parsed.service_rules.len(), 2);
        assert!(
            parsed
                .service_rules
                .iter()
                .any(|r| r.exact && r.prefix == "web")
        );
        assert!(
            parsed
                .service_rules
                .iter()
                .any(|r| !r.exact && r.prefix.is_empty())
        );
        // key "foo/bar" exact = 1 key rule
        assert_eq!(parsed.key_rules.len(), 1);
        assert_eq!(parsed.key_rules[0].prefix, "foo/bar");
        assert!(parsed.key_rules[0].exact);
        // node_prefix "" = 1 node rule
        assert_eq!(parsed.node_rules.len(), 1);
        assert!(!parsed.node_rules[0].exact);
    }

    #[tokio::test]
    async fn test_parse_rules_acl_scalar_does_not_swallow_blocks() {
        let service = AclService::new().await;
        let policy = service
            .get_policy("global-management")
            .await
            .expect("bootstrap policy");
        let parsed = service.parse_rules(&policy.rules);
        assert_eq!(parsed.acl_rules.len(), 1);
        assert!(parsed.acl_rules[0].policy.allows_write());
        assert!(!parsed.key_rules.is_empty());
        assert!(!parsed.service_rules.is_empty());
    }

    #[tokio::test]
    async fn test_parse_rules_exact_vs_prefix() {
        let service = AclService::new().await;
        let rules = r#"
service "web" { policy = "write" }
service_prefix "web" { policy = "read" }
"#;
        let parsed = service.parse_rules(rules);
        assert_eq!(parsed.service_rules.len(), 2);
        let exact = parsed.service_rules.iter().find(|r| r.exact).unwrap();
        let prefix = parsed.service_rules.iter().find(|r| !r.exact).unwrap();
        assert_eq!(exact.prefix, "web");
        assert_eq!(exact.policy, RulePolicy::Write);
        assert_eq!(prefix.prefix, "web");
        assert_eq!(prefix.policy, RulePolicy::Read);
    }

    #[tokio::test]
    async fn test_authorize_exact_match_precedence() {
        let service = AclService::new().await;
        let policy = service
            .create_policy(
                "exact-test",
                "test",
                r#"
service "web" { policy = "write" }
service_prefix "web" { policy = "read" }
"#,
                None,
            )
            .await
            .unwrap();

        let token = service
            .create_token("t", vec![policy.name.clone()], vec![], false, None)
            .await;

        // Exact match "web" grants write; should win over prefix read.
        let result = service
            .authorize(&token, ResourceType::Service, "web", true)
            .await;
        assert!(
            result.allowed,
            "Exact write match should allow write on 'web'"
        );

        // "web2" matches prefix "web" (read only) → write denied.
        let result = service
            .authorize(&token, ResourceType::Service, "web2", true)
            .await;
        assert!(
            !result.allowed,
            "Prefix read-only should deny write on 'web2'"
        );
        // But read should be allowed on "web2".
        let result = service
            .authorize(&token, ResourceType::Service, "web2", false)
            .await;
        assert!(result.allowed, "Prefix read should allow read on 'web2'");
    }

    #[tokio::test]
    async fn test_authorize_role_policy_applied() {
        let service = AclService::new().await;
        let policy = service
            .create_policy(
                "role-policy",
                "grants service read",
                r#"service_prefix "" { policy = "read" }"#,
                None,
            )
            .await
            .unwrap();

        let role = service
            .create_role(
                "reader-role",
                "read all services",
                vec![policy.name.clone()],
                None,
                None,
            )
            .await;

        // Token has NO direct policy, only the role.
        let token = service
            .create_token("role-token", vec![], vec![role.name.clone()], false, None)
            .await;

        let result = service
            .authorize(&token, ResourceType::Service, "anything", false)
            .await;
        assert!(result.allowed, "Role policy should grant read on services");
    }

    #[tokio::test]
    async fn test_authorize_service_identity() {
        let service = AclService::new().await;
        let role = service
            .create_role(
                "svc-identity-role",
                "web service identity",
                vec![],
                Some(vec![ServiceIdentity {
                    service_name: "web".to_string(),
                    datacenters: None,
                }]),
                None,
            )
            .await;

        let token = service
            .create_token("si-token", vec![], vec![role.name.clone()], false, None)
            .await;

        // Service identity grants write on the named service.
        let result = service
            .authorize(&token, ResourceType::Service, "web", true)
            .await;
        assert!(result.allowed, "Service identity grants write on 'web'");

        // Service identity grants read on all services.
        let result = service
            .authorize(&token, ResourceType::Service, "other", false)
            .await;
        assert!(
            result.allowed,
            "Service identity grants read on all services"
        );

        // But write on other services is denied.
        let result = service
            .authorize(&token, ResourceType::Service, "other", true)
            .await;
        assert!(
            !result.allowed,
            "Service identity does not grant write on other services"
        );
    }

    #[tokio::test]
    async fn test_authorize_node_identity() {
        let service = AclService::new().await;
        let role = service
            .create_role(
                "node-identity-role",
                "node1 identity",
                vec![],
                None,
                Some(vec![NodeIdentity {
                    node_name: "node1".to_string(),
                    datacenter: "dc1".to_string(),
                }]),
            )
            .await;

        let token = service
            .create_token("ni-token", vec![], vec![role.name.clone()], false, None)
            .await;

        // Node identity grants write on the named node.
        let result = service
            .authorize(&token, ResourceType::Node, "node1", true)
            .await;
        assert!(result.allowed, "Node identity grants write on 'node1'");

        // Node identity grants read on all nodes.
        let result = service
            .authorize(&token, ResourceType::Node, "node2", false)
            .await;
        assert!(result.allowed, "Node identity grants read on all nodes");

        // Node identity also grants read on all services.
        let result = service
            .authorize(&token, ResourceType::Service, "web", false)
            .await;
        assert!(result.allowed, "Node identity grants read on all services");
    }

    #[tokio::test]
    async fn test_create_role_with_identities() {
        let service = AclService::new().await;
        let role = service
            .create_role(
                "identity-role",
                "has identities",
                vec![],
                Some(vec![ServiceIdentity {
                    service_name: "web".to_string(),
                    datacenters: None,
                }]),
                Some(vec![NodeIdentity {
                    node_name: "node1".to_string(),
                    datacenter: "dc1".to_string(),
                }]),
            )
            .await;

        assert!(role.service_identities.is_some());
        assert_eq!(role.service_identities.as_ref().unwrap().len(), 1);
        assert_eq!(
            role.service_identities.as_ref().unwrap()[0].service_name,
            "web"
        );
        assert!(role.node_identities.is_some());
        assert_eq!(role.node_identities.as_ref().unwrap()[0].node_name, "node1");
    }

    #[test]
    fn test_agent_token_target_whitelist() {
        for canonical in AGENT_TOKEN_TARGETS {
            assert_eq!(
                canonical_agent_token_target(canonical),
                Some(*canonical),
                "canonical target {canonical} must resolve to itself"
            );
        }
        let aliases = [
            ("acl_token", "default"),
            ("acl_agent_token", "agent"),
            ("acl_agent_master_token", "agent_recovery"),
            ("agent_master", "agent_recovery"),
            ("acl_replication_token", "replication"),
            ("dns_token", "dns"),
        ];
        for (alias, expected) in aliases {
            assert_eq!(canonical_agent_token_target(alias), Some(expected));
        }
        assert_eq!(canonical_agent_token_target("not-a-target"), None);
        assert_eq!(canonical_agent_token_target(""), None);
    }

    #[tokio::test]
    async fn test_agent_token_storage_shared_by_clones() {
        let service = AclService::new().await;
        let clone = service.clone();
        assert_eq!(service.agent_token("default"), None);

        // Legacy alias resolves to the canonical key used by the auth path.
        service.set_agent_token("acl_token", "runtime-secret");
        assert_eq!(
            clone.agent_token("default"),
            Some("runtime-secret".to_string())
        );
        assert_eq!(
            clone.agent_token("acl_token"),
            Some("runtime-secret".to_string())
        );

        // An empty token clears the entry, matching Consul's unset behavior.
        service.set_agent_token("default", "");
        assert_eq!(clone.agent_token("default"), None);

        service.set_agent_token("unknown", "should-not-be-stored");
        assert_eq!(service.agent_token("unknown"), None);
    }

    #[tokio::test]
    async fn test_default_agent_token_authorization_fallback() {
        let service = AclService::with_initial_management_token("mgmt-secret".to_string()).await;
        let plain = actix_web::test::TestRequest::default().to_http_request();
        assert!(
            !service
                .authorize_request(&plain, ResourceType::Agent, "", true)
                .await
                .allowed
        );

        service.set_agent_token("default", "mgmt-secret");
        assert!(
            service
                .authorize_request(&plain, ResourceType::Agent, "", true)
                .await
                .allowed,
            "a configured default token must authorize a request without an explicit token"
        );

        // An explicit token always wins over the default identity.
        let explicit = actix_web::test::TestRequest::default()
            .insert_header((X_CONSUL_TOKEN, "wrong-token"))
            .to_http_request();
        assert!(
            !service
                .authorize_request(&explicit, ResourceType::Agent, "", true)
                .await
                .allowed
        );

        service.set_agent_token("default", "");
        assert!(
            !service
                .authorize_request(&plain, ResourceType::Agent, "", true)
                .await
                .allowed
        );
    }

    #[tokio::test]
    async fn test_list_policy_grants_read_and_list_but_not_write() {
        let service = AclService::new().await;
        let policy = service.parse_rules(r#"key_prefix "app/" { policy = "list" }"#);
        assert!(
            service
                .validate_rules(r#"key_prefix "app/" { policy = "list" }"#)
                .is_ok()
        );
        assert!(policy.key_rules[0].policy == RulePolicy::List);

        // Build a token directly so no policy needs to be persisted.
        let token = AclToken {
            secret_id: Some("list-token".to_string()),
            ..Default::default()
        };
        // Inject rules through a persisted policy so authorize().await can find them.
        let stored = service
            .store
            .get_policy("global-management")
            .await
            .expect("management policy");
        let mut list_policy = stored.clone();
        list_policy.id = "list-policy".to_string();
        list_policy.name = "list-policy".to_string();
        list_policy.rules = r#"key_prefix "app/" { policy = "list" }"#.to_string();
        service.store.put_policy(&list_policy).await;
        let token = AclToken {
            policies: vec![PolicyLink {
                id: list_policy.id,
                name: list_policy.name,
            }],
            ..token
        };

        assert!(
            service
                .authorize_with_level(&token, ResourceType::Key, "app/config", AccessLevel::Read)
                .await
                .allowed
        );
        assert!(
            service
                .authorize_with_level(&token, ResourceType::Key, "app/config", AccessLevel::List)
                .await
                .allowed
        );
        assert!(
            !service
                .authorize_with_level(&token, ResourceType::Key, "app/config", AccessLevel::Write)
                .await
                .allowed
        );
    }

    #[tokio::test]
    async fn test_multi_policy_merge_deny_wins_and_exact_beats_prefix() {
        let service = AclService::new().await;
        let deny = service
            .create_policy(
                "deny-app",
                "",
                r#"key_prefix "app/" { policy = "deny" }"#,
                None,
            )
            .await
            .expect("deny policy");
        let allow = service
            .create_policy(
                "allow-exact",
                "",
                r#"key "app/db" { policy = "write" }"#,
                None,
            )
            .await
            .expect("allow policy");
        let token = service
            .create_token(
                "merged",
                vec![deny.name, allow.name.clone()],
                vec![],
                false,
                None,
            )
            .await;

        // Prefix deny applies where no exact rule exists.
        assert!(
            !service
                .authorize(&token, ResourceType::Key, "app/other", true)
                .await
                .allowed
        );
        // A more specific exact allow wins over the broader prefix deny.
        assert!(
            service
                .authorize(&token, ResourceType::Key, "app/db", true)
                .await
                .allowed
        );

        // Deny on the same rule key wins across linked policies.
        let deny_exact = service
            .create_policy(
                "deny-exact",
                "",
                r#"key "app/db" { policy = "deny" }"#,
                None,
            )
            .await
            .expect("deny exact policy");
        let token2 = service
            .create_token(
                "merged-deny",
                vec![allow.name, deny_exact.name],
                vec![],
                false,
                None,
            )
            .await;
        assert!(
            !service
                .authorize(&token2, ResourceType::Key, "app/db", true)
                .await
                .allowed
        );
    }

    #[tokio::test]
    async fn test_global_scalar_rules_are_enforced() {
        let service = AclService::new().await;
        let policy = AclPolicy {
            id: "global-scalar".to_string(),
            name: "global-scalar".to_string(),
            description: String::new(),
            rules: "operator = \"read\"\nkeyring = \"write\"\n".to_string(),
            datacenters: None,
            create_time: String::new(),
            modify_time: String::new(),
        };
        service.store.put_policy(&policy).await;
        let token = AclToken {
            policies: vec![PolicyLink {
                id: policy.id,
                name: policy.name,
            }],
            ..Default::default()
        };

        assert!(
            service
                .authorize(&token, ResourceType::Operator, "", false)
                .await
                .allowed
        );
        assert!(
            !service
                .authorize(&token, ResourceType::Operator, "", true)
                .await
                .allowed
        );
        assert!(
            service
                .authorize(&token, ResourceType::Keyring, "", true)
                .await
                .allowed
        );
    }

    #[tokio::test]
    async fn test_invalid_access_level_is_rejected() {
        let service = AclService::new().await;
        assert!(
            service
                .validate_rules(r#"key_prefix "" { policy = "bogus" }"#)
                .is_err()
        );
        assert!(
            service
                .create_policy("bad", "", r#"key_prefix "" { policy = "bogus" }"#, None)
                .await
                .is_err()
        );
        assert!(
            service
                .create_policy("good", "", r#"key_prefix "" { policy = "list" }"#, None)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn test_lazy_bootstrap_and_anonymous_token() {
        let service = AclService::unbootstrapped().await;
        assert!(!service.is_bootstrapped().await);
        assert!(service.store.get_token(ANONYMOUS_SECRET).await.is_some());

        let first = service.ensure_bootstrap().await.expect("first bootstrap");
        let second = service.ensure_bootstrap().await.expect("second bootstrap");
        assert_eq!(first.accessor_id, BOOTSTRAP_ACCESSOR_ID);
        assert_eq!(first.secret_id, second.secret_id);
        assert!(service.is_bootstrapped().await);
    }

    #[tokio::test]
    async fn test_default_policy_allow() {
        let service = AclService::new()
            .await
            .with_default_policy(RulePolicy::Write);
        let token = AclToken::default();
        assert!(
            service
                .authorize(&token, ResourceType::Key, "anything", true)
                .await
                .allowed
        );
    }

    fn req_with_token(secret: &str) -> HttpRequest {
        actix_web::test::TestRequest::default()
            .insert_header((X_CONSUL_TOKEN, secret))
            .to_http_request()
    }

    fn req_without_token() -> HttpRequest {
        actix_web::test::TestRequest::default().to_http_request()
    }

    #[tokio::test]
    async fn test_list_filter_disabled_allows_everything_without_header() {
        let service = AclService::disabled();
        let req = req_without_token();
        let mut f = ListAclFilter::new(&service, &req).await;
        assert!(!f.active(), "disabled ACL must not filter");
        assert!(f.allows(ResourceType::Key, "any/key").await);
        let mut items = vec!["a".to_string(), "b".to_string()];
        f.retain_vec(&mut items, ResourceType::Key, |s| s.as_str())
            .await;
        assert_eq!(items, vec!["a", "b"]);
        let meta = f.finish(ConsulResponseMeta::new(10));
        assert!(
            !meta.filtered_by_acls,
            "disabled ACL must not set filtered header"
        );
    }

    #[tokio::test]
    async fn test_list_filter_scoped_token_filters_per_entry_and_sets_header() {
        let service = AclService::new().await;
        let policy = service
            .create_policy(
                "web-reader",
                "",
                r#"key_prefix "web/" { policy = "read" }"#,
                None,
            )
            .await
            .expect("create policy");
        let token = service
            .create_token("web-token", vec![policy.name], vec![], false, None)
            .await;
        let secret = token.secret_id.clone().expect("secret");
        let req = req_with_token(&secret);

        let mut f = ListAclFilter::new(&service, &req).await;
        assert!(f.active());
        assert!(
            !f.invalid_token(),
            "valid token must not be flagged invalid"
        );
        assert!(
            f.allows(ResourceType::Key, "web/app").await,
            "scoped prefix must be readable"
        );
        assert!(
            !f.allows(ResourceType::Key, "other/secret").await,
            "out-of-scope key must be denied"
        );

        let mut items = vec!["web/app".to_string(), "other/secret".to_string()];
        f.retain_vec(&mut items, ResourceType::Key, |s| s.as_str())
            .await;
        assert_eq!(items, vec!["web/app"], "out-of-scope entry must be removed");
        let meta = f.finish(ConsulResponseMeta::new(10));
        assert!(
            meta.filtered_by_acls,
            "non-anonymous token with removed rows must set header"
        );
    }

    #[tokio::test]
    async fn test_list_filter_anonymous_filters_but_suppresses_header() {
        let service = AclService::new().await;
        // Give anonymous read on web/ so some rows survive; default deny drops others.
        let policy = service
            .create_policy(
                "anon-web",
                "",
                r#"key_prefix "web/" { policy = "read" }"#,
                None,
            )
            .await
            .expect("create policy");
        {
            let mut anon = service
                .get_token(ANONYMOUS_SECRET)
                .await
                .expect("anonymous token");
            anon.policies.push(crate::acl::PolicyLink {
                id: policy.id.clone(),
                name: policy.name.clone(),
            });
            service.store().put_token(ANONYMOUS_SECRET, &anon).await;
            TOKEN_CACHE.invalidate(ANONYMOUS_SECRET);
        }
        let req = req_with_token(ANONYMOUS_SECRET);
        let mut f = ListAclFilter::new(&service, &req).await;
        let mut items = vec!["web/app".to_string(), "other/secret".to_string()];
        f.retain_vec(&mut items, ResourceType::Key, |s| s.as_str())
            .await;
        assert_eq!(
            items,
            vec!["web/app"],
            "anonymous filter must still drop out-of-scope rows"
        );
        let meta = f.finish(ConsulResponseMeta::new(10));
        assert!(
            !meta.filtered_by_acls,
            "upstream suppresses filtered header for anonymous token"
        );
    }

    #[tokio::test]
    async fn test_list_filter_invalid_token_fails_closed() {
        let service = AclService::new().await;
        let req = req_with_token("does-not-exist");
        let mut f = ListAclFilter::new(&service, &req).await;
        assert!(
            f.invalid_token(),
            "unknown supplied token must be flagged invalid"
        );
        assert!(
            !f.allows(ResourceType::Key, "web/app").await,
            "invalid token must deny every entry"
        );
        let mut items = vec!["web/app".to_string()];
        f.retain_vec(&mut items, ResourceType::Key, |s| s.as_str())
            .await;
        assert!(items.is_empty());
    }

    #[tokio::test]
    async fn test_list_filter_retain_map_by_value_name() {
        let service = AclService::new().await;
        let policy = service
            .create_policy(
                "svc-reader",
                "",
                r#"service_prefix "web" { policy = "read" }"#,
                None,
            )
            .await
            .expect("create policy");
        let token = service
            .create_token("svc-token", vec![policy.name], vec![], false, None)
            .await;
        let secret = token.secret_id.clone().expect("secret");
        let req = req_with_token(&secret);

        let mut f = ListAclFilter::new(&service, &req).await;
        let mut map = std::collections::HashMap::new();
        map.insert("svc-1".to_string(), "web-api".to_string());
        map.insert("svc-2".to_string(), "db-primary".to_string());
        f.retain_map_by(&mut map, ResourceType::Service, |_, svc| svc.clone())
            .await;
        assert_eq!(
            map.len(),
            1,
            "map key is service ID, filter must use service name value"
        );
        assert!(map.contains_key("svc-1"));
    }

    #[tokio::test]
    async fn test_interpolate_hil_lowercases_and_rejects_unknown_variable() {
        let mut vars = HashMap::new();
        vars.insert("value.service".to_string(), "API-Gateway".to_string());
        assert_eq!(
            interpolate_hil("svc-${value.service}", &vars).expect("interpolation"),
            "svc-api-gateway"
        );
        assert_eq!(
            interpolate_hil("plain", &vars).expect("plain name"),
            "plain"
        );
        assert!(interpolate_hil("${value.unknown}", &vars).is_err());
        assert!(interpolate_hil("${value.service", &vars).is_err());
    }

    #[tokio::test]
    async fn test_binding_rules_grant_identity_and_templated_policy() {
        let service = AclService::new().await;
        let config = HashMap::from([(
            "ClaimMappings".to_string(),
            serde_json::json!({"svc": "service", "team": "team"}),
        )]);
        let method = service
            .create_auth_method("oidc", "jwt", None, None, None, None, Some(config))
            .await;

        for (bind_type, bind_name, bind_vars) in [
            ("service", "${value.service}", None),
            ("node", "${value.team}", None),
            (
                "templated-policy",
                "builtin/service",
                Some(HashMap::from([(
                    "name".to_string(),
                    "${value.service}".to_string(),
                )])),
            ),
        ] {
            let request = BindingRuleRequest {
                description: None,
                auth_method: method.name.clone(),
                selector: Some(
                    "value.service == \"Payments\" and \"platform\" in list.teams".to_string(),
                ),
                bind_type: bind_type.to_string(),
                bind_name: bind_name.to_string(),
                bind_vars,
            };
            service.create_binding_rule(request).await;
        }

        let claims = HashMap::from([
            ("service".to_string(), serde_json::json!("Payments")),
            ("team".to_string(), serde_json::json!("Platform")),
            ("teams".to_string(), serde_json::json!(["platform"])),
        ]);
        let bindings = apply_oidc_binding_rules(&service, &method, &claims, "dc1").await;

        assert_eq!(bindings.service_identities.len(), 1);
        assert_eq!(
            bindings.service_identities[0].service_name, "payments",
            "BindName interpolation must lowercase projected claim values"
        );
        assert_eq!(bindings.node_identities.len(), 1);
        assert_eq!(bindings.node_identities[0].node_name, "platform");
        assert_eq!(bindings.node_identities[0].datacenter, "dc1");
        assert_eq!(bindings.templated_policies.len(), 1);
        assert_eq!(
            bindings.templated_policies[0].template_name,
            "builtin/service"
        );
        assert_eq!(
            bindings.templated_policies[0]
                .template_variables
                .as_ref()
                .and_then(|variables| variables.name.as_deref()),
            Some("payments")
        );

        let token = service
            .create_token_with_bindings(
                "login",
                bindings.policies,
                bindings.roles,
                Some(bindings.service_identities),
                Some(bindings.node_identities),
                Some(bindings.templated_policies),
                false,
                None,
            )
            .await;

        assert!(
            service
                .authorize_with_level(
                    &token,
                    ResourceType::Service,
                    "payments",
                    AccessLevel::Write
                )
                .await
                .allowed,
            "service identity grants write on its own service"
        );
        assert!(
            service
                .authorize_with_level(&token, ResourceType::Service, "other", AccessLevel::Read)
                .await
                .allowed,
            "templated policy grants catalog-wide service read"
        );
        assert!(
            !service
                .authorize_with_level(&token, ResourceType::Service, "other", AccessLevel::Write)
                .await
                .allowed,
            "service identity must not grant write on other services"
        );
        assert!(
            !service
                .authorize_with_level(&token, ResourceType::Key, "app/config", AccessLevel::Read)
                .await
                .allowed,
            "ACL default policy still denies unrelated resources"
        );
    }

    #[tokio::test]
    async fn test_binding_rule_validation_rejects_invalid_rules() {
        let valid = BindingRuleRequest {
            description: None,
            auth_method: "oidc".to_string(),
            selector: Some("value.env == \"prod\"".to_string()),
            bind_type: "service".to_string(),
            bind_name: "${value.service}".to_string(),
            bind_vars: None,
        };
        assert!(validate_binding_rule_request(&valid).is_ok());

        let mut invalid = valid.clone();
        invalid.bind_type = "bogus".to_string();
        assert!(validate_binding_rule_request(&invalid).is_err());

        let mut invalid = valid.clone();
        invalid.selector = Some("value.env =".to_string());
        assert!(validate_binding_rule_request(&invalid).is_err());

        let mut invalid = valid.clone();
        invalid.bind_name = "Bad Name".to_string();
        assert!(validate_binding_rule_request(&invalid).is_err());

        let mut invalid = valid.clone();
        invalid.bind_type = "templated-policy".to_string();
        invalid.bind_name = "builtin/nope".to_string();
        assert!(validate_binding_rule_request(&invalid).is_err());

        let mut invalid = BindingRuleRequest {
            bind_type: "templated-policy".to_string(),
            bind_name: "builtin/service".to_string(),
            bind_vars: None,
            ..valid
        };
        assert!(
            validate_binding_rule_request(&invalid).is_err(),
            "builtin/service requires a name variable"
        );
        invalid.bind_vars = Some(HashMap::from([(
            "name".to_string(),
            "${value.service}".to_string(),
        )]));
        assert!(validate_binding_rule_request(&invalid).is_ok());
    }

    #[tokio::test]
    async fn test_templated_policy_bind_vars_accept_sdk_name_key() {
        let service = AclService::new().await;
        let config = HashMap::from([(
            "ClaimMappings".to_string(),
            serde_json::json!({"service": "service"}),
        )]);
        let method = service
            .create_auth_method("oidc", "jwt", None, None, None, None, Some(config))
            .await;
        let request = BindingRuleRequest {
            description: None,
            auth_method: method.name.clone(),
            selector: Some("value.service == \"api\"".to_string()),
            bind_type: "templated-policy".to_string(),
            bind_name: "builtin/service".to_string(),
            // Consul Go SDK marshals ACLTemplatedPolicyVariables.Name as "Name".
            bind_vars: Some(HashMap::from([(
                "Name".to_string(),
                "${value.service}".to_string(),
            )])),
        };
        assert!(
            validate_binding_rule_request(&request).is_ok(),
            "uppercase Name key must be accepted"
        );
        service.create_binding_rule(request).await;

        let claims = HashMap::from([("service".to_string(), serde_json::json!("api"))]);
        let bindings = apply_oidc_binding_rules(&service, &method, &claims, "dc1").await;
        assert_eq!(bindings.templated_policies.len(), 1);
        assert_eq!(
            bindings.templated_policies[0].template_name,
            "builtin/service"
        );
        assert_eq!(
            bindings.templated_policies[0]
                .template_variables
                .as_ref()
                .and_then(|variables| variables.name.as_deref()),
            Some("api")
        );
    }

    #[tokio::test]
    async fn test_binding_rules_apply_policy_and_role_with_claims() {
        let service = AclService::new().await;
        let config = HashMap::from([(
            "ClaimMappings".to_string(),
            serde_json::json!({"svc": "service"}),
        )]);
        let method = service
            .create_auth_method("oidc", "jwt", None, None, None, None, Some(config))
            .await;
        let policy = service
            .create_policy(
                "api",
                "Test",
                r#"service_prefix "" { policy = "read" }"#,
                None,
            )
            .await
            .expect("policy");
        let role = service
            .create_role("bind-role", "Test", vec![policy.name.clone()], None, None)
            .await;

        for (bind_type, bind_name, selector) in [
            (
                "policy",
                "${value.service}",
                Some("value.service == \"API\""),
            ),
            ("role", "bind-role", Some("value.service != \"web\"")),
        ] {
            service
                .create_binding_rule(BindingRuleRequest {
                    description: None,
                    auth_method: method.name.clone(),
                    selector: selector.map(str::to_string),
                    bind_type: bind_type.to_string(),
                    bind_name: bind_name.to_string(),
                    bind_vars: None,
                })
                .await;
        }

        // An interpolation failure must skip the rule, not create a bad binding.
        service
            .create_binding_rule(BindingRuleRequest {
                description: None,
                auth_method: method.name.clone(),
                selector: None,
                bind_type: "service".to_string(),
                bind_name: "${value.missing}".to_string(),
                bind_vars: None,
            })
            .await;

        let claims = HashMap::from([("service".to_string(), serde_json::json!("API"))]);
        let bindings = apply_oidc_binding_rules(&service, &method, &claims, "dc1").await;
        assert_eq!(bindings.policies, vec![policy.id.clone()]);
        assert_eq!(bindings.roles, vec![role.id.clone()]);
        assert!(
            bindings.service_identities.is_empty(),
            "unresolvable BindName must not mint an identity"
        );
    }

    #[tokio::test]
    async fn test_binding_rules_grant_node_identity_and_node_template() {
        let service = AclService::new().await;
        let config = HashMap::from([(
            "ClaimMappings".to_string(),
            serde_json::json!({"node": "node"}),
        )]);
        let method = service
            .create_auth_method("oidc", "jwt", None, None, None, None, Some(config))
            .await;

        for (bind_type, bind_name, bind_vars) in [
            ("node", "${value.node}", None),
            (
                "templated-policy",
                "builtin/node",
                Some(HashMap::from([(
                    "name".to_string(),
                    "${value.node}".to_string(),
                )])),
            ),
        ] {
            service
                .create_binding_rule(BindingRuleRequest {
                    description: None,
                    auth_method: method.name.clone(),
                    selector: Some("value.node == \"NODE-A\"".to_string()),
                    bind_type: bind_type.to_string(),
                    bind_name: bind_name.to_string(),
                    bind_vars,
                })
                .await;
        }

        let claims = HashMap::from([("node".to_string(), serde_json::json!("NODE-A"))]);
        let bindings = apply_oidc_binding_rules(&service, &method, &claims, "dc2").await;
        assert_eq!(bindings.node_identities.len(), 1);
        assert_eq!(bindings.node_identities[0].node_name, "node-a");
        assert_eq!(bindings.node_identities[0].datacenter, "dc2");
        assert_eq!(bindings.templated_policies.len(), 1);
        assert_eq!(bindings.templated_policies[0].template_name, "builtin/node");
        assert_eq!(
            bindings.templated_policies[0]
                .template_variables
                .as_ref()
                .and_then(|variables| variables.name.as_deref()),
            Some("node-a")
        );

        let token = service
            .create_token_with_bindings(
                "node-login",
                bindings.policies,
                bindings.roles,
                Some(bindings.service_identities),
                Some(bindings.node_identities),
                Some(bindings.templated_policies),
                false,
                None,
            )
            .await;
        assert!(
            service
                .authorize_with_level(&token, ResourceType::Node, "node-a", AccessLevel::Write)
                .await
                .allowed
        );
        assert!(
            service
                .authorize_with_level(&token, ResourceType::Node, "other", AccessLevel::Read)
                .await
                .allowed,
            "node identity grants catalog-wide node read"
        );
        assert!(
            !service
                .authorize_with_level(&token, ResourceType::Node, "other", AccessLevel::Write)
                .await
                .allowed
        );
    }

    #[test]
    fn test_acl_token_binding_fields_serde_roundtrip() {
        let token = AclToken {
            service_identities: Some(vec![ServiceIdentity {
                service_name: "api".to_string(),
                datacenters: Some(vec!["dc1".to_string()]),
            }]),
            node_identities: Some(vec![NodeIdentity {
                node_name: "node-a".to_string(),
                datacenter: "dc1".to_string(),
            }]),
            templated_policies: Some(vec![TemplatedPolicyLink {
                template_name: "builtin/service".to_string(),
                template_variables: Some(TemplatedPolicyVariables {
                    name: Some("api".to_string()),
                }),
                datacenters: None,
            }]),
            ..AclToken::default()
        };

        let json = serde_json::to_string(&token).expect("serialize token");
        for field in [
            "\"ServiceIdentities\"",
            "\"NodeIdentities\"",
            "\"TemplatedPolicies\"",
        ] {
            assert!(json.contains(field), "missing wire field {field}");
        }
        let decoded: AclToken = serde_json::from_str(&json).expect("deserialize token");
        let service_ids = decoded.service_identities.expect("service identities");
        assert_eq!(service_ids.len(), 1);
        assert_eq!(service_ids[0].service_name, "api");
        assert_eq!(
            service_ids[0].datacenters.as_deref(),
            Some(&["dc1".to_string()][..])
        );
        let node_ids = decoded.node_identities.expect("node identities");
        assert_eq!(node_ids.len(), 1);
        assert_eq!(node_ids[0].node_name, "node-a");
        assert_eq!(node_ids[0].datacenter, "dc1");
        let templates = decoded.templated_policies.expect("templated policies");
        assert_eq!(templates.len(), 1);
        assert_eq!(templates[0].template_name, "builtin/service");
        assert_eq!(
            templates[0]
                .template_variables
                .as_ref()
                .and_then(|variables| variables.name.as_deref()),
            Some("api")
        );

        // Tokens persisted before P3a do not carry the new fields.
        let legacy = serde_json::json!({
            "AccessorID": "legacy",
            "Description": "legacy token",
            "Policies": [],
            "Roles": [],
            "Local": false,
            "CreateTime": "now",
            "ModifyTime": "now"
        });
        let legacy: AclToken = serde_json::from_value(legacy).expect("legacy token");
        assert!(legacy.service_identities.is_none());
        assert!(legacy.node_identities.is_none());
        assert!(legacy.templated_policies.is_none());
    }

    #[tokio::test]
    async fn test_intention_default_allow_matches_acl_default_policy() {
        let disabled = AclService::disabled();
        assert!(disabled.intention_default_allow());

        let deny = AclService::new().await;
        assert!(
            !deny.intention_default_allow(),
            "acl default deny must deny connect by default"
        );

        let allow = AclService::new()
            .await
            .with_default_policy(RulePolicy::Write);
        assert!(
            allow.intention_default_allow(),
            "acl default allow must allow connect by default"
        );
    }

    #[tokio::test]
    async fn test_permission_denied_reason_includes_accessor_and_resource() {
        let svc = AclService::new().await;
        let token = AclToken {
            accessor_id: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_string(),
            ..Default::default()
        };
        let result = svc
            .authorize_with_level(
                &token,
                ResourceType::Key,
                "other/secret",
                AccessLevel::Write,
            )
            .await;
        assert!(!result.allowed);
        assert_eq!(
            result.reason,
            "Permission denied: token with AccessorID 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee' \
             lacks permission 'key:write' on \"other/secret\""
        );
    }
}
