//! AgentSpec operation service — persistence-backed storage via ai_resource / ai_resource_version
//!
//! AgentSpecs use ai_resource (type="agentspec") for governance metadata.
//! Structurally identical to SkillOperationService but with type="agentspec"
//! and manifest.json as the main file instead of SKILL.md.
//!
//! Uses the `PersistenceService` trait abstraction instead of direct DB access.

use batata_common::datetime::DateTimeExt;
use batata_common::datetime::NaiveDateTimeExt;
use std::collections::HashMap;
use std::sync::Arc;

use batata_persistence::PersistenceService;
use batata_persistence::model::{AiResourceInfo, AiResourceVersionInfo, Page};
use tracing::debug;

use crate::model::agentspec::*;
use crate::service::version_lifecycle;

/// Parse ISO8601 datetime string to epoch milliseconds
fn parse_datetime_to_millis(s: &str) -> Option<i64> {
    // Try chrono parsing for ISO8601 with timezone
    if let Ok(dt) = batata_common::datetime::parse_rfc3339(s) {
        return Some(dt.timestamp_millis());
    }
    // Try parsing as "YYYY-MM-DD HH:MM:SS" (no timezone)
    if let Ok(dt) = batata_common::datetime::parse_naive_str(s) {
        return Some(dt.and_utc().timestamp_millis());
    }
    // Try parsing as epoch millis string
    s.parse::<i64>().ok()
}

/// Upstream stores a per-save `uniformId` (epoch millis) in every
/// `AgentSpecResource.metadata` for consistency tracking. Derive it from the
/// version row timestamps so the wire shape matches without changing storage.
fn uniform_id_of(ver: &AiResourceVersionInfo) -> i64 {
    ver.gmt_modified
        .as_deref()
        .or(ver.gmt_create.as_deref())
        .and_then(parse_datetime_to_millis)
        .unwrap_or_default()
}

/// AgentSpec operation service backed by ai_resource/ai_resource_version tables
pub struct AgentSpecOperationService {
    persistence: Arc<dyn PersistenceService>,
    visibility_manager: Arc<batata_visibility::VisibilityPluginManager>,
}

impl AgentSpecOperationService {
    /// Creates a new `AgentSpecOperationService`.
    ///
    /// Registers a default visibility service (with the optional auth plugin and
    /// auth enabled flag) if one is not already present.
    pub fn new(
        persistence: Arc<dyn PersistenceService>,
        auth_plugin: Option<Arc<dyn batata_common::AuthPlugin>>,
        auth_enabled: bool,
    ) -> Self {
        let visibility_manager = batata_visibility::VisibilityPluginManager::instance();
        if visibility_manager.default_service().is_none() {
            let mut service = batata_visibility::DefaultVisibilityService::new()
                .with_auth_disabled(!auth_enabled);
            if let Some(plugin) = auth_plugin {
                service = service.with_auth_plugin(plugin);
            }
            visibility_manager.register(Arc::new(service));
        }
        Self {
            persistence,
            visibility_manager,
        }
    }

    async fn check_visibility(
        &self,
        user: Option<&str>,
        action: &str,
        resource: &batata_persistence::model::AiResourceInfo,
    ) -> anyhow::Result<()> {
        let identity = user.unwrap_or("");
        let vis_resource = batata_visibility::GenericVisibilityResource {
            namespace_id: resource.namespace_id.clone(),
            resource_name: resource.name.clone(),
            resource_type: resource.resource_type.clone(),
            scope: resource.scope.clone(),
            owner: resource.owner.clone(),
        };
        let result = self
            .visibility_manager
            .validate_with_default(identity, action, "admin", &vis_resource)
            .await;
        if !result.is_allowed() {
            anyhow::bail!(
                "Visibility check failed: {}",
                result.reason().unwrap_or("access denied")
            );
        }
        Ok(())
    }

    async fn build_list_filter<'a>(
        &self,
        user: Option<&'a str>,
        name_filter: Option<&'a str>,
        search_accurate: bool,
    ) -> batata_persistence::model::AiResourceListFilter<'a> {
        let identity = user.unwrap_or("");
        let advisor = self
            .visibility_manager
            .advise_with_default(
                identity,
                batata_visibility::ACTION_READ,
                "admin",
                &batata_visibility::VisibilityQueryContext {
                    namespace_id: "".to_string(),
                    resource_type: AGENTSPEC_TYPE.to_string(),
                },
            )
            .await;

        let mut filter = batata_persistence::model::AiResourceListFilter::new()
            .with_name_filter(name_filter, search_accurate);

        match advisor.base_predicate {
            batata_visibility::BaseVisibilityPredicate::All => {}
            batata_visibility::BaseVisibilityPredicate::Public => {
                filter = filter.with_scope(Some(batata_visibility::SCOPE_PUBLIC));
            }
            batata_visibility::BaseVisibilityPredicate::Owner => {
                if !identity.is_empty() {
                    filter = filter.with_owner(Some(identity), false);
                }
            }
            batata_visibility::BaseVisibilityPredicate::PublicAndOwner => {
                if !identity.is_empty() {
                    filter = filter.with_owner(Some(identity), true);
                } else {
                    filter = filter.with_scope(Some(batata_visibility::SCOPE_PUBLIC));
                }
            }
        }
        filter
    }

    const CAS_MAX_RETRIES: u32 = 3;

    // ========================================================================
    // Internal helpers
    // ========================================================================

    async fn find_resource(
        &self,
        namespace_id: &str,
        name: &str,
    ) -> anyhow::Result<Option<AiResourceInfo>> {
        self.persistence
            .ai_resource_find(namespace_id, name, AGENTSPEC_TYPE)
            .await
    }

    async fn find_version(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<Option<AiResourceVersionInfo>> {
        self.persistence
            .ai_resource_version_find(namespace_id, name, AGENTSPEC_TYPE, version)
            .await
    }

    async fn list_versions_for_resource(
        &self,
        namespace_id: &str,
        name: &str,
    ) -> anyhow::Result<Vec<AiResourceVersionInfo>> {
        self.persistence
            .ai_resource_version_list(namespace_id, name, AGENTSPEC_TYPE)
            .await
    }

    fn parse_version_info(resource: &AiResourceInfo) -> AgentSpecVersionInfo {
        resource
            .version_info
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default()
    }

    fn resource_to_summary(resource: &AiResourceInfo) -> AgentSpecSummary {
        let vi = Self::parse_version_info(resource);
        AgentSpecSummary {
            namespace_id: resource.namespace_id.clone(),
            name: resource.name.clone(),
            description: resource.description.clone(),
            update_time: resource
                .gmt_modified
                .as_deref()
                .and_then(parse_datetime_to_millis),
            enable: resource.status.as_deref() == Some(RESOURCE_STATUS_ENABLE),
            biz_tags: resource.biz_tags.clone(),
            from: Some(resource.from.clone()),
            scope: Some(resource.scope.clone()),
            labels: vi.labels,
            editing_version: vi.editing_version,
            reviewing_version: vi.reviewing_version,
            online_cnt: vi.online_cnt,
            download_count: resource.download_count,
            owner: resource.owner.clone(),
            writable: true,
        }
    }

    fn version_to_summary(v: &AiResourceVersionInfo) -> AgentSpecVersionSummary {
        AgentSpecVersionSummary {
            version: v.version.clone(),
            status: v.status.clone(),
            author: v.author.clone(),
            description: v.description.clone(),
            create_time: v.gmt_create.as_deref().and_then(parse_datetime_to_millis),
            update_time: v.gmt_modified.as_deref().and_then(parse_datetime_to_millis),
            publish_pipeline_info: v.publish_pipeline_info.clone(),
            download_count: v.download_count,
        }
    }

    async fn update_version_info_cas(
        &self,
        namespace_id: &str,
        name: &str,
        expected_meta_version: i64,
        version_info: &AgentSpecVersionInfo,
    ) -> anyhow::Result<bool> {
        let vi_json = serde_json::to_string(version_info)?;

        let ok = self
            .persistence
            .ai_resource_update_version_info_cas(
                namespace_id,
                name,
                AGENTSPEC_TYPE,
                expected_meta_version,
                &vi_json,
                expected_meta_version + 1,
            )
            .await?;

        if ok {
            return Ok(true);
        }

        for _ in 1..Self::CAS_MAX_RETRIES {
            let resource = match self.find_resource(namespace_id, name).await? {
                Some(r) => r,
                None => return Ok(false),
            };
            let retry_ok = self
                .persistence
                .ai_resource_update_version_info_cas(
                    namespace_id,
                    name,
                    AGENTSPEC_TYPE,
                    resource.meta_version,
                    &vi_json,
                    resource.meta_version + 1,
                )
                .await?;
            if retry_ok {
                return Ok(true);
            }
        }

        anyhow::bail!("CAS conflict for agentspec '{}' after retries", name)
    }

    // ========================================================================
    // Admin operations
    // ========================================================================

    /// Returns the full AgentSpec metadata (governance info plus all version summaries).
    pub async fn get_detail(
        &self,
        namespace_id: &str,
        name: &str,
        user: Option<&str>,
    ) -> anyhow::Result<Option<AgentSpecMeta>> {
        let resource = match self.find_resource(namespace_id, name).await? {
            Some(r) => r,
            None => return Ok(None),
        };
        self.check_visibility(user, batata_visibility::ACTION_READ, &resource)
            .await?;
        let versions = self.list_versions_for_resource(namespace_id, name).await?;
        let vi = Self::parse_version_info(&resource);
        Ok(Some(AgentSpecMeta {
            namespace_id: resource.namespace_id.clone(),
            name: resource.name.clone(),
            description: resource.description.clone(),
            update_time: resource
                .gmt_modified
                .as_deref()
                .and_then(parse_datetime_to_millis),
            enable: resource.status.as_deref() == Some(RESOURCE_STATUS_ENABLE),
            biz_tags: resource.biz_tags.clone(),
            from: Some(resource.from.clone()),
            scope: Some(resource.scope.clone()),
            labels: vi.labels,
            editing_version: vi.editing_version,
            reviewing_version: vi.reviewing_version,
            online_cnt: vi.online_cnt,
            download_count: resource.download_count,
            owner: resource.owner.clone(),
            writable: true,
            versions: versions.iter().map(Self::version_to_summary).collect(),
        }))
    }

    /// Returns the full content of a specific AgentSpec version.
    pub async fn get_version_detail(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<Option<AgentSpec>> {
        let resource = match self.find_resource(namespace_id, name).await? {
            Some(r) => r,
            None => return Ok(None),
        };
        self.check_visibility(user, batata_visibility::ACTION_READ, &resource)
            .await?;

        let ver = match self.find_version(namespace_id, name, version).await? {
            Some(v) => v,
            None => return Ok(None),
        };
        let storage: AgentSpecStorage = ver
            .storage
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();

        let mut resources = HashMap::new();
        let mut content = None;
        let uniform_id = uniform_id_of(&ver);
        for file in &storage.files {
            if file.name == AGENTSPEC_MAIN_FILE {
                content = file.content.clone();
            } else {
                let mut metadata = HashMap::new();
                metadata.insert(
                    "uniformId".to_string(),
                    serde_json::Value::Number(uniform_id.into()),
                );
                let r = AgentSpecResource {
                    name: file.name.clone(),
                    resource_type: file.file_type.clone(),
                    content: file.content.clone(),
                    metadata,
                };
                resources.insert(r.resource_map_key(), r);
            }
        }

        Ok(Some(AgentSpec {
            namespace_id: namespace_id.to_string(),
            name: name.to_string(),
            description: ver.description.clone(),
            content,
            biz_tags: None,
            resource: resources,
        }))
    }

    /// Returns a version's metadata: the main content plus a resource list of
    /// name + type only, without resource file contents.
    ///
    /// Mirrors upstream `getAgentSpecVersionMeta`, which exists to answer
    /// "what does this version contain" while skipping resource file IO.
    pub async fn get_version_meta(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<Option<AgentSpec>> {
        let resource = match self.find_resource(namespace_id, name).await? {
            Some(r) => r,
            None => return Ok(None),
        };
        self.check_visibility(user, batata_visibility::ACTION_READ, &resource)
            .await?;

        let ver = match self.find_version(namespace_id, name, version).await? {
            Some(v) => v,
            None => return Ok(None),
        };
        let storage: AgentSpecStorage = ver
            .storage
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();

        let mut resources = HashMap::new();
        let mut content = None;
        for file in &storage.files {
            if file.name == AGENTSPEC_MAIN_FILE {
                content = file.content.clone();
            } else {
                let r = AgentSpecResource {
                    name: file.name.clone(),
                    resource_type: file.file_type.clone(),
                    // Metadata only: the file contents are deliberately omitted.
                    content: None,
                    metadata: HashMap::new(),
                };
                resources.insert(r.resource_map_key(), r);
            }
        }

        Ok(Some(AgentSpec {
            namespace_id: namespace_id.to_string(),
            name: name.to_string(),
            description: ver.description.clone(),
            content,
            biz_tags: None,
            resource: resources,
        }))
    }

    /// Deletes an AgentSpec and all of its versions.
    pub async fn delete(
        &self,
        namespace_id: &str,
        name: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()> {
        if let Some(resource) = self.find_resource(namespace_id, name).await? {
            self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
                .await?;
        }
        self.persistence
            .ai_resource_delete(namespace_id, name, AGENTSPEC_TYPE)
            .await?;
        self.persistence
            .ai_resource_version_delete_all(namespace_id, name, AGENTSPEC_TYPE)
            .await?;
        debug!(
            "Deleted agentspec '{}' in namespace '{}'",
            name, namespace_id
        );
        Ok(())
    }

    /// Lists AgentSpecs in a namespace with optional filtering and pagination.
    pub async fn list(
        &self,
        namespace_id: &str,
        name_filter: Option<&str>,
        search: Option<&str>,
        page_no: u64,
        page_size: u64,
        user: Option<&str>,
    ) -> anyhow::Result<Page<AgentSpecSummary>> {
        let search_accurate = search.unwrap_or("blur") == "accurate";
        let filter = self
            .build_list_filter(user, name_filter, search_accurate)
            .await;
        let page = self
            .persistence
            .ai_resource_list(namespace_id, AGENTSPEC_TYPE, &filter, page_no, page_size)
            .await?;
        let items: Vec<AgentSpecSummary> = page
            .page_items
            .iter()
            .map(Self::resource_to_summary)
            .collect();
        Ok(Page::new(page.total_count, page_no, page_size, items))
    }

    /// Uploads an AgentSpec (creates the resource and a draft version).
    pub async fn upload(
        &self,
        namespace_id: &str,
        name: &str,
        spec: &AgentSpec,
        author: &str,
        overwrite: bool,
    ) -> anyhow::Result<String> {
        let existing = self.find_resource(namespace_id, name).await?;
        if let Some(ref res) = existing {
            let vi = Self::parse_version_info(res);
            if !overwrite && (vi.editing_version.is_some() || vi.reviewing_version.is_some()) {
                anyhow::bail!(
                    "AgentSpec '{}' has a working version, set overwrite=true",
                    name
                );
            }
        }

        let version = self.resolve_upload_version(namespace_id, name).await?;
        let storage = self.spec_to_storage(spec);
        let storage_json = serde_json::to_string(&storage)?;

        if let Some(res) = existing {
            let mut vi = Self::parse_version_info(&res);
            vi.editing_version = Some(version.clone());
            self.update_version_info_cas(namespace_id, name, res.meta_version, &vi)
                .await?;
        } else {
            let vi = AgentSpecVersionInfo {
                editing_version: Some(version.clone()),
                ..Default::default()
            };
            let vi_json = serde_json::to_string(&vi)?;
            let resource = AiResourceInfo {
                name: name.to_string(),
                resource_type: AGENTSPEC_TYPE.to_string(),
                description: spec.description.clone(),
                status: Some(RESOURCE_STATUS_ENABLE.to_string()),
                namespace_id: namespace_id.to_string(),
                from: AGENTSPEC_DEFAULT_FROM.to_string(),
                version_info: Some(vi_json),
                meta_version: 1,
                scope: SCOPE_PRIVATE.to_string(),
                owner: author.to_string(),
                download_count: 0,
                ..Default::default()
            };
            self.persistence.ai_resource_insert(&resource).await?;
        }

        if overwrite {
            self.persistence
                .ai_resource_version_delete_by_status(
                    namespace_id,
                    name,
                    AGENTSPEC_TYPE,
                    VERSION_STATUS_DRAFT,
                )
                .await?;
        }

        // Upstream `AgentSpecOperationServiceImpl` substitutes `DEFAULT_AUTHOR`
        // ("nacos") for the version author while leaving resource `owner` empty
        // for an anonymous caller.
        let version_author = if author.is_empty() { "nacos" } else { author };
        let ver = AiResourceVersionInfo {
            resource_type: AGENTSPEC_TYPE.to_string(),
            author: Some(version_author.to_string()),
            name: name.to_string(),
            description: spec.description.clone(),
            status: VERSION_STATUS_DRAFT.to_string(),
            version: version.clone(),
            namespace_id: namespace_id.to_string(),
            storage: Some(storage_json),
            download_count: 0,
            ..Default::default()
        };
        self.persistence.ai_resource_version_insert(&ver).await?;

        debug!("Uploaded agentspec '{}' version '{}'", name, version);
        Ok(name.to_string())
    }

    /// Creates a new draft version, optionally forking from an existing version.
    pub async fn create_draft(
        &self,
        namespace_id: &str,
        name: &str,
        based_on_version: Option<&str>,
        target_version: Option<&str>,
        initial_content: Option<&AgentSpec>,
        author: &str,
    ) -> anyhow::Result<String> {
        let existing = self.find_resource(namespace_id, name).await?;
        let version = if let Some(tv) = target_version {
            tv.to_string()
        } else if let Some(bv) = based_on_version {
            next_patch_version(bv)
        } else {
            AGENTSPEC_DEFAULT_VERSION.to_string()
        };

        if self
            .find_version(namespace_id, name, &version)
            .await?
            .is_some()
        {
            anyhow::bail!(
                "Version '{}' already exists for agentspec '{}'",
                version,
                name
            );
        }

        let storage_json = if let Some(bv) = based_on_version {
            let base = self
                .find_version(namespace_id, name, bv)
                .await?
                .ok_or_else(|| anyhow::anyhow!("Base version '{}' not found", bv))?;
            base.storage.unwrap_or_default()
        } else if let Some(spec) = initial_content {
            let storage = self.spec_to_storage(spec);
            serde_json::to_string(&storage)?
        } else {
            // Upstream `createDraft` ignores `agentSpecCard` and creates an
            // empty draft for a brand-new AgentSpec.
            let empty = AgentSpec {
                namespace_id: namespace_id.to_string(),
                name: name.to_string(),
                ..Default::default()
            };
            serde_json::to_string(&self.spec_to_storage(&empty))?
        };

        if let Some(res) = existing {
            let mut vi = Self::parse_version_info(&res);
            if vi.editing_version.is_some() || vi.reviewing_version.is_some() {
                anyhow::bail!("AgentSpec '{}' already has a working version", name);
            }
            vi.editing_version = Some(version.clone());
            self.update_version_info_cas(namespace_id, name, res.meta_version, &vi)
                .await?;
        } else {
            let vi = AgentSpecVersionInfo {
                editing_version: Some(version.clone()),
                ..Default::default()
            };
            let vi_json = serde_json::to_string(&vi)?;
            let resource = AiResourceInfo {
                name: name.to_string(),
                resource_type: AGENTSPEC_TYPE.to_string(),
                description: initial_content.and_then(|s| s.description.clone()),
                status: Some(RESOURCE_STATUS_ENABLE.to_string()),
                namespace_id: namespace_id.to_string(),
                from: AGENTSPEC_DEFAULT_FROM.to_string(),
                version_info: Some(vi_json),
                meta_version: 1,
                scope: SCOPE_PRIVATE.to_string(),
                owner: author.to_string(),
                download_count: 0,
                ..Default::default()
            };
            self.persistence.ai_resource_insert(&resource).await?;
        }

        // Upstream `AgentSpecOperationServiceImpl` substitutes `DEFAULT_AUTHOR`
        // ("nacos") for the version author while leaving resource `owner` empty
        // for an anonymous caller.
        let version_author = if author.is_empty() { "nacos" } else { author };
        let ver = AiResourceVersionInfo {
            resource_type: AGENTSPEC_TYPE.to_string(),
            author: Some(version_author.to_string()),
            name: name.to_string(),
            description: initial_content.and_then(|s| s.description.clone()),
            status: VERSION_STATUS_DRAFT.to_string(),
            version: version.clone(),
            namespace_id: namespace_id.to_string(),
            storage: Some(storage_json),
            download_count: 0,
            ..Default::default()
        };
        self.persistence.ai_resource_version_insert(&ver).await?;
        debug!("Created agentspec draft '{}' version '{}'", name, version);
        Ok(version)
    }

    /// Overwrites the content of the current editing (draft) version.
    pub async fn update_draft(
        &self,
        namespace_id: &str,
        name: &str,
        spec: &AgentSpec,
        user: Option<&str>,
    ) -> anyhow::Result<()> {
        let resource = self
            .find_resource(namespace_id, name)
            .await?
            .ok_or_else(|| anyhow::anyhow!("AgentSpec '{}' not found", name))?;
        self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
            .await?;
        let vi = Self::parse_version_info(&resource);
        let draft_version = vi
            .editing_version
            .ok_or_else(|| anyhow::anyhow!("AgentSpec '{}' has no editing version", name))?;

        let storage = self.spec_to_storage(spec);
        let storage_json = serde_json::to_string(&storage)?;

        self.persistence
            .ai_resource_version_update_storage(
                namespace_id,
                name,
                AGENTSPEC_TYPE,
                &draft_version,
                &storage_json,
                spec.description.as_deref(),
            )
            .await?;
        Ok(())
    }

    /// Deletes the current draft version and clears the editing marker.
    pub async fn delete_draft(
        &self,
        namespace_id: &str,
        name: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()> {
        let resource = self
            .find_resource(namespace_id, name)
            .await?
            .ok_or_else(|| anyhow::anyhow!("AgentSpec '{}' not found", name))?;
        self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
            .await?;
        let vi = Self::parse_version_info(&resource);
        let draft_version = vi
            .editing_version
            .clone()
            .ok_or_else(|| anyhow::anyhow!("AgentSpec '{}' has no editing version", name))?;

        self.persistence
            .ai_resource_version_delete(namespace_id, name, AGENTSPEC_TYPE, &draft_version)
            .await?;

        let mut new_vi = vi;
        new_vi.editing_version = None;
        self.update_version_info_cas(namespace_id, name, resource.meta_version, &new_vi)
            .await?;
        Ok(())
    }

    /// Submits a draft version for review (draft → reviewing).
    pub async fn submit(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<String> {
        let resource = self
            .find_resource(namespace_id, name)
            .await?
            .ok_or_else(|| anyhow::anyhow!("AgentSpec '{}' not found", name))?;
        self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
            .await?;
        let ver = self
            .find_version(namespace_id, name, version)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Version '{}' not found", version))?;
        if ver.status != VERSION_STATUS_DRAFT {
            anyhow::bail!("Version '{}' is not in draft status", version);
        }

        self.persistence
            .ai_resource_version_update_status(
                namespace_id,
                name,
                AGENTSPEC_TYPE,
                version,
                VERSION_STATUS_REVIEWING,
            )
            .await?;

        let mut vi = Self::parse_version_info(&resource);
        vi.editing_version = None;
        vi.reviewing_version = Some(version.to_string());
        self.update_version_info_cas(namespace_id, name, resource.meta_version, &vi)
            .await?;
        Ok(version.to_string())
    }

    /// Publishes a version (reviewing → online).
    pub async fn publish(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()> {
        let resource = self
            .find_resource(namespace_id, name)
            .await?
            .ok_or_else(|| anyhow::anyhow!("AgentSpec '{}' not found", name))?;
        self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
            .await?;
        let ver = self
            .find_version(namespace_id, name, version)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Version '{}' not found", version))?;
        if ver.status != VERSION_STATUS_REVIEWING && ver.status != VERSION_STATUS_ONLINE {
            anyhow::bail!(
                "Version '{}' must be reviewing or online to publish",
                version
            );
        }

        self.persistence
            .ai_resource_version_update_status(
                namespace_id,
                name,
                AGENTSPEC_TYPE,
                version,
                VERSION_STATUS_ONLINE,
            )
            .await?;

        let mut vi = Self::parse_version_info(&resource);
        vi.reviewing_version = None;
        vi.online_cnt += 1;
        // The latest label is managed by the server, not requested by the
        // client (upstream deprecated the client-side flag in 3.3.0).
        vi.labels.insert("latest".to_string(), version.to_string());
        self.update_version_info_cas(namespace_id, name, resource.meta_version, &vi)
            .await?;
        Ok(())
    }

    /// Publish a version bypassing the review gate.
    ///
    /// The state machine is shared with every other AI resource type; only the
    /// resource type differs.
    pub async fn force_publish(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()> {
        let resource = self
            .find_resource(namespace_id, name)
            .await?
            .ok_or_else(|| anyhow::anyhow!("AgentSpec '{}' not found", name))?;
        self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
            .await?;

        version_lifecycle::force_publish(
            self.persistence.as_ref(),
            namespace_id,
            name,
            AGENTSPEC_TYPE,
            version,
        )
        .await?;
        Ok(())
    }

    /// Move a version back to draft so it can be edited again.
    pub async fn redraft(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()> {
        let resource = self
            .find_resource(namespace_id, name)
            .await?
            .ok_or_else(|| anyhow::anyhow!("AgentSpec '{}' not found", name))?;
        self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
            .await?;

        version_lifecycle::redraft(
            self.persistence.as_ref(),
            namespace_id,
            name,
            AGENTSPEC_TYPE,
            version,
        )
        .await?;
        Ok(())
    }

    /// Replaces the label → version routing for an AgentSpec.
    pub async fn update_labels(
        &self,
        namespace_id: &str,
        name: &str,
        labels: HashMap<String, String>,
        user: Option<&str>,
    ) -> anyhow::Result<()> {
        let resource = self
            .find_resource(namespace_id, name)
            .await?
            .ok_or_else(|| anyhow::anyhow!("AgentSpec '{}' not found", name))?;
        self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
            .await?;
        // Validate labels point to online versions
        for (label, version) in &labels {
            if let Some(ver) = self.find_version(namespace_id, name, version).await? {
                if ver.status != VERSION_STATUS_ONLINE {
                    anyhow::bail!(
                        "Label '{}' cannot point to non-online version '{}'",
                        label,
                        version
                    );
                }
            } else {
                anyhow::bail!(
                    "Label '{}' points to non-existent version '{}'",
                    label,
                    version
                );
            }
        }
        let mut vi = Self::parse_version_info(&resource);
        vi.labels = labels;
        self.update_version_info_cas(namespace_id, name, resource.meta_version, &vi)
            .await?;
        Ok(())
    }

    /// Updates the business tags of an AgentSpec.
    pub async fn update_biz_tags(
        &self,
        namespace_id: &str,
        name: &str,
        biz_tags: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()> {
        if let Some(resource) = self.find_resource(namespace_id, name).await? {
            self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
                .await?;
        }
        self.persistence
            .ai_resource_update_biz_tags(namespace_id, name, AGENTSPEC_TYPE, biz_tags)
            .await
    }

    /// Changes the online/offline status of an AgentSpec or a specific version.
    pub async fn change_online_status(
        &self,
        namespace_id: &str,
        name: &str,
        scope: Option<&str>,
        version: Option<&str>,
        online: bool,
        user: Option<&str>,
    ) -> anyhow::Result<()> {
        let resource = self
            .find_resource(namespace_id, name)
            .await?
            .ok_or_else(|| anyhow::anyhow!("AgentSpec '{}' not found", name))?;
        self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
            .await?;

        if scope == Some("agentspec") {
            let status = if online {
                RESOURCE_STATUS_ENABLE
            } else {
                RESOURCE_STATUS_DISABLE
            };
            self.persistence
                .ai_resource_update_status(namespace_id, name, AGENTSPEC_TYPE, status)
                .await?;
        } else {
            let version = version.ok_or_else(|| anyhow::anyhow!("version is required"))?;
            let status = if online {
                VERSION_STATUS_ONLINE
            } else {
                VERSION_STATUS_OFFLINE
            };
            self.persistence
                .ai_resource_version_update_status(
                    namespace_id,
                    name,
                    AGENTSPEC_TYPE,
                    version,
                    status,
                )
                .await?;

            let online_count = self
                .persistence
                .ai_resource_version_count_by_status(
                    namespace_id,
                    name,
                    AGENTSPEC_TYPE,
                    VERSION_STATUS_ONLINE,
                )
                .await? as i64;

            let mut vi = Self::parse_version_info(&resource);
            vi.online_cnt = online_count;
            self.update_version_info_cas(namespace_id, name, resource.meta_version, &vi)
                .await?;
        }
        Ok(())
    }

    /// Updates the visibility scope (PUBLIC/PRIVATE) of an AgentSpec.
    pub async fn update_scope(
        &self,
        namespace_id: &str,
        name: &str,
        scope: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()> {
        if let Some(resource) = self.find_resource(namespace_id, name).await? {
            self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
                .await?;
        }
        if scope != SCOPE_PUBLIC && scope != SCOPE_PRIVATE {
            anyhow::bail!("Invalid scope '{}', must be PUBLIC or PRIVATE", scope);
        }
        self.persistence
            .ai_resource_update_scope(namespace_id, name, AGENTSPEC_TYPE, scope)
            .await
    }

    // ========================================================================
    // Client operations
    // ========================================================================

    /// Queries a single online AgentSpec by label/version/latest (client runtime).
    pub async fn query(
        &self,
        namespace_id: &str,
        name: &str,
        version: Option<&str>,
        label: Option<&str>,
        user: Option<&str>,
    ) -> anyhow::Result<Option<AgentSpec>> {
        let resource = match self.find_resource(namespace_id, name).await? {
            Some(r) => r,
            None => return Ok(None),
        };
        self.check_visibility(user, batata_visibility::ACTION_READ, &resource)
            .await?;
        if resource.status.as_deref() != Some(RESOURCE_STATUS_ENABLE) {
            return Ok(None);
        }
        let vi = Self::parse_version_info(&resource);
        let resolved = if let Some(lbl) = label {
            vi.labels.get(lbl).cloned()
        } else if let Some(v) = version {
            Some(v.to_string())
        } else {
            vi.labels.get("latest").cloned()
        };
        let resolved = match resolved {
            Some(v) => v,
            None => return Ok(None),
        };
        let ver = match self.find_version(namespace_id, name, &resolved).await? {
            Some(v) if v.status == VERSION_STATUS_ONLINE => v,
            _ => return Ok(None),
        };

        let storage: AgentSpecStorage = ver
            .storage
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();

        let mut resources = HashMap::new();
        let mut content = None;
        let uniform_id = uniform_id_of(&ver);
        for file in &storage.files {
            if file.name == AGENTSPEC_MAIN_FILE {
                content = file.content.clone();
            } else {
                let mut metadata = HashMap::new();
                metadata.insert(
                    "uniformId".to_string(),
                    serde_json::Value::Number(uniform_id.into()),
                );
                let r = AgentSpecResource {
                    name: file.name.clone(),
                    resource_type: file.file_type.clone(),
                    content: file.content.clone(),
                    metadata,
                };
                resources.insert(r.resource_map_key(), r);
            }
        }

        Ok(Some(AgentSpec {
            namespace_id: namespace_id.to_string(),
            name: name.to_string(),
            description: ver.description,
            content,
            biz_tags: None,
            resource: resources,
        }))
    }

    /// Searches for enabled AgentSpecs with at least one online version.
    pub async fn search(
        &self,
        namespace_id: &str,
        keyword: Option<&str>,
        page_no: u64,
        page_size: u64,
        user: Option<&str>,
    ) -> anyhow::Result<Page<AgentSpecBasicInfo>> {
        // Fetch all enabled resources, then filter to those with online versions
        let all = self
            .persistence
            .ai_resource_find_all(namespace_id, AGENTSPEC_TYPE)
            .await?;

        let identity = user.unwrap_or("");
        let advisor = self
            .visibility_manager
            .advise_with_default(
                identity,
                batata_visibility::ACTION_READ,
                "client",
                &batata_visibility::VisibilityQueryContext {
                    namespace_id: namespace_id.to_string(),
                    resource_type: AGENTSPEC_TYPE.to_string(),
                },
            )
            .await;

        let filtered: Vec<AgentSpecBasicInfo> = all
            .iter()
            .filter(|r| r.status.as_deref() == Some(RESOURCE_STATUS_ENABLE))
            .filter(|r| {
                if let Some(kw) = keyword
                    && !kw.is_empty()
                {
                    r.name.contains(kw)
                } else {
                    true
                }
            })
            .filter(|r| match advisor.base_predicate {
                batata_visibility::BaseVisibilityPredicate::All => true,
                batata_visibility::BaseVisibilityPredicate::Public => {
                    r.scope == batata_visibility::SCOPE_PUBLIC
                }
                batata_visibility::BaseVisibilityPredicate::Owner => {
                    !identity.is_empty() && r.owner == identity
                }
                batata_visibility::BaseVisibilityPredicate::PublicAndOwner => {
                    r.scope == batata_visibility::SCOPE_PUBLIC
                        || (!identity.is_empty() && r.owner == identity)
                }
            })
            .filter(|r| Self::parse_version_info(r).online_cnt > 0)
            .map(|r| AgentSpecBasicInfo {
                namespace_id: r.namespace_id.clone(),
                name: r.name.clone(),
                description: r.description.clone(),
                update_time: r.gmt_modified.as_deref().and_then(parse_datetime_to_millis),
            })
            .collect();
        let total = filtered.len() as u64;
        let start = ((page_no.saturating_sub(1)) * page_size) as usize;
        let page_items: Vec<AgentSpecBasicInfo> = filtered
            .into_iter()
            .skip(start)
            .take(page_size as usize)
            .collect();
        Ok(Page::new(total, page_no, page_size, page_items))
    }

    // ========================================================================
    // Helpers
    // ========================================================================

    fn spec_to_storage(&self, spec: &AgentSpec) -> AgentSpecStorage {
        let mut files = Vec::new();
        if let Some(ref c) = spec.content {
            files.push(AgentSpecStorageFile {
                name: AGENTSPEC_MAIN_FILE.to_string(),
                file_type: "json".to_string(),
                content: Some(c.clone()),
            });
        }
        for res in spec.resource.values() {
            files.push(AgentSpecStorageFile {
                name: res.name.clone(),
                file_type: res.resource_type.clone(),
                content: res.content.clone(),
            });
        }
        AgentSpecStorage {
            files,
            storage_key: None,
        }
    }

    async fn resolve_upload_version(
        &self,
        namespace_id: &str,
        name: &str,
    ) -> anyhow::Result<String> {
        let versions = self.list_versions_for_resource(namespace_id, name).await?;
        if versions.is_empty() {
            return Ok(AGENTSPEC_DEFAULT_VERSION.to_string());
        }
        let mut max_ver = AGENTSPEC_DEFAULT_VERSION.to_string();
        for v in &versions {
            if compare_versions(&v.version, &max_ver) == std::cmp::Ordering::Greater {
                max_ver = v.version.clone();
            }
        }
        let next = next_patch_version(&max_ver);
        if self
            .find_version(namespace_id, name, &next)
            .await?
            .is_some()
        {
            Ok(next_patch_version(&next))
        } else {
            Ok(next)
        }
    }
}

#[async_trait::async_trait]
impl super::traits::AgentSpecService for AgentSpecOperationService {
    async fn get_detail(
        &self,
        namespace_id: &str,
        name: &str,
        _user: Option<&str>,
    ) -> anyhow::Result<Option<AgentSpecMeta>> {
        self.get_detail(namespace_id, name, _user).await
    }

    async fn get_version_detail(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        _user: Option<&str>,
    ) -> anyhow::Result<Option<AgentSpec>> {
        self.get_version_detail(namespace_id, name, version, _user)
            .await
    }

    async fn get_version_meta(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        _user: Option<&str>,
    ) -> anyhow::Result<Option<AgentSpec>> {
        self.get_version_meta(namespace_id, name, version, _user)
            .await
    }

    async fn delete(
        &self,
        namespace_id: &str,
        name: &str,
        _user: Option<&str>,
    ) -> anyhow::Result<()> {
        self.delete(namespace_id, name, _user).await
    }

    async fn list(
        &self,
        namespace_id: &str,
        name_filter: Option<&str>,
        search: Option<&str>,
        page_no: u64,
        page_size: u64,
        _user: Option<&str>,
    ) -> anyhow::Result<batata_common::model::Page<AgentSpecSummary>> {
        self.list(namespace_id, name_filter, search, page_no, page_size, _user)
            .await
    }

    async fn upload(
        &self,
        namespace_id: &str,
        name: &str,
        spec: &AgentSpec,
        author: &str,
        overwrite: bool,
    ) -> anyhow::Result<String> {
        self.upload(namespace_id, name, spec, author, overwrite)
            .await
    }

    async fn create_draft(
        &self,
        namespace_id: &str,
        name: &str,
        based_on_version: Option<&str>,
        target_version: Option<&str>,
        initial_content: Option<&AgentSpec>,
        author: &str,
    ) -> anyhow::Result<String> {
        self.create_draft(
            namespace_id,
            name,
            based_on_version,
            target_version,
            initial_content,
            author,
        )
        .await
    }

    async fn update_draft(
        &self,
        namespace_id: &str,
        name: &str,
        spec: &AgentSpec,
        _user: Option<&str>,
    ) -> anyhow::Result<()> {
        self.update_draft(namespace_id, name, spec, _user).await
    }

    async fn delete_draft(
        &self,
        namespace_id: &str,
        name: &str,
        _user: Option<&str>,
    ) -> anyhow::Result<()> {
        self.delete_draft(namespace_id, name, _user).await
    }

    async fn submit(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        _user: Option<&str>,
    ) -> anyhow::Result<String> {
        self.submit(namespace_id, name, version, _user).await
    }

    async fn publish(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        _user: Option<&str>,
    ) -> anyhow::Result<()> {
        self.publish(namespace_id, name, version, _user).await
    }

    async fn force_publish(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        _user: Option<&str>,
    ) -> anyhow::Result<()> {
        self.force_publish(namespace_id, name, version, _user).await
    }

    async fn redraft(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        _user: Option<&str>,
    ) -> anyhow::Result<()> {
        self.redraft(namespace_id, name, version, _user).await
    }

    async fn update_labels(
        &self,
        namespace_id: &str,
        name: &str,
        labels: HashMap<String, String>,
        _user: Option<&str>,
    ) -> anyhow::Result<()> {
        self.update_labels(namespace_id, name, labels, _user).await
    }

    async fn update_biz_tags(
        &self,
        namespace_id: &str,
        name: &str,
        biz_tags: &str,
        _user: Option<&str>,
    ) -> anyhow::Result<()> {
        self.update_biz_tags(namespace_id, name, biz_tags, _user)
            .await
    }

    async fn change_online_status(
        &self,
        namespace_id: &str,
        name: &str,
        scope: Option<&str>,
        version: Option<&str>,
        online: bool,
        _user: Option<&str>,
    ) -> anyhow::Result<()> {
        self.change_online_status(namespace_id, name, scope, version, online, _user)
            .await
    }

    async fn update_scope(
        &self,
        namespace_id: &str,
        name: &str,
        scope: &str,
        _user: Option<&str>,
    ) -> anyhow::Result<()> {
        self.update_scope(namespace_id, name, scope, _user).await
    }

    async fn query(
        &self,
        namespace_id: &str,
        name: &str,
        version: Option<&str>,
        label: Option<&str>,
        _user: Option<&str>,
    ) -> anyhow::Result<Option<AgentSpec>> {
        self.query(namespace_id, name, version, label, _user).await
    }

    async fn search(
        &self,
        namespace_id: &str,
        keyword: Option<&str>,
        page_no: u64,
        page_size: u64,
        _user: Option<&str>,
    ) -> anyhow::Result<batata_common::model::Page<AgentSpecBasicInfo>> {
        self.search(namespace_id, keyword, page_no, page_size, _user)
            .await
    }
}
