//! Skill HTTP API handlers — Nacos 3.x compatible
//!
//! Admin: `/v3/admin/ai/skills` (16 endpoints)
//! Client: `/v3/client/ai/skills` (1 endpoint)

use std::sync::Arc;

use actix_multipart::Multipart;
use actix_web::{HttpMessage, HttpRequest, HttpResponse, Responder, delete, get, post, put, web};
use futures::StreamExt;

use batata_common::{ActionTypes, ApiType, DEFAULT_NAMESPACE_ID, SignType};
use batata_server_common::model::app_state::AppState;
use batata_server_common::model::response::Result;
use batata_server_common::{Secured, secured};

use crate::api::admin_form::AdminForm;
use crate::model::skill::*;
use crate::service::skill_zip;
use crate::service::traits::SkillService;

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
// Admin handlers — `/v3/admin/ai/skills`
// ============================================================================

/// GET /v3/admin/ai/skills — Get skill detail (governance + all versions)
#[get("")]
async fn get_skill_detail(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    query: web::Query<SkillForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let ns = normalize_namespace(&query.namespace_id);
    let name = match query.skill_name.as_deref() {
        Some(n) if !n.is_empty() => n,
        _ => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_MISSING,
                "skillName is required",
            );
        }
    };

    match skill_service
        .get_skill_detail(ns, name, Some(get_username(&req).as_str()))
        .await
    {
        Ok(Some(meta)) => HttpResponse::Ok().json(Result::success(meta)),
        Ok(None) => Result::<()>::http_not_found(
            &batata_common::error::SKILL_NOT_FOUND,
            format!("Skill '{}' not found", name),
        ),
        Err(e) => Result::<()>::http_internal_error(e),
    }
}

/// GET /v3/admin/ai/skills/version — Get specific version detail
#[get("version")]
async fn get_skill_version(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    query: web::Query<SkillForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let ns = normalize_namespace(&query.namespace_id);
    let name = match query.skill_name.as_deref() {
        Some(n) if !n.is_empty() => n,
        _ => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_MISSING,
                "skillName is required",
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

    match skill_service
        .get_skill_version_detail(ns, name, version, Some(get_username(&req).as_str()))
        .await
    {
        Ok(Some(skill)) => HttpResponse::Ok().json(Result::success(skill)),
        Ok(None) => Result::<()>::http_not_found(
            &batata_common::error::SKILL_NOT_FOUND,
            format!("Skill '{}' version '{}' not found", name, version),
        ),
        Err(e) => Result::<()>::http_internal_error(e),
    }
}

/// GET /v3/admin/ai/skills/version/download — Download skill version as ZIP
#[get("version/download")]
async fn download_skill_version(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    query: web::Query<SkillForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let ns = normalize_namespace(&query.namespace_id);
    let name = match query.skill_name.as_deref() {
        Some(n) if !n.is_empty() => n,
        _ => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_MISSING,
                "skillName is required",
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

    match skill_service
        .download_skill_version(ns, name, version, Some(get_username(&req).as_str()))
        .await
    {
        Ok(Some(skill)) => match skill_zip::skill_to_zip_bytes(&skill) {
            Ok(zip_bytes) => HttpResponse::Ok()
                .content_type("application/zip")
                .insert_header((
                    "Content-Disposition",
                    format!("attachment; filename=\"{}-{}.zip\"", name, version),
                ))
                .body(zip_bytes),
            Err(e) => Result::<()>::http_internal_error(e),
        },
        Ok(None) => Result::<()>::http_not_found(
            &batata_common::error::SKILL_NOT_FOUND,
            format!("Skill '{}' version '{}' not found", name, version),
        ),
        Err(e) => Result::<()>::http_internal_error(e),
    }
}

/// DELETE /v3/admin/ai/skills — Delete skill
#[delete("")]
async fn delete_skill(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    query: web::Query<SkillForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let ns = normalize_namespace(&query.namespace_id);
    let name = match query.skill_name.as_deref() {
        Some(n) if !n.is_empty() => n,
        _ => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_MISSING,
                "skillName is required",
            );
        }
    };

    match skill_service
        .delete_skill(ns, name, Some(get_username(&req).as_str()))
        .await
    {
        Ok(()) => HttpResponse::Ok().json(Result::success("ok")),
        Err(e) => Result::<()>::http_internal_error(e),
    }
}

/// GET /v3/admin/ai/skills/list — List skills with pagination
#[get("list")]
async fn list_skills(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    query: web::Query<SkillListForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let ns = normalize_namespace(&query.namespace_id);

    match skill_service
        .list_skills(
            ns,
            query.skill_name.as_deref(),
            query.search.as_deref(),
            query.order_by.as_deref(),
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

/// POST /v3/admin/ai/skills/upload — Upload skill from ZIP file (multipart/form-data)
/// Params: namespaceId, overwrite, targetVersion, uploadAction, autoPublishIfNew,
/// commitMsg (query or multipart form fields, matching upstream Spring `@RequestParam`),
/// plus the `file` multipart field.
#[post("upload")]
async fn upload_skill(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    query: web::Query<SkillUploadQuery>,
    payload: Multipart,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let (zip_bytes, form) = match read_multipart_upload(payload).await {
        Ok(parsed) => parsed,
        Err(e) => return zip_read_error(e),
    };
    let params = SkillUploadParams::merge(&query, &form);
    let ns = normalize_namespace(&params.namespace_id);
    let author = get_username(&req);

    // Parse skill from ZIP
    let skill = match skill_zip::parse_skill_from_zip(&zip_bytes, ns) {
        Ok(s) => s,
        Err(e) => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_VALIDATE_ERROR,
                format!("Failed to parse ZIP: {}", e),
            );
        }
    };

    let name = skill.name.clone();

    match skill_service
        .upload_skill(
            ns,
            &name,
            &skill,
            &author,
            params.overwrite,
            params.target_version.as_deref(),
            params.upload_action.as_deref(),
            params.auto_publish_if_new,
            Some(params.commit_msg.as_deref().unwrap_or("")),
        )
        .await
    {
        Ok(skill_name) => HttpResponse::Ok().json(Result::success(skill_name)),
        Err(e) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            e.to_string(),
        ),
    }
}

/// Why a multipart upload could not yield ZIP bytes.
enum ZipReadError {
    /// No `file` field, or an empty one.
    Missing,
    /// The upload exceeds the ZIP size limit.
    TooLarge(usize),
}

/// Read a multipart upload, returning the ZIP bytes and all non-file form fields.
/// Upstream binds `@RequestParam` from both query string and multipart form fields,
/// so non-file fields must be preserved rather than discarded alongside the file.
// `Result` here resolves to the HTTP response type, so the standard one is
// spelled out.
async fn read_multipart_upload(
    mut payload: Multipart,
) -> std::result::Result<(Vec<u8>, std::collections::HashMap<String, String>), ZipReadError> {
    let mut zip_bytes: Option<Vec<u8>> = None;
    let mut fields = std::collections::HashMap::new();
    while let Some(Ok(mut field)) = payload.next().await {
        let field_name = field
            .content_disposition()
            .and_then(|cd| cd.get_name().map(|s| s.to_string()))
            .unwrap_or_default();
        if field_name == "file" {
            let mut bytes = Vec::new();
            while let Some(Ok(chunk)) = field.next().await {
                bytes.extend_from_slice(&chunk);
                if bytes.len() > skill_zip::MAX_UPLOAD_ZIP_BYTES {
                    return Err(ZipReadError::TooLarge(skill_zip::MAX_UPLOAD_ZIP_BYTES));
                }
            }
            if bytes.is_empty() {
                return Err(ZipReadError::Missing);
            }
            zip_bytes = Some(bytes);
        } else if !field_name.is_empty() {
            let mut value = Vec::new();
            while let Some(Ok(chunk)) = field.next().await {
                value.extend_from_slice(&chunk);
                if value.len() > 8192 {
                    break;
                }
            }
            fields.insert(field_name, String::from_utf8_lossy(&value).into_owned());
        }
    }
    match zip_bytes {
        Some(bytes) => Ok((bytes, fields)),
        None => Err(ZipReadError::Missing),
    }
}

/// Turn a failed multipart read into the response upstream would give.
fn zip_read_error(error: ZipReadError) -> HttpResponse {
    match error {
        ZipReadError::Missing => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_MISSING,
            "file field is required",
        ),
        ZipReadError::TooLarge(max) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            format!("File too large (max {max} bytes)"),
        ),
    }
}

/// POST /v3/admin/ai/skills/upload/precheck — Report what an upload would do,
/// without applying it
#[post("upload/precheck")]
async fn precheck_upload_skill(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    query: web::Query<SkillUploadQuery>,
    payload: Multipart,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let (zip_bytes, form) = match read_multipart_upload(payload).await {
        Ok(parsed) => parsed,
        Err(e) => return zip_read_error(e),
    };
    let params = SkillUploadParams::merge(&query, &form);
    let ns = normalize_namespace(&params.namespace_id);

    match skill_service
        .precheck_upload_from_zip(ns, &zip_bytes, Some(get_username(&req).as_str()))
        .await
    {
        Ok(results) => HttpResponse::Ok().json(Result::success(results)),
        Err(e) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            e.to_string(),
        ),
    }
}

/// POST /v3/admin/ai/skills/upload/batch — Upload every skill in a ZIP
#[post("upload/batch")]
async fn batch_upload_skills(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    query: web::Query<SkillUploadQuery>,
    payload: Multipart,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let (zip_bytes, form) = match read_multipart_upload(payload).await {
        Ok(parsed) => parsed,
        Err(e) => return zip_read_error(e),
    };
    let params = SkillUploadParams::merge(&query, &form);
    let ns = normalize_namespace(&params.namespace_id);

    match skill_service
        .batch_upload_from_zip(
            ns,
            &zip_bytes,
            params.overwrite,
            Some(get_username(&req).as_str()),
        )
        .await
    {
        Ok(result) => HttpResponse::Ok().json(Result::success(result)),
        Err(e) => Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_VALIDATE_ERROR,
            e.to_string(),
        ),
    }
}

/// POST /v3/admin/ai/skills/draft — Create draft
#[post("draft")]
async fn create_draft(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    body: AdminForm<SkillDraftCreateForm>,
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

    let initial_content: Option<Skill> = form
        .skill_card
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());

    // Resolve skill name: form param takes priority, then from skill_card JSON
    let skill_name = form
        .skill_name
        .as_deref()
        .filter(|n| !n.is_empty())
        .or_else(|| initial_content.as_ref().map(|s| s.name.as_str()))
        .unwrap_or("");

    if skill_name.is_empty() {
        return Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_MISSING,
            "skillName or skillCard with name is required",
        );
    }

    match skill_service
        .create_draft(
            ns,
            skill_name,
            form.based_on_version.as_deref(),
            form.target_version.as_deref(),
            initial_content.as_ref(),
            &author,
            form.commit_msg.as_deref(),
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

/// PUT /v3/admin/ai/skills/draft — Update draft
#[put("draft")]
async fn update_draft(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    body: AdminForm<SkillUpdateForm>,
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

    let skill: Skill = match form
        .skill_card
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
    {
        Ok(Some(s)) => s,
        Ok(None) => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_MISSING,
                "skillCard is required",
            );
        }
        Err(e) => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_VALIDATE_ERROR,
                format!("Invalid skillCard JSON: {}", e),
            );
        }
    };

    // Resolve skill name: form param takes priority, then from skillCard JSON content
    let skill_name = form
        .skill_name
        .as_deref()
        .filter(|n| !n.is_empty())
        .or({
            if !skill.name.is_empty() {
                Some(skill.name.as_str())
            } else {
                None
            }
        })
        .unwrap_or("");

    if skill_name.is_empty() {
        return Result::<()>::http_bad_request(
            &batata_common::error::PARAMETER_MISSING,
            "skillName or skillCard with name is required",
        );
    }

    match skill_service
        .update_draft(
            ns,
            skill_name,
            &skill,
            Some(get_username(&req).as_str()),
            form.commit_msg.as_deref(),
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

/// DELETE /v3/admin/ai/skills/draft — Delete draft
#[delete("draft")]
async fn delete_draft(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    query: web::Query<SkillForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Write)
            .sign_type(SignType::Ai)
            .api_type(ApiType::AdminApi)
            .build()
    );

    let ns = normalize_namespace(&query.namespace_id);
    let name = match query.skill_name.as_deref() {
        Some(n) if !n.is_empty() => n,
        _ => {
            return Result::<()>::http_bad_request(
                &batata_common::error::PARAMETER_MISSING,
                "skillName is required",
            );
        }
    };

    match skill_service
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

/// POST /v3/admin/ai/skills/submit — Submit version for review
#[post("submit")]
async fn submit_skill(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    body: web::Form<SkillSubmitForm>,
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

    match skill_service
        .submit(
            ns,
            &form.skill_name,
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

/// POST /v3/admin/ai/skills/publish — Publish approved version
#[post("publish")]
async fn publish_skill(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    body: web::Form<SkillPublishForm>,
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

    match skill_service
        .publish(
            ns,
            &form.skill_name,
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

/// POST /v3/admin/ai/skills/force-publish — Publish bypassing the review gate
#[post("force-publish")]
async fn force_publish_skill(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    body: web::Form<SkillPublishForm>,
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

    match skill_service
        .force_publish(
            ns,
            &form.skill_name,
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

/// POST /v3/admin/ai/skills/redraft — Move a version back to draft
#[post("redraft")]
async fn redraft_skill(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    body: web::Form<SkillPublishForm>,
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

    match skill_service
        .redraft(
            ns,
            &form.skill_name,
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

/// PUT /v3/admin/ai/skills/labels — Update label→version routing
#[put("labels")]
async fn update_labels(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    body: web::Form<SkillLabelsUpdateForm>,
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

    match skill_service
        .update_labels(
            ns,
            &form.skill_name,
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

/// PUT /v3/admin/ai/skills/biz-tags — Update business tags
#[put("biz-tags")]
async fn update_biz_tags(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    body: web::Form<SkillBizTagsUpdateForm>,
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

    match skill_service
        .update_biz_tags(
            ns,
            &form.skill_name,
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

/// POST /v3/admin/ai/skills/online — Online operation
#[post("online")]
async fn online_skill(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    body: web::Form<SkillOnlineForm>,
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

    match skill_service
        .change_online_status(
            ns,
            &form.skill_name,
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

/// POST /v3/admin/ai/skills/offline — Offline operation
#[post("offline")]
async fn offline_skill(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    body: web::Form<SkillOnlineForm>,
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

    match skill_service
        .change_online_status(
            ns,
            &form.skill_name,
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

/// PUT /v3/admin/ai/skills/scope — Update visibility scope
#[put("scope")]
async fn update_scope(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    body: web::Form<SkillScopeForm>,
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

    match skill_service
        .update_scope(
            ns,
            &form.skill_name,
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
// Client handlers — `/v3/client/ai/skills`
// ============================================================================

/// GET /v3/client/ai/skills — Query skill by label/version/latest (runtime download)
/// Nacos: OPEN_API + ALLOW_ANONYMOUS
#[get("")]
async fn client_query_skill(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    query: web::Query<SkillQueryForm>,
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

    match skill_service
        .query_skill(
            ns,
            &query.name,
            query.version.as_deref(),
            query.label.as_deref(),
            Some(get_username(&req).as_str()),
        )
        .await
    {
        Ok(Some(skill)) => {
            // Return as ZIP (matching Nacos: ResponseEntity<byte[]>)
            match skill_zip::skill_to_zip_bytes(&skill) {
                Ok(zip_bytes) => HttpResponse::Ok()
                    .content_type("application/zip")
                    .body(zip_bytes),
                Err(e) => Result::<()>::http_internal_error(e),
            }
        }
        Ok(None) => Result::<()>::http_not_found(
            &batata_common::error::SKILL_NOT_FOUND,
            format!("Skill '{}' not found or not online", query.name),
        ),
        Err(e) => Result::<()>::http_internal_error(e),
    }
}

/// GET /v3/client/ai/skills/search — Search skills for discovery (client)
/// Returns only enabled skills with online versions
#[get("search")]
async fn client_search_skills(
    req: HttpRequest,
    data: web::Data<AppState>,
    skill_service: web::Data<Arc<dyn SkillService>>,
    query: web::Query<SkillSearchForm>,
) -> impl Responder {
    secured!(
        Secured::builder(&req, &data, "")
            .action(ActionTypes::Read)
            .sign_type(SignType::Ai)
            .api_type(ApiType::OpenApi)
            .build()
    );

    let ns = normalize_namespace(&query.namespace_id);

    match skill_service
        .search_skills(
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
// Upload query params (multipart upload uses query params + file body)
// ============================================================================

/// Upload query params for ZIP upload
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillUploadQuery {
    /// Namespace identifier.
    #[serde(default)]
    pub namespace_id: String,
    /// Whether to overwrite an existing working version.
    #[serde(default)]
    pub overwrite: bool,
    /// GA `targetVersion`: explicit version override for the uploaded draft.
    pub target_version: Option<String>,
    /// GA `uploadAction`: `CREATE_DRAFT` / `OVERWRITE_DRAFT` / `DELETE_DRAFT_AND_CREATE`.
    pub upload_action: Option<String>,
    /// GA `autoPublishIfNew`: force-publish the first upload automatically.
    #[serde(default)]
    pub auto_publish_if_new: bool,
    /// GA `commitMsg`: stored as the version-level description.
    pub commit_msg: Option<String>,
}

/// Effective upload parameters after merging query params and multipart form fields.
#[derive(Debug, Clone)]
struct SkillUploadParams {
    namespace_id: String,
    overwrite: bool,
    target_version: Option<String>,
    upload_action: Option<String>,
    auto_publish_if_new: bool,
    commit_msg: Option<String>,
}

impl SkillUploadParams {
    /// Upstream Spring `@RequestParam` accepts both query parameters and
    /// multipart form fields; form fields take precedence on collision.
    fn merge(query: &SkillUploadQuery, form: &std::collections::HashMap<String, String>) -> Self {
        let mut merged = match serde_json::to_value(query) {
            Ok(serde_json::Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        for (key, value) in form {
            let canonical = match key.as_str() {
                "namespace_id" => "namespaceId",
                "target_version" => "targetVersion",
                "upload_action" => "uploadAction",
                "auto_publish_if_new" => "autoPublishIfNew",
                "commit_msg" => "commitMsg",
                other => other,
            };
            let json_value = if canonical == "overwrite" || canonical == "autoPublishIfNew" {
                serde_json::Value::Bool(matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "true" | "1" | "on" | "yes"
                ))
            } else {
                serde_json::Value::String(value.clone())
            };
            merged.insert(canonical.to_string(), json_value);
        }
        let merged_query: SkillUploadQuery =
            serde_json::from_value(serde_json::Value::Object(merged))
                .unwrap_or_else(|_| query.clone());
        Self::from_query(merged_query)
    }

    fn from_query(query: SkillUploadQuery) -> Self {
        Self {
            namespace_id: query.namespace_id,
            overwrite: query.overwrite,
            target_version: query.target_version,
            upload_action: query.upload_action,
            auto_publish_if_new: query.auto_publish_if_new,
            commit_msg: query.commit_msg,
        }
    }
}

#[cfg(test)]
mod upload_param_tests {
    use super::*;
    use std::collections::HashMap;

    fn query() -> SkillUploadQuery {
        SkillUploadQuery {
            namespace_id: "public".to_string(),
            overwrite: false,
            target_version: None,
            upload_action: None,
            auto_publish_if_new: false,
            commit_msg: None,
        }
    }

    #[test]
    fn merge_reads_multipart_form_fields() {
        let mut form = HashMap::new();
        form.insert("autoPublishIfNew".to_string(), "true".to_string());
        form.insert("namespaceId".to_string(), "team".to_string());
        form.insert("commitMsg".to_string(), "initial".to_string());
        let params = SkillUploadParams::merge(&query(), &form);
        assert_eq!(params.namespace_id, "team");
        assert!(params.auto_publish_if_new);
        assert_eq!(params.commit_msg.as_deref(), Some("initial"));
    }

    #[test]
    fn merge_form_fields_override_query_and_accept_snake_case() {
        let mut base = query();
        base.auto_publish_if_new = true;
        base.overwrite = true;
        let mut form = HashMap::new();
        form.insert("auto_publish_if_new".to_string(), "false".to_string());
        form.insert("overwrite".to_string(), "false".to_string());
        form.insert("targetVersion".to_string(), "2.0.0".to_string());
        let params = SkillUploadParams::merge(&base, &form);
        assert!(!params.auto_publish_if_new);
        assert!(!params.overwrite);
        assert_eq!(params.target_version.as_deref(), Some("2.0.0"));
    }
}

// ============================================================================
// Route configuration
// ============================================================================

/// Configure admin skill routes at `/v3/admin/ai/skills`
pub fn admin_routes() -> actix_web::Scope {
    web::scope("/skills")
        .service(list_skills)
        .service(download_skill_version)
        .service(get_skill_version)
        .service(upload_skill)
        .service(precheck_upload_skill)
        .service(batch_upload_skills)
        .service(create_draft)
        .service(update_draft)
        .service(delete_draft)
        .service(submit_skill)
        .service(publish_skill)
        .service(force_publish_skill)
        .service(redraft_skill)
        .service(update_labels)
        .service(update_biz_tags)
        .service(online_skill)
        .service(offline_skill)
        .service(update_scope)
        .service(get_skill_detail)
        .service(delete_skill)
}

/// Configure client skill routes at `/v3/client/ai/skills`
pub fn client_routes() -> actix_web::Scope {
    web::scope("/skills")
        .service(client_search_skills)
        .service(client_query_skill)
}
