//! V3 Admin lock introspection endpoints
//!
//! Provides a read-only listing of distributed lock state from `CF_LOCKS`.
//! This is the Batata analogue of Nacos `LockManager.showLocks()`.

use actix_web::{HttpRequest, Responder, get, web};
use serde::Deserialize;

use crate::{error, model::common::AppState, model::response::Result};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", default)]
/// `ListLocksQuery` struct.
#[derive(Default)]
pub struct ListLocksQuery {
    #[serde(default)]
    /// `namespace_id` field.
    pub namespace_id: Option<String>,
}

/// GET /v3/admin/core/lock/list
///
/// Returns all locks currently stored in Raft state (both held and free).
/// In standalone (non-Raft) mode this endpoint returns an empty list because
/// the in-memory `LockService` is not surfaced here — lock introspection is
/// only meaningful in cluster mode where locks survive restart.
#[get("list")]
async fn list_locks(
    _req: HttpRequest,
    data: web::Data<AppState>,
    query: web::Query<ListLocksQuery>,
) -> impl Responder {
    let Some(ref raft) = data.raft_node else {
        let empty: Vec<serde_json::Value> = vec![];
        return Result::<Vec<serde_json::Value>>::http_success(empty);
    };

    let ns = query.namespace_id.as_deref().unwrap_or("").to_string();
    let raft = raft.clone();
    let scan = tokio::task::spawn_blocking(move || raft.list_locks(&ns)).await;
    match scan {
        Ok(Ok(locks)) => Result::<Vec<serde_json::Value>>::http_success(locks),
        Ok(Err(e)) => {
            let empty: Vec<serde_json::Value> = vec![];
            Result::<Vec<serde_json::Value>>::http_response(
                500,
                error::SERVER_ERROR.code,
                format!("Failed to list locks: {}", e),
                empty,
            )
        }
        Err(e) => {
            let empty: Vec<serde_json::Value> = vec![];
            Result::<Vec<serde_json::Value>>::http_response(
                500,
                error::SERVER_ERROR.code,
                format!("Failed to list locks: {}", e),
                empty,
            )
        }
    }
}

/// `routes` function.
///
/// # Returns
/// `actix_web :: Scope`.
pub fn routes() -> actix_web::Scope {
    web::scope("/lock").service(list_locks)
}
