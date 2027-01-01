//! Skill operation service — persistence-backed storage via ai_resource / ai_resource_version tables
//!
//! Skills use ai_resource (type="skill") for governance metadata and
//! ai_resource_version for version-specific content with draft→reviewing→online lifecycle.

use std::collections::HashMap;
use std::sync::Arc;

use batata_common::datetime::{DateTimeExt, NaiveDateTimeExt, Utc};
use batata_persistence::PersistenceService;
use batata_persistence::model::{AiResourceInfo, AiResourceVersionInfo, Page};
use tracing::debug;

use crate::model::skill::*;
use crate::service::version_lifecycle;

/// Convert a NaiveDateTime string (from DB) to epoch millis.
/// Accepts formats like "2026-03-30 04:05:41.069118" or ISO 8601.
fn datetime_str_to_millis(s: &Option<String>) -> Option<i64> {
    s.as_deref().and_then(|dt| {
        // Try NaiveDateTime (no timezone, from Utc::now().naive_utc().to_string())
        if let Ok(ndt) = batata_common::datetime::parse_naive_str(dt) {
            return Some(ndt.and_utc().timestamp_millis());
        }
        // Try ISO 8601 with timezone
        if let Ok(dt) = batata_common::datetime::parse_rfc3339(dt) {
            return Some(dt.timestamp_millis());
        }
        // Try parsing as millis directly
        dt.parse::<i64>().ok()
    })
}

/// Resolve the version-level description (`versionDesc` upstream).
///
/// GA writes the ADMIN `commitMsg` into the version row; when the field is
/// absent batata keeps its historical behaviour of using the skill-card
/// description. See `SkillAdminController.java:201` and
/// `SkillOperationServiceImpl.java:1246,1668`.
fn version_description(commit_msg: Option<&str>, fallback: Option<String>) -> Option<String> {
    commit_msg.map(str::to_string).or(fallback)
}

/// Skill operation service backed by ai_resource/ai_resource_version tables
pub struct SkillOperationService {
    persistence: Arc<dyn PersistenceService>,
    visibility_manager: Arc<batata_visibility::VisibilityPluginManager>,
}

impl SkillOperationService {
    /// Creates a new `SkillOperationService`.
    ///
    /// Registers a default visibility service (with the optional auth plugin and
    /// auth enabled flag) if one is not already present.
    pub fn new(
        persistence: Arc<dyn PersistenceService>,
        auth_plugin: Option<Arc<dyn batata_common::AuthPlugin>>,
        auth_enabled: bool,
    ) -> Self {
        let visibility_manager = batata_visibility::VisibilityPluginManager::instance();
        // Ensure default visibility service is registered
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

    /// Validate visibility for a single resource operation.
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

    /// Build AiResourceListFilter from visibility query advice.
    async fn build_list_filter<'a>(
        &self,
        user: Option<&'a str>,
        name_filter: Option<&'a str>,
        search_accurate: bool,
        order_by_downloads: bool,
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
                    resource_type: SKILL_TYPE.to_string(),
                },
            )
            .await;

        let mut filter = batata_persistence::model::AiResourceListFilter::new()
            .with_name_filter(name_filter, search_accurate)
            .with_order_by_downloads(order_by_downloads);

        match advisor.base_predicate {
            batata_visibility::BaseVisibilityPredicate::All => {
                // No additional filtering
            }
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

    // ========================================================================
    // Internal DB helpers
    // ========================================================================

    async fn find_resource(
        &self,
        namespace_id: &str,
        name: &str,
    ) -> anyhow::Result<Option<AiResourceInfo>> {
        self.persistence
            .ai_resource_find(namespace_id, name, SKILL_TYPE)
            .await
    }

    async fn find_version(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<Option<AiResourceVersionInfo>> {
        self.persistence
            .ai_resource_version_find(namespace_id, name, SKILL_TYPE, version)
            .await
    }

    async fn list_versions_for_skill(
        &self,
        namespace_id: &str,
        name: &str,
    ) -> anyhow::Result<Vec<AiResourceVersionInfo>> {
        self.persistence
            .ai_resource_version_list(namespace_id, name, SKILL_TYPE)
            .await
    }

    fn parse_version_info(resource: &AiResourceInfo) -> SkillVersionInfo {
        resource
            .version_info
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default()
    }

    /// Upstream `SkillOperationServiceImpl` writes the created version into the
    /// SKILL.md YAML front matter on draft creation.
    fn inject_skill_md_version(md: &str, version: &str) -> String {
        if !md.starts_with("---") {
            return md.to_string();
        }
        let after = &md[3..];
        let Some(close) = after.find("\n---") else {
            return md.to_string();
        };
        let yaml = &after[..close];
        if yaml.lines().any(|line| {
            line.split_once(':')
                .is_some_and(|(k, _)| k.trim() == "version")
        }) {
            return md.to_string();
        }
        format!("---\nversion: {version}{yaml}{}", &after[close..])
    }

    /// Extract `key: value` YAML front matter from the editing SKILL.md version,
    /// mirroring upstream `SkillFrontMatterProjection` (including the 64-key cap).
    async fn front_matter_of(
        &self,
        namespace_id: &str,
        name: &str,
        version: Option<&str>,
    ) -> (Option<HashMap<String, String>>, Option<bool>) {
        let Some(version) = version else {
            return (None, None);
        };
        let Ok(Some(ver)) = self.find_version(namespace_id, name, version).await else {
            return (None, None);
        };
        let Some(storage_json) = ver.storage.as_deref() else {
            return (None, None);
        };
        let Ok(storage) = serde_json::from_str::<SkillStorage>(storage_json) else {
            return (None, None);
        };
        let Some(md) = storage
            .files
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case("SKILL.md"))
            .and_then(|f| f.content.as_deref())
        else {
            return (None, None);
        };
        let body = md.strip_prefix("---").and_then(|rest| {
            let rest = rest
                .strip_prefix("\r\n")
                .or_else(|| rest.strip_prefix('\n'))?;
            rest.split_once("\n---")
        });
        let Some((yaml, _)) = body else {
            return (None, None);
        };
        let mut front_matter = HashMap::new();
        let mut truncated = false;
        for line in yaml.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            if front_matter.len() >= 64 {
                truncated = true;
                break;
            }
            front_matter.insert(
                key.trim().to_string(),
                value
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'')
                    .to_string(),
            );
        }
        (Some(front_matter), Some(truncated))
    }

    fn resource_to_summary(resource: &AiResourceInfo) -> SkillSummary {
        let vi = Self::parse_version_info(resource);
        SkillSummary {
            namespace_id: resource.namespace_id.clone(),
            name: resource.name.clone(),
            description: resource.description.clone(),
            update_time: datetime_str_to_millis(&resource.gmt_modified),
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
            front_matter: None,
            front_matter_truncated: None,
            writable: true,
        }
    }

    fn version_to_summary(v: &AiResourceVersionInfo) -> SkillVersionSummary {
        SkillVersionSummary {
            version: v.version.clone(),
            status: v.status.clone(),
            author: v.author.clone(),
            commit_msg: v.description.clone(),
            create_time: datetime_str_to_millis(&v.gmt_create),
            update_time: datetime_str_to_millis(&v.gmt_modified),
            publish_pipeline_info: v.publish_pipeline_info.clone(),
            download_count: v.download_count,
        }
    }

    /// Maximum CAS retry attempts (matches Nacos 3-retry pattern)
    const CAS_MAX_RETRIES: u32 = 3;

    /// Update ai_resource.version_info JSON with optimistic lock (meta_version CAS).
    /// Retries up to CAS_MAX_RETRIES times on conflict, re-reading the resource each time.
    async fn update_version_info_cas(
        &self,
        namespace_id: &str,
        name: &str,
        expected_meta_version: i64,
        version_info: &SkillVersionInfo,
    ) -> anyhow::Result<bool> {
        let vi_json = serde_json::to_string(version_info)?;

        let ok = self
            .persistence
            .ai_resource_update_version_info_cas(
                namespace_id,
                name,
                SKILL_TYPE,
                expected_meta_version,
                &vi_json,
                expected_meta_version + 1,
            )
            .await?;

        if ok {
            return Ok(true);
        }

        // CAS failed — retry with fresh meta_version
        for _ in 1..Self::CAS_MAX_RETRIES {
            let resource = match self.find_resource(namespace_id, name).await? {
                Some(r) => r,
                None => return Ok(false),
            };
            let ok = self
                .persistence
                .ai_resource_update_version_info_cas(
                    namespace_id,
                    name,
                    SKILL_TYPE,
                    resource.meta_version,
                    &vi_json,
                    resource.meta_version + 1,
                )
                .await?;
            if ok {
                return Ok(true);
            }
        }

        anyhow::bail!(
            "CAS conflict updating version_info for skill '{}' after {} retries",
            name,
            Self::CAS_MAX_RETRIES
        )
    }

    // ========================================================================
    // Admin operations
    // ========================================================================

    /// Get skill detail (governance metadata + all version summaries)
    pub async fn get_skill_detail(
        &self,
        namespace_id: &str,
        name: &str,
        user: Option<&str>,
    ) -> anyhow::Result<Option<SkillMeta>> {
        let resource = match self.find_resource(namespace_id, name).await? {
            Some(r) => r,
            None => return Ok(None),
        };

        self.check_visibility(user, batata_visibility::ACTION_READ, &resource)
            .await?;

        let versions = self.list_versions_for_skill(namespace_id, name).await?;
        let vi = Self::parse_version_info(&resource);
        // Upstream `SkillOperationServiceImpl.getSkillDetail` projects front
        // matter from the editing version, falling back to the `latest` label
        // for auto-published skills that have no editing version.
        let front_version = vi
            .editing_version
            .clone()
            .or_else(|| vi.labels.get("latest").cloned());
        let (front_matter, front_matter_truncated) = self
            .front_matter_of(namespace_id, name, front_version.as_deref())
            .await;

        Ok(Some(SkillMeta {
            namespace_id: resource.namespace_id.clone(),
            name: resource.name.clone(),
            description: resource.description.clone(),
            update_time: datetime_str_to_millis(&resource.gmt_modified),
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
            front_matter,
            front_matter_truncated,
            writable: true,
            versions: versions.iter().map(Self::version_to_summary).collect(),
        }))
    }

    /// Get a specific version's full content
    pub async fn get_skill_version_detail(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<Option<Skill>> {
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

        let storage: SkillStorage = ver
            .storage
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();

        let mut resource = HashMap::new();
        let mut skill_md = None;

        for file in &storage.files {
            if file.name == "SKILL.md" {
                skill_md = file.content.clone();
            } else {
                let sr = SkillResource {
                    name: file.name.clone(),
                    resource_type: file.file_type.clone(),
                    content: file.content.clone(),
                    metadata: HashMap::new(),
                };
                resource.insert(sr.resource_identifier(), sr);
            }
        }

        // Upstream `SkillOperationServiceImpl.getSkillVersion` derives the
        // response description from the SKILL.md front matter, not the version
        // row's `desc` (which holds `commitMsg`).
        let (front_matter, _) = self
            .front_matter_of(namespace_id, name, Some(version))
            .await;
        let description = front_matter
            .as_ref()
            .and_then(|fm| fm.get("description").cloned())
            .or_else(|| ver.description.clone());

        Ok(Some(Skill {
            namespace_id: namespace_id.to_string(),
            name: name.to_string(),
            description,
            skill_md,
            resource,
        }))
    }

    /// Download skill version (same as detail but increments download count)
    pub async fn download_skill_version(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<Option<Skill>> {
        let skill = self
            .get_skill_version_detail(namespace_id, name, version, user)
            .await?;

        if skill.is_some() {
            self.record_download(namespace_id, name, version).await;
        }

        Ok(skill)
    }

    /// Mirror upstream `SkillDownloadEvent`: admin ZIP downloads and client
    /// runtime GETs both increment the version and resource download counters.
    async fn record_download(&self, namespace_id: &str, name: &str, version: &str) {
        let _ = self
            .persistence
            .ai_resource_version_increment_download_count(
                namespace_id,
                name,
                SKILL_TYPE,
                version,
                1,
            )
            .await;
        let _ = self
            .persistence
            .ai_resource_increment_download_count(namespace_id, name, SKILL_TYPE, 1)
            .await;
    }

    /// Delete a skill and all its versions.
    /// Order: meta resource first (cuts off discovery), then versions (cleanup).
    pub async fn delete_skill(
        &self,
        namespace_id: &str,
        name: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()> {
        // Visibility check
        if let Some(resource) = self.find_resource(namespace_id, name).await? {
            self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
                .await?;
        }

        // 1. Delete the resource meta (immediately removes from list/query results)
        self.persistence
            .ai_resource_delete(namespace_id, name, SKILL_TYPE)
            .await?;

        // 2. Delete all version records
        self.persistence
            .ai_resource_version_delete_all(namespace_id, name, SKILL_TYPE)
            .await?;

        debug!("Deleted skill '{}' in namespace '{}'", name, namespace_id);
        Ok(())
    }

    /// List skills with pagination and optional search
    pub async fn list_skills(
        &self,
        namespace_id: &str,
        skill_name: Option<&str>,
        search: Option<&str>,
        order_by: Option<&str>,
        page_no: u64,
        page_size: u64,
        user: Option<&str>,
    ) -> anyhow::Result<Page<SkillSummary>> {
        let search_accurate = search == Some("accurate");
        let order_by_downloads = order_by == Some("download_count");

        let name_filter = skill_name.filter(|n| !n.is_empty());
        let filter = self
            .build_list_filter(user, name_filter, search_accurate, order_by_downloads)
            .await;

        let page = self
            .persistence
            .ai_resource_list(namespace_id, SKILL_TYPE, &filter, page_no, page_size)
            .await?;

        let mut items: Vec<SkillSummary> = Vec::with_capacity(page.page_items.len());
        for resource in &page.page_items {
            let mut summary = Self::resource_to_summary(resource);
            let vi = Self::parse_version_info(resource);
            let front_version = vi
                .editing_version
                .or_else(|| vi.labels.get("latest").cloned());
            let (front_matter, front_matter_truncated) = self
                .front_matter_of(namespace_id, &summary.name, front_version.as_deref())
                .await;
            summary.front_matter = front_matter;
            summary.front_matter_truncated = front_matter_truncated;
            items.push(summary);
        }

        Ok(Page::new(page.total_count, page_no, page_size, items))
    }

    /// Upload a skill from parsed content (creates resource + draft version)
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_skill(
        &self,
        namespace_id: &str,
        name: &str,
        skill: &Skill,
        author: &str,
        overwrite: bool,
        target_version: Option<&str>,
        upload_action: Option<&str>,
        auto_publish_if_new: bool,
        commit_msg: Option<&str>,
    ) -> anyhow::Result<String> {
        // GA `doUploadSingleSkill` action constants.
        const ACTION_CREATE_DRAFT: &str = "CREATE_DRAFT";
        const ACTION_OVERWRITE_DRAFT: &str = "OVERWRITE_DRAFT";
        const ACTION_DELETE_DRAFT_AND_CREATE: &str = "DELETE_DRAFT_AND_CREATE";

        let existing = self.find_resource(namespace_id, name).await?;
        let meta_is_none = existing.is_none();

        // Resolve the upload-action semantics (mirrors GA `doUploadSingleSkill`).
        let action = upload_action.unwrap_or("").trim();
        let (require_editing_draft, do_overwrite) = match action {
            "" => (false, overwrite),
            ACTION_CREATE_DRAFT => (false, false),
            ACTION_OVERWRITE_DRAFT | ACTION_DELETE_DRAFT_AND_CREATE => (true, true),
            other => anyhow::bail!("Unsupported uploadAction: {}", other),
        };

        // Explicit overwrite actions require an existing skill with an editing draft.
        if require_editing_draft && meta_is_none {
            anyhow::bail!("No editing draft to overwrite: {}", name);
        }

        // Resolve the draft version: an explicit `target_version` overrides auto-bump.
        let version = match target_version {
            Some(tv) => tv.to_string(),
            None => {
                self.resolve_upload_version(namespace_id, name, skill)
                    .await?
            }
        };

        if let Some(ref res) = existing {
            let vi = Self::parse_version_info(res);
            if require_editing_draft && vi.editing_version.is_none() {
                anyhow::bail!("No editing draft to overwrite: {}", name);
            }
            if !do_overwrite && (vi.editing_version.is_some() || vi.reviewing_version.is_some()) {
                anyhow::bail!(
                    "Skill '{}' has an editing or reviewing version, set overwrite=true or use uploadAction",
                    name
                );
            }
        }

        // Build storage, injecting the resolved version into SKILL.md front
        // matter like upstream `VersionedSkillDraftLifecycleHandler`.
        let mut storage = self.skill_to_storage(skill);
        for file in &mut storage.files {
            if file.name.eq_ignore_ascii_case("SKILL.md")
                && let Some(md) = file.content.as_mut()
            {
                *md = Self::inject_skill_md_version(md, &version);
            }
        }
        let storage_json = serde_json::to_string(&storage)?;

        // Upstream `SkillOperationServiceImpl.DEFAULT_AUTHOR` is "-" for an
        // anonymous upload; the resource `owner` stays empty.
        let version_author = if author.is_empty() { "-" } else { author };
        let now = Utc::now().naive_utc().to_string();

        if let Some(res) = existing {
            let mut vi = Self::parse_version_info(&res);
            vi.editing_version = Some(version.clone());
            self.update_version_info_cas(namespace_id, name, res.meta_version, &vi)
                .await?;
        } else {
            // Create resource
            let vi = SkillVersionInfo {
                editing_version: Some(version.clone()),
                ..Default::default()
            };
            let vi_json = serde_json::to_string(&vi)?;

            let info = AiResourceInfo {
                id: 0,
                name: name.to_string(),
                resource_type: SKILL_TYPE.to_string(),
                description: skill.description.clone(),
                status: Some(RESOURCE_STATUS_ENABLE.to_string()),
                namespace_id: namespace_id.to_string(),
                biz_tags: None,
                ext: None,
                from: SKILL_DEFAULT_FROM.to_string(),
                version_info: Some(vi_json),
                meta_version: 1,
                scope: SCOPE_PRIVATE.to_string(),
                owner: author.to_string(),
                download_count: 0,
                gmt_create: Some(now.clone()),
                gmt_modified: Some(now.clone()),
            };
            self.persistence.ai_resource_insert(&info).await?;
        }

        // Delete existing draft if overwriting
        if do_overwrite {
            self.persistence
                .ai_resource_version_delete_by_status(
                    namespace_id,
                    name,
                    SKILL_TYPE,
                    VERSION_STATUS_DRAFT,
                )
                .await?;
        }

        // Create draft version
        let ver_info = AiResourceVersionInfo {
            id: 0,
            resource_type: SKILL_TYPE.to_string(),
            author: Some(version_author.to_string()),
            name: name.to_string(),
            description: version_description(commit_msg, skill.description.clone()),
            status: VERSION_STATUS_DRAFT.to_string(),
            version: version.clone(),
            namespace_id: namespace_id.to_string(),
            storage: Some(storage_json),
            publish_pipeline_info: None,
            download_count: 0,
            gmt_create: Some(now.clone()),
            gmt_modified: Some(now),
        };
        self.persistence
            .ai_resource_version_insert(&ver_info)
            .await?;

        // GA `autoPublishIfNew`: force-publish only the first upload of a brand-new skill.
        if auto_publish_if_new && meta_is_none {
            self.force_publish(namespace_id, name, &version, Some(author))
                .await?;
        }

        debug!(
            "Uploaded skill '{}' version '{}' in namespace '{}'",
            name, version, namespace_id
        );
        Ok(name.to_string())
    }

    /// Check what uploading a skill ZIP would do, without persisting anything.
    ///
    /// Mirrors upstream `precheckUploadSkillFromZip`. A ZIP may hold several
    /// skills — one-level subdirectories, each with its own SKILL.md — and every
    /// archive entry gets its own verdict.
    pub async fn precheck_upload_from_zip(
        &self,
        namespace_id: &str,
        zip_bytes: &[u8],
        user: Option<&str>,
    ) -> anyhow::Result<Vec<SkillUploadPrecheckResult>> {
        let entries = crate::service::skill_zip::parse_skills_from_zip(zip_bytes, namespace_id)?;
        let mut out = Vec::with_capacity(entries.len());

        for entry in entries {
            let mut result = SkillUploadPrecheckResult {
                namespace_id: namespace_id.to_string(),
                entry_path: entry.entry_path.clone(),
                ..Default::default()
            };

            let skill = match entry.skill {
                Some(skill) => skill,
                None => {
                    result.reason = entry.error.clone();
                    result.precheck_code = Some(
                        if entry.not_a_skill {
                            precheck_code::NOT_A_SKILL
                        } else {
                            precheck_code::INVALID_SKILL
                        }
                        .to_string(),
                    );
                    out.push(result);
                    continue;
                }
            };

            if skill.name.trim().is_empty() {
                result.reason = Some("SKILL.md missing required 'name' field".to_string());
                result.precheck_code = Some(precheck_code::INVALID_SKILL.to_string());
                out.push(result);
                continue;
            }
            result.skill_name = skill.name.clone();

            let parsed_version = crate::service::skill_zip::extract_version_from_skill_md(&skill);
            result.parsed_version = parsed_version.clone();

            let Some(resource) = self.find_resource(namespace_id, &skill.name).await? else {
                result.target_version =
                    Some(parsed_version.unwrap_or_else(|| SKILL_DEFAULT_VERSION.to_string()));
                result.precheck_code = Some(precheck_code::READY.to_string());
                out.push(result);
                continue;
            };

            // A precheck must not describe a skill the caller cannot read.
            if let Err(e) = self
                .check_visibility(user, batata_visibility::ACTION_READ, &resource)
                .await
            {
                result.reason = Some(e.to_string());
                result.precheck_code = Some(precheck_code::NO_PERMISSION.to_string());
                out.push(result);
                continue;
            }

            result.exists = true;
            result.owner = Some(resource.owner.clone());

            let version_info = Self::parse_version_info(&resource);
            result.editing_version = version_info.editing_version.clone();
            result.reviewing_version = version_info.reviewing_version.clone();

            let rows = self
                .persistence
                .ai_resource_version_list(namespace_id, &skill.name, SKILL_TYPE)
                .await?;
            let max_published = rows
                .iter()
                .filter(|r| r.status == VERSION_STATUS_ONLINE)
                .map(|r| r.version.clone())
                .max_by(|a, b| compare_versions(a, b));
            result.max_published_version = max_published.clone();

            // A manifest version that is not ahead of what is already published
            // cannot be created as-is, so the upload would have to bump it.
            let (target, adjusted) = match (parsed_version, max_published) {
                (Some(parsed), Some(published))
                    if compare_versions(&parsed, &published) != std::cmp::Ordering::Greater =>
                {
                    (next_patch_version(&published), true)
                }
                (Some(parsed), _) => (parsed, false),
                (None, Some(published)) => (next_patch_version(&published), true),
                (None, None) => (SKILL_DEFAULT_VERSION.to_string(), false),
            };
            result.target_version = Some(target);

            result.precheck_code = Some(
                if version_info.editing_version.is_some() {
                    precheck_code::DRAFT_EXISTS
                } else if version_info.reviewing_version.is_some() {
                    precheck_code::REVIEWING_EXISTS
                } else if adjusted {
                    precheck_code::VERSION_ADJUSTED
                } else {
                    precheck_code::READY
                }
                .to_string(),
            );
            out.push(result);
        }

        Ok(out)
    }

    /// Upload every skill in a ZIP, continuing past individual failures.
    ///
    /// Mirrors upstream `batchUploadSkillsFromZip`, which uses a best-effort
    /// strategy: one broken skill does not discard the rest of the archive.
    pub async fn batch_upload_from_zip(
        &self,
        namespace_id: &str,
        zip_bytes: &[u8],
        overwrite: bool,
        user: Option<&str>,
    ) -> anyhow::Result<BatchUploadResult> {
        let entries = crate::service::skill_zip::parse_skills_from_zip(zip_bytes, namespace_id)?;
        let mut result = BatchUploadResult::default();
        let author = user.unwrap_or_default();

        for entry in entries {
            // Upstream `batchUploadSkillsFromZip` reports parse failures using
            // `ParseFailure.folder` rather than the directory entry path.
            let label = if entry.skill.is_none() {
                entry.folder.clone()
            } else {
                entry.entry_path.clone()
            };
            let skill = match entry.skill {
                Some(skill) => skill,
                None => {
                    let reason = entry.error.unwrap_or_else(|| "not a skill".to_string());
                    let code = if entry.not_a_skill {
                        precheck_code::NOT_A_SKILL
                    } else {
                        precheck_code::INVALID_SKILL
                    };
                    result.add_failure_with_code(&label, code, &reason);
                    continue;
                }
            };

            match self
                .upload_skill(
                    namespace_id,
                    &skill.name,
                    &skill,
                    author,
                    overwrite,
                    None,
                    None,
                    false,
                    None,
                )
                .await
            {
                Ok(_) => result.add_success(&skill.name),
                Err(e) => result.add_failure(&skill.name, &e.to_string()),
            }
        }

        Ok(result)
    }

    /// Create a draft version
    #[allow(clippy::too_many_arguments)]
    pub async fn create_draft(
        &self,
        namespace_id: &str,
        name: &str,
        based_on_version: Option<&str>,
        target_version: Option<&str>,
        initial_content: Option<&Skill>,
        author: &str,
        commit_msg: Option<&str>,
    ) -> anyhow::Result<String> {
        let existing = self.find_resource(namespace_id, name).await?;

        // Determine version
        let version = if let Some(tv) = target_version {
            tv.to_string()
        } else if let Some(bv) = based_on_version {
            next_patch_version(bv)
        } else {
            SKILL_DEFAULT_VERSION.to_string()
        };

        // Check version doesn't exist
        if self
            .find_version(namespace_id, name, &version)
            .await?
            .is_some()
        {
            anyhow::bail!("Version '{}' already exists for skill '{}'", version, name);
        }

        let now = Utc::now().naive_utc().to_string();

        // Build storage from initial content or fork from base version
        let storage_json = if let Some(bv) = based_on_version {
            // Fork: copy storage from base version
            let base = self
                .find_version(namespace_id, name, bv)
                .await?
                .ok_or_else(|| anyhow::anyhow!("Base version '{}' not found", bv))?;
            base.storage.unwrap_or_default()
        } else if let Some(skill) = initial_content {
            let mut storage = self.skill_to_storage(skill);
            for file in &mut storage.files {
                if file.name.eq_ignore_ascii_case("SKILL.md")
                    && let Some(md) = file.content.as_mut()
                {
                    *md = Self::inject_skill_md_version(md, &version);
                }
            }
            serde_json::to_string(&storage)?
        } else {
            anyhow::bail!("Either basedOnVersion or skillCard is required");
        };

        if let Some(res) = existing {
            let mut vi = Self::parse_version_info(&res);
            // Nacos rejects if editing or reviewing version exists (prevents concurrent drafts)
            if vi.editing_version.is_some() || vi.reviewing_version.is_some() {
                anyhow::bail!(
                    "Skill '{}' already has a working version (editing: {:?}, reviewing: {:?})",
                    name,
                    vi.editing_version,
                    vi.reviewing_version
                );
            }
            vi.editing_version = Some(version.clone());
            self.update_version_info_cas(namespace_id, name, res.meta_version, &vi)
                .await?;
        } else {
            // Create resource
            let vi = SkillVersionInfo {
                editing_version: Some(version.clone()),
                ..Default::default()
            };
            let vi_json = serde_json::to_string(&vi)?;

            let info = AiResourceInfo {
                id: 0,
                name: name.to_string(),
                resource_type: SKILL_TYPE.to_string(),
                description: initial_content.and_then(|s| s.description.clone()),
                status: Some(RESOURCE_STATUS_ENABLE.to_string()),
                namespace_id: namespace_id.to_string(),
                biz_tags: None,
                ext: None,
                from: SKILL_DEFAULT_FROM.to_string(),
                version_info: Some(vi_json),
                meta_version: 1,
                scope: SCOPE_PRIVATE.to_string(),
                owner: author.to_string(),
                download_count: 0,
                gmt_create: Some(now.clone()),
                gmt_modified: Some(now.clone()),
            };
            self.persistence.ai_resource_insert(&info).await?;
        }

        // Upstream `SkillOperationServiceImpl.DEFAULT_AUTHOR` is "-" for a
        // brand-new draft; the resource `owner` stays empty for an anonymous
        // caller and the version `desc` mirrors `commitMsg` only.
        let version_author = if author.is_empty() { "-" } else { author };
        let ver_info = AiResourceVersionInfo {
            id: 0,
            resource_type: SKILL_TYPE.to_string(),
            author: Some(version_author.to_string()),
            name: name.to_string(),
            description: Some(commit_msg.unwrap_or_default().to_string()),
            status: VERSION_STATUS_DRAFT.to_string(),
            version: version.clone(),
            namespace_id: namespace_id.to_string(),
            storage: Some(storage_json),
            publish_pipeline_info: None,
            download_count: 0,
            gmt_create: Some(now.clone()),
            gmt_modified: Some(now),
        };
        self.persistence
            .ai_resource_version_insert(&ver_info)
            .await?;

        debug!(
            "Created draft '{}' version '{}' in namespace '{}'",
            name, version, namespace_id
        );
        Ok(version)
    }

    /// Update a draft version
    pub async fn update_draft(
        &self,
        namespace_id: &str,
        name: &str,
        skill: &Skill,
        user: Option<&str>,
        commit_msg: Option<&str>,
    ) -> anyhow::Result<()> {
        let resource = self
            .find_resource(namespace_id, name)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Skill '{}' not found", name))?;
        self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
            .await?;

        let vi = Self::parse_version_info(&resource);
        let draft_version = vi
            .editing_version
            .ok_or_else(|| anyhow::anyhow!("Skill '{}' has no editing version", name))?;

        let storage = self.skill_to_storage(skill);
        let storage_json = serde_json::to_string(&storage)?;

        self.persistence
            .ai_resource_version_update_storage(
                namespace_id,
                name,
                SKILL_TYPE,
                &draft_version,
                &storage_json,
                commit_msg.or(skill.description.as_deref()),
            )
            .await?;

        debug!(
            "Updated draft '{}' version '{}' in namespace '{}'",
            name, draft_version, namespace_id
        );
        Ok(())
    }

    /// Delete a draft version
    pub async fn delete_draft(
        &self,
        namespace_id: &str,
        name: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()> {
        let resource = self
            .find_resource(namespace_id, name)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Skill '{}' not found", name))?;
        self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
            .await?;

        let vi = Self::parse_version_info(&resource);
        let draft_version = vi
            .editing_version
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Skill '{}' has no editing version", name))?;

        // Delete the draft version record
        self.persistence
            .ai_resource_version_delete(namespace_id, name, SKILL_TYPE, &draft_version)
            .await?;

        // Clear editing_version
        let mut new_vi = vi;
        new_vi.editing_version = None;
        self.update_version_info_cas(namespace_id, name, resource.meta_version, &new_vi)
            .await?;

        debug!(
            "Deleted draft '{}' version '{}' in namespace '{}'",
            name, draft_version, namespace_id
        );
        Ok(())
    }

    /// Submit a version for review (draft → reviewing)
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
            .ok_or_else(|| anyhow::anyhow!("Skill '{}' not found", name))?;
        self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
            .await?;

        // Verify version exists and is draft
        let ver = self
            .find_version(namespace_id, name, version)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Version '{}' not found", version))?;

        if ver.status != VERSION_STATUS_DRAFT {
            anyhow::bail!("Version '{}' is not in draft status", version);
        }

        // Update version status to reviewing
        self.persistence
            .ai_resource_version_update_status(
                namespace_id,
                name,
                SKILL_TYPE,
                version,
                VERSION_STATUS_REVIEWING,
            )
            .await?;

        // Update version_info
        let mut vi = Self::parse_version_info(&resource);
        vi.editing_version = None;
        vi.reviewing_version = Some(version.to_string());
        self.update_version_info_cas(namespace_id, name, resource.meta_version, &vi)
            .await?;

        debug!(
            "Submitted skill '{}' version '{}' for review in namespace '{}'",
            name, version, namespace_id
        );
        Ok(version.to_string())
    }

    /// Publish a version (reviewing → online)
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
            .ok_or_else(|| anyhow::anyhow!("Skill '{}' not found", name))?;
        self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
            .await?;

        let ver = self
            .find_version(namespace_id, name, version)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Version '{}' not found", version))?;

        // Nacos allows publishing reviewing or already-online versions (idempotent)
        if ver.status != VERSION_STATUS_REVIEWING && ver.status != VERSION_STATUS_ONLINE {
            anyhow::bail!(
                "Version '{}' must be in reviewing or online status to publish (current: '{}')",
                version,
                ver.status
            );
        }

        // Update version status to online
        self.persistence
            .ai_resource_version_update_status(
                namespace_id,
                name,
                SKILL_TYPE,
                version,
                VERSION_STATUS_ONLINE,
            )
            .await?;

        // Update version_info
        let mut vi = Self::parse_version_info(&resource);
        vi.reviewing_version = None;
        vi.online_cnt += 1;
        // The latest label is managed by the server, not requested by the
        // client (upstream deprecated the client-side flag in 3.3.0).
        vi.labels.insert("latest".to_string(), version.to_string());
        self.update_version_info_cas(namespace_id, name, resource.meta_version, &vi)
            .await?;

        debug!(
            "Published skill '{}' version '{}' in namespace '{}'",
            name, version, namespace_id
        );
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
            .ok_or_else(|| anyhow::anyhow!("Skill '{}' not found", name))?;
        self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
            .await?;

        version_lifecycle::force_publish(
            self.persistence.as_ref(),
            namespace_id,
            name,
            SKILL_TYPE,
            version,
        )
        .await?;

        debug!(
            "Force published skill '{}' version '{}' in namespace '{}'",
            name, version, namespace_id
        );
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
            .ok_or_else(|| anyhow::anyhow!("Skill '{}' not found", name))?;
        self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
            .await?;

        version_lifecycle::redraft(
            self.persistence.as_ref(),
            namespace_id,
            name,
            SKILL_TYPE,
            version,
        )
        .await?;

        debug!(
            "Redrafted skill '{}' version '{}' in namespace '{}'",
            name, version, namespace_id
        );
        Ok(())
    }

    /// Update label→version mappings.
    /// Validates that labels only point to online versions (not draft/reviewing).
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
            .ok_or_else(|| anyhow::anyhow!("Skill '{}' not found", name))?;
        self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
            .await?;

        // Validate all label targets point to online versions
        for (label, version) in &labels {
            if let Some(ver) = self.find_version(namespace_id, name, version).await? {
                if ver.status != VERSION_STATUS_ONLINE {
                    anyhow::bail!(
                        "Label '{}' cannot point to version '{}' with status '{}' (must be online)",
                        label,
                        version,
                        ver.status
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

        debug!(
            "Updated labels for skill '{}' in namespace '{}'",
            name, namespace_id
        );
        Ok(())
    }

    /// Update business tags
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
            .ai_resource_update_biz_tags(namespace_id, name, SKILL_TYPE, biz_tags)
            .await?;

        debug!(
            "Updated biz_tags for skill '{}' in namespace '{}'",
            name, namespace_id
        );
        Ok(())
    }

    /// Change online status (online/offline) for a skill or a specific version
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
            .ok_or_else(|| anyhow::anyhow!("Skill '{}' not found", name))?;
        self.check_visibility(user, batata_visibility::ACTION_WRITE, &resource)
            .await?;

        if scope == Some("skill") {
            // Skill-level: enable/disable the whole skill
            let new_status = if online {
                RESOURCE_STATUS_ENABLE
            } else {
                RESOURCE_STATUS_DISABLE
            };
            self.persistence
                .ai_resource_update_status(namespace_id, name, SKILL_TYPE, new_status)
                .await?;
        } else {
            // Version-level online/offline
            let version = version.ok_or_else(|| anyhow::anyhow!("version is required"))?;
            let new_status = if online {
                VERSION_STATUS_ONLINE
            } else {
                VERSION_STATUS_OFFLINE
            };

            self.persistence
                .ai_resource_version_update_status(
                    namespace_id,
                    name,
                    SKILL_TYPE,
                    version,
                    new_status,
                )
                .await?;

            // Recalculate online_cnt
            let online_count = self
                .persistence
                .ai_resource_version_count_by_status(
                    namespace_id,
                    name,
                    SKILL_TYPE,
                    VERSION_STATUS_ONLINE,
                )
                .await? as i64;

            let mut vi = Self::parse_version_info(&resource);
            vi.online_cnt = online_count;
            self.update_version_info_cas(namespace_id, name, resource.meta_version, &vi)
                .await?;
        }

        debug!(
            "Changed online status for skill '{}' in namespace '{}'",
            name, namespace_id
        );
        Ok(())
    }

    /// Update visibility scope (PUBLIC/PRIVATE)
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
            .ai_resource_update_scope(namespace_id, name, SKILL_TYPE, scope)
            .await?;

        debug!(
            "Updated scope for skill '{}' to '{}' in namespace '{}'",
            name, scope, namespace_id
        );
        Ok(())
    }

    // ========================================================================
    // Client operations
    // ========================================================================

    /// Query skill by label/version/latest (client runtime)
    pub async fn query_skill(
        &self,
        namespace_id: &str,
        name: &str,
        version: Option<&str>,
        label: Option<&str>,
        user: Option<&str>,
    ) -> anyhow::Result<Option<Skill>> {
        self.query_skill_inner(namespace_id, name, version, label, user, true)
            .await
    }

    /// Discovery file-serving variant: reads the same online package without
    /// publishing upstream's `SkillDownloadEvent`.
    pub async fn query_skill_for_discovery(
        &self,
        namespace_id: &str,
        name: &str,
        version: Option<&str>,
        label: Option<&str>,
        user: Option<&str>,
    ) -> anyhow::Result<Option<Skill>> {
        self.query_skill_inner(namespace_id, name, version, label, user, false)
            .await
    }

    async fn query_skill_inner(
        &self,
        namespace_id: &str,
        name: &str,
        version: Option<&str>,
        label: Option<&str>,
        user: Option<&str>,
        count_download: bool,
    ) -> anyhow::Result<Option<Skill>> {
        let resource = match self.find_resource(namespace_id, name).await? {
            Some(r) => r,
            None => return Ok(None),
        };

        self.check_visibility(user, batata_visibility::ACTION_READ, &resource)
            .await?;

        // Check skill is enabled
        if resource.status.as_deref() != Some(RESOURCE_STATUS_ENABLE) {
            return Ok(None);
        }

        let vi = Self::parse_version_info(&resource);

        // Resolve version: label > explicit version > latest label
        let resolved_version = if let Some(lbl) = label {
            vi.labels.get(lbl).cloned()
        } else if let Some(v) = version {
            Some(v.to_string())
        } else {
            vi.labels.get("latest").cloned()
        };

        let resolved_version = match resolved_version {
            Some(v) => v,
            None => return Ok(None),
        };

        // Get version detail, only if online
        let ver = match self
            .find_version(namespace_id, name, &resolved_version)
            .await?
        {
            Some(v) if v.status == VERSION_STATUS_ONLINE => v,
            _ => return Ok(None),
        };

        let storage: SkillStorage = ver
            .storage
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();

        let mut resource_map = HashMap::new();
        let mut skill_md = None;
        for file in &storage.files {
            if file.name == "SKILL.md" {
                skill_md = file.content.clone();
            } else {
                let sr = SkillResource {
                    name: file.name.clone(),
                    resource_type: file.file_type.clone(),
                    content: file.content.clone(),
                    metadata: HashMap::new(),
                };
                resource_map.insert(sr.resource_identifier(), sr);
            }
        }

        if count_download {
            self.record_download(namespace_id, name, &resolved_version)
                .await;
        }

        // Upstream `loadSkillFromStorage` derives `Skill.description` from the
        // SKILL.md front matter, not the version row's `commitMsg`/`desc`.
        let (front_matter, _) = self
            .front_matter_of(namespace_id, name, Some(&resolved_version))
            .await;
        let description = front_matter
            .as_ref()
            .and_then(|fm| fm.get("description").cloned())
            .or(ver.description);

        Ok(Some(Skill {
            namespace_id: namespace_id.to_string(),
            name: name.to_string(),
            description,
            skill_md,
            resource: resource_map,
        }))
    }

    /// Bootstrap a skill from ZIP bytes — bypasses draft/pipeline flow.
    /// Creates resource + online version directly. Used for server-side initialization.
    /// Skips if skill already exists.
    pub async fn bootstrap_skill_from_zip(
        &self,
        namespace_id: &str,
        zip_bytes: &[u8],
        from: &str,
    ) -> anyhow::Result<()> {
        let skill = crate::service::skill_zip::parse_skill_from_zip(zip_bytes, namespace_id)?;
        let name = &skill.name;

        // Skip if already exists
        if self.find_resource(namespace_id, name).await?.is_some() {
            debug!(
                "Skill '{}' already exists in namespace '{}', skipping bootstrap",
                name, namespace_id
            );
            return Ok(());
        }

        let version = crate::service::skill_zip::extract_version_from_skill_md(&skill)
            .unwrap_or_else(|| SKILL_DEFAULT_VERSION.to_string());

        let storage = self.skill_to_storage(&skill);
        let storage_json = serde_json::to_string(&storage)?;
        let now = Utc::now().naive_utc().to_string();

        // Create resource with online status and labels
        let mut labels = HashMap::new();
        labels.insert("latest".to_string(), version.clone());
        let vi = SkillVersionInfo {
            online_cnt: 1,
            labels,
            ..Default::default()
        };
        let vi_json = serde_json::to_string(&vi)?;

        let info = AiResourceInfo {
            id: 0,
            name: name.to_string(),
            resource_type: SKILL_TYPE.to_string(),
            description: skill.description.clone(),
            status: Some(RESOURCE_STATUS_ENABLE.to_string()),
            namespace_id: namespace_id.to_string(),
            biz_tags: None,
            ext: None,
            from: from.to_string(),
            version_info: Some(vi_json),
            meta_version: 1,
            scope: SCOPE_PUBLIC.to_string(),
            owner: "-".to_string(),
            download_count: 0,
            gmt_create: Some(now.clone()),
            gmt_modified: Some(now.clone()),
        };
        self.persistence.ai_resource_insert(&info).await?;

        // Create online version directly (skip draft/reviewing)
        let ver_info = AiResourceVersionInfo {
            id: 0,
            resource_type: SKILL_TYPE.to_string(),
            author: Some("-".to_string()),
            name: name.to_string(),
            description: skill.description.clone(),
            status: VERSION_STATUS_ONLINE.to_string(),
            version: version.clone(),
            namespace_id: namespace_id.to_string(),
            storage: Some(storage_json),
            publish_pipeline_info: None,
            download_count: 0,
            gmt_create: Some(now.clone()),
            gmt_modified: Some(now),
        };
        self.persistence
            .ai_resource_version_insert(&ver_info)
            .await?;

        debug!(
            "Bootstrapped skill '{}' version '{}' in namespace '{}'",
            name, version, namespace_id
        );
        Ok(())
    }

    /// Search skills for client discovery (only enabled skills with online versions)
    pub async fn search_skills(
        &self,
        namespace_id: &str,
        keyword: Option<&str>,
        page_no: u64,
        page_size: u64,
        user: Option<&str>,
    ) -> anyhow::Result<Page<SkillBasicInfo>> {
        // Fetch all enabled resources to filter by online_cnt > 0
        let all_resources = self
            .persistence
            .ai_resource_find_all(namespace_id, SKILL_TYPE)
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
                    resource_type: SKILL_TYPE.to_string(),
                },
            )
            .await;

        // Filter for enabled skills with keyword match, visibility, and at least one online version
        let filtered: Vec<SkillBasicInfo> = all_resources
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
            .filter(|r| {
                let vi = Self::parse_version_info(r);
                vi.online_cnt > 0
            })
            .map(|r| SkillBasicInfo {
                namespace_id: r.namespace_id.clone(),
                name: r.name.clone(),
                description: r.description.clone(),
                update_time: datetime_str_to_millis(&r.gmt_modified),
            })
            .collect();

        let total = filtered.len() as u64;
        let start = ((page_no.saturating_sub(1)) * page_size) as usize;
        let page_items: Vec<SkillBasicInfo> = filtered
            .into_iter()
            .skip(start)
            .take(page_size as usize)
            .collect();

        Ok(Page::new(total, page_no, page_size, page_items))
    }

    // ========================================================================
    // Internal helpers
    // ========================================================================

    fn skill_to_storage(&self, skill: &Skill) -> SkillStorage {
        let mut files = Vec::new();

        if let Some(ref md) = skill.skill_md {
            files.push(SkillStorageFile {
                name: "SKILL.md".to_string(),
                file_type: "markdown".to_string(),
                content: Some(md.clone()),
            });
        }

        for res in skill.resource.values() {
            files.push(SkillStorageFile {
                name: res.name.clone(),
                file_type: res.resource_type.clone(),
                content: res.content.clone(),
            });
        }

        SkillStorage {
            files,
            storage_key: None,
        }
    }

    /// Resolve the upload version, mirroring upstream
    /// `SkillOperationServiceImpl.resolveUploadVersionCandidates` +
    /// `resolveFinalUploadVersion`: front-matter `version` / `metadata.version`
    /// or `_meta.json` version wins for a brand-new skill; conflicts with an
    /// existing version bump the highest published patch.
    async fn resolve_upload_version(
        &self,
        namespace_id: &str,
        name: &str,
        skill: &Skill,
    ) -> anyhow::Result<String> {
        let candidate = crate::service::skill_zip::extract_version_from_skill_md(skill)
            .or_else(|| crate::service::skill_zip::extract_version_from_skill_meta_json(skill))
            .unwrap_or_else(|| SKILL_DEFAULT_VERSION.to_string());

        let versions = self.list_versions_for_skill(namespace_id, name).await?;
        if versions.is_empty() {
            return Ok(candidate);
        }

        let exists = versions.iter().any(|v| v.version == candidate);
        let max_existing = versions
            .iter()
            .map(|v| v.version.clone())
            .max_by(|a, b| compare_versions(a, b))
            .unwrap_or_else(|| SKILL_DEFAULT_VERSION.to_string());

        if !exists && compare_versions(&candidate, &max_existing) == std::cmp::Ordering::Greater {
            return Ok(candidate);
        }
        Ok(next_patch_version(&max_existing))
    }
}

#[async_trait::async_trait]
impl super::traits::SkillService for SkillOperationService {
    async fn get_skill_detail(
        &self,
        namespace_id: &str,
        name: &str,
        _user: Option<&str>,
    ) -> anyhow::Result<Option<SkillMeta>> {
        self.get_skill_detail(namespace_id, name, _user).await
    }

    async fn get_skill_version_detail(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        _user: Option<&str>,
    ) -> anyhow::Result<Option<Skill>> {
        self.get_skill_version_detail(namespace_id, name, version, _user)
            .await
    }

    async fn download_skill_version(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        _user: Option<&str>,
    ) -> anyhow::Result<Option<Skill>> {
        self.download_skill_version(namespace_id, name, version, _user)
            .await
    }

    async fn delete_skill(
        &self,
        namespace_id: &str,
        name: &str,
        _user: Option<&str>,
    ) -> anyhow::Result<()> {
        self.delete_skill(namespace_id, name, _user).await
    }

    async fn list_skills(
        &self,
        namespace_id: &str,
        skill_name: Option<&str>,
        search: Option<&str>,
        order_by: Option<&str>,
        page_no: u64,
        page_size: u64,
        _user: Option<&str>,
    ) -> anyhow::Result<batata_common::model::Page<SkillSummary>> {
        let p = self
            .list_skills(
                namespace_id,
                skill_name,
                search,
                order_by,
                page_no,
                page_size,
                _user,
            )
            .await?;
        Ok(batata_common::model::Page {
            total_count: p.total_count,
            page_number: p.page_number,
            pages_available: p.pages_available,
            page_items: p.page_items,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn upload_skill(
        &self,
        namespace_id: &str,
        name: &str,
        skill: &Skill,
        author: &str,
        overwrite: bool,
        target_version: Option<&str>,
        upload_action: Option<&str>,
        auto_publish_if_new: bool,
        commit_msg: Option<&str>,
    ) -> anyhow::Result<String> {
        self.upload_skill(
            namespace_id,
            name,
            skill,
            author,
            overwrite,
            target_version,
            upload_action,
            auto_publish_if_new,
            commit_msg,
        )
        .await
    }

    async fn precheck_upload_from_zip(
        &self,
        namespace_id: &str,
        zip_bytes: &[u8],
        _user: Option<&str>,
    ) -> anyhow::Result<Vec<SkillUploadPrecheckResult>> {
        self.precheck_upload_from_zip(namespace_id, zip_bytes, _user)
            .await
    }

    async fn batch_upload_from_zip(
        &self,
        namespace_id: &str,
        zip_bytes: &[u8],
        overwrite: bool,
        _user: Option<&str>,
    ) -> anyhow::Result<BatchUploadResult> {
        self.batch_upload_from_zip(namespace_id, zip_bytes, overwrite, _user)
            .await
    }

    async fn create_draft(
        &self,
        namespace_id: &str,
        name: &str,
        based_on_version: Option<&str>,
        target_version: Option<&str>,
        initial_content: Option<&Skill>,
        author: &str,
        commit_msg: Option<&str>,
    ) -> anyhow::Result<String> {
        self.create_draft(
            namespace_id,
            name,
            based_on_version,
            target_version,
            initial_content,
            author,
            commit_msg,
        )
        .await
    }

    async fn update_draft(
        &self,
        namespace_id: &str,
        name: &str,
        skill: &Skill,
        _user: Option<&str>,
        commit_msg: Option<&str>,
    ) -> anyhow::Result<()> {
        self.update_draft(namespace_id, name, skill, _user, commit_msg)
            .await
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

    async fn query_skill(
        &self,
        namespace_id: &str,
        name: &str,
        version: Option<&str>,
        label: Option<&str>,
        _user: Option<&str>,
    ) -> anyhow::Result<Option<Skill>> {
        self.query_skill(namespace_id, name, version, label, _user)
            .await
    }

    async fn query_skill_for_discovery(
        &self,
        namespace_id: &str,
        name: &str,
        version: Option<&str>,
        label: Option<&str>,
        _user: Option<&str>,
    ) -> anyhow::Result<Option<Skill>> {
        self.query_skill_for_discovery(namespace_id, name, version, label, _user)
            .await
    }

    async fn search_skills(
        &self,
        namespace_id: &str,
        keyword: Option<&str>,
        page_no: u64,
        page_size: u64,
        _user: Option<&str>,
    ) -> anyhow::Result<batata_common::model::Page<SkillBasicInfo>> {
        let p = self
            .search_skills(namespace_id, keyword, page_no, page_size, _user)
            .await?;
        Ok(batata_common::model::Page {
            total_count: p.total_count,
            page_number: p.page_number,
            pages_available: p.pages_available,
            page_items: p.page_items,
        })
    }
}
