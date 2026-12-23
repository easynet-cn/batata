//! V3 Admin cluster management endpoints

use std::collections::HashMap;
use std::sync::Arc;

use actix_web::{HttpRequest, Responder, get, post, put, web};
use serde::Deserialize;

use batata_common::{ActionTypes, ApiType, DEFAULT_GROUP, DEFAULT_NAMESPACE_ID, SignType};
use batata_server_common::{
    Secured, error, model::app_state::AppState, model::response::Result, secured,
};

use crate::ClusterStatistics;
use batata_api::naming::NamingServiceProvider;

fn bad_cluster_form(message: impl Into<String>) -> actix_web::HttpResponse {
    Result::<bool>::http_response(
        400,
        error::PARAMETER_VALIDATE_ERROR.code,
        message.into(),
        false,
    )
}

/// Health checker payload. Upstream `UpdateClusterForm.healthChecker` is a
/// JSON-serialized `AbstractHealthChecker` (e.g. `{"type":"HTTP","path":"/health"}`);
/// batata also accepts the dotted form encoding (`healthChecker.type=HTTP`).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HealthCheckerForm {
    #[serde(default = "default_check_type")]
    r#type: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    headers: Option<String>,
    #[serde(default)]
    check_port: Option<i32>,
    #[serde(default)]
    use_instance_port: Option<bool>,
    /// Accepted for wire compatibility with upstream `Http.expectedResponseCode`;
    /// upstream `HttpHealthCheckProcessor` itself hardcodes HTTP 200.
    #[serde(default)]
    #[allow(dead_code)]
    expected_response_code: Option<i32>,
}

fn default_check_type() -> String {
    "TCP".to_string()
}

/// Parsed cluster write parameters, normalized across upstream Nacos 3.3.1
/// (`healthChecker` JSON string, `checkPort`, `useInstancePort4Check`,
/// `metadata` JSON string) and batata's dotted form encoding.
#[derive(Debug)]
struct ClusterWriteParams {
    namespace_id: String,
    group_name: String,
    service_name: String,
    cluster_name: String,
    health_check_type: String,
    check_port: i32,
    use_instance_port: bool,
    metadata: HashMap<String, String>,
}

/// Merge URL query and form body at key level, matching Spring form binding:
/// query parameters take precedence over body parameters for the same key.
fn collect_pairs(
    query: Option<web::Query<HashMap<String, String>>>,
    body: Option<web::Form<HashMap<String, String>>>,
) -> HashMap<String, String> {
    let mut pairs = body.map(web::Form::into_inner).unwrap_or_default();
    if let Some(query) = query {
        pairs.extend(query.into_inner());
    }
    pairs
}

fn parse_cluster_params(
    pairs: HashMap<String, String>,
    default_check_port: i32,
) -> std::result::Result<ClusterWriteParams, String> {
    let get = |key: &str| pairs.get(key).filter(|v| !v.is_empty()).cloned();
    let dotted = |key: &str| get(&format!("healthChecker.{key}"));

    let service_name = get("serviceName")
        .ok_or_else(|| "Required parameter 'serviceName' is missing".to_string())?;
    let cluster_name = get("clusterName")
        .ok_or_else(|| "Required parameter 'clusterName' is missing".to_string())?;
    let namespace_id = get("namespaceId").unwrap_or_else(|| DEFAULT_NAMESPACE_ID.to_string());
    let group_name = get("groupName").unwrap_or_else(|| DEFAULT_GROUP.to_string());

    // Upstream encodes healthChecker as a JSON string; reject malformed JSON
    // the same way `UpdateClusterForm.validate()` does (400, not 500 or ignore).
    let mut checker = match get("healthChecker") {
        Some(raw) => Some(
            serde_json::from_str::<HealthCheckerForm>(&raw)
                .map_err(|_| "Parameter 'healthChecker' is not valid JSON".to_string())?,
        ),
        None => None,
    };
    let mut checker = checker.take().unwrap_or_default();
    if let Some(value) = dotted("type") {
        checker.r#type = value;
    }
    if let Some(value) = dotted("path") {
        checker.path = Some(value);
    }
    if let Some(value) = dotted("headers") {
        checker.headers = Some(value);
    }
    if let Some(value) = dotted("checkPort").and_then(|v| v.parse().ok()) {
        checker.check_port = Some(value);
    }
    if let Some(value) = dotted("useInstancePort").or_else(|| dotted("useInstancePort4Check")) {
        checker.use_instance_port = value.parse().ok();
    }

    let check_port = checker
        .check_port
        .or_else(|| get("checkPort").and_then(|v| v.parse().ok()))
        .unwrap_or(default_check_port);
    let use_instance_port = checker
        .use_instance_port
        .or_else(|| get("useInstancePort4Check").and_then(|v| v.parse().ok()))
        .or_else(|| get("useInstancePort").and_then(|v| v.parse().ok()))
        .unwrap_or(true);

    let mut metadata = HashMap::new();
    if let Some(raw) = get("metadata") {
        // Upstream `UtilsAndCommons.parseMetadata` accepts a JSON object or
        // comma-separated `k=v` pairs.
        match serde_json::from_str::<HashMap<String, String>>(&raw) {
            Ok(map) => metadata.extend(map),
            Err(_) => {
                for pair in raw.split(',') {
                    let mut kv = pair.splitn(2, '=');
                    match (kv.next(), kv.next()) {
                        (Some(k), Some(v)) => {
                            metadata.insert(k.trim().to_string(), v.trim().to_string());
                        }
                        _ => {
                            return Err(format!("metadata format incorrect:{raw}"));
                        }
                    }
                }
            }
        }
    }
    for (key, value) in &pairs {
        if let Some(name) = key.strip_prefix("metadata.") {
            metadata.insert(name.to_string(), value.clone());
        }
    }
    // Upstream `Http.path` lives inside `healthChecker`; persist it in the
    // cluster metadata so the HTTP active probe uses the configured path.
    if let Some(path) = &checker.path {
        metadata.insert("health_check_path".to_string(), path.clone());
    }

    Ok(ClusterWriteParams {
        namespace_id,
        group_name,
        service_name,
        cluster_name,
        health_check_type: checker.r#type,
        check_port,
        use_instance_port,
        metadata,
    })
}

/// POST /v3/admin/ns/cluster
#[post("")]
async fn create_cluster(
    req: HttpRequest,
    data: web::Data<AppState>,
    naming_service: web::Data<Arc<dyn NamingServiceProvider>>,
    query: Option<web::Query<HashMap<String, String>>>,
    body: Option<web::Form<HashMap<String, String>>>,
) -> impl Responder {
    let pairs = collect_pairs(query, body);
    let params = match parse_cluster_params(pairs, 0) {
        Ok(params) => params,
        Err(message) => return bad_cluster_form(message),
    };

    let resource = format!(
        "{}:{}:naming/{}",
        params.namespace_id, params.group_name, params.service_name
    );
    secured!(
        Secured::builder(&req, &data, &resource)
            .action(ActionTypes::Write)
            .sign_type(SignType::Naming)
            .api_type(ApiType::AdminApi)
            .build()
    );

    match naming_service.create_cluster_config(
        &params.namespace_id,
        &params.group_name,
        &params.service_name,
        &params.cluster_name,
        &params.health_check_type,
        params.check_port,
        params.use_instance_port,
        params.metadata,
    ) {
        Ok(_) => Result::<bool>::http_success(true),
        Err(e) => actix_web::HttpResponse::BadRequest().json(Result::<()>::fail(e)),
    }
}

/// GET /v3/admin/ns/cluster/statistics
#[get("statistics")]
async fn get_cluster_statistics(
    req: HttpRequest,
    data: web::Data<AppState>,
    naming_service: web::Data<Arc<dyn NamingServiceProvider>>,
    path: web::Path<(String, String, String)>,
) -> impl Responder {
    let (namespace_id, group_name, service_name) = path.into_inner();

    let resource = format!("{}:{}:naming/{}", namespace_id, group_name, service_name);
    secured!(
        Secured::builder(&req, &data, &resource)
            .action(ActionTypes::Read)
            .sign_type(SignType::Naming)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let stats = naming_service.get_cluster_statistics(&namespace_id, &group_name, &service_name);
    Result::<Vec<ClusterStatistics>>::http_success(stats)
}

/// PUT /v3/admin/ns/cluster
#[put("")]
async fn update_cluster(
    req: HttpRequest,
    data: web::Data<AppState>,
    naming_service: web::Data<Arc<dyn NamingServiceProvider>>,
    query: Option<web::Query<HashMap<String, String>>>,
    body: Option<web::Form<HashMap<String, String>>>,
) -> impl Responder {
    let pairs = collect_pairs(query, body);
    let params = match parse_cluster_params(pairs, 80) {
        Ok(params) => params,
        Err(message) => return bad_cluster_form(message),
    };

    let resource = format!(
        "{}:{}:naming/{}",
        params.namespace_id, params.group_name, params.service_name
    );
    secured!(
        Secured::builder(&req, &data, &resource)
            .action(ActionTypes::Write)
            .sign_type(SignType::Naming)
            .api_type(ApiType::AdminApi)
            .build()
    );

    naming_service.update_cluster_health_check(
        &params.namespace_id,
        &params.group_name,
        &params.service_name,
        &params.cluster_name,
        &params.health_check_type,
        params.check_port,
        params.use_instance_port,
    );

    if !params.metadata.is_empty() {
        naming_service.update_cluster_metadata(
            &params.namespace_id,
            &params.group_name,
            &params.service_name,
            &params.cluster_name,
            params.metadata,
        );
    }

    Result::<bool>::http_success(true)
}

/// Performs the `routes` operation.
pub fn routes() -> actix_web::Scope {
    web::scope("/cluster")
        .service(create_cluster)
        .service(get_cluster_statistics)
        .service(update_cluster)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(items: &[(&str, &str)]) -> HashMap<String, String> {
        items
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn upstream_json_string_health_checker_is_accepted() {
        let params = parse_cluster_params(
            pairs(&[
                ("serviceName", "svc"),
                ("clusterName", "DEFAULT"),
                ("checkPort", "19514"),
                ("useInstancePort4Check", "true"),
                (
                    "healthChecker",
                    r#"{"type":"HTTP","path":"/health","expectedResponseCode":200}"#,
                ),
                ("metadata", r#"{"env":"prod"}"#),
            ]),
            80,
        )
        .expect("upstream wire shape");

        assert_eq!(params.health_check_type, "HTTP");
        assert_eq!(params.check_port, 19514);
        assert!(params.use_instance_port);
        assert_eq!(
            params.metadata.get("health_check_path"),
            Some(&"/health".to_string())
        );
        assert_eq!(params.metadata.get("env"), Some(&"prod".to_string()));
    }

    #[test]
    fn legacy_dotted_health_checker_is_accepted() {
        let params = parse_cluster_params(
            pairs(&[
                ("serviceName", "svc"),
                ("clusterName", "DEFAULT"),
                ("healthChecker.type", "TCP"),
                ("healthChecker.useInstancePort", "true"),
                ("metadata.zone", "az1"),
            ]),
            80,
        )
        .expect("dotted wire shape");

        assert_eq!(params.health_check_type, "TCP");
        assert_eq!(params.check_port, 80);
        assert!(params.use_instance_port);
        assert_eq!(params.metadata.get("zone"), Some(&"az1".to_string()));
    }

    #[test]
    fn malformed_health_checker_json_is_rejected() {
        let err = parse_cluster_params(
            pairs(&[
                ("serviceName", "svc"),
                ("clusterName", "DEFAULT"),
                ("healthChecker", "{not-json"),
            ]),
            80,
        )
        .expect_err("malformed JSON");

        assert_eq!(err, "Parameter 'healthChecker' is not valid JSON");
    }

    #[test]
    fn query_overrides_body_per_key() {
        let mut merged = collect_pairs(
            Some(web::Query(pairs(&[("serviceName", "query")]))),
            Some(web::Form(pairs(&[
                ("serviceName", "body"),
                ("clusterName", "DEFAULT"),
            ]))),
        );
        merged.remove("unused");
        assert_eq!(merged.get("serviceName"), Some(&"query".to_string()));
        assert_eq!(merged.get("clusterName"), Some(&"DEFAULT".to_string()));
    }
}
