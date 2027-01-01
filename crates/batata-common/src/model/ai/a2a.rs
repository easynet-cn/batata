//! A2A (Agent-to-Agent) Models

use std::collections::HashMap;

use serde::{Deserialize, Deserializer, Serialize};

use super::{
    HealthStatus, VersionDetail, default_namespace, default_page, default_page_size,
    default_version,
};

// =============================================================================
// A2A (Agent-to-Agent) Models
// =============================================================================

/// A2A 1.0 scope list wrapper (`StringList` upstream).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StringList {
    /// Ordered scope strings.
    #[serde(default)]
    pub list: Vec<String>,
}

/// A2A 1.0 security requirement (`SecurityRequirement` upstream).
///
/// Canonical wire shape is `{"schemes": {"<scheme>": {"list": [...]}}}`.
/// The legacy flat shape `{"<scheme>": [...]}` is accepted on input and
/// converted, matching upstream's `A2aSecurityUtils.readCard()`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecurityRequirement {
    /// Scheme name to required scopes.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub schemes: HashMap<String, StringList>,
}

impl SecurityRequirement {
    /// Convert a legacy flat requirement to the canonical A2A 1.0 shape.
    pub fn from_legacy(legacy: &HashMap<String, Vec<String>>) -> Self {
        Self {
            schemes: legacy
                .iter()
                .map(|(scheme, list)| (scheme.clone(), StringList { list: list.clone() }))
                .collect(),
        }
    }

    /// Project back to the deprecated flat shape.
    pub fn to_legacy(&self) -> HashMap<String, Vec<String>> {
        self.schemes
            .iter()
            .map(|(scheme, scopes)| (scheme.clone(), scopes.list.clone()))
            .collect()
    }
}

impl<'de> Deserialize<'de> for SecurityRequirement {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Standard {
                schemes: HashMap<String, StringList>,
            },
            Legacy(HashMap<String, Vec<String>>),
        }

        match Wire::deserialize(deserializer)? {
            Wire::Standard { schemes } => Ok(Self { schemes }),
            Wire::Legacy(legacy) => Ok(Self::from_legacy(&legacy)),
        }
    }
}

/// AgentCard - represents an AI agent's capabilities and identity
///
/// Aligned with Nacos AgentCard (extends AgentCardBasicInfo):
/// - AgentCardBasicInfo: protocolVersion, name, description, version, iconUrl, capabilities, skills
/// - AgentCard: url, preferredTransport, additionalInterfaces, provider, documentationUrl,
///   securitySchemes, security, defaultInputModes, defaultOutputModes, supportsAuthenticatedExtendedCard
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(from = "AgentCardWire", into = "AgentCardWire")]
pub struct AgentCard {
    /// Agent name (unique identifier)
    #[serde(default)]
    pub name: String,

    /// Agent display name
    #[serde(default)]
    pub display_name: String,

    /// Agent description
    #[serde(default)]
    pub description: String,

    /// Agent version
    #[serde(default = "default_version")]
    pub version: String,

    /// Agent URL (Nacos uses `url`, not `endpoint`)
    #[serde(default)]
    pub url: String,

    /// Agent protocol version
    #[serde(default = "default_protocol_version")]
    pub protocol_version: String,

    /// Agent capabilities
    #[serde(default)]
    pub capabilities: AgentCapabilities,

    /// Agent skills
    #[serde(default)]
    pub skills: Vec<AgentSkill>,

    /// Supported default input modes
    #[serde(default)]
    pub default_input_modes: Vec<String>,

    /// Supported default output modes
    #[serde(default)]
    pub default_output_modes: Vec<String>,

    /// Preferred transport type
    #[serde(default)]
    pub preferred_transport: Option<String>,

    /// Provider information
    #[serde(default)]
    pub provider: Option<AgentProvider>,

    /// Documentation URL
    #[serde(default)]
    pub documentation_url: Option<String>,

    /// Icon URL
    #[serde(default)]
    pub icon_url: Option<String>,

    /// Whether supports authenticated extended card
    #[serde(default)]
    pub supports_authenticated_extended_card: Option<bool>,

    /// Agent metadata (batata extension)
    #[serde(default)]
    pub metadata: HashMap<String, String>,

    /// Tags for categorization (batata extension)
    #[serde(default)]
    pub tags: Vec<String>,

    /// Extra endpoints the agent can be reached on, beyond `url`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_interfaces: Vec<AgentInterface>,

    /// Transports the agent declares support for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_interfaces: Vec<AgentInterface>,

    /// Security schemes by name. Upstream's `SecurityScheme` is a free-form map,
    /// so the contents are not modelled here.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub security_schemes: HashMap<String, serde_json::Value>,

    /// Deprecated security requirements (A2A 0.2 flat shape).
    ///
    /// Upstream keeps this field in sync with `security_requirements` via
    /// `A2aSecurityUtils.normalize()`; batata does the same at serde boundaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security: Option<Vec<HashMap<String, Vec<String>>>>,

    /// Canonical A2A 1.0 security requirements (`SecurityRequirement` shape).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_requirements: Option<Vec<SecurityRequirement>>,

    /// Signatures over the card contents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signatures: Vec<HashMap<String, serde_json::Value>>,
}

impl AgentCard {
    /// Keep the deprecated flat field and the canonical A2A 1.0 field in sync,
    /// preferring a present `security_requirements` (including an empty list),
    /// exactly like upstream `A2aSecurityUtils.normalize()`.
    pub fn normalize_security(&mut self) {
        match &self.security_requirements {
            Some(requirements) => {
                self.security = Some(
                    requirements
                        .iter()
                        .map(SecurityRequirement::to_legacy)
                        .collect(),
                );
            }
            None => {
                if let Some(legacy) = &self.security {
                    self.security_requirements = Some(
                        legacy
                            .iter()
                            .map(SecurityRequirement::from_legacy)
                            .collect(),
                    );
                }
            }
        }
    }
}

/// Serde boundary for [`AgentCard`]. Normalisation happens here so every HTTP
/// and gRPC call site sees the same upstream-compatible wire shape.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentCardWire {
    #[serde(default)]
    name: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_version")]
    version: String,
    #[serde(default)]
    url: String,
    #[serde(default = "default_protocol_version")]
    protocol_version: String,
    #[serde(default)]
    capabilities: AgentCapabilities,
    #[serde(default)]
    skills: Vec<AgentSkill>,
    #[serde(default)]
    default_input_modes: Vec<String>,
    #[serde(default)]
    default_output_modes: Vec<String>,
    #[serde(default)]
    preferred_transport: Option<String>,
    #[serde(default)]
    provider: Option<AgentProvider>,
    #[serde(default)]
    documentation_url: Option<String>,
    #[serde(default)]
    icon_url: Option<String>,
    #[serde(default)]
    supports_authenticated_extended_card: Option<bool>,
    #[serde(default)]
    metadata: HashMap<String, String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    additional_interfaces: Vec<AgentInterface>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    supported_interfaces: Vec<AgentInterface>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    security_schemes: HashMap<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    security: Option<Vec<HashMap<String, Vec<String>>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    security_requirements: Option<Vec<SecurityRequirement>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    signatures: Vec<HashMap<String, serde_json::Value>>,
}

impl From<AgentCardWire> for AgentCard {
    fn from(wire: AgentCardWire) -> Self {
        let mut card = Self {
            name: wire.name,
            display_name: wire.display_name,
            description: wire.description,
            version: wire.version,
            url: wire.url,
            protocol_version: wire.protocol_version,
            capabilities: wire.capabilities,
            skills: wire.skills,
            default_input_modes: wire.default_input_modes,
            default_output_modes: wire.default_output_modes,
            preferred_transport: wire.preferred_transport,
            provider: wire.provider,
            documentation_url: wire.documentation_url,
            icon_url: wire.icon_url,
            supports_authenticated_extended_card: wire.supports_authenticated_extended_card,
            metadata: wire.metadata,
            tags: wire.tags,
            additional_interfaces: wire.additional_interfaces,
            supported_interfaces: wire.supported_interfaces,
            security_schemes: wire.security_schemes,
            security: wire.security,
            security_requirements: wire.security_requirements,
            signatures: wire.signatures,
        };
        card.normalize_security();
        card
    }
}

impl From<AgentCard> for AgentCardWire {
    fn from(card: AgentCard) -> Self {
        let mut card = card;
        card.normalize_security();
        Self {
            name: card.name,
            display_name: card.display_name,
            description: card.description,
            version: card.version,
            url: card.url,
            protocol_version: card.protocol_version,
            capabilities: card.capabilities,
            skills: card.skills,
            default_input_modes: card.default_input_modes,
            default_output_modes: card.default_output_modes,
            preferred_transport: card.preferred_transport,
            provider: card.provider,
            documentation_url: card.documentation_url,
            icon_url: card.icon_url,
            supports_authenticated_extended_card: card.supports_authenticated_extended_card,
            metadata: card.metadata,
            tags: card.tags,
            additional_interfaces: card.additional_interfaces,
            supported_interfaces: card.supported_interfaces,
            security_schemes: card.security_schemes,
            security: card.security,
            security_requirements: card.security_requirements,
            signatures: card.signatures,
        }
    }
}

/// What `GET /runtime-endpoints` answers: the live endpoints of one agent
/// version, plus the Naming service they are published under.
///
/// Upstream nests endpoints inside `callInterface.endpointSets`, grouping them
/// by source. Batata publishes every endpoint as one Naming instance, so the
/// grouping carries no information here and the endpoints are returned flat.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleRuntimeEndpointView {
    /// The live endpoint snapshot.
    pub runtime_endpoint_snapshot: RuntimeEndpointSnapshot,
    /// Where the snapshot was read from.
    pub naming_service_ref: NamingServiceRef,
}

/// The live endpoints of one agent version.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeEndpointSnapshot {
    /// Namespace the agent lives in.
    pub namespace_id: String,
    /// Agent name.
    pub agent_name: String,
    /// Agent version.
    pub version: String,
    /// How the agent is called (runtime/flat view; the deferred
    /// `GET /runtime-endpoints` feature publishes every endpoint as one Naming
    /// instance, so the definition-time `endpointSets` grouping is flattened).
    pub call_interface: RuntimeCallInterface,
}

/// The protocol and endpoints of one call interface, as observed at runtime.
///
/// This is the flat, Naming-backed view that batata's `GET /runtime-endpoints`
/// returns. The GA *definition*-time call interface (`AgentCallInterface`) has a
/// richer shape (`protocolVersion`, `descriptorMediaType`, `nativeDescriptor`,
/// `endpointSets`); see the ARD model section below.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeCallInterface {
    /// Requested protocol, e.g. `JSONRPC`.
    pub protocol: String,
    /// Endpoints currently registered.
    #[serde(default)]
    pub endpoints: Vec<RuntimeEndpoint>,
}

/// One reachable agent endpoint.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeEndpoint {
    /// Address.
    pub address: String,
    /// Port.
    pub port: u16,
    /// Whether the endpoint is healthy.
    pub healthy: bool,
}

/// The Naming service an agent's endpoints are published under.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NamingServiceRef {
    /// Namespace.
    pub namespace_id: String,
    /// Group, e.g. `agent-endpoints`.
    pub group_name: String,
    /// Service name.
    pub service_name: String,
}

/// One way of reaching an agent (aligned with Nacos AgentInterface).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInterface {
    /// Endpoint URL
    #[serde(default)]
    pub url: String,
    /// Transport, e.g. `JSONRPC` or `HTTP`
    #[serde(default)]
    pub transport: String,
    /// Protocol binding layered on the transport
    #[serde(default)]
    pub protocol_binding: Option<String>,
    /// Protocol version spoken on this interface
    #[serde(default)]
    pub protocol_version: Option<String>,
    /// Tenant the interface belongs to
    #[serde(default)]
    pub tenant: Option<String>,
}

/// Agent provider information (aligned with Nacos AgentProvider)
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProvider {
    /// Organization name
    #[serde(default)]
    pub organization: String,
    /// URL
    #[serde(default)]
    pub url: String,
}

fn default_protocol_version() -> String {
    "1.0".to_string()
}

/// Agent capabilities
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilities {
    /// Whether agent supports streaming
    #[serde(default)]
    pub streaming: bool,

    /// Whether agent supports multi-turn conversations
    #[serde(default)]
    pub multi_turn: bool,

    /// Whether agent supports tool use
    #[serde(default)]
    pub tool_use: bool,

    /// Whether agent supports file attachments
    #[serde(default)]
    pub file_attachments: bool,

    /// Whether agent supports images
    #[serde(default)]
    pub images: bool,

    /// Whether agent supports audio
    #[serde(default)]
    pub audio: bool,

    /// Whether agent supports video
    #[serde(default)]
    pub video: bool,

    /// Maximum context length
    #[serde(default)]
    pub max_context_length: Option<u64>,

    /// Maximum output tokens
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
}

/// Agent skill
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSkill {
    /// Stable skill identifier (upstream `id`).
    #[serde(default)]
    pub id: String,

    /// Skill name
    pub name: String,

    /// Skill description
    #[serde(default)]
    pub description: String,

    /// Upstream skill tags.
    #[serde(default)]
    pub tags: Vec<String>,

    /// Skill proficiency level (0-100; batata extension)
    #[serde(default)]
    pub proficiency: u8,

    /// Example inputs
    #[serde(default)]
    pub examples: Vec<String>,

    /// Accepted input modes (upstream `inputModes`).
    #[serde(default)]
    pub input_modes: Vec<String>,

    /// Produced output modes (upstream `outputModes`).
    #[serde(default)]
    pub output_modes: Vec<String>,

    /// A2A 1.0 per-skill security requirements.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_requirements: Option<Vec<SecurityRequirement>>,
}

// =============================================================================
// GA ARD (Agent Resource Definition) models — Nacos 3.3.0 GA
//
// These mirror `com.alibaba.nacos.api.ai.model.agent.*` (release `b64bc9118`).
// They are the *definition*-time shape that GA's `AgentAdminController` stores
// and serves, distinct from the A2A `AgentCard` batata registers at runtime.
// `AgentVersionDetail.callInterfaces` is the field GA's first-draft validator
// (`requireInitialDraftContent`) requires to be non-null.
// =============================================================================

/// Where an endpoint set came from: declared in the definition or observed at runtime.
///
/// Serialized exactly like the GA Java enum (`RUNTIME` / `DECLARED`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum EndpointSource {
    /// Endpoints declared in the agent definition.
    #[default]
    Declared,
    /// Endpoints discovered from the runtime registry.
    Runtime,
}

/// One runtime implementation version and the version range it can serve.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeVersionBinding {
    /// Runtime implementation version.
    #[serde(default)]
    pub runtime_version: String,
    /// Agent version range the binding can serve.
    #[serde(default)]
    pub version_range: String,
}

/// One endpoint value, shared by declared and runtime agent views.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Endpoint {
    /// Endpoint URI.
    #[serde(default)]
    pub uri: String,
    /// Transport, e.g. `HTTP` or `GRPC`.
    #[serde(default)]
    pub transport: String,
    /// Priority; lower values win. GA defaults to zero.
    #[serde(default)]
    pub priority: i32,
    /// Weight among same-priority endpoints. GA defaults to one.
    #[serde(default = "default_endpoint_weight")]
    pub weight: f64,
    /// Arbitrary endpoint metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<HashMap<String, String>>,
    /// Registration health; GA defaults to true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub healthy: Option<bool>,
    /// Optional registration bindings (runtime reads may aggregate several).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bindings: Option<Vec<RuntimeVersionBinding>>,
    /// Registration enablement; GA defaults to true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

fn default_endpoint_weight() -> f64 {
    1.0
}

/// Snapshot of endpoints from one declared or runtime source.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EndpointSet {
    /// Source of the endpoints.
    #[serde(default)]
    pub source: EndpointSource,
    /// Source revision marker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_revision: Option<String>,
    /// Nacos observation time (runtime queries only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_updated_time: Option<i64>,
    /// Endpoints in this set.
    #[serde(default)]
    pub endpoints: Vec<Endpoint>,
}

/// Public provider information for an Agent (GA `AgentProvider`).
///
/// GA uses `name` + `url`; the A2A `AgentCard.provider` uses `organization` +
/// `url` and is modelled separately by [`AgentProvider`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProviderInfo {
    /// Provider name.
    #[serde(default)]
    pub name: String,
    /// Provider URL.
    #[serde(default)]
    pub url: String,
}

/// The definition-time call interface of an agent version (GA `AgentCallInterface`).
///
/// Unlike [`RuntimeCallInterface`], this carries the declared protocol
/// descriptor and the `endpointSets` grouping rather than a flat endpoint list.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCallInterface {
    /// Requested protocol, e.g. `JSONRPC`.
    #[serde(default)]
    pub protocol: String,
    /// Protocol version spoken on this interface.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
    /// Media type of `nativeDescriptor`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub descriptor_media_type: Option<String>,
    /// Protocol-native descriptor blob (free-form).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_descriptor: Option<serde_json::Value>,
    /// Definition source preference; absent from discovery and runtime views.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_source_order: Option<Vec<EndpointSource>>,
    /// Declared endpoint sets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_sets: Option<Vec<EndpointSet>>,
}

/// GA `GET /v3/admin/ai/agents/runtime-endpoints` response `data`.
///
/// Nacos 3.3.0 GA (`b64bc9118`, `AgentAdminController.java:181-193` /
/// `RuntimeEndpointSnapshot.java:26-69`) returns the snapshot **flat** under
/// `Result.data`; the `ConsoleRuntimeEndpointView` wrapper belongs to the
/// console endpoint, not to admin. GA answers exactly one `RUNTIME`
/// `EndpointSet` with a node-local observation time, and an agent with no
/// registered instances is a successful snapshot with an empty endpoint list.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GaRuntimeEndpointSnapshot {
    /// Namespace the snapshot was read from.
    #[serde(default)]
    pub namespace_id: String,
    /// Agent name, echoed from the request.
    #[serde(default)]
    pub agent_name: String,
    /// Requested version; absent when the caller did not filter by version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// One protocol's call interface containing a single RUNTIME endpoint set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_interface: Option<AgentCallInterface>,
}

impl GaRuntimeEndpointSnapshot {
    /// Build a GA-shaped snapshot from live runtime endpoints.
    pub fn with_endpoints(
        namespace_id: &str,
        agent_name: &str,
        protocol: &str,
        version: Option<&str>,
        endpoints: Vec<Endpoint>,
    ) -> Self {
        Self {
            namespace_id: namespace_id.to_string(),
            agent_name: agent_name.to_string(),
            version: version.map(str::to_string),
            call_interface: Some(AgentCallInterface {
                protocol: protocol.to_string(),
                endpoint_sets: Some(vec![EndpointSet {
                    source: EndpointSource::Runtime,
                    last_updated_time: Some(current_epoch_millis()),
                    endpoints,
                    ..Default::default()
                }]),
                ..Default::default()
            }),
        }
    }

    /// Empty snapshot used when an agent has no live endpoints (or no live
    /// backend is wired). GA never answers 404/400 for a missing definition.
    pub fn empty(
        namespace_id: &str,
        agent_name: &str,
        protocol: &str,
        version: Option<&str>,
    ) -> Self {
        Self::with_endpoints(namespace_id, agent_name, protocol, version, Vec::new())
    }
}

/// Node-local observation time, matching GA `ServiceInfo.lastRefTime`.
fn current_epoch_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// One agent version as returned by `GET /versions` (GA `AgentVersionSummary`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentVersionSummary {
    /// Version string.
    #[serde(default)]
    pub version: String,
    /// Custom labels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
    /// Declared protocols.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocols: Option<Vec<String>>,
    /// Lifecycle status.
    #[serde(default)]
    pub status: String,
    /// Publish pipeline info (opaque).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish_pipeline_info: Option<String>,
    /// Author username.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Change description for this version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_description: Option<String>,
    /// Content digest of the definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_digest: Option<String>,
    /// Creation time (epoch millis).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_time: Option<i64>,
    /// Last update time (epoch millis).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_time: Option<i64>,
}

/// GA `com.alibaba.nacos.api.ai.model.a2a.AgentVersionDetail` wire shape.
///
/// The legacy A2A endpoints `/v3/{admin,console}/ai/a2a/version/list` answer
/// with `Result<List<AgentVersionDetail>>` — a JSON **array**. The 3.3.0 ARD
/// endpoints `/v3/{admin,console}/ai/agents/versions` instead answer with
/// `Result<Page<AgentVersionSummary>>`; those must keep the paged shape.
/// Batch 12 made both families share `A2aAgentService::list_versions` (Page),
/// which broke the Java `listAllVersionOfAgent` decoder.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct A2aAgentVersionDetail {
    /// Version string.
    #[serde(default)]
    pub version: String,
    /// Creation timestamp, in the GA String shape.
    #[serde(default)]
    pub created_at: String,
    /// Last update timestamp, in the GA String shape.
    #[serde(default)]
    pub updated_at: String,
    /// `isLatest` spelling consumed by the Rust maintainer client.
    #[serde(default)]
    pub is_latest: bool,
    /// `latest` spelling produced by GA's Jackson `isLatest()` getter.
    #[serde(default)]
    pub latest: bool,
}

/// Format epoch milliseconds as an RFC3339 UTC string (upstream
/// `ServerVersionDetail.releaseDate` wire format).
pub fn millis_to_rfc3339(millis: i64) -> String {
    use time::format_description::well_known::Rfc3339;
    time::OffsetDateTime::from_unix_timestamp(millis.div_euclid(1000))
        .ok()
        .and_then(|dt| dt.format(&Rfc3339).ok())
        .unwrap_or_default()
}

impl A2aAgentVersionDetail {
    /// Project the paged ARD summaries onto the legacy GA array shape.
    ///
    /// `list_versions` is already sorted newest-first, so the first `online`
    /// row is the latest published version (GA `latestVersion(agent)`).
    pub fn from_page(page: &crate::model::Page<AgentVersionSummary>) -> Vec<Self> {
        let latest = page
            .page_items
            .iter()
            .find(|item| item.status.eq_ignore_ascii_case("online"))
            .map(|item| item.version.as_str());
        page.page_items
            .iter()
            .map(|item| {
                let is_latest = latest == Some(item.version.as_str());
                Self {
                    version: item.version.clone(),
                    created_at: item.create_time.map(millis_to_rfc3339).unwrap_or_default(),
                    updated_at: item.update_time.map(millis_to_rfc3339).unwrap_or_default(),
                    is_latest,
                    latest: is_latest,
                }
            })
            .collect()
    }

    /// Project a registry entry when the config-backed service is absent.
    pub fn from_registered_agent(agent: &RegisteredAgent) -> Self {
        Self {
            version: agent.card.version.clone(),
            created_at: millis_to_rfc3339(agent.registered_at),
            updated_at: millis_to_rfc3339(agent.updated_at),
            is_latest: false,
            latest: false,
        }
    }
}

/// Version lifecycle, label mapping and online summaries for an agent
/// (GA `AgentVersionInfo`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentVersionInfo {
    /// Version currently being edited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editing_version: Option<String>,
    /// Version currently under review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewing_version: Option<String>,
    /// Online version summaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online_versions: Option<Vec<AgentVersionSummary>>,
    /// Label map (e.g. `latest`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<HashMap<String, String>>,
}

/// Agent metadata shared by management and discovery catalog views
/// (GA `AgentSummary`, extends `AbstractAgentMetadata`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSummary {
    /// Agent name.
    #[serde(default)]
    pub agent_name: String,
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Icon URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    /// Provider information.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<AgentProviderInfo>,
    /// Tags.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    /// Opaque extension map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<HashMap<String, serde_json::Value>>,
    /// Namespace ID.
    #[serde(default)]
    pub namespace_id: String,
    /// Agent-level lifecycle status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Owner username.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Visibility scope (`PUBLIC` / `PRIVATE`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Version lifecycle facts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_info: Option<AgentVersionInfo>,
    /// Extension optimistic-lock version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta_version: Option<i64>,
    /// Creation time (epoch millis).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_time: Option<i64>,
    /// Last update time (epoch millis).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_time: Option<i64>,
}

// Note: Nacos A2A uses string-typed mode arrays (defaultInputModes, defaultOutputModes)
// and SecurityScheme maps instead of typed enums. Batata uses the same JSON schema.

/// Registered Agent
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredAgent {
    /// Agent ID (auto-generated)
    pub id: String,

    /// Agent card
    #[serde(flatten)]
    pub card: AgentCard,

    /// Namespace
    pub namespace: String,

    /// Health status
    pub health_status: HealthStatus,

    /// Registration timestamp (milliseconds)
    pub registered_at: i64,

    /// Last health check timestamp (milliseconds)
    pub last_health_check: Option<i64>,

    /// Last updated timestamp (milliseconds)
    pub updated_at: i64,
}

/// Agent registration request
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRegistrationRequest {
    /// Agent card
    pub card: AgentCard,

    /// Namespace
    #[serde(default = "default_namespace")]
    pub namespace: String,
}

/// Agent query parameters
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentQuery {
    /// Filter by namespace
    pub namespace: Option<String>,

    /// Filter by name pattern
    pub name_pattern: Option<String>,

    /// Filter by skill
    pub skill: Option<String>,

    /// Filter by tags
    pub tags: Option<Vec<String>>,

    /// Filter by capability (streaming)
    pub streaming: Option<bool>,

    /// Filter by capability (tool_use)
    pub tool_use: Option<bool>,

    /// Filter by health status
    pub health_status: Option<HealthStatus>,

    /// Page number
    #[serde(default = "default_page")]
    pub page: u32,

    /// Page size
    #[serde(default = "default_page_size")]
    pub page_size: u32,
}

impl Default for AgentQuery {
    fn default() -> Self {
        Self {
            namespace: None,
            name_pattern: None,
            skill: None,
            tags: None,
            streaming: None,
            tool_use: None,
            health_status: None,
            page: default_page(),
            page_size: default_page_size(),
        }
    }
}

/// Agent list response
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentListResponse {
    /// List of agents
    pub agents: Vec<RegisteredAgent>,

    /// Total count
    pub total: u64,

    /// Page number
    pub page: u32,

    /// Page size
    pub page_size: u32,
}

/// Batch agent registration request
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchAgentRegistrationRequest {
    /// List of agents to register
    pub agents: Vec<AgentRegistrationRequest>,

    /// Whether to overwrite existing agents
    #[serde(default)]
    pub overwrite: bool,
}

/// Batch registration response
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchRegistrationResponse {
    /// Number of successfully registered
    pub success_count: u32,

    /// Number of failed registrations
    pub failed_count: u32,

    /// Errors for failed registrations
    pub errors: Vec<RegistrationError>,
}

/// Registration error
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistrationError {
    /// Agent/Server name
    pub name: String,

    /// Error message
    pub error: String,
}

/// Nacos-compatible Agent detail query params
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDetailQuery {
    /// Namespace ID
    pub namespace_id: Option<String>,
    /// Agent name
    pub agent_name: Option<String>,
    /// Version
    pub version: Option<String>,
}

/// Nacos-compatible Agent list query params
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentListQuery {
    /// Namespace ID
    pub namespace_id: Option<String>,
    /// Agent name
    pub agent_name: Option<String>,
    /// Search type: "accurate" or "blur"
    pub search: Option<String>,
    /// Page number (1-indexed)
    pub page_no: Option<u32>,
    /// Page size
    pub page_size: Option<u32>,
}

/// Nacos-compatible Agent delete query params
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDeleteQuery {
    /// Namespace ID
    pub namespace_id: Option<String>,
    /// Agent name
    pub agent_name: Option<String>,
    /// Version
    pub version: Option<String>,
}

/// Agent version list query params
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentVersionListQuery {
    /// Namespace ID
    pub namespace_id: Option<String>,
    /// Agent name
    pub agent_name: Option<String>,
}

// =============================================================================
// Config-Backed Storage Models (Nacos 3.x aligned) - A2A
// =============================================================================

/// A2A agent version index (stored in config group `agent`)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCardVersionInfo {
    /// Agent ID
    pub id: String,

    /// Agent name
    pub name: String,

    /// Latest published version string
    #[serde(default)]
    pub latest_published_version: String,

    /// Registration type (e.g., "manual", "sdk")
    #[serde(default = "default_registration_type")]
    pub registration_type: String,

    /// All known version details
    #[serde(default)]
    pub version_details: Vec<VersionDetail>,
}

/// Upstream `GET /v3/console/ai/a2a/list` response item.
///
/// Mirrors Nacos 3.3.1 `com.alibaba.nacos.api.ai.model.a2a.AgentCardVersionInfo`
/// (extends `AgentCardBasicInfo`): flat card fields plus `latestPublishedVersion`,
/// `versionDetails` and `registrationType`. Distinct from the config-backed
/// Upstream `io.a2a.spec.AgentCapabilities` console wire shape (all nullable).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleA2aCapabilities {
    /// Extended agent card flag.
    pub extended_agent_card: Option<serde_json::Value>,
    /// Declared capability extensions.
    pub extensions: Option<serde_json::Value>,
    /// Push notification capability.
    pub push_notifications: Option<serde_json::Value>,
    /// State transition history capability.
    pub state_transition_history: Option<serde_json::Value>,
    /// Streaming capability.
    pub streaming: Option<bool>,
}

/// Upstream GA `AgentVersionDetail` console wire shape.
///
/// Unlike `A2aAgentVersionDetail` (which carries the extra `isLatest` spelling
/// consumed by the Rust maintainer client on admin endpoints), the console
/// endpoint answers with `createdAt`, `updatedAt`, `latest`, and `version` only.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleA2aAgentVersionDetail {
    /// Version string.
    pub version: String,
    /// Creation timestamp in RFC3339 UTC.
    #[serde(default)]
    pub created_at: String,
    /// Last update timestamp in RFC3339 UTC.
    #[serde(default)]
    pub updated_at: String,
    /// Whether this is the latest online version.
    pub latest: bool,
}

impl From<&A2aAgentVersionDetail> for ConsoleA2aAgentVersionDetail {
    fn from(value: &A2aAgentVersionDetail) -> Self {
        Self {
            version: value.version.clone(),
            created_at: value.created_at.clone(),
            updated_at: value.updated_at.clone(),
            latest: value.latest,
        }
    }
}

/// `AgentCardVersionInfo` index above so the console wire shape stays exact.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleAgentCardVersionInfo {
    /// Deprecated A2A 0.x protocol version carried by the card.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub protocol_version: String,
    /// Agent card name (upstream `name`, NOT `agentName`).
    #[serde(default)]
    pub name: String,
    /// Agent card description.
    #[serde(default)]
    pub description: String,
    /// Current card version.
    #[serde(default)]
    pub version: String,
    /// Optional icon URL (upstream Java DTO emits `null` when unset).
    #[serde(default)]
    pub icon_url: Option<String>,
    /// Declared A2A agent capabilities (upstream console shape).
    #[serde(default)]
    pub capabilities: ConsoleA2aCapabilities,
    /// Declared agent skills.
    #[serde(default)]
    pub skills: Vec<AgentSkill>,
    /// Latest published A2A version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_published_version: Option<String>,
    /// Online version rows with upstream `createdAt` / `updatedAt` / `latest`.
    #[serde(default)]
    pub version_details: Vec<ConsoleA2aAgentVersionDetail>,
    /// Upstream `URL` or `SERVICE`.
    #[serde(default = "default_a2a_registration_type")]
    pub registration_type: String,
}

fn default_a2a_registration_type() -> String {
    "URL".to_string()
}

impl ConsoleAgentCardVersionInfo {
    /// Project a GA `AgentSummary` onto upstream's flat `AgentCardVersionInfo`
    /// when no richer per-version card detail is available.
    pub fn from_agent_summary(summary: &AgentSummary) -> Self {
        let online = summary
            .version_info
            .as_ref()
            .and_then(|vi| vi.online_versions.as_deref())
            .unwrap_or(&[]);
        let latest = online
            .iter()
            .find(|v| {
                v.labels
                    .as_deref()
                    .is_some_and(|labels| labels.iter().any(|label| label == "latest"))
            })
            .or_else(|| online.first());
        let version_details = A2aAgentVersionDetail::from_page(&crate::model::Page::new(
            online.len() as u64,
            1,
            online.len().max(1) as u64,
            online.to_vec(),
        ))
        .iter()
        .map(ConsoleA2aAgentVersionDetail::from)
        .collect();
        Self {
            name: summary.agent_name.clone(),
            description: summary.description.clone().unwrap_or_default(),
            version: latest.map(|v| v.version.clone()).unwrap_or_default(),
            icon_url: summary.icon_url.clone(),
            latest_published_version: latest.map(|v| v.version.clone()),
            version_details,
            registration_type: default_a2a_registration_type(),
            ..Default::default()
        }
    }
}

/// One agent version as returned by the version lifecycle endpoints.
///
/// Mirrors `McpServerVersionDetail` for MCP: the lifecycle endpoints answer
/// with the version they just moved, so callers can assert the transition.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentVersionDetail {
    /// Namespace ID.
    #[serde(default)]
    pub namespace_id: String,

    /// Agent name.
    #[serde(default)]
    pub name: String,

    /// Version string.
    #[serde(default)]
    pub version: String,

    /// Lifecycle status (draft / reviewing / reviewed / online / offline).
    #[serde(default)]
    pub status: String,

    /// Optional description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Definition-time call interfaces (GA `AgentVersionDetail.callInterfaces`).
    ///
    /// GA's first-draft validator (`requireInitialDraftContent`) requires this
    /// to be non-null. Batata stores whatever was supplied; an empty list is
    /// distinct from `None` (absent on the wire).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_interfaces: Option<Vec<AgentCallInterface>>,

    /// Custom labels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,

    /// Declared protocols.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocols: Option<Vec<String>>,

    /// Author username.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,

    /// Change description for this version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_description: Option<String>,

    /// Content digest of the definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_digest: Option<String>,

    /// Creation time (epoch millis).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_time: Option<i64>,

    /// Last update time (epoch millis).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_time: Option<i64>,
}

fn default_registration_type() -> String {
    "manual".to_string()
}

/// A2A agent per-version detail (stored in config group `agent-version`)
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCardDetailInfo {
    /// Agent ID
    pub id: String,

    /// Agent name
    pub name: String,

    /// Version string
    #[serde(default)]
    pub version: String,

    /// Registration type
    #[serde(default = "default_registration_type")]
    pub registration_type: String,

    /// Description
    #[serde(default)]
    pub description: String,

    /// Agent endpoint URL
    #[serde(default)]
    pub url: String,

    /// Agent capabilities
    #[serde(default)]
    pub capabilities: AgentCapabilities,

    /// Agent skills
    #[serde(default)]
    pub skills: Vec<AgentSkill>,

    /// Provider information
    #[serde(default)]
    pub provider: String,

    /// Full agent card data (Batata extension)
    #[serde(default)]
    pub agent_card: Option<AgentCard>,

    /// Definition-time call interfaces (GA `AgentVersionDetail.callInterfaces`).
    ///
    /// Stored verbatim from the admin write form so the definition survives a
    /// `GET /version` round-trip. Added after initial release; old rows without
    /// this key deserialize as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_interfaces: Option<Vec<AgentCallInterface>>,
}

/// Agent Registry statistics
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRegistryStats {
    /// The `total_agents` field.
    pub total_agents: u32,
    /// The `healthy_agents` field.
    pub healthy_agents: u32,
    /// The `unhealthy_agents` field.
    pub unhealthy_agents: u32,
    /// The `by_namespace` field.
    pub by_namespace: HashMap<String, u32>,
    /// The `by_skill` field.
    pub by_skill: HashMap<String, u32>,
}

#[cfg(test)]
mod runtime_snapshot_tests {
    use super::*;

    #[test]
    fn empty_snapshot_is_flat_and_carries_a_runtime_set() {
        let snapshot = GaRuntimeEndpointSnapshot::empty("public", "demo", "a2a", None);
        let json = serde_json::to_value(&snapshot).unwrap();

        assert_eq!(json["namespaceId"], "public");
        assert_eq!(json["agentName"], "demo");
        assert!(json.get("version").is_none(), "absent version is omitted");
        assert!(
            json.get("runtimeEndpointSnapshot").is_none(),
            "admin data must not be the console wrapper"
        );
        assert!(json.get("namingServiceRef").is_none());
        assert_eq!(json["callInterface"]["protocol"], "a2a");
        let sets = json["callInterface"]["endpointSets"]
            .as_array()
            .expect("one endpoint set");
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0]["source"], "RUNTIME");
        assert!(sets[0]["lastUpdatedTime"].as_i64().unwrap() > 0);
        assert_eq!(sets[0]["endpoints"].as_array().unwrap().len(), 0);
        assert!(sets[0].get("sourceRevision").is_none());
    }

    #[test]
    fn snapshot_keeps_requested_version_and_ga_endpoint_fields() {
        let endpoint = Endpoint {
            uri: "http://127.0.0.1:8080/a2a".to_string(),
            transport: "HTTP+JSON".to_string(),
            weight: 1.0,
            healthy: Some(true),
            enabled: Some(true),
            bindings: Some(vec![RuntimeVersionBinding {
                runtime_version: "1.0.0".to_string(),
                version_range: "[1.0.0,2.0.0)".to_string(),
            }]),
            ..Default::default()
        };
        let snapshot = GaRuntimeEndpointSnapshot::with_endpoints(
            "ns-1",
            "demo",
            "a2a",
            Some("1.0.0"),
            vec![endpoint],
        );
        let json = serde_json::to_value(&snapshot).unwrap();

        assert_eq!(json["version"], "1.0.0");
        let ep = &json["callInterface"]["endpointSets"][0]["endpoints"][0];
        assert_eq!(ep["uri"], "http://127.0.0.1:8080/a2a");
        assert_eq!(ep["transport"], "HTTP+JSON");
        assert_eq!(ep["weight"], 1.0);
        assert_eq!(ep["priority"], 0);
        assert_eq!(ep["healthy"], true);
        assert_eq!(ep["enabled"], true);
        assert_eq!(ep["bindings"][0]["runtimeVersion"], "1.0.0");
        assert!(
            ep.get("state").is_none(),
            "GA dropped the draft 'state' field"
        );
    }

    #[test]
    fn ga_snapshot_round_trips_through_serde() {
        let snapshot = GaRuntimeEndpointSnapshot::empty("public", "demo", "a2a", Some("2.0.0"));
        let json = serde_json::to_string(&snapshot).unwrap();
        let decoded: GaRuntimeEndpointSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, snapshot);
    }
}

#[cfg(test)]
mod a2a_version_detail_tests {
    use super::{
        A2aAgentVersionDetail, AgentCard, AgentVersionSummary, ConsoleAgentCardVersionInfo,
        RegisteredAgent,
    };
    use crate::model::Page;
    use crate::model::ai::AgentSummary;
    use crate::model::ai::HealthStatus;
    use crate::model::ai::a2a::ConsoleA2aAgentVersionDetail;

    fn summary(version: &str, status: &str) -> AgentVersionSummary {
        AgentVersionSummary {
            version: version.to_string(),
            status: status.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn from_page_projects_a_ga_array_with_the_latest_online_version() {
        let page = Page::new(
            3,
            1,
            3,
            vec![
                summary("2.0.0", "draft"),
                summary("1.5.0", "online"),
                summary("1.0.0", "online"),
            ],
        );
        let details = A2aAgentVersionDetail::from_page(&page);
        assert_eq!(details.len(), 3, "one array entry per version");
        assert_eq!(details[0].version, "2.0.0");
        assert!(
            !details[0].is_latest,
            "a draft is never the published latest"
        );
        assert!(details[1].is_latest, "newest online row is latest");
        assert!(details[1].latest, "GA Jackson spelling must agree");
        assert!(!details[2].is_latest, "only one row is latest");
        assert!(!details[2].latest);
    }

    #[test]
    fn from_page_uses_ga_camel_case_fields_and_no_page_wrapper() {
        let mut row = summary("1.0.0", "online");
        row.create_time = Some(123);
        row.update_time = Some(456);
        let page = Page::new(1, 1, 1, vec![row]);
        let details = A2aAgentVersionDetail::from_page(&page);
        let json = serde_json::to_value(&details).unwrap();
        assert!(json.is_array(), "GA expects Result.data to be an array");
        let entry = &json[0];
        assert_eq!(entry["version"], "1.0.0");
        assert_eq!(entry["createdAt"], "1970-01-01T00:00:00Z");
        assert_eq!(entry["updatedAt"], "1970-01-01T00:00:00Z");
        for key in ["createdAt", "updatedAt", "isLatest", "latest"] {
            assert!(entry.get(key).is_some(), "missing GA field {key}: {entry}");
        }
        for key in ["totalCount", "pageItems", "pagesAvailable", "releaseDate"] {
            assert!(
                entry.get(key).is_none(),
                "unexpected paged/legacy field {key}"
            );
        }
    }

    #[test]
    fn from_page_with_no_online_version_marks_nothing_latest() {
        let page = Page::new(
            2,
            1,
            2,
            vec![summary("2.0.0", "draft"), summary("1.0.0", "offline")],
        );
        let details = A2aAgentVersionDetail::from_page(&page);
        assert_eq!(details.len(), 2);
        assert!(details.iter().all(|item| !item.is_latest && !item.latest));
    }

    #[test]
    fn from_page_of_empty_page_returns_an_empty_array() {
        let details = A2aAgentVersionDetail::from_page(&Page::<AgentVersionSummary>::empty());
        assert!(details.is_empty());
        assert!(serde_json::to_value(&details).unwrap().is_array());
    }

    #[test]
    fn from_registered_agent_projects_the_ga_array_entry() {
        let agent = RegisteredAgent {
            id: "id-1".to_string(),
            card: AgentCard {
                version: "3.2.0".to_string(),
                ..Default::default()
            },
            namespace: "public".to_string(),
            health_status: HealthStatus::Healthy,
            registered_at: 100,
            last_health_check: None,
            updated_at: 200,
        };
        let detail = A2aAgentVersionDetail::from_registered_agent(&agent);
        assert_eq!(detail.version, "3.2.0");
        assert_eq!(detail.created_at, "1970-01-01T00:00:00Z");
        assert_eq!(detail.updated_at, "1970-01-01T00:00:00Z");
        assert!(!detail.is_latest && !detail.latest);
        let json = serde_json::to_value(&detail).unwrap();
        assert_eq!(json["version"], "3.2.0");
        assert!(json.get("isLatest").is_some() && json.get("latest").is_some());
        assert!(json.get("card").is_none(), "no registry wrapper may leak");
    }

    #[test]
    fn console_a2a_list_card_uses_upstream_flat_basic_info_fields() {
        let card = ConsoleAgentCardVersionInfo {
            name: "demo".to_string(),
            description: "desc".to_string(),
            version: "1.0.0".to_string(),
            latest_published_version: Some("1.0.0".to_string()),
            registration_type: "URL".to_string(),
            version_details: vec![ConsoleA2aAgentVersionDetail {
                version: "1.0.0".to_string(),
                latest: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let json = serde_json::to_value(&card).unwrap();
        assert_eq!(json["name"], "demo", "upstream uses name, not agentName");
        assert_eq!(json["latestPublishedVersion"], "1.0.0");
        assert_eq!(json["registrationType"], "URL");
        assert_eq!(json["versionDetails"][0]["version"], "1.0.0");
        assert_eq!(json["versionDetails"][0]["latest"], true);
        assert!(
            json.get("agentName").is_none(),
            "GA AgentSummary key must not leak"
        );
        assert!(
            json.get("namespaceId").is_none(),
            "GA AgentSummary key must not leak"
        );
        assert!(
            json.get("capabilities").is_some(),
            "AgentCardBasicInfo capabilities required"
        );
        assert!(
            json.get("skills").is_some(),
            "AgentCardBasicInfo skills required"
        );
    }

    #[test]
    fn console_a2a_list_card_projects_summary_online_versions() {
        use crate::model::ai::a2a::{AgentVersionInfo, AgentVersionSummary};
        let summary = AgentSummary {
            agent_name: "demo".to_string(),
            description: Some("desc".to_string()),
            version_info: Some(AgentVersionInfo {
                editing_version: None,
                reviewing_version: None,
                online_versions: Some(vec![
                    AgentVersionSummary {
                        version: "2.0.0".to_string(),
                        labels: Some(vec!["latest".to_string()]),
                        status: "online".to_string(),
                        ..Default::default()
                    },
                    AgentVersionSummary {
                        version: "1.0.0".to_string(),
                        status: "online".to_string(),
                        ..Default::default()
                    },
                ]),
                labels: None,
            }),
            ..Default::default()
        };
        let card = ConsoleAgentCardVersionInfo::from_agent_summary(&summary);
        assert_eq!(card.name, "demo");
        assert_eq!(card.description, "desc");
        assert_eq!(card.latest_published_version.as_deref(), Some("2.0.0"));
        assert_eq!(card.version, "2.0.0");
        assert_eq!(card.version_details.len(), 2);
        assert!(
            card.version_details[0].latest,
            "latest label marks the published version"
        );
    }
}
