//! ConsulPlugin - Protocol adapter plugin for Consul API compatibility.
//!
//! Implements the `Plugin` and `ProtocolAdapterPlugin` traits, encapsulating
//! all Consul services, routes, and app_data configuration.
//!
//! Supports two-phase initialization:
//! 1. Construction via `from_plugin_config()` — lightweight, no DB or Raft needed
//! 2. Initialization via `init(ctx)` — creates stores, registers Raft, builds services

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use rocksdb::DB;

use batata_naming::InstanceCheckRegistry;
use batata_naming::healthcheck::registry::InstanceCheckConfig;
use batata_naming::healthcheck::{deregister_monitor::DeregisterMonitor, ttl_monitor::TtlMonitor};
use batata_plugin::{PluginStateProvider, ProtocolAdapterPlugin, context_keys};

use crate::acl::{AclService, RulePolicy};
use crate::agent::ConsulAgentService;
use crate::catalog::ConsulCatalogService;
use crate::config_entry::ConsulConfigEntryService;
use crate::connect::ConsulConnectService;
use crate::connect_ca::ConsulConnectCAService;
use crate::constants::CF_CONSUL_CATALOG;
use crate::coordinate::ConsulCoordinateService;
use crate::event::ConsulEventService;
use crate::health::ConsulHealthService;
use crate::index_provider::{ConsulIndexProvider, ConsulTableIndex};
use crate::kv::ConsulKVService;
use crate::lock_delay::ConsulLockDelay;
use crate::model::{ConsulDatacenterConfig, ConsulPluginConfig};
use crate::naming_store::ConsulNamingStore;
use crate::peering::ConsulPeeringService;
use crate::query::ConsulQueryService;
use crate::raft::ConsulRaftWriter;
use crate::session::ConsulSessionService;
use crate::snapshot::ConsulSnapshotService;
use crate::xds_sync::{ConsulSyncBridge, create_xds_server};

/// Bridge from the Consul Raft plugin handler's apply-back hook to the
/// in-memory `ConsulNamingStore`. Keeps follower-side query state
/// consistent with committed Raft log.
///
/// Also mirrors committed health-check configs into the local
/// `InstanceCheckRegistry`: a check registered through node A's agent API
/// is otherwise invisible on node B, so `/v1/health/service` on B would
/// report the instance as healthy regardless of A's probe result.
///
/// Public so the multi-node cluster tests in `tests/cluster` can install the
/// exact hook production installs. Re-implementing it there would only test
/// a look-alike: every divergence between the two would be invisible.
pub struct NamingStoreApplyHook {
    store: Arc<ConsulNamingStore>,
    registry: Arc<InstanceCheckRegistry>,
    /// Optional Connect CA service. When present, a committed CA/intention
    /// change triggers a refresh of follower-side CA material from RocksDB.
    /// Kept optional so standalone/test callers need not construct a CA.
    ca: Option<ConsulConnectCAService>,
    /// Shared leader-local lock-delay map. Every node records the same
    /// committed session-destroy delay in its own wall-clock map.
    lock_delay: ConsulLockDelay,
}

impl NamingStoreApplyHook {
    /// Build a hook bound to one node's in-memory store and check registry.
    pub fn new(store: Arc<ConsulNamingStore>, registry: Arc<InstanceCheckRegistry>) -> Self {
        Self {
            store,
            registry,
            ca: None,
            lock_delay: ConsulLockDelay::default(),
        }
    }

    /// Share the leader-local lock-delay map with the apply hook.
    pub fn with_lock_delay(mut self, lock_delay: ConsulLockDelay) -> Self {
        self.lock_delay = lock_delay;
        self
    }

    /// Attach the Connect CA service so CA/intention applies refresh the
    /// local CA view instead of leaving followers with stale signing state.
    pub fn with_connect_ca(mut self, ca: ConsulConnectCAService) -> Self {
        self.ca = Some(ca);
        self
    }
}

impl crate::raft::ConsulApplyHook for NamingStoreApplyHook {
    fn on_catalog_register(&self, key: &str, registration_json: &str) {
        use batata_plugin::PluginNamingStore;
        let data = bytes::Bytes::copy_from_slice(registration_json.as_bytes());
        if let Err(e) = self.store.register(key, data) {
            tracing::warn!(
                "NamingStoreApplyHook: register failed for key {}: {:?}",
                key,
                e
            );
        }
    }

    fn on_catalog_deregister(&self, key: &str) {
        use batata_plugin::PluginNamingStore;
        if let Err(e) = self.store.deregister(key) {
            tracing::warn!(
                "NamingStoreApplyHook: deregister failed for key {}: {:?}",
                key,
                e
            );
        }
    }

    fn on_health_check_register(&self, _check_key: &str, config_json: &str) {
        match serde_json::from_str::<InstanceCheckConfig>(config_json) {
            Ok(config) => {
                self.registry.restore_check(config);
            }
            Err(e) => {
                tracing::warn!("NamingStoreApplyHook: bad health check config: {}", e);
            }
        }
    }

    fn on_health_check_deregister(&self, check_key: &str) {
        self.registry.deregister_check(check_key);
    }

    fn on_acl_change(&self) {
        // Blunt but correct: clear every ACL cache so follower
        // authorization decisions reflect the committed policy change
        // within the apply latency rather than waiting up to 60 s for
        // the moka TTL to fire.
        crate::acl::invalidate_all_caches();
    }

    fn on_ca_change(&self) {
        // CA roots/keys/config and intentions are all committed to RocksDB.
        // Reload the local CA service so follower leaf signing, roots and SDS
        // material converge without waiting for a periodic refresh.
        if let Some(ref ca) = self.ca {
            ca.refresh_from_rocks();
        }
    }

    fn on_session_lock_delay(&self, keys: &[String], lock_delay_nanos: u64) {
        self.lock_delay.set_keys(keys, lock_delay_nanos);
    }
}

/// Inner state holding all initialized Consul services.
///
/// Created during `init()` and stored in the `OnceLock`. Derives `Clone`
/// so that `configure()` can create `web::Data` instances for each HTTP worker.
#[derive(Clone)]
pub struct ConsulPluginInner {
    /// The `naming_store` field.
    pub naming_store: Arc<crate::naming_store::ConsulNamingStore>,
    /// The `agent` field.
    pub agent: ConsulAgentService,
    /// The `health` field.
    pub health: ConsulHealthService,
    /// The `kv` field.
    pub kv: ConsulKVService,
    /// The `catalog` field.
    pub catalog: ConsulCatalogService,
    /// The `acl` field.
    pub acl: AclService,
    /// The `session` field.
    pub session: ConsulSessionService,
    /// Keeps the temporary RocksDB directory alive for the deprecated legacy
    /// constructor, which has no data dir to persist into. `None` for the
    /// normal standalone (persistent) and cluster paths.
    pub standalone_db_dir: Option<Arc<tempfile::TempDir>>,
    /// The `event` field.
    pub event: ConsulEventService,
    /// The `query` field.
    pub query: ConsulQueryService,
    /// The `peering` field.
    pub peering: Arc<ConsulPeeringService>,
    /// The `config_entry` field.
    pub config_entry: ConsulConfigEntryService,
    /// The `connect` field.
    pub connect: ConsulConnectService,
    /// The `connect_ca` field.
    pub connect_ca: ConsulConnectCAService,
    /// The `coordinate` field.
    pub coordinate: ConsulCoordinateService,
    /// The `snapshot` field.
    pub snapshot: ConsulSnapshotService,
    /// The `namespace_service` field.
    pub namespace_service: crate::namespace::ConsulNamespaceService,
    /// The `partition_service` field.
    pub partition_service: crate::partition::ConsulPartitionService,
    /// The `dc_config` field.
    pub dc_config: ConsulDatacenterConfig,
    /// The `index_provider` field.
    pub index_provider: ConsulIndexProvider,
    /// The `registry` field.
    pub registry: Arc<InstanceCheckRegistry>,
    /// Raft writer for routing Consul writes through the unified Raft
    /// group. `None` in standalone mode; `Some` in cluster mode. Used by
    /// `ConsulResultHandler` auto-deregister and other leader-gated cascades.
    pub raft_writer: Option<Arc<ConsulRaftWriter>>,
    /// Cluster manager for real cluster mode. `None` in standalone mode.
    /// Used to provide cluster-aware responses for agent/members, status/leader,
    /// operator/raft, and internal/ui/nodes endpoints.
    pub cluster_manager: Option<Arc<dyn batata_common::ClusterManager>>,
    /// DistroProtocol for cluster-mode responsibility gating of the Consul
    /// health check reactor. `None` in standalone mode. When present,
    /// `start_background_tasks` swaps the reactor's interceptor chain from
    /// standalone to cluster so only the node responsible for a given
    /// instance actually probes it.
    pub distro_protocol: Option<Arc<batata_core::service::distro::DistroProtocol>>,
    /// Raw `RaftNode` handle for cluster-wide health-check status sync.
    /// `None` in standalone mode. The reactor wiring uses this to install a
    /// `RaftHealthReplicator` on the registry and a `RegistryApplyHook` on
    /// the Raft state machine.
    pub raft_node_for_health: Option<Arc<batata_consistency::RaftNode>>,
}

/// Consul compatibility protocol adapter plugin.
///
/// Supports two-phase initialization:
/// - Phase 1: `from_plugin_config()` creates a lightweight plugin with only config
/// - Phase 2: `init(ctx)` reads Raft/cluster info from context, builds all services
///
/// Legacy constructors (`new()`, `with_consul_raft()`) are preserved for backward
/// compatibility but will be removed once `consul_init.rs` is deleted.
pub struct ConsulPlugin {
    /// Plugin configuration (all consul-specific settings).
    config: ConsulPluginConfig,
    /// Datacenter configuration (convenience alias for config.dc_config).
    pub dc_config: ConsulDatacenterConfig,
    /// Lazily initialized inner state (populated during `init()`).
    inner: std::sync::OnceLock<ConsulPluginInner>,
    /// Handles of the long-lived loops started by `start_background_tasks`.
    /// Aborted on `shutdown()` so they stop probing/heartbeating/re-registering
    /// instead of being merely detached.
    background_tasks: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Shutdown senders for the Consul Connect xDS sync bridge and ADS gRPC
    /// server. Both receivers are `oneshot`, so the senders must outlive
    /// `start_background_tasks()`; dropping them resolves the receivers and
    /// stops the 5-second sync loop and the ADS server immediately on startup.
    xds_shutdown_txs: std::sync::Mutex<Vec<tokio::sync::oneshot::Sender<()>>>,
}

impl ConsulPlugin {
    // ========================================================================
    // New two-phase constructor
    // ========================================================================

    /// Creates a lightweight ConsulPlugin from configuration only.
    ///
    /// No database, Raft, or heavy services are created here. Call `init(ctx)`
    /// to complete initialization with server context.
    pub fn from_plugin_config(config: ConsulPluginConfig) -> Self {
        let dc_config = config.dc_config.clone();
        Self {
            config,
            dc_config,
            inner: std::sync::OnceLock::new(),
            background_tasks: std::sync::Mutex::new(Vec::new()),
            xds_shutdown_txs: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Get the initialized inner state. Panics if `init()` has not been called.
    fn inner(&self) -> &ConsulPluginInner {
        self.inner
            .get()
            .expect("ConsulPlugin::init() must be called before accessing services")
    }

    /// Build inner services with standalone storage (persistent RocksDB).
    ///
    /// `index_provider` must be the same instance handed to
    /// `ConsulResultHandler`: health-check state transitions bump the index on
    /// that instance, and blocking queries observe the index on this one. Two
    /// separate instances would silently break `WaitIndex` on `/v1/health/*`.
    async fn build_inner_standalone(
        &self,
        naming_store: Arc<crate::naming_store::ConsulNamingStore>,
        registry: Arc<InstanceCheckRegistry>,
        index_provider: ConsulIndexProvider,
        shared_db: Arc<DB>,
        db_dir: Option<Arc<tempfile::TempDir>>,
        store: Option<Arc<dyn crate::store::ConsulStore>>,
    ) -> ConsulPluginInner {
        let lock_delay = ConsulLockDelay::default();
        // Share one persistent RocksDB between session and KV services.
        // `apply_session_destroy` scans the `kidx:` session-to-key index that
        // KV lock acquisition writes; if the two services owned separate DBs
        // that index was invisible and destroying a session left KV locks held,
        // so Go SDK lock monitors never saw the leader channel close.
        let session = match store.clone() {
            Some(store) => ConsulSessionService::with_store(shared_db.clone(), store),
            None => ConsulSessionService::with_rocks(shared_db.clone()),
        }
        .with_node_name(self.dc_config.node_name.clone())
        .with_lock_delay(lock_delay.clone())
        .with_index_provider(index_provider.clone());
        let mut kv = ConsulKVService::with_rocks(shared_db.clone());
        if let Some(store) = store.clone() {
            kv = kv.with_store(store);
        }
        let kv = kv
            .with_lock_delay(lock_delay)
            .with_index_provider(index_provider.clone());
        let check_index = Arc::new(crate::check_index::ConsulCheckIndex::new());
        let peering = Arc::new(ConsulPeeringService::new());
        // Only the persistent embedded standalone path (no external store and
        // no temporary legacy DB) owns a durable RocksDB. Attach it to the
        // in-memory services so restart replays the exact terminal state the
        // cluster FSM would have persisted.
        let persistent_standalone_db = if store.is_none() && db_dir.is_none() {
            Some(shared_db.clone())
        } else {
            None
        };
        if let Some(ref db) = persistent_standalone_db {
            replay_catalog_from_db(db, &naming_store);
            restore_checks_from_db(db, &registry);
        }
        let config_entry = match persistent_standalone_db.as_ref() {
            Some(db) => ConsulConfigEntryService::with_rocks(db.clone()),
            None => ConsulConfigEntryService::new(),
        };

        let mut agent =
            ConsulAgentService::new(naming_store.clone(), registry.clone(), check_index.clone());
        let mut health = ConsulHealthService::new(registry.clone(), check_index)
            .with_node_name(self.dc_config.node_name.clone())
            .with_naming_store(naming_store.clone());
        let mut catalog =
            ConsulCatalogService::with_dc_config(naming_store.clone(), &self.dc_config)
                .with_index_provider(index_provider.clone());
        if let Some(ref db) = persistent_standalone_db {
            agent = agent.with_standalone_rocks(db.clone());
            health = health.with_standalone_rocks(db.clone());
            catalog = catalog.with_standalone_rocks(db.clone());
        }

        let connect_ca = match persistent_standalone_db.as_ref() {
            Some(db) => ConsulConnectCAService::with_rocks(db.clone()),
            None => ConsulConnectCAService::new(),
        }
        .with_datacenter(self.dc_config.datacenter.clone())
        .with_config_entry_service(Arc::new(config_entry.clone()));

        ConsulPluginInner {
            naming_store: naming_store.clone(),
            agent,
            health,
            kv,
            catalog,
            namespace_service: crate::namespace::ConsulNamespaceService::new(
                index_provider.clone(),
            ),
            partition_service: crate::partition::ConsulPartitionService::new(
                index_provider.clone(),
            ),
            event: ConsulEventService::new(index_provider.clone()),
            index_provider,
            acl: if self.config.acl_enabled {
                let default_policy = RulePolicy::parse_default(&self.config.acl_default_policy)
                    .unwrap_or(RulePolicy::Deny);
                match store.as_ref() {
                    Some(store) => {
                        AclService::with_store_and_token(
                            store.clone(),
                            self.config.initial_management_token.clone(),
                        )
                        .await
                    }
                    None => {
                        AclService::with_rocks_and_token(
                            shared_db.clone(),
                            self.config.initial_management_token.clone(),
                        )
                        .await
                    }
                }
                .with_default_policy(default_policy)
            } else {
                AclService::disabled()
            },
            session,
            standalone_db_dir: db_dir,
            query: ConsulQueryService::new(),
            peering: peering.clone(),
            config_entry: config_entry.clone(),
            connect: ConsulConnectService::new()
                .with_peering_service(peering.clone())
                .with_config_entry_service(Arc::new(config_entry.clone())),
            connect_ca,
            coordinate: ConsulCoordinateService::new()
                .with_node_name(self.dc_config.node_name.clone()),
            snapshot: ConsulSnapshotService::new(),
            dc_config: self.dc_config.clone(),
            registry,
            raft_writer: None,
            cluster_manager: None,
            distro_protocol: None,
            raft_node_for_health: None,
        }
    }

    /// Build inner services with Raft-replicated RocksDB storage (cluster mode).
    ///
    /// With `store` attached (`ExternalDb` cluster), catalog/health/service
    /// state stays in Raft+RocksDB while KV/Session/ACL/Indexes use the shared
    /// external database directly on every node.
    async fn build_inner_cluster(
        &self,
        naming_store: Arc<crate::naming_store::ConsulNamingStore>,
        registry: Arc<InstanceCheckRegistry>,
        db: Arc<DB>,
        consul_raft: Arc<ConsulRaftWriter>,
        table_index: ConsulTableIndex,
        connect_ca: ConsulConnectCAService,
        lock_delay: ConsulLockDelay,
        store: Option<Arc<dyn crate::store::ConsulStore>>,
    ) -> ConsulPluginInner {
        let index_provider: ConsulIndexProvider = table_index;
        let mut session = ConsulSessionService::with_raft(db.clone(), consul_raft.clone())
            .with_node_name(self.dc_config.node_name.clone())
            .with_lock_delay(lock_delay.clone());
        if let Some(ref store) = store {
            session = session
                .attach_store(store.clone())
                .with_index_provider(index_provider.clone());
        }
        let mut kv =
            ConsulKVService::with_raft(db.clone(), consul_raft.clone()).with_lock_delay(lock_delay);
        if let Some(ref store) = store {
            kv = kv
                .with_store(store.clone())
                .with_index_provider(index_provider.clone());
        }
        let check_index = Arc::new(crate::check_index::ConsulCheckIndex::new());

        // Restoring here rather than at the call site keeps the recovery
        // identical for startup and for snapshot install.
        restore_checks_from_db(&db, &registry);

        let peering = Arc::new(ConsulPeeringService::with_raft(
            db.clone(),
            consul_raft.clone(),
            self.dc_config.datacenter.clone(),
            self.dc_config.consul_port,
        ));
        let config_entry = ConsulConfigEntryService::with_raft(db.clone(), consul_raft.clone());
        let connect_ca = connect_ca.with_config_entry_service(Arc::new(config_entry.clone()));

        ConsulPluginInner {
            naming_store: naming_store.clone(),
            agent: ConsulAgentService::with_raft(
                naming_store.clone(),
                registry.clone(),
                check_index.clone(),
                consul_raft.clone(),
            ),
            health: ConsulHealthService::new(registry.clone(), check_index)
                .with_node_name(self.dc_config.node_name.clone())
                .with_naming_store(naming_store.clone())
                .with_raft_sink(consul_raft.clone()),
            kv,
            catalog: ConsulCatalogService::with_raft(
                naming_store.clone(),
                &self.dc_config,
                consul_raft.clone(),
            )
            .with_index_provider(index_provider.clone()),
            acl: if self.config.acl_enabled {
                let default_policy = RulePolicy::parse_default(&self.config.acl_default_policy)
                    .unwrap_or(RulePolicy::Deny);
                match store.as_ref() {
                    Some(store) => {
                        AclService::with_store_and_token(
                            store.clone(),
                            self.config.initial_management_token.clone(),
                        )
                        .await
                    }
                    None => {
                        AclService::with_raft_and_token(
                            db.clone(),
                            consul_raft.clone(),
                            self.config.initial_management_token.clone(),
                        )
                        .await
                    }
                }
                .with_default_policy(default_policy)
            } else {
                AclService::disabled()
            },
            session,
            standalone_db_dir: None,
            event: ConsulEventService::new(index_provider.clone()),
            query: ConsulQueryService::with_raft(db.clone(), consul_raft.clone()),
            peering: peering.clone(),
            config_entry: config_entry.clone(),
            connect: ConsulConnectService::new()
                .with_peering_service(peering.clone())
                .with_config_entry_service(Arc::new(config_entry.clone())),
            // The CA service is constructed by the caller (after Raft setup)
            // so the same instance can be handed to the apply-back hook.
            connect_ca,
            coordinate: ConsulCoordinateService::with_raft(
                db.clone(),
                consul_raft.clone(),
                self.dc_config.datacenter.clone(),
            )
            .with_node_name(self.dc_config.node_name.clone()),
            snapshot: ConsulSnapshotService::with_rocks(db.clone()),
            namespace_service: crate::namespace::ConsulNamespaceService::with_raft(
                consul_raft.clone(),
                index_provider.clone(),
            ),
            partition_service: crate::partition::ConsulPartitionService::with_raft(
                consul_raft.clone(),
                index_provider.clone(),
            ),
            dc_config: self.dc_config.clone(),
            index_provider,
            registry,
            raft_writer: Some(consul_raft),
            cluster_manager: None, // Set later via set_cluster_manager()
            distro_protocol: None,
            raft_node_for_health: None, // Set later in ConsulPlugin::init() from PluginContext
        }
    }

    // ========================================================================
    // Legacy constructors (backward compatibility with consul_init.rs)
    // ========================================================================

    /// Creates Consul plugin with in-memory storage.
    ///
    /// **Deprecated**: Use `from_plugin_config()` + `init()` instead. Kept for backward
    /// compatibility with `consul_init.rs`.
    ///
    /// If `naming_store` is provided, uses it. Otherwise creates a new one.
    pub async fn new(
        naming_store: Option<Arc<crate::naming_store::ConsulNamingStore>>,
        registry: Arc<InstanceCheckRegistry>,
        acl_enabled: bool,
        dc_config: ConsulDatacenterConfig,
    ) -> Self {
        let naming_store =
            naming_store.unwrap_or_else(|| Arc::new(crate::naming_store::ConsulNamingStore::new()));

        let config = ConsulPluginConfig {
            enabled: true,
            acl_enabled,
            initial_management_token: None,
            register_self: false,
            dc_config: dc_config.clone(),
            ..ConsulPluginConfig::default()
        };
        let plugin = Self {
            config,
            dc_config,
            inner: std::sync::OnceLock::new(),
            background_tasks: std::sync::Mutex::new(Vec::new()),
            xds_shutdown_txs: std::sync::Mutex::new(Vec::new()),
        };

        // Legacy constructor has no data dir; keep the historical temporary
        // storage (and its owning directory) for backward compatibility.
        let (db, db_dir) = crate::kv::open_temp_consul_db();
        let inner = plugin
            .build_inner_standalone(
                naming_store,
                registry,
                ConsulIndexProvider::new(),
                db,
                Some(db_dir),
                None,
            )
            .await;
        let _ = plugin.inner.set(inner);
        plugin
    }

    /// Creates Consul plugin with Raft-replicated RocksDB storage (cluster mode).
    ///
    /// **Deprecated**: Use `from_plugin_config()` + `init()` instead. Kept for backward
    /// compatibility with `consul_init.rs`.
    ///
    /// Uses `ConsulRaftWriter` to route Consul writes through the core Raft group
    /// via `PluginWrite` instead of a separate Consul-only Raft.
    pub async fn with_consul_raft(
        naming_store: Option<Arc<crate::naming_store::ConsulNamingStore>>,
        registry: Arc<InstanceCheckRegistry>,
        acl_enabled: bool,
        db: Arc<DB>,
        consul_raft: Arc<ConsulRaftWriter>,
        table_index: ConsulTableIndex,
        dc_config: ConsulDatacenterConfig,
    ) -> Self {
        let naming_store =
            naming_store.unwrap_or_else(|| Arc::new(crate::naming_store::ConsulNamingStore::new()));

        let config = ConsulPluginConfig {
            enabled: true,
            acl_enabled,
            initial_management_token: None,
            register_self: false,
            dc_config: dc_config.clone(),
            ..ConsulPluginConfig::default()
        };
        let plugin = Self {
            config,
            dc_config,
            inner: std::sync::OnceLock::new(),
            background_tasks: std::sync::Mutex::new(Vec::new()),
            xds_shutdown_txs: std::sync::Mutex::new(Vec::new()),
        };

        let connect_ca = ConsulConnectCAService::with_raft(db.clone(), consul_raft.clone())
            .with_datacenter(plugin.dc_config.datacenter.clone());
        let inner = plugin
            .build_inner_cluster(
                naming_store,
                registry,
                db,
                consul_raft,
                table_index,
                connect_ca,
                ConsulLockDelay::default(),
                None,
            )
            .await;
        let _ = plugin.inner.set(inner);
        plugin
    }

    // ========================================================================
    // Public accessors for backward compatibility with consul_init.rs
    // ========================================================================

    /// Get the agent service. Panics if not initialized.
    pub fn agent(&self) -> &ConsulAgentService {
        &self.inner().agent
    }

    /// Get the session service. Panics if not initialized.
    pub fn session(&self) -> &ConsulSessionService {
        &self.inner().session
    }

    /// Get the KV service. Panics if not initialized.
    pub fn kv(&self) -> &ConsulKVService {
        &self.inner().kv
    }

    /// Get the registry. Panics if not initialized.
    pub fn registry(&self) -> &Arc<InstanceCheckRegistry> {
        &self.inner().registry
    }

    /// Get the event service. Panics if not initialized.
    pub fn event_service(&self) -> &ConsulEventService {
        &self.inner().event
    }

    /// Keep the xDS shutdown senders alive until `shutdown()`.
    ///
    /// Both the sync bridge loop and tonic's `serve_with_shutdown` treat a
    /// resolved `oneshot::Receiver` as a stop signal. If the senders are
    /// dropped when `start_background_tasks()` returns, the bridge exits on
    /// its first `select!` and the ADS server shuts down right after startup.
    fn retain_xds_shutdown_senders(
        &self,
        bridge_tx: tokio::sync::oneshot::Sender<()>,
        grpc_tx: tokio::sync::oneshot::Sender<()>,
    ) {
        let mut guard = self
            .xds_shutdown_txs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // A repeated start replaces the previous senders, which stops the
        // previous loops cleanly before new ones are spawned.
        *guard = vec![bridge_tx, grpc_tx];
    }
}

/// Spawn a background task and record its `JoinHandle` so `shutdown()` can
/// abort every loop started by `start_background_tasks`.
fn spawn_background(
    handles: &mut Vec<tokio::task::JoinHandle<()>>,
    fut: impl std::future::Future<Output = ()> + Send + 'static,
) {
    handles.push(tokio::spawn(fut));
}

// Implement the unified ProtocolAdapterPlugin SPI
#[async_trait::async_trait]
impl ProtocolAdapterPlugin for ConsulPlugin {
    fn name(&self) -> &str {
        "consul-compatibility"
    }

    fn protocol(&self) -> &str {
        "consul"
    }

    fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    fn default_port(&self) -> u16 {
        self.dc_config.consul_port
    }

    fn http_workers(&self) -> usize {
        self.config.http_workers
    }

    fn required_column_families(&self) -> Vec<String> {
        // Health check *definitions* are replicated through Raft as a
        // deliberate divergence from Consul's agent-local DataDir; see
        // `snapshot_column_families`. The list itself is shared with the
        // standalone RocksDB helper so the two paths cannot drift.
        crate::constants::CONSUL_COLUMN_FAMILIES
            .iter()
            .map(|name| name.to_string())
            .collect()
    }

    async fn init(&self, ctx: &batata_plugin::PluginContext) -> anyhow::Result<()> {
        // If inner is already set (legacy constructor), just log and return.
        if self.inner.get().is_some() {
            tracing::info!(
                "Consul compatibility plugin already initialized (legacy constructor) (dc={}, version={})",
                self.dc_config.datacenter,
                self.dc_config.consul_version
            );
            return Ok(());
        }

        tracing::info!(
            "Initializing Consul compatibility plugin (dc={}, version={})",
            self.dc_config.datacenter,
            self.dc_config.consul_version
        );

        // Extract cluster context. Missing or wrong-typed dependencies are
        // startup errors, not a silent downgrade to standalone/in-memory mode.
        let is_cluster = *ctx.get_required::<bool>(context_keys::IS_CLUSTER)?;
        let raft_node = ctx.get::<batata_consistency::RaftNode>(context_keys::RAFT_NODE);
        if is_cluster && raft_node.is_none() {
            return Err(anyhow::anyhow!(
                "Consul cluster mode requires '{}' for replicated state",
                context_keys::RAFT_NODE
            ));
        }

        // Prefer the normalized single-Arc value. The legacy double-Arc key is
        // still accepted so older producers keep working.
        let cluster_manager: Option<Arc<dyn batata_common::ClusterManager>> =
            match ctx.get_shared_required::<dyn batata_common::ClusterManager>(
                context_keys::CLUSTER_MANAGER_TYPED,
            ) {
                Ok(manager) => Some(manager),
                Err(typed_error) => {
                    match ctx.get::<Arc<dyn batata_common::ClusterManager>>(
                        context_keys::CLUSTER_MANAGER,
                    ) {
                        Some(legacy) => {
                            tracing::warn!(
                                "Using legacy double-Arc '{}' key ({}); producers should insert '{}'",
                                context_keys::CLUSTER_MANAGER,
                                typed_error,
                                context_keys::CLUSTER_MANAGER_TYPED
                            );
                            Some((*legacy).clone())
                        }
                        None if is_cluster => {
                            return Err(anyhow::anyhow!(
                                "Consul cluster mode requires '{}': {}",
                                context_keys::CLUSTER_MANAGER_TYPED,
                                typed_error
                            ));
                        }
                        None => None,
                    }
                }
            };

        // Create Consul naming store and result handler.
        //
        // The index provider is created exactly once and threaded into both the
        // result handler and the inner services. Health-check state changes bump
        // the index on the result handler's instance; blocking queries observe
        // the index on `inner.index_provider`. They must be the same instance,
        // otherwise `X-Consul-Index` never advances for health changes and
        // `WaitIndex` watchers on `/v1/health/*` never wake.
        let consul_naming_store = Arc::new(crate::naming_store::ConsulNamingStore::new());
        let consul_index_provider = Arc::new(ConsulIndexProvider::new());
        let consul_result_handler = Arc::new(crate::result_handler::ConsulResultHandler::new(
            consul_naming_store.clone(),
            consul_index_provider.clone(),
        ));
        let consul_registry = Arc::new(InstanceCheckRegistry::new(
            consul_result_handler.clone() as Arc<dyn batata_plugin::HealthCheckResultHandler>
        ));

        // Isolated unit tests may omit the storage mode; default to the
        // historical embedded standalone path in that case. Production
        // wiring always inserts STORAGE_MODE before plugin init.
        let storage_mode = ctx
            .get::<batata_persistence::model::StorageMode>(context_keys::STORAGE_MODE)
            .map(|mode| *mode)
            .unwrap_or(batata_persistence::model::StorageMode::StandaloneEmbedded);
        let db_backed = storage_mode == batata_persistence::model::StorageMode::ExternalDb;

        let mut inner = if is_cluster {
            let store = if db_backed {
                let db_conn = ctx
                    .get::<sea_orm::DatabaseConnection>(context_keys::DATABASE)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "Consul ExternalDb storage requires '{}'",
                            context_keys::DATABASE
                        )
                    })?;
                crate::migration::run_consul_migrations_with_lock(db_conn.as_ref())
                    .await
                    .map_err(|e| anyhow::anyhow!("Consul database migrations failed: {}", e))?;
                let store: Arc<dyn crate::store::ConsulStore> = Arc::new(
                    crate::store::sql::SqlConsulStore::new((*db_conn).clone())
                        .await
                        .map_err(|e| {
                            anyhow::anyhow!("Consul SQL store initialization failed: {}", e)
                        })?,
                );
                Some(store)
            } else {
                None
            };
            self.init_cluster(
                raft_node.clone(),
                consul_naming_store,
                consul_registry,
                (*consul_index_provider).clone(),
                store,
            )
            .await?
        } else {
            match storage_mode {
                batata_persistence::model::StorageMode::ExternalDb => {
                    let db_conn = ctx
                        .get::<sea_orm::DatabaseConnection>(context_keys::DATABASE)
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "Consul ExternalDb storage requires '{}'",
                                context_keys::DATABASE
                            )
                        })?;
                    crate::migration::run_consul_migrations_with_lock(db_conn.as_ref())
                        .await
                        .map_err(|e| anyhow::anyhow!("Consul database migrations failed: {}", e))?;
                    let store: Arc<dyn crate::store::ConsulStore> = Arc::new(
                        crate::store::sql::SqlConsulStore::new((*db_conn).clone())
                            .await
                            .map_err(|e| {
                                anyhow::anyhow!("Consul SQL store initialization failed: {}", e)
                            })?,
                    );
                    consul_index_provider
                        .attach_store(store.clone())
                        .await
                        .map_err(|e| {
                            anyhow::anyhow!("failed to restore Consul table indexes: {e}")
                        })?;
                    tracing::info!(
                        "Consul standalone state persisted in the shared external database"
                    );
                    // Consul state lives in the shared external database; no
                    // plugin-owned RocksDB is needed.
                    let (placeholder_db, placeholder_dir) = crate::kv::open_temp_consul_db();
                    self.build_inner_standalone(
                        consul_naming_store,
                        consul_registry,
                        (*consul_index_provider).clone(),
                        placeholder_db,
                        Some(placeholder_dir),
                        Some(store),
                    )
                    .await
                }
                _ => {
                    // Embedded standalone shares the core RocksDB instance so
                    // Consul state lives beside the rest of the server data.
                    // Fall back to the legacy plugin-owned DB when the core
                    // handle is not exposed.
                    let (db, source) = match ctx.get::<rocksdb::DB>(context_keys::ROCKS_DB) {
                        Some(db) => (db, "shared core RocksDB".to_string()),
                        None => {
                            let data_dir = ctx.get_required::<String>(context_keys::DATA_DIR)?;
                            let db =
                                crate::kv::open_persistent_consul_db(&data_dir).map_err(|e| {
                                    anyhow::anyhow!(
                                        "Consul standalone storage initialization failed: {}",
                                        e
                                    )
                                })?;
                            (db, format!("{}/consul", data_dir))
                        }
                    };
                    consul_index_provider.attach_db(db.clone()).map_err(|e| {
                        anyhow::anyhow!("failed to restore Consul table indexes: {e}")
                    })?;
                    tracing::info!("Consul standalone state persisted in {}", source);
                    self.build_inner_standalone(
                        consul_naming_store,
                        consul_registry,
                        (*consul_index_provider).clone(),
                        db,
                        None,
                        None,
                    )
                    .await
                }
            }
        };

        // Set cluster manager for cluster-aware Consul endpoints
        if let Some(cm) = cluster_manager {
            tracing::info!("Consul plugin using real ClusterManager for cluster-aware endpoints");
            inner.cluster_manager = Some(cm);
        }

        // Pick up the DistroProtocol so `start_background_tasks` can gate the
        // health check reactor to the responsible node in cluster mode. We
        // thread this via `ConsulPluginInner` rather than constructing the
        // chain here because the reactor itself is created later inside
        // `start_background_tasks`.
        if is_cluster {
            inner.distro_protocol = Some(
                ctx.get_required::<batata_core::service::distro::DistroProtocol>(
                    context_keys::DISTRO_PROTOCOL,
                )?,
            );

            // The reactor wiring (later in start_background_tasks) installs the
            // Raft replicator + apply hook on the registry.
            inner.raft_node_for_health = raft_node;
        }

        // Wire ConsulResultHandler to session/kv/check_index for:
        // - on_deregister: check_id → service_id → store_key chain
        // - on_check_critical: session invalidation + KV lock release
        consul_result_handler.set_services(
            inner.health.check_index(),
            Arc::new(inner.session.clone()),
            Arc::new(inner.kv.clone()),
            inner.raft_writer.clone(),
            self.dc_config.node_name.clone(),
        );

        self.inner
            .set(inner)
            .map_err(|_| anyhow::anyhow!("ConsulPlugin::init() called more than once"))?;

        tracing::info!("Consul compatibility plugin initialized successfully");
        Ok(())
    }

    async fn shutdown(&self) -> anyhow::Result<()> {
        tracing::info!("Consul compatibility plugin shutting down");

        // Signal graceful shutdown before aborting: the sync bridge exits via
        // its `select!` branch and tonic drains in-flight ADS streams.
        let mut shutdown_txs = self
            .xds_shutdown_txs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for tx in shutdown_txs.drain(..) {
            let _ = tx.send(());
        }
        drop(shutdown_txs);

        // Abort every long-lived loop started by `start_background_tasks`.
        // Dropping a JoinHandle only detaches the task, so abort explicitly to
        // stop probes, heartbeats and auto-registration after shutdown.
        let mut guard = self
            .background_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for handle in guard.drain(..) {
            handle.abort();
        }

        Ok(())
    }

    fn configure(&self, cfg: &mut actix_web::web::ServiceConfig) {
        let inner = self.inner();
        let cm = inner
            .cluster_manager
            .clone()
            .expect("ConsulPlugin::init() must inject cluster_manager before configure()");

        // ConsulOperatorService is ClusterManager-backed; construct fresh per
        // configure() call so each actix worker gets its own Data instance.
        // Pass the RaftNode handle so transfer_leader can trigger elections.
        let operator = crate::operator::ConsulOperatorService::with_datacenter_and_raft(
            cm.clone(),
            inner.dc_config.datacenter.clone(),
            inner.raft_node_for_health.clone(),
        );
        let read_policy: std::sync::Arc<dyn crate::read_consistency::ConsulReadPolicy> =
            std::sync::Arc::new(crate::read_consistency::RaftReadPolicy::new(
                inner.raft_writer.clone(),
                inner.dc_config.node_id.clone(),
                inner.dc_config.consul_port,
            ));

        cfg.app_data(actix_web::web::Data::from(inner.naming_store.clone()))
            .app_data(actix_web::web::Data::new(inner.agent.clone()))
            .app_data(actix_web::web::Data::new(inner.health.clone()))
            .app_data(actix_web::web::Data::new(inner.kv.clone()))
            .app_data(actix_web::web::Data::new(inner.catalog.clone()))
            .app_data(actix_web::web::Data::new(inner.acl.clone()))
            .app_data(actix_web::web::Data::new(inner.session.clone()))
            .app_data(actix_web::web::Data::new(inner.event.clone()))
            .app_data(actix_web::web::Data::new(inner.query.clone()))
            .app_data(actix_web::web::Data::from(inner.peering.clone()))
            .app_data(actix_web::web::Data::new(inner.config_entry.clone()))
            .app_data(actix_web::web::Data::new(inner.connect.clone()))
            .app_data(actix_web::web::Data::new(inner.connect_ca.clone()))
            .app_data(actix_web::web::Data::new(inner.coordinate.clone()))
            .app_data(actix_web::web::Data::new(inner.snapshot.clone()))
            .app_data(actix_web::web::Data::new(operator))
            .app_data(actix_web::web::Data::new(inner.namespace_service.clone()))
            .app_data(actix_web::web::Data::new(inner.partition_service.clone()))
            .app_data(actix_web::web::Data::new(inner.dc_config.clone()))
            .app_data(actix_web::web::Data::new(inner.index_provider.clone()))
            .app_data(actix_web::web::Data::new(cm))
            .app_data(actix_web::web::Data::new(read_policy))
            .service(
                crate::route::routes().wrap(crate::read_consistency::ConsulReadConsistency::new()),
            );
    }

    async fn start_background_tasks(&self) -> anyhow::Result<()> {
        let inner = self.inner();
        let mut handles: Vec<tokio::task::JoinHandle<()>> = Vec::new();

        // Auto-register Consul service if enabled
        if self.config.register_self {
            tracing::info!("Auto-registering Consul service...");
            let agent = inner.agent.clone();
            let dc_config = self.dc_config.clone();
            spawn_background(&mut handles, async move {
                tokio::time::sleep(Duration::from_secs(2)).await;
                if let Err(e) = agent.register_consul_service(&dc_config).await {
                    tracing::error!("Failed to auto-register Consul service: {}", e);
                }
            });
        }

        // TTL monitor
        tracing::info!("Starting Consul TTL monitor...");
        let ttl_monitor = TtlMonitor::new(inner.registry.clone());
        spawn_background(&mut handles, async move {
            ttl_monitor.start().await;
        });

        // Deregister monitor (5s interval for responsive service cleanup)
        tracing::info!("Starting Consul deregister monitor...");
        let deregister_monitor = DeregisterMonitor::new(inner.registry.clone(), 5);
        spawn_background(&mut handles, async move {
            deregister_monitor.start().await;
        });

        // Vivaldi coordinate refresh task (cluster mode only).
        //
        // Every 60 seconds, ping each cluster member over TCP (to consul_port)
        // to measure RTT, then feed the RTT into the Vivaldi algorithm.
        // This populates real coordinates over time so `/v1/coordinate/nodes`
        // returns latency-aware data.
        if let Some(ref cm) = inner.cluster_manager {
            tracing::info!("Starting Consul Vivaldi coordinate task...");
            let coord_svc = Arc::new(inner.coordinate.clone());
            let cm_clone = cm.clone();
            let dc_config = self.dc_config.clone();
            spawn_background(&mut handles, async move {
                let mut interval = tokio::time::interval(Duration::from_secs(60));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                interval.tick().await; // skip initial firing
                let self_node = dc_config.node_name.clone();
                let port = dc_config.consul_port;
                loop {
                    interval.tick().await;
                    let members = cm_clone.all_members_extended();
                    for member in &members {
                        if cm_clone.is_self(&member.address) {
                            continue;
                        }
                        let addr = format!("{}:{}", member.ip, port);
                        // Measure TCP connect RTT (reasonable proxy for path latency)
                        let start = std::time::Instant::now();
                        let res = tokio::time::timeout(
                            Duration::from_secs(2),
                            tokio::net::TcpStream::connect(&addr),
                        )
                        .await;
                        let rtt = start.elapsed();
                        if matches!(res, Ok(Ok(_))) {
                            // Use remote node's last known coord (default for new peers)
                            let remote_node = format!("node-{}", member.ip.replace('.', "-"));
                            let remote_coord = coord_svc
                                .coordinates_arc()
                                .get(&format!("{}:", remote_node))
                                .map(|r| r.value().coord.clone())
                                .unwrap_or_default();
                            coord_svc.apply_rtt_measurement(
                                &self_node,
                                &remote_node,
                                &remote_coord,
                                rtt,
                            );
                        }
                    }
                }
            });
        }

        // Active health check execution (HTTP/TCP/gRPC/MySQL).
        // Creates a reactor for the Consul registry. When checks are registered
        // with HTTP/TCP/gRPC type, the reactor periodically executes them.
        {
            // Registry-only reactor: Consul checks live in the plugin's own
            // `InstanceCheckRegistry`, so there are no Nacos instances to scan.
            // Constructing a dummy `NamingService` here would only produce an
            // always-empty scan while pretending the dependency is real.
            let hc_config = Arc::new(batata_naming::healthcheck::HealthCheckConfig::default());
            let reactor = batata_naming::healthcheck::HealthCheckReactor::new_registry_only(
                hc_config.clone(),
            );
            reactor.set_registry(inner.registry.clone());

            // Cluster mode: install the Raft replicator + apply hook so
            // every node's `InstanceCheckRegistry` converges through Raft.
            // A probe result is written from whichever node ran the probe
            // (`replicate_status` forwards the write to the leader), and the
            // apply hook updates the local registry on every node. No
            // sharding gate is installed here; see the NOTE below.
            // See `project_health_status_raft_sync_plan.md`.
            if let Some(ref raft) = inner.raft_node_for_health {
                use batata_naming::healthcheck::raft_replicator::{
                    RaftHealthReplicator, RegistryApplyHook,
                };
                inner
                    .registry
                    .set_replicator(Arc::new(RaftHealthReplicator::new(raft.clone())));
                let hook = Arc::new(RegistryApplyHook::new(inner.registry.clone()));
                let raft_for_hook = raft.clone();
                spawn_background(&mut handles, async move {
                    raft_for_hook.register_health_check_hook(hook).await;
                });
                tracing::info!("Consul reactor wired to Raft for cluster-wide health status sync");
            }

            // NOTE: deliberately **no** target-address sharding here, unlike
            // the Nacos path.
            //
            // The sharding gate in `HealthCheckReactor`'s
            // `ScheduleRegistryCheck` arm assumes every node schedules every
            // check. That assumption holds for Nacos (distro replicates the
            // instance, so every node creates a probe task and exactly the
            // hashed owner runs it), but not for Consul: an agent check
            // exists only on the node that served `/v1/agent/*/register`, and
            // only that node schedules a probe task for it (via
            // `set_check_scheduler` and the local-registry scan below).
            //
            // Gating that node by `responsible_id()` (the probed `ip:port`)
            // therefore leaves the check with no prober at all whenever the
            // hashed owner is a different node: the owner has no task for a
            // check it never saw, and the registering node keeps skipping its
            // own. Observed as `TestHealthCheckTCPExecutes` /
            // `TestHealthCheckTCPReachableStaysPassing` failing only in
            // cluster mode (e.g. `127.0.0.1:8500` hashes to node 2 while the
            // client registered on node 1).
            //
            // Upstream Consul behaves exactly like the un-gated version:
            // each agent probes its own local checks and nothing is sharded.
            // Cluster-wide visibility is preserved because results still
            // replicate through the `RaftHealthReplicator` wired above.

            // Wire the check scheduler so new active check registrations are auto-scheduled
            let reactor_ref = Arc::new(reactor);
            let reactor_for_scheduler = reactor_ref.clone();
            inner.health.set_check_scheduler(Arc::new(move |check_key| {
                reactor_for_scheduler.schedule_registry_check(check_key);
            }));

            // Schedule any active checks that were registered before this
            // point. Checks replicated from another node are skipped: only
            // the node that registered a check probes it, and its result
            // arrives here through the Raft health channel.
            for (config, _status) in inner.registry.get_all_checks() {
                if config.check_type.is_active() && inner.health.owns_check(&config.node) {
                    reactor_ref.schedule_registry_check(&config.registry_key());
                }
            }

            tracing::info!("Consul active health check reactor started");
        }

        // Periodic alias check sync — mirrors aliased service/node check
        // status into alias checks. Runs every 5s so active checks (whose
        // status changes via update_check_result, not TTL update) are also
        // reflected in their alias checks.
        //
        // Why polling instead of event-driven: an alias has to be re-synced
        // whenever *any* check of the aliased service/node changes, and the
        // result handler — the natural hook — does not own the health service
        // (it only sees `naming_store` + `index_provider`). Wiring it up would
        // add a circular dependency between the two for a rarely used
        // feature. The poll itself is near-free when no alias check exists:
        // `sync_alias_checks` iterates `alias_map` and returns immediately if
        // it is empty. Worst case is a <=5s propagation delay, which matches
        // how slowly Consul alias status is expected to move anyway.
        let health_for_alias = inner.health.clone();
        spawn_background(&mut handles, async move {
            let mut interval = tokio::time::interval(Duration::from_secs(5));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval.tick().await; // skip initial firing
            loop {
                interval.tick().await;
                health_for_alias.sync_alias_checks().await;
            }
        });

        // Session TTL cleanup — leader-only, routes destroys through Raft.
        //
        // Before this fix every node independently swept its own RocksDB,
        // producing divergent state in a multi-node cluster (leader and
        // followers could disagree about which sessions had expired).
        // Now only the leader decides, and the decisions replicate via
        // `SessionDestroy` Raft entries so all nodes apply the same
        // cleanup in the same order. The sweep still runs on every node
        // (cheap) so that leader changes don't stall cleanup.
        let session_svc = inner.session.clone();
        let kv_svc = inner.kv.clone();
        spawn_background(&mut handles, async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                // `cleanup_expired_via_raft` internally checks leader
                // status and routes each destroy through Raft. It's a
                // no-op on followers.
                let _ = session_svc.cleanup_expired_via_raft(&kv_svc).await;
            }
        });

        // Peering stream heartbeat maintenance.
        //
        // Refreshes `stream_status.last_heartbeat` for every active peering so
        // that stream status reflects a live connection during Phase 1 (no
        // real gRPC stream). Runs every 30s; cheap in-memory updates only.
        let peering_svc = inner.peering.clone();
        spawn_background(&mut handles, async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval.tick().await; // skip initial firing
            loop {
                interval.tick().await;
                for peering in peering_svc.list_peerings() {
                    if peering.state == crate::peering::PeeringState::Active {
                        peering_svc.update_stream_heartbeat(&peering.name);
                    }
                }
            }
        });

        // Peering stream replication (Phase 2: pull mode).
        //
        // Periodically polls each active peering's remote server address to
        // fetch service catalog + health data and import it locally. Runs every
        // 30s; failures are logged and do not interrupt the loop.
        let peering_svc_repl = inner.peering.clone();
        spawn_background(&mut handles, async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval.tick().await; // skip initial firing
            loop {
                interval.tick().await;
                let peers: Vec<String> = peering_svc_repl
                    .list_peerings()
                    .into_iter()
                    .filter(|p| {
                        p.state == crate::peering::PeeringState::Active
                            && !p.peer_server_addresses.is_empty()
                    })
                    .map(|p| p.name)
                    .collect();
                for name in peers {
                    if let Err(e) = peering_svc_repl.replicate_from_peer(&name).await {
                        tracing::warn!(
                            peer = %name,
                            "peering replication failed: {}",
                            e
                        );
                    }
                }
            }
        });

        // Connect xDS gRPC server (Envoy ADS).
        //
        // Publishes Consul services as xDS Cluster (CDS) and
        // ClusterLoadAssignment (EDS) resources on `dc_config.grpc_port`.
        // Envoy sidecars bootstrapped via `/v1/connect/proxy/:service_id`
        // connect here to discover backend services.
        let xds_server = create_xds_server();
        // Give the bridge the discovery-chain compiler so service-router /
        // service-splitter / service-resolver config entries reach Envoy as
        // RDS resources instead of staying HTTP-only.
        let bridge = Arc::new(
            ConsulSyncBridge::new(inner.naming_store.clone(), xds_server.clone())
                .with_connect_service(Arc::new(inner.connect.clone()))
                .with_connect_ca(
                    inner.connect_ca.clone(),
                    "consul",
                    &self.dc_config.datacenter,
                ),
        );
        // Retain both shutdown senders for the plugin lifetime. Dropping them
        // here resolves the receivers immediately: the 5-second sync loop
        // returns and `serve_with_shutdown` stops the ADS server at startup.
        let bridge_shutdown_tx = bridge.start();

        let grpc_port = self.dc_config.grpc_port;
        let addr: std::net::SocketAddr = format!("0.0.0.0:{}", grpc_port)
            .parse()
            .map_err(|e| anyhow::anyhow!("invalid Consul xDS gRPC address: {e}"))?;
        // Bind synchronously: a port conflict now fails plugin startup instead
        // of being swallowed as a log line from a detached background task.
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(|e| anyhow::anyhow!("failed to bind Consul xDS gRPC port {grpc_port}: {e}"))?;
        let xds_server_clone = xds_server.clone();
        let (grpc_shutdown_tx, grpc_shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        self.retain_xds_shutdown_senders(bridge_shutdown_tx, grpc_shutdown_tx);

        spawn_background(&mut handles, async move {
            tracing::info!(port = grpc_port, "Starting Consul Connect xDS gRPC server");
            if let Err(e) = batata_mesh::start_xds_grpc_server_on_listener(
                xds_server_clone,
                listener,
                grpc_shutdown_rx,
            )
            .await
            {
                tracing::error!(error = %e, "Consul Connect xDS gRPC server failed");
            }
        });

        // Retain the handles so `shutdown()` can abort all of these loops.
        *self
            .background_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = handles;

        Ok(())
    }
}

impl ConsulPlugin {
    /// Initialize in cluster mode using the core Raft group.
    async fn init_cluster(
        &self,
        raft_node: Option<Arc<batata_consistency::RaftNode>>,
        consul_naming_store: Arc<crate::naming_store::ConsulNamingStore>,
        consul_registry: Arc<InstanceCheckRegistry>,
        index_provider: ConsulTableIndex,
        store: Option<Arc<dyn crate::store::ConsulStore>>,
    ) -> anyhow::Result<ConsulPluginInner> {
        let Some(core_raft) = raft_node else {
            return Err(anyhow::anyhow!(
                "Core Raft node not available for Consul cluster mode"
            ));
        };

        // Reuse the caller-supplied table index so it stays shared with the
        // ConsulResultHandler (see `build_inner_standalone`).
        let table_index = index_provider;
        let db_backed_cfs = store.is_some();

        // Attach durable storage before the FSM can apply any entry. This is
        // the upstream-equivalent `index` table restore: X-Consul-Index must
        // continue from the last committed value after a full restart.
        // In `ExternalDb` mode all `consul_indexes` live in the DB, while the
        // Raft apply hook still persists Raft-owned table indexes through the
        // SQL `IndexSink`.
        let db = core_raft.db();
        match store.as_ref() {
            Some(store) => {
                table_index
                    .attach_store(store.clone())
                    .await
                    .map_err(|e| anyhow::anyhow!("failed to restore Consul table indexes: {e}"))?;
                tracing::info!(
                    "Consul cluster hybrid storage: catalog/health/service state in Raft+RocksDB, KV/Session/ACL/Indexes in shared external database"
                );
            }
            None => {
                table_index
                    .attach_db(db.clone())
                    .map_err(|e| anyhow::anyhow!("failed to restore Consul table indexes: {e}"))?;
            }
        }

        // Create the plugin handler and capture its apply-hook slot before
        // the handler is moved into the Raft state machine. The slot is a
        // shared `Arc<RwLock<_>>`, so installing the concrete hook after
        // registration is still visible to the handler inside Raft.
        let plugin_handler =
            crate::raft::plugin_handler::ConsulRaftPluginHandler::new_arc_with_db_backed_cfs(
                table_index.clone(),
                db_backed_cfs,
            );
        let apply_hook_slot = plugin_handler.apply_hook();

        if let Err(e) = core_raft.register_plugin(plugin_handler).await {
            return Err(anyhow::anyhow!(
                "Failed to register Consul Raft plugin: {e}"
            ));
        }
        tracing::info!("Consul Raft plugin handler registered with core Raft");

        // Create the CA service before installing the apply-back hook: the
        // hook holds a clone so it can refresh follower-side CA material from
        // RocksDB after a committed CA/intention apply.
        let consul_writer = Arc::new(ConsulRaftWriter::new(core_raft.clone()));
        let connect_ca = ConsulConnectCAService::with_raft(db.clone(), consul_writer.clone())
            .with_datacenter(self.dc_config.datacenter.clone());

        // One shared wall-clock map per node: the apply hook records committed
        // session destroys on every node, and the leader-side write guard
        // enforces them before accepting a reacquire.
        let lock_delay = ConsulLockDelay::default();
        let mut lock_delay_guard =
            crate::lock_delay::ConsulLockDelayGuard::new(lock_delay.clone(), db.clone());
        if let Some(ref store) = store {
            lock_delay_guard = lock_delay_guard.with_store(store.clone());
        }
        let guard: Arc<dyn batata_consistency::raft::RaftWriteGuard> = Arc::new(lock_delay_guard);
        core_raft.register_write_guard(guard).await;

        // Install the apply-back hook: when the state machine applies a
        // `CatalogRegister`/`CatalogDeregister` log entry, update the
        // in-memory `ConsulNamingStore` on ALL nodes (leader + followers).
        // Without this, followers only see new registrations in RocksDB,
        // and `ConsulNamingStore::get_service_entries` — the actual query
        // path — returns stale/empty results. CA/intention applies also
        // refresh the Connect CA service carried by the same hook.
        {
            let hook: Arc<dyn crate::raft::ConsulApplyHook> = Arc::new(
                NamingStoreApplyHook::new(consul_naming_store.clone(), consul_registry.clone())
                    .with_connect_ca(connect_ca.clone())
                    .with_lock_delay(lock_delay.clone()),
            );
            crate::raft::apply_hook::install_apply_hook(&apply_hook_slot, hook);
            tracing::info!("Consul apply-back hook installed (NamingStoreApplyHook)");
        }

        // Cold-start recovery: after the hook is installed, rehydrate the
        // in-memory naming store from committed catalog data in RocksDB.
        // New applies after this point flow through the hook naturally,
        // so we only need to replay what was already committed.
        replay_catalog_from_db(&db, &consul_naming_store);

        Ok(self
            .build_inner_cluster(
                consul_naming_store,
                consul_registry,
                db,
                consul_writer,
                table_index,
                connect_ca,
                lock_delay,
                store,
            )
            .await)
    }
}

/// Standalone persistent write mirroring the cluster FSM's CF/key layout.
///
/// Cluster mode writes these CFs through `ConsulRaftPluginHandler`; embedded
/// standalone has no Raft log, so it writes the exact same bytes directly.
/// The replay helpers below then restore the identical terminal state.
pub(crate) fn standalone_put(db: &DB, cf: &str, key: &str, value: &[u8]) {
    if let Some(handle) = db.cf_handle(cf)
        && let Err(e) = db.put_cf(handle, key.as_bytes(), value)
    {
        tracing::error!("Failed to persist {}:{} to RocksDB: {}", cf, key, e);
    }
}

/// Standalone persistent delete mirroring the cluster FSM's CF/key layout.
pub(crate) fn standalone_delete(db: &DB, cf: &str, key: &str) {
    if let Some(handle) = db.cf_handle(cf)
        && let Err(e) = db.delete_cf(handle, key.as_bytes())
    {
        tracing::error!("Failed to delete {}:{} from RocksDB: {}", cf, key, e);
    }
}

/// Rehydrate the in-memory `ConsulNamingStore` from committed catalog data.
///
/// The apply-back hook keeps followers up to date while they are running, so
/// this only has to replay what was already committed before this node's
/// store existed: cold start, and recovery after a snapshot install.
///
/// Public so the multi-node tests exercise the same recovery path production
/// uses, instead of a copy that can silently drift from it.
pub fn replay_catalog_from_db(db: &DB, store: &ConsulNamingStore) -> usize {
    use batata_plugin::PluginNamingStore;

    let Some(cf) = db.cf_handle(CF_CONSUL_CATALOG) else {
        return 0;
    };
    let mut count = 0usize;
    for item in db.iterator_cf(cf, rocksdb::IteratorMode::Start) {
        let Ok((k, v)) = item else { continue };
        let Ok(key) = std::str::from_utf8(&k) else {
            continue;
        };
        let data = bytes::Bytes::copy_from_slice(&v);
        if store.register(key, data).is_ok() {
            count += 1;
        }
    }
    tracing::info!("Consul catalog replay complete: {} entries restored", count);
    count
}

/// Restore persisted health check configs from RocksDB into `registry`.
///
/// Uses [`InstanceCheckRegistry::restore_check`], never `register_check`:
/// a replica must neither reset a status that is already committed nor
/// schedule its own probe — only the node that owns a check probes it.
pub fn restore_checks_from_db(db: &DB, registry: &InstanceCheckRegistry) -> usize {
    let Some(cf) = db.cf_handle(crate::constants::CF_CONSUL_HEALTH_CHECKS) else {
        return 0;
    };
    let mut restored = 0usize;
    for (_key, value) in db.iterator_cf(cf, rocksdb::IteratorMode::Start).flatten() {
        match serde_json::from_slice::<InstanceCheckConfig>(&value) {
            Ok(config) => {
                registry.restore_check(config);
                restored += 1;
            }
            Err(e) => {
                tracing::warn!("Failed to restore health check config: {}", e);
            }
        }
    }
    if restored > 0 {
        tracing::info!("Restored {} health check configs from RocksDB", restored);
    }
    restored
}

impl PluginStateProvider for ConsulPlugin {
    fn plugin_state(&self) -> HashMap<String, Option<String>> {
        let mut state = HashMap::with_capacity(4);
        state.insert(
            "consul_enabled".to_string(),
            Some(format!("{}", self.config.enabled)),
        );
        state.insert(
            "consul_port".to_string(),
            Some(format!("{}", self.dc_config.consul_port)),
        );
        state.insert(
            "consul_version".to_string(),
            Some(self.dc_config.consul_version.clone()),
        );
        state.insert(
            "consul_acl_enabled".to_string(),
            Some(format!("{}", self.config.acl_enabled)),
        );
        state
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use batata_plugin::HealthCheckResultHandler;

    #[tokio::test]
    async fn test_consul_plugin_trait_impl() {
        // Verify ProtocolAdapterPlugin is correctly implemented
        let plugin = create_test_plugin().await;
        assert_eq!(ProtocolAdapterPlugin::name(&plugin), "consul-compatibility");
        assert_eq!(plugin.protocol(), "consul");
        assert!(plugin.is_enabled());
        assert_eq!(plugin.priority(), 0);
    }

    #[tokio::test]
    async fn test_consul_plugin_lifecycle() {
        let plugin = create_test_plugin().await;
        assert_eq!(ProtocolAdapterPlugin::name(&plugin), "consul-compatibility");
        let mut ctx = batata_plugin::PluginContext::new();
        ctx.insert(context_keys::IS_CLUSTER, Arc::new(false));
        assert!(plugin.init(&ctx).await.is_ok());
        assert!(plugin.shutdown().await.is_ok());
        assert_eq!(plugin.default_port(), 8500);
    }

    #[tokio::test]
    async fn test_consul_plugin_from_plugin_config() {
        let config = ConsulPluginConfig {
            enabled: true,
            dc_config: ConsulDatacenterConfig::new("dc1".to_string()),
            ..ConsulPluginConfig::default()
        };
        let plugin = ConsulPlugin::from_plugin_config(config);
        assert!(plugin.is_enabled());
        assert_eq!(plugin.protocol(), "consul");
        assert_eq!(plugin.default_port(), 8500);
        // inner is not yet initialized
        assert!(plugin.inner.get().is_none());
    }

    #[tokio::test]
    async fn test_consul_plugin_from_config_init() {
        let config = ConsulPluginConfig {
            enabled: true,
            dc_config: ConsulDatacenterConfig::new("dc1".to_string()),
            ..ConsulPluginConfig::default()
        };
        let plugin = ConsulPlugin::from_plugin_config(config);

        // Initialize in standalone mode with a private data directory.
        let dir = tempfile::tempdir().expect("tempdir");
        let mut ctx = batata_plugin::PluginContext::new();
        ctx.insert(context_keys::IS_CLUSTER, Arc::new(false));
        ctx.insert(
            context_keys::DATA_DIR,
            Arc::new(dir.path().to_string_lossy().into_owned()),
        );
        assert!(plugin.init(&ctx).await.is_ok());

        // inner is now initialized
        assert!(plugin.inner.get().is_some());

        // Services are accessible
        let inner = plugin.inner();
        assert_eq!(inner.dc_config.datacenter, "dc1");
    }

    #[tokio::test]
    async fn embedded_standalone_shares_core_rocksdb() {
        let (db, _dir) = crate::kv::open_temp_consul_db();
        let plugin = create_uninitialized_plugin();
        let mut ctx = batata_plugin::PluginContext::new();
        ctx.insert(context_keys::IS_CLUSTER, Arc::new(false));
        ctx.insert(
            context_keys::STORAGE_MODE,
            Arc::new(batata_persistence::model::StorageMode::StandaloneEmbedded),
        );
        ctx.insert(context_keys::ROCKS_DB, db.clone());
        plugin
            .init(&ctx)
            .await
            .expect("embedded standalone init must use shared core RocksDB");

        plugin
            .kv()
            .try_put("shared/key".into(), "value", None)
            .await
            .expect("write to shared core DB");
        let cf = db
            .cf_handle(crate::constants::CF_CONSUL_KV)
            .expect("KV column family must exist on shared DB");
        let stored = db
            .get_cf(cf, b"shared/key")
            .expect("read shared DB")
            .expect("KV row must be visible in the shared core RocksDB");
        assert!(
            std::str::from_utf8(&stored).unwrap().contains("shared/key"),
            "row must contain the written key"
        );
    }

    #[tokio::test]
    async fn standalone_kv_survives_plugin_restart() {
        use base64::Engine as _;

        let dir = tempfile::tempdir().expect("tempdir");
        let data_dir = dir.path().to_string_lossy().into_owned();
        let mut ctx = batata_plugin::PluginContext::new();
        ctx.insert(context_keys::IS_CLUSTER, Arc::new(false));
        ctx.insert(context_keys::DATA_DIR, Arc::new(data_dir.clone()));

        let new_plugin = || {
            ConsulPlugin::from_plugin_config(ConsulPluginConfig {
                enabled: true,
                dc_config: ConsulDatacenterConfig::new("dc1".to_string()),
                ..ConsulPluginConfig::default()
            })
        };

        {
            let plugin = new_plugin();
            plugin.init(&ctx).await.expect("first init");
            plugin
                .inner()
                .kv
                .put("restart/key".to_string(), "durable", None)
                .await;
        }

        let plugin = new_plugin();
        plugin.init(&ctx).await.expect("restart init");
        let pair = plugin
            .inner()
            .kv
            .get("restart/key")
            .await
            .expect("KV must survive a standalone restart");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(pair.value.expect("value"))
                .expect("base64 value"),
            b"durable"
        );
    }

    #[tokio::test]
    async fn standalone_inner_shares_caller_index_provider() {
        // Regression: `build_inner_standalone` used to create its own
        // `ConsulIndexProvider`, so the index that `ConsulResultHandler`
        // bumps on health transitions was a *different* instance from the one
        // HTTP handlers read. `X-Consul-Index` then never advanced for health
        // changes and `WaitIndex` watchers on /v1/health/* never woke.
        let plugin = ConsulPlugin::from_plugin_config(ConsulPluginConfig {
            enabled: true,
            dc_config: ConsulDatacenterConfig::new("dc1".to_string()),
            ..ConsulPluginConfig::default()
        });
        let index = ConsulIndexProvider::new();
        let store = Arc::new(crate::naming_store::ConsulNamingStore::new());
        let handler = Arc::new(crate::result_handler::ConsulResultHandler::new(
            store.clone(),
            Arc::new(index.clone()),
        ));
        let registry = Arc::new(InstanceCheckRegistry::new(
            handler.clone() as Arc<dyn batata_plugin::HealthCheckResultHandler>
        ));

        let (db, db_dir) = crate::kv::open_temp_consul_db();
        let inner = plugin
            .build_inner_standalone(store, registry, index.clone(), db, Some(db_dir), None)
            .await;

        let before = inner
            .index_provider
            .current_index(crate::index_provider::ConsulTable::Catalog);
        handler.on_health_changed("", "", "", "10.0.0.1", 8080, "", false);
        let after = inner
            .index_provider
            .current_index(crate::index_provider::ConsulTable::Catalog);

        assert!(
            after > before,
            "health change must advance the index observed by HTTP blocking queries"
        );
    }

    #[tokio::test]
    async fn standalone_session_destroy_releases_kv_lock() {
        // Regression: `build_inner_standalone` used to give session and KV
        // services separate temporary RocksDBs. `apply_session_destroy` scans
        // the `kidx:` session-to-key index written by KV lock acquisition;
        // with separate DBs the index was invisible, so destroying a session
        // left the KV key's Session set and Go SDK lock monitors never saw the
        // leader channel close (15s timeout in the Consul matrix).
        let plugin = ConsulPlugin::from_plugin_config(ConsulPluginConfig {
            enabled: true,
            dc_config: ConsulDatacenterConfig::new("dc1".to_string()),
            ..ConsulPluginConfig::default()
        });
        let index = ConsulIndexProvider::new();
        let store = Arc::new(crate::naming_store::ConsulNamingStore::new());
        let handler = Arc::new(crate::result_handler::ConsulResultHandler::new(
            store.clone(),
            Arc::new(index.clone()),
        ));
        let registry = Arc::new(InstanceCheckRegistry::new(
            handler.clone() as Arc<dyn batata_plugin::HealthCheckResultHandler>
        ));

        let (db, db_dir) = crate::kv::open_temp_consul_db();
        let inner = plugin
            .build_inner_standalone(store, registry, index, db, Some(db_dir), None)
            .await;

        let session = inner
            .session
            .create_session(crate::model::SessionCreateRequest::default())
            .await;
        inner
            .kv
            .put("standalone/lock".to_string(), "value", None)
            .await;
        assert!(
            inner
                .kv
                .acquire_session("standalone/lock", &session.id)
                .await,
            "lock acquisition must succeed"
        );

        assert!(
            inner.session.destroy_session(&session.id).await,
            "session destroy must succeed"
        );

        let pair = inner
            .kv
            .get("standalone/lock")
            .await
            .expect("released key must survive");
        assert!(
            pair.session.is_none(),
            "session destroy must clear the KV lock holder (shared DB)"
        );
        assert!(inner.session.get_session(&session.id).await.is_none());
    }

    #[tokio::test]
    async fn test_consul_plugin_double_init_legacy() {
        // Legacy constructor already initializes inner; init() should be a no-op
        let plugin = create_test_plugin().await;
        let mut ctx = batata_plugin::PluginContext::new();
        ctx.insert(context_keys::IS_CLUSTER, Arc::new(false));
        assert!(plugin.init(&ctx).await.is_ok());
        // Should not panic or error
    }

    #[tokio::test]
    async fn test_consul_plugin_state_provider() {
        let plugin = create_test_plugin().await;
        let state = plugin.plugin_state();
        assert_eq!(state.get("consul_enabled"), Some(&Some("true".to_string())));
        assert_eq!(state.get("consul_port"), Some(&Some("8500".to_string())));
        assert!(state.contains_key("consul_version"));
        assert_eq!(
            state.get("consul_acl_enabled"),
            Some(&Some("false".to_string()))
        );
        assert_eq!(state.len(), 4);
    }

    #[tokio::test]
    async fn test_consul_plugin_state_provider_disabled() {
        let config = ConsulPluginConfig {
            enabled: false,
            dc_config: ConsulDatacenterConfig::new("dc1".to_string()),
            ..ConsulPluginConfig::default()
        };
        let plugin = ConsulPlugin::from_plugin_config(config);
        let state = plugin.plugin_state();
        assert_eq!(
            state.get("consul_enabled"),
            Some(&Some("false".to_string()))
        );
    }

    /// Regression: `shutdown()` must abort every tracked background loop, not
    /// just log. Dropping a `JoinHandle` only detaches the task, so without an
    /// explicit abort the loop keeps running after the plugin is stopped.
    #[tokio::test]
    async fn test_shutdown_aborts_background_tasks() {
        let plugin = create_test_plugin().await;

        // Stand-in for one of the long-lived loops. Its oneshot sender is
        // dropped (and `rx` resolves) only when the task is actually aborted.
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let _keep = tx;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            }
        });
        plugin.background_tasks.lock().unwrap().push(handle);
        // Success path: a handle is tracked before shutdown.
        assert_eq!(plugin.background_tasks.lock().unwrap().len(), 1);

        plugin.shutdown().await.unwrap();

        // Guard: the loop must be aborted. If shutdown only drained/dropped
        // the handles without aborting, the sender stays alive and `rx` never
        // resolves, so this times out and fails.
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), rx)
                .await
                .is_ok(),
            "background tasks must be aborted on shutdown"
        );
        assert!(plugin.background_tasks.lock().unwrap().is_empty());
    }

    /// Regression: the xDS sync bridge and the ADS gRPC server both use a
    /// `oneshot::Receiver` as their shutdown signal. Dropping the senders when
    /// `start_background_tasks()` returns resolves them, so the 5-second sync
    /// loop returns and tonic's `serve_with_shutdown` stops the server right
    /// after startup. Both senders must survive until `shutdown()`.
    #[tokio::test]
    async fn test_xds_shutdown_senders_survive_startup() {
        use tokio::sync::oneshot::error::TryRecvError;

        let plugin = create_test_plugin().await;
        let (bridge_tx, mut bridge_rx) = tokio::sync::oneshot::channel::<()>();
        let (grpc_tx, mut grpc_rx) = tokio::sync::oneshot::channel::<()>();

        plugin.retain_xds_shutdown_senders(bridge_tx, grpc_tx);
        assert_eq!(plugin.xds_shutdown_txs.lock().unwrap().len(), 2);
        // Success path: neither receiver is resolved while the plugin holds
        // the senders. If they were dropped, both would be `Closed`.
        assert!(matches!(bridge_rx.try_recv(), Err(TryRecvError::Empty)));
        assert!(matches!(grpc_rx.try_recv(), Err(TryRecvError::Empty)));

        plugin.shutdown().await.unwrap();
        assert!(bridge_rx.try_recv().is_ok());
        assert!(grpc_rx.try_recv().is_ok());
        assert!(plugin.xds_shutdown_txs.lock().unwrap().is_empty());
    }

    fn create_uninitialized_plugin() -> ConsulPlugin {
        ConsulPlugin::from_plugin_config(ConsulPluginConfig {
            enabled: true,
            dc_config: ConsulDatacenterConfig::new("dc1".to_string()),
            ..ConsulPluginConfig::default()
        })
    }

    #[tokio::test]
    async fn init_requires_typed_is_cluster() {
        let plugin = create_uninitialized_plugin();
        let mut ctx = batata_plugin::PluginContext::new();

        let err = plugin
            .init(&ctx)
            .await
            .expect_err("a missing is_cluster key must fail startup");
        assert!(
            err.to_string().contains(context_keys::IS_CLUSTER),
            "the error must name the missing dependency: {err}"
        );

        ctx.insert(context_keys::IS_CLUSTER, Arc::new(1_u32));
        let err = plugin
            .init(&ctx)
            .await
            .expect_err("a wrong is_cluster type must fail startup");
        assert!(
            err.to_string().contains("expected"),
            "the error must distinguish wrong type from missing: {err}"
        );
    }

    #[tokio::test]
    async fn cluster_init_fails_fast_without_raft_node() {
        let plugin = create_uninitialized_plugin();
        let mut ctx = batata_plugin::PluginContext::new();
        ctx.insert(context_keys::IS_CLUSTER, Arc::new(true));

        let err = plugin
            .init(&ctx)
            .await
            .expect_err("cluster mode must never silently fall back to in-memory storage");
        assert!(
            err.to_string().contains(context_keys::RAFT_NODE),
            "the error must name the missing Raft dependency: {err}"
        );
        assert!(
            plugin.inner.get().is_none(),
            "a failed cluster init must not publish a degraded inner plugin"
        );
    }

    #[tokio::test]
    async fn standalone_init_accepts_typed_and_legacy_cluster_manager() {
        let manager: Arc<dyn batata_common::ClusterManager> =
            Arc::new(crate::route::tests::TestClusterManager::new());

        // Two live plugins need two RocksDB directories: RocksDB takes an
        // exclusive lock on its data directory.
        let typed_dir = tempfile::tempdir().expect("tempdir");
        let legacy_dir = tempfile::tempdir().expect("tempdir");

        let mut typed_ctx = batata_plugin::PluginContext::new();
        typed_ctx.insert(context_keys::IS_CLUSTER, Arc::new(false));
        typed_ctx.insert(
            context_keys::DATA_DIR,
            Arc::new(typed_dir.path().to_string_lossy().into_owned()),
        );
        typed_ctx.insert_shared(context_keys::CLUSTER_MANAGER_TYPED, manager.clone());
        let typed = create_uninitialized_plugin();
        typed.init(&typed_ctx).await.expect("typed key must work");
        assert!(typed.inner().cluster_manager.is_some());

        let mut legacy_ctx = batata_plugin::PluginContext::new();
        legacy_ctx.insert(context_keys::IS_CLUSTER, Arc::new(false));
        legacy_ctx.insert(
            context_keys::DATA_DIR,
            Arc::new(legacy_dir.path().to_string_lossy().into_owned()),
        );
        legacy_ctx.insert(context_keys::CLUSTER_MANAGER, Arc::new(manager));
        let legacy = create_uninitialized_plugin();
        legacy
            .init(&legacy_ctx)
            .await
            .expect("legacy double-Arc key must still work");
        assert!(
            legacy.inner().cluster_manager.is_some(),
            "the legacy key must be unwrapped into the single-Arc field"
        );
    }

    fn open_test_consul_db() -> (Arc<rocksdb::DB>, Arc<tempfile::TempDir>) {
        let dir = Arc::new(tempfile::tempdir().expect("tempdir"));
        let mut opts = rocksdb::Options::default();
        opts.create_if_missing(true);
        opts.create_missing_column_families(true);
        let cfs: Vec<_> = crate::constants::CONSUL_COLUMN_FAMILIES
            .iter()
            .map(|cf| rocksdb::ColumnFamilyDescriptor::new(*cf, rocksdb::Options::default()))
            .collect();
        let db = Arc::new(
            rocksdb::DB::open_cf_descriptors(&opts, dir.path(), cfs).expect("open consul db"),
        );
        (db, dir)
    }

    /// Persistent embedded standalone must write the same CFs the cluster FSM
    /// writes, so a cold restart replays catalog, checks, config entries and
    /// intentions with zero terminal-state loss.
    #[tokio::test]
    async fn test_persistent_standalone_replays_all_consul_state() {
        use crate::config_entry::{ConfigEntryRequest, ConsulConfigEntryService};
        use crate::connect_ca::{ConsulConnectCAService, IntentionRequest};
        use crate::naming_store::ConsulNamingStore;

        let (db, _dir) = open_test_consul_db();
        let naming_store = Arc::new(ConsulNamingStore::new());
        let result_handler = Arc::new(crate::result_handler::ConsulResultHandler::new(
            naming_store.clone(),
            Arc::new(ConsulIndexProvider::new()),
        ));
        let registry = Arc::new(InstanceCheckRegistry::new(
            result_handler as Arc<dyn batata_plugin::HealthCheckResultHandler>,
        ));
        let check_index = Arc::new(crate::check_index::ConsulCheckIndex::new());

        let catalog =
            ConsulCatalogService::new(naming_store.clone()).with_standalone_rocks(db.clone());
        let reg: crate::catalog::CatalogRegistration = serde_json::from_value(serde_json::json!({
            "Node": "c1",
            "Address": "127.0.0.1",
            "Service": {"ID": "sdkdiff-service", "Service": "sdkdiff-service", "Port": 18080}
        }))
        .expect("catalog registration");
        assert!(catalog.register(&reg, "default"));

        let health = ConsulHealthService::new(registry.clone(), check_index)
            .with_node_name("c1".to_string())
            .with_standalone_rocks(db.clone());
        let check: crate::model::CheckRegistration = serde_json::from_value(serde_json::json!({
            "Name": "sdkdiff-check",
            "CheckID": "sdkdiff-check",
            "ServiceID": "sdkdiff-service",
            "TTL": "30s"
        }))
        .expect("check registration");
        health.register_check(check).await.expect("register check");

        let entries = ConsulConfigEntryService::with_rocks(db.clone());
        let entry: ConfigEntryRequest = serde_json::from_value(serde_json::json!({
            "Kind": "service-defaults",
            "Name": "sdkdiff-service",
            "Protocol": "http"
        }))
        .expect("config entry");
        entries.apply_entry(entry, None).await.expect("apply entry");

        let ca = ConsulConnectCAService::with_rocks(db.clone());
        let intention: IntentionRequest = serde_json::from_value(serde_json::json!({
            "SourceName": "sdkdiff-client",
            "DestinationName": "sdkdiff-service",
            "Action": "allow"
        }))
        .expect("intention");
        ca.create_intention(intention).await;

        // Cold restart: fresh in-memory services, same durable RocksDB.
        let restarted_store = Arc::new(ConsulNamingStore::new());
        assert_eq!(replay_catalog_from_db(&db, &restarted_store), 1);
        assert!(
            restarted_store
                .service_names("default")
                .contains(&"sdkdiff-service".to_string())
        );

        let restarted_handler = Arc::new(crate::result_handler::ConsulResultHandler::new(
            restarted_store.clone(),
            Arc::new(ConsulIndexProvider::new()),
        ));
        let restarted_registry = Arc::new(InstanceCheckRegistry::new(
            restarted_handler as Arc<dyn batata_plugin::HealthCheckResultHandler>,
        ));
        assert_eq!(restore_checks_from_db(&db, &restarted_registry), 1);
        assert!(
            ConsulConfigEntryService::with_rocks(db.clone())
                .get_entry("service-defaults", "sdkdiff-service")
                .is_some()
        );
        assert_eq!(
            ConsulConnectCAService::with_rocks(db.clone())
                .list_intentions()
                .len(),
            1
        );
    }

    /// Full `build_inner_standalone` wiring must persist every CF written by
    /// its services (not just isolated service-level unit wiring), so a cold
    /// restart replays the same terminal state as the cluster FSM.
    #[tokio::test]
    async fn test_build_inner_standalone_replays_terminal_state() {
        use crate::config_entry::ConfigEntryRequest;
        use crate::connect_ca::IntentionRequest;
        use crate::naming_store::ConsulNamingStore;

        let (db, _dir) = open_test_consul_db();
        let plugin = ConsulPlugin::from_plugin_config(ConsulPluginConfig {
            enabled: true,
            dc_config: ConsulDatacenterConfig::new("dc1".to_string()),
            ..ConsulPluginConfig::default()
        });
        let naming_store = Arc::new(ConsulNamingStore::new());
        let index = ConsulIndexProvider::new();
        let handler = Arc::new(crate::result_handler::ConsulResultHandler::new(
            naming_store.clone(),
            Arc::new(index.clone()),
        ));
        let registry = Arc::new(InstanceCheckRegistry::new(
            handler as Arc<dyn batata_plugin::HealthCheckResultHandler>,
        ));
        let inner = plugin
            .build_inner_standalone(naming_store, registry, index, db.clone(), None, None)
            .await;

        let reg: crate::catalog::CatalogRegistration = serde_json::from_value(serde_json::json!({
            "Node": "c1",
            "Address": "127.0.0.1",
            "Service": {"ID": "sdkdiff-service", "Service": "sdkdiff-service", "Port": 18080}
        }))
        .expect("catalog registration");
        assert!(inner.catalog.register(&reg, "default"));
        let reg2: crate::catalog::CatalogRegistration = serde_json::from_value(serde_json::json!({
            "Node": "c1",
            "Address": "127.0.0.1",
            "Service": {"ID": "sdkdiff-service-2", "Service": "sdkdiff-service-2", "Port": 18081}
        }))
        .expect("replicated catalog registration");
        assert!(
            inner
                .catalog
                .register_replicated(&reg2, "default")
                .await
                .unwrap()
        );

        let check: crate::model::CheckRegistration = serde_json::from_value(serde_json::json!({
            "Name": "sdkdiff-check",
            "CheckID": "sdkdiff-check",
            "ServiceID": "sdkdiff-service",
            "TTL": "30s"
        }))
        .expect("check registration");
        inner
            .health
            .register_check(check)
            .await
            .expect("register check");

        let entry: ConfigEntryRequest = serde_json::from_value(serde_json::json!({
            "Kind": "service-defaults",
            "Name": "sdkdiff-service",
            "Protocol": "http",
            "CreateIndex": 0,
            "ModifyIndex": 0
        }))
        .expect("config entry");
        inner
            .config_entry
            .apply_entry(entry, None)
            .await
            .expect("apply entry");

        let intention: IntentionRequest = serde_json::from_value(serde_json::json!({
            "SourceName": "sdkdiff-client",
            "DestinationName": "sdkdiff-service",
            "Action": "allow"
        }))
        .expect("intention");
        inner.connect_ca.create_intention(intention).await;

        // Cold restart through the exact startup replay path.
        let restarted_store = Arc::new(ConsulNamingStore::new());
        assert_eq!(replay_catalog_from_db(&db, &restarted_store), 2);
        assert!(
            restarted_store
                .service_names("default")
                .contains(&"sdkdiff-service".to_string())
        );
        assert!(
            restarted_store
                .service_names("default")
                .contains(&"sdkdiff-service-2".to_string())
        );

        let restarted_handler = Arc::new(crate::result_handler::ConsulResultHandler::new(
            restarted_store.clone(),
            Arc::new(ConsulIndexProvider::new()),
        ));
        let restarted_registry = Arc::new(InstanceCheckRegistry::new(
            restarted_handler as Arc<dyn batata_plugin::HealthCheckResultHandler>,
        ));
        assert_eq!(restore_checks_from_db(&db, &restarted_registry), 1);
        assert!(
            crate::config_entry::ConsulConfigEntryService::with_rocks(db.clone())
                .get_entry("service-defaults", "sdkdiff-service")
                .is_some()
        );
        assert_eq!(
            crate::connect_ca::ConsulConnectCAService::with_rocks(db.clone())
                .list_intentions()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn test_health_check_inherits_service_tags() {
        use crate::naming_store::ConsulNamingStore;

        let naming_store = Arc::new(ConsulNamingStore::new());
        let catalog = ConsulCatalogService::new(naming_store.clone());
        let reg: crate::catalog::CatalogRegistration = serde_json::from_value(serde_json::json!({
            "Node": "c1",
            "Address": "127.0.0.1",
            "Service": {
                "ID": "sdkdiff-service",
                "Service": "sdkdiff-service",
                "Tags": ["sdkdiff", "v1"],
                "Port": 18080
            }
        }))
        .expect("catalog registration");
        assert!(catalog.register(&reg, "default"));

        let result_handler = Arc::new(crate::result_handler::ConsulResultHandler::new(
            naming_store.clone(),
            Arc::new(ConsulIndexProvider::new()),
        ));
        let registry = Arc::new(InstanceCheckRegistry::new(
            result_handler as Arc<dyn batata_plugin::HealthCheckResultHandler>,
        ));
        let health = ConsulHealthService::new(
            registry,
            Arc::new(crate::check_index::ConsulCheckIndex::new()),
        )
        .with_node_name("c1".to_string())
        .with_naming_store(naming_store);
        let check: crate::model::CheckRegistration = serde_json::from_value(serde_json::json!({
            "Name": "sdkdiff-check",
            "CheckID": "sdkdiff-check",
            "ServiceID": "sdkdiff-service",
            "TTL": "30s"
        }))
        .expect("check registration");
        health.register_check(check).await.expect("register check");

        let checks = health.get_all_checks().await;
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].service_tags, vec!["sdkdiff", "v1"]);
    }

    async fn create_test_plugin() -> ConsulPlugin {
        let naming = Arc::new(batata_naming::service::NamingService::new());
        let registry = Arc::new(InstanceCheckRegistry::with_naming_service(naming));
        let dc_config = ConsulDatacenterConfig::new("dc1".to_string());
        ConsulPlugin::new(None, registry, false, dc_config).await
    }
}
