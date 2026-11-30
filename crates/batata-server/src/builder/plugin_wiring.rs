//! Plugin-side wiring for the service phase.
//!
//! Small, pure helpers extracted from `AppBuilder::with_services` so the phase
//! itself stays an orchestrator. Nothing here creates a second plugin manager:
//! the one built in Phase 2 is shared by adapters, hooks and `AppState`.

use std::sync::Arc;

use batata_plugin::spi::PluginManager;
use tracing::info;

/// Collect every plugin adapter that exposes runtime state.
///
/// The console datasource consumes this same vector for `/v3/admin/core/state`,
/// so Apollo/Consul (and any future provider) cannot be filtered out here while
/// still appearing in the shared `AppState`.
pub(crate) fn collect_plugin_state_providers(
    #[cfg(feature = "consul")] consul_plugin: Option<Arc<batata_plugin_consul::ConsulPlugin>>,
    #[cfg(feature = "apollo")] apollo_plugin: Option<Arc<batata_plugin_apollo::ApolloPlugin>>,
) -> Vec<Arc<dyn batata_plugin::PluginStateProvider>> {
    #[allow(unused_mut)]
    let mut providers: Vec<Arc<dyn batata_plugin::PluginStateProvider>> = Vec::new();

    #[cfg(feature = "consul")]
    if let Some(plugin) = consul_plugin {
        providers.push(plugin as Arc<dyn batata_plugin::PluginStateProvider>);
    }

    #[cfg(feature = "apollo")]
    if let Some(plugin) = apollo_plugin {
        providers.push(plugin as Arc<dyn batata_plugin::PluginStateProvider>);
    }

    providers
}

/// Register the built-in config-change plugins on the Phase 2 manager.
///
/// `Arc::get_mut` is only valid while `AppState` has not taken its reference;
/// this helper must therefore run before the state is constructed. It returns
/// the shared handle so the caller can hand the exact same manager to
/// `AppState`.
pub(crate) fn register_builtin_plugins(shared: &mut Arc<PluginManager>) -> Arc<PluginManager> {
    let plugin_manager = Arc::get_mut(shared)
        .expect("plugin manager must not be shared before built-in registration");

    // Audit trail for config changes.
    plugin_manager.register_config_change_v2(Arc::new(batata_plugin::AuditPlugin::new(Arc::new(
        batata_plugin::InMemoryAuditLogStore::new(10000),
    ))));

    // Bridge config changes to webhook delivery.
    let webhook_plugin: Arc<dyn batata_plugin::WebhookPlugin> =
        Arc::new(batata_plugin::DefaultWebhookPlugin::new());
    plugin_manager.register_config_change_v2(Arc::new(
        batata_plugin::WebhookConfigChangePlugin::new(webhook_plugin),
    ));

    info!("Built-in config-change plugins registered");
    shared.clone()
}
