//! Persistence layer initialization.
//!
//! Handles creating the appropriate persistence backend (external DB, embedded RocksDB,
//! or distributed Raft) based on deployment configuration.

use std::sync::Arc;

use batata_common::ClusterManager;
use batata_consistency::RaftNode;
use batata_core::cluster::{RaftLeaderView, ServerMemberManager};
use batata_migration::{Migrator, MigratorTrait};
use batata_persistence::{DeployTopology, PersistenceService, StorageBackend};
use batata_server_common::model::config::Configuration;
use sea_orm::sea_query::{Alias, Expr, Query, SelectStatement};
use sea_orm::{
    ConnectionTrait, DatabaseBackend, DatabaseConnection, DbErr, Statement, TransactionTrait,
};
use tracing::{info, warn};

use crate::builder::BackgroundTasks;

/// Cross-process advisory lock so concurrent batata startups (e.g. 3-node
/// cluster sharing the same DB) serialize their `Migrator::up` calls. Without
/// this, two nodes racing on `CREATE TABLE` / `CREATE INDEX` produce errors
/// like "Duplicate key name" because sea-orm's `seaql_migrations` row is only
/// inserted *after* DDL succeeds, so the second runner sees the migration
/// as pending and tries again. The advisory lock is session-scoped and is
/// released automatically when the connection closes.
///
/// MySQL: `GET_LOCK(name, 0)` / `RELEASE_LOCK(name)` — timeout 0 makes the
/// acquisition a non-blocking try, so a node can never wait on a lock held by
/// a peer that is no longer running.
/// Postgres: `pg_try_advisory_lock(key)` / `pg_advisory_unlock(key)`
/// SQLite: no-op (single-writer by design)
const MIGRATION_LOCK_NAME: &str = "batata_migration";
const MIGRATION_LOCK_KEY: i64 = 0x6261_7461_7461_4d49u64 as i64; // "batataMI"

/// Upper bound on how long a node retries before surfacing a stuck lock.
/// Mirrors the Apollo migrator: well below the cluster readiness window.
const MIGRATION_LOCK_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);
/// Backoff between two non-blocking lock attempts.
const MIGRATION_LOCK_RETRY: std::time::Duration = std::time::Duration::from_millis(200);

async fn run_migrations_with_lock(db: &DatabaseConnection) -> Result<(), DbErr> {
    let backend = db.get_database_backend();

    // Fast path: nothing pending, so no lock contention at all. This is the
    // steady state on every restart.
    if pending_count(db).await? == 0 {
        return Ok(());
    }

    info!("Running database migrations (acquiring advisory lock)...");

    let deadline = std::time::Instant::now() + MIGRATION_LOCK_DEADLINE;
    loop {
        // A peer may have finished while we were backing off.
        if pending_count(db).await? == 0 {
            info!("Database migrations already applied by a peer node");
            return Ok(());
        }

        // Keep GET_LOCK and RELEASE_LOCK on the same pooled connection: a
        // release issued from a different connection is a silent no-op and
        // would leave the lock held for the rest of the peer's session.
        let txn = db.begin().await?;

        match try_acquire_migration_lock(&txn, backend).await {
            Ok(true) => {
                let result = if pending_count(db).await? == 0 {
                    Ok(())
                } else {
                    Migrator::up(db, None).await
                };
                if let Err(e) = release_migration_lock(&txn, backend).await {
                    warn!("Failed to release migration advisory lock: {}", e);
                }
                // Rollback the empty transaction to return the connection.
                let _ = txn.rollback().await;
                result?;
                info!("Database migrations completed successfully");
                return Ok(());
            }
            Ok(false) => {
                let _ = txn.rollback().await;
            }
            Err(e) => {
                warn!("Failed to acquire migration advisory lock: {}", e);
                let _ = txn.rollback().await;
            }
        }

        if std::time::Instant::now() >= deadline {
            return Err(DbErr::Custom(format!(
                "Timed out after {}s waiting for the migration lock",
                MIGRATION_LOCK_DEADLINE.as_secs()
            )));
        }
        tokio::time::sleep(MIGRATION_LOCK_RETRY).await;
    }
}

/// Number of migrations that have not been applied yet.
async fn pending_count(db: &DatabaseConnection) -> Result<usize, DbErr> {
    Ok(Migrator::get_pending_migrations_read_only(db).await?.len())
}

/// Try to take the advisory lock without waiting for it.
async fn try_acquire_migration_lock<C: ConnectionTrait>(
    db: &C,
    backend: DatabaseBackend,
) -> Result<bool, DbErr> {
    match backend {
        DatabaseBackend::MySql => {
            let stmt = lock_select(&format!("GET_LOCK('{}', 0)", MIGRATION_LOCK_NAME));
            read_bool(db, &stmt, backend).await
        }
        DatabaseBackend::Postgres => {
            let stmt = lock_select(&format!("pg_try_advisory_lock({})", MIGRATION_LOCK_KEY));
            read_bool(db, &stmt, backend).await
        }
        DatabaseBackend::Sqlite => Ok(true),
        _ => Ok(true),
    }
}

/// `SELECT <expr> AS locked` — `query_one` takes a `StatementBuilder`, so the
/// raw lock call is wrapped in a `SelectStatement` and read back explicitly.
fn lock_select(expr: &str) -> SelectStatement {
    Query::select()
        .expr_as(Expr::cust(expr.to_string()), Alias::new("locked"))
        .take()
}

/// Read the first column of a one-row statement as a boolean-ish value.
async fn read_bool<C: ConnectionTrait>(
    db: &C,
    stmt: &SelectStatement,
    backend: DatabaseBackend,
) -> Result<bool, DbErr> {
    let row = match db.query_one(stmt).await? {
        Some(row) => row,
        None => return Ok(false),
    };
    match backend {
        // MySQL returns 1 / 0 / NULL.
        DatabaseBackend::MySql => {
            let value: Option<i32> = row.try_get("", "locked")?;
            Ok(value == Some(1))
        }
        // Postgres returns a bool.
        _ => {
            let value: Option<bool> = row.try_get("", "locked")?;
            Ok(value.unwrap_or(false))
        }
    }
}

async fn release_migration_lock<C: ConnectionTrait>(
    db: &C,
    backend: DatabaseBackend,
) -> Result<(), sea_orm::DbErr> {
    match backend {
        DatabaseBackend::MySql => {
            db.execute_raw(Statement::from_string(
                backend,
                format!("SELECT RELEASE_LOCK('{}')", MIGRATION_LOCK_NAME),
            ))
            .await?;
        }
        DatabaseBackend::Postgres => {
            db.execute_raw(Statement::from_string(
                backend,
                format!("SELECT pg_advisory_unlock({})", MIGRATION_LOCK_KEY),
            ))
            .await?;
        }
        DatabaseBackend::Sqlite => {}
        _ => {}
    }
    Ok(())
}

/// Result of persistence layer initialization.
///
/// Contains all resources created during persistence setup, grouped together
/// to avoid an unwieldy tuple return.
pub struct PersistenceContext {
    /// `database_connection` field.
    pub database_connection: Option<sea_orm::DatabaseConnection>,
    /// `server_member_manager` field.
    pub server_member_manager: Option<Arc<ServerMemberManager>>,
    /// `cluster_manager` field.
    pub cluster_manager: Option<Arc<dyn ClusterManager>>,
    /// `persistence` field.
    pub persistence: Option<Arc<dyn PersistenceService>>,
    /// Keep RocksDB handle alive for the duration of the process.
    pub rocks_db: Option<Arc<rocksdb::DB>>,
    /// `raft_node` field.
    pub raft_node: Option<Arc<RaftNode>>,
}

impl PersistenceContext {
    /// Create an empty context for console-remote mode (no local persistence).
    pub fn empty() -> Self {
        Self {
            database_connection: None,
            server_member_manager: None,
            cluster_manager: None,
            persistence: None,
            rocks_db: None,
            raft_node: None,
        }
    }
}

/// Initialize persistence layer based on storage backend and deploy topology.
///
/// Returns a `PersistenceContext` containing all created resources.
/// Initialize the persistence layer.
///
/// `extra_cf_names` are additional RocksDB column families required by plugins.
/// They are created alongside the core CFs when RocksDB is opened.
pub(crate) async fn init_persistence(
    configuration: &Configuration,
    extra_cf_names: &[String],
    tasks: &BackgroundTasks,
) -> Result<PersistenceContext, Box<dyn std::error::Error>> {
    let storage_backend = configuration.storage_backend();
    let deploy_topology = configuration.deploy_topology();
    info!(
        "Storage backend: {}, Deploy topology: {}",
        storage_backend, deploy_topology
    );

    match (storage_backend, deploy_topology) {
        (StorageBackend::ExternalDb, DeployTopology::Standalone) => {
            init_external_db_standalone(configuration).await
        }
        (StorageBackend::ExternalDb, DeployTopology::Cluster) => {
            init_external_db_cluster(configuration, extra_cf_names, tasks).await
        }
        (StorageBackend::Embedded, DeployTopology::Standalone) => {
            init_embedded_standalone(configuration).await
        }
        (StorageBackend::Embedded, DeployTopology::Cluster) => {
            init_embedded_cluster(configuration, extra_cf_names, tasks).await
        }
    }
}

/// ExternalDb + Standalone: all data goes directly to the shared database.
/// No Raft, no RocksDB.
async fn init_external_db_standalone(
    configuration: &Configuration,
) -> Result<PersistenceContext, Box<dyn std::error::Error>> {
    let db = configuration.database_connection().await?;

    if configuration.db_migration_enabled() {
        run_migrations_with_lock(&db).await?;
    }

    let core_config = configuration.to_core_config();
    let smm = Arc::new(ServerMemberManager::new(&core_config));
    let cm: Arc<dyn ClusterManager> = smm.clone();
    let persist: Arc<dyn PersistenceService> = Arc::new(
        batata_persistence::ExternalDbPersistService::new(db.clone()),
    );

    Ok(PersistenceContext {
        database_connection: Some(db),
        server_member_manager: Some(smm),
        cluster_manager: Some(cm),
        persistence: Some(persist),
        rocks_db: None,
        raft_node: None,
    })
}

async fn init_embedded_standalone(
    configuration: &Configuration,
) -> Result<PersistenceContext, Box<dyn std::error::Error>> {
    let rocksdb_dir = configuration.embedded_rocksdb_dir();
    info!(
        "Initializing standalone embedded storage at: {}",
        rocksdb_dir
    );

    let rocks_config = configuration.rocksdb_config();
    let shared_cache = rocks_config.create_shared_block_cache();
    let sm = batata_consistency::RocksStateMachine::with_full_options(
        &rocksdb_dir,
        Some(rocks_config.to_db_options()),
        Some(rocks_config.to_cf_options_with_cache(&shared_cache)),
        Some(rocks_config.to_history_cf_options(&shared_cache)),
        Some(rocks_config.to_write_options()),
        &batata_plugin_consul::constants::CONSUL_COLUMN_FAMILIES
            .iter()
            .map(|cf| (*cf).to_string())
            .collect::<Vec<_>>(),
    )
    .await
    .map_err(|e| format!("Failed to initialize RocksDB state machine: {}", e))?;

    let rdb = sm.db();
    let cas_shards = configuration.embedded_cas_shards();
    info!("Standalone embedded config CAS shards: {}", cas_shards);
    let persist: Arc<dyn PersistenceService> = Arc::new(
        batata_persistence::EmbeddedPersistService::from_state_machine_with_cas_shards(
            &sm, cas_shards,
        ),
    );
    let core_config = configuration.to_core_config();
    let smm = Arc::new(ServerMemberManager::new(&core_config));
    let cm: Arc<dyn ClusterManager> = smm.clone();

    Ok(PersistenceContext {
        database_connection: None,
        server_member_manager: Some(smm),
        cluster_manager: Some(cm),
        persistence: Some(persist),
        rocks_db: Some(rdb),
        raft_node: None,
    })
}

/// ExternalDb + Cluster: config/namespace/auth go directly to the shared
/// database, but persistent instances and locks still need Raft consensus.
/// This matches Nacos 3.x where CP protocol is always started in cluster
/// mode regardless of the storage backend.
async fn init_external_db_cluster(
    configuration: &Configuration,
    extra_cf_names: &[String],
    tasks: &BackgroundTasks,
) -> Result<PersistenceContext, Box<dyn std::error::Error>> {
    // DB connection + migrations (same as standalone)
    let db = configuration.database_connection().await?;

    if configuration.db_migration_enabled() {
        run_migrations_with_lock(&db).await?;
    }

    // PersistenceService goes to DB for config/namespace/auth
    let persist: Arc<dyn PersistenceService> = Arc::new(
        batata_persistence::ExternalDbPersistService::new(db.clone()),
    );

    // Start RaftNode for persistent instances + locks
    let (raft_node, rdb) = create_raft_node(configuration, extra_cf_names).await?;
    let raft_node = Arc::new(raft_node);

    // Start the distributed lock expire scanner
    let _lock_expire_scanner =
        raft_node.start_lock_expire_scanner(std::time::Duration::from_secs(5));
    // Publish Raft term/role/apply-lag gauges and election events. The task
    // holds only a Weak ref, so dropping the context stops it.
    let _health_telemetry = raft_node.start_health_telemetry();

    let core_config = configuration.to_core_config();
    let smm = Arc::new(ServerMemberManager::new(&core_config));
    let cm: Arc<dyn ClusterManager> = smm.clone();
    spawn_raft_leader_publisher(&raft_node, &smm, tasks);

    Ok(PersistenceContext {
        database_connection: Some(db),
        server_member_manager: Some(smm),
        cluster_manager: Some(cm),
        persistence: Some(persist),
        rocks_db: Some(rdb),
        raft_node: Some(raft_node),
    })
}

/// Publish the observed Raft leader into the member manager.
///
/// Nacos has a single source of truth for leadership: `CPProtocol.isLeader(group)`.
/// `ServerMemberManager` has no leader notion at all (`isFirstIp()` is member
/// order, not leadership). Batata's cluster-status and Consul `/v1/agent/self`
/// stats read leadership off the member manager, so the Raft view is mirrored
/// into it periodically. Each tick is one metrics read.
///
/// The interval is deliberately short: `/v1/status/leader` is answered from
/// this cache, and Consul clients read it right after a leadership change
/// (`/v1/operator/raft/transfer-leader` → `/v1/status/leader`). A 2s period
/// left a visible window in which Raft already had a leader but the endpoint
/// still reported an empty one.
const RAFT_LEADER_PUBLISH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

fn spawn_raft_leader_publisher(
    raft_node: &Arc<RaftNode>,
    smm: &Arc<ServerMemberManager>,
    tasks: &BackgroundTasks,
) {
    let raft_node = raft_node.clone();
    let smm = smm.clone();
    tasks.spawn("raft-leader-publisher", async move {
        let mut ticker = tokio::time::interval(RAFT_LEADER_PUBLISH_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            let view = raft_node.leader_addr().map(|addr| RaftLeaderView {
                addr,
                is_self: raft_node.is_leader(),
            });
            smm.set_raft_leader(view);
        }
    });
}

/// Create a RaftNode + RocksDB instance. Shared by both embedded-cluster
/// and external-db-cluster modes.
async fn create_raft_node(
    configuration: &Configuration,
    extra_cf_names: &[String],
) -> Result<(batata_consistency::RaftNode, Arc<rocksdb::DB>), Box<dyn std::error::Error>> {
    let rocksdb_dir = configuration.embedded_rocksdb_dir();

    // Identity and address both come from the shared member list. All nodes
    // parse the same explicit `node_id=` values; the local file self-check
    // prevents a restarted node from silently adopting a different identity.
    let members = super::raft_members::resolve_raft_members(configuration)?;
    let node_id = members.local.node_id;
    let node_addr = members.local.raft_addr;
    info!(
        "Initializing Raft node: node_id={}, addr={}, rocksdb_dir={}",
        node_id, node_addr, rocksdb_dir
    );
    // Reject a stale membership before any SMM/Distro work starts. The node-id
    // file alone is not enough: on the first start with explicit ids it is
    // written into a directory that may still hold the old address-hash
    // membership. OpenRaft would then skip initialize() and hang every write
    // while forwarding to identities that no longer exist. Check here, at
    // Phase 3, so the failure is immediate and actionable.
    let configured_ids: std::collections::BTreeMap<u64, openraft::BasicNode> =
        members.by_id.clone();

    let raft_config = batata_consistency::RaftConfig {
        election_timeout_ms: configuration.raft_election_timeout_ms(),
        heartbeat_interval_ms: configuration.raft_heartbeat_interval_ms(),
        rpc_request_timeout_ms: configuration.raft_rpc_timeout_ms(),
        snapshot_threshold: configuration.raft_snapshot_threshold(),
        snapshot_transfer_timeout_ms: configuration.raft_snapshot_transfer_timeout_ms(),
        forward_max_retries: configuration.raft_forward_max_retries(),
        forward_initial_delay_ms: configuration.raft_forward_initial_delay_ms(),
        grpc_tcp_keepalive_secs: configuration.raft_grpc_tcp_keepalive_secs(),
        grpc_tcp_nodelay: configuration.raft_grpc_tcp_nodelay(),
        grpc_http2_keepalive_interval_secs: configuration.raft_grpc_http2_keepalive_interval_secs(),
        grpc_http2_keepalive_timeout_secs: configuration.raft_grpc_http2_keepalive_timeout_secs(),
        // Raft-owned state (log, snapshots) lives under `protocol/raft`, while
        // the state machine stays on the shared business database path. That
        // keeps the standalone and cluster layouts identical, so switching
        // deployment modes never orphans existing data.
        data_dir: std::path::PathBuf::from(configuration.raft_data_dir()),
        state_machine_dir: Some(std::path::PathBuf::from(&rocksdb_dir)),
        snapshot_chunk_size: configuration.raft_snapshot_chunk_size(),
        ..Default::default()
    };

    let rocks_config = configuration.rocksdb_config();
    let shared_cache = rocks_config.create_shared_block_cache();
    let (raft_node, rdb) = batata_consistency::RaftNode::new_with_full_options(
        node_id,
        node_addr,
        raft_config,
        Some(rocks_config.to_db_options()),
        Some(rocks_config.to_cf_options_with_cache(&shared_cache)),
        Some(rocks_config.to_history_cf_options(&shared_cache)),
        Some(rocks_config.to_write_options()),
        extra_cf_names,
    )
    .await
    .map_err(|e| format!("Failed to initialize Raft node: {}", e))?;

    let persisted_voters = raft_node.stored_voter_ids();
    super::raft_members::ensure_membership_identity_matches(&configured_ids, persisted_voters)?;

    Ok((raft_node, rdb))
}

async fn init_embedded_cluster(
    configuration: &Configuration,
    extra_cf_names: &[String],
    tasks: &BackgroundTasks,
) -> Result<PersistenceContext, Box<dyn std::error::Error>> {
    let (raft_node, rdb) = create_raft_node(configuration, extra_cf_names).await?;
    let raft_node = Arc::new(raft_node);

    // Start the distributed lock expire scanner. Runs on every node but only
    // issues replicated `LockExpire` writes when this node is the Raft
    // leader. Matches Nacos `LockExpireTask` cadence (5s default) for compatibility and
    // prevents indefinite growth of `CF_LOCKS` when clients forget to
    // release held locks.
    let _lock_expire_scanner =
        raft_node.start_lock_expire_scanner(std::time::Duration::from_secs(5));
    let _health_telemetry = raft_node.start_health_telemetry();

    let reader = batata_consistency::RocksDbReader::new(rdb.clone());
    let cache_ttl = configuration.config_read_cache_ttl_secs();
    let cache_max = configuration.config_read_cache_max_entries();
    // Inject the narrow consensus port explicitly: the storage backend no
    // longer names the concrete RaftNode, so a mock can replace it in tests.
    let raft_port = Arc::new(batata_persistence::distributed::port::RaftNodePort::new(
        raft_node.clone(),
    ));
    let persist: Arc<dyn PersistenceService> =
        Arc::new(batata_persistence::DistributedPersistService::with_port(
            raft_port, reader, cache_ttl, cache_max,
        ));

    // Initialize single-node cluster in standalone mode
    if configuration.is_standalone() {
        info!("Standalone distributed mode: initializing single-node Raft cluster");
        let node_id = raft_node.node_id();
        let node_addr = raft_node.addr().to_string();
        let mut members = std::collections::BTreeMap::new();
        members.insert(node_id, openraft::BasicNode { addr: node_addr });
        if let Err(e) = raft_node.initialize(members).await {
            info!(
                "Raft cluster init result: {} (already initialized is OK)",
                e
            );
        }
    }

    let core_config = configuration.to_core_config();
    let smm = Arc::new(ServerMemberManager::new(&core_config));
    let cm: Arc<dyn ClusterManager> = smm.clone();
    spawn_raft_leader_publisher(&raft_node, &smm, tasks);

    Ok(PersistenceContext {
        database_connection: None,
        server_member_manager: Some(smm),
        cluster_manager: Some(cm),
        persistence: Some(persist),
        rocks_db: Some(rdb),
        raft_node: Some(raft_node),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::sea_query::{MysqlQueryBuilder, PostgresQueryBuilder};

    #[test]
    fn try_lock_sql_is_checked_and_non_blocking() {
        let mysql = lock_select(&format!("GET_LOCK('{}', 0)", MIGRATION_LOCK_NAME))
            .build(MysqlQueryBuilder)
            .0;
        assert!(
            mysql.contains("GET_LOCK('batata_migration', 0)"),
            "MySQL acquisition must be a zero-timeout try-lock: {mysql}"
        );
        assert!(
            mysql.contains("locked"),
            "result must be aliased for try_get"
        );

        let postgres = lock_select(&format!("pg_try_advisory_lock({})", MIGRATION_LOCK_KEY))
            .build(PostgresQueryBuilder)
            .0;
        assert!(
            postgres.contains("pg_try_advisory_lock("),
            "Postgres acquisition must not block: {postgres}"
        );
        assert!(
            postgres.contains("locked"),
            "result must be aliased for try_get"
        );
    }

    #[test]
    fn migration_lock_retries_within_a_bounded_deadline() {
        const SOURCE: &str = include_str!("persistence.rs");
        // Production section only: the guard's own literals must not satisfy it.
        let source = &SOURCE[..SOURCE.find("#[cfg(test)]").unwrap()];
        assert!(source.contains("GET_LOCK('{}', 0)"));
        assert!(source.contains("pg_try_advisory_lock({})"));
        assert!(source.contains("db.query_one(stmt).await?"));
        assert!(source.contains("row.try_get(\"\", \"locked\")?"));
        assert!(source.contains("DbErr::Custom("));
        assert!(source.contains("MIGRATION_LOCK_DEADLINE"));
        assert!(source.contains("MIGRATION_LOCK_RETRY"));
        assert!(
            !source.contains("GET_LOCK('{}', 300)"),
            "a blocking 5-minute GET_LOCK must not return"
        );
        assert!(
            !source.contains("SELECT pg_advisory_lock("),
            "the blocking Postgres lock must not return"
        );
        // Release stays on the same connection as acquisition.
        assert!(source.contains("RELEASE_LOCK('{}')"));
        assert!(source.contains("pg_advisory_unlock({})"));
    }
}
