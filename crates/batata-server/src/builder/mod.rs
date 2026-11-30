//! Builder module - trait-driven application building
//!
//! This module provides a builder pattern for constructing the Batata server
//! application with clear separation of concerns across different phases.

/// `app_builder` module.
pub mod app_builder;

/// Shared startup/shutdown phase timing (logs + metrics only).
pub(crate) mod lifecycle_timing;
/// Plugin-side wiring helpers used by the service phase.
pub(crate) mod plugin_wiring;
/// Service-side wiring helpers used by the service phase.
pub(crate) mod service_wiring;

/// Re-exported item.
pub use app_builder::AppBuilder;
/// Task registry shared with startup phases that spawn long-lived tasks.
pub(crate) use app_builder::BackgroundTasks;
