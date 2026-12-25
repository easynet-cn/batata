//! Copilot Agent Manager — manages config lifecycle and LLM interactions

use tokio::sync::RwLock;
use tracing::{debug, info};

use crate::config::{CopilotConfig, CopilotConfigStorage};

/// Central manager for copilot agent configuration and lifecycle
pub struct CopilotAgentManager {
    config: RwLock<CopilotConfig>,
    storage: Option<CopilotConfigStorage>,
}

impl CopilotAgentManager {
    /// Create with persistent storage
    pub fn new(storage: CopilotConfigStorage) -> Self {
        Self {
            config: RwLock::new(CopilotConfig::default()),
            storage: Some(storage),
        }
    }

    /// Create without storage (defaults only)
    pub fn without_storage() -> Self {
        Self {
            config: RwLock::new(CopilotConfig::default()),
            storage: None,
        }
    }

    /// Initialize: load config from storage
    pub async fn init(&self) {
        self.refresh_config().await;
        let config = self.config.read().await;
        if config.is_configured() {
            info!(
                model = %config.model,
                "Copilot initialized with LLM provider"
            );
        } else {
            info!("Copilot initialized (no API key configured)");
        }
    }

    /// Refresh config from storage
    pub async fn refresh_config(&self) {
        if let Some(ref storage) = self.storage
            && let Some(stored_config) = storage.get_config().await
        {
            let mut config = self.config.write().await;
            // Stored values override defaults; environment precedence is
            // resolved in `effective_api_key` unless the key was explicitly
            // cleared from the console.
            config.enabled = stored_config.enabled;
            config.api_key = stored_config.api_key;
            config.api_key_cleared = stored_config.api_key_cleared;
            config.selected_connection = stored_config.selected_connection;
            if !stored_config.model.is_empty() {
                config.model = stored_config.model;
            }
            if stored_config.base_url.is_some() {
                config.base_url = stored_config.base_url;
            }
            if stored_config.studio_url.is_some() {
                config.studio_url = stored_config.studio_url;
            }
            if !stored_config.studio_project.is_empty() {
                config.studio_project = stored_config.studio_project;
            }
            debug!("Refreshed copilot config from storage");
        }
    }

    /// Get current config snapshot
    pub async fn get_config(&self) -> CopilotConfig {
        self.config.read().await.clone()
    }

    /// Update and persist config
    pub async fn update_config(&self, update: CopilotConfig) -> anyhow::Result<()> {
        {
            let mut config = self.config.write().await;
            if update.api_key.is_some() {
                config.api_key = update.api_key.filter(|key| !key.is_empty());
            }
            config.api_key_cleared = update.api_key_cleared;
            if update.selected_connection.is_some() {
                config.selected_connection = update
                    .selected_connection
                    .filter(|name| !name.trim().is_empty());
            }
            if !update.model.is_empty() {
                config.model = update.model;
            }
            config.base_url = update.base_url.or(config.base_url.take());
            config.studio_url = update.studio_url.or(config.studio_url.take());
            if !update.studio_project.is_empty() {
                config.studio_project = update.studio_project;
            }
            config.enabled = update.enabled;
        }

        // Persist a snapshot so the read guard is released before the async save.
        if let Some(ref storage) = self.storage {
            let config = self.config.read().await.clone();
            storage.save_config(&config).await?;
        }

        info!("Updated copilot configuration");
        Ok(())
    }

    /// Check if copilot is ready for LLM calls
    pub async fn is_ready(&self) -> bool {
        let config = self.config.read().await;
        config.is_configured() || config.effective_api_key().is_some()
    }

    /// Check if copilot is enabled and has an API key configured.
    /// Matches Nacos CopilotAgentManager.isEnabled() — used by all services
    /// before calling the LLM.
    pub async fn is_enabled(&self) -> bool {
        let config = self.config.read().await;
        config.enabled && config.effective_api_key().is_some()
    }
}
