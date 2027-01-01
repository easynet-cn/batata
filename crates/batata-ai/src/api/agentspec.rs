//! AgentSpec HTTP API handlers — Nacos 3.x compatible
//!
//! Admin: `/v3/admin/ai/agentspecs` (15 endpoints)
//! Client: `/v3/client/ai/agentspecs` (2 endpoints)

use std::sync::Arc;

use actix_multipart::Multipart;
use actix_web::{HttpMessage, HttpRequest, HttpResponse, Responder, delete, get, post, put, web};
use futures::StreamExt;

use batata_common::{ActionTypes, ApiType, DEFAULT_NAMESPACE_ID, SignType};
use batata_server_common::model::app_state::AppState;
use batata_server_common::model::response::Result;
use batata_server_common::{Secured, secured};

use crate::model::agentspec::*;
use crate::service::traits::AgentSpecService;

fn normalize_namespace(ns: &str) -> &str {
    if ns.is_empty() {
        DEFAULT_NAMESPACE_ID
    } else {
        ns
    }
}

fn get_username(req: &HttpRequest) -> String {
    req.extensions()
        .get::<batata_common::IdentityContext>()
        .map(|ctx| ctx.username.clone())
        .unwrap_or_default()
}

// ============================================================================
// Admin handlers — `/v3/admin/ai/agentspecs`
// ============================================================================

/// GET /v3/admin/ai/agentspecs — Get agentspec detail (governance + all versions)
#[get("")]
async fn get_agentspec_detail(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    query: web::Query<AgentSpecForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let ns = normalize_namespace(&query.namespace_id);
    let name = match query.agent_spec_name.as_deref() {
        Some(n) if !n.is_empty() => n,
        _ => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_MISSING,
                "agentSpecName is required",
            );
        }
    };

    match agentspec_service
        .get_detail(ns, name, Some(get_username(&req).as_str()))
        .await
    {
        Ok(Some(meta)) => HttpResponse::Ok().json(Result::success(meta)),
        Ok(None) => Result::<()>::http_not_found(
            &batata_common::error::RESOURCE_NOT_FOUND,
            format!("AgentSpec '{}' not found", name),
        ),
        Err(e) => Result::<()>::http_internal_error(e),
    }
}

/// GET /v3/admin/ai/agentspecs/version — Get specific version detail
#[get("version")]
async fn get_agentspec_version(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    query: web::Query<AgentSpecForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let ns = normalize_namespace(&query.namespace_id);
    let name = match query.agent_spec_name.as_deref() {
        Some(n) if !n.is_empty() => n,
        _ => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_MISSING,
                "agentSpecName is required",
            );
        }
    };
    let version = match query.version.as_deref() {
        Some(v) if !v.is_empty() => v,
        _ => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_MISSING,
                "version is required",
            );
        }
    };

    match agentspec_service
        .get_version_detail(ns, name, version, Some(get_username(&req).as_str()))
        .await
    {
        Ok(Some(spec)) => HttpResponse::Ok().json(Result::success(spec)),
        Ok(None) => Result::<()>::http_not_found(
            &batata_common::error::RESOURCE_NOT_FOUND,
            format!("AgentSpec '{}' version '{}' not found", name, version),
        ),
        Err(e) => Result::<()>::http_internal_error(e),
    }
}

/// GET /v3/admin/ai/agentspecs/version/meta — Version metadata, skipping resource
/// file contents
#[get("version/meta")]
async fn get_agentspec_version_meta(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    query: web::Query<AgentSpecForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let ns = normalize_namespace(&query.namespace_id);
    let name = match query.agent_spec_name.as_deref() {
        Some(n) if !n.is_empty() => n,
        _ => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_MISSING,
                "agentSpecName is required",
            );
        }
    };
    let version = match query.version.as_deref() {
        Some(v) if !v.is_empty() => v,
        _ => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_MISSING,
                "version is required",
            );
        }
    };

    match agentspec_service
        .get_version_meta(ns, name, version, Some(get_username(&req).as_str()))
        .await
    {
        Ok(Some(spec)) => HttpResponse::Ok().json(Result::success(spec)),
        Ok(None) => Result::<()>::http_not_found(
            &batata_common::error::RESOURCE_NOT_FOUND,
            format!("AgentSpec '{}' version '{}' not found", name, version),
        ),
        Err(e) => Result::<()>::http_internal_error(e),
    }
}

/// GET /v3/admin/ai/agentspecs/version/download — Download agentspec version as JSON
#[get("version/download")]
async fn download_agentspec_version(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    query: web::Query<AgentSpecForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let ns = normalize_namespace(&query.namespace_id);
    let name = match query.agent_spec_name.as_deref() {
        Some(n) if !n.is_empty() => n,
        _ => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_MISSING,
                "agentSpecName is required",
            );
        }
    };
    let version = match query.version.as_deref() {
        Some(v) if !v.is_empty() => v,
        _ => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_MISSING,
                "version is required",
            );
        }
    };

    match agentspec_service
        .get_version_detail(ns, name, version, Some(get_username(&req).as_str()))
        .await
    {
        Ok(Some(spec)) => match serde_json::to_vec_pretty(&spec) {
            Ok(json_bytes) => HttpResponse::Ok()
                .content_type("application/json")
                .insert_header((
                    "Content-Disposition",
                    format!("attachment; filename=\"{}-{}.json\"", name, version),
                ))
                .body(json_bytes),
            Err(e) => Result::<()>::http_internal_error(anyhow::anyhow!(
                "JSON serialization error: {}",
                e
            )),
        },
        Ok(None) => Result::<()>::http_not_found(
            &batata_common::error::RESOURCE_NOT_FOUND,
            format!("AgentSpec '{}' version '{}' not found", name, version),
        ),
        Err(e) => Result::<()>::http_internal_error(e),
    }
}

/// DELETE /v3/admin/ai/agentspecs — Delete agentspec
#[delete("")]
async fn delete_agentspec(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    query: web::Query<AgentSpecForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let ns = normalize_namespace(&query.namespace_id);
    let name = match query.agent_spec_name.as_deref() {
        Some(n) if !n.is_empty() => n,
        _ => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_MISSING,
                "agentSpecName is required",
            );
        }
    };

    match agentspec_service
        .delete(ns, name, Some(get_username(&req).as_str()))
        .await
    {
        Ok(()) => HttpResponse::Ok().json(Result::success("ok")),
        Err(e) => Result::<()>::http_internal_error(e),
    }
}

/// GET /v3/admin/ai/agentspecs/list — List agentspecs with pagination
#[get("list")]
async fn list_agentspecs(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    query: web::Query<AgentSpecListForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let ns = normalize_namespace(&query.namespace_id);

    match agentspec_service
        .list(
            ns,
            query.agent_spec_name.as_deref(),
            query.search.as_deref(),
            query.page_no,
            query.page_size,
            Some(get_username(&req).as_str()),
        )
        .await
    {
        Ok(page) => HttpResponse::Ok().json(Result::success(page)),
        Err(e) => Result::<()>::http_internal_error(e),
    }
}

/// POST /v3/admin/ai/agentspecs/upload — Upload agentspec from ZIP file (multipart/form-data)
/// Params: namespaceId (query, optional), overwrite (query, optional, default=false)
/// Body: multipart with "file" field containing ZIP bytes
///
/// The ZIP must contain a `manifest.json` file with agentspec content.
/// Falls back to JSON body upload if Content-Type is application/json.
#[post("upload")]
async fn upload_agentspec(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    query: web::Query<AgentSpecUploadQuery>,
    mut payload: Multipart,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let ns = normalize_namespace(&query.namespace_id);
    let overwrite = query.overwrite;
    let author = get_username(&req);

    // Read ZIP file from multipart
    let mut zip_bytes: Option<Vec<u8>> = None;
    while let Some(Ok(mut field)) = payload.next().await {
        let field_name = field
            .content_disposition()
            .and_then(|cd| cd.get_name().map(|s| s.to_string()))
            .unwrap_or_default();

        if field_name == "file" {
            let mut data = Vec::new();
            while let Some(chunk) = field.next().await {
                match chunk {
                    Ok(bytes) => data.extend_from_slice(&bytes),
                    Err(e) => {
                        return Result::<()>::http_bad_request(
                            &batata_common::error::PARAMETER_VALIDATE_ERROR,
                            format!("Failed to read multipart data: {}", e),
                        );
                    }
                }
            }
            // Check size limit
            if data.len() as u64 > MAX_UPLOAD_ZIP_BYTES {
                return Result::<()>::http_bad_request(
                    &batata_common::error::PARAMETER_VALIDATE_ERROR,
                    format!(
                        "File too large: {} bytes (max: {} bytes)",
                        data.len(),
                        MAX_UPLOAD_ZIP_BYTES
                    ),
                );
            }
            zip_bytes = Some(data);
        }
    }

    let zip_data = match zip_bytes {
        Some(d) if !d.is_empty() => d,
        _ => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_MISSING,
                "Missing 'file' field in multipart upload",
            );
        }
    };

    // Parse ZIP to extract manifest.json and scoped resource files.
    let spec = match parse_agentspec_zip(&zip_data, ns) {
        Ok(s) => s,
        Err(e) => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_VALIDATE_ERROR,
                format!("Invalid agentspec ZIP: {}", e),
            );
        }
    };

    let name = spec.name.clone();

    match agentspec_service
        .upload(ns, &name, &spec, &author, overwrite)
        .await
    {
        Ok(spec_name) => HttpResponse::Ok().json(Result::success(spec_name)),
        Err(e) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            e.to_string(),
        ),
    }
}

/// Parse an AgentSpec ZIP, mirroring upstream `AgentSpecZipParser`.
///
/// Upstream derives the name from `manifest.json` -> `worker.suggested_name`
/// (not a top-level `name` field), keeps the manifest verbatim as `content`,
/// and exposes every non-manifest file under the manifest's directory as a
/// resource.
fn parse_agentspec_zip(
    zip_data: &[u8],
    namespace_id: &str,
) -> std::result::Result<AgentSpec, String> {
    use std::collections::HashMap;
    use std::io::Read;

    use batata_common::model::ai::agentspec::{
        AGENTSPEC_MAIN_FILE, AgentSpecResource, encode_agent_spec_resource_content,
    };

    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip_data))
        .map_err(|e| format!("Failed to read ZIP: {}", e))?;

    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    for i in 0..archive.len() {
        let mut file = archive
            .by_index(i)
            .map_err(|e| format!("Failed to read ZIP entry: {}", e))?;
        let name = file
            .name()
            .map_err(|e| format!("Failed to read ZIP entry name: {}", e))?
            .to_string();
        if file.is_dir() || is_macos_metadata(&name) {
            continue;
        }
        let mut content = Vec::new();
        file.read_to_end(&mut content)
            .map_err(|e| format!("Failed to read ZIP entry '{}': {}", name, e))?;
        entries.push((name, content));
    }

    let manifest_entry = entries
        .iter()
        .find(|(name, _)| {
            name == AGENTSPEC_MAIN_FILE || name.ends_with(&format!("/{AGENTSPEC_MAIN_FILE}"))
        })
        .ok_or_else(|| format!("{} file not found in zip", AGENTSPEC_MAIN_FILE))?;
    let manifest_content = String::from_utf8_lossy(&manifest_entry.1).to_string();
    let manifest: serde_json::Value = serde_json::from_str(&manifest_content)
        .map_err(|e| format!("manifest.json is not valid JSON: {}", e))?;

    let suggested_name = manifest
        .get("worker")
        .and_then(|w| w.get("suggested_name"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "worker.suggested_name is required in manifest.json".to_string())?;

    let description = manifest
        .get("description")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let biz_tags = ["tags", "bizTags"]
        .into_iter()
        .find_map(|key| match manifest.get(key) {
            Some(serde_json::Value::Array(items)) => {
                let normalized: Vec<String> = items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                    .map(str::to_string)
                    .collect();
                (!normalized.is_empty())
                    .then(|| serde_json::to_string(&normalized).unwrap_or_default())
            }
            Some(serde_json::Value::String(s)) => {
                let trimmed = s.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            }
            _ => None,
        });

    let prefix = match manifest_entry.0.rfind('/') {
        Some(idx) => &manifest_entry.0[..=idx],
        None => "",
    };

    let mut resources = HashMap::new();
    for (name, bytes) in &entries {
        if name.ends_with(AGENTSPEC_MAIN_FILE) {
            continue;
        }
        let relative = if prefix.is_empty() {
            name.as_str()
        } else if let Some(rest) = name.strip_prefix(prefix) {
            rest
        } else {
            continue;
        };
        if relative.is_empty() {
            continue;
        }
        let (res_type, res_name) = match relative.rsplit_once('/') {
            Some((dir, leaf)) => (dir.to_string(), leaf.to_string()),
            None => {
                let special = match relative {
                    "Dockerfile" => "dockerfile",
                    "tool-analysis.json" => "tool-analysis",
                    _ => "",
                };
                (special.to_string(), relative.to_string())
            }
        };
        let (content, metadata) = encode_agent_spec_resource_content(bytes, &res_name);
        let resource = AgentSpecResource {
            name: res_name,
            resource_type: res_type,
            content: Some(content),
            metadata,
        };
        resources.insert(resource.resource_map_key(), resource);
    }

    Ok(AgentSpec {
        namespace_id: namespace_id.to_string(),
        name: suggested_name.to_string(),
        description,
        content: Some(manifest_content),
        biz_tags,
        resource: resources,
    })
}

fn is_macos_metadata(name: &str) -> bool {
    name.starts_with("__MACOSX/")
        || name.contains("/__MACOSX/")
        || name
            .rsplit('/')
            .next()
            .is_some_and(|f| f.starts_with("._") || f == ".DS_Store")
}

/// POST /v3/admin/ai/agentspecs/draft — Create draft
#[post("draft")]
async fn create_draft(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    body: web::Form<AgentSpecDraftCreateForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let form = body.into_inner();
    let ns = normalize_namespace(&form.namespace_id);
    let author = get_username(&req);

    let initial_content: Option<AgentSpec> = form
        .agent_spec_card
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());

    // Resolve name: form param takes priority, then from agentSpecCard JSON
    let agent_spec_name = form
        .agent_spec_name
        .as_deref()
        .filter(|n| !n.is_empty())
        .or_else(|| initial_content.as_ref().map(|s| s.name.as_str()))
        .unwrap_or("");

    if agent_spec_name.is_empty() {
        return Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_MISSING,
            "agentSpecName or agentSpecCard with name is required",
        );
    }

    match agentspec_service
        .create_draft(
            ns,
            agent_spec_name,
            form.based_on_version.as_deref(),
            form.target_version.as_deref(),
            initial_content.as_ref(),
            &author,
        )
        .await
    {
        Ok(version) => HttpResponse::Ok().json(Result::success(version)),
        Err(e) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            e.to_string(),
        ),
    }
}

/// PUT /v3/admin/ai/agentspecs/draft — Update draft
#[put("draft")]
async fn update_draft(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    body: web::Form<AgentSpecUpdateForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let form = body.into_inner();
    let ns = normalize_namespace(&form.namespace_id);

    let spec: AgentSpec = match form
        .agent_spec_card
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
    {
        Ok(Some(s)) => s,
        Ok(None) => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_MISSING,
                "agentSpecCard is required",
            );
        }
        Err(e) => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_VALIDATE_ERROR,
                format!("Invalid agentSpecCard JSON: {}", e),
            );
        }
    };

    // Resolve name: form param takes priority, then from agentSpecCard JSON content
    let agent_spec_name = form
        .agent_spec_name
        .as_deref()
        .filter(|n| !n.is_empty())
        .or({
            if !spec.name.is_empty() {
                Some(spec.name.as_str())
            } else {
                None
            }
        })
        .unwrap_or("");

    if agent_spec_name.is_empty() {
        return Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_MISSING,
            "agentSpecName or agentSpecCard with name is required",
        );
    }

    match agentspec_service
        .update_draft(
            ns,
            agent_spec_name,
            &spec,
            Some(get_username(&req).as_str()),
        )
        .await
    {
        Ok(()) => HttpResponse::Ok().json(Result::success("ok")),
        Err(e) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            e.to_string(),
        ),
    }
}

/// DELETE /v3/admin/ai/agentspecs/draft — Delete draft
#[delete("draft")]
async fn delete_draft(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    query: web::Query<AgentSpecForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let ns = normalize_namespace(&query.namespace_id);
    let name = match query.agent_spec_name.as_deref() {
        Some(n) if !n.is_empty() => n,
        _ => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_MISSING,
                "agentSpecName is required",
            );
        }
    };

    match agentspec_service
        .delete_draft(ns, name, Some(get_username(&req).as_str()))
        .await
    {
        Ok(()) => HttpResponse::Ok().json(Result::success("ok")),
        Err(e) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            e.to_string(),
        ),
    }
}

/// POST /v3/admin/ai/agentspecs/submit — Submit version for review
#[post("submit")]
async fn submit_agentspec(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    body: web::Form<AgentSpecSubmitForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let form = body.into_inner();
    let ns = normalize_namespace(&form.namespace_id);

    match agentspec_service
        .submit(
            ns,
            &form.agent_spec_name,
            &form.version,
            Some(get_username(&req).as_str()),
        )
        .await
    {
        Ok(version) => HttpResponse::Ok().json(Result::success(version)),
        Err(e) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            e.to_string(),
        ),
    }
}

/// POST /v3/admin/ai/agentspecs/publish — Publish approved version
#[post("publish")]
async fn publish_agentspec(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    body: web::Form<AgentSpecPublishForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let form = body.into_inner();
    let ns = normalize_namespace(&form.namespace_id);

    match agentspec_service
        .publish(
            ns,
            &form.agent_spec_name,
            &form.version,
            Some(get_username(&req).as_str()),
        )
        .await
    {
        Ok(()) => HttpResponse::Ok().json(Result::success("ok")),
        Err(e) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            e.to_string(),
        ),
    }
}

/// POST /v3/admin/ai/agentspecs/force-publish — Publish bypassing the review gate
#[post("force-publish")]
async fn force_publish_agentspec(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    body: web::Form<AgentSpecPublishForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let form = body.into_inner();
    let ns = normalize_namespace(&form.namespace_id);

    match agentspec_service
        .force_publish(
            ns,
            &form.agent_spec_name,
            &form.version,
            Some(get_username(&req).as_str()),
        )
        .await
    {
        Ok(()) => HttpResponse::Ok().json(Result::success("ok")),
        Err(e) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            e.to_string(),
        ),
    }
}

/// POST /v3/admin/ai/agentspecs/redraft — Move a version back to draft
#[post("redraft")]
async fn redraft_agentspec(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    body: web::Form<AgentSpecPublishForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let form = body.into_inner();
    let ns = normalize_namespace(&form.namespace_id);

    match agentspec_service
        .redraft(
            ns,
            &form.agent_spec_name,
            &form.version,
            Some(get_username(&req).as_str()),
        )
        .await
    {
        Ok(()) => HttpResponse::Ok().json(Result::success("ok")),
        Err(e) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            e.to_string(),
        ),
    }
}

/// PUT /v3/admin/ai/agentspecs/labels — Update label->version routing
#[put("labels")]
async fn update_labels(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    body: web::Form<AgentSpecLabelsUpdateForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let form = body.into_inner();
    let ns = normalize_namespace(&form.namespace_id);

    let labels: std::collections::HashMap<String, String> = match serde_json::from_str(&form.labels)
    {
        Ok(l) => l,
        Err(e) => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_VALIDATE_ERROR,
                format!("Invalid labels JSON: {}", e),
            );
        }
    };

    match agentspec_service
        .update_labels(
            ns,
            &form.agent_spec_name,
            labels,
            Some(get_username(&req).as_str()),
        )
        .await
    {
        Ok(()) => HttpResponse::Ok().json(Result::success("ok")),
        Err(e) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            e.to_string(),
        ),
    }
}

/// PUT /v3/admin/ai/agentspecs/biz-tags — Update business tags
#[put("biz-tags")]
async fn update_biz_tags(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    body: web::Form<AgentSpecBizTagsUpdateForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let form = body.into_inner();
    let ns = normalize_namespace(&form.namespace_id);

    match agentspec_service
        .update_biz_tags(
            ns,
            &form.agent_spec_name,
            &form.biz_tags,
            Some(get_username(&req).as_str()),
        )
        .await
    {
        Ok(()) => HttpResponse::Ok().json(Result::success("ok")),
        Err(e) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            e.to_string(),
        ),
    }
}

/// POST /v3/admin/ai/agentspecs/online — Online operation
#[post("online")]
async fn online_agentspec(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    body: web::Form<AgentSpecOnlineForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let form = body.into_inner();
    let ns = normalize_namespace(&form.namespace_id);

    match agentspec_service
        .change_online_status(
            ns,
            &form.agent_spec_name,
            form.scope.as_deref(),
            form.version.as_deref(),
            true,
            Some(get_username(&req).as_str()),
        )
        .await
    {
        Ok(()) => HttpResponse::Ok().json(Result::success("ok")),
        Err(e) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            e.to_string(),
        ),
    }
}

/// POST /v3/admin/ai/agentspecs/offline — Offline operation
#[post("offline")]
async fn offline_agentspec(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    body: web::Form<AgentSpecOnlineForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let form = body.into_inner();
    let ns = normalize_namespace(&form.namespace_id);

    match agentspec_service
        .change_online_status(
            ns,
            &form.agent_spec_name,
            form.scope.as_deref(),
            form.version.as_deref(),
            false,
            Some(get_username(&req).as_str()),
        )
        .await
    {
        Ok(()) => HttpResponse::Ok().json(Result::success("ok")),
        Err(e) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            e.to_string(),
        ),
    }
}

/// PUT /v3/admin/ai/agentspecs/scope — Update visibility scope
#[put("scope")]
async fn update_scope(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    body: web::Form<AgentSpecScopeForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let form = body.into_inner();
    let ns = normalize_namespace(&form.namespace_id);

    match agentspec_service
        .update_scope(
            ns,
            &form.agent_spec_name,
            &form.scope,
            Some(get_username(&req).as_str()),
        )
        .await
    {
        Ok(()) => HttpResponse::Ok().json(Result::success("ok")),
        Err(e) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            e.to_string(),
        ),
    }
}

// ============================================================================
// Client handlers — `/v3/client/ai/agentspecs`
// ============================================================================

/// GET /v3/client/ai/agentspecs — Query agentspec by label/version/latest (runtime)
/// Returns JSON (not ZIP) since AgentSpec uses manifest.json format
/// Nacos: OPEN_API + ALLOW_ANONYMOUS
#[get("")]
async fn client_query_agentspec(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    query: web::Query<AgentSpecQueryForm>,
) -> impl Responder {
    // Nacos uses OPEN_API + ALLOW_ANONYMOUS for client SDK access
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Ai)
            .api_type(ApiType::OpenApi)
            .build()
    );

    let ns = normalize_namespace(&query.namespace_id);

    match agentspec_service
        .query(
            ns,
            &query.name,
            query.version.as_deref(),
            query.label.as_deref(),
            Some(get_username(&req).as_str()),
        )
        .await
    {
        Ok(Some(spec)) => HttpResponse::Ok().json(Result::success(spec)),
        Ok(None) => Result::<()>::http_not_found(
            &batata_common::error::RESOURCE_NOT_FOUND,
            format!("AgentSpec '{}' not found or not online", query.name),
        ),
        Err(e) => Result::<()>::http_internal_error(e),
    }
}

/// GET /v3/client/ai/agentspecs/search — Search agentspecs for discovery (client)
/// Returns only enabled agentspecs with online versions
#[get("search")]
async fn client_search_agentspecs(
    req: HttpRequest,
    data: web::Data<AppState>,
    agentspec_service: web::Data<Arc<dyn AgentSpecService>>,
    query: web::Query<AgentSpecSearchForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Ai)
            .api_type(ApiType::OpenApi)
            .build()
    );

    let ns = normalize_namespace(&query.namespace_id);

    match agentspec_service
        .search(
            ns,
            query.keyword.as_deref(),
            query.page_no,
            query.page_size,
            Some(get_username(&req).as_str()),
        )
        .await
    {
        Ok(page) => HttpResponse::Ok().json(Result::success(page)),
        Err(e) => Result::<()>::http_internal_error(e),
    }
}

// ============================================================================
// Upload form (JSON body for upload endpoint)
// ============================================================================

/// JSON body for agentspec upload
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSpecUploadForm {
    /// Optional AgentSpec name; falls back to the name inside the uploaded card.
    pub agent_spec_name: Option<String>,
    /// Optional AgentSpec manifest JSON uploaded as a form field.
    pub agent_spec_card: Option<String>,
}

// ============================================================================
// Route configuration
// ============================================================================

/// Configure admin agentspec routes at `/v3/admin/ai/agentspecs`
pub fn admin_routes() -> actix_web::Scope {
    web::scope("/agentspecs")
        .service(list_agentspecs)
        .service(download_agentspec_version)
        .service(get_agentspec_version)
        .service(get_agentspec_version_meta)
        .service(upload_agentspec)
        .service(create_draft)
        .service(update_draft)
        .service(delete_draft)
        .service(submit_agentspec)
        .service(publish_agentspec)
        .service(force_publish_agentspec)
        .service(redraft_agentspec)
        .service(update_labels)
        .service(update_biz_tags)
        .service(online_agentspec)
        .service(offline_agentspec)
        .service(update_scope)
        .service(get_agentspec_detail)
        .service(delete_agentspec)
}

/// Configure client agentspec routes at `/v3/client/ai/agentspecs`
pub fn client_routes() -> actix_web::Scope {
    web::scope("/agentspecs")
        .service(client_search_agentspecs)
        .service(client_query_agentspec)
}
