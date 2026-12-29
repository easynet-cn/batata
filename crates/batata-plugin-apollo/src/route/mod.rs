use actix_web::{HttpResponse, Responder, web};

/// Admin route handlers.
pub mod admin;
/// Config route handlers.
pub mod config;
/// Upstream Apollo ZIP import/export handlers.
pub mod import_export;
/// OpenAPI route handlers.
pub mod openapi;
/// Shared user-management helpers.
pub mod user_management;

async fn health_check() -> impl Responder {
    HttpResponse::Ok().json(serde_json::json!({"status": "ok"}))
}

/// Performs the `configure_routes` operation.
pub fn configure_routes(cfg: &mut actix_web::web::ServiceConfig) {
    cfg.route("/health", web::get().to(health_check));
    admin::configure_admin_routes(cfg);
    config::configure_config_routes(cfg);
    openapi::configure_openapi_routes(cfg);
}
