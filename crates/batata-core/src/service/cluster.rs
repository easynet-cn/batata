// Cluster management and coordination
// Manages cluster membership, health checks, and inter-node communication

use batata_common::datetime::DateTimeExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{collections::HashSet, sync::Arc};

use dashmap::DashMap;
use serde_json::Value;
use tokio::sync::{OnceCell, RwLock};
use tracing::info;

use batata_api::local_ip;
use batata_api::model::{Member, MemberBuilder, NodeState};

use crate::model::Configuration;

use super::{
    cluster_client::{ClusterClientConfig, ClusterClientManager},
    distro::{DistroConfig, DistroProtocol},
    health_check::{HealthCheckConfig, MemberHealthChecker},
    member_event::{
        LoggingMemberChangeListener, MemberChangeEvent, MemberChangeEventPublisher,
        MemberChangeListener,
    },
    member_lookup::{MemberLookup, MembersChangedHook, create_member_lookup},
};

/// Reconcile the member manager's view with a lookup result.
///
/// Adds newly discovered members (publishing join events), removes members that
/// disappeared (publishing leave events) and never removes the local node.
///
/// This is a free function so that both the initial load in
/// [`ServerMemberManager::start`] and the runtime reload hook installed on the
/// lookup share the exact same reconciliation logic. Nacos gets the same effect
/// via `AbstractMemberLookup.afterLookup() -> memberManager.memberChange()`.
async fn apply_lookup_members(
    server_list: &Arc<DashMap<String, Member>>,
    local_address: &str,
    event_publisher: &Arc<MemberChangeEventPublisher>,
    members: Vec<Member>,
) {
    let current_addresses: HashSet<String> = server_list.iter().map(|e| e.key().clone()).collect();

    let new_addresses: HashSet<String> = members.iter().map(|m| m.address.clone()).collect();

    // Add new members
    for member in members {
        if !current_addresses.contains(&member.address) {
            info!("Adding new cluster member: {}", member.address);
            server_list.insert(member.address.clone(), member.clone());

            // Publish join event
            event_publisher
                .publish(MemberChangeEvent::member_join(member))
                .await;
        }
    }

    // Remove members that are no longer in the list (except self)
    for addr in current_addresses {
        if addr != local_address
            && !new_addresses.contains(&addr)
            && let Some((_, member)) = server_list.remove(&addr)
        {
            info!("Removing cluster member: {}", addr);

            // Publish leave event
            event_publisher
                .publish(MemberChangeEvent::member_leave(member))
                .await;
        }
    }
}

/// Server member manager configuration
#[derive(Clone, Debug)]
pub struct ServerMemberManagerConfig {
    /// Health check configuration
    pub health_check: HealthCheckConfig,
    /// Cluster client configuration
    pub cluster_client: ClusterClientConfig,
    /// Distro protocol configuration
    pub distro: DistroConfig,
    /// Event queue size
    pub event_queue_size: usize,
    /// Whether to enable health checks
    pub health_check_enabled: bool,
    /// Whether to enable distro protocol
    pub distro_enabled: bool,
}

impl Default for ServerMemberManagerConfig {
    fn default() -> Self {
        Self {
            health_check: HealthCheckConfig::default(),
            cluster_client: ClusterClientConfig::default(),
            distro: DistroConfig::default(),
            event_queue_size: 1024,
            health_check_enabled: true,
            distro_enabled: true,
        }
    }
}

impl ServerMemberManagerConfig {
    /// Create from application Configuration, reading all values from config
    pub fn from_configuration(config: &crate::model::Configuration) -> Self {
        Self {
            health_check: HealthCheckConfig::from_configuration(config),
            cluster_client: ClusterClientConfig::from_configuration(config),
            distro: DistroConfig::from_configuration(config),
            event_queue_size: config.cluster_event_queue_size(),
            health_check_enabled: true,
            distro_enabled: true,
        }
    }
}

/// Server member manager
/// Central component for cluster management
///
/// Uses `OnceCell` for lazily-initialized resources that are set once during `start()`
/// and never reset. This avoids the overhead and complexity of `RwLock<Option<>>`.
/// The `distro_protocol` field uses `RwLock<Option<>>` because it may be set externally
/// before `start()` via `set_distro_protocol()` or created internally during `start()`.
#[derive(Clone)]
pub struct ServerMemberManager {
    port: u16,
    local_address: String,
    self_member: Arc<Member>,
    server_list: Arc<DashMap<String, Member>>,
    is_standalone: bool,
    config: Configuration,
    manager_config: ServerMemberManagerConfig,
    member_lookup: Arc<OnceCell<Box<dyn MemberLookup>>>,
    health_checker: Arc<OnceCell<MemberHealthChecker>>,
    event_publisher: Arc<MemberChangeEventPublisher>,
    client_manager: Arc<OnceCell<Arc<ClusterClientManager>>>,
    distro_protocol: Arc<RwLock<Option<Arc<DistroProtocol>>>>,
    running: Arc<AtomicBool>,
    /// Latest Raft leadership observed by this node, published by the Raft
    /// node (see `spawn_raft_leader_publisher`). `None` means no leader has
    /// been observed yet.
    raft_leader: Arc<std::sync::RwLock<Option<RaftLeaderView>>>,
}

/// The Raft leader as observed by this node.
///
/// Nacos keeps a single source of truth for leadership: the CP protocol
/// (`CPProtocol.isLeader(group)`); `ServerMemberManager` has no leader notion
/// at all. Batata mirrors that by publishing the Raft view into the member
/// manager for reporting only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RaftLeaderView {
    /// Address of the current Raft leader. This is the Raft listener address
    /// (`ip:raft_port`), not the HTTP member address (`ip:main_port`).
    pub addr: String,
    /// Whether this node is the current Raft leader.
    pub is_self: bool,
}

impl std::fmt::Debug for ServerMemberManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerMemberManager")
            .field("port", &self.port)
            .field("local_address", &self.local_address)
            .field("is_standalone", &self.is_standalone)
            .field("member_count", &self.server_list.len())
            .finish()
    }
}

impl ServerMemberManager {
    /// Creates a new instance.
    pub fn new(config: &Configuration) -> Self {
        Self::with_config(
            config,
            ServerMemberManagerConfig::from_configuration(config),
        )
    }

    /// With Config.
    pub fn with_config(config: &Configuration, manager_config: ServerMemberManagerConfig) -> Self {
        // Use cluster.conf IP when available to avoid duplicate member entries
        let ip = if config.is_standalone() {
            local_ip()
        } else {
            config.resolve_local_ip()
        };
        let port = config.server_main_port();
        let local_address = format!("{}:{}", ip, port);
        let is_standalone = config.is_standalone();

        let server_list = Arc::new(DashMap::new());
        let member = MemberBuilder::new(ip.clone(), port).build();

        // Set extended member info (acquire write lock once for all inserts)
        {
            let mut extend_info = member
                .extend_info
                .write()
                .unwrap_or_else(|e| e.into_inner());
            extend_info.insert(
                Member::RAFT_PORT.to_string(),
                Value::from(member.calculate_raft_port()),
            );
            extend_info.insert(Member::READY_TO_UPGRADE.to_string(), Value::from(true));
            extend_info.insert(Member::VERSION.to_string(), Value::from(config.version()));
            extend_info.insert(Member::SUPPORT_GRAY_MODEL.to_string(), Value::from(true));
            extend_info.insert(
                Member::LAST_REFRESH_TIME.to_string(),
                Value::from(batata_common::datetime::Utc::now().timestamp_millis()),
            );
        }

        // Add self to server list
        server_list.insert(local_address.clone(), member.clone());

        // Create event publisher
        let event_publisher = Arc::new(MemberChangeEventPublisher::new(
            manager_config.event_queue_size,
        ));

        Self {
            port,
            local_address,
            self_member: Arc::new(member),
            server_list,
            is_standalone,
            config: config.clone(),
            manager_config,
            member_lookup: Arc::new(OnceCell::new()),
            health_checker: Arc::new(OnceCell::new()),
            event_publisher,
            client_manager: Arc::new(OnceCell::new()),
            distro_protocol: Arc::new(RwLock::new(None)),
            running: Arc::new(AtomicBool::new(false)),
            raft_leader: Arc::new(std::sync::RwLock::new(None)),
        }
    }

    /// Start the server member manager
    pub async fn start(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if self.running.load(Ordering::Acquire) {
            return Ok(());
        }

        info!(
            "Starting ServerMemberManager, standalone: {}",
            self.is_standalone
        );

        // Start event publisher
        self.event_publisher.start().await;

        // Register logging listener
        self.event_publisher
            .register_listener(Arc::new(LoggingMemberChangeListener))
            .await;

        if !self.is_standalone {
            // Initialize and start member lookup
            let lookup = create_member_lookup(&self.config);

            // Install the reload hook before starting: cluster.conf / address
            // server changes detected after startup must reach the member
            // manager, otherwise `server_list` stays at its boot snapshot and no
            // join/leave event (and therefore no distro mapper refresh) happens.
            let server_list = self.server_list.clone();
            let local_address = self.local_address.clone();
            let event_publisher = self.event_publisher.clone();
            let hook: MembersChangedHook = Arc::new(move |members| {
                let server_list = server_list.clone();
                let local_address = local_address.clone();
                let event_publisher = event_publisher.clone();
                Box::pin(async move {
                    apply_lookup_members(&server_list, &local_address, &event_publisher, members)
                        .await;
                })
            });
            lookup.set_members_changed_hook(hook).await;

            lookup.start().await?;

            // Load discovered members
            let members = lookup.get_members();
            self.update_members_from_lookup(members).await;

            let _ = self.member_lookup.set(lookup);

            // Initialize cluster client manager
            let client_manager = Arc::new(ClusterClientManager::new(
                self.local_address.clone(),
                self.manager_config.cluster_client.clone(),
            ));

            let _ = self.client_manager.set(client_manager.clone());

            // Start health checker if enabled
            if self.manager_config.health_check_enabled {
                let health_checker = MemberHealthChecker::new(
                    self.server_list.clone(),
                    self.local_address.clone(),
                    self.manager_config.health_check.clone(),
                );
                health_checker.start().await;

                let _ = self.health_checker.set(health_checker);
            }

            // Start distro protocol if enabled
            if self.manager_config.distro_enabled {
                // Clone the handle and release the guard before starting the
                // protocol so startup never holds the lock across `.await`.
                let existing = self.distro_protocol.read().await.clone();
                if let Some(distro) = existing {
                    // Use externally set distro protocol (shared with gRPC handlers)
                    distro.start().await;
                } else {
                    // Create a new distro protocol if none was set externally
                    let distro = Arc::new(DistroProtocol::new(
                        self.local_address.clone(),
                        self.manager_config.distro.clone(),
                        client_manager.clone(),
                        self.server_list.clone(),
                    ));
                    distro.start().await;

                    let mut dp_guard = self.distro_protocol.write().await;
                    *dp_guard = Some(distro);
                }
            }

            info!(
                "Cluster mode started with {} members",
                self.server_list.len()
            );
        } else {
            info!("Standalone mode - skipping cluster initialization");
        }

        self.running.store(true, Ordering::Release);
        Ok(())
    }

    /// Stop the server member manager
    pub async fn stop(&self) {
        if !self.running.load(Ordering::Acquire) {
            return;
        }

        info!("Stopping ServerMemberManager");

        // Stop member lookup
        if let Some(lookup) = self.member_lookup.get() {
            lookup.stop().await;
        }

        // Stop health checker (synchronous - uses atomic bool)
        if let Some(hc) = self.health_checker.get() {
            hc.stop();
        }

        // Stop distro protocol
        if let Some(dp) = self.distro_protocol.read().await.as_ref() {
            dp.stop().await;
        }

        // Stop event publisher
        self.event_publisher.stop().await;

        self.running.store(false, Ordering::Release);
    }

    /// Update members from lookup results
    async fn update_members_from_lookup(&self, members: Vec<Member>) {
        apply_lookup_members(
            &self.server_list,
            &self.local_address,
            &self.event_publisher,
            members,
        )
        .await;
    }

    /// Get the shared server list map (for wiring to DistroProtocol)
    pub fn server_list(&self) -> Arc<DashMap<String, Member>> {
        self.server_list.clone()
    }

    /// Set the distro protocol externally (shared with gRPC handlers)
    ///
    /// Must be called before `start()`. The protocol will be started
    /// during `start()` instead of creating a new one.
    pub async fn set_distro_protocol(&self, protocol: Arc<DistroProtocol>) {
        let mut dp_guard = self.distro_protocol.write().await;
        *dp_guard = Some(protocol);
    }

    /// Get all cluster members
    pub fn all_members(&self) -> Vec<Member> {
        self.server_list.iter().map(|e| e.value().clone()).collect()
    }

    /// Get all healthy members
    pub fn healthy_members(&self) -> Vec<Member> {
        self.server_list
            .iter()
            .filter(|e| matches!(e.value().state, NodeState::Up))
            .map(|e| e.value().clone())
            .collect()
    }

    /// Get member by address
    pub fn get_member(&self, address: &str) -> Option<Member> {
        self.server_list.get(address).map(|e| e.value().clone())
    }

    /// Get local member
    pub fn get_self(&self) -> &Member {
        &self.self_member
    }

    /// Get local address
    pub fn local_address(&self) -> &str {
        &self.local_address
    }

    /// Get member count
    pub fn member_count(&self) -> usize {
        self.server_list.len()
    }

    /// Check if running in standalone mode
    pub fn is_standalone(&self) -> bool {
        self.is_standalone
    }

    /// Check if the distro protocol has completed initial data loading.
    ///
    /// Returns `true` in standalone mode or if no distro protocol is configured.
    pub async fn is_distro_initialized(&self) -> bool {
        if self.is_standalone {
            return true;
        }
        match self.distro_protocol.read().await.as_ref() {
            Some(dp) => dp.is_initialized(),
            None => true,
        }
    }

    /// Check if a member is the local node
    pub fn is_self(&self, address: &str) -> bool {
        address == self.local_address
    }

    /// Update member state
    pub async fn update_member_state(&self, address: &str, state: NodeState) {
        if let Some(mut member) = self.server_list.get_mut(address) {
            let previous_state = member.state;
            member.state = state;

            // Publish state change event
            self.event_publisher
                .publish(MemberChangeEvent::member_state_change(
                    member.clone(),
                    previous_state,
                ))
                .await;
        }
    }

    /// Register a member change listener
    pub async fn register_listener(&self, listener: Arc<dyn MemberChangeListener>) {
        self.event_publisher.register_listener(listener).await;
    }

    /// Subscribe to member change events
    pub fn subscribe_events(&self) -> tokio::sync::broadcast::Receiver<MemberChangeEvent> {
        self.event_publisher.subscribe()
    }

    /// Get event publisher
    pub fn event_publisher(&self) -> &Arc<MemberChangeEventPublisher> {
        &self.event_publisher
    }

    /// Check if cluster is healthy (majority of nodes are up)
    pub fn is_cluster_healthy(&self) -> bool {
        if self.is_standalone {
            return true;
        }

        let total = self.server_list.len();
        let healthy = self
            .server_list
            .iter()
            .filter(|e| matches!(e.value().state, NodeState::Up))
            .count();

        // More than half of the nodes should be healthy
        healthy > total / 2
    }

    /// Check whether this node is the Raft consensus leader.
    ///
    /// Mirrors Nacos `CPProtocol.isLeader(group)`: the only source of truth
    /// for leadership is the Raft state machine, never the member list.
    /// In standalone mode there is no Raft group, so the node owns everything
    /// and this returns `true`.
    ///
    /// In cluster mode the value comes from the leader view published by the
    /// Raft node; until the first publication it is `false`, which is honest
    /// because no leader has been observed yet.
    ///
    /// Use [`Self::is_first_member`] for member-order ownership instead
    /// (Nacos `ServerMemberManager.isFirstIp()`), and never use either of them
    /// to gate CP writes: Raft forwards non-leader writes on its own.
    pub fn is_leader(&self) -> bool {
        if self.is_standalone {
            return true;
        }
        self.raft_leader().is_some_and(|view| view.is_self)
    }

    /// Publish the Raft leadership observed by this node.
    ///
    /// Called by the periodic publisher spawned at startup. Passing `None`
    /// means "no leader known", which makes [`Self::is_leader`] report `false`
    /// on every node until an election completes.
    pub fn set_raft_leader(&self, view: Option<RaftLeaderView>) {
        if let Ok(mut guard) = self.raft_leader.write() {
            *guard = view;
        }
    }

    /// Current observed Raft leadership, if any.
    pub fn raft_leader(&self) -> Option<RaftLeaderView> {
        self.raft_leader.read().ok().and_then(|guard| guard.clone())
    }

    /// Get the current Raft leader address.
    ///
    /// Returns the local address in standalone mode, otherwise the address of
    /// the observed Raft leader (a Raft listener address, not the HTTP member
    /// address). `None` while no leader has been observed.
    pub fn leader_address(&self) -> Option<String> {
        if self.is_standalone {
            return Some(self.local_address.clone());
        }
        self.raft_leader().map(|view| view.addr)
    }

    /// Whether this node is the first healthy member by sorted address.
    ///
    /// Equivalent to Nacos `ServerMemberManager.isFirstIp()`: a deterministic
    /// single-node owner for cluster-wide singleton tasks. This is **not** the
    /// Raft leader; use [`Self::is_leader`] for leadership.
    pub fn is_first_member(&self) -> bool {
        self.first_member_address()
            .as_ref()
            .is_some_and(|addr| addr == &self.local_address)
    }

    /// Address of the first healthy member by sorted address.
    ///
    /// See [`Self::is_first_member`] for semantics; this is the member-order
    /// owner, not the Raft leader.
    pub fn first_member_address(&self) -> Option<String> {
        let mut healthy_addresses: Vec<String> = self
            .server_list
            .iter()
            .filter(|e| matches!(e.value().state, NodeState::Up))
            .map(|e| e.key().clone())
            .collect();

        healthy_addresses.sort();
        healthy_addresses.into_iter().next()
    }

    /// Get cluster health summary
    pub fn health_summary(&self) -> ClusterHealthSummary {
        let mut summary = ClusterHealthSummary {
            total: 0,
            up: 0,
            down: 0,
            suspicious: 0,
            starting: 0,
            isolation: 0,
        };

        for member in self.server_list.iter() {
            summary.total += 1;
            match member.value().state {
                NodeState::Up => summary.up += 1,
                NodeState::Down => summary.down += 1,
                NodeState::Suspicious => summary.suspicious += 1,
                NodeState::Starting => summary.starting += 1,
                NodeState::Isolation => summary.isolation += 1,
            }
        }

        summary
    }

    /// Refresh local member's last refresh time
    pub fn refresh_self(&self) {
        if let Some(member) = self.server_list.get_mut(&self.local_address)
            && let Ok(mut extend_info) = member.extend_info.write()
        {
            extend_info.insert(
                Member::LAST_REFRESH_TIME.to_string(),
                Value::from(batata_common::datetime::Utc::now().timestamp_millis()),
            );
        }
    }
}

/// Cluster health summary (re-exported from batata-common)
pub use batata_common::ClusterHealthSummary;

// ============================================================================
// ClusterManager trait implementation for ServerMemberManager
// ============================================================================

impl batata_common::ClusterManager for ServerMemberManager {
    fn is_standalone(&self) -> bool {
        self.is_standalone
    }

    fn is_leader(&self) -> bool {
        ServerMemberManager::is_leader(self)
    }

    fn is_cluster_healthy(&self) -> bool {
        ServerMemberManager::is_cluster_healthy(self)
    }

    fn leader_address(&self) -> Option<String> {
        ServerMemberManager::leader_address(self)
    }

    fn local_address(&self) -> &str {
        &self.local_address
    }

    fn member_count(&self) -> usize {
        self.server_list.len()
    }

    fn all_members_extended(&self) -> Vec<batata_common::ExtendedMemberInfo> {
        self.server_list
            .iter()
            .map(|e| member_to_extended(e.value()))
            .collect()
    }

    fn healthy_members_extended(&self) -> Vec<batata_common::ExtendedMemberInfo> {
        self.server_list
            .iter()
            .filter(|e| matches!(e.value().state, NodeState::Up))
            .map(|e| member_to_extended(e.value()))
            .collect()
    }

    fn distro_ready(&self) -> bool {
        if self.is_standalone {
            return true;
        }
        match self.distro_protocol.try_read() {
            Ok(guard) => guard.as_ref().is_none_or(|dp| dp.is_initialized()),
            Err(_) => false,
        }
    }

    fn get_member(&self, address: &str) -> Option<batata_common::ExtendedMemberInfo> {
        self.server_list
            .get(address)
            .map(|e| member_to_extended(e.value()))
    }

    fn get_self_member(&self) -> batata_common::ExtendedMemberInfo {
        member_to_extended(&self.self_member)
    }

    fn health_summary(&self) -> ClusterHealthSummary {
        ServerMemberManager::health_summary(self)
    }

    fn refresh_self(&self) {
        ServerMemberManager::refresh_self(self)
    }

    fn is_self(&self, address: &str) -> bool {
        address == self.local_address
    }

    fn update_member_state(&self, address: &str, state: &str) -> Result<String, String> {
        let new_state = match state.to_uppercase().as_str() {
            "UP" => NodeState::Up,
            "DOWN" => NodeState::Down,
            "SUSPICIOUS" => NodeState::Suspicious,
            "STARTING" => NodeState::Starting,
            "ISOLATION" => NodeState::Isolation,
            other => return Err(format!("Invalid state: {}", other)),
        };
        let Some(mut member) = self.server_list.get_mut(address) else {
            return Err(format!("Member not found: {}", address));
        };
        let previous = member.state;
        member.state = new_state;
        let snapshot = member.clone();
        drop(member);

        // Fire-and-forget publish; listeners handle errors internally.
        let publisher = self.event_publisher.clone();
        tokio::spawn(async move {
            publisher
                .publish(MemberChangeEvent::member_state_change(snapshot, previous))
                .await;
        });

        Ok(previous.as_str().to_string())
    }
}

/// Convert a Member to ExtendedMemberInfo
fn member_to_extended(m: &Member) -> batata_common::ExtendedMemberInfo {
    let state = match m.state {
        NodeState::Up => batata_common::MemberState::Up,
        NodeState::Down => batata_common::MemberState::Down,
        NodeState::Suspicious => batata_common::MemberState::Suspicious,
        _ => batata_common::MemberState::Down,
    };
    let extend_info = m
        .extend_info
        .read()
        .map(|info| info.clone())
        .unwrap_or_default();
    batata_common::ExtendedMemberInfo {
        ip: m.ip.clone(),
        port: m.port,
        address: m.address.clone(),
        state,
        extend_info,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::member_event::MemberChangeType;

    fn test_config() -> Configuration {
        let config = config::Config::builder()
            .set_default("batata.standalone", true)
            .unwrap()
            .set_default("batata.server.main.port", 8848)
            .unwrap()
            .set_default("batata.version", "1.0.0")
            .unwrap()
            .build()
            .unwrap();
        Configuration::from_config(config)
    }

    fn cluster_test_config() -> Configuration {
        let config = config::Config::builder()
            .set_default("batata.standalone", false)
            .unwrap()
            .set_default("batata.server.main.port", 8848)
            .unwrap()
            .set_default("batata.version", "1.0.0")
            .unwrap()
            .build()
            .unwrap();
        Configuration::from_config(config)
    }

    /// Leadership in cluster mode must come from Raft, never from the member
    /// list. Nacos has no `ServerMemberManager.isLeader()` at all: the only
    /// source of truth is `CPProtocol.isLeader(group)`.
    #[test]
    fn test_cluster_leader_comes_from_raft_view() {
        let manager = ServerMemberManager::new(&cluster_test_config());
        assert!(!manager.is_standalone());

        // No leader observed yet: no node may claim leadership.
        assert!(!manager.is_leader());
        assert_eq!(manager.leader_address(), None);

        // A remote node is the Raft leader.
        manager.set_raft_leader(Some(RaftLeaderView {
            addr: "10.0.0.2:7800".to_string(),
            is_self: false,
        }));
        assert!(!manager.is_leader());
        assert_eq!(manager.leader_address(), Some("10.0.0.2:7800".to_string()));

        // This node became the Raft leader.
        manager.set_raft_leader(Some(RaftLeaderView {
            addr: "10.0.0.1:7800".to_string(),
            is_self: true,
        }));
        assert!(manager.is_leader());
        assert_eq!(manager.leader_address(), Some("10.0.0.1:7800".to_string()));

        // Leadership lost again.
        manager.set_raft_leader(None);
        assert!(!manager.is_leader());
        assert_eq!(manager.leader_address(), None);
    }

    /// Member-order ownership is a separate concept (Nacos `isFirstIp()`) and
    /// must not be confused with Raft leadership.
    #[test]
    fn test_first_member_is_independent_of_raft_leader() {
        let manager = ServerMemberManager::new(&cluster_test_config());

        // Self is the only member, so it is first by member order even though
        // Raft has not elected anyone yet.
        assert!(manager.is_first_member());
        assert!(!manager.is_leader());
    }

    #[test]
    fn test_cluster_health_summary() {
        let summary = ClusterHealthSummary {
            total: 5,
            up: 3,
            down: 1,
            suspicious: 1,
            starting: 0,
            isolation: 0,
        };

        assert!(summary.is_healthy());

        let unhealthy = ClusterHealthSummary {
            total: 5,
            up: 2,
            down: 3,
            suspicious: 0,
            starting: 0,
            isolation: 0,
        };

        assert!(!unhealthy.is_healthy());
    }

    #[test]
    fn test_is_leader_standalone() {
        // In standalone mode, node is always the leader
        let config = test_config();
        let manager = ServerMemberManager::new(&config);

        // Standalone mode should always return true
        assert!(manager.is_standalone());
        assert!(manager.is_leader());
    }

    #[test]
    fn test_leader_address_standalone() {
        let config = test_config();
        let manager = ServerMemberManager::new(&config);

        // Standalone mode should return local address
        let leader = manager.leader_address();
        assert!(leader.is_some());
        assert_eq!(leader.unwrap(), manager.local_address());
    }

    /// A runtime reload of the member source must be reconciled exactly like the
    /// initial load: new members join, departed members leave, and the local
    /// node is never removed even if it disappeared from cluster.conf.
    #[tokio::test]
    async fn test_apply_lookup_members_reconciles_and_keeps_self() {
        let self_addr = "10.0.0.1:8848".to_string();
        let departing = "10.0.0.2:8848".to_string();
        let joining = "10.0.0.3:8848".to_string();

        let member = |ip: &str| MemberBuilder::new(ip.to_string(), 8848).build();

        let server_list = Arc::new(DashMap::new());
        server_list.insert(self_addr.clone(), member("10.0.0.1"));
        server_list.insert(departing.clone(), member("10.0.0.2"));

        let publisher = Arc::new(MemberChangeEventPublisher::new(16));
        publisher.start().await;
        let mut rx = publisher.subscribe();

        // cluster.conf now lists self + a new peer, the old peer is gone.
        let members = vec![member("10.0.0.1"), member("10.0.0.3")];
        apply_lookup_members(&server_list, &self_addr, &publisher, members).await;

        assert_eq!(server_list.len(), 2);
        assert!(server_list.contains_key(&self_addr));
        assert!(server_list.contains_key(&joining));
        assert!(!server_list.contains_key(&departing));

        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push((event.change_type, event.member.address));
        }
        assert_eq!(
            events,
            vec![
                (MemberChangeType::MemberJoin, joining.clone()),
                (MemberChangeType::MemberLeave, departing.clone()),
            ]
        );

        // Removing self from the source must not drop the local node.
        apply_lookup_members(
            &server_list,
            &self_addr,
            &publisher,
            vec![member("10.0.0.3")],
        )
        .await;
        assert!(server_list.contains_key(&self_addr));
    }
}
