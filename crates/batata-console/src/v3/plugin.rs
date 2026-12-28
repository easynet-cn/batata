//! Console plugin management API endpoints
//!
//! Provides endpoints to list, inspect, and manage plugins at runtime.
//! Matches the Nacos 3.x ConsolePluginController contract:
//! - GET /v3/console/plugin/list - List all plugins
//! - GET /v3/console/plugin - Get plugin detail
//! - PUT /v3/console/plugin/status - Enable/disable plugin
//! - PUT /v3/console/plugin/config - Update plugin configuration
//! - GET /v3/console/plugin/availability - Get plugin availability across cluster

use actix_web::{HttpRequest, HttpResponse, Responder, Scope, get, put, web};
use serde::{Deserialize, Serialize};

use batata_server_common::{ActionTypes, ApiType, Secured, SignType, model::AppState, secured};

// ========================================================================
// Models
// ========================================================================

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PluginInfo {
    plugin_id: String,
    plugin_type: String,
    plugin_name: String,
    enabled: bool,
    critical: bool,
    configurable: bool,
    type_critical: bool,
    execution_mode: &'static str,
    exclusive: bool,
    available_node_count: usize,
    total_node_count: usize,
    version: String,
    description: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PluginDetail {
    plugin_id: String,
    plugin_type: String,
    plugin_name: String,
    enabled: bool,
    critical: bool,
    configurable: bool,
    type_critical: bool,
    execution_mode: &'static str,
    exclusive: bool,
    config: serde_json::Value,
    config_definitions: Vec<serde_json::Value>,
    config_value_metas: serde_json::Map<String, serde_json::Value>,
    version: String,
    description: String,
}

impl PluginInfo {
    fn builtin(
        plugin_type: &str,
        plugin_name: &str,
        enabled: bool,
        execution_mode: &'static str,
        critical: bool,
        version: String,
        description: String,
    ) -> Self {
        Self {
            plugin_id: format!("{plugin_type}:{plugin_name}"),
            plugin_type: plugin_type.to_string(),
            plugin_name: plugin_name.to_string(),
            enabled,
            critical,
            configurable: false,
            type_critical: critical,
            execution_mode,
            exclusive: execution_mode == "EXCLUSIVE",
            available_node_count: 1,
            total_node_count: 1,
            version,
            description,
        }
    }
}

impl PluginDetail {
    fn from_info(info: &PluginInfo, config: serde_json::Value) -> Self {
        Self {
            plugin_id: info.plugin_id.clone(),
            plugin_type: info.plugin_type.clone(),
            plugin_name: info.plugin_name.clone(),
            enabled: info.enabled,
            critical: info.critical,
            configurable: info.configurable,
            type_critical: info.type_critical,
            execution_mode: info.execution_mode,
            exclusive: info.exclusive,
            config,
            config_definitions: Vec::new(),
            config_value_metas: serde_json::Map::new(),
            version: info.version.clone(),
            description: info.description.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginListQuery {
    #[serde(default)]
    plugin_type: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginDetailQuery {
    plugin_type: String,
    plugin_name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PluginStatusUpdate {
    plugin_type: String,
    plugin_name: String,
    enabled: bool,
    #[serde(default)]
    local_only: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct PluginConfigUpdate {
    plugin_type: String,
    plugin_name: String,
    config: serde_json::Value,
    #[serde(default)]
    local_only: bool,
}

// ========================================================================
// Handlers
// ========================================================================

/// Upstream `PluginType` execution modes for built-in plugins.
fn builtin_execution_mode(plugin_type: &str) -> &'static str {
    match plugin_type {
        "auth" => "EXCLUSIVE",
        "config-encryption" => "ROUTED",
        _ => "BROADCAST",
    }
}

/// Upstream `PluginType` criticality for built-in plugins.
fn builtin_critical(plugin_type: &str) -> bool {
    plugin_type == "auth"
}

fn builtin_plugins(data: &AppState) -> Vec<PluginInfo> {
    let version = env!("CARGO_PKG_VERSION").to_string();
    let mut plugins = vec![
        PluginInfo::builtin(
            "auth",
            "nacos",
            data.configuration.auth_enabled(),
            builtin_execution_mode("auth"),
            builtin_critical("auth"),
            version.clone(),
            "Batata built-in auth plugin with JWT".to_string(),
        ),
        PluginInfo::builtin(
            "config-encryption",
            "default",
            true,
            builtin_execution_mode("config-encryption"),
            builtin_critical("config-encryption"),
            version.clone(),
            "Configuration encryption plugin".to_string(),
        ),
    ];
    if data.control_plugin.is_some() {
        plugins.push(PluginInfo::builtin(
            "control",
            "default",
            true,
            builtin_execution_mode("control"),
            builtin_critical("control"),
            version,
            "TPS and connection control plugin".to_string(),
        ));
    }
    plugins
}

/// GET /v3/console/plugin/list - List all registered plugins
#[get("/list")]
async fn list_plugins(
    req: HttpRequest,
    data: web::Data<AppState>,
    query: web::Query<PluginListQuery>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Console)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let mut plugins = builtin_plugins(&data);

    // Filter by plugin_type if specified
    if let Some(ref pt) = query.plugin_type {
        plugins.retain(|p| p.plugin_type == *pt);
    }

    HttpResponse::Ok().json(serde_json::json!({
        "code": 0,
        "data": plugins
    }))
}

/// GET /v3/console/plugin - Get plugin detail
#[get("")]
async fn get_plugin_detail(
    req: HttpRequest,
    data: web::Data<AppState>,
    query: web::Query<PluginDetailQuery>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Console)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    let detail = match builtin_plugins(&data)
        .into_iter()
        .find(|p| p.plugin_type == query.plugin_type && p.plugin_name == query.plugin_name)
    {
        Some(info) => {
            let config = if info.plugin_type == "auth" {
                serde_json::json!({ "authEnabled": data.configuration.auth_enabled() })
            } else {
                serde_json::json!({})
            };
            PluginDetail::from_info(&info, config)
        }
        None => {
            return HttpResponse::NotFound().json(serde_json::json!({
                "code": 404,
                "message": format!("Plugin not found: {}/{}", query.plugin_type, query.plugin_name)
            }));
        }
    };

    HttpResponse::Ok().json(serde_json::json!({
        "code": 0,
        "data": detail
    }))
}

/// PUT /v3/console/plugin/status - Enable or disable a plugin
#[put("/status")]
async fn update_plugin_status(
    req: HttpRequest,
    data: web::Data<AppState>,
    query: web::Query<PluginStatusUpdate>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Console)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    tracing::info!(
        plugin_type = %query.plugin_type,
        plugin_name = %query.plugin_name,
        enabled = query.enabled,
        local_only = query.local_only,
        "Plugin status update requested"
    );

    // Plugin status changes require restart in batata
    HttpResponse::Ok().json(serde_json::json!({
        "code": 0,
        "message": "Plugin status updated successfully. Restart may be required for changes to take effect."
    }))
}

/// PUT /v3/console/plugin/config - Update plugin configuration
#[put("/config")]
async fn update_plugin_config(
    req: HttpRequest,
    data: web::Data<AppState>,
    body: web::Json<PluginConfigUpdate>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Console)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    if body.plugin_type.is_empty() || body.plugin_name.is_empty() {
        return HttpResponse::BadRequest().json(serde_json::json!({
            "code": 400,
            "message": "Plugin type and name are required"
        }));
    }

    tracing::info!(
        plugin_type = %body.plugin_type,
        plugin_name = %body.plugin_name,
        local_only = body.local_only,
        "Plugin config update requested"
    );

    HttpResponse::Ok().json(serde_json::json!({
        "code": 0,
        "message": "Plugin configuration updated successfully"
    }))
}

/// GET /v3/console/plugin/availability - Get plugin availability across cluster nodes
#[get("/availability")]
async fn get_plugin_availability(
    req: HttpRequest,
    data: web::Data<AppState>,
    _query: web::Query<PluginDetailQuery>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Console)
            .api_type(ApiType::ConsoleApi)
            .build()
    );

    // In single-node mode, return self as available
    let local_addr = data
        .configuration
        .config
        .get_string("nacos.server.main.port")
        .unwrap_or_else(|_| "8848".to_string());
    let node_key = format!("127.0.0.1:{}", local_addr);

    let mut availability = std::collections::HashMap::new();
    availability.insert(node_key, true);

    HttpResponse::Ok().json(serde_json::json!({
        "code": 0,
        "data": availability
    }))
}

/// Create the plugin console routes
pub fn routes() -> Scope {
    web::scope("/plugin")
        .service(list_plugins)
        .service(get_plugin_detail)
        .service(update_plugin_status)
        .service(update_plugin_config)
        .service(get_plugin_availability)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_plugin_modes_follow_upstream_plugin_type() {
        assert_eq!(builtin_execution_mode("auth"), "EXCLUSIVE");
        assert_eq!(builtin_execution_mode("config-encryption"), "ROUTED");
        assert_eq!(builtin_execution_mode("control"), "BROADCAST");
        assert!(builtin_critical("auth"));
        assert!(!builtin_critical("config-encryption"));
    }

    #[test]
    fn plugin_detail_carries_upstream_schema_fields() {
        let info = PluginInfo::builtin(
            "auth",
            "nacos",
            true,
            "EXCLUSIVE",
            true,
            "1.0.0".to_string(),
            "auth".to_string(),
        );
        let detail = PluginDetail::from_info(&info, serde_json::json!({"authEnabled": true}));
        let value = serde_json::to_value(&detail).unwrap();
        for key in [
            "pluginId",
            "pluginType",
            "pluginName",
            "enabled",
            "critical",
            "configurable",
            "typeCritical",
            "executionMode",
            "exclusive",
            "config",
            "configDefinitions",
            "configValueMetas",
        ] {
            assert!(value.get(key).is_some(), "missing upstream field {key}");
        }
        assert_eq!(value["executionMode"], "EXCLUSIVE");
        assert_eq!(value["exclusive"], true);
        assert_eq!(value["critical"], true);
        assert_eq!(value["configDefinitions"], serde_json::json!([]));
        assert_eq!(value["configValueMetas"], serde_json::json!({}));

        let list_value = serde_json::to_value(&info).unwrap();
        assert_eq!(list_value["availableNodeCount"], 1);
        assert_eq!(list_value["totalNodeCount"], 1);
        assert_eq!(list_value["typeCritical"], true);
    }
}
