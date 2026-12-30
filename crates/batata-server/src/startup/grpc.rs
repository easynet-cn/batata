//! gRPC server setup and handler registration module.

use std::sync::Arc;
use std::time::Duration;

use dashmap::DashMap;
use tonic::service::InterceptorLayer;
use tower::ServiceBuilder;
use tracing::{info, warn};

use batata_ai::service::agent_rad_watch::AgentRadWatchService;
use batata_api::model::Member;
use batata_consistency::RaftNode;
use batata_core::{
    GrpcAuthRoleProvider, GrpcAuthService, GrpcPermissionInfo, GrpcRoleInfo,
    service::{
        cluster_client::{ClusterClientConfig, ClusterClientManager},
        distro::{DistroConfig, DistroProtocol},
        remote::{ConnectionManager, context_interceptor},
    },
};
use batata_naming::handler::distro::NamingInstanceDistroHandler;
use batata_persistence::PersistenceService;

use crate::model::tls::validate_tls_config;
use crate::startup::AIServices;

use crate::{
    api::grpc::{bi_request_stream_server::BiRequestStreamServer, request_server::RequestServer},
    model::common::AppState,
    service::{
        ai_handler::{
            AgentDiscoveryRpcHandler, AgentEndpointDeregisterRpcHandler, AgentEndpointHandler,
            AgentEndpointRegisterRpcHandler, AgentPublishRpcHandler, AgentSearchRpcHandler,
            AgentSubscribeRpcHandler, AgentUnsubscribeRpcHandler, McpServerEndpointHandler,
            QueryAgentCardHandler, QueryMcpServerHandler, QueryPromptHandler,
            ReleaseAgentCardHandler, ReleaseMcpServerHandler,
        },
        cluster_handler::{
            MemberReportHandler, PluginAvailabilityHandler, PluginAvailabilityProvider,
        },
        config_fuzzy_watch::ConfigFuzzyWatchManager,
        config_handler::{
            ClientConfigMetricHandler, ConfigBatchListenHandler, ConfigChangeClusterSyncHandler,
            ConfigChangeNotifyHandler, ConfigFuzzyWatchChangeNotifyHandler,
            ConfigFuzzyWatchHandler, ConfigFuzzyWatchSyncHandler, ConfigPublishHandler,
            ConfigQueryHandler, ConfigRemoveHandler,
        },
        distro_handler::{
            DistroDataBatchSyncHandler, DistroDataSnapshotHandler, DistroDataSyncHandler,
            DistroDataVerifyHandler,
        },
        handler::{
            ClientDetectionHandler, ConnectResetHandler, ConnectionSetupHandler,
            HealthCheckHandler, PushAckHandler, ServerCheckHandler, ServerLoaderInfoHandler,
            ServerReloadHandler, SetupAckHandler,
        },
        lock::LockService,
        lock_handler::LockOperationHandler,
        naming::NamingService,
        naming_fuzzy_watch::NamingFuzzyWatchManager,
        naming_handler::{
            BatchInstanceRequestHandler, InstanceRequestHandler,
            NamingFuzzyWatchChangeNotifyHandler, NamingFuzzyWatchHandler,
            NamingFuzzyWatchSyncHandler, NotifySubscriberHandler, PersistentInstanceRequestHandler,
            ServiceListRequestHandler, ServiceQueryRequestHandler, SubscribeServiceRequestHandler,
        },
        rpc::{GrpcBiRequestStreamService, GrpcRequestService, HandlerRegistry},
    },
};

/// Result of joining one listener task.
#[derive(Debug, PartialEq, Eq)]
enum GrpcJoinOutcome {
    /// The listener future completed (or had already panicked); no live task.
    Finished,
    /// The listener was explicitly aborted and the abort was joined.
    ForcedAbort,
    /// The task did not yield even to `abort()`; the caller keeps the handle.
    StillRunning,
}

/// Grace period for joining a task after requesting `abort()`. Abort is
/// cooperative; joining is what proves the listener future (and its bound
/// port) was actually dropped instead of silently detached.
const ABORT_JOIN_GRACE: Duration = Duration::from_secs(1);

/// Join one gRPC listener with a caller-supplied remaining budget. On timeout
/// the listener is aborted and joined so shutdown never leaves a live detached
/// listener behind. The outcome tells the caller whether it may publish
/// `Stopped` or must keep ownership for a later retry.
async fn join_grpc_task(
    name: &'static str,
    handle: &mut tokio::task::JoinHandle<()>,
    remaining: Duration,
) -> GrpcJoinOutcome {
    match tokio::time::timeout(remaining, &mut *handle).await {
        Ok(Ok(())) => {
            info!("{} server task stopped", name);
            GrpcJoinOutcome::Finished
        }
        Ok(Err(error)) if error.is_cancelled() => {
            info!("{} server task already aborted", name);
            GrpcJoinOutcome::ForcedAbort
        }
        Ok(Err(error)) => {
            warn!(error = %error, "{} server task panicked", name);
            GrpcJoinOutcome::Finished
        }
        Err(_) => {
            warn!(
                "{} server task did not stop before the drain deadline; aborting",
                name
            );
            handle.abort();
            match tokio::time::timeout(ABORT_JOIN_GRACE, &mut *handle).await {
                Ok(Ok(())) | Ok(Err(_)) => {
                    info!("{} server task aborted", name);
                    GrpcJoinOutcome::ForcedAbort
                }
                Err(_) => {
                    warn!("{} server task did not yield to abort", name);
                    GrpcJoinOutcome::StillRunning
                }
            }
        }
    }
}

/// Publish `Stopped` only when the listener is really gone. If it ignored
/// abort, retain the handle in its slot instead of detaching a live listener.
fn finish_listener(
    name: &'static str,
    handle: tokio::task::JoinHandle<()>,
    outcome: GrpcJoinOutcome,
    slot: &mut Option<tokio::task::JoinHandle<()>>,
    state: &batata_core::ServerStateTracker,
) {
    if outcome == GrpcJoinOutcome::StillRunning {
        warn!(
            "{} server state stays Draining: task did not exit after abort",
            name
        );
        *slot = Some(handle);
        return;
    }
    drop(handle);
    state.set_stopped();
}

/// gRPC server configuration and state.
pub struct GrpcServers {
    /// Handle for the SDK gRPC server task. Taken and joined on shutdown.
    sdk_server: Option<tokio::task::JoinHandle<()>>,
    /// Handle for the cluster gRPC server task. Taken and joined on shutdown.
    cluster_server: Option<tokio::task::JoinHandle<()>>,
    /// Handle for the Raft gRPC server task (only in distributed embedded mode).
    raft_server: Option<tokio::task::JoinHandle<()>>,
    /// Shutdown signal sender — dropping or sending signals graceful stop.
    shutdown_tx: tokio::sync::watch::Sender<bool>,
    /// Per-server state trackers for health aggregation.
    pub sdk_state: batata_core::ServerStateTracker,
    /// `cluster_state` field.
    pub cluster_state: batata_core::ServerStateTracker,
    /// `raft_state` field.
    pub raft_state: batata_core::ServerStateTracker,
    /// The naming service used by handlers.
    naming_service: Arc<NamingService>,
    /// The connection manager for tracking client connections.
    connection_manager: Arc<ConnectionManager>,
    /// The distro protocol for cluster data synchronization.
    distro_protocol: Arc<DistroProtocol>,
    /// The cluster client manager for inter-node communication.
    cluster_client_manager: Option<Arc<ClusterClientManager>>,
    /// Config change notifier for long-polling HTTP listeners.
    config_change_notifier: Arc<batata_config::ConfigChangeNotifier>,
    /// Handler registry for dynamic handler registration (e.g., plugin handlers).
    handler_registry: Arc<HandlerRegistry>,
}

impl GrpcServers {
    /// Signal all gRPC servers to stop and join their tasks within `timeout`.
    ///
    /// The watch signal drives `serve_with_shutdown()` so in-flight RPCs get a
    /// chance to finish. Joining the handles is what makes the drain
    /// state-based: `Stopped` is only published after the listener task has
    /// actually exited, or after the bounded timeout has elapsed.
    pub async fn shutdown(&mut self, timeout: Duration) {
        self.sdk_state.set_draining();
        self.cluster_state.set_draining();
        self.raft_state.set_draining();
        let _ = self.shutdown_tx.send(true);

        // One overall deadline, but a fresh remaining budget per listener: a
        // stuck SDK listener cannot consume the cluster/Raft drain windows.
        let deadline = std::time::Instant::now() + timeout;

        if let Some(mut handle) = self.sdk_server.take() {
            let outcome = join_grpc_task(
                "SDK gRPC",
                &mut handle,
                deadline.saturating_duration_since(std::time::Instant::now()),
            )
            .await;
            finish_listener(
                "SDK gRPC",
                handle,
                outcome,
                &mut self.sdk_server,
                &self.sdk_state,
            );
        }

        if let Some(mut handle) = self.cluster_server.take() {
            let outcome = join_grpc_task(
                "cluster gRPC",
                &mut handle,
                deadline.saturating_duration_since(std::time::Instant::now()),
            )
            .await;
            finish_listener(
                "cluster gRPC",
                handle,
                outcome,
                &mut self.cluster_server,
                &self.cluster_state,
            );
        }

        if let Some(mut handle) = self.raft_server.take() {
            let outcome = join_grpc_task(
                "Raft gRPC",
                &mut handle,
                deadline.saturating_duration_since(std::time::Instant::now()),
            )
            .await;
            finish_listener(
                "Raft gRPC",
                handle,
                outcome,
                &mut self.raft_server,
                &self.raft_state,
            );
        }
    }

    /// Get naming service as trait object for HTTP consumers.
    pub fn naming_provider(&self) -> Arc<dyn batata_api::naming::NamingServiceProvider> {
        self.naming_service.clone()
    }

    /// Get concrete naming service (for internal components that need it).
    pub fn naming_service(&self) -> &Arc<NamingService> {
        &self.naming_service
    }

    /// Get connection manager reference.
    pub fn connection_manager(&self) -> &Arc<ConnectionManager> {
        &self.connection_manager
    }

    /// Get distro protocol reference.
    pub fn distro_protocol(&self) -> &Arc<DistroProtocol> {
        &self.distro_protocol
    }

    /// Get cluster client manager reference.
    pub fn cluster_client_manager(&self) -> &Option<Arc<ClusterClientManager>> {
        &self.cluster_client_manager
    }

    /// Get config change notifier reference.
    pub fn config_change_notifier(&self) -> &Arc<batata_config::ConfigChangeNotifier> {
        &self.config_change_notifier
    }

    /// Get handler registry for dynamic handler registration (e.g., plugin handlers).
    pub fn handler_registry(&self) -> &Arc<HandlerRegistry> {
        &self.handler_registry
    }
}

/// Registers all internal handlers (health check, connection setup, etc.).
fn register_internal_handlers(
    registry: &mut HandlerRegistry,
    connection_manager: Arc<ConnectionManager>,
) {
    registry.register_handler(Arc::new(HealthCheckHandler {}));
    registry.register_handler(Arc::new(ServerCheckHandler {}));
    registry.register_handler(Arc::new(ConnectionSetupHandler {}));
    registry.register_handler(Arc::new(ClientDetectionHandler {}));
    registry.register_handler(Arc::new(ServerLoaderInfoHandler {
        connection_manager: connection_manager as Arc<dyn batata_core::ClientConnectionManager>,
    }));
    // ServerReloadHandler with config path
    let config_path = std::env::current_dir()
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
        .join("conf/application.yml")
        .to_string_lossy()
        .to_string();
    registry.register_handler(Arc::new(ServerReloadHandler { config_path }));
    registry.register_handler(Arc::new(ConnectResetHandler {}));
    registry.register_handler(Arc::new(SetupAckHandler {}));
    registry.register_handler(Arc::new(PushAckHandler {}));
}

/// Registers all config handlers.
fn register_config_handlers(
    registry: &mut HandlerRegistry,
    app_state: Arc<AppState>,
    fuzzy_watch_manager: Arc<ConfigFuzzyWatchManager>,
    connection_manager: Arc<ConnectionManager>,
    cluster_client_manager: Option<Arc<ClusterClientManager>>,
    config_change_notifier: Arc<batata_config::ConfigChangeNotifier>,
) {
    let connection_manager: Arc<dyn batata_core::ClientConnectionManager> = connection_manager;
    registry.register_handler(Arc::new(ConfigQueryHandler {
        app_state: app_state.clone(),
    }));
    registry.register_handler(Arc::new(ConfigPublishHandler {
        app_state: app_state.clone(),
        fuzzy_watch_manager: fuzzy_watch_manager.clone(),
        connection_manager: connection_manager.clone(),
        cluster_client_manager: cluster_client_manager.clone(),
        config_change_notifier: config_change_notifier.clone(),
    }));
    registry.register_handler(Arc::new(ConfigRemoveHandler {
        app_state: app_state.clone(),
        fuzzy_watch_manager: fuzzy_watch_manager.clone(),
        connection_manager: connection_manager.clone(),
        cluster_client_manager,
        config_change_notifier: config_change_notifier.clone(),
    }));
    registry.register_handler(Arc::new(ConfigBatchListenHandler {
        app_state: app_state.clone(),
    }));
    registry.register_handler(Arc::new(ConfigChangeNotifyHandler {
        app_state: app_state.clone(),
    }));
    registry.register_handler(Arc::new(ConfigChangeClusterSyncHandler {
        app_state: app_state.clone(),
        fuzzy_watch_manager: fuzzy_watch_manager.clone(),
        connection_manager: connection_manager.clone(),
        config_change_notifier: config_change_notifier.clone(),
    }));
    registry.register_handler(Arc::new(ConfigFuzzyWatchHandler {
        app_state: app_state.clone(),
        fuzzy_watch_manager: fuzzy_watch_manager.clone(),
        connection_manager: connection_manager.clone(),
    }));
    registry.register_handler(Arc::new(ConfigFuzzyWatchChangeNotifyHandler {
        app_state: app_state.clone(),
    }));
    registry.register_handler(Arc::new(ConfigFuzzyWatchSyncHandler {
        app_state: app_state.clone(),
        fuzzy_watch_manager: fuzzy_watch_manager.clone(),
    }));
    registry.register_handler(Arc::new(ClientConfigMetricHandler {
        app_state,
        fuzzy_watch_manager,
    }));
}

/// Registers all naming handlers.
fn register_naming_handlers(
    registry: &mut HandlerRegistry,
    naming_service: Arc<NamingService>,
    naming_fuzzy_watch_manager: Arc<NamingFuzzyWatchManager>,
    connection_manager: Arc<ConnectionManager>,
    distro_protocol: Option<Arc<DistroProtocol>>,
    raft_node: Option<Arc<RaftNode>>,
    client_op_proxy: Arc<batata_naming::service::ClientOperationServiceProxy>,
) {
    let naming_service: Arc<dyn batata_api::naming::NamingServiceProvider> = naming_service;
    registry.register_handler(Arc::new(InstanceRequestHandler {
        naming_service: naming_service.clone(),
        naming_fuzzy_watch_manager: naming_fuzzy_watch_manager.clone(),
        connection_manager: connection_manager.clone(),
        distro_protocol: distro_protocol.clone(),
        client_op_proxy: Some(client_op_proxy.clone()),
    }));
    registry.register_handler(Arc::new(BatchInstanceRequestHandler {
        naming_service: naming_service.clone(),
        connection_manager: connection_manager.clone(),
        distro_protocol,
    }));
    registry.register_handler(Arc::new(ServiceListRequestHandler {
        naming_service: naming_service.clone(),
    }));
    registry.register_handler(Arc::new(ServiceQueryRequestHandler {
        naming_service: naming_service.clone(),
    }));
    registry.register_handler(Arc::new(SubscribeServiceRequestHandler::new(
        naming_service.clone(),
        connection_manager.clone(),
    )));
    registry.register_handler(Arc::new(PersistentInstanceRequestHandler {
        naming_service: naming_service.clone(),
        connection_manager: connection_manager.clone(),
        raft_node,
    }));
    registry.register_handler(Arc::new(NotifySubscriberHandler {
        naming_service: naming_service.clone(),
    }));
    registry.register_handler(Arc::new(NamingFuzzyWatchHandler {
        naming_service: naming_service.clone(),
        naming_fuzzy_watch_manager: naming_fuzzy_watch_manager.clone(),
        connection_manager: connection_manager.clone(),
    }));
    registry.register_handler(Arc::new(NamingFuzzyWatchChangeNotifyHandler {
        naming_service: naming_service.clone(),
        naming_fuzzy_watch_manager: naming_fuzzy_watch_manager.clone(),
    }));
    registry.register_handler(Arc::new(NamingFuzzyWatchSyncHandler {
        naming_service,
        naming_fuzzy_watch_manager,
        connection_manager,
    }));
}

/// Registers all distro protocol handlers.
fn register_distro_handlers(registry: &mut HandlerRegistry, distro_protocol: Arc<DistroProtocol>) {
    registry.register_handler(Arc::new(DistroDataSyncHandler {
        distro_protocol: distro_protocol.clone(),
    }));
    registry.register_handler(Arc::new(DistroDataVerifyHandler {
        distro_protocol: distro_protocol.clone(),
    }));
    registry.register_handler(Arc::new(DistroDataBatchSyncHandler {
        distro_protocol: distro_protocol.clone(),
    }));
    registry.register_handler(Arc::new(DistroDataSnapshotHandler { distro_protocol }));
}

/// Registers the cluster member report handler and plugin availability handler.
fn register_cluster_handlers(
    registry: &mut HandlerRegistry,
    server_member_manager: &Option<Arc<batata_core::cluster::ServerMemberManager>>,
    app_state: &Arc<AppState>,
) {
    if let Some(member_manager) = server_member_manager {
        registry.register_handler(Arc::new(MemberReportHandler {
            member_manager: member_manager.clone(),
        }));
    }

    // Auth cache invalidation handler — receives cache eviction requests from peers
    registry.register_handler(Arc::new(
        batata_core::handler::auth_cache::AuthCacheInvalidateHandler {
            invalidator: Arc::new(AuthCacheInvalidatorImpl),
        },
    ));

    // Plugin availability handler — answers plugin availability queries from peers
    let provider = Arc::new(PluginAvailabilityProviderImpl {
        app_state: app_state.clone(),
    });
    registry.register_handler(Arc::new(PluginAvailabilityHandler { provider }));
}

/// Concrete implementation of AuthCacheInvalidator that calls batata_auth functions.
/// Lives in batata-server because this is the only crate that depends on both
/// batata-core (trait definition) and batata-auth (cache functions).
///
/// Every branch uses the `*_local` invalidation variants: this runs on the node
/// that *received* the eviction, and notifying the peers back would bounce the
/// same request around the cluster forever.
struct AuthCacheInvalidatorImpl;

impl batata_core::handler::auth_cache::AuthCacheInvalidator for AuthCacheInvalidatorImpl {
    fn invalidate(&self, invalidate_type: &str, target: &str) {
        match invalidate_type {
            "role" => {
                batata_auth::service::role::invalidate_roles_cache(target);
                batata_auth::service::permission::invalidate_permissions_cache_for_role(target);
                // The RBAC cache keys permissions by role, same as the branch above.
                batata_auth::service::rbac_cache::invalidate_role_local(target);
            }
            "permission" => {
                batata_auth::service::permission::invalidate_permissions_cache_for_role(target);
                batata_auth::service::rbac_cache::invalidate_role_local(target);
            }
            "token" => {
                batata_auth::service::auth::invalidate_token(target);
            }
            "user" => {
                batata_auth::service::role::invalidate_roles_cache(target);
                batata_auth::service::rbac_cache::invalidate_user_local(target);
                batata_core::service::grpc_auth::GrpcAuthService::invalidate_cache_for_user(target);
            }
            "all" => {
                batata_auth::service::auth::clear_token_cache();
                batata_auth::service::role::invalidate_all_roles_cache();
                batata_auth::service::permission::invalidate_all_permissions_cache();
                batata_auth::service::rbac_cache::invalidate_all_users_local();
                batata_core::service::grpc_auth::GrpcAuthService::clear_cache();
            }
            other => {
                tracing::warn!("Unknown auth cache invalidation type: {}", other);
            }
        }
    }
}

/// Concrete implementation of PluginAvailabilityProvider.
///
/// Lives in batata-server because this is where `AppState` (with configuration
/// and plugin manager) is available. Mirrors the built-in plugin list exposed
/// by the console `/v3/console/plugin/list` endpoint, plus any registered
/// protocol adapters from the plugin manager.
struct PluginAvailabilityProviderImpl {
    app_state: Arc<AppState>,
}

impl PluginAvailabilityProvider for PluginAvailabilityProviderImpl {
    fn plugin_availability(&self) -> std::collections::HashMap<String, bool> {
        let mut map = std::collections::HashMap::new();

        // Built-in auth plugin
        map.insert(
            "auth:nacos".to_string(),
            self.app_state.configuration.auth_enabled(),
        );

        // Built-in config-encryption plugin (always available)
        map.insert("config-encryption:default".to_string(), true);

        // Control plugin (only if initialized)
        if self.app_state.control_plugin.is_some() {
            map.insert("control:default".to_string(), true);
        }

        // Protocol adapters registered via PluginManager
        if let Some(ref pm) = self.app_state.plugin_manager {
            for adapter in pm.protocol_adapters() {
                let plugin_id = format!("protocol:{}", adapter.protocol());
                map.insert(plugin_id, adapter.is_enabled());
            }
        }

        map
    }
}

/// Registers the lock operation handler.
///
/// When `raft_node` is supplied, lock writes are routed through Raft
/// consensus (CP lock, the mode Nacos SDKs expect for compatibility). In standalone mode
/// `raft_node` is `None` and the handler falls back to the in-memory
/// `LockService` — locks are then single-node and lost on restart.
fn register_lock_handlers(
    registry: &mut HandlerRegistry,
    lock_service: Arc<LockService>,
    auth_service: Arc<GrpcAuthService>,
    raft_node: Option<Arc<RaftNode>>,
) {
    registry.register_handler(Arc::new(LockOperationHandler {
        lock_service,
        auth_service,
        raft_node,
        fence_counter: Arc::new(std::sync::atomic::AtomicU64::new(1)),
    }));
}

/// Registers all AI handlers (MCP + A2A).
fn register_ai_handlers(
    registry: &mut HandlerRegistry,
    ai_services: &mut AIServices,
    connection_manager: &Arc<ConnectionManager>,
) {
    registry.register_handler(Arc::new(McpServerEndpointHandler {
        mcp_registry: ai_services.mcp_registry.clone(),
        mcp_service: ai_services.mcp_service.clone(),
        endpoint_service: ai_services.endpoint_service.clone(),
    }));
    registry.register_handler(Arc::new(QueryMcpServerHandler {
        mcp_registry: ai_services.mcp_registry.clone(),
        mcp_service: ai_services.mcp_service.clone(),
    }));
    registry.register_handler(Arc::new(ReleaseMcpServerHandler {
        mcp_registry: ai_services.mcp_registry.clone(),
        mcp_service: ai_services.mcp_service.clone(),
    }));
    registry.register_handler(Arc::new(AgentEndpointHandler {
        agent_registry: ai_services.agent_registry.clone(),
        a2a_service: ai_services.a2a_service.clone(),
        endpoint_service: ai_services.endpoint_service.clone(),
    }));
    registry.register_handler(Arc::new(QueryAgentCardHandler {
        agent_registry: ai_services.agent_registry.clone(),
        a2a_service: ai_services.a2a_service.clone(),
    }));
    registry.register_handler(Arc::new(ReleaseAgentCardHandler {
        agent_registry: ai_services.agent_registry.clone(),
        a2a_service: ai_services.a2a_service.clone(),
    }));

    // AI-RAD: Agent Search, Discovery, Endpoint Register/Deregister
    registry.register_handler(Arc::new(AgentSearchRpcHandler {
        agent_registry: ai_services.agent_registry.clone(),
        a2a_service: ai_services.a2a_service.clone(),
    }));
    registry.register_handler(Arc::new(AgentDiscoveryRpcHandler {
        agent_registry: ai_services.agent_registry.clone(),
        a2a_service: ai_services.a2a_service.clone(),
        endpoint_service: ai_services.endpoint_service.clone(),
    }));
    registry.register_handler(Arc::new(AgentEndpointRegisterRpcHandler {
        agent_registry: ai_services.agent_registry.clone(),
        endpoint_service: ai_services.endpoint_service.clone(),
    }));
    registry.register_handler(Arc::new(AgentEndpointDeregisterRpcHandler {
        agent_registry: ai_services.agent_registry.clone(),
        a2a_service: ai_services.a2a_service.clone(),
        endpoint_service: ai_services.endpoint_service.clone(),
    }));

    // AI-RAD: Agent Publish / Subscribe / Unsubscribe (GA `radV1` / `radWatchV1`).
    // The watch service is constructed here because it needs the gRPC
    // `ConnectionManager` to push refresh hints. It is stored on `AIServices`
    // so a later disconnect hook could prune connection-owned watches.
    let rad_watch = ai_services.a2a_service.as_ref().map(|a2a| {
        Arc::new(AgentRadWatchService::new(
            a2a.clone(),
            connection_manager.clone(),
        ))
    });
    ai_services.agent_rad_watch = rad_watch.clone();

    if let Some(ref rad_watch) = rad_watch {
        registry.register_handler(Arc::new(AgentPublishRpcHandler {
            a2a_service: ai_services.a2a_service.clone(),
        }));
        registry.register_handler(Arc::new(AgentSubscribeRpcHandler {
            rad_watch: rad_watch.clone(),
        }));
        registry.register_handler(Arc::new(AgentUnsubscribeRpcHandler {
            rad_watch: rad_watch.clone(),
        }));
    } else {
        warn!("AI agent service unavailable; RAD publish/subscribe handlers not registered");
    }

    // Prompt handler
    if let Some(ref prompt_service) = ai_services.prompt_service {
        registry.register_handler(Arc::new(QueryPromptHandler {
            prompt_service: prompt_service.clone(),
        }));
    }
}

/// Creates and initializes the Distro protocol with the naming service handler.
fn create_distro_protocol(
    local_address: &str,
    naming_service: Arc<batata_naming::NamingService>,
    members: Arc<DashMap<String, Member>>,
    cluster_client_manager: Arc<ClusterClientManager>,
    distro_config: DistroConfig,
    connection_manager: Arc<ConnectionManager>,
) -> Arc<DistroProtocol> {
    let distro_protocol = DistroProtocol::new(
        local_address.to_string(),
        distro_config,
        cluster_client_manager,
        members,
    );

    // Create and register naming instance handler. It gets the connection
    // manager so that instances replicated from peers are also pushed to the
    // subscribers connected to this node (otherwise their SDK cache would
    // never see the cross-node instances).
    let naming_handler = NamingInstanceDistroHandler::with_connection_manager(
        local_address.to_string(),
        naming_service,
        connection_manager,
    );
    distro_protocol.register_handler(Arc::new(naming_handler));

    Arc::new(distro_protocol)
}

/// Adapter that implements GrpcAuthRoleProvider using PersistenceService.
/// Bridges the gRPC auth layer with the database persistence layer.
struct PersistenceRoleProvider {
    persistence: Arc<dyn PersistenceService>,
}

#[async_trait::async_trait]
impl GrpcAuthRoleProvider for PersistenceRoleProvider {
    async fn find_roles_by_username(&self, username: &str) -> Vec<GrpcRoleInfo> {
        self.persistence
            .role_find_by_username(username)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|r| GrpcRoleInfo {
                username: r.username,
                role: r.role,
            })
            .collect()
    }

    async fn find_permissions_by_roles(&self, roles: &[String]) -> Vec<GrpcPermissionInfo> {
        self.persistence
            .permission_find_by_roles(roles.to_vec())
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|p| GrpcPermissionInfo {
                role: p.role,
                resource: p.resource,
                action: p.action,
            })
            .collect()
    }
}

/// Interceptor restricting Raft RPCs to configured peer IPs.
///
/// Leaving `allowed` empty preserves the legacy open-listener behaviour; when
/// configured, only peers on that list may reach consensus or management RPCs.
pub(crate) fn raft_peer_interceptor(
    allowed: Option<Vec<std::net::IpAddr>>,
) -> impl tonic::service::Interceptor + Clone {
    move |request: tonic::Request<()>| -> Result<tonic::Request<()>, tonic::Status> {
        let Some(allowed) = &allowed else {
            return Ok(request);
        };
        let remote = request.remote_addr().map(|addr| addr.ip());
        if remote.is_some_and(|ip| allowed.contains(&ip)) {
            Ok(request)
        } else {
            Err(tonic::Status::permission_denied("raft peer not allowed"))
        }
    }
}

/// Interceptor requiring `Authorization: Bearer <token>` on Raft management
/// RPCs. Consensus RPCs are intentionally not gated so peers keep replicating.
pub(crate) fn raft_management_token_interceptor(
    expected: String,
) -> impl tonic::service::Interceptor + Clone {
    move |request: tonic::Request<()>| -> Result<tonic::Request<()>, tonic::Status> {
        let presented = request
            .metadata()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.strip_prefix("Bearer ").unwrap_or(v));
        if presented == Some(expected.as_str()) {
            Ok(request)
        } else {
            Err(tonic::Status::unauthenticated(
                "raft management token required",
            ))
        }
    }
}

/// Creates and starts gRPC servers for SDK, cluster and Raft communication.
///
/// # Arguments
/// * `app_state` - Application state containing configuration and services
/// * `sdk_server_port` - Port for SDK gRPC server
/// * `cluster_server_port` - Port for cluster gRPC server
///
/// # Returns
/// A `GrpcServers` struct containing the spawned server handles and naming service.
#[allow(clippy::too_many_arguments)]
pub fn start_grpc_servers(
    app_state: Arc<AppState>,
    naming_service: Option<Arc<NamingService>>,
    ai_services: &mut AIServices,
    sdk_server_port: u16,
    cluster_server_port: u16,
    raft_node: Option<Arc<RaftNode>>,
    server_member_manager: Option<Arc<batata_core::cluster::ServerMemberManager>>,
    config_subscriber_manager: Arc<dyn batata_common::ConfigSubscriptionService>,
) -> Result<GrpcServers, Box<dyn std::error::Error>> {
    // Get TLS configuration
    let tls_config = app_state.configuration.grpc_tls_config();

    // Validate TLS configuration if enabled
    if tls_config.sdk_enabled || tls_config.cluster_enabled {
        let validation = validate_tls_config(&tls_config);
        if !validation.valid {
            for error in &validation.errors {
                tracing::error!("TLS configuration error: {}", error);
            }
            return Err(format!(
                "TLS configuration validation failed: {:?}",
                validation.errors
            )
            .into());
        }
        for warning in &validation.warnings {
            tracing::warn!("TLS configuration warning: {}", warning);
        }
    }

    // Shutdown signal: send `true` to stop all gRPC servers gracefully
    let (shutdown_tx, _shutdown_rx) = tokio::sync::watch::channel(false);

    // Setup gRPC interceptor layer
    let layer = ServiceBuilder::new()
        .load_shed()
        .layer(InterceptorLayer::new(context_interceptor))
        .into_inner();

    // Create connection manager first (needed by handlers and stream service)
    let mut cm = ConnectionManager::new();
    cm.set_push_timeout(std::time::Duration::from_millis(
        app_state.configuration.grpc_push_message_timeout_ms(),
    ));
    cm.set_max_push_timeouts(app_state.configuration.grpc_max_push_timeouts());
    cm.set_max_connections(app_state.configuration.grpc_max_connections());
    let connection_manager = Arc::new(cm);
    // Wire connection limit checker if control plugin is available
    if let Some(ref control_plugin) = app_state.control_plugin {
        let limiter = Arc::new(
            crate::service::connection_limit::ControlPluginConnectionLimiter::new(
                control_plugin.clone(),
            ),
        );
        connection_manager.set_connection_limit_checker(limiter);
        info!("gRPC connection limiting enabled");
    }
    // Start background health checker to eject stale connections
    connection_manager.start_health_checker(app_state.configuration.grpc_connection_stale_ms());
    // Keep a clone for the HTTP server
    let connection_manager_for_http = connection_manager.clone();

    // Create gRPC auth service based on configuration
    let auth_enabled = app_state.configuration.auth_enabled();
    let token_secret_key = app_state.configuration.token_secret_key();
    let server_identity_key = app_state.configuration.server_identity_key();
    let server_identity_value = app_state.configuration.server_identity_value();

    let grpc_auth_service = if let Some(persistence) = app_state.persistence.clone() {
        let role_provider = Arc::new(PersistenceRoleProvider { persistence });
        GrpcAuthService::with_role_provider(
            auth_enabled,
            token_secret_key,
            server_identity_key,
            server_identity_value,
            role_provider,
        )
    } else {
        GrpcAuthService::new(
            auth_enabled,
            token_secret_key,
            server_identity_key,
            server_identity_value,
        )
    };
    let grpc_auth_service_arc = Arc::new(grpc_auth_service.clone());

    if auth_enabled {
        info!("gRPC authentication is enabled");
    }

    // Initialize gRPC handlers with auth service
    let mut handler_registry = HandlerRegistry::with_auth(grpc_auth_service);

    // Wire TPS control into gRPC handler dispatch
    if let Some(ref control_plugin) = app_state.control_plugin {
        let tps_checker = Arc::new(crate::service::tps_checker::ControlPluginTpsChecker::new(
            control_plugin.clone(),
        ));
        handler_registry.set_tps_checker(tps_checker);
        info!("gRPC TPS control enabled");
    }

    // Gate SDK-facing gRPC traffic on the server lifecycle status (Nacos
    // `GrpcRequestAcceptor` parity). While the node is not UP — e.g. Raft has no leader
    // yet or the Distro snapshot is still loading — business requests are rejected with
    // `INVALID_SERVER_STATUS` (300) instead of failing deeper down with an opaque 500.
    // Internal peer traffic and health probes are exempt, so the cluster can still
    // initialise and operators can still observe the status.
    handler_registry.set_server_status(app_state.server_status.clone());

    // Create config fuzzy watch manager
    let config_fuzzy_watch_manager = Arc::new(ConfigFuzzyWatchManager::new());

    // Create naming fuzzy watch manager
    let naming_fuzzy_watch_manager = Arc::new(NamingFuzzyWatchManager::new());

    register_internal_handlers(&mut handler_registry, connection_manager.clone());
    // Determine cluster mode and create shared cluster resources
    let is_standalone = app_state.configuration.is_standalone();
    let main_port = app_state.configuration.server_main_port();
    // The distro local address MUST be identical to the entry this node owns in
    // the cluster member list, otherwise distro compares mismatched addresses:
    // `is_responsible()` would never match the node returned by the hash ring
    // (so received keys get dropped by `cleanup_non_responsible_keys`) and the
    // self-filter in `sync_data()` would fail (so the node syncs to itself).
    // `ServerMemberManager` derives the address from cluster.conf /
    // batata.member.list (see `Configuration::resolve_local_ip`), which is the
    // same source the member map keys use. `batata_api::local_ip()` is only a
    // fallback for standalone or when no member manager is wired yet.
    let local_address = server_member_manager
        .as_ref()
        .map(|smm| smm.local_address().to_string())
        .unwrap_or_else(|| format!("{}:{}", batata_api::local_ip(), main_port));

    // Get the real cluster members map and create a shared ClusterClientManager
    let core_config = app_state.configuration.to_core_config();
    let cluster_client_config = ClusterClientConfig::from_configuration(&core_config);
    let (members, cluster_client_manager) = if !is_standalone {
        let members = server_member_manager
            .as_ref()
            .map(|smm| smm.server_list())
            .unwrap_or_else(|| Arc::new(DashMap::new()));
        let ccm = Arc::new(ClusterClientManager::new(
            local_address.clone(),
            cluster_client_config.clone(),
        ));
        (members, Some(ccm))
    } else {
        (Arc::new(DashMap::new()), None)
    };

    let config_change_notifier = Arc::new(batata_config::ConfigChangeNotifier::new());

    register_config_handlers(
        &mut handler_registry,
        app_state.clone(),
        config_fuzzy_watch_manager.clone(),
        connection_manager.clone(),
        cluster_client_manager.clone(),
        config_change_notifier.clone(),
    );

    let naming_service = naming_service.unwrap_or_else(|| Arc::new(NamingService::new()));

    // Create and initialize distro protocol using the SAME naming service and real cluster members
    let distro_config = DistroConfig::from_configuration(&core_config);
    let distro_protocol = create_distro_protocol(
        &local_address,
        naming_service.clone(),
        members,
        cluster_client_manager.clone().unwrap_or_else(|| {
            Arc::new(ClusterClientManager::new(
                local_address.clone(),
                cluster_client_config.clone(),
            ))
        }),
        distro_config,
        connection_manager.clone(),
    );

    // Pass distro_protocol to naming handlers only in cluster mode
    let distro_for_naming = if !is_standalone {
        Some(distro_protocol.clone())
    } else {
        None
    };

    // Wire distro to membership events: whenever a peer joins/leaves/state
    // changes, refresh the responsibility mapper and drop keys no longer
    // owned by this node. Without this, reconciliation waits up to one
    // verify cycle (~5s). The verify loop still runs its own periodic
    // refresh as a safety net.
    if !is_standalone && let Some(ref smm) = server_member_manager {
        distro_protocol.subscribe_member_changes(smm.event_publisher().clone());
    }

    // Build the ClientOperationServiceProxy that routes instance writes by
    // the `instance.ephemeral` flag:
    //   ephemeral=true  → EphemeralClientOperationService  (DashMap + Distro)
    //   ephemeral=false → PersistentClientOperationService (Raft + apply hook)
    //
    // Handlers consume this via trait object so both paths share the same
    // invocation surface. Standalone deployments still use the proxy, but
    // its persistent branch falls back to direct DashMap writes (logged
    // as a WARN at construction).
    let client_op_proxy = {
        use batata_naming::service::{
            ClientOperationServiceProxy, EphemeralClientOperationService,
            PersistentClientOperationService,
        };
        let ephemeral = Arc::new(EphemeralClientOperationService::new(
            naming_service.clone(),
            distro_for_naming.clone(),
        ));
        let persistent = Arc::new(PersistentClientOperationService::new(
            naming_service.clone(),
            raft_node.clone(),
        ));
        Arc::new(ClientOperationServiceProxy::new(ephemeral, persistent))
    };

    register_naming_handlers(
        &mut handler_registry,
        naming_service.clone(),
        naming_fuzzy_watch_manager,
        connection_manager.clone(),
        distro_for_naming.clone(),
        raft_node.clone(),
        client_op_proxy,
    );

    // Register the naming disconnect listener on the core ConnectionManager.
    //
    // Equivalent to Nacos `ClientConnectionEventListener.clientDisconnected()`:
    // whenever a client's connection is torn down (stale ejection, push
    // circuit breaker, explicit unregister), every ephemeral instance that
    // client published is deregistered and affected subscribers are notified.
    //
    // Note: the bi-stream close path already runs `deregister_all_by_connection`
    // via `ConnectionCleanupHandler` before calling `unregister()`. The listener
    // is idempotent (deregister_all_by_connection on an already-cleared
    // connection is a cheap no-op) and covers all the *other* unregister paths
    // that don't go through the bi-stream close.
    {
        let pusher = Arc::new(batata_naming::service::ConnectionManagerPusher::new(
            connection_manager.clone(),
        ));
        let listener = Arc::new(batata_naming::service::NamingDisconnectListener::new(
            naming_service.clone(),
            pusher,
            distro_for_naming.clone(),
        ));
        connection_manager.add_listener(listener);
    }

    // Register distro handlers
    register_distro_handlers(&mut handler_registry, distro_protocol.clone());

    // Register cluster handlers
    register_cluster_handlers(&mut handler_registry, &server_member_manager, &app_state);

    // Register lock handlers. In cluster mode, pass raft_node so locks go
    // through Raft consensus (for Nacos SDK compatibility).
    let lock_service = Arc::new(LockService::new());
    register_lock_handlers(
        &mut handler_registry,
        lock_service,
        grpc_auth_service_arc.clone(),
        raft_node.clone(),
    );

    // Register AI handlers (MCP + A2A)
    register_ai_handlers(&mut handler_registry, ai_services, &connection_manager);

    let handler_registry_arc = Arc::new(handler_registry);

    // Build the connection cleanup handler. In cluster mode, wrap
    // NamingService so bi-stream disconnect triggers an immediate
    // Distro sync push to peers; in standalone mode, use NamingService
    // directly since there are no peers to notify.
    let cleanup_handler: Arc<dyn batata_core::handler::rpc::ConnectionCleanupHandler> =
        if let Some(ref distro) = distro_for_naming {
            Arc::new(batata_naming::DistroAwareCleanup::new(
                naming_service.clone(),
                distro.clone(),
            ))
        } else {
            naming_service.clone()
        };

    // Create gRPC services (reuse connection_manager created earlier)
    let grpc_request_service =
        GrpcRequestService::from_arc(handler_registry_arc.clone(), connection_manager.clone());
    let grpc_bi_request_stream_service = GrpcBiRequestStreamService::from_arc(
        handler_registry_arc.clone(),
        connection_manager,
        config_subscriber_manager,
        Some(cleanup_handler),
    );

    // Capture gRPC performance tuning parameters from configuration
    let tcp_keepalive = Duration::from_secs(app_state.configuration.grpc_tcp_keepalive_secs());
    let tcp_nodelay = app_state.configuration.grpc_tcp_nodelay();
    let http2_interval =
        Duration::from_secs(app_state.configuration.grpc_http2_keepalive_interval_secs());
    let http2_timeout =
        Duration::from_secs(app_state.configuration.grpc_http2_keepalive_timeout_secs());
    let concurrency = app_state.configuration.grpc_concurrency_limit();
    let max_concurrent_streams = app_state.configuration.grpc_max_concurrent_streams();
    let initial_connection_window = app_state
        .configuration
        .grpc_initial_connection_window_size();
    let initial_stream_window = app_state.configuration.grpc_initial_stream_window_size();
    let max_frame_size = app_state.configuration.grpc_max_frame_size();

    // Start SDK gRPC server
    let grpc_sdk_addr = format!("0.0.0.0:{}", sdk_server_port).parse()?;
    let sdk_tls_config = tls_config.clone();
    let sdk_use_tls = sdk_tls_config.should_use_sdk_tls();
    info!(
        "Starting SDK gRPC server on {} (TLS: {})",
        grpc_sdk_addr, sdk_use_tls
    );
    let sdk_server = {
        let grpc_request_service = grpc_request_service.clone();
        let grpc_bi_request_stream_service = grpc_bi_request_stream_service.clone();
        let layer = layer.clone();
        let mut sdk_shutdown_rx = _shutdown_rx.clone();
        let sdk_shutdown = async move {
            let _ = sdk_shutdown_rx.wait_for(|&v| v).await;
        };
        tokio::spawn(async move {
            let result: Result<(), Box<dyn std::error::Error + Send + Sync>> = async {
                if sdk_use_tls {
                    info!("SDK gRPC server starting with TLS enabled");
                    let server_tls_config = sdk_tls_config.create_server_tls_config().await?;
                    tonic::transport::Server::builder()
                        .tls_config(server_tls_config)?
                        .tcp_keepalive(Some(tcp_keepalive))
                        .tcp_nodelay(tcp_nodelay)
                        .http2_keepalive_interval(Some(http2_interval))
                        .http2_keepalive_timeout(Some(http2_timeout))
                        .initial_connection_window_size(initial_connection_window)
                        .initial_stream_window_size(initial_stream_window)
                        .max_frame_size(max_frame_size)
                        .concurrency_limit_per_connection(concurrency)
                        .max_concurrent_streams(max_concurrent_streams)
                        .layer(layer)
                        .add_service(RequestServer::new(grpc_request_service))
                        .add_service(BiRequestStreamServer::new(grpc_bi_request_stream_service))
                        .serve_with_shutdown(grpc_sdk_addr, sdk_shutdown)
                        .await?;
                } else {
                    tonic::transport::Server::builder()
                        .tcp_keepalive(Some(tcp_keepalive))
                        .tcp_nodelay(tcp_nodelay)
                        .http2_keepalive_interval(Some(http2_interval))
                        .http2_keepalive_timeout(Some(http2_timeout))
                        .initial_connection_window_size(initial_connection_window)
                        .initial_stream_window_size(initial_stream_window)
                        .max_frame_size(max_frame_size)
                        .concurrency_limit_per_connection(concurrency)
                        .max_concurrent_streams(max_concurrent_streams)
                        .layer(layer)
                        .add_service(RequestServer::new(grpc_request_service))
                        .add_service(BiRequestStreamServer::new(grpc_bi_request_stream_service))
                        .serve_with_shutdown(grpc_sdk_addr, sdk_shutdown)
                        .await?;
                }
                Ok(())
            }
            .await;
            if let Err(e) = result {
                tracing::error!("SDK gRPC server error: {}", e);
            }
        })
    };

    // Start cluster gRPC server
    let grpc_cluster_addr = format!("0.0.0.0:{}", cluster_server_port).parse()?;
    let cluster_tls_config = tls_config;
    let cluster_use_tls = cluster_tls_config.should_use_cluster_tls();
    info!(
        "Starting cluster gRPC server on {} (TLS: {})",
        grpc_cluster_addr, cluster_use_tls
    );
    let cluster_server = {
        let mut cluster_shutdown_rx = _shutdown_rx.clone();
        let cluster_shutdown = async move {
            let _ = cluster_shutdown_rx.wait_for(|&v| v).await;
        };
        tokio::spawn(async move {
            let result: Result<(), Box<dyn std::error::Error + Send + Sync>> = async {
                if cluster_use_tls {
                    info!("Cluster gRPC server starting with TLS enabled");
                    let server_tls_config = cluster_tls_config.create_server_tls_config().await?;
                    tonic::transport::Server::builder()
                        .tls_config(server_tls_config)?
                        .tcp_keepalive(Some(tcp_keepalive))
                        .http2_keepalive_interval(Some(http2_interval))
                        .http2_keepalive_timeout(Some(http2_timeout))
                        .concurrency_limit_per_connection(concurrency)
                        .layer(layer)
                        .add_service(RequestServer::new(grpc_request_service))
                        .add_service(BiRequestStreamServer::new(grpc_bi_request_stream_service))
                        .serve_with_shutdown(grpc_cluster_addr, cluster_shutdown)
                        .await?;
                } else {
                    tonic::transport::Server::builder()
                        .tcp_keepalive(Some(tcp_keepalive))
                        .http2_keepalive_interval(Some(http2_interval))
                        .http2_keepalive_timeout(Some(http2_timeout))
                        .concurrency_limit_per_connection(concurrency)
                        .layer(layer)
                        .add_service(RequestServer::new(grpc_request_service))
                        .add_service(BiRequestStreamServer::new(grpc_bi_request_stream_service))
                        .serve_with_shutdown(grpc_cluster_addr, cluster_shutdown)
                        .await?;
                }
                Ok(())
            }
            .await;
            if let Err(e) = result {
                tracing::error!("Cluster gRPC server error: {}", e);
            }
        })
    };

    // Start dedicated Raft gRPC server (cluster mode — both embedded and
    // external-db). Pre-bind the TCP port synchronously so it is listening
    // BEFORE this function returns. This prevents a race condition where
    // `raft_node.initialize()` (called later in main.rs) triggers leader
    // election before peer Raft gRPC servers have bound their ports.
    let raft_server_handle = if let Some(raft_node) = raft_node {
        let raft_port = app_state.configuration.raft_port();
        let raft_bind = app_state.configuration.raft_bind_address();
        let allowed_peer_ips: Vec<std::net::IpAddr> = app_state
            .configuration
            .raft_allowed_peers()
            .iter()
            .filter_map(|s| s.trim().parse().ok())
            .collect();
        if allowed_peer_ips.len() != app_state.configuration.raft_allowed_peers().len() {
            warn!("Ignoring unparseable entries in batata.raft.allowed_peers");
        }
        let management_token = app_state
            .configuration
            .raft_management_token()
            .map(str::to_string);
        let grpc_raft_addr: std::net::SocketAddr =
            format!("{}:{}", raft_bind, raft_port).parse()?;
        info!("Starting Batata Raft gRPC server on {}", grpc_raft_addr);

        let std_listener = std::net::TcpListener::bind(grpc_raft_addr)?;
        std_listener.set_nonblocking(true)?;
        info!("Batata Raft gRPC port {} bound and listening", raft_port);

        let raft_holder = Arc::new(tokio::sync::RwLock::new(Some(raft_node)));
        let raft_service = batata_consistency::raft::RaftGrpcService::new(raft_holder.clone());
        let raft_mgmt_service =
            batata_consistency::raft::RaftManagementGrpcService::new(raft_holder);

        let raft_tcp_keepalive =
            std::time::Duration::from_secs(app_state.configuration.raft_grpc_tcp_keepalive_secs());
        let raft_tcp_nodelay = app_state.configuration.raft_grpc_tcp_nodelay();
        let raft_http2_interval = std::time::Duration::from_secs(
            app_state
                .configuration
                .raft_grpc_http2_keepalive_interval_secs(),
        );
        let raft_http2_timeout = std::time::Duration::from_secs(
            app_state
                .configuration
                .raft_grpc_http2_keepalive_timeout_secs(),
        );

        // Snapshot chunks are far larger than the HTTP/2 defaults, so the Raft
        // listener needs an explicit window and message cap. Without them a
        // 1 MiB chunk crawls through a 64 KiB window.
        let raft_stream_window = batata_consistency::raft::config::DEFAULT_RAFT_STREAM_WINDOW_SIZE;
        let raft_max_frame = batata_consistency::raft::config::DEFAULT_RAFT_MAX_FRAME_SIZE;
        let raft_max_message = batata_consistency::raft::config::snapshot_max_message_size_for(
            app_state.configuration.raft_snapshot_chunk_size(),
        );

        let handle = tokio::spawn(async move {
            let tokio_listener = match tokio::net::TcpListener::from_std(std_listener) {
                Ok(l) => l,
                Err(e) => {
                    tracing::error!("Failed to convert Batata Raft TCP listener: {}", e);
                    return;
                }
            };
            let incoming = tokio_stream::wrappers::TcpListenerStream::new(tokio_listener);
            use batata_server_api::raft::{
                raft_management_service_server::RaftManagementServiceServer,
                raft_service_server::RaftServiceServer,
            };
            let builder = tonic::transport::Server::builder()
                .tcp_keepalive(Some(raft_tcp_keepalive))
                .tcp_nodelay(raft_tcp_nodelay)
                .http2_keepalive_interval(Some(raft_http2_interval))
                .http2_keepalive_timeout(Some(raft_http2_timeout))
                .initial_stream_window_size(raft_stream_window)
                .initial_connection_window_size(raft_stream_window.saturating_mul(2))
                .max_frame_size(raft_max_frame)
                .concurrency_limit_per_connection(128)
                .max_concurrent_streams(128);
            let allowed_peers = if allowed_peer_ips.is_empty() {
                None
            } else {
                Some(allowed_peer_ips)
            };
            let routes = builder
                .layer(InterceptorLayer::new(raft_peer_interceptor(allowed_peers)))
                .add_service(
                    RaftServiceServer::new(raft_service)
                        .max_decoding_message_size(raft_max_message),
                );
            let routes = if let Some(token) = management_token {
                routes.add_service(RaftManagementServiceServer::with_interceptor(
                    raft_mgmt_service,
                    raft_management_token_interceptor(token),
                ))
            } else {
                routes.add_service(RaftManagementServiceServer::new(raft_mgmt_service))
            };
            let result = routes.serve_with_incoming(incoming).await;
            if let Err(e) = result {
                tracing::error!("Batata Raft gRPC server error: {}", e);
            }
        });
        Some(handle)
    } else {
        None
    };

    let sdk_state = batata_core::ServerStateTracker::new();
    sdk_state.set_running();
    let cluster_state = batata_core::ServerStateTracker::new();
    cluster_state.set_running();
    let raft_state = batata_core::ServerStateTracker::new();
    if raft_server_handle.is_some() {
        raft_state.set_running();
    }

    Ok(GrpcServers {
        sdk_server: Some(sdk_server),
        cluster_server: Some(cluster_server),
        raft_server: raft_server_handle,
        shutdown_tx,
        sdk_state,
        cluster_state,
        raft_state,
        naming_service,
        connection_manager: connection_manager_for_http,
        distro_protocol,
        cluster_client_manager,
        config_change_notifier,
        handler_registry: handler_registry_arc,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    #[tokio::test]
    async fn join_grpc_task_aborts_and_drops_a_stubborn_listener() {
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = DropFlag(dropped.clone());
        let mut handle = tokio::spawn(async move {
            let _flag = flag;
            loop {
                tokio::time::sleep(Duration::from_secs(3600)).await;
            }
        });
        tokio::task::yield_now().await;

        let outcome = join_grpc_task("stubborn", &mut handle, Duration::from_millis(1)).await;
        assert_eq!(outcome, GrpcJoinOutcome::ForcedAbort);
        assert!(
            handle.is_finished(),
            "the aborted listener must be joined before shutdown returns"
        );
        assert!(
            dropped.load(Ordering::Acquire),
            "the stubborn listener future must be dropped, not detached"
        );
    }

    #[tokio::test]
    async fn join_grpc_task_reports_a_listener_that_exits_on_signal() {
        let mut handle = tokio::spawn(async {});
        let outcome = join_grpc_task("quick", &mut handle, Duration::from_secs(1)).await;
        assert_eq!(outcome, GrpcJoinOutcome::Finished);
        assert!(handle.is_finished());
    }

    #[test]
    fn shutdown_uses_independent_remaining_budgets_and_gated_stopped_states() {
        const SOURCE: &str = include_str!("grpc.rs");
        let start = SOURCE
            .find("pub async fn shutdown(&mut self, timeout: Duration)")
            .expect("shutdown must exist");
        let end = SOURCE
            .find("/// Get naming service")
            .expect("shutdown boundary must exist");
        let shutdown = &SOURCE[start..end];

        assert!(
            shutdown.contains("let deadline = std::time::Instant::now() + timeout;"),
            "all listeners must share one overall deadline"
        );
        assert_eq!(
            shutdown
                .matches("deadline.saturating_duration_since(")
                .count(),
            3,
            "each listener must receive its own remaining budget"
        );
        assert_eq!(
            shutdown.matches("finish_listener(").count(),
            3,
            "each stopped state must be gated by the join outcome"
        );
        assert!(
            !shutdown.contains("set_stopped()"),
            "no state may be stopped directly in the shutdown loop"
        );

        let helper_start = SOURCE
            .find("fn finish_listener(")
            .expect("stopped-state gate must exist");
        let helper = &SOURCE[helper_start..];
        assert!(helper.contains("state.set_stopped()"));
        assert!(helper.contains("GrpcJoinOutcome::StillRunning"));
        assert!(
            helper.contains("*slot = Some(handle);"),
            "a listener that ignores abort must stay owned, never detached"
        );
    }

    #[test]
    fn raft_peer_interceptor_allows_only_configured_ips() {
        use tonic::service::Interceptor;
        use tonic::transport::server::TcpConnectInfo;

        let mut interceptor = raft_peer_interceptor(Some(vec![
            "10.0.0.1".parse().unwrap(),
            "10.0.0.2".parse().unwrap(),
        ]));
        let mut allowed = tonic::Request::new(());
        allowed.extensions_mut().insert(TcpConnectInfo {
            local_addr: None,
            remote_addr: Some("10.0.0.2:7848".parse().unwrap()),
        });
        assert!(interceptor.call(allowed).is_ok());

        let mut denied = tonic::Request::new(());
        denied.extensions_mut().insert(TcpConnectInfo {
            local_addr: None,
            remote_addr: Some("10.0.0.9:7848".parse().unwrap()),
        });
        assert_eq!(
            interceptor.call(denied).unwrap_err().code(),
            tonic::Code::PermissionDenied
        );

        let missing = tonic::Request::new(());
        assert_eq!(
            interceptor.call(missing).unwrap_err().code(),
            tonic::Code::PermissionDenied
        );

        let mut open = raft_peer_interceptor(None);
        assert!(open.call(tonic::Request::new(())).is_ok());
    }

    #[test]
    fn raft_management_token_interceptor_requires_bearer_token() {
        use tonic::service::Interceptor;

        let mut interceptor = raft_management_token_interceptor("s3cret".to_string());
        let mut ok = tonic::Request::new(());
        ok.metadata_mut()
            .insert("authorization", "Bearer s3cret".parse().unwrap());
        assert!(interceptor.call(ok).is_ok());

        let mut raw = tonic::Request::new(());
        raw.metadata_mut()
            .insert("authorization", "s3cret".parse().unwrap());
        assert!(interceptor.call(raw).is_ok());

        let mut wrong = tonic::Request::new(());
        wrong
            .metadata_mut()
            .insert("authorization", "bad".parse().unwrap());
        assert_eq!(
            interceptor.call(wrong).unwrap_err().code(),
            tonic::Code::Unauthenticated
        );

        assert_eq!(
            interceptor
                .call(tonic::Request::new(()))
                .unwrap_err()
                .code(),
            tonic::Code::Unauthenticated
        );
    }
}
