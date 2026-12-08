//! Application startup utilities module.
//!
//! This module contains shared initialization code for both the root binary
//! and the batata-server crate.

/// `cluster` module.
pub mod cluster;
mod console_gateway;
mod dns;
mod grpc;
mod http;
mod istio_mcp;
mod istio_mcp_config;
/// `logging` module.
pub mod logging;
/// `persistence` module.
pub mod persistence;
/// `pprof` diagnostics module (on-demand CPU flamegraphs, feature-gated).
mod pprof;
mod raft_members;
mod shutdown;
mod telemetry;
mod xds;
mod xds_nacos_source;

/// Re-exported item.
pub use dns::{DnsConfig, DnsServer};
/// Re-exported item.
pub use grpc::{GrpcServers, start_grpc_servers};
#[cfg(any(feature = "consul", feature = "apollo"))]
/// Re-exported item.
pub use http::plugin_http_server;
/// Re-exported item.
pub use http::{AIServices, console_server, health_routes, main_server, mcp_registry_server};
/// Re-exported item.
pub use istio_mcp::{IstioMcpServerHandle, start_istio_mcp_service};
pub use istio_mcp_config::{IstioMcpConfigProvider, PersistenceIstioMcpConfigProvider};
/// Re-exported item.
pub use logging::{LogRotation, LoggingConfig, LoggingGuard, init_file_logging, init_logging};
/// Re-exported item.
pub use shutdown::{GracefulShutdown, ShutdownSignal, run_with_shutdown, wait_for_shutdown_signal};
#[cfg(feature = "http-tracing")]
pub use telemetry::shutdown_tracer_provider;
/// Re-exported item.
pub use telemetry::{
    OtelConfig, OtelGuard, get_subscriber, init_subscriber, init_tracing_with_otel,
};
/// Re-exported item.
pub use xds::{XdsServerHandle, start_xds_service};
