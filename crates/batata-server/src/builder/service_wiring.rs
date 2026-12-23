//! Service-side wiring for the service phase.
//!
//! Small, focused constructors extracted from `AppBuilder::with_services`.
//! They keep every field/backend choice in one place while the phase method
//! remains a thin, ordered orchestrator.

use std::sync::Arc;

use batata_naming::healthcheck::{HealthCheckConfig, HealthCheckManager};
use batata_plugin::Plugin as _;
use tracing::{error, info, warn};

use crate::model::common::Configuration;
use crate::startup::persistence::PersistenceContext;

/// Build the console datasource from the same provider vector shared with
/// `AppState`, so no adapter's runtime state is dropped on this path.
pub(crate) async fn create_console_datasource(
    configuration: &Configuration,
    persistence_ctx: &PersistenceContext,
    config_subscriber_manager: Arc<dyn batata_common::ConfigSubscriptionService>,
    naming_service: Option<Arc<dyn batata_api::naming::NamingServiceProvider>>,
    plugin_state_providers: Vec<Arc<dyn batata_plugin::PluginStateProvider>>,
) -> Result<Arc<dyn batata_console::ConsoleDataSource>, Box<dyn std::error::Error>> {
    Ok(batata_console::create_datasource(
        configuration,
        persistence_ctx.cluster_manager.clone(),
        config_subscriber_manager,
        naming_service,
        persistence_ctx.persistence.clone(),
        plugin_state_providers,
    )
    .await?)
}

/// Build the health check manager when a local naming service exists.
pub(crate) fn create_health_check_manager(
    configuration: &Configuration,
    naming_service: Option<&Arc<batata_naming::NamingService>>,
    raft_node: Option<&Arc<batata_consistency::raft::RaftNode>>,
) -> Option<Arc<HealthCheckManager>> {
    let Some(ns) = naming_service else {
        info!("No naming service available - skipping health check manager");
        return None;
    };
    let health_check_config = Arc::new(HealthCheckConfig {
        heartbeat_interval_secs: configuration.naming_heartbeat_check_interval_secs(),
        ttl_monitor_interval_secs: configuration.naming_ttl_monitor_interval_secs(),
        deregister_monitor_interval_secs: configuration.naming_deregister_monitor_interval_secs(),
        ..HealthCheckConfig::default()
    });
    let expire_enabled = configuration.expire_instance_enabled();
    let health_check_enabled = health_check_config.is_enabled();
    let manager = Arc::new(HealthCheckManager::new(
        ns.clone(),
        health_check_config,
        expire_enabled,
        None,
        None,
        raft_node.cloned(),
    ));

    info!(
        "Health check manager created (expire_enabled={}, health_check_enabled={})",
        expire_enabled, health_check_enabled
    );
    Some(manager)
}

/// Select the user/role/permission *data* backend for the local auth plugin.
///
/// Merged / server modes read the local persistence service; console mode uses
/// HTTP to the core it fronts. The authorization decision always stays local
/// because proxied requests carry the server identity, not the real user.
pub(crate) fn create_auth_data(
    configuration: &Configuration,
    is_console_remote: bool,
    persistence: Option<&Arc<dyn batata_persistence::PersistenceService>>,
) -> Option<Arc<dyn batata_auth::service::AuthDataService>> {
    if is_console_remote {
        let base = batata_auth::service::RemoteAuthDataService::base_from_addrs(
            &configuration.resolve_remote_server_addrs(),
            &configuration.server_context_path(),
        );

        match batata_auth::service::RemoteAuthDataService::new(
            &base,
            configuration.server_identity_key(),
            configuration.server_identity_value(),
            configuration.console_remote_connect_timeout_ms(),
            configuration.console_remote_read_timeout_ms(),
        ) {
            Ok(remote) => {
                if configuration.server_identity_key().is_empty() {
                    tracing::warn!(
                        "Console-remote auth data reads need a configured server identity \
                             (batata.core.auth.server.identity.key/value); the core will reject \
                             them and guarded console APIs will fail closed."
                    );
                }
                Some(Arc::new(remote))
            }
            Err(e) => {
                error!(
                    "Console-remote mode requires a working remote auth data service, but \
                         it failed to initialize: {}. Guarded console APIs will return 403 \
                         until resolved (check batata.console.remote.server_addr).",
                    e
                );
                None
            }
        }
    } else {
        persistence.map(|p| {
            Arc::new(batata_auth::service::PersistenceAuthDataService::new(
                p.clone(),
            )) as Arc<dyn batata_auth::service::AuthDataService>
        })
    }
}

/// Build the local auth plugin over whichever data backend was selected.
pub(crate) fn create_auth_plugin(
    configuration: &Configuration,
    auth_data: Option<&Arc<dyn batata_auth::service::AuthDataService>>,
) -> Option<Arc<dyn batata_common::AuthPlugin>> {
    let data = auth_data?;
    let ldap_config = if configuration.auth_system_type() == "ldap" {
        Some(configuration.ldap_config())
    } else {
        None
    };

    Some(batata_auth::plugin::create_auth_plugin(
        &configuration.auth_system_type(),
        configuration.token_secret_key(),
        configuration.auth_token_expire_seconds(),
        data.clone(),
        ldap_config,
    ))
}

/// Initialize control plugin for TPS rate limiting and connection control.
pub(crate) async fn init_control_plugin(
    configuration: &Configuration,
) -> Option<Arc<dyn batata_plugin::ControlPlugin>> {
    let control_config = configuration.control_plugin_config();

    if !control_config.enabled {
        info!("Control plugin disabled by configuration");
        return None;
    }

    let rule_file = configuration.control_rule_file();
    let rule_store = match batata_plugin::control::create_rule_store(
        &control_config.storage_type,
        Some(&rule_file),
    )
    .await
    {
        Ok(store) => store,
        Err(e) => {
            warn!("Failed to load control rules from {}: {}", rule_file, e);
            return None;
        }
    };

    let plugin =
        batata_plugin::DefaultControlPlugin::new(control_config).with_rule_store(rule_store);

    if let Err(e) = plugin.init().await {
        warn!("Failed to initialize control plugin: {}", e);
        return None;
    }

    info!(
        "Control plugin initialized (TPS limit={}, max connections={})",
        configuration.control_plugin_default_tps(),
        configuration.control_plugin_max_connections()
    );

    Some(Arc::new(plugin))
}

/// Initialize config encryption service.
pub(crate) fn init_encryption_service(
    configuration: &Configuration,
) -> Arc<batata_config::service::encryption::ConfigEncryptionService> {
    use batata_config::service::encryption::{ConfigEncryptionService, EncryptionPattern};

    let registry = batata_plugin::global_encryption_registry();
    registry.register(Arc::new(batata_plugin::NoopEncryptionPlugin::new()));

    if configuration.encryption_enabled() {
        match configuration.encryption_key() {
            Some(key) if !key.is_empty() => {
                match batata_common::crypto::AesGcmEncryptionPlugin::new(&key) {
                    Ok(plugin) => {
                        registry.register(Arc::new(plugin));
                    }
                    Err(e) => {
                        warn!("Failed to build AES-GCM encryption plugin: {}", e);
                    }
                }
            }
            _ => {
                warn!("Encryption enabled but no key configured");
            }
        }
    }

    let default_patterns = vec![EncryptionPattern::Prefix("cipher-".to_string())];
    let plugin_name = configuration.encryption_plugin_type();

    if let Some(plugin) = registry.find(&plugin_name) {
        if plugin.is_enabled() {
            info!("Config encryption enabled via plugin '{}'", plugin.name());
        } else {
            info!("Config encryption plugin '{}' is disabled", plugin.name());
        }
        return Arc::new(ConfigEncryptionService::from_plugin(
            plugin,
            default_patterns,
        ));
    }

    warn!(
        "Encryption plugin '{}' not found in registry; disabling encryption",
        plugin_name
    );

    Arc::new(ConfigEncryptionService::disabled())
}
