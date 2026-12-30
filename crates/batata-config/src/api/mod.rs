//! Config API handlers
//!
//! HTTP handlers for V2 and V3 config management endpoints.

/// Config model DTOs for the API layer.
pub mod config_model;
/// Upstream-aligned request identity resolution (`RequestUtil` / `WebUtils`).
pub mod request_identity;
/// V2 config management handlers.
pub mod v2;
/// V3 config management handlers.
pub mod v3;
