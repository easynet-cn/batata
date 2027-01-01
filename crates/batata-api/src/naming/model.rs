// Naming module API models for service discovery
// This file defines request/response structures for service registration, discovery, and subscription

use std::collections::{HashMap, HashSet};

use prost_types::Any;
use serde::{Deserialize, Deserializer, Serialize};

use crate::{
    grpc::Payload,
    model::NAMING_MODULE,
    remote::model::{Request, RequestTrait, Response, ResponseTrait, ServerRequest},
};

fn serialize_naming_module<S>(_: &str, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(NAMING_MODULE)
}

fn deserialize_naming_module<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let _: serde::de::IgnoredAny = serde::Deserialize::deserialize(deserializer)?;
    Ok(NAMING_MODULE.to_string())
}

// Instance type constants
/// Instance type: ephemeral (auto-registered).
pub const INSTANCE_TYPE_EPHEMERAL: &str = "ephemeral";
/// Instance type: persistent (manually managed).
pub const INSTANCE_TYPE_PERSISTENT: &str = "persistent";

// Preserved metadata keys (Nacos stores heartbeat timeouts as metadata, not top-level fields)
/// Preserved metadata key: heartbeat interval.
pub const PRESERVED_HEART_BEAT_INTERVAL: &str = "preserved.heart.beat.interval";
/// Preserved metadata key: heartbeat timeout.
pub const PRESERVED_HEART_BEAT_TIMEOUT: &str = "preserved.heart.beat.timeout";
/// Preserved metadata key: IP delete timeout.
pub const PRESERVED_IP_DELETE_TIMEOUT: &str = "preserved.ip.delete.timeout";
/// Preserved metadata key: instance ID generator.
pub const PRESERVED_INSTANCE_ID_GENERATOR: &str = "preserved.instance.id.generator";
/// Preserved metadata key: registration source (e.g., "Dubbo", "SpringCloud").
/// Set by client SDK to identify the registration framework. Server does not enforce this.
pub const PRESERVED_REGISTER_SOURCE: &str = "preserved.register.source";

// Request type constants
/// Request type: register an instance.
pub const REGISTER_INSTANCE: &str = "registerInstance";
/// Request type: deregister an instance.
pub const DE_REGISTER_INSTANCE: &str = "deregisterInstance";
/// Request type: batch register instances.
pub const BATCH_REGISTER_INSTANCE: &str = "batchRegisterInstance";
/// Request type: batch deregister instances.
pub const BATCH_DE_REGISTER_INSTANCE: &str = "batchDeregisterInstance";

/// Go SDK sends `metadata: null` for deregister/batch requests where no
/// metadata was supplied. Upstream Java's `Map` field tolerates null; serde's
/// `HashMap` does not, so normalise null to an empty map on the wire.
fn deserialize_nullable_string_map<'de, D>(
    deserializer: D,
) -> Result<HashMap<String, String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<HashMap<String, String>>::deserialize(deserializer)?.unwrap_or_default())
}

// Service instance information
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
/// The `Instance` struct.
///
/// Serialization is hand-written (see the `Serialize` impl below) so the four
/// heartbeat/id-generator properties are emitted as computed wire fields,
/// matching upstream's getter-only `Instance` in Nacos 3.3.1. They are derived
/// from `metadata` on every serialization and are never stored as fields, so a
/// client-supplied value can never make them stale.
pub struct Instance {
    /// The `instance_id` field.
    pub instance_id: String,
    /// The `ip` field.
    pub ip: String,
    /// The `port` field.
    pub port: i32,
    /// The `weight` field.
    pub weight: f64,
    /// The `healthy` field.
    pub healthy: bool,
    /// The `enabled` field.
    pub enabled: bool,
    /// The `ephemeral` field.
    pub ephemeral: bool,
    /// The `cluster_name` field.
    pub cluster_name: String,
    /// The `service_name` field.
    pub service_name: String,
    /// The `metadata` field.
    #[serde(default, deserialize_with = "deserialize_nullable_string_map")]
    pub metadata: HashMap<String, String>,
}

/// Upstream 3.3.1 `Instance` has no setters for the four computed properties;
/// Jackson emits them from getter-only methods on every serialization. Mirror
/// that here: deserialize ignores these keys (the struct has no such fields),
/// and serialize recomputes them from `metadata` with the upstream defaults.
impl Serialize for Instance {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;

        let mut state = serializer.serialize_struct("Instance", 14)?;
        state.serialize_field("instanceId", &self.instance_id)?;
        state.serialize_field("ip", &self.ip)?;
        state.serialize_field("port", &self.port)?;
        state.serialize_field("weight", &self.weight)?;
        state.serialize_field("healthy", &self.healthy)?;
        state.serialize_field("enabled", &self.enabled)?;
        state.serialize_field("ephemeral", &self.ephemeral)?;
        state.serialize_field("clusterName", &self.cluster_name)?;
        state.serialize_field("serviceName", &self.service_name)?;
        state.serialize_field("metadata", &self.metadata)?;
        state.serialize_field("instanceHeartBeatInterval", &self.get_heartbeat_interval())?;
        state.serialize_field("instanceHeartBeatTimeOut", &self.get_heartbeat_timeout())?;
        state.serialize_field("ipDeleteTimeout", &self.get_ip_delete_timeout())?;
        state.serialize_field("instanceIdGenerator", &self.get_instance_id_generator())?;
        state.end()
    }
}

/// Clamp weight to valid range [0.0, 10000.0], defaulting to 1.0 for negative values
pub fn clamp_weight(weight: f64) -> f64 {
    if weight < crate::model::MIN_WEIGHT_VALUE {
        crate::model::DEFAULT_INSTANCE_WEIGHT
    } else if weight > crate::model::MAX_WEIGHT_VALUE {
        crate::model::MAX_WEIGHT_VALUE
    } else {
        weight
    }
}

/// Default group name. Mirrors Nacos `Constants.DEFAULT_GROUP`.
pub const DEFAULT_GROUP_NAME: &str = "DEFAULT_GROUP";

/// Compose `group@@serviceName`.
///
/// Nacos `NamingUtils.getGroupedName` rejects blank inputs, but the ID
/// generator path uses the non-validating composition, so an empty group falls
/// back to `DEFAULT_GROUP` here.
///
/// A `service_name` that is **already** grouped is returned untouched: SDKs
/// routinely send `group@@name` as the service name, and re-grouping it would
/// yield `DEFAULT_GROUP@@group@@name`.
pub fn grouped_service_name(group_name: &str, service_name: &str) -> String {
    if service_name.contains(crate::model::SERVICE_INFO_SPLITER) {
        return service_name.to_string();
    }
    let group = if group_name.is_empty() {
        DEFAULT_GROUP_NAME
    } else {
        group_name
    };
    format!(
        "{}{}{}",
        group,
        crate::model::SERVICE_INFO_SPLITER,
        service_name
    )
}

/// Generate the client-facing instance ID the way Nacos
/// `DefaultInstanceIdGenerator` does:
/// `ip#port#clusterName#group@@serviceName` (4 segments).
pub fn default_instance_id(
    ip: &str,
    port: i32,
    cluster_name: &str,
    group_name: &str,
    service_name: &str,
) -> String {
    let cluster = if cluster_name.is_empty() {
        crate::model::DEFAULT_CLUSTER_NAME
    } else {
        cluster_name
    };
    generate_instance_id(
        ip,
        port,
        cluster,
        &grouped_service_name(group_name, service_name),
    )
}

/// Fill in the fields Nacos `InstanceUtil.setInstanceIdIfEmpty` is responsible
/// for, on the gRPC path.
///
/// * empty `cluster_name` → `DEFAULT` (this is the *only* default Nacos fills
///   in on the gRPC path — namespace, group and service name are left exactly
///   as the SDK sent them);
/// * blank `service_name` → `group@@serviceName`;
/// * empty `instance_id` → [`default_instance_id`]. A client-supplied ID is
///   **preserved**: Nacos keeps it as `Constants.CUSTOM_INSTANCE_ID` and hands
///   it back verbatim on queries, so overwriting it would break clients that
///   reconcile instances by that ID.
pub fn normalize_instance(group_name: &str, service_name: &str, instance: &mut Instance) {
    if instance.cluster_name.is_empty() {
        instance.cluster_name = crate::model::DEFAULT_CLUSTER_NAME.to_string();
    }
    let grouped = grouped_service_name(group_name, service_name);
    if instance.service_name.trim().is_empty() {
        instance.service_name = grouped.clone();
    }
    if instance.instance_id.trim().is_empty() {
        instance.instance_id = generate_instance_id(
            &instance.ip,
            instance.port,
            &instance.cluster_name,
            &grouped,
        );
    }
}

/// Highest accepted port number. Mirrors `Instance.MAX_PORT`.
pub const MAX_PORT: i32 = 65535;

/// Why an instance was rejected before it ever reached the store.
///
/// Nacos `Instance#validate` throws `NacosApiException(INVALID_PARAM, ...)`;
/// batata reports the same two conditions as a value so the gRPC handler can
/// map them onto `PARAMETER_MISSING` / `PARAMETER_VALIDATE_ERROR`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceParamError {
    /// `ip` is blank. Upstream: `PARAMETER_MISSING`.
    MissingIp,
    /// `port` is outside `0..=65535`. Upstream: `PARAMETER_VALIDATE_ERROR`.
    InvalidPort(i32),
}

impl InstanceParamError {
    /// The upstream message text, so SDK-side logs match.
    pub fn message(&self) -> String {
        match self {
            Self::MissingIp => "Required parameter 'ip' type String is not present".to_string(),
            Self::InvalidPort(_) => {
                "Required parameter 'port' type int is require 0 ~ 65535".to_string()
            }
        }
    }
}

/// The gRPC-path parameter check, mirroring `Instance#validate`.
///
/// Note that upstream accepts `port == 0` — only a negative port or one above
/// 65535 is rejected. The HTTP layer is stricter (it rejects `port <= 0`), and
/// that asymmetry is upstream's, not an accident.
pub fn validate_instance(instance: &Instance) -> Result<(), InstanceParamError> {
    if instance.ip.trim().is_empty() {
        return Err(InstanceParamError::MissingIp);
    }
    if instance.port < 0 || instance.port > MAX_PORT {
        return Err(InstanceParamError::InvalidPort(instance.port));
    }
    Ok(())
}

/// Generate the client-facing instance ID: ip#port#clusterName#serviceName
///
/// `service_name` is used verbatim as the 4th segment — pass
/// [`grouped_service_name`] output (or call [`default_instance_id`]) so the ID
/// keeps the upstream `group@@serviceName` shape.
pub fn generate_instance_id(ip: &str, port: i32, cluster_name: &str, service_name: &str) -> String {
    format!("{}#{}#{}#{}", ip, port, cluster_name, service_name)
}

impl Instance {
    /// Creates a new instance.
    pub fn new(ip: String, port: i32) -> Self {
        Self {
            ip,
            port,
            weight: 1.0,
            healthy: true,
            enabled: true,
            ephemeral: true,
            ..Default::default()
        }
    }

    /// Generate instance key for internal map storage (service-scoped)
    pub fn key(&self) -> String {
        format!("{}#{}#{}", self.ip, self.port, self.cluster_name)
    }

    /// Get heartbeat interval from preserved metadata (default 5000ms)
    pub fn get_heartbeat_interval(&self) -> i64 {
        self.get_metadata_i64(
            PRESERVED_HEART_BEAT_INTERVAL,
            crate::model::DEFAULT_HEART_BEAT_INTERVAL,
        )
    }

    /// Get heartbeat timeout from preserved metadata (default 15000ms)
    pub fn get_heartbeat_timeout(&self) -> i64 {
        self.get_metadata_i64(
            PRESERVED_HEART_BEAT_TIMEOUT,
            crate::model::DEFAULT_HEART_BEAT_TIMEOUT,
        )
    }

    /// Get IP delete timeout from preserved metadata (default 30000ms)
    pub fn get_ip_delete_timeout(&self) -> i64 {
        self.get_metadata_i64(
            PRESERVED_IP_DELETE_TIMEOUT,
            crate::model::DEFAULT_IP_DELETE_TIMEOUT,
        )
    }

    /// Get instance ID generator from preserved metadata (default "simple")
    pub fn get_instance_id_generator(&self) -> String {
        self.metadata
            .get(PRESERVED_INSTANCE_ID_GENERATOR)
            .cloned()
            .unwrap_or_else(|| crate::model::DEFAULT_INSTANCE_ID_GENERATOR.to_string())
    }

    fn get_metadata_i64(&self, key: &str, default: i64) -> i64 {
        self.metadata
            .get(key)
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    }
}

// Service information
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
/// The `Service` struct.
pub struct Service {
    /// The `name` field.
    pub name: String,
    /// The `group_name` field.
    pub group_name: String,
    /// The `clusters` field.
    pub clusters: String,
    /// The `cache_millis` field.
    pub cache_millis: i64,
    /// The `hosts` field.
    pub hosts: Vec<Instance>,
    /// The `last_ref_time` field.
    pub last_ref_time: i64,
    /// The `checksum` field.
    pub checksum: String,
    /// The `all_ips` field.
    pub all_ips: bool,
    /// The `reach_protection_threshold` field.
    pub reach_protection_threshold: bool,
    /// Service-level metadata (set via service create/update API)
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub metadata: HashMap<String, String>,
    /// Protection threshold (0.0 to 1.0). When healthy ratio drops below this,
    /// all instances (including unhealthy) are returned to prevent cascading failure.
    #[serde(default)]
    pub protect_threshold: f32,
}

impl Service {
    /// Creates a new instance.
    pub fn new(name: String, group_name: String) -> Self {
        Self {
            name,
            group_name,
            cache_millis: 1000,
            ..Default::default()
        }
    }

    /// Get healthy instances
    pub fn healthy_hosts(&self) -> Vec<&Instance> {
        self.hosts
            .iter()
            .filter(|h| h.healthy && h.enabled)
            .collect()
    }
}

// Service list item
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `ServiceInfo` struct.
pub struct ServiceInfo {
    /// The `name` field.
    pub name: String,
    /// The `group_name` field.
    pub group_name: String,
    /// The `cluster_count` field.
    pub cluster_count: i32,
    /// The `ip_count` field.
    pub ip_count: i32,
    /// The `healthy_instance_count` field.
    pub healthy_instance_count: i32,
    /// The `trigger_flag` field.
    ///
    /// Upstream `ServiceView` types this as `String` (it is frequently empty),
    /// so a `bool` here fails to deserialize every real service-list response.
    pub trigger_flag: String,
}

// Base naming request structure
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
/// The `NamingRequest` struct.
pub struct NamingRequest {
    #[serde(flatten)]
    /// The `request` field.
    pub request: Request,
    /// The `namespace` field.
    pub namespace: String,
    /// The `service_name` field.
    pub service_name: String,
    /// The `group_name` field.
    pub group_name: String,
    #[serde(
        serialize_with = "serialize_naming_module",
        deserialize_with = "deserialize_naming_module"
    )]
    module: String,
}

impl NamingRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            request: Request::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(base NamingRequest, request);

// Instance registration/deregistration request
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
/// The `InstanceRequest` struct.
pub struct InstanceRequest {
    #[serde(flatten)]
    /// The `naming_request` field.
    pub naming_request: NamingRequest,
    /// The `type` field.
    pub r#type: String, // registerInstance or deregisterInstance
    /// The `instance` field.
    pub instance: Instance,
}

impl InstanceRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            naming_request: NamingRequest::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(InstanceRequest, naming_request);

impl From<&Payload> for InstanceRequest {
    fn from(value: &Payload) -> Self {
        InstanceRequest::from_payload(value)
    }
}

// Batch instance request for multiple instances
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
/// The `BatchInstanceRequest` struct.
pub struct BatchInstanceRequest {
    #[serde(flatten)]
    /// The `naming_request` field.
    pub naming_request: NamingRequest,
    /// The `type` field.
    pub r#type: String,
    /// The `instances` field.
    pub instances: Vec<Instance>,
}

impl BatchInstanceRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            naming_request: NamingRequest::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(BatchInstanceRequest, naming_request);

impl From<&Payload> for BatchInstanceRequest {
    fn from(value: &Payload) -> Self {
        BatchInstanceRequest::from_payload(value)
    }
}

// Persistent instance request
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
/// The `PersistentInstanceRequest` struct.
pub struct PersistentInstanceRequest {
    #[serde(flatten)]
    /// The `naming_request` field.
    pub naming_request: NamingRequest,
    /// The `type` field.
    pub r#type: String,
    /// The `instance` field.
    pub instance: Instance,
}

impl PersistentInstanceRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            naming_request: NamingRequest::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(PersistentInstanceRequest, naming_request);

impl From<&Payload> for PersistentInstanceRequest {
    fn from(value: &Payload) -> Self {
        PersistentInstanceRequest::from_payload(value)
    }
}

// Service list request for listing services
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
/// The `ServiceListRequest` struct.
pub struct ServiceListRequest {
    #[serde(flatten)]
    /// The `naming_request` field.
    pub naming_request: NamingRequest,
    /// The `page_no` field.
    pub page_no: i32,
    /// The `page_size` field.
    pub page_size: i32,
    /// The `selector` field.
    pub selector: String,
}

impl ServiceListRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            naming_request: NamingRequest::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(ServiceListRequest, naming_request);

impl From<&Payload> for ServiceListRequest {
    fn from(value: &Payload) -> Self {
        ServiceListRequest::from_payload(value)
    }
}

// Service query request for querying service details
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
/// The `ServiceQueryRequest` struct.
pub struct ServiceQueryRequest {
    #[serde(flatten)]
    /// The `naming_request` field.
    pub naming_request: NamingRequest,
    /// The `cluster` field.
    pub cluster: String,
    /// The `healthy_only` field.
    pub healthy_only: bool,
    /// The `udp_port` field.
    pub udp_port: i32,
}

impl ServiceQueryRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            naming_request: NamingRequest::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(ServiceQueryRequest, naming_request);

impl From<&Payload> for ServiceQueryRequest {
    fn from(value: &Payload) -> Self {
        ServiceQueryRequest::from_payload(value)
    }
}

// Subscribe service request for subscribing to service changes
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
/// The `SubscribeServiceRequest` struct.
pub struct SubscribeServiceRequest {
    #[serde(flatten)]
    /// The `naming_request` field.
    pub naming_request: NamingRequest,
    /// The `subscribe` field.
    pub subscribe: bool,
    /// The `clusters` field.
    pub clusters: String,
}

impl SubscribeServiceRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            naming_request: NamingRequest::new(),
            subscribe: true,
            ..Default::default()
        }
    }
}

impl_request_trait!(SubscribeServiceRequest, naming_request);

impl From<&Payload> for SubscribeServiceRequest {
    fn from(value: &Payload) -> Self {
        SubscribeServiceRequest::from_payload(value)
    }
}

// Notify subscriber request for pushing service changes to subscribers
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
/// The `NotifySubscriberRequest` struct.
pub struct NotifySubscriberRequest {
    #[serde(flatten)]
    /// The `server_request` field.
    pub server_request: ServerRequest,
    /// Local echo of the namespace; upstream `NotifySubscriberRequest.buildNotifySubscriberRequest`
    /// populates only `serviceInfo`, so these fields are never emitted on the wire.
    #[serde(default, skip_serializing)]
    pub namespace: String,
    /// Local echo of the service name; omitted on the upstream wire.
    #[serde(default, skip_serializing)]
    pub service_name: String,
    /// Local echo of the group name; omitted on the upstream wire.
    #[serde(default, skip_serializing)]
    pub group_name: String,
    /// The `service_info` field.
    pub service_info: Service,
    #[serde(
        serialize_with = "serialize_naming_module",
        deserialize_with = "deserialize_naming_module"
    )]
    module: String,
}

impl NotifySubscriberRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            server_request: ServerRequest::new(),
            ..Default::default()
        }
    }

    /// Create a notification for a service change
    pub fn for_service(
        namespace: &str,
        group_name: &str,
        service_name: &str,
        service_info: Service,
    ) -> Self {
        Self {
            server_request: ServerRequest::new(),
            namespace: namespace.to_string(),
            group_name: group_name.to_string(),
            service_name: service_name.to_string(),
            service_info,
            module: "naming".to_string(),
        }
    }
}

impl_request_trait!(NotifySubscriberRequest, server_request);

impl From<&Payload> for NotifySubscriberRequest {
    fn from(value: &Payload) -> Self {
        NotifySubscriberRequest::from_payload(value)
    }
}

// Fuzzy watch notify request base
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
/// The `FuzzyWatchNotifyRequest` struct.
pub struct FuzzyWatchNotifyRequest {
    #[serde(flatten)]
    /// The `server_request` field.
    pub server_request: ServerRequest,
    #[serde(
        serialize_with = "serialize_naming_module",
        deserialize_with = "deserialize_naming_module"
    )]
    module: String,
    /// Sync type: "FUZZY_WATCH_RESOURCE_CHANGED" for change notifications
    pub sync_type: String,
}

impl FuzzyWatchNotifyRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            server_request: ServerRequest::new(),
            sync_type: crate::model::FUZZY_WATCH_RESOURCE_CHANGED.to_string(),
            ..Default::default()
        }
    }
}

impl_request_trait!(base FuzzyWatchNotifyRequest, server_request);

// Naming fuzzy watch request
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
/// The `NamingFuzzyWatchRequest` struct.
pub struct NamingFuzzyWatchRequest {
    #[serde(flatten)]
    /// The `request` field.
    pub request: Request,
    /// The `namespace` field.
    pub namespace: String,
    /// The `service_name_pattern` field.
    pub service_name_pattern: String,
    /// The `group_name_pattern` field.
    pub group_name_pattern: String,
    #[serde(default)]
    /// The `group_key_pattern` field.
    pub group_key_pattern: String,
    /// Named `receivedGroupKeys` in the upstream Java SDK; keep the old batata
    /// `receivedServiceKeys` spelling as a decode alias.
    #[serde(default, rename = "receivedGroupKeys", alias = "receivedServiceKeys")]
    pub received_service_keys: HashSet<String>,
    /// The `watch_type` field.
    pub watch_type: String,
    /// Jackson serializes Java `boolean isInitializing` as `initializing` (strips `is` prefix)
    #[serde(alias = "isInitializing")]
    pub initializing: bool,
    #[serde(
        serialize_with = "serialize_naming_module",
        deserialize_with = "deserialize_naming_module"
    )]
    module: String,
}

impl NamingFuzzyWatchRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            request: Request::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(NamingFuzzyWatchRequest, request);

impl From<&Payload> for NamingFuzzyWatchRequest {
    fn from(value: &Payload) -> Self {
        NamingFuzzyWatchRequest::from_payload(value)
    }
}

// Naming fuzzy watch change notify context
#[derive(Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
/// The `NamingContext` struct.
pub struct NamingContext {
    /// The `service_key` field.
    pub service_key: String,
    /// Named "changedType" in Java SDK (not "changeType"); may be omitted
    /// during the initial fuzzy watch sync.
    #[serde(rename = "changedType")]
    pub changed_type: String,
}

// Naming fuzzy watch change notify request
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
/// The `NamingFuzzyWatchChangeNotifyRequest` struct.
pub struct NamingFuzzyWatchChangeNotifyRequest {
    #[serde(flatten)]
    /// The `fuzzy_watch_notify_request` field.
    pub fuzzy_watch_notify_request: FuzzyWatchNotifyRequest,
    /// The `service_key` field.
    pub service_key: String,
    #[serde(rename = "changedType")]
    /// The `changed_type` field.
    pub changed_type: String,
}

impl NamingFuzzyWatchChangeNotifyRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            fuzzy_watch_notify_request: FuzzyWatchNotifyRequest::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(
    NamingFuzzyWatchChangeNotifyRequest,
    fuzzy_watch_notify_request
);

impl From<&Payload> for NamingFuzzyWatchChangeNotifyRequest {
    fn from(value: &Payload) -> Self {
        NamingFuzzyWatchChangeNotifyRequest::from_payload(value)
    }
}

// Naming fuzzy watch sync request
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
/// The `NamingFuzzyWatchSyncRequest` struct.
pub struct NamingFuzzyWatchSyncRequest {
    #[serde(flatten)]
    /// The `fuzzy_watch_notify_request` field.
    pub fuzzy_watch_notify_request: FuzzyWatchNotifyRequest,
    /// Combined pattern in format "namespace>>group>>service" (Java SDK field name)
    pub group_key_pattern: String,
    /// Kept for backward compatibility with internal code
    #[serde(skip_serializing)]
    pub pattern_namespace: String,
    #[serde(skip_serializing)]
    /// The `pattern_service_name` field.
    pub pattern_service_name: String,
    #[serde(skip_serializing)]
    /// The `pattern_group_name` field.
    pub pattern_group_name: String,
    /// The `total_batch` field.
    pub total_batch: i32,
    /// The `current_batch` field.
    pub current_batch: i32,
    /// The `contexts` field.
    pub contexts: HashSet<NamingContext>,
}

impl NamingFuzzyWatchSyncRequest {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            fuzzy_watch_notify_request: FuzzyWatchNotifyRequest::new(),
            ..Default::default()
        }
    }
}

impl_request_trait!(NamingFuzzyWatchSyncRequest, fuzzy_watch_notify_request);

impl From<&Payload> for NamingFuzzyWatchSyncRequest {
    fn from(value: &Payload) -> Self {
        NamingFuzzyWatchSyncRequest::from_payload(value)
    }
}

// ============== Response Types ==============

// Instance response
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `InstanceResponse` struct.
pub struct InstanceResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
    /// The `type` field.
    pub r#type: String,
}

impl InstanceResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
            ..Default::default()
        }
    }
}

impl_response_trait!(InstanceResponse);

impl From<InstanceResponse> for Any {
    fn from(val: InstanceResponse) -> Self {
        val.to_any()
    }
}

// Batch instance response
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `BatchInstanceResponse` struct.
pub struct BatchInstanceResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
    /// The `type` field.
    pub r#type: String,
}

impl BatchInstanceResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
            ..Default::default()
        }
    }
}

impl_response_trait!(BatchInstanceResponse);

impl From<BatchInstanceResponse> for Any {
    fn from(val: BatchInstanceResponse) -> Self {
        val.to_any()
    }
}

// Service list response
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `ServiceListResponse` struct.
pub struct ServiceListResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
    /// The `count` field.
    pub count: i32,
    /// The `service_names` field.
    pub service_names: Vec<String>,
}

impl ServiceListResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
            ..Default::default()
        }
    }
}

impl_response_trait!(ServiceListResponse);

impl From<ServiceListResponse> for Any {
    fn from(val: ServiceListResponse) -> Self {
        val.to_any()
    }
}

// Query service response
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `QueryServiceResponse` struct.
pub struct QueryServiceResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
    /// The `service_info` field.
    pub service_info: Service,
}

impl QueryServiceResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
            ..Default::default()
        }
    }
}

impl_response_trait!(QueryServiceResponse);

impl From<QueryServiceResponse> for Any {
    fn from(val: QueryServiceResponse) -> Self {
        val.to_any()
    }
}

// Subscribe service response
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `SubscribeServiceResponse` struct.
pub struct SubscribeServiceResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
    /// The `service_info` field.
    pub service_info: Service,
}

impl SubscribeServiceResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
            ..Default::default()
        }
    }
}

impl_response_trait!(SubscribeServiceResponse);

impl From<SubscribeServiceResponse> for Any {
    fn from(val: SubscribeServiceResponse) -> Self {
        val.to_any()
    }
}

// Notify subscriber response
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `NotifySubscriberResponse` struct.
pub struct NotifySubscriberResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
}

impl NotifySubscriberResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
        }
    }
}

impl_response_trait!(NotifySubscriberResponse);

impl From<NotifySubscriberResponse> for Any {
    fn from(val: NotifySubscriberResponse) -> Self {
        val.to_any()
    }
}

// Naming fuzzy watch response
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `NamingFuzzyWatchResponse` struct.
pub struct NamingFuzzyWatchResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
}

impl NamingFuzzyWatchResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
        }
    }
}

impl_response_trait!(NamingFuzzyWatchResponse);

impl From<NamingFuzzyWatchResponse> for Any {
    fn from(val: NamingFuzzyWatchResponse) -> Self {
        val.to_any()
    }
}

// Naming fuzzy watch change notify response
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `NamingFuzzyWatchChangeNotifyResponse` struct.
pub struct NamingFuzzyWatchChangeNotifyResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
}

impl NamingFuzzyWatchChangeNotifyResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
        }
    }
}

impl_response_trait!(NamingFuzzyWatchChangeNotifyResponse);

impl From<NamingFuzzyWatchChangeNotifyResponse> for Any {
    fn from(val: NamingFuzzyWatchChangeNotifyResponse) -> Self {
        val.to_any()
    }
}

// Naming fuzzy watch sync response
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
/// The `NamingFuzzyWatchSyncResponse` struct.
pub struct NamingFuzzyWatchSyncResponse {
    #[serde(flatten)]
    /// The `response` field.
    pub response: Response,
}

impl NamingFuzzyWatchSyncResponse {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            response: Response::new(),
        }
    }
}

impl_response_trait!(NamingFuzzyWatchSyncResponse);

impl From<NamingFuzzyWatchSyncResponse> for Any {
    fn from(val: NamingFuzzyWatchSyncResponse) -> Self {
        val.to_any()
    }
}

// ============== Form Types for HTTP API ==============

/// Query parameters for service discovery
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ServiceQuery {
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `group_name` field.
    pub group_name: String,
    /// The `service_name` field.
    pub service_name: String,
    /// The `clusters` field.
    pub clusters: String,
    /// The `healthy_only` field.
    pub healthy_only: bool,
}

/// Instance registration parameters
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct InstanceRegisterForm {
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `group_name` field.
    pub group_name: String,
    /// The `service_name` field.
    pub service_name: String,
    /// The `ip` field.
    pub ip: String,
    /// The `port` field.
    pub port: i32,
    /// The `weight` field.
    pub weight: f64,
    /// The `enabled` field.
    pub enabled: bool,
    /// The `healthy` field.
    pub healthy: bool,
    /// The `ephemeral` field.
    pub ephemeral: bool,
    /// The `cluster_name` field.
    pub cluster_name: String,
    /// The `metadata` field.
    pub metadata: Option<String>,
}

impl InstanceRegisterForm {
    /// Converts to instance.
    pub fn to_instance(&self) -> Instance {
        let metadata: HashMap<String, String> = self
            .metadata
            .as_ref()
            .and_then(|m| serde_json::from_str(m).ok())
            .unwrap_or_default();

        let cluster_name = if self.cluster_name.is_empty() {
            "DEFAULT".to_string()
        } else {
            self.cluster_name.clone()
        };

        Instance {
            instance_id: generate_instance_id(
                &self.ip,
                self.port,
                &cluster_name,
                &self.service_name,
            ),
            ip: self.ip.clone(),
            port: self.port,
            weight: if self.weight <= 0.0 { 1.0 } else { self.weight },
            enabled: self.enabled,
            healthy: self.healthy,
            ephemeral: self.ephemeral,
            cluster_name,
            service_name: self.service_name.clone(),
            metadata,
        }
    }
}

/// Instance heartbeat parameters
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HeartbeatForm {
    /// The `namespace_id` field.
    pub namespace_id: String,
    /// The `group_name` field.
    pub group_name: String,
    /// The `service_name` field.
    pub service_name: String,
    /// The `cluster_name` field.
    pub cluster_name: String,
    /// The `ip` field.
    pub ip: String,
    /// The `port` field.
    pub port: i32,
    /// The `beat` field.
    pub beat: Option<String>,
}

/// Create cluster form
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CreateClusterForm {
    /// The `namespace_id` field.
    pub namespace_id: Option<String>,
    /// The `group_name` field.
    pub group_name: Option<String>,
    /// The `service_name` field.
    pub service_name: String,
    /// The `cluster_name` field.
    pub cluster_name: String,
    /// The `health_checker` field.
    pub health_checker: Option<HealthCheckerConfigForm>,
    /// The `metadata` field.
    pub metadata: Option<HashMap<String, String>>,
}

/// Health checker configuration form
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HealthCheckerConfigForm {
    #[serde(default = "default_health_check_type")]
    /// The `type` field.
    pub r#type: String,
    /// The `check_port` field.
    pub check_port: Option<i32>,
    /// The `use_instance_port` field.
    pub use_instance_port: Option<bool>,
    /// The `path` field.
    pub path: Option<String>,
    /// The `headers` field.
    pub headers: Option<String>,
    /// The `expected_code` field.
    pub expected_code: Option<String>,
}

fn default_health_check_type() -> String {
    "TCP".to_string()
}

// ============== Service-level Types ==============

/// Service-level metadata stored separately from instances
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ServiceMetadata {
    /// Protection threshold (0.0 to 1.0)
    pub protect_threshold: f64,
    /// Service metadata key-value pairs
    pub metadata: HashMap<String, String>,
    /// Service selector type (e.g., "none", "label")
    pub selector_type: String,
    /// Service selector expression
    pub selector_expression: String,
    /// Whether this service's instances are ephemeral by default
    pub ephemeral: bool,
    /// Revision counter for change detection / cache invalidation
    pub revision: u64,
}

/// Protection threshold information
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProtectionInfo {
    /// Configured protection threshold (0.0 to 1.0)
    pub threshold: f32,
    /// Total number of instances
    pub total_instances: usize,
    /// Number of healthy instances
    pub healthy_instances: usize,
    /// Current healthy ratio (healthy_instances / total_instances)
    pub healthy_ratio: f32,
    /// Whether protection threshold was triggered
    pub triggered: bool,
}

impl ProtectionInfo {
    /// Check if the service is degraded (protection triggered)
    pub fn is_degraded(&self) -> bool {
        self.triggered
    }

    /// Get the number of unhealthy instances
    pub fn unhealthy_instances(&self) -> usize {
        self.total_instances.saturating_sub(self.healthy_instances)
    }
}

/// Cluster statistics information
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClusterStatistics {
    /// Cluster name
    pub cluster_name: String,
    /// Total number of instances
    pub total_instances: usize,
    /// Number of healthy instances
    pub healthy_instances: usize,
    /// Number of unhealthy instances
    pub unhealthy_instances: usize,
    /// Number of disabled instances
    pub disabled_instances: usize,
    /// Healthy ratio (healthy_instances / enabled_instances)
    pub healthy_ratio: f32,
    /// Number of enabled instances
    pub enabled_instances: usize,
}

impl ClusterStatistics {
    /// Calculate cluster statistics from instances
    pub fn from_instances(cluster_name: &str, instances: &[Instance]) -> Self {
        Self::from_instance_refs(cluster_name, &instances.iter().collect::<Vec<_>>())
    }

    /// Calculate cluster statistics from instance references
    pub fn from_instance_refs(cluster_name: &str, instances: &[&Instance]) -> Self {
        let total = instances.len();
        let healthy = instances.iter().filter(|i| i.healthy && i.enabled).count();
        let unhealthy = instances.iter().filter(|i| !i.healthy && i.enabled).count();
        let disabled = instances.iter().filter(|i| !i.enabled).count();
        let enabled = instances.iter().filter(|i| i.enabled).count();

        let healthy_ratio = if enabled > 0 {
            healthy as f32 / enabled as f32
        } else {
            0.0
        };

        Self {
            cluster_name: cluster_name.to_string(),
            total_instances: total,
            healthy_instances: healthy,
            unhealthy_instances: unhealthy,
            disabled_instances: disabled,
            healthy_ratio,
            enabled_instances: enabled,
        }
    }
}

/// Cluster-level configuration
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClusterConfig {
    /// Cluster name
    pub name: String,
    /// Parent service name
    pub service_name: String,
    /// Health checker type (e.g., "TCP", "HTTP", "NONE")
    pub health_check_type: String,
    /// Health check port
    pub check_port: i32,
    /// Default port for instances in this cluster
    pub default_port: i32,
    /// Use instance port for health check
    pub use_instance_port: bool,
    /// Cluster metadata
    pub metadata: HashMap<String, String>,
}

impl Default for ClusterConfig {
    fn default() -> Self {
        Self {
            name: "DEFAULT".to_string(),
            service_name: String::new(),
            health_check_type: "TCP".to_string(),
            check_port: 80,
            default_port: 80,
            use_instance_port: true,
            metadata: HashMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_service_metadata_protect_threshold_wire_value() {
        // Upstream stores this as a Java `float`, but Jackson renders 0.7F as
        // "0.7". serde_json on an f32 would emit 0.699999988079071, which the
        // console renders as a long decimal and breaks exact-value assertions.
        // Keep f64 so the wire value matches upstream.
        let metadata = ServiceMetadata {
            protect_threshold: 0.7,
            ..Default::default()
        };
        let value = serde_json::to_value(&metadata).unwrap();
        assert_eq!(value["protect_threshold"], serde_json::json!(0.7_f64));
        assert_eq!(
            serde_json::to_string(&value["protect_threshold"]).unwrap(),
            "0.7"
        );
    }

    #[test]
    fn test_instance_default() {
        let instance = Instance::default();
        assert!(instance.ip.is_empty());
        assert_eq!(instance.port, 0);
        assert_eq!(instance.weight, 0.0);
        assert!(!instance.healthy);
        assert!(!instance.enabled);
    }

    #[test]
    fn test_instance_new() {
        let instance = Instance::new("192.168.1.1".to_string(), 8080);
        assert_eq!(instance.ip, "192.168.1.1");
        assert_eq!(instance.port, 8080);
        assert_eq!(instance.weight, 1.0);
        assert!(instance.healthy);
        assert!(instance.enabled);
        assert!(instance.ephemeral);
    }

    #[test]
    fn test_instance_key() {
        let instance = Instance {
            ip: "192.168.1.1".to_string(),
            port: 8080,
            ..Default::default()
        };
        let key = instance.key();
        assert!(key.contains("192.168.1.1"));
        assert!(key.contains("8080"));
    }

    #[test]
    fn test_instance_weight_clamping() {
        // Negative values get clamped to DEFAULT_INSTANCE_WEIGHT (1.0)
        assert_eq!(clamp_weight(-1.0), 1.0);
        // Zero is at the boundary (not less than MIN_WEIGHT_VALUE 0.0)
        assert_eq!(clamp_weight(0.0), 0.0);
        // Normal values pass through
        assert_eq!(clamp_weight(0.01), 0.01);
        assert_eq!(clamp_weight(1.0), 1.0);
        assert_eq!(clamp_weight(10000.0), 10000.0);
        // Over max gets clamped
        assert_eq!(clamp_weight(10001.0), 10000.0);
        assert_eq!(clamp_weight(99999.0), 10000.0);
    }

    #[test]
    fn test_instance_heartbeat_intervals() {
        let instance = Instance::new("127.0.0.1".to_string(), 8080);
        assert_eq!(instance.get_heartbeat_interval(), 5000);
        assert_eq!(instance.get_heartbeat_timeout(), 15000);
        assert_eq!(instance.get_ip_delete_timeout(), 30000);
    }

    #[test]
    fn test_instance_custom_heartbeat() {
        let mut instance = Instance::new("127.0.0.1".to_string(), 8080);
        instance.metadata.insert(
            "preserved.heart.beat.interval".to_string(),
            "3000".to_string(),
        );
        assert_eq!(instance.get_heartbeat_interval(), 3000);
    }

    #[test]
    fn test_service_creation() {
        let service = Service {
            name: "test-service".to_string(),
            group_name: "DEFAULT_GROUP".to_string(),
            clusters: "DEFAULT".to_string(),
            ..Default::default()
        };
        assert_eq!(service.name, "test-service");
    }

    #[test]
    fn test_service_healthy_hosts() {
        let mut service = Service::default();
        service.hosts.push(Instance {
            ip: "10.0.0.1".to_string(),
            port: 8080,
            healthy: true,
            enabled: true,
            ..Default::default()
        });
        service.hosts.push(Instance {
            ip: "10.0.0.2".to_string(),
            port: 8080,
            healthy: false,
            enabled: true,
            ..Default::default()
        });
        let healthy = service.healthy_hosts();
        assert_eq!(healthy.len(), 1);
        assert_eq!(healthy[0].ip, "10.0.0.1");
    }

    #[test]
    fn test_generate_instance_id() {
        let id = generate_instance_id("192.168.1.1", 8080, "DEFAULT", "test-service");
        assert!(!id.is_empty());
        assert!(id.contains("192.168.1.1"));
        assert!(id.contains("8080"));
        assert!(id.contains("DEFAULT"));
        assert!(id.contains("test-service"));
    }

    #[test]
    fn test_service_new() {
        let service = Service::new("my-service".to_string(), "DEFAULT_GROUP".to_string());
        assert_eq!(service.name, "my-service");
        assert_eq!(service.group_name, "DEFAULT_GROUP");
        assert_eq!(service.cache_millis, 1000);
    }

    #[test]
    fn test_instance_accepts_null_metadata_from_go_sdk() {
        // nacos-sdk-go v2 serialises deregister/batch instances with an
        // explicit JSON null when no metadata was supplied. Upstream Java
        // accepts that; batata must too (regression guarded by
        // sdk-tests/nacos-go-tests).
        let null_wire = r#"{"ip":"127.0.0.1","port":8848,"metadata":null}"#;
        let instance: Instance =
            serde_json::from_str(null_wire).expect("null metadata must decode");
        assert!(instance.metadata.is_empty());

        let map_wire = r#"{"ip":"127.0.0.1","port":8848,"metadata":{"k":"v"}}"#;
        let instance: Instance = serde_json::from_str(map_wire).expect("map metadata must decode");
        assert_eq!(instance.metadata.get("k").map(String::as_str), Some("v"));
    }

    #[test]
    fn test_instance_id_generator_default() {
        let instance = Instance::new("127.0.0.1".to_string(), 8080);
        assert_eq!(instance.get_instance_id_generator(), "simple");
    }

    #[test]
    fn test_instance_heartbeat_wire_contract() {
        // Upstream 3.3.1 emits four getter-only computed properties on the
        // wire. Verify both the default values and that they are recomputed
        // from metadata on every serialization.
        let instance = Instance::new("127.0.0.1".to_string(), 8080);
        let wire = serde_json::to_value(&instance).unwrap();
        assert_eq!(wire["instanceHeartBeatInterval"], serde_json::json!(5000));
        assert_eq!(wire["instanceHeartBeatTimeOut"], serde_json::json!(15000));
        assert_eq!(wire["ipDeleteTimeout"], serde_json::json!(30000));
        assert_eq!(wire["instanceIdGenerator"], serde_json::json!("simple"));

        // Getter-only: an incoming wire value must NOT become stored state;
        // serialization always recomputes from metadata (upstream has no setters).
        let with_wire_values = r#"{
            "ip": "127.0.0.1", "port": 8080,
            "instanceHeartBeatInterval": 1,
            "instanceHeartBeatTimeOut": 2,
            "ipDeleteTimeout": 3,
            "instanceIdGenerator": "ignored"
        }"#;
        let decoded: Instance = serde_json::from_str(with_wire_values).unwrap();
        let redecoded_wire = serde_json::to_value(&decoded).unwrap();
        assert_eq!(
            redecoded_wire["instanceHeartBeatInterval"],
            serde_json::json!(5000)
        );
        assert_eq!(
            redecoded_wire["instanceHeartBeatTimeOut"],
            serde_json::json!(15000)
        );
        assert_eq!(redecoded_wire["ipDeleteTimeout"], serde_json::json!(30000));
        assert_eq!(
            redecoded_wire["instanceIdGenerator"],
            serde_json::json!("simple")
        );
    }

    #[test]
    fn test_instance_heartbeat_wire_reflects_metadata() {
        // Computed fields must track metadata overrides, not cached input.
        let mut instance = Instance::new("127.0.0.1".to_string(), 8080);
        instance.metadata.insert(
            "preserved.heart.beat.interval".to_string(),
            "3000".to_string(),
        );
        instance.metadata.insert(
            "preserved.heart.beat.timeout".to_string(),
            "9000".to_string(),
        );
        instance.metadata.insert(
            "preserved.ip.delete.timeout".to_string(),
            "21000".to_string(),
        );
        instance.metadata.insert(
            "preserved.instance.id.generator".to_string(),
            "custom".to_string(),
        );
        let wire = serde_json::to_value(&instance).unwrap();
        assert_eq!(wire["instanceHeartBeatInterval"], serde_json::json!(3000));
        assert_eq!(wire["instanceHeartBeatTimeOut"], serde_json::json!(9000));
        assert_eq!(wire["ipDeleteTimeout"], serde_json::json!(21000));
        assert_eq!(wire["instanceIdGenerator"], serde_json::json!("custom"));
    }

    #[test]
    fn test_instance_register_form_to_instance() {
        let form = InstanceRegisterForm {
            namespace_id: "public".to_string(),
            group_name: "DEFAULT_GROUP".to_string(),
            service_name: "test-svc".to_string(),
            ip: "10.0.0.1".to_string(),
            port: 8080,
            weight: 1.5,
            enabled: true,
            healthy: true,
            ephemeral: true,
            cluster_name: "".to_string(),
            metadata: None,
        };
        let instance = form.to_instance();
        assert_eq!(instance.ip, "10.0.0.1");
        assert_eq!(instance.port, 8080);
        assert_eq!(instance.weight, 1.5);
        assert_eq!(instance.cluster_name, "DEFAULT");
    }
}
