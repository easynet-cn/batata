//! Batata Persistence - Database entities and persistence layer
//!
//! This crate provides:
//! - SeaORM entity definitions (auto-generated)
//! - Persistence trait abstractions for unified storage
//! - Domain model types for persistence operations

#![warn(missing_docs)]
#![allow(clippy::too_many_arguments)]
#![allow(clippy::type_complexity)]
#![allow(clippy::unnecessary_sort_by)]
#![allow(clippy::assertions_on_constants)]
#![allow(clippy::field_reassign_with_default)]
#![allow(clippy::result_large_err)]
#![allow(clippy::empty_line_after_doc_comments)]

use md5::Digest;

/// Bincode (de)serialization helpers re-exported from `batata_common`.
pub mod bincode {
    pub use batata_common::bincode::{deserialize, serialize};
}
/// Distributed (Raft cluster) persistence backend.
pub mod distributed;
/// Standalone embedded (RocksDB) persistence backend.
pub mod embedded;
/// `SeaORM` entity definitions.
pub mod entity;
/// Storage-agnostic domain model types returned by the persistence traits.
pub mod model;
/// External database (MySQL/PostgreSQL via SeaORM) persistence backend.
pub mod search_util;
pub mod sql;
/// Persistence trait abstractions for the unified storage layer.
pub mod traits;

/// Compute the canonical content MD5 (lower-case hex).
///
/// Shared by every persistence backend and by the config handler's fuzzy-watch
/// path so a config publish and its notification always agree on the digest.
pub fn content_md5(content: &str) -> String {
    const_hex::encode(md5::Md5::digest(content.as_bytes()))
}

/// Cache key for the gray-config lookup: `(data_id, group, tenant)`.
pub type GrayCacheKey = (String, String, String);

/// Short TTL for the persistence-layer gray lookup cache. Kept deliberately
/// small so a replicated write applied outside the persistence backend (Raft
/// apply on a follower / snapshot install) becomes visible quickly even
/// without an explicit invalidation callback.
pub const GRAY_CACHE_TTL_SECS: u64 = 5;
/// Bound on cached gray lists; prevents unbounded growth across namespaces.
pub const GRAY_CACHE_MAX_ENTRIES: u64 = 10_000;

/// Build the shared short-TTL cache used by both embedded and distributed
/// backends. The cached value is the *unfiltered* gray list: priority sorting
/// and first-match selection remain in the config handler.
pub fn new_gray_cache() -> moka::sync::Cache<GrayCacheKey, Vec<model::ConfigGrayStorageData>> {
    moka::sync::Cache::builder()
        .max_capacity(GRAY_CACHE_MAX_ENTRIES)
        .time_to_live(std::time::Duration::from_secs(GRAY_CACHE_TTL_SECS))
        .build()
}

// Re-export sea-orm for convenience
pub use sea_orm;

// Re-export entity prelude
pub use entity::prelude::*;

// Re-export persistence traits
pub use traits::{
    AiResourcePersistence, AuthPersistence, CapacityPersistence, ConfigPersistence,
    NamespacePersistence, PersistenceService,
};

// Re-export SQL backend
pub use sql::ExternalDbPersistService;

// Re-export embedded backend
pub use embedded::EmbeddedPersistService;

// Re-export distributed backend
pub use distributed::DistributedPersistService;

// Re-export model types
pub use model::{
    AiResourceInfo, AiResourceVersionInfo, CapacityInfo, ConfigGrayStorageData,
    ConfigHistoryStorageData, ConfigStorageData, DeployTopology, NamespaceInfo, Page,
    PermissionInfo, PipelineExecutionInfo, RoleInfo, StorageBackend, StorageMode, UserInfo,
};
