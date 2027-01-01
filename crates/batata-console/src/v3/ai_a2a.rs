//! Console A2A agent management API endpoints.
//!
//! Aligned with Batata V3 Console API contract.
// Uses Arc<dyn A2aAgentService> trait object (wired in batata-server)

use std::sync::Arc;

use actix_web::{HttpRequest, Responder, Scope, delete, get, post, put, web};

use super::ai_trace::{self, get_username, trace_write};

use batata_common::A2aAgentService;
use batata_common::DEFAULT_NAMESPACE_ID;
use batata_common::model::Page;
use batata_common::model::ai::a2a::{
    A2aAgentVersionDetail, AgentCard, AgentDeleteQuery, AgentDetailQuery, AgentListQuery,
    AgentProvider, AgentRegistryStats, AgentSkill, AgentVersionListQuery,
    BatchAgentRegistrationRequest, BatchRegistrationResponse, ConsoleAgentCardVersionInfo,
    RegisteredAgent,
};
use batata_server_common::error;
use batata_server_common::model::app_state::AppState;
use batata_server_common::model::response as common_response;
use batata_server_common::secured::Secured;
use batata_server_common::{ActionTypes, ApiType, SignType, secured};

/// Upstream `AgentCardForm` / `AgentCardUpdateForm` wire shape.
///
/// Spring binds urlencoded form fields (`agentCard` as a JSON string,
/// `namespaceId`, `agentName`, `version`, `registrationType`), while older
/// batata console clients send `{"card": {...}, "namespace": "..."}`.
/// `ConsoleFormOrJson` accepts both and merges query parameters.
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConsoleAgentCardForm {
    #[serde(default)]
    namespace_id: Option<String>,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    agent_name: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    registration_type: Option<String>,
    #[serde(default)]
    agent_card: Option<String>,
    #[serde(default)]
    card: Option<AgentCard>,
}

/// Upstream `io.a2a.spec.AgentCapabilities` console wire shape (all nullable).
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ConsoleAgentCapabilities {
    extended_agent_card: Option<serde_json::Value>,
    extensions: Option<serde_json::Value>,
    push_notifications: Option<serde_json::Value>,
    state_transition_history: Option<serde_json::Value>,
    streaming: Option<bool>,
}

/// Upstream `io.a2a.spec.AgentInterface` console wire shape.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ConsoleAgentInterface {
    protocol_binding: Option<String>,
    protocol_version: Option<String>,
    tenant: Option<String>,
    transport: String,
    url: String,
}

/// Upstream `AgentCardDetailInfo` (`AgentCard` + `registrationType` +
/// `latestVersion`) as returned by `GET /v3/console/ai/a2a`.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ConsoleAgentCardDetailInfo {
    additional_interfaces: Vec<ConsoleAgentInterface>,
    capabilities: ConsoleAgentCapabilities,
    default_input_modes: Vec<String>,
    default_output_modes: Vec<String>,
    description: String,
    documentation_url: Option<String>,
    icon_url: Option<String>,
    latest_version: Option<bool>,
    name: String,
    preferred_transport: Option<String>,
    protocol_version: String,
    provider: Option<AgentProvider>,
    registration_type: String,
    security: Option<serde_json::Value>,
    security_requirements: Option<serde_json::Value>,
    security_schemes: Option<serde_json::Value>,
    signatures: Option<serde_json::Value>,
    skills: Vec<AgentSkill>,
    supported_interfaces: Vec<ConsoleAgentInterface>,
    supports_authenticated_extended_card: Option<bool>,
    url: String,
    version: String,
}

fn project_interface(
    interface: &batata_common::model::ai::a2a::AgentInterface,
) -> ConsoleAgentInterface {
    ConsoleAgentInterface {
        protocol_binding: interface.protocol_binding.clone(),
        protocol_version: interface.protocol_version.clone(),
        tenant: interface.tenant.clone(),
        transport: interface.transport.clone(),
        url: interface.url.clone(),
    }
}

impl From<&RegisteredAgent> for ConsoleAgentCardDetailInfo {
    fn from(agent: &RegisteredAgent) -> Self {
        let card = &agent.card;
        let transport = card
            .preferred_transport
            .clone()
            .unwrap_or_else(|| "http".to_string());
        let supported_interfaces = if card.url.is_empty() {
            vec![]
        } else {
            vec![ConsoleAgentInterface {
                protocol_binding: Some(transport.clone()),
                protocol_version: Some(card.protocol_version.clone()),
                tenant: None,
                transport,
                url: card.url.clone(),
            }]
        };
        Self {
            additional_interfaces: card
                .additional_interfaces
                .iter()
                .map(project_interface)
                .collect(),
            capabilities: ConsoleAgentCapabilities {
                extended_agent_card: None,
                extensions: None,
                push_notifications: None,
                state_transition_history: None,
                streaming: card.capabilities.streaming.then_some(true),
            },
            default_input_modes: card.default_input_modes.clone(),
            default_output_modes: card.default_output_modes.clone(),
            description: card.description.clone(),
            documentation_url: card.documentation_url.clone(),
            icon_url: card.icon_url.clone(),
            latest_version: None,
            name: card.name.clone(),
            preferred_transport: card.preferred_transport.clone(),
            protocol_version: card.protocol_version.clone(),
            provider: card.provider.clone(),
            registration_type: "URL".to_string(),
            security: card
                .security
                .as_ref()
                .and_then(|v| serde_json::to_value(v).ok()),
            security_requirements: card
                .security_requirements
                .as_ref()
                .and_then(|v| serde_json::to_value(v).ok()),
            security_schemes: (!card.security_schemes.is_empty())
                .then(|| serde_json::to_value(&card.security_schemes).ok())
                .flatten(),
            signatures: (!card.signatures.is_empty())
                .then(|| serde_json::to_value(&card.signatures).ok())
                .flatten(),
            skills: card.skills.clone(),
            supported_interfaces,
            supports_authenticated_extended_card: card.supports_authenticated_extended_card,
            url: card.url.clone(),
            version: card.version.clone(),
        }
    }
}

impl ConsoleAgentCardForm {
    fn into_parts(self) -> Result<(AgentCard, String, String), String> {
        let namespace = self
            .namespace_id
            .filter(|ns| !ns.is_empty())
            .or_else(|| self.namespace.filter(|ns| !ns.is_empty()))
            .unwrap_or_else(|| DEFAULT_NAMESPACE_ID.to_string());
        let mut card = match self.agent_card.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(raw) => serde_json::from_str::<AgentCard>(raw)
                .map_err(|e| format!("agentCard is invalid. Can't be parsed: {e}"))?,
            None => self.card.ok_or_else(|| {
                "Request parameter `agentCard` should not be `null` or empty.".to_string()
            })?,
        };
        if let Some(name) = self.agent_name.filter(|n| !n.is_empty()) {
            card.name = name;
        }
        if let Some(version) = self.version.filter(|v| !v.is_empty()) {
            card.version = version;
        }
        let registration_type = match self.registration_type.as_deref() {
            Some("SERVICE") => "SERVICE",
            Some("URL") | None | Some("") => "URL",
            Some(other) => {
                return Err(format!(
                    "Required parameter 'registrationType' value should be `URL` or `SERVICE` but was `{other}`"
                ))
            }
        }
        .to_string();
        Ok((card, namespace, registration_type))
    }
}

/// List agents
/// GET /v3/console/ai/a2a/list
#[get("/list")]
async fn list_agents(
    req: HttpRequest,
    data: web::Data<AppState>,
    svc: web::Data<Arc<dyn A2aAgentService>>,
    params: web::Query<AgentListQuery>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/ai/a2a")
            .action(ActionTypes::Read)
            .sign_type(SignType::Console)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let q = params.into_inner();
    let namespace = q.namespace_id.as_deref().unwrap_or("public");
    let search_type = q.search.as_deref().unwrap_or("blur");
    let page_no = q.page_no.unwrap_or(1);
    // Upstream `PageForm.pageSize` defaults to 100.
    let page_size = q.page_size.unwrap_or(100);
    let user = get_username(&req);
    match svc
        .list_agent_card_version_infos(
            namespace,
            q.agent_name.as_deref(),
            search_type,
            page_no,
            page_size,
            Some(&user),
        )
        .await
    {
        Ok(result) => {
            common_response::Result::<Page<ConsoleAgentCardVersionInfo>>::http_success(result)
        }
        Err(e) => common_response::Result::<String>::http_response(
            500,
            error::SERVER_ERROR.code,
            e.to_string(),
            String::new(),
        ),
    }
}

/// Get agent by query params
/// GET /v3/console/ai/a2a?namespaceId=xxx&agentName=xxx
#[get("")]
async fn get_agent(
    req: HttpRequest,
    data: web::Data<AppState>,
    svc: web::Data<Arc<dyn A2aAgentService>>,
    query: web::Query<AgentDetailQuery>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/ai/a2a")
            .action(ActionTypes::Read)
            .sign_type(SignType::Console)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let q = query.into_inner();
    let namespace = q.namespace_id.as_deref().unwrap_or("public");
    let user = get_username(&req);
    if let Some(ref name) = q.agent_name {
        match svc
            .get_agent_card(namespace, name, q.version.as_deref(), Some(&user))
            .await
        {
            Ok(Some(agent)) => {
                let mut detail = ConsoleAgentCardDetailInfo::from(&agent);
                // Upstream derives `registrationType` and `latestVersion` from
                // the resource's version index, not from the raw AgentCard JSON.
                if let Ok(page) = svc
                    .list_agent_card_version_infos(
                        namespace,
                        Some(name),
                        "exact",
                        1,
                        1,
                        Some(&user),
                    )
                    .await
                    && let Some(item) = page.page_items.first()
                {
                    detail.registration_type = item.registration_type.clone();
                    let requested = q.version.as_deref().filter(|v| !v.is_empty());
                    let latest = requested.unwrap_or(&item.version) == item.version;
                    detail.latest_version = Some(latest);
                }
                common_response::Result::<ConsoleAgentCardDetailInfo>::http_success(detail)
            }
            Ok(None) => common_response::Result::<String>::http_response(
                404,
                error::AGENT_NOT_FOUND.code,
                "Agent not found".to_string(),
                String::new(),
            ),
            Err(e) => common_response::Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            ),
        }
    } else {
        common_response::Result::<String>::http_response(
            400,
            error::PARAMETER_VALIDATE_ERROR.code,
            "agentName is required".to_string(),
            String::new(),
        )
    }
}

/// Register a new agent
/// POST /v3/console/ai/a2a
#[post("")]
async fn register_agent(
    req: HttpRequest,
    data: web::Data<AppState>,
    svc: web::Data<Arc<dyn A2aAgentService>>,
    body: super::form_body::ConsoleFormOrJson<ConsoleAgentCardForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/ai/a2a")
            .action(ActionTypes::Write)
            .sign_type(SignType::Console)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let (card, namespace, registration_type) = match body.into_inner().into_parts() {
        Ok(parts) => parts,
        Err(msg) => {
            return common_response::Result::<String>::http_response(
                400,
                error::PARAMETER_VALIDATE_ERROR.code,
                msg,
                String::new(),
            );
        }
    };
    let result = svc
        .register_agent(&card, &namespace, &registration_type)
        .await;
    trace_write(
        &req,
        batata_common::ai_trace::RESOURCE_TYPE_A2A,
        batata_common::ai_trace::OP_CREATE_DRAFT,
        Some(&card.name),
        Some(&card.version),
        ai_trace::outcome_of(&result),
    );
    match result {
        Ok(_id) => common_response::Result::<String>::http_success("ok".to_string()),
        Err(e) => common_response::Result::<String>::http_response(
            400,
            error::PARAMETER_VALIDATE_ERROR.code,
            e.to_string(),
            String::new(),
        ),
    }
}

/// Update an existing agent
/// PUT /v3/console/ai/a2a?namespaceId=xxx&agentName=xxx
#[put("")]
async fn update_agent(
    req: HttpRequest,
    data: web::Data<AppState>,
    svc: web::Data<Arc<dyn A2aAgentService>>,
    query: web::Query<AgentDetailQuery>,
    body: super::form_body::ConsoleFormOrJson<ConsoleAgentCardForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/ai/a2a")
            .action(ActionTypes::Write)
            .sign_type(SignType::Console)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let q = query.into_inner();
    let (mut card, namespace, registration_type) = match body.into_inner().into_parts() {
        Ok(parts) => parts,
        Err(msg) => {
            return common_response::Result::<String>::http_response(
                400,
                error::PARAMETER_VALIDATE_ERROR.code,
                msg,
                String::new(),
            );
        }
    };
    let name = q
        .agent_name
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| card.name.clone());
    card.name = name.clone();
    let result = svc
        .update_agent_card(&card, &namespace, &registration_type)
        .await;
    trace_write(
        &req,
        batata_common::ai_trace::RESOURCE_TYPE_A2A,
        batata_common::ai_trace::OP_UPDATE_DRAFT,
        Some(&name),
        Some(&card.version),
        ai_trace::outcome_of(&result),
    );
    match result {
        Ok(()) => common_response::Result::<String>::http_success("ok".to_string()),
        Err(e) => common_response::Result::<String>::http_response(
            404,
            error::AGENT_NOT_FOUND.code,
            e.to_string(),
            String::new(),
        ),
    }
}

/// Delete an agent
/// DELETE /v3/console/ai/a2a?namespaceId=xxx&agentName=xxx
#[delete("")]
async fn delete_agent(
    req: HttpRequest,
    data: web::Data<AppState>,
    svc: web::Data<Arc<dyn A2aAgentService>>,
    query: web::Query<AgentDeleteQuery>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/ai/a2a")
            .action(ActionTypes::Write)
            .sign_type(SignType::Console)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let q = query.into_inner();
    let namespace = q.namespace_id.as_deref().unwrap_or("public");
    if let Some(ref name) = q.agent_name {
        // Upstream distinguishes deleting one version from deleting the whole
        // resource by whether a version was supplied.
        let operation = if q.version.as_deref().is_some_and(|v| !v.is_empty()) {
            batata_common::ai_trace::OP_DELETE_VERSION
        } else {
            batata_common::ai_trace::OP_DELETE_RESOURCE
        };
        let result = svc
            .delete_agent(namespace, name, q.version.as_deref())
            .await;
        trace_write(
            &req,
            batata_common::ai_trace::RESOURCE_TYPE_A2A,
            operation,
            Some(name),
            q.version.as_deref(),
            ai_trace::outcome_of(&result),
        );
        match result {
            Ok(()) => common_response::Result::<String>::http_success("ok".to_string()),
            Err(e) => common_response::Result::<String>::http_response(
                404,
                error::AGENT_NOT_FOUND.code,
                e.to_string(),
                String::new(),
            ),
        }
    } else {
        common_response::Result::<String>::http_response(
            400,
            error::PARAMETER_VALIDATE_ERROR.code,
            "agentName is required".to_string(),
            String::new(),
        )
    }
}

/// List agent versions
/// GET /v3/console/ai/a2a/version/list
#[get("/version/list")]
async fn list_versions(
    req: HttpRequest,
    data: web::Data<AppState>,
    svc: web::Data<Arc<dyn A2aAgentService>>,
    query: web::Query<AgentVersionListQuery>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/ai/a2a")
            .action(ActionTypes::Read)
            .sign_type(SignType::Console)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let q = query.into_inner();
    let namespace = q.namespace_id.as_deref().unwrap_or("public");
    let name = q.agent_name.as_deref().unwrap_or("");

    // GA's ConsoleA2aController.listAgentVersions answers with
    // `Result<List<a2a.AgentVersionDetail>>`; the shared service returns the
    // ARD `Page<AgentVersionSummary>` used by `/agents/versions`, so this
    // legacy endpoint has to project it back to an array.
    match svc.list_versions(namespace, name).await {
        Ok(page) => {
            let versions: Vec<batata_common::model::ai::a2a::ConsoleA2aAgentVersionDetail> =
                A2aAgentVersionDetail::from_page(&page)
                    .iter()
                    .map(batata_common::model::ai::a2a::ConsoleA2aAgentVersionDetail::from)
                    .collect();
            common_response::Result::<
                Vec<batata_common::model::ai::a2a::ConsoleA2aAgentVersionDetail>,
            >::http_success(versions)
        }
        Err(e) => common_response::Result::<String>::http_response(
            500,
            error::SERVER_ERROR.code,
            e.to_string(),
            String::new(),
        ),
    }
}

/// Find agents by skill (Batata extension)
/// GET /v3/console/ai/a2a/by-skill/{skill}
#[get("/by-skill/{skill}")]
async fn find_by_skill(
    req: HttpRequest,
    data: web::Data<AppState>,
    svc: web::Data<Arc<dyn A2aAgentService>>,
    path: web::Path<String>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/ai/a2a")
            .action(ActionTypes::Read)
            .sign_type(SignType::Console)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let skill = path.into_inner();
    match svc.find_by_skill(&skill).await {
        Ok(agents) => common_response::Result::<Vec<RegisteredAgent>>::http_success(agents),
        Err(e) => common_response::Result::<String>::http_response(
            500,
            error::SERVER_ERROR.code,
            e.to_string(),
            String::new(),
        ),
    }
}

/// Batch register agents (Batata extension)
/// POST /v3/console/ai/a2a/batch
#[post("/batch")]
async fn batch_register(
    req: HttpRequest,
    data: web::Data<AppState>,
    svc: web::Data<Arc<dyn A2aAgentService>>,
    body: web::Json<BatchAgentRegistrationRequest>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/ai/a2a")
            .action(ActionTypes::Write)
            .sign_type(SignType::Console)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    match svc.batch_register(body.into_inner()).await {
        Ok(result) => common_response::Result::<BatchRegistrationResponse>::http_success(result),
        Err(e) => common_response::Result::<String>::http_response(
            500,
            error::SERVER_ERROR.code,
            e.to_string(),
            String::new(),
        ),
    }
}

/// Get agent registry statistics (Batata extension)
/// GET /v3/console/ai/a2a/stats
#[get("/stats")]
async fn get_stats(
    req: HttpRequest,
    data: web::Data<AppState>,
    svc: web::Data<Arc<dyn A2aAgentService>>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/ai/a2a")
            .action(ActionTypes::Read)
            .sign_type(SignType::Console)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    match svc.stats().await {
        Ok(stats) => common_response::Result::<AgentRegistryStats>::http_success(stats),
        Err(e) => common_response::Result::<String>::http_response(
            500,
            error::SERVER_ERROR.code,
            e.to_string(),
            String::new(),
        ),
    }
}

/// Register the A2A agent management routes under `/ai/a2a`.
pub fn routes() -> Scope {
    web::scope("/ai/a2a")
        .service(get_stats)
        .service(list_versions)
        .service(find_by_skill)
        .service(batch_register)
        .service(list_agents)
        .service(register_agent)
        .service(update_agent)
        .service(get_agent)
        .service(delete_agent)
}
