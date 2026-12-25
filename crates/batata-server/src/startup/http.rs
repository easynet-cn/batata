//! HTTP server setup module for main and console servers.

use std::path::Path;
use std::sync::Arc;

use actix_web::HttpRequest;
use actix_web::{
    App, HttpResponse, HttpServer,
    dev::Server,
    http::Method,
    middleware::{Compress, Condition, DefaultHeaders},
    web,
};
#[cfg(any(feature = "consul", feature = "apollo"))]
use batata_plugin::ProtocolAdapterPlugin;

use batata_core::service::cluster_client::ClusterClientManager;
use batata_core::service::distro::DistroProtocol;
use batata_core::service::remote::ConnectionManager;

use super::console_gateway;
use crate::{
    api::ai::{AgentRegistry, McpServerRegistry, configure_mcp_registry, registry_app_data},
    api::cloud::{
        K8sServiceSync, PrometheusServiceDiscovery, configure_kubernetes, configure_prometheus,
    },
    api::metrics::{PrometheusMetricsState, prometheus_metrics},
    api::v2::route::{cluster_routes, config_routes, naming_routes},
    api::v3::admin::route::admin_routes as v3_admin_routes,
    api::v3::client::route::client_routes as v3_client_routes,
    auth,
    console::v3::{
        ai_a2a as console_a2a, ai_agent as console_agent, ai_agentspec as console_agentspec,
        ai_mcp as console_mcp, ai_pipeline as console_pipeline, ai_plugin as console_plugin,
        ai_prompt as console_prompt, ai_skill as console_skill,
    },
    middleware::{
        auth::Authentication, config_storage_gate::ConfigStorageGate, distro_filter::DistroFilter,
        rate_limit::RateLimiter, tps_control::TpsControlMiddleware,
        traffic_revise::TrafficReviseFilter,
    },
    model::common::AppState,
};

use batata_api::naming::NamingServiceProvider;

/// Actix `web::Form` defaults to a 32 KiB limit, which rejects upstream's
/// 64 KiB config form publishes with HTTP 413. Align form extractors with the
/// configured HTTP payload limit on every server (same as `PayloadConfig`).
fn form_config(max_payload_size: usize) -> web::FormConfig {
    web::FormConfig::default().limit(max_payload_size)
}

/// Creates and binds the console HTTP server.
///
/// The console server provides administrative endpoints for managing
/// the Batata cluster, including authentication and namespace management.
pub fn console_server(
    app_state: Arc<AppState>,
    naming_service: Option<Arc<dyn NamingServiceProvider>>,
    ai_services: AIServices,
    context_path: String,
    address: String,
    port: u16,
) -> Result<Server, std::io::Error> {
    let rate_limit_config = app_state.configuration.rate_limit_config();
    let workers = app_state.configuration.http_workers();
    let keep_alive_secs = app_state.configuration.console_keep_alive_secs();
    let max_payload_size = app_state.configuration.max_payload_size();
    let max_json_size = app_state.configuration.max_json_size();
    let compression_enabled = app_state.configuration.http_compression_enabled();
    let access_log_enabled = app_state.configuration.http_access_log_enabled();
    // Packaged UI (batata-ui build) is served from this directory when enabled.
    let ui_dir = if app_state.configuration.console_ui_enabled() {
        app_state.configuration.console_ui_dir()
    } else {
        None
    };
    // Same-origin gateway for the Consul/Apollo UI panes. Resolved once at
    // startup; a disabled plugin (or a disabled gateway) simply leaves the
    // corresponding scope unregistered.
    let gateway_state = console_gateway::build_state(&app_state.configuration);

    Ok(HttpServer::new(move || {
        let mut app = App::new()
            // HTTP metrics (outermost: captures total request time including all middleware)
            .wrap(crate::middleware::http_metrics::HttpMetrics)
            .wrap(crate::middleware::http_tracing::access_log_layer(access_log_enabled))
            .wrap(
                DefaultHeaders::new()
                    .add(("X-Content-Type-Options", "nosniff"))
                    .add(("X-Frame-Options", "DENY"))
                    .add(("X-XSS-Protection", "1; mode=block"))
                    .add(("Cache-Control", "no-store"))
                    .add(("Referrer-Policy", "strict-origin-when-cross-origin"))
                    .add((
                        "Content-Security-Policy",
                        "default-src 'self'; script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' http: https: ws: wss:; worker-src 'self' blob:; frame-ancestors 'none'; base-uri 'self'; object-src 'none'",
                    ))
                    .add(("X-Download-Options", "noopen"))
                    .add(("X-Permitted-Cross-Domain-Policies", "none")),
            )
            // HTTP response compression (gzip, brotli, zstd)
            .wrap(Condition::new(compression_enabled, Compress::default()))
            .wrap(RateLimiter::new(rate_limit_config.clone()))
            .wrap(Authentication)
            .app_data(web::PayloadConfig::new(max_payload_size))
            .app_data(form_config(max_payload_size))
            .app_data(web::JsonConfig::default().limit(max_json_size))
            .app_data(web::Data::from(app_state.clone()));

        // AI services: always provide trait objects (config-backed or registry fallback)
        {
            let mcp_svc: Arc<dyn batata_common::McpServerService> = ai_services
                .mcp_service
                .clone()
                .unwrap_or_else(|| ai_services.mcp_registry.clone());
            app = app.app_data(web::Data::new(mcp_svc));
            let a2a_svc: Arc<dyn batata_common::A2aAgentService> = ai_services
                .a2a_service
                .clone()
                .unwrap_or_else(|| ai_services.agent_registry.clone());
            app = app.app_data(web::Data::new(a2a_svc));
        }
        // Also provide concrete registries for direct API endpoints
        app = app
            .app_data(web::Data::new(ai_services.mcp_registry.clone()))
            .app_data(web::Data::new(ai_services.agent_registry.clone()));
        if let Some(ref svc) = ai_services.endpoint_service {
            app = app.app_data(web::Data::new(svc.clone()));
        }
        if let Some(ref svc) = ai_services.watch_service {
            app = app.app_data(web::Data::new(svc.clone()));
        }
        if let Some(ref svc) = ai_services.prompt_service {
            app = app.app_data(web::Data::new(svc.clone()));
            // The console layer reaches prompts through the trait, since
            // `batata-console` cannot depend on `batata-ai`.
            let prompt_svc: Arc<dyn batata_common::PromptService> = svc.clone();
            app = app.app_data(web::Data::new(prompt_svc));
        }
        if let Some(ref svc) = ai_services.skill_service {
            app = app.app_data(web::Data::new(svc.clone()));
        }
        if let Some(ref svc) = ai_services.agentspec_service {
            app = app.app_data(web::Data::new(svc.clone()));
        }
        if let Some(ref svc) = ai_services.pipeline_service {
            app = app.app_data(web::Data::new(svc.clone()));
        }
        if let Some(ref mgr) = ai_services.copilot_agent_manager {
            app = app.app_data(web::Data::new(mgr.clone()));
        }
        if let Some(ref svcs) = ai_services.copilot_services {
            app = app
                .app_data(web::Data::new(svcs.skill_generation.clone()))
                .app_data(web::Data::new(svcs.skill_optimization.clone()))
                .app_data(web::Data::new(svcs.prompt_optimization.clone()))
                .app_data(web::Data::new(svcs.prompt_debug.clone()));
        }

        // Inject NamingService if available (not available in console-remote mode)
        if let Some(ref ns) = naming_service {
            app = app.app_data(web::Data::new(ns.clone()));
        }
        // Register the gateway scopes BEFORE the console scope. The console
        // context path is empty by default, which makes `web::scope("")` a
        // catch-all: actix does not fall back to sibling services once a scope
        // matches, so gateway scopes registered after it would never see a
        // request and `/consul-api/**` would always answer 404.
        if let Some(ref gateway) = gateway_state {
            if gateway.consul_enabled() {
                app = app.service(
                    web::scope(console_gateway::CONSUL_PREFIX)
                        .default_service(web::to(console_gateway::forward_consul)),
                );
            }
            if gateway.apollo_enabled() {
                app = app.service(
                    web::scope(console_gateway::APOLLO_PREFIX)
                        .default_service(web::to(console_gateway::forward_apollo)),
                );
            }
            app = app.app_data(gateway.clone());
        }

        app = app.service(
            web::scope(&context_path)
                .service(auth::v3::route::routes())
                .service(
                    web::scope("/v3/console")
                        .configure(batata_console::configure_v3_console_routes)
                        .service(console_mcp::routes())
                        .service(console_a2a::routes())
                        .service(console_agent::routes())
                        .service(console_plugin::routes())
                        .service(console_skill::routes())
                        .service(console_agentspec::routes())
                        .service(console_prompt::routes())
                        .service(console_pipeline::routes())
                        .service(batata_copilot::copilot_console_routes())
                        // Keep this bare `/ai` scope LAST. actix does not fall
                        // back to sibling services once a scope matches, so a
                        // `/ai` scope registered before `/ai/a2a`, `/ai/mcp`,
                        // ... swallows all of them (404). The console importer
                        // is now a fully-qualified `/ai/import` scope for the
                        // same reason.
                        .service(web::scope("/ai").service(batata_ai::prompt_admin_routes())),
                )
                .configure(batata_console::configure_v2_console_routes),
        );

        // Gateway scopes sit beside the console scope, NOT inside it: the UI
        // uses root-relative prefixes and the console may have its own
        // context path. A real HTTP forward is required here; rewriting the
        // path and re-dispatching inside this process would collide with the
        // console's own `/v1/auth/users/login` route. Their registration order
        // relative to the console scope is enforced above.

        if let Some(ref ui_dir) = ui_dir {
            app = app
                .app_data(web::Data::new(UiState {
                    dir: ui_dir.to_string(),
                }))
                .default_service(web::to(serve_ui));
        }

        app
    })
    .workers(workers)
    .keep_alive(std::time::Duration::from_secs(keep_alive_secs))
    .bind((address, port))?
    .run())
}

/// Creates and binds a protocol adapter HTTP server.
///
/// Generic server builder for protocol adapter plugins (e.g., Consul, Eureka).
/// Each plugin provides its own routes and app_data via `ProtocolAdapterPlugin::configure()`.
/// The server runs on a dedicated port without Batata authentication middleware,
/// since protocol adapters use their own auth systems (e.g., Consul ACL tokens).
#[cfg(any(feature = "consul", feature = "apollo"))]
pub fn plugin_http_server(
    app_state: Arc<AppState>,
    naming_service: Arc<dyn NamingServiceProvider>,
    plugin: Arc<dyn ProtocolAdapterPlugin>,
    address: String,
    port: u16,
) -> Result<Server, std::io::Error> {
    let rate_limit_config = app_state.configuration.rate_limit_config();
    let plugin_workers = plugin.http_workers();
    let keep_alive_secs = app_state.configuration.http_keep_alive_secs();
    let max_payload_size = app_state.configuration.max_payload_size();
    let max_json_size = app_state.configuration.max_json_size();
    let compression_enabled = app_state.configuration.http_compression_enabled();
    let client_request_timeout_secs = app_state.configuration.http_client_request_timeout_secs();
    let access_log_enabled = app_state.configuration.http_access_log_enabled();

    Ok(HttpServer::new(move || {
        App::new()
            .wrap(crate::middleware::http_tracing::access_log_layer(access_log_enabled))
            .wrap(
                DefaultHeaders::new()
                    .add(("X-Content-Type-Options", "nosniff"))
                    .add(("X-Frame-Options", "DENY"))
                    .add(("X-XSS-Protection", "1; mode=block"))
                    .add(("Cache-Control", "no-store"))
                    .add(("Referrer-Policy", "strict-origin-when-cross-origin"))
                    .add((
                        "Content-Security-Policy",
                        "default-src 'self'; script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' http: https: ws: wss:; worker-src 'self' blob:; frame-ancestors 'none'; base-uri 'self'; object-src 'none'",
                    ))
                    .add(("X-Download-Options", "noopen"))
                    .add(("X-Permitted-Cross-Domain-Policies", "none")),
            )
            // HTTP response compression (gzip, brotli, zstd)
            .wrap(Condition::new(compression_enabled, Compress::default()))
            .wrap(RateLimiter::new(rate_limit_config.clone()))
            .app_data(web::PayloadConfig::new(max_payload_size))
            .app_data(form_config(max_payload_size))
            .app_data(web::JsonConfig::default().limit(max_json_size))
            .app_data(web::Data::from(app_state.clone()))
            .app_data(web::Data::new(naming_service.clone()))
            .app_data(web::QueryConfig::default().error_handler(|err, _req| {
                let err_str = err.to_string();
                // For duplicate field errors (e.g., ?tag=a&tag=b), return empty result
                // Some protocols support multiple query params for AND-filtering
                if err_str.contains("duplicate field") {
                    actix_web::error::InternalError::from_response(
                        err,
                        actix_web::HttpResponse::Ok().json(Vec::<()>::new()),
                    )
                    .into()
                } else {
                    actix_web::error::InternalError::from_response(
                        err,
                        actix_web::HttpResponse::BadRequest()
                            .json(serde_json::json!({"error": err_str})),
                    )
                    .into()
                }
            }))
            // Delegate all app_data and routes to the protocol adapter plugin
            .configure(|cfg| plugin.configure(cfg))
    })
    .workers(plugin_workers)
    .keep_alive(std::time::Duration::from_secs(keep_alive_secs))
    .client_request_timeout(std::time::Duration::from_secs(client_request_timeout_secs))
    .bind((address, port))?
    .run())
}

/// Creates and binds the MCP Registry HTTP server.
///
/// The MCP Registry server implements the official MCP Registry OpenAPI spec
/// (`GET /v0/servers`, `GET /v0/servers/{id}`), exposing registered MCP servers
/// in the standardized format. It runs on a separate port (default 9080).
pub fn mcp_registry_server(
    mcp_registry: Arc<McpServerRegistry>,
    address: String,
    port: u16,
    access_log_enabled: bool,
) -> Result<Server, std::io::Error> {
    Ok(HttpServer::new(move || {
        App::new()
            .wrap(crate::middleware::http_tracing::access_log_layer(
                access_log_enabled,
            ))
            .app_data(registry_app_data(mcp_registry.clone()))
            .configure(configure_mcp_registry)
    })
    .bind((address, port))?
    .run())
}

/// AI services for MCP and A2A APIs.
#[derive(Clone)]
pub struct AIServices {
    /// `mcp_registry` field.
    pub mcp_registry: Arc<McpServerRegistry>,
    /// `agent_registry` field.
    pub agent_registry: Arc<AgentRegistry>,
    /// `mcp_service` field.
    pub mcp_service: Option<Arc<dyn batata_ai::McpServerService>>,
    /// `a2a_service` field.
    pub a2a_service: Option<Arc<dyn batata_ai::A2aAgentService>>,
    /// `endpoint_service` field.
    pub endpoint_service: Option<Arc<crate::service::ai::AiEndpointService>>,
    /// `watch_service` field.
    pub watch_service: Option<Arc<batata_ai::service::agent_watch::AgentHttpWatchService>>,
    /// `agent_rad_watch` field (Nacos 3.3.0 GA `radWatchV1` gRPC watch service).
    pub agent_rad_watch: Option<Arc<batata_ai::service::agent_rad_watch::AgentRadWatchService>>,
    /// `mcp_index` field.
    pub mcp_index: Option<Arc<crate::service::ai::McpServerIndex>>,
    /// `prompt_service` field.
    pub prompt_service: Option<Arc<batata_ai::PromptOperationService>>,
    /// `skill_service` field.
    pub skill_service: Option<Arc<dyn batata_ai::SkillService>>,
    /// `agentspec_service` field.
    pub agentspec_service: Option<Arc<dyn batata_ai::AgentSpecService>>,
    /// `pipeline_service` field.
    pub pipeline_service: Option<Arc<dyn batata_ai::PipelineService>>,
    /// `copilot_agent_manager` field.
    pub copilot_agent_manager: Option<Arc<batata_copilot::CopilotAgentManager>>,
    /// `copilot_services` field.
    pub copilot_services: Option<CopilotServices>,
}

/// Copilot service bundle (4 services)
#[derive(Clone)]
pub struct CopilotServices {
    /// `skill_generation` field.
    pub skill_generation: Arc<batata_copilot::service::SkillGenerationService>,
    /// `skill_optimization` field.
    pub skill_optimization: Arc<batata_copilot::service::SkillOptimizationService>,
    /// `prompt_optimization` field.
    pub prompt_optimization: Arc<batata_copilot::service::PromptOptimizationService>,
    /// `prompt_debug` field.
    pub prompt_debug: Arc<batata_copilot::service::PromptDebugService>,
}

impl AIServices {
    /// Creates AI service adapters with default in-memory registries (no persistence).
    pub fn new() -> Self {
        Self {
            mcp_registry: Arc::new(McpServerRegistry::new()),
            agent_registry: Arc::new(AgentRegistry::new()),
            mcp_service: None,
            a2a_service: None,
            endpoint_service: None,
            watch_service: None,
            agent_rad_watch: None,
            mcp_index: None,
            prompt_service: None,
            skill_service: None,
            agentspec_service: None,
            pipeline_service: None,
            copilot_agent_manager: None,
            copilot_services: None,
        }
    }

    /// Creates AI service adapters with config-backed persistence.
    ///
    /// `max_publications_per_client` caps how many Runtime Endpoint entries one
    /// publisher Client may own (`batata.ai.rad.max_publications_per_client`).
    pub fn with_persistence(
        persistence: Arc<dyn batata_persistence::PersistenceService>,
        naming_service: Arc<dyn NamingServiceProvider>,
        max_publications_per_client: usize,
    ) -> Self {
        let mcp_index = Arc::new(crate::service::ai::McpServerIndex::new());
        let mcp_service = Arc::new(crate::service::ai::McpServerOperationService::new(
            persistence.clone(),
            mcp_index.clone(),
        ));
        let prompt_service = Arc::new(batata_ai::PromptOperationService::new(persistence.clone()));
        let endpoint_service = Arc::new(
            crate::service::ai::AiEndpointService::with_publication_limit(
                naming_service,
                max_publications_per_client,
            ),
        );
        // Runtime endpoint reads go through Naming, so the agent service needs
        // the endpoint backend; without it `GET /runtime-endpoints` has nothing
        // to ask.
        let a2a_service = Arc::new(
            crate::service::ai::A2aServerOperationService::new(persistence.clone())
                .with_endpoint_service(endpoint_service.clone()),
        );
        // These three were left unset, which silently broke every Skill,
        // AgentSpec and Pipeline route: actix cannot extract a `web::Data` that
        // was never registered, so each request failed before reaching a
        // handler. Route tests did not catch it because they build their own
        // services.
        let skill_service = Arc::new(batata_ai::SkillOperationService::new(
            persistence.clone(),
            None,
            false,
        ));
        let agentspec_service = Arc::new(batata_ai::AgentSpecOperationService::new(
            persistence.clone(),
            None,
            false,
        ));
        let pipeline_service = Arc::new(
            batata_ai::service::pipeline_service::PipelineQueryService::new(persistence.clone()),
        );

        // Agent Watch long-poll: projects the same discovery result the `GET /`
        // handler serves and fingerprints it, so a client can long-poll for a
        // change. The projector reuses the live A2A + endpoint services.
        let a2a_trait: Arc<dyn batata_common::A2aAgentService> = a2a_service.clone();
        let watch_service = Arc::new(batata_ai::service::agent_watch::AgentHttpWatchService::new(
            Arc::new(batata_ai::service::agent_watch::DiscoveryProjector {
                a2a: a2a_trait,
                endpoint: Some(endpoint_service.clone()),
            }),
            batata_ai::service::agent_watch::WatchCapacityConfig::default(),
        ));
        watch_service.start();

        Self {
            mcp_registry: Arc::new(McpServerRegistry::new()),
            agent_registry: Arc::new(AgentRegistry::new()),
            mcp_service: Some(mcp_service),
            a2a_service: Some(a2a_service),
            endpoint_service: Some(endpoint_service),
            watch_service: Some(watch_service),
            agent_rad_watch: None,
            mcp_index: Some(mcp_index),
            prompt_service: Some(prompt_service),
            skill_service: Some(skill_service),
            agentspec_service: Some(agentspec_service),
            pipeline_service: Some(pipeline_service),
            copilot_agent_manager: None,
            copilot_services: None,
        }
    }

    /// Set the skill, agentspec, and pipeline services (uses PersistenceService trait)
    pub fn with_ai_resource_services(
        mut self,
        persistence: Arc<dyn batata_persistence::PersistenceService>,
        auth_plugin: Option<Arc<dyn batata_common::AuthPlugin>>,
        auth_enabled: bool,
    ) -> Self {
        self.skill_service = Some(Arc::new(batata_ai::SkillOperationService::new(
            persistence.clone(),
            auth_plugin.clone(),
            auth_enabled,
        )));
        self.agentspec_service = Some(Arc::new(batata_ai::AgentSpecOperationService::new(
            persistence.clone(),
            auth_plugin,
            auth_enabled,
        )));
        self.pipeline_service = Some(Arc::new(batata_ai::PipelineQueryService::new(persistence)));
        self
    }

    /// Set copilot services (uses PersistenceService for config storage)
    pub fn with_copilot(
        mut self,
        persistence: Arc<dyn batata_persistence::PersistenceService>,
    ) -> Self {
        let config_storage = batata_copilot::CopilotConfigStorage::new(persistence);
        let agent_manager = Arc::new(batata_copilot::CopilotAgentManager::new(config_storage));
        let copilot_services = CopilotServices {
            skill_generation: Arc::new(batata_copilot::service::SkillGenerationService::new(
                agent_manager.clone(),
            )),
            skill_optimization: Arc::new(batata_copilot::service::SkillOptimizationService::new(
                agent_manager.clone(),
            )),
            prompt_optimization: Arc::new(batata_copilot::service::PromptOptimizationService::new(
                agent_manager.clone(),
            )),
            prompt_debug: Arc::new(batata_copilot::service::PromptDebugService::new(
                agent_manager.clone(),
            )),
        };
        self.copilot_agent_manager = Some(agent_manager);
        self.copilot_services = Some(copilot_services);
        self
    }
}

impl Default for AIServices {
    fn default() -> Self {
        Self::new()
    }
}

/// Cloud services for Prometheus SD and K8s integration.
#[derive(Clone)]
pub struct CloudServices {
    /// `prometheus_sd` field.
    pub prometheus_sd: Arc<PrometheusServiceDiscovery>,
    /// `k8s_sync` field.
    pub k8s_sync: Arc<K8sServiceSync>,
}

impl CloudServices {
    /// Creates Cloud service adapters with default configuration.
    pub fn new() -> Self {
        Self {
            prometheus_sd: Arc::new(PrometheusServiceDiscovery::default()),
            k8s_sync: Arc::new(K8sServiceSync::default()),
        }
    }
}

impl Default for CloudServices {
    fn default() -> Self {
        Self::new()
    }
}

/// Creates and binds the main HTTP server.
///
/// The main server provides core Batata API endpoints (Nacos-compatible)
/// including config management, service discovery, AI capabilities,
/// cloud native integrations, and metrics.
/// Consul compatibility is served on a dedicated port.
#[allow(clippy::too_many_arguments)]
pub fn main_server(
    app_state: Arc<AppState>,
    naming_service: Arc<dyn NamingServiceProvider>,
    connection_manager: Arc<ConnectionManager>,
    config_change_notifier: Arc<batata_config::ConfigChangeNotifier>,
    ai_services: AIServices,
    distro_protocol: Option<Arc<DistroProtocol>>,
    encryption_service: Arc<batata_config::service::encryption::ConfigEncryptionService>,
    context_path: String,
    address: String,
    port: u16,
    server_registry: Option<Arc<batata_core::ServerRegistry>>,
    cluster_client_manager: Option<Arc<ClusterClientManager>>,
) -> Result<Server, std::io::Error> {
    // Create Cloud services
    let cloud_services = CloudServices::new();
    let rate_limit_config = app_state.configuration.rate_limit_config();
    let workers = app_state.configuration.http_workers();
    let keep_alive_secs = app_state.configuration.http_keep_alive_secs();
    let max_payload_size = app_state.configuration.max_payload_size();
    let max_json_size = app_state.configuration.max_json_size();
    let compression_enabled = app_state.configuration.http_compression_enabled();
    let access_log_enabled = app_state.configuration.http_access_log_enabled();
    let control_plugin = app_state.control_plugin.clone();

    // Initialize Prometheus metrics recorder (metrics crate integration)
    let prometheus_state = web::Data::new(PrometheusMetricsState::new());

    let server_status = app_state.server_status.clone();

    Ok(HttpServer::new(move || {
        let mut app = App::new()
            // HTTP metrics (outermost: captures total request time including all middleware)
            .wrap(crate::middleware::http_metrics::HttpMetrics)
            .wrap(crate::middleware::http_tracing::access_log_layer(access_log_enabled))
            .wrap(
                DefaultHeaders::new()
                    .add(("X-Content-Type-Options", "nosniff"))
                    .add(("X-Frame-Options", "DENY"))
                    .add(("X-XSS-Protection", "1; mode=block"))
                    .add(("Cache-Control", "no-store"))
                    .add(("Referrer-Policy", "strict-origin-when-cross-origin"))
                    .add((
                        "Content-Security-Policy",
                        "default-src 'self'; script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' http: https: ws: wss:; worker-src 'self' blob:; frame-ancestors 'none'; base-uri 'self'; object-src 'none'",
                    ))
                    .add(("X-Download-Options", "noopen"))
                    .add(("X-Permitted-Cross-Domain-Policies", "none")),
            )
            // HTTP response compression (gzip, brotli, zstd)
            .wrap(Condition::new(compression_enabled, Compress::default()))
            .wrap(TrafficReviseFilter::new(server_status.clone()))
            // Nacos `CircuitFilter` parity: config reads are rejected until this
            // node has joined the raft group (embedded cluster mode only).
            .wrap(ConfigStorageGate::new())
            .wrap(DistroFilter::new(distro_protocol.clone()))
            .wrap(TpsControlMiddleware::new(control_plugin.clone()))
            .wrap(RateLimiter::new(rate_limit_config.clone()))
            .wrap(Authentication)
            .app_data(web::PayloadConfig::new(max_payload_size))
            .app_data(form_config(max_payload_size))
            .app_data(web::JsonConfig::default().limit(max_json_size))
            .app_data(web::Data::from(app_state.clone()))
            .app_data(web::Data::new(naming_service.clone()));

        // Register both concrete ConnectionManager (for v2/v3 client handlers that need get_client)
        // and trait object (for handlers that only need trait methods like loader)
        let connection_manager_trait: Arc<dyn batata_core::ClientConnectionManager> =
            connection_manager.clone();
        app = app
            .app_data(web::Data::new(connection_manager.clone()))
            .app_data(web::Data::new(connection_manager_trait))
            // Config change notifier for long-polling listeners
            .app_data(web::Data::new(config_change_notifier.clone()))
            // AI services: concrete registries for direct API endpoints
            .app_data(web::Data::new(ai_services.mcp_registry.clone()))
            .app_data(web::Data::new(ai_services.agent_registry.clone()))
            // Cloud services (Prometheus SD, Kubernetes Sync)
            .app_data(web::Data::new(cloud_services.prometheus_sd.clone()))
            .app_data(web::Data::new(cloud_services.k8s_sync.clone()))
            // Prometheus metrics state (metrics crate integration)
            .app_data(prometheus_state.clone())
            // Config encryption service
            .app_data(web::Data::new(encryption_service.clone()));

        // Server registry for per-server health aggregation (optional)
        if let Some(ref reg) = server_registry {
            app = app.app_data(web::Data::new(reg.clone()));
        }

        // Cluster client manager for inter-node gRPC requests (cluster mode only).
        // Consumed by admin endpoints that need peer metrics, e.g. loader.rs
        // fetching `ServerLoaderInfoRequest` from every cluster member.
        if let Some(ref ccm) = cluster_client_manager {
            app = app.app_data(web::Data::new(ccm.clone()));
        }

        // AI services: always provide trait objects (config-backed or registry fallback)
        {
            let mcp_svc: Arc<dyn batata_common::McpServerService> = ai_services
                .mcp_service
                .clone()
                .unwrap_or_else(|| ai_services.mcp_registry.clone());
            app = app.app_data(web::Data::new(mcp_svc));
            let a2a_svc: Arc<dyn batata_common::A2aAgentService> = ai_services
                .a2a_service
                .clone()
                .unwrap_or_else(|| ai_services.agent_registry.clone());
            app = app.app_data(web::Data::new(a2a_svc));
        }

        // Inject distro protocol for cluster data synchronization (cluster mode only)
        if let Some(ref distro) = distro_protocol {
            app = app.app_data(web::Data::new(distro.clone()));
        }
        if let Some(ref svc) = ai_services.endpoint_service {
            app = app.app_data(web::Data::new(svc.clone()));
        }
        if let Some(ref svc) = ai_services.watch_service {
            app = app.app_data(web::Data::new(svc.clone()));
        }
        if let Some(ref svc) = ai_services.prompt_service {
            app = app.app_data(web::Data::new(svc.clone()));
            // The console layer reaches prompts through the trait, since
            // `batata-console` cannot depend on `batata-ai`.
            let prompt_svc: Arc<dyn batata_common::PromptService> = svc.clone();
            app = app.app_data(web::Data::new(prompt_svc));
        }
        if let Some(ref svc) = ai_services.skill_service {
            app = app.app_data(web::Data::new(svc.clone()));
        }
        if let Some(ref svc) = ai_services.agentspec_service {
            app = app.app_data(web::Data::new(svc.clone()));
        }
        if let Some(ref svc) = ai_services.pipeline_service {
            app = app.app_data(web::Data::new(svc.clone()));
        }

        app.service(
            web::scope(&context_path)
                // Auth routes (needed for SDK authentication)
                // Include both V1 and V3 auth routes for backward compatibility
                .service(auth::v3::route::routes())
                .service(auth::v3::route::v1_routes())
                .service(auth::v3::route::oidc_v1_routes())
                // V2 Open API routes (config, naming, cluster only)
                .service(config_routes())
                .service(naming_routes())
                .service(cluster_routes())
                // V3 Console API routes (non-AI from batata-console + AI from server)
                .service(
                    web::scope("/v3/console")
                        .configure(batata_console::configure_v3_console_routes)
                        .service(console_mcp::routes())
                        .service(console_a2a::routes())
                        .service(console_agent::routes())
                        .service(console_plugin::routes())
                        .service(console_skill::routes())
                        .service(console_agentspec::routes())
                        .service(console_prompt::routes())
                        .service(console_pipeline::routes())
                        .service(batata_copilot::copilot_console_routes()),
                )
                // V3 Admin API routes
                .service(v3_admin_routes())
                // V3 Client API routes
                .service(v3_client_routes()),
        )
        // Skills Registry (.well-known discovery protocol)
        .service(batata_ai::skills_registry_routes())
        // Cloud Native Integration API routes (Prometheus SD, Kubernetes Sync)
        .configure(configure_prometheus)
        .configure(configure_kubernetes)
        // On-demand CPU flamegraph endpoints (/debug/pprof/flamegraph).
        // Gated by the `pprof` feature; enable the server build with `--features pprof`.
        // The closure keeps the actix `App` builder chain valid while only referencing
        // the (feature-gated) pprof module when the feature is actually enabled.
        .configure(|_cfg| {
            #[cfg(feature = "pprof")]
            crate::startup::pprof::configure_pprof(_cfg);
        })
        // Prometheus metrics endpoint at /metrics (standard path, hand-rolled)
        .service(batata_console::v3::metrics::routes())
        // Prometheus metrics endpoint at /prometheus (metrics crate integration)
        .route("/prometheus", web::get().to(prometheus_metrics))
        // Kubernetes-compatible health endpoints
        .service(health_routes())
    })
    .workers(workers)
    .keep_alive(std::time::Duration::from_secs(keep_alive_secs))
    .bind((address, port))?
    .run())
}

/// Kubernetes-compatible health endpoints, mounted on the main server.
///
/// Kept as a single function so `main_server` and `tests/health_routes.rs`
/// share one wiring: the handlers extract `web::Data<AppState>`, and the
/// servers register `web::Data::from(app_state)` — on an `Arc<AppState>` that
/// yields `Data<AppState>`. Declaring the handlers as
/// `web::Data<Arc<AppState>>` instead would extract a type nobody registers
/// and turn every probe into a 500.
pub fn health_routes() -> actix_web::Scope {
    web::scope("")
        .route("/health/liveness", web::get().to(health_liveness))
        .route("/health/readiness", web::get().to(health_readiness))
}

/// Kubernetes liveness probe endpoint.
/// Returns 200 if the process is alive and the HTTP server is serving.
async fn health_liveness() -> HttpResponse {
    HttpResponse::Ok().json(serde_json::json!({"status": "UP"}))
}

/// Kubernetes readiness probe endpoint.
/// Returns 200 if the server is ready to accept traffic (DB connected, services initialized).
async fn health_readiness(app_state: web::Data<AppState>) -> HttpResponse {
    // Check if persistence service is available and healthy
    if let Some(ref persistence) = app_state.persistence {
        match persistence.health_check().await {
            Ok(_) => {}
            Err(e) => {
                return HttpResponse::ServiceUnavailable().json(serde_json::json!({
                    "status": "DOWN",
                    "reason": format!("Database health check failed: {}", e),
                }));
            }
        }
    }

    HttpResponse::Ok().json(serde_json::json!({"status": "UP"}))
}

/// Serves the packaged Batata UI (batata-ui build output) with SPA fallback.
///
/// Static asset requests are served directly from the configured UI directory;
/// any other request (history-mode client routes) resolves to `index.html`.
pub async fn serve_ui(req: HttpRequest, ui: web::Data<UiState>) -> HttpResponse {
    // Only browser navigation (GET/HEAD) receives the SPA fallback.
    if req.method() != Method::GET && req.method() != Method::HEAD {
        return HttpResponse::NotFound().finish();
    }
    let path = req.path().trim_start_matches('/');
    // Do not shadow API endpoints with the SPA fallback.
    for prefix in ["v1/", "v2/", "v3/", "nacos/"] {
        if path.starts_with(prefix) {
            return HttpResponse::NotFound().finish();
        }
    }
    // Gateway prefixes fail closed with 404 when the gateway is disabled,
    // instead of answering an API request with the SPA shell (HTML 200).
    if console_gateway::is_gateway_path(path) {
        return HttpResponse::NotFound().finish();
    }
    let base = Path::new(&ui.dir);
    // Resolve the requested file; guard against path traversal.
    let requested = if path.is_empty() {
        None
    } else {
        let candidate = base.join(path);
        if candidate.starts_with(base) && candidate.is_file() {
            Some(candidate)
        } else {
            None
        }
    };

    let file = match requested {
        Some(f) => f,
        None => base.join("index.html"),
    };

    match actix_files::NamedFile::open(&file) {
        Ok(nf) => nf.into_response(&req),
        Err(_) => HttpResponse::NotFound().body("Not Found"),
    }
}

/// UI serving state shared by the SPA fallback handler.
#[derive(Clone)]
pub struct UiState {
    /// `dir` field.
    pub dir: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::{http::StatusCode, post, test};

    #[post("/config")]
    async fn submit(form: web::Form<std::collections::HashMap<String, String>>) -> HttpResponse {
        let content = form.get("content").cloned().unwrap_or_default();
        HttpResponse::Ok().body(content)
    }

    #[actix_web::test]
    async fn form_config_allows_upstream_64kib_config_publish() {
        let limit = 10 * 1024 * 1024;
        let app = test::init_service(
            App::new()
                .app_data(web::PayloadConfig::new(limit))
                .app_data(form_config(limit))
                .service(submit),
        )
        .await;
        let content = "x".repeat(64 * 1024);
        let body = serde_urlencoded::to_string([
            ("dataId", "scale-cfg.properties"),
            ("content", content.as_str()),
        ])
        .unwrap();
        let req = test::TestRequest::post()
            .uri("/config")
            .insert_header(("content-type", "application/x-www-form-urlencoded"))
            .set_payload(body)
            .to_request();
        let resp = test::call_service(&app, req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let got = test::read_body(resp).await;
        assert_eq!(got.len(), content.len());
    }
}
