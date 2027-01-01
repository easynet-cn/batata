//! `BatataClient` — unified entry point for all SDK operations.
//!
//! Creates and manages gRPC, HTTP, and server list components from a single
//! [`ClientConfig`]. This is the recommended way to use the SDK.
//!
//! # Example
//! ```no_run
//! use batata_client::{BatataClient, ClientConfig};
//!
//! # async fn example() -> anyhow::Result<()> {
//! let config = ClientConfig::new("127.0.0.1:8848")
//!     .with_auth("nacos", "nacos");
//!
//! let mut client = BatataClient::new(config).await?;
//!
//! // Config operations via gRPC
//! let config_svc = client.config_service().await?;
//! let content = config_svc.get_config("app.yaml", "DEFAULT_GROUP", "").await?;
//! # Ok(())
//! # }
//! ```

use std::sync::Arc;

use crate::ClientConfig;
use crate::api::BatataApiClient;
use crate::config::BatataConfigService;
use crate::config::fuzzy_watch::ConfigFuzzyWatchService;
use crate::grpc::GrpcClient;
use crate::http::BatataHttpClient;
use crate::local_config::{LocalConfigInfoProcessor, SnapshotSwitch};
use crate::naming::BatataNamingService;
use crate::naming::fuzzy_watch::NamingFuzzyWatchService;
use crate::server_list::ServerListManager;

/// Unified Batata SDK client.
///
/// Manages shared components (server list, auth) and provides
/// typed access to Config, Naming, and Admin API services.
pub struct BatataClient {
    config: ClientConfig,
    server_list: Arc<ServerListManager>,
    grpc_config: Option<Arc<GrpcClient>>,
    grpc_naming: Option<Arc<GrpcClient>>,
    config_fuzzy: Option<Arc<ConfigFuzzyWatchService>>,
    naming_fuzzy: Option<Arc<NamingFuzzyWatchService>>,
    http: Option<Arc<BatataHttpClient>>,
}

impl BatataClient {
    /// Create a new BatataClient from unified configuration.
    ///
    /// Initializes the server list manager but does NOT connect gRPC or HTTP
    /// until the respective services are first accessed (lazy initialization).
    pub async fn new(config: ClientConfig) -> anyhow::Result<Self> {
        let server_list = Arc::new(ServerListManager::from_addrs(
            &config.server_addrs,
            config.server_max_failures,
        ));

        // Start address server refresh if configured
        if let Some(ref endpoint) = config.address_server_url
            && config.server_list_refresh_interval.as_millis() > 0
        {
            server_list.start_refresh_task(endpoint.clone(), config.server_list_refresh_interval);
        }

        Ok(Self {
            config,
            server_list,
            grpc_config: None,
            grpc_naming: None,
            config_fuzzy: None,
            naming_fuzzy: None,
            http: None,
        })
    }

    async fn ensure_grpc_config(&mut self) -> anyhow::Result<Arc<GrpcClient>> {
        if self.grpc_config.is_none() {
            let mut cfg = self.config.clone();
            cfg.module = "config".to_string();
            let grpc = Arc::new(GrpcClient::from_config(&cfg)?);
            grpc.connect().await?;
            self.grpc_config = Some(grpc);
        }
        Ok(Arc::clone(
            self.grpc_config
                .as_ref()
                .expect("grpc_config just initialized"),
        ))
    }

    async fn ensure_grpc_naming(&mut self) -> anyhow::Result<Arc<GrpcClient>> {
        if self.grpc_naming.is_none() {
            let mut cfg = self.config.clone();
            cfg.module = "naming".to_string();
            let grpc = Arc::new(GrpcClient::from_config(&cfg)?);
            grpc.connect().await?;
            self.grpc_naming = Some(grpc);
        }
        Ok(Arc::clone(
            self.grpc_naming
                .as_ref()
                .expect("grpc_naming just initialized"),
        ))
    }

    /// Get (or create) the Config gRPC service.
    pub async fn config_service(&mut self) -> anyhow::Result<BatataConfigService> {
        let grpc = self.ensure_grpc_config().await?;

        // GA `SnapShotSwitch` is resolved once from `configSnapshotEnabled`
        // and gates every snapshot read/write. The unified client passes its
        // explicit per-client value down to the processor; disabling also
        // cleans previously persisted snapshots (best effort, as in GA).
        let snapshot_enabled = self.config.config_snapshot_enabled;
        let env_name = if self.config.namespace.is_empty() {
            "public".to_string()
        } else {
            self.config.namespace.clone()
        };
        let server_name = self
            .config
            .server_addrs
            .first()
            .cloned()
            .unwrap_or_default();
        let processor = LocalConfigInfoProcessor::with_snapshot_switch(
            env_name,
            server_name,
            SnapshotSwitch::new(snapshot_enabled),
        );
        if !snapshot_enabled && let Err(e) = processor.clean_all_snapshots() {
            tracing::warn!("Failed to clean disabled config snapshots: {}", e);
        }

        Ok(BatataConfigService::with_local_processor(
            grpc,
            Arc::new(processor),
        ))
    }

    /// Get (or create) the Naming gRPC service.
    pub async fn naming_service(&mut self) -> anyhow::Result<BatataNamingService> {
        let grpc = self.ensure_grpc_naming().await?;
        if self.config.naming_push_empty_protection {
            Ok(BatataNamingService::with_empty_protection(grpc, true))
        } else {
            Ok(BatataNamingService::new(grpc))
        }
    }

    /// Get (or create) the Config fuzzy watch service.
    ///
    /// Reuses the shared config gRPC connection and registers the fuzzy watch
    /// push handlers once so server change notifications are delivered.
    pub async fn config_fuzzy_watch_service(
        &mut self,
    ) -> anyhow::Result<Arc<ConfigFuzzyWatchService>> {
        if self.config_fuzzy.is_none() {
            let grpc = self.ensure_grpc_config().await?;
            let service = Arc::new(ConfigFuzzyWatchService::new(grpc));
            service.register_push_handlers();
            self.config_fuzzy = Some(service);
        }
        Ok(Arc::clone(
            self.config_fuzzy
                .as_ref()
                .expect("config_fuzzy just initialized"),
        ))
    }

    /// Get (or create) the Naming fuzzy watch service.
    ///
    /// Reuses the shared naming gRPC connection and registers the fuzzy watch
    /// push handlers once so server change notifications are delivered.
    pub async fn naming_fuzzy_watch_service(
        &mut self,
    ) -> anyhow::Result<Arc<NamingFuzzyWatchService>> {
        if self.naming_fuzzy.is_none() {
            let grpc = self.ensure_grpc_naming().await?;
            let service = Arc::new(NamingFuzzyWatchService::new(grpc));
            service.register_push_handlers();
            self.naming_fuzzy = Some(service);
        }
        Ok(Arc::clone(
            self.naming_fuzzy
                .as_ref()
                .expect("naming_fuzzy just initialized"),
        ))
    }

    /// Create a new HTTP API client for admin/maintainer operations.
    ///
    /// Each call creates a new `BatataApiClient` backed by a shared HTTP client.
    pub async fn api_client(&mut self) -> anyhow::Result<BatataApiClient> {
        if self.http.is_none() {
            let http = BatataHttpClient::from_config(&self.config).await?;
            self.http = Some(Arc::new(http));
        }
        // BatataApiClient needs an owned BatataHttpClient — create via from_config
        let http = BatataHttpClient::from_config(&self.config).await?;
        Ok(BatataApiClient::new(http))
    }

    /// Get the shared server list manager.
    pub fn server_list(&self) -> &Arc<ServerListManager> {
        &self.server_list
    }

    /// Get the configuration.
    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    /// Shutdown all services and release connections.
    pub fn shutdown(&mut self) {
        self.grpc_config = None;
        self.grpc_naming = None;
        self.config_fuzzy = None;
        self.naming_fuzzy = None;
        self.http = None;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn config_service_wires_the_snapshot_switch() {
        // "declaration != call site": a ClientConfig field alone does nothing
        // unless config_service() builds the processor with it.
        const SRC: &str = include_str!("client.rs");
        assert!(SRC.contains(concat!("SnapshotSwitch::", "new(snapshot_enabled)")));
        assert!(SRC.contains(concat!("BatataConfigService::", "with_local_processor(")));
        assert!(SRC.contains(concat!("processor.", "clean_all_snapshots()")));
    }
}
