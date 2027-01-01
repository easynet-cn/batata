//! AI service traits: PromptService, SkillService, AgentSpecService,
//! McpServerService, A2aAgentService, PipelineService.

use std::collections::HashMap;

use crate::model::Page;
use crate::model::ai::a2a::{
    AgentCallInterface, AgentCard, AgentRegistryStats, AgentSummary, AgentVersionDetail,
    AgentVersionSummary, BatchAgentRegistrationRequest, BatchRegistrationResponse,
    ConsoleAgentCardVersionInfo, ConsoleRuntimeEndpointView, GaRuntimeEndpointSnapshot,
    RegisteredAgent,
};
use crate::model::ai::agentspec::{AgentSpec, AgentSpecBasicInfo, AgentSpecMeta, AgentSpecSummary};
use crate::model::ai::mcp::McpRegistryStats;
use crate::model::ai::mcp::{
    McpServer, McpServerBasicInfo, McpServerRegistration, McpServerVersionDetail,
    McpServerVersionSummary,
};
use crate::model::ai::pipeline::PipelineExecution;
use crate::model::ai::prompt::{
    PromptMetaInfo, PromptMetaSummary, PromptVariable, PromptVersionInfo, PromptVersionSummary,
};
use crate::model::ai::search::AiResourceSearchHit;
use crate::model::ai::skill::{
    BatchUploadResult, Skill, SkillBasicInfo, SkillMeta, SkillSummary, SkillUploadPrecheckResult,
};

/// Trait for prompt lifecycle operations (draft, review, publish, metadata).
///
/// Exists so the console layer can drive prompts: `batata-console` depends on
/// `batata-common` only, not on `batata-ai`.
#[async_trait::async_trait]
pub trait PromptService: Send + Sync {
    /// List prompts with optional search and pagination.
    #[allow(clippy::too_many_arguments)]
    async fn list_prompts(
        &self,
        namespace_id: &str,
        prompt_key: Option<&str>,
        search: Option<&str>,
        biz_tags: Option<&str>,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<PromptMetaSummary>>;

    /// Governance view: metadata plus the state that drives the lifecycle.
    async fn get_governance(
        &self,
        namespace_id: &str,
        prompt_key: &str,
    ) -> anyhow::Result<Option<PromptMetaInfo>>;

    /// One version's content.
    async fn query_detail(
        &self,
        namespace_id: &str,
        prompt_key: &str,
        version: Option<&str>,
        label: Option<&str>,
    ) -> anyhow::Result<Option<PromptVersionInfo>>;

    /// Version history, newest first.
    async fn list_versions(
        &self,
        namespace_id: &str,
        prompt_key: &str,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<PromptVersionSummary>>;

    /// Create a draft version.
    #[allow(clippy::too_many_arguments)]
    async fn create_draft(
        &self,
        namespace_id: &str,
        prompt_key: &str,
        target_version: Option<&str>,
        template: &str,
        description: Option<&str>,
        variables: Option<Vec<PromptVariable>>,
        src_user: &str,
    ) -> anyhow::Result<String>;

    /// Create a draft with upstream console-only fields (`basedOnVersion`,
    /// `commitMsg`, `bizTags`). Default delegates to [`Self::create_draft`]
    /// for implementations that only support the core fields.
    #[allow(clippy::too_many_arguments)]
    async fn create_draft_with_options(
        &self,
        namespace_id: &str,
        prompt_key: &str,
        target_version: Option<&str>,
        based_on_version: Option<&str>,
        template: &str,
        description: Option<&str>,
        commit_msg: Option<&str>,
        biz_tags: Option<&str>,
        variables: Option<Vec<PromptVariable>>,
        src_user: &str,
    ) -> anyhow::Result<String> {
        let _ = (based_on_version, commit_msg, biz_tags);
        self.create_draft(
            namespace_id,
            prompt_key,
            target_version,
            template,
            description,
            variables,
            src_user,
        )
        .await
    }

    /// Replace the draft content.
    async fn update_draft(
        &self,
        namespace_id: &str,
        prompt_key: &str,
        template: &str,
        commit_msg: Option<&str>,
        variables: Option<Vec<PromptVariable>>,
        src_user: &str,
    ) -> anyhow::Result<String>;

    /// Discard the draft.
    async fn delete_draft(&self, namespace_id: &str, prompt_key: &str) -> anyhow::Result<()>;

    /// Submit a version for review.
    async fn submit(
        &self,
        namespace_id: &str,
        prompt_key: &str,
        version: &str,
    ) -> anyhow::Result<()>;

    /// Submit the version currently being edited. Upstream's submit carries an
    /// optional version, so omitting it means "the draft".
    async fn submit_draft(&self, namespace_id: &str, prompt_key: &str) -> anyhow::Result<String>;

    /// Publish a reviewed version.
    async fn publish(
        &self,
        namespace_id: &str,
        prompt_key: &str,
        version: &str,
    ) -> anyhow::Result<()>;

    /// Publish bypassing the review gate.
    async fn force_publish(
        &self,
        namespace_id: &str,
        prompt_key: &str,
        version: &str,
    ) -> anyhow::Result<()>;

    /// Move a version back to draft.
    async fn redraft(
        &self,
        namespace_id: &str,
        prompt_key: &str,
        version: &str,
    ) -> anyhow::Result<()>;

    /// Bring an offline version back online.
    async fn online(
        &self,
        namespace_id: &str,
        prompt_key: &str,
        version: &str,
    ) -> anyhow::Result<()>;

    /// Take an online version offline.
    async fn offline(
        &self,
        namespace_id: &str,
        prompt_key: &str,
        version: &str,
    ) -> anyhow::Result<()>;

    /// Replace the label routing, preserving the server-managed `latest` label.
    async fn update_labels(
        &self,
        namespace_id: &str,
        prompt_key: &str,
        labels: HashMap<String, String>,
    ) -> anyhow::Result<HashMap<String, String>>;

    /// Update the description and/or biz tags.
    async fn update_metadata(
        &self,
        namespace_id: &str,
        prompt_key: &str,
        description: Option<&str>,
        biz_tags: Option<Vec<String>>,
    ) -> anyhow::Result<bool>;

    /// Delete the prompt and all its versions.
    async fn delete_prompt(
        &self,
        namespace_id: &str,
        prompt_key: &str,
        src_user: &str,
    ) -> anyhow::Result<bool>;
}

/// Trait for skill lifecycle operations (CRUD, draft, publish, etc.)
#[async_trait::async_trait]
pub trait SkillService: Send + Sync {
    /// The `get_skill_detail` method.
    async fn get_skill_detail(
        &self,
        namespace_id: &str,
        name: &str,
        user: Option<&str>,
    ) -> anyhow::Result<Option<SkillMeta>>;

    /// The `get_skill_version_detail` method.
    async fn get_skill_version_detail(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<Option<Skill>>;

    /// The `download_skill_version` method.
    async fn download_skill_version(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<Option<Skill>>;

    /// The `delete_skill` method.
    async fn delete_skill(
        &self,
        namespace_id: &str,
        name: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `list_skills` method.
    #[allow(clippy::too_many_arguments)]
    async fn list_skills(
        &self,
        namespace_id: &str,
        skill_name: Option<&str>,
        search: Option<&str>,
        order_by: Option<&str>,
        page_no: u64,
        page_size: u64,
        user: Option<&str>,
    ) -> anyhow::Result<Page<SkillSummary>>;

    /// The `upload_skill` method.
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
    ) -> anyhow::Result<String>;

    /// Check what uploading a skill ZIP would do, persisting nothing.
    async fn precheck_upload_from_zip(
        &self,
        namespace_id: &str,
        zip_bytes: &[u8],
        user: Option<&str>,
    ) -> anyhow::Result<Vec<SkillUploadPrecheckResult>>;

    /// Upload every skill in a ZIP, continuing past individual failures.
    async fn batch_upload_from_zip(
        &self,
        namespace_id: &str,
        zip_bytes: &[u8],
        overwrite: bool,
        user: Option<&str>,
    ) -> anyhow::Result<BatchUploadResult>;

    /// The `create_draft` method.
    #[allow(clippy::too_many_arguments)]
    async fn create_draft(
        &self,
        namespace_id: &str,
        name: &str,
        based_on_version: Option<&str>,
        target_version: Option<&str>,
        initial_content: Option<&Skill>,
        author: &str,
        commit_msg: Option<&str>,
    ) -> anyhow::Result<String>;

    /// The `update_draft` method.
    async fn update_draft(
        &self,
        namespace_id: &str,
        name: &str,
        skill: &Skill,
        user: Option<&str>,
        commit_msg: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `delete_draft` method.
    async fn delete_draft(
        &self,
        namespace_id: &str,
        name: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `submit` method.
    async fn submit(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<String>;

    /// The `publish` method.
    async fn publish(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// Publish a version bypassing the review gate.
    async fn force_publish(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// Move a version back to draft so it can be edited again.
    async fn redraft(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `update_labels` method.
    async fn update_labels(
        &self,
        namespace_id: &str,
        name: &str,
        labels: std::collections::HashMap<String, String>,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `update_biz_tags` method.
    async fn update_biz_tags(
        &self,
        namespace_id: &str,
        name: &str,
        biz_tags: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `change_online_status` method.
    async fn change_online_status(
        &self,
        namespace_id: &str,
        name: &str,
        scope: Option<&str>,
        version: Option<&str>,
        online: bool,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `update_scope` method.
    async fn update_scope(
        &self,
        namespace_id: &str,
        name: &str,
        scope: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `query_skill` method.
    async fn query_skill(
        &self,
        namespace_id: &str,
        name: &str,
        version: Option<&str>,
        label: Option<&str>,
        user: Option<&str>,
    ) -> anyhow::Result<Option<Skill>>;

    /// Read a skill package for `.well-known` discovery file serving.
    ///
    /// Upstream only publishes `SkillDownloadEvent` on the client runtime GET
    /// (`/v3/client/ai/skills`) and admin ZIP download, not on registry file
    /// fetches, so discovery reads must not increment download counters.
    async fn query_skill_for_discovery(
        &self,
        namespace_id: &str,
        name: &str,
        version: Option<&str>,
        label: Option<&str>,
        user: Option<&str>,
    ) -> anyhow::Result<Option<Skill>> {
        self.query_skill(namespace_id, name, version, label, user)
            .await
    }

    /// The `search_skills` method.
    async fn search_skills(
        &self,
        namespace_id: &str,
        keyword: Option<&str>,
        page_no: u64,
        page_size: u64,
        user: Option<&str>,
    ) -> anyhow::Result<Page<SkillBasicInfo>>;
}

/// Trait for agentspec lifecycle operations (CRUD, draft, publish, etc.)
#[async_trait::async_trait]
pub trait AgentSpecService: Send + Sync {
    /// The `get_detail` method.
    async fn get_detail(
        &self,
        namespace_id: &str,
        name: &str,
        user: Option<&str>,
    ) -> anyhow::Result<Option<AgentSpecMeta>>;

    /// The `get_version_detail` method.
    async fn get_version_detail(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<Option<AgentSpec>>;

    /// Get a version's metadata: main content plus resource name + type only.
    async fn get_version_meta(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<Option<AgentSpec>>;

    /// The `delete` method.
    async fn delete(
        &self,
        namespace_id: &str,
        name: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `list` method.
    async fn list(
        &self,
        namespace_id: &str,
        name_filter: Option<&str>,
        search: Option<&str>,
        page_no: u64,
        page_size: u64,
        user: Option<&str>,
    ) -> anyhow::Result<Page<AgentSpecSummary>>;

    /// The `upload` method.
    async fn upload(
        &self,
        namespace_id: &str,
        name: &str,
        spec: &AgentSpec,
        author: &str,
        overwrite: bool,
    ) -> anyhow::Result<String>;

    /// The `create_draft` method.
    async fn create_draft(
        &self,
        namespace_id: &str,
        name: &str,
        based_on_version: Option<&str>,
        target_version: Option<&str>,
        initial_content: Option<&AgentSpec>,
        author: &str,
    ) -> anyhow::Result<String>;

    /// The `update_draft` method.
    async fn update_draft(
        &self,
        namespace_id: &str,
        name: &str,
        spec: &AgentSpec,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `delete_draft` method.
    async fn delete_draft(
        &self,
        namespace_id: &str,
        name: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `submit` method.
    async fn submit(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<String>;

    /// The `publish` method.
    async fn publish(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// Publish a version bypassing the review gate.
    async fn force_publish(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// Move a version back to draft so it can be edited again.
    async fn redraft(
        &self,
        namespace_id: &str,
        name: &str,
        version: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `update_labels` method.
    async fn update_labels(
        &self,
        namespace_id: &str,
        name: &str,
        labels: std::collections::HashMap<String, String>,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `update_biz_tags` method.
    async fn update_biz_tags(
        &self,
        namespace_id: &str,
        name: &str,
        biz_tags: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `change_online_status` method.
    async fn change_online_status(
        &self,
        namespace_id: &str,
        name: &str,
        scope: Option<&str>,
        version: Option<&str>,
        online: bool,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `update_scope` method.
    async fn update_scope(
        &self,
        namespace_id: &str,
        name: &str,
        scope: &str,
        user: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `query` method.
    async fn query(
        &self,
        namespace_id: &str,
        name: &str,
        version: Option<&str>,
        label: Option<&str>,
        user: Option<&str>,
    ) -> anyhow::Result<Option<AgentSpec>>;

    /// The `search` method.
    async fn search(
        &self,
        namespace_id: &str,
        keyword: Option<&str>,
        page_no: u64,
        page_size: u64,
        user: Option<&str>,
    ) -> anyhow::Result<Page<AgentSpecBasicInfo>>;
}

/// Trait for MCP server CRUD operations (config-backed persistence)
#[async_trait::async_trait]
pub trait McpServerService: Send + Sync {
    /// The `create_mcp_server` method.
    async fn create_mcp_server(
        &self,
        namespace: &str,
        registration: &McpServerRegistration,
    ) -> anyhow::Result<String>;

    /// The `get_mcp_server_detail` method.
    ///
    /// `user` is the caller identity used for the visibility check.
    async fn get_mcp_server_detail(
        &self,
        namespace: &str,
        id: Option<&str>,
        name: Option<&str>,
        version: Option<&str>,
        user: Option<&str>,
    ) -> anyhow::Result<Option<McpServer>>;

    /// The `update_mcp_server` method.
    async fn update_mcp_server(
        &self,
        namespace: &str,
        registration: &McpServerRegistration,
    ) -> anyhow::Result<()>;

    /// The `delete_mcp_server` method.
    async fn delete_mcp_server(
        &self,
        namespace: &str,
        name: Option<&str>,
        id: Option<&str>,
        version: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `list_mcp_servers` method.
    ///
    /// `user` is the caller identity used to filter by visibility scope and
    /// owner; pass `None` for an unauthenticated caller.
    async fn list_mcp_servers(
        &self,
        namespace: &str,
        name: Option<&str>,
        search_type: &str,
        page_no: u32,
        page_size: u32,
        user: Option<&str>,
    ) -> Page<McpServerBasicInfo>;

    /// The `list_mcp_server_versions` method.
    ///
    /// `status` filters by version status, as upstream's
    /// `listMcpServerVersions` does; `None` means every status.
    async fn list_mcp_server_versions(
        &self,
        namespace: &str,
        name: &str,
        status: Option<&str>,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<McpServerVersionSummary>>;

    /// The `get_mcp_server_version` method.
    async fn get_mcp_server_version(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<Option<McpServerVersionDetail>>;

    /// Create a new draft version.
    async fn create_mcp_server_draft(
        &self,
        namespace: &str,
        registration: &McpServerRegistration,
        overwrite: bool,
    ) -> anyhow::Result<McpServerVersionDetail>;

    /// Update an existing draft version.
    async fn update_mcp_server_draft(
        &self,
        namespace: &str,
        registration: &McpServerRegistration,
    ) -> anyhow::Result<McpServerVersionDetail>;

    /// Delete a draft version.
    async fn delete_mcp_server_draft(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<()>;

    /// Submit a draft version for review (`draft` -> `reviewing`).
    async fn submit_mcp_server_version(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<McpServerVersionDetail>;

    /// Publish a reviewed version (`reviewing`/`reviewed` -> `online`).
    async fn publish_mcp_server_version(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<McpServerVersionDetail>;

    /// Publish a version bypassing the review gate.
    async fn force_publish_mcp_server_version(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<McpServerVersionDetail>;

    /// Move a version back to draft so it can be edited again.
    async fn redraft_mcp_server_version(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<McpServerVersionDetail>;

    /// Bring an offline version back online.
    async fn online_mcp_server_version(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<McpServerVersionDetail>;

    /// Take an online version offline.
    async fn offline_mcp_server_version(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<McpServerVersionDetail>;

    /// Replace the custom version labels, preserving the server-managed
    /// `latest` label.
    async fn update_mcp_server_labels(
        &self,
        namespace: &str,
        name: &str,
        labels: std::collections::HashMap<String, String>,
    ) -> anyhow::Result<std::collections::HashMap<String, String>>;

    /// Enable or disable the server (resource-level status).
    async fn update_mcp_server_status(
        &self,
        namespace: &str,
        name: &str,
        enabled: bool,
    ) -> anyhow::Result<()>;

    /// Change the visibility scope (`PUBLIC` / `PRIVATE`).
    async fn update_mcp_server_scope(
        &self,
        namespace: &str,
        name: &str,
        new_scope: &str,
    ) -> anyhow::Result<()>;

    /// Keyword search over the MCP search index.
    ///
    /// Returns ranked, paginated hits. Requires the index to have been built
    /// (publishing schedules a `search_index` task that converges it).
    async fn search_mcp_servers(
        &self,
        namespace: &str,
        query: &str,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<AiResourceSearchHit>>;

    /// Import tools from a running MCP server via SSE transport
    async fn import_tools_from_mcp(
        &self,
        base_url: &str,
        endpoint: &str,
        auth_token: Option<&str>,
        timeout: std::time::Duration,
    ) -> anyhow::Result<Vec<crate::model::ai::mcp::McpTool>>;

    /// Get registry statistics
    async fn mcp_stats(&self) -> anyhow::Result<McpRegistryStats>;
}

/// Trait for A2A agent CRUD operations (config-backed persistence)
#[async_trait::async_trait]
pub trait A2aAgentService: Send + Sync {
    /// The `register_agent` method.
    async fn register_agent(
        &self,
        card: &AgentCard,
        namespace: &str,
        registration_type: &str,
    ) -> anyhow::Result<String>;

    /// The `get_agent_card` method.
    ///
    /// `user` is the caller identity used for the visibility check.
    async fn get_agent_card(
        &self,
        namespace: &str,
        agent_name: &str,
        version: Option<&str>,
        user: Option<&str>,
    ) -> anyhow::Result<Option<RegisteredAgent>>;

    /// The `update_agent_card` method.
    async fn update_agent_card(
        &self,
        card: &AgentCard,
        namespace: &str,
        registration_type: &str,
    ) -> anyhow::Result<()>;

    /// The `delete_agent` method.
    async fn delete_agent(
        &self,
        namespace: &str,
        agent_name: &str,
        version: Option<&str>,
    ) -> anyhow::Result<()>;

    /// The `list_agents` method.
    ///
    /// `user` is the caller identity used to filter by visibility scope and
    /// owner; pass `None` for an unauthenticated caller.
    async fn list_agents(
        &self,
        namespace: &str,
        agent_name: Option<&str>,
        search_type: &str,
        page_no: u32,
        page_size: u32,
        user: Option<&str>,
    ) -> anyhow::Result<Page<AgentSummary>>;

    /// Upstream `/v3/console/ai/a2a/list` projection (`Page<AgentCardVersionInfo>`).
    ///
    /// The default projects the GA `AgentSummary` page; the config-backed A2A
    /// service overrides it to enrich `capabilities`, `skills` and version rows.
    async fn list_agent_card_version_infos(
        &self,
        namespace: &str,
        agent_name: Option<&str>,
        search_type: &str,
        page_no: u32,
        page_size: u32,
        user: Option<&str>,
    ) -> anyhow::Result<Page<ConsoleAgentCardVersionInfo>> {
        let page = self
            .list_agents(namespace, agent_name, search_type, page_no, page_size, user)
            .await?;
        let items = page
            .page_items
            .iter()
            .map(ConsoleAgentCardVersionInfo::from_agent_summary)
            .collect();
        Ok(Page::new(
            page.total_count,
            page.page_number,
            page_size.max(1) as u64,
            items,
        ))
    }

    /// The `list_versions` method.
    async fn list_versions(
        &self,
        namespace: &str,
        agent_name: &str,
    ) -> anyhow::Result<Page<AgentVersionSummary>>;

    /// Find agents that provide a specific skill
    async fn find_by_skill(&self, skill: &str) -> anyhow::Result<Vec<RegisteredAgent>>;

    /// Batch register multiple agents
    async fn batch_register(
        &self,
        request: BatchAgentRegistrationRequest,
    ) -> anyhow::Result<BatchRegistrationResponse>;

    /// Get registry statistics
    async fn stats(&self) -> anyhow::Result<AgentRegistryStats>;

    // ---- version lifecycle -------------------------------------------------
    //
    // Shared with every other AI resource type; see
    // `batata_ai::service::version_lifecycle`.

    /// Create a draft version for an agent that already exists.
    ///
    /// `overwrite` replaces the draft currently being edited.
    async fn create_agent_draft(
        &self,
        namespace: &str,
        card: &AgentCard,
        overwrite: bool,
        call_interfaces: Option<Vec<AgentCallInterface>>,
    ) -> anyhow::Result<AgentVersionDetail>;

    /// Update the draft version currently being edited.
    async fn update_agent_draft(
        &self,
        namespace: &str,
        card: &AgentCard,
        call_interfaces: Option<Vec<AgentCallInterface>>,
    ) -> anyhow::Result<AgentVersionDetail>;

    /// Delete a draft version.
    async fn delete_agent_draft(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<()>;

    /// Submit a draft version for review (draft → reviewing).
    async fn submit_agent_version(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<AgentVersionDetail>;

    /// Publish a version that passed review.
    async fn publish_agent_version(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<AgentVersionDetail>;

    /// Publish a version bypassing the review gate.
    async fn force_publish_agent_version(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<AgentVersionDetail>;

    /// Move a version back to draft.
    async fn redraft_agent_version(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<AgentVersionDetail>;

    /// Bring an offline version back online.
    async fn online_agent_version(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<AgentVersionDetail>;

    /// Take an online version offline.
    async fn offline_agent_version(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
    ) -> anyhow::Result<AgentVersionDetail>;

    /// Replace the custom labels, preserving the server-managed `latest` label.
    async fn update_agent_labels(
        &self,
        namespace: &str,
        name: &str,
        labels: std::collections::HashMap<String, String>,
    ) -> anyhow::Result<std::collections::HashMap<String, String>>;

    /// Change the visibility scope (`PUBLIC` / `PRIVATE`).
    async fn update_agent_scope(
        &self,
        namespace: &str,
        name: &str,
        new_scope: &str,
    ) -> anyhow::Result<()>;

    /// Read one agent version's live runtime endpoints, and the Naming service
    /// they are published under.
    ///
    /// Fails when no endpoint backend is configured, rather than reporting an
    /// empty list that would look like the agent simply has no endpoints.
    async fn get_runtime_endpoints(
        &self,
        namespace: &str,
        agent_name: &str,
        protocol: &str,
        version: &str,
    ) -> anyhow::Result<ConsoleRuntimeEndpointView>;

    /// GA admin `GET /runtime-endpoints` snapshot (flat `Result.data`).
    ///
    /// Implementations without a Naming-backed runtime registry answer with a
    /// successful **empty** snapshot: GA's `ServiceStorage.getPushData`
    /// returns an empty `ServiceInfo` for an unknown service, never a 404/400.
    /// The production service overrides this with the live instance list.
    async fn get_runtime_endpoint_snapshot(
        &self,
        namespace: &str,
        agent_name: &str,
        protocol: &str,
        version: Option<&str>,
    ) -> anyhow::Result<GaRuntimeEndpointSnapshot> {
        Ok(GaRuntimeEndpointSnapshot::empty(
            namespace, agent_name, protocol, version,
        ))
    }

    /// Client code-first publication: create-or-replace a draft and, for the
    /// first version or when `auto_submit` is set, submit it through the review
    /// pipeline. Returns the resulting version.
    async fn publish_agent_from_code(
        &self,
        namespace: &str,
        card: &AgentCard,
        auto_submit: bool,
    ) -> anyhow::Result<AgentVersionDetail>;
}

/// Trait for pipeline query operations
#[async_trait::async_trait]
pub trait PipelineService: Send + Sync {
    /// The `get_pipeline` method.
    async fn get_pipeline(&self, execution_id: &str) -> anyhow::Result<Option<PipelineExecution>>;

    /// The `list_pipelines` method.
    async fn list_pipelines(
        &self,
        resource_type: &str,
        resource_name: Option<&str>,
        namespace_id: Option<&str>,
        version: Option<&str>,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<PipelineExecution>>;
}
