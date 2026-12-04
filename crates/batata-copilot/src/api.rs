//! Console HTTP API endpoints for Copilot
//!
//! All endpoints under `/v3/console/copilot`
//! SSE streaming for LLM interactions, JSON for config management.
//! Matches Nacos ConsoleCopilotController + ConsoleCopilotConfigController.

use std::sync::Arc;

use actix_web::{HttpRequest, HttpResponse, Responder, get, post, web};
use futures::StreamExt;

use batata_common::{ActionTypes, ApiType, SignType};
use batata_server_common::model::app_state::AppState;
use batata_server_common::model::response::Result;
use batata_server_common::{Secured, secured};

use crate::agent::CopilotAgentManager;
use crate::config::CopilotConfig;
use crate::model::*;
use crate::service::{
    PromptDebugService, PromptOptimizationService, SkillGenerationService, SkillOptimizationService,
};

// ============================================================================
// SSE Streaming Endpoints
// ============================================================================

/// POST /v3/console/copilot/skill/optimize — Optimize skill via LLM (SSE)
/// Matches Nacos ConsoleCopilotController.optimizeSkillStream
#[post("skill/optimize")]
async fn optimize_skill_stream(
    req: HttpRequest,
    data: web::Data<AppState>,
    service: web::Data<Arc<SkillOptimizationService>>,
    body: Option<web::Json<SkillOptimizationRequest>>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/copilot")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    // Handle null body (matches Nacos @RequestBody(required = false))
    let Some(body) = body else {
        return build_sse_error_response("请求体不能为空");
    };

    let request = body.into_inner();
    match service.optimize_stream(request).await {
        Ok(stream) => build_sse_response(stream),
        Err(e) => build_sse_error_response(&format!("优化失败：{}", e)),
    }
}

/// POST /v3/console/copilot/skill/generate — Generate skill via LLM (SSE)
/// Matches Nacos ConsoleCopilotController.generateSkillStream
#[post("skill/generate")]
async fn generate_skill_stream(
    req: HttpRequest,
    data: web::Data<AppState>,
    service: web::Data<Arc<SkillGenerationService>>,
    body: Option<web::Json<SkillGenerationRequest>>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/copilot")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let Some(body) = body else {
        return build_sse_error_response("请求体不能为空");
    };

    let request = body.into_inner();
    match service.generate_stream(request).await {
        Ok(stream) => build_sse_response(stream),
        Err(e) => build_sse_error_response(&format!("生成失败：{}", e)),
    }
}

/// POST /v3/console/copilot/prompt/optimize — Optimize prompt via LLM (SSE)
/// Matches Nacos ConsoleCopilotController.optimizePromptStream
#[post("prompt/optimize")]
async fn optimize_prompt_stream(
    req: HttpRequest,
    data: web::Data<AppState>,
    service: web::Data<Arc<PromptOptimizationService>>,
    body: Option<web::Json<PromptOptimizationRequest>>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/copilot")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let Some(body) = body else {
        return build_sse_error_response("请求体不能为空");
    };

    let request = body.into_inner();
    match service.optimize_stream(request).await {
        Ok(stream) => build_sse_response(stream),
        Err(e) => build_sse_error_response(&format!("优化失败：{}", e)),
    }
}

/// POST /v3/console/copilot/prompt/debug — Debug prompt via LLM (SSE)
/// Matches Nacos ConsoleCopilotController.debugPromptStream
#[post("prompt/debug")]
async fn debug_prompt_stream(
    req: HttpRequest,
    data: web::Data<AppState>,
    service: web::Data<Arc<PromptDebugService>>,
    body: Option<web::Json<PromptDebugRequest>>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/copilot")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let Some(body) = body else {
        return build_sse_error_response("请求体不能为空");
    };

    let request = body.into_inner();
    match service.debug_stream(request).await {
        Ok(stream) => build_sse_response(stream),
        Err(e) => build_sse_error_response(&e.to_string()),
    }
}

// ============================================================================
// Config Endpoints
// ============================================================================

/// Connection metadata exposed by the console config view. The credential is
/// never included; only its presence and origin are reported.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct CopilotConnectionInfo {
    name: String,
    provider_id: &'static str,
    display_name: &'static str,
    model: String,
    source: &'static str,
    enabled: bool,
    available: bool,
    unavailable_reason: Option<String>,
    api_key_configured: bool,
    actual_source: Option<&'static str>,
}

/// Nacos 3.3.1 console config view: masked key plus connection metadata.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct CopilotConfigResponse {
    api_key: Option<String>,
    model: String,
    base_url: Option<String>,
    studio_url: Option<String>,
    studio_project: String,
    selected_connection: Option<String>,
    effective_selected_connection: Option<String>,
    selected_connection_source: &'static str,
    active_connection: Option<String>,
    connections: Vec<CopilotConnectionInfo>,
}

/// Config update request. Every field is optional so an absent field keeps the
/// stored value, matching upstream's three-state API key semantics.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CopilotConfigUpdateRequest {
    api_key: Option<String>,
    model: Option<String>,
    base_url: Option<String>,
    studio_url: Option<String>,
    studio_project: Option<String>,
    selected_connection: Option<String>,
}

const LEGACY_CONNECTION: &str = "legacy";
const MASKED_VALUE: &str = "******";

/// Upstream `PluginConfigMasker.mask` for sensitive values. The marker is
/// deliberately reused so a round-trip of the masked value is recognized as
/// "unchanged" by [`is_masked_api_key`].
fn mask_api_key(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    match chars.len() {
        0..=2 => MASKED_VALUE.to_string(),
        3..=8 => format!("{}{}{}", chars[0], MASKED_VALUE, chars[chars.len() - 1]),
        _ => {
            let len = chars.len();
            format!(
                "{}{}{}{}{}",
                chars[0],
                chars[1],
                MASKED_VALUE,
                chars[len - 2],
                chars[len - 1]
            )
        }
    }
}

fn is_masked_api_key(value: &str) -> bool {
    value.contains(MASKED_VALUE)
}

/// Resolve the stored key and clear marker from a console submission.
fn resolve_api_key_update(
    current: &CopilotConfig,
    submitted: Option<&str>,
) -> (Option<String>, Option<bool>) {
    match submitted {
        None => (current.api_key.clone(), current.api_key_cleared),
        Some(value) if is_masked_api_key(value) => {
            (current.api_key.clone(), current.api_key_cleared)
        }
        Some(value) if value.trim().is_empty() => {
            if current
                .api_key
                .as_deref()
                .is_some_and(|key| !key.is_empty())
            {
                (Some(String::new()), Some(true))
            } else {
                (current.api_key.clone(), current.api_key_cleared)
            }
        }
        Some(value) => (Some(value.to_string()), None),
    }
}

fn env_api_key(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Batata exposes the stored/env credential as the upstream `legacy`
/// connection. Deployment-defined connections are not part of this build.
fn legacy_connection(config: &CopilotConfig) -> CopilotConnectionInfo {
    let effective_key = config.effective_api_key();
    let api_key_configured = effective_key.is_some();
    let actual_source = if !api_key_configured {
        None
    } else if config.api_key_cleared != Some(true)
        && (env_api_key("NACOS_COPILOT_API_KEY").is_some()
            || env_api_key("DASHSCOPE_API_KEY").is_some())
    {
        Some("ENVIRONMENT")
    } else if config.api_key.is_some() {
        Some("CONSOLE")
    } else {
        None
    };

    CopilotConnectionInfo {
        name: LEGACY_CONNECTION.to_string(),
        provider_id: "dashscope",
        display_name: "Legacy DashScope",
        model: config.model.clone(),
        source: "LEGACY",
        enabled: true,
        available: api_key_configured,
        unavailable_reason: if api_key_configured {
            None
        } else {
            Some("No API key configured".to_string())
        },
        api_key_configured,
        actual_source,
    }
}

fn build_config_response(config: &CopilotConfig) -> CopilotConfigResponse {
    let connection = legacy_connection(config);
    let selected = config
        .selected_connection
        .as_deref()
        .filter(|name| !name.trim().is_empty());
    let effective_selected = selected
        .filter(|name| name.eq_ignore_ascii_case(LEGACY_CONNECTION))
        .map(|_| LEGACY_CONNECTION.to_string());
    let active_connection = config
        .enabled
        .then(|| connection.available.then(|| LEGACY_CONNECTION.to_string()))
        .flatten();

    CopilotConfigResponse {
        api_key: config.api_key.as_deref().map(mask_api_key),
        model: config.model.clone(),
        base_url: config.base_url.clone(),
        studio_url: config.studio_url.clone(),
        studio_project: config.studio_project.clone(),
        selected_connection: selected.map(str::to_string),
        effective_selected_connection: effective_selected,
        selected_connection_source: if selected.is_some() { "STORED" } else { "NONE" },
        active_connection,
        connections: vec![connection],
    }
}

/// GET /v3/console/copilot/config — Get copilot configuration
#[get("config")]
async fn get_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    agent_manager: web::Data<Arc<CopilotAgentManager>>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/copilot")
            .action(ActionTypes::Read)
            .sign_type(SignType::Ai)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let config = agent_manager.get_config().await;
    HttpResponse::Ok().json(Result::success(build_config_response(&config)))
}

/// POST /v3/console/copilot/config — Save copilot configuration
#[post("config")]
async fn save_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    agent_manager: web::Data<Arc<CopilotAgentManager>>,
    body: Option<web::Json<CopilotConfigUpdateRequest>>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "console/copilot")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let Some(body) = body else {
        return Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            "Config cannot be null".to_string(),
        );
    };

    let update = body.into_inner();
    let current = agent_manager.get_config().await;

    // Three-state API key: absent/masked keeps the stored key, a new value
    // replaces it, and an empty value clears a stored key while suppressing
    // the environment fallback for the legacy connection.
    let (api_key, api_key_cleared) = resolve_api_key_update(&current, update.api_key.as_deref());

    let selected_connection = match update.selected_connection.as_deref() {
        None => current.selected_connection.clone(),
        Some(value) if value.trim().is_empty() => None,
        Some(value) if value.trim().eq_ignore_ascii_case(LEGACY_CONNECTION) => {
            Some(LEGACY_CONNECTION.to_string())
        }
        Some(value) => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_VALIDATE_ERROR,
                format!("Copilot connection [{}] does not exist", value.trim()),
            );
        }
    };

    let prospective = CopilotConfig {
        api_key: api_key.clone(),
        api_key_cleared,
        selected_connection: selected_connection.clone(),
        ..current.clone()
    };
    if selected_connection.is_some() {
        let connection = legacy_connection(&prospective);
        if !connection.available {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_VALIDATE_ERROR,
                format!(
                    "Copilot connection [{}] is unavailable: {}",
                    LEGACY_CONNECTION,
                    connection
                        .unavailable_reason
                        .unwrap_or_else(|| "unknown reason".to_string())
                ),
            );
        }
    }

    let config = CopilotConfig {
        enabled: true,
        api_key,
        api_key_cleared,
        model: update.model.unwrap_or_default(),
        base_url: update.base_url,
        studio_url: update.studio_url,
        studio_project: update.studio_project.unwrap_or_default(),
        default_namespace: String::new(),
        selected_connection,
    };

    match agent_manager.update_config(config).await {
        Ok(()) => HttpResponse::Ok().json(Result::success(true)),
        Err(e) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            e.to_string(),
        ),
    }
}

// ============================================================================
// SSE Response Helpers
// ============================================================================

/// Build SSE streaming response with "event: message" names (matches Nacos SseEmitter format)
fn build_sse_response(
    stream: std::pin::Pin<Box<dyn futures::Stream<Item = StreamChunk> + Send>>,
) -> HttpResponse {
    let body_stream = stream.map(|chunk| {
        let event = chunk.to_sse_event();
        Ok::<_, actix_web::Error>(actix_web::web::Bytes::from(event))
    });

    HttpResponse::Ok()
        .content_type("text/event-stream")
        .insert_header(("Cache-Control", "no-cache"))
        .insert_header(("Connection", "keep-alive"))
        .streaming(body_stream)
}

/// Build SSE error response with "event: error" name (matches Nacos error SSE events)
fn build_sse_error_response(message: &str) -> HttpResponse {
    let error_chunk = StreamChunk::error(message);
    HttpResponse::Ok()
        .content_type("text/event-stream")
        .insert_header(("Cache-Control", "no-cache"))
        .body(error_chunk.to_sse_error_event())
}

// ============================================================================
// Route Configuration
// ============================================================================

/// Console routes at `/v3/console/copilot`
pub fn console_routes() -> actix_web::Scope {
    web::scope("/copilot")
        .service(optimize_skill_stream)
        .service(generate_skill_stream)
        .service(optimize_prompt_stream)
        .service(debug_prompt_stream)
        .service(get_config)
        .service(save_config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_key_mask_uses_upstream_marker() {
        assert_eq!(mask_api_key("ab"), MASKED_VALUE);
        assert_eq!(mask_api_key("abcdef"), "a******f");
        assert_eq!(mask_api_key("abcdefghij"), "ab******ij");
    }

    #[test]
    fn masked_submission_keeps_stored_key() {
        let current = CopilotConfig {
            api_key: Some("abcdefghij".to_string()),
            ..Default::default()
        };
        let masked = mask_api_key("abcdefghij");
        assert_eq!(
            resolve_api_key_update(&current, Some(&masked)),
            (Some("abcdefghij".to_string()), None)
        );
    }

    #[test]
    fn blank_submission_clears_only_a_stored_key() {
        let stored = CopilotConfig {
            api_key: Some("old".to_string()),
            ..Default::default()
        };
        assert_eq!(
            resolve_api_key_update(&stored, Some("   ")),
            (Some(String::new()), Some(true))
        );

        let empty = CopilotConfig::default();
        assert_eq!(resolve_api_key_update(&empty, Some("")), (None, None));
    }

    #[test]
    fn config_response_exposes_upstream_connection_fields() {
        let config = CopilotConfig {
            api_key: Some("abcdefghij".to_string()),
            api_key_cleared: Some(true),
            selected_connection: Some("legacy".to_string()),
            ..Default::default()
        };
        let response = build_config_response(&config);

        assert_eq!(response.api_key.as_deref(), Some("ab******ij"));
        assert_eq!(response.selected_connection.as_deref(), Some("legacy"));
        assert_eq!(
            response.effective_selected_connection.as_deref(),
            Some("legacy")
        );
        assert_eq!(response.selected_connection_source, "STORED");
        assert_eq!(response.active_connection.as_deref(), Some("legacy"));
        assert_eq!(response.connections.len(), 1);
        let connection = &response.connections[0];
        assert_eq!(connection.name, "legacy");
        assert_eq!(connection.source, "LEGACY");
        assert!(connection.api_key_configured);
        assert_eq!(connection.actual_source, Some("CONSOLE"));
    }

    #[test]
    fn config_response_reports_unavailable_legacy_connection() {
        let config = CopilotConfig {
            api_key_cleared: Some(true),
            ..Default::default()
        };
        let response = build_config_response(&config);
        assert!(response.active_connection.is_none());
        assert_eq!(response.selected_connection_source, "NONE");
        assert!(!response.connections[0].available);
        assert_eq!(response.connections[0].actual_source, None);
    }
}
