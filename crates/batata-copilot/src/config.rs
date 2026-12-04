//! Copilot configuration and persistent storage

use std::sync::Arc;

use batata_persistence::PersistenceService;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

const COPILOT_CONFIG_DATA_ID: &str = "copilot-config.json";
const COPILOT_CONFIG_GROUP: &str = "nacos-copilot";

/// Copilot configuration — persisted to Batata Config
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopilotConfig {
    /// Whether the copilot is enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// LLM API key (env var takes precedence unless the console cleared it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Set when the console explicitly cleared the stored key; suppresses the
    /// process-environment fallback for the legacy connection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_cleared: Option<bool>,
    /// LLM model name (e.g. `qwen-turbo`).
    #[serde(default = "default_model")]
    pub model: String,
    /// Base URL of the OpenAI-compatible LLM API.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// Base URL of the Nacos Studio (optional).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub studio_url: Option<String>,
    /// Studio project name used for Nacos Studio integration.
    #[serde(default = "default_studio_project")]
    pub studio_project: String,
    /// Default namespace for copilot operations.
    #[serde(default = "default_namespace")]
    pub default_namespace: String,
    /// Connection selected in the console. `None` uses the default order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_connection: Option<String>,
}

impl Default for CopilotConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            api_key: None,
            api_key_cleared: None,
            model: default_model(),
            base_url: None,
            studio_url: None,
            studio_project: default_studio_project(),
            default_namespace: default_namespace(),
            selected_connection: None,
        }
    }
}

impl CopilotConfig {
    /// Check if copilot is properly configured (has API key)
    pub fn is_configured(&self) -> bool {
        self.enabled && self.api_key.as_ref().is_some_and(|k| !k.is_empty())
    }

    /// Resolve the effective API key (env var takes precedence).
    ///
    /// Nacos 3.3.1 stores an explicit clear marker: once an operator clears
    /// the console key, the legacy connection must not silently fall back to
    /// the process environment again.
    pub fn effective_api_key(&self) -> Option<String> {
        self.effective_api_key_with_env(|name| std::env::var(name).ok())
    }

    fn effective_api_key_with_env(&self, env: impl Fn(&str) -> Option<String>) -> Option<String> {
        if self.api_key_cleared != Some(true) {
            for name in ["NACOS_COPILOT_API_KEY", "DASHSCOPE_API_KEY"] {
                if let Some(key) = env(name)
                    && !key.is_empty()
                {
                    return Some(key);
                }
            }
        }
        self.api_key.clone().filter(|key| !key.is_empty())
    }

    /// Resolve the effective base URL for the LLM API
    pub fn effective_base_url(&self) -> String {
        self.base_url
            .clone()
            .or_else(|| std::env::var("NACOS_COPILOT_BASE_URL").ok())
            .unwrap_or_else(|| "https://dashscope.aliyuncs.com/compatible-mode/v1".to_string())
    }
}

fn default_true() -> bool {
    true
}
fn default_model() -> String {
    "qwen-turbo".to_string()
}
fn default_studio_project() -> String {
    "BatataCopilot".to_string()
}
fn default_namespace() -> String {
    "public".to_string()
}

/// Persistent storage for copilot configuration via PersistenceService (config_info table)
pub struct CopilotConfigStorage {
    persistence: Arc<dyn PersistenceService>,
}

impl CopilotConfigStorage {
    /// Create a new storage backed by the given `PersistenceService`.
    pub fn new(persistence: Arc<dyn PersistenceService>) -> Self {
        Self { persistence }
    }

    /// Load configuration from persistent storage
    pub async fn get_config(&self) -> Option<CopilotConfig> {
        match self
            .persistence
            .config_find_one(COPILOT_CONFIG_DATA_ID, COPILOT_CONFIG_GROUP, "")
            .await
        {
            Ok(Some(config)) => match serde_json::from_str(&config.content) {
                Ok(cfg) => Some(cfg),
                Err(e) => {
                    warn!("Failed to parse copilot config: {}", e);
                    None
                }
            },
            Ok(None) => None,
            Err(e) => {
                warn!("Failed to read copilot config: {}", e);
                None
            }
        }
    }

    /// Save configuration to persistent storage
    pub async fn save_config(&self, config: &CopilotConfig) -> anyhow::Result<()> {
        let content = serde_json::to_string_pretty(config)?;
        self.persistence
            .config_create_or_update(
                COPILOT_CONFIG_DATA_ID,
                COPILOT_CONFIG_GROUP,
                "",        // namespace
                &content,  // content
                "",        // app_name
                "copilot", // src_user
                "",        // src_ip
                "",        // config_tags
                "Copilot configuration",
                "", // use
                "", // effect
                "json",
                "",   // schema
                "",   // encrypted_data_key
                None, // cas_md5
            )
            .await?;
        debug!("Saved copilot configuration");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_map<'a>(entries: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            entries
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_string())
        }
    }

    #[test]
    fn stored_key_is_used_when_environment_has_no_key() {
        let config = CopilotConfig {
            api_key: Some("stored".to_string()),
            ..Default::default()
        };
        assert_eq!(
            config.effective_api_key_with_env(env_map(&[])).as_deref(),
            Some("stored")
        );
    }

    #[test]
    fn environment_key_takes_precedence_until_explicitly_cleared() {
        let config = CopilotConfig {
            api_key: Some("stored".to_string()),
            ..Default::default()
        };
        let env = env_map(&[("NACOS_COPILOT_API_KEY", "from-env")]);
        assert_eq!(
            config.effective_api_key_with_env(&env).as_deref(),
            Some("from-env")
        );

        let cleared = CopilotConfig {
            api_key_cleared: Some(true),
            ..config
        };
        assert_eq!(
            cleared.effective_api_key_with_env(&env).as_deref(),
            Some("stored")
        );
    }

    #[test]
    fn clearing_an_unset_key_does_not_invent_a_credential() {
        let config = CopilotConfig {
            api_key_cleared: Some(true),
            ..Default::default()
        };
        let env = env_map(&[("DASHSCOPE_API_KEY", "from-env")]);
        assert_eq!(config.effective_api_key_with_env(&env), None);
    }

    #[test]
    fn selected_connection_round_trips_via_serde() {
        let config = CopilotConfig {
            selected_connection: Some("legacy".to_string()),
            ..Default::default()
        };
        let json = serde_json::to_string(&config).expect("serialize copilot config");
        assert!(json.contains("\"selectedConnection\":\"legacy\""));
        let parsed: CopilotConfig = serde_json::from_str(&json).expect("parse copilot config");
        assert_eq!(parsed.selected_connection.as_deref(), Some("legacy"));
    }
}
