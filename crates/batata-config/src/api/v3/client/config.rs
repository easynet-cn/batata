//! V3 Client config SDK API endpoint
//!
//! Mirrors Nacos `ConfigOpenApiController` (`GET /v3/client/cs/config`):
//! validates `dataId`/`groupName`/`namespaceId`, resolves gray/beta configs by
//! client IP through the query chain, and returns `Result<ConfigQueryResponse>`
//! where gray matches set `beta` (beta rule) or `tag` (tag rule, URL-encoded
//! raw expression) instead of exposing the internal gray name.

use std::collections::HashMap;

use actix_web::{HttpRequest, HttpResponse, Responder, get, web};
use tracing::warn;

use batata_common::{ActionTypes, ApiType, DEFAULT_NAMESPACE_ID, SignType, is_valid};
use batata_server_common::{
    error,
    model::{AppState, response::Result},
    secured,
    secured::Secured,
};

use crate::api::config_model::ConfigQueryResponse;
use crate::api::request_identity::request_src_ip;
use crate::handler::config_handler::{java_url_encode, try_find_matching_gray_config};

/// Query parameters for `GET /v3/client/cs/config`.
///
/// Upstream `ConfigFormV3` binds `groupName` (not legacy `group`) and treats
/// missing parameters as a 400 error. Fields are optional so validation can
/// produce a controlled response mentioning the missing parameter.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ClientConfigQueryParam {
    data_id: Option<String>,
    group_name: Option<String>,
    namespace_id: Option<String>,
}

fn client_bad_request(
    code: &batata_common::error::ErrorCode,
    detail: impl Into<String>,
) -> HttpResponse {
    Result::<String>::http_response(400, code.code, code.message.to_string(), detail.into())
}

fn required_param(value: Option<&str>, name: &str) -> std::result::Result<String, HttpResponse> {
    match value {
        Some(v) if !v.trim().is_empty() => Ok(v.to_string()),
        _ => Err(client_bad_request(
            &error::PARAMETER_MISSING,
            format!("Required parameter '{name}' type String is not present"),
        )),
    }
}

fn not_found_response() -> HttpResponse {
    HttpResponse::Ok().json(Result::<Option<ConfigQueryResponse>>::new(
        error::RESOURCE_NOT_FOUND.code,
        error::RESOURCE_NOT_FOUND.message.to_string(),
        Option::<ConfigQueryResponse>::None,
    ))
}

/// GET /v3/client/cs/config
#[get("")]
async fn get_config(req: HttpRequest, data: web::Data<AppState>) -> impl Responder {
    let params: ClientConfigQueryParam = match serde_urlencoded::from_str(req.query_string()) {
        Ok(params) => params,
        Err(e) => {
            return client_bad_request(
                &error::PARAMETER_VALIDATE_ERROR,
                format!("invalid request parameter: {e}"),
            );
        }
    };

    // ConfigFormV3#validate: groupName first, then dataId.
    let group = match required_param(params.group_name.as_deref(), "groupName") {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let data_id = match required_param(params.data_id.as_deref(), "dataId") {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    // ParamUtils.checkParam(dataId, group, namespaceId).
    if !is_valid(data_id.trim()) {
        return client_bad_request(
            &error::PARAMETER_VALIDATE_ERROR,
            format!("invalid dataId : {data_id}"),
        );
    }
    if !is_valid(&group) {
        return client_bad_request(
            &error::PARAMETER_VALIDATE_ERROR,
            format!("invalid group : {group}"),
        );
    }
    let raw_ns = params.namespace_id.as_deref().unwrap_or("");
    let namespace_id = if raw_ns.trim().is_empty() {
        DEFAULT_NAMESPACE_ID.to_string()
    } else if !is_valid(raw_ns.trim()) {
        return client_bad_request(&error::PARAMETER_VALIDATE_ERROR, "invalid namespaceId");
    } else {
        raw_ns.trim().to_string()
    };
    if namespace_id.encode_utf16().count() > 128 {
        return client_bad_request(
            &error::PARAMETER_VALIDATE_ERROR,
            "too long namespaceId, over 128",
        );
    }

    let resource = format!("{namespace_id}:{group}:config/{data_id}");
    secured!(
        Secured::builder(&req, &data, &resource)
            .action(ActionTypes::Read)
            .sign_type(SignType::Config)
            .api_type(ApiType::OpenApi)
            .build()
    );

    let persistence = data.persistence();
    let enc_svc = crate::service::encryption::get_encryption_provider(&data);

    // Client OpenAPI query chain only supplies ClientIp; `Vipserver-Tag` is not
    // populated from the request in `ConfigOpenApiController`.
    let resolved_ip = request_src_ip(&req);
    let client_ip = if resolved_ip == "unknown" {
        "127.0.0.1".to_string()
    } else {
        resolved_ip
    };
    let mut labels = HashMap::new();
    labels.insert(
        crate::model::gray_rule::labels::CLIENT_IP.to_string(),
        client_ip,
    );

    let matched =
        match try_find_matching_gray_config(persistence, &data_id, &group, &namespace_id, &labels)
            .await
        {
            Ok(matched) => matched,
            Err(e) => {
                warn!(error = %e, "Failed to query gray config");
                return Result::<String>::http_response(
                    500,
                    error::SERVER_ERROR.code,
                    e.to_string(),
                    String::new(),
                );
            }
        };

    if let Some(matched) = matched {
        let decrypted = enc_svc
            .decrypt_if_needed(&data_id, &matched.content, &matched.encrypted_data_key)
            .await;
        let mut response = ConfigQueryResponse::new();
        response.content = decrypted;
        response.md5 = matched.md5;
        response.encrypted_data_key = matched.encrypted_data_key;
        response.content_type = matched.config_type;
        response.last_modified = matched.modified_time;
        if matched.rule_type == crate::model::gray_rule::rule_type::BETA {
            response.is_beta = true;
        } else if matched.rule_type == crate::model::gray_rule::rule_type::TAG {
            response.tag = Some(java_url_encode(&matched.raw_expr));
        }
        return Result::<ConfigQueryResponse>::http_success(response);
    }

    // Fall through to formal config query.
    match persistence
        .config_find_one(&data_id, &group, &namespace_id)
        .await
    {
        Ok(Some(config)) => {
            let decrypted = enc_svc
                .decrypt_if_needed(&data_id, &config.content, &config.encrypted_data_key)
                .await;
            let mut response = ConfigQueryResponse::new();
            response.content = decrypted;
            response.md5 = config.md5;
            response.encrypted_data_key = config.encrypted_data_key;
            response.content_type = config.config_type;
            response.last_modified = config.modified_time;
            Result::<ConfigQueryResponse>::http_success(response)
        }
        Ok(None) => not_found_response(),
        Err(e) => {
            warn!(error = %e, "Failed to get config");
            Result::<String>::http_response(
                500,
                error::SERVER_ERROR.code,
                e.to_string(),
                String::new(),
            )
        }
    }
}

/// Builds the Actix web `Scope` of routes for this module.
pub fn routes() -> actix_web::Scope {
    web::scope("/config").service(get_config)
}
