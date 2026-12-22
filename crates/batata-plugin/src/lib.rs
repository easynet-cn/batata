//! Batata Plugin - Plugin SPI definitions
//!
//! This crate provides:
//! - Plugin traits and lifecycle management
//! - Control Plugin: Rate limiting and connection control (PLG-001 to PLG-004)
//! - Webhook Plugin: Event notifications (PLG-101 to PLG-104)
//! - CMDB Plugin: Label sync and entity mapping (PLG-201 to PLG-203)
//! - Extension points for custom plugins

#![warn(missing_docs)]
#![allow(clippy::too_many_arguments)]
#![allow(clippy::type_complexity)]
#![allow(clippy::unnecessary_sort_by)]
#![allow(clippy::assertions_on_constants)]
#![allow(clippy::field_reassign_with_default)]
#![allow(clippy::result_large_err)]
#![allow(clippy::empty_line_after_doc_comments)]

use std::sync::Mutex;

use anyhow::Context as _;

pub mod audit;
pub mod cmdb;
pub mod config;
pub mod control;
pub mod encryption;
pub mod spi;
pub mod trace;
/// Generation-safe wait primitive shared by protocol notification hubs.
pub mod wait_generation;
pub mod webhook;

pub use control::{
    ConnectionLimitResult, ConnectionLimitRule, ConnectionLimiter, ControlContext, ControlPlugin,
    ControlPluginConfig, ControlStats, DefaultControlPlugin, ExceedAction, RateLimitAlgorithm,
    RateLimitResult, RateLimitRule, RuleMatchType, RuleStorageType, RuleStore, RuleTargetType,
    TokenBucket,
};

pub use webhook::{
    DefaultWebhookPlugin, WebhookConfig, WebhookConfigChangePlugin, WebhookEvent, WebhookEventType,
    WebhookPlugin, WebhookResult, WebhookRetryConfig,
};

pub use cmdb::{
    CmdbConfig, CmdbEntity, CmdbEntityType, CmdbLabel, CmdbPlugin, CmdbSyncResult,
    DefaultCmdbPlugin, LabelMapping,
};

pub use trace::{
    LoggingTraceSubscriber, TraceEvent, TraceEventKind, TraceSubscriber, TraceSubscriberRegistry,
    global_trace_registry,
};

pub use encryption::{
    EncryptionPlugin, EncryptionPluginRegistry, NoopEncryptionPlugin, global_encryption_registry,
};

pub use audit::{
    AUDIT_QUEUE_CAPACITY, AuditLogEntry, AuditLogStore, AuditPlugin, AuditQueueStats,
    InMemoryAuditLogStore,
};

/// Plugin trait (re-exported from batata-common)
pub use batata_common::Plugin;

/// Protocol adapter plugin trait (re-exported from spi)
pub use spi::ProtocolAdapterPlugin;

/// Plugin initialization context (re-exported from spi)
pub use spi::PluginContext;

/// Typed dependency keys and context errors (re-exported from spi)
pub use spi::{PluginContextError, SharedDependency, context_keys};

/// Plugin naming store trait and error type (re-exported from spi)
pub use spi::{PluginNamingStore, PluginNamingStoreError};

/// Plugin state provider trait (re-exported from spi)
pub use spi::PluginStateProvider;

/// Health check result handler trait (re-exported from spi)
pub use spi::HealthCheckResultHandler;

/// Optional enable/disable gate for plugins managed by [`PluginRegistry`].
///
/// The core [`Plugin`] trait deliberately has no `is_enabled` method, so the
/// registry records the gate when a plugin is registered. Types that opt in
/// via [`PluginRegistry::register_gated`] can therefore be skipped by
/// [`PluginRegistry::init_all`] just like the protocol adapters in
/// [`crate::spi::PluginManager`].
pub trait GatedPlugin: Plugin {
    /// Whether this plugin should take part in the lifecycle.
    fn is_enabled(&self) -> bool {
        true
    }
}

/// A plugin together with the enable state captured at registration time.
struct RegisteredPlugin {
    plugin: Box<dyn Plugin>,
    enabled: bool,
}

/// Plugin registry for managing multiple plugins
pub struct PluginRegistry {
    plugins: Vec<RegisteredPlugin>,
    protocol_adapters: Vec<Box<dyn ProtocolAdapterPlugin>>,
    /// Plugin indices that completed initialization. `None` means `init_all`
    /// has not run; shutdown then falls back to the currently enabled plugins.
    initialized: Mutex<Option<Vec<usize>>>,
}

impl PluginRegistry {
    /// Creates a new, empty `PluginRegistry`.
    pub fn new() -> Self {
        Self {
            plugins: Vec::new(),
            protocol_adapters: Vec::new(),
            initialized: Mutex::new(None),
        }
    }

    /// Register a plugin. It is considered enabled for lifecycle purposes.
    pub fn register(&mut self, plugin: Box<dyn Plugin>) {
        self.plugins.push(RegisteredPlugin {
            plugin,
            enabled: true,
        });
    }

    /// Register a plugin whose [`GatedPlugin::is_enabled`] value is captured
    /// now. Disabled plugins are skipped by `init_all` and never enter the
    /// shutdown snapshot.
    pub fn register_gated<T: GatedPlugin + 'static>(&mut self, plugin: T) {
        let enabled = plugin.is_enabled();
        self.plugins.push(RegisteredPlugin {
            plugin: Box::new(plugin),
            enabled,
        });
    }

    /// Register a protocol adapter plugin
    pub fn register_protocol_adapter(&mut self, adapter: Box<dyn ProtocolAdapterPlugin>) {
        self.protocol_adapters.push(adapter);
    }

    /// Get a protocol adapter by protocol name
    pub fn get_protocol_adapter(&self, protocol: &str) -> Option<&dyn ProtocolAdapterPlugin> {
        self.protocol_adapters
            .iter()
            .find(|a| a.protocol() == protocol && a.is_enabled())
            .map(|a| a.as_ref())
    }

    /// List all protocol adapter names
    pub fn list_protocol_adapters(&self) -> Vec<&str> {
        self.protocol_adapters.iter().map(|a| a.name()).collect()
    }

    fn set_initialized_indices(&self, indices: Option<Vec<usize>>) {
        *self
            .initialized
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = indices;
    }

    fn initialized_indices(&self) -> Option<Vec<usize>> {
        self.initialized
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Initialize all enabled plugins.
    ///
    /// On failure, plugins initialized earlier are shut down in reverse order
    /// and the original error is returned with the failing plugin's name.
    pub async fn init_all(&self) -> anyhow::Result<()> {
        self.set_initialized_indices(Some(Vec::new()));
        let mut initialized: Vec<usize> = Vec::new();

        for (index, slot) in self.plugins.iter().enumerate() {
            if !slot.enabled {
                continue;
            }
            if let Err(error) = slot.plugin.init().await {
                let mut rollback_failures = Vec::new();
                for &done in initialized.iter().rev() {
                    let done_plugin = &self.plugins[done].plugin;
                    if let Err(shutdown_error) = done_plugin.shutdown().await {
                        rollback_failures.push(format!(
                            "'{}': {}",
                            done_plugin.name(),
                            shutdown_error
                        ));
                    }
                }
                self.set_initialized_indices(Some(Vec::new()));
                if !rollback_failures.is_empty() {
                    tracing::warn!(
                        "plugin init rollback failures: {}",
                        rollback_failures.join("; ")
                    );
                }
                return Err(error).with_context(|| {
                    format!("failed to initialize plugin '{}'", slot.plugin.name())
                });
            }
            initialized.push(index);
            tracing::info!("Plugin '{}' initialized", slot.plugin.name());
        }

        self.set_initialized_indices(Some(initialized));
        Ok(())
    }

    /// Shut down the plugins that were initialized by `init_all`.
    ///
    /// Teardown walks the init snapshot in reverse, calls `shutdown()` on every
    /// initialized plugin even when one fails, and aggregates all failures.
    /// Registration-time enable state is not re-evaluated here.
    pub async fn shutdown_all(&self) -> anyhow::Result<()> {
        let snapshot = self.initialized_indices().unwrap_or_else(|| {
            self.plugins
                .iter()
                .enumerate()
                .filter(|(_, slot)| slot.enabled)
                .map(|(index, _)| index)
                .collect()
        });

        let mut failures = Vec::new();
        for &index in snapshot.iter().rev() {
            let plugin = &self.plugins[index].plugin;
            if let Err(error) = plugin.shutdown().await {
                failures.push(format!("'{}': {}", plugin.name(), error));
            } else {
                tracing::info!("Plugin '{}' shutdown", plugin.name());
            }
        }
        self.set_initialized_indices(Some(Vec::new()));

        if failures.is_empty() {
            Ok(())
        } else {
            anyhow::bail!("plugin shutdown failures: {}", failures.join("; "))
        }
    }

    /// Get plugin by name
    pub fn get(&self, name: &str) -> Option<&dyn Plugin> {
        self.plugins
            .iter()
            .find(|slot| slot.plugin.name() == name)
            .map(|slot| slot.plugin.as_ref())
    }

    /// List all plugin names
    pub fn list(&self) -> Vec<&str> {
        self.plugins.iter().map(|slot| slot.plugin.name()).collect()
    }
}

impl Default for PluginRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default, Clone)]
    struct Calls {
        init: Arc<Mutex<Vec<&'static str>>>,
        shutdown: Arc<Mutex<Vec<&'static str>>>,
    }

    struct TestPlugin {
        id: &'static str,
        enabled: Arc<AtomicBool>,
        init_error: Option<&'static str>,
        shutdown_error: Option<&'static str>,
        calls: Calls,
    }

    impl TestPlugin {
        fn new(id: &'static str, enabled: bool, calls: &Calls) -> Self {
            Self {
                id,
                enabled: Arc::new(AtomicBool::new(enabled)),
                init_error: None,
                shutdown_error: None,
                calls: calls.clone(),
            }
        }

        fn with_init_error(mut self, error: &'static str) -> Self {
            self.init_error = Some(error);
            self
        }

        fn with_shutdown_error(mut self, error: &'static str) -> Self {
            self.shutdown_error = Some(error);
            self
        }
    }

    #[async_trait::async_trait]
    impl Plugin for TestPlugin {
        fn name(&self) -> &str {
            self.id
        }

        async fn init(&self) -> anyhow::Result<()> {
            self.calls.init.lock().unwrap().push(self.id);
            match self.init_error {
                Some(error) => anyhow::bail!(error),
                None => Ok(()),
            }
        }

        async fn shutdown(&self) -> anyhow::Result<()> {
            self.calls.shutdown.lock().unwrap().push(self.id);
            match self.shutdown_error {
                Some(error) => anyhow::bail!(error),
                None => Ok(()),
            }
        }
    }

    impl GatedPlugin for TestPlugin {
        fn is_enabled(&self) -> bool {
            self.enabled.load(Ordering::SeqCst)
        }
    }

    #[tokio::test]
    async fn registry_init_failure_rolls_back_and_names_failing_plugin() {
        let calls = Calls::default();
        let mut registry = PluginRegistry::new();
        registry.register_gated(TestPlugin::new("first", true, &calls));
        registry.register_gated(TestPlugin::new("second", true, &calls));
        registry.register_gated(
            TestPlugin::new("broken", true, &calls).with_init_error("registry init boom"),
        );
        registry.register_gated(TestPlugin::new("never", true, &calls));

        let error = registry
            .init_all()
            .await
            .expect_err("a failing plugin must abort registry initialization");
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("broken") && rendered.contains("registry init boom"),
            "the original error and plugin name must be preserved: {rendered}"
        );
        assert_eq!(
            *calls.init.lock().unwrap(),
            vec!["first", "second", "broken"],
            "initialization must stop at the first failure"
        );
        assert_eq!(
            *calls.shutdown.lock().unwrap(),
            vec!["second", "first"],
            "only already-initialized plugins are rolled back, in reverse"
        );
    }

    #[tokio::test]
    async fn registry_shutdown_continues_after_errors_and_aggregates() {
        let calls = Calls::default();
        let mut registry = PluginRegistry::new();
        registry.register_gated(
            TestPlugin::new("alpha", true, &calls).with_shutdown_error("alpha failed"),
        );
        registry.register_gated(TestPlugin::new("beta", true, &calls));
        registry.register_gated(
            TestPlugin::new("gamma", true, &calls).with_shutdown_error("gamma failed"),
        );

        registry.init_all().await.expect("all plugins initialize");

        let error = registry
            .shutdown_all()
            .await
            .expect_err("all shutdown failures must be reported");
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("alpha failed") && rendered.contains("gamma failed"),
            "shutdown must not stop at the first error: {rendered}"
        );
        assert_eq!(
            *calls.shutdown.lock().unwrap(),
            vec!["gamma", "beta", "alpha"],
            "all initialized plugins must be shut down in reverse init order"
        );
    }

    #[tokio::test]
    async fn registry_shutdown_uses_init_enabled_snapshot() {
        let calls = Calls::default();
        let enabled_at_init = Arc::new(AtomicBool::new(true));
        let disabled_at_init = Arc::new(AtomicBool::new(false));

        let mut on = TestPlugin::new("on-at-init", true, &calls);
        on.enabled = enabled_at_init.clone();
        let mut off = TestPlugin::new("off-at-init", false, &calls);
        off.enabled = disabled_at_init.clone();
        let mut registry = PluginRegistry::new();
        registry.register_gated(on);
        registry.register_gated(off);

        registry.init_all().await.expect("init succeeds");
        assert_eq!(*calls.init.lock().unwrap(), vec!["on-at-init"]);

        enabled_at_init.store(false, Ordering::SeqCst);
        disabled_at_init.store(true, Ordering::SeqCst);

        registry.shutdown_all().await.expect("no shutdown errors");
        assert_eq!(
            *calls.shutdown.lock().unwrap(),
            vec!["on-at-init"],
            "shutdown must follow the init snapshot, not the current gate values"
        );
    }

    #[test]
    fn registry_register_keeps_plain_plugins_enabled() {
        let calls = Calls::default();
        let mut registry = PluginRegistry::new();
        registry.register(Box::new(TestPlugin::new("plain", false, &calls)));
        assert_eq!(registry.list(), vec!["plain"]);
        assert_eq!(registry.get("plain").map(|p| p.name()), Some("plain"));
    }
}
