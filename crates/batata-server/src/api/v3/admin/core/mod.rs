//! Module `api::v3::admin::core` of the `batata-server` crate.
/// `cluster` module.
pub mod cluster;
/// `loader` module.
pub mod loader;
/// `lock` module.
pub mod lock;
/// `namespace` module.
pub mod namespace;
/// `ops` module.
pub mod ops;
/// `route` module.
pub mod route;
/// `state` module.
pub mod state;
/// Strict readiness aggregation for the state endpoints.
pub(crate) mod strict_readiness;
