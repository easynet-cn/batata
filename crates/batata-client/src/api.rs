//! API client for Batata/Nacos operations
//!
//! Provides typed methods for each console API endpoint.

use serde::Serialize;

use crate::http::BatataHttpClient;
use crate::model::{
    ApiResponse, ClusterHealthResponse, ConfigAllInfo, ConfigBasicInfo, ConfigGrayInfo,
    ConfigHistoryBasicInfo, ConfigHistoryDetailInfo, ImportResult, InstanceInfo, Member, Namespace,
    OkOrBool, Page, SelfMemberResponse, ServiceDetail, ServiceListItem, SubscriberInfo,
};

/// API client wrapper providing typed access to Batata/Nacos APIs
pub struct BatataApiClient {
    http_client: BatataHttpClient,
}

impl BatataApiClient {
    /// Create a new API client with the given HTTP client
    pub fn new(http_client: BatataHttpClient) -> Self {
        Self { http_client }
    }

    /// Get the underlying HTTP client
    pub fn http_client(&self) -> &BatataHttpClient {
        &self.http_client
    }

    // ============== Namespace APIs ==============

    /// Get all namespaces
    pub async fn namespace_list(&self) -> anyhow::Result<Vec<Namespace>> {
        let response: ApiResponse<Vec<Namespace>> = self
            .http_client
            .get("/v3/admin/core/namespace/list")
            .await?;
        Ok(response.data)
    }

    /// Get namespace by ID
    pub async fn namespace_get(&self, namespace_id: &str) -> anyhow::Result<Namespace> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            namespace_id: &'a str,
        }

        let response: ApiResponse<Namespace> = self
            .http_client
            .get_with_query("/v3/admin/core/namespace", &Query { namespace_id })
            .await?;
        Ok(response.data)
    }

    /// Create a new namespace
    pub async fn namespace_create(
        &self,
        namespace_id: &str,
        namespace_name: &str,
        namespace_desc: &str,
    ) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Form<'a> {
            namespace_id: &'a str,
            namespace_name: &'a str,
            namespace_desc: &'a str,
        }

        // Upstream `NamespaceForm` requires `namespaceId`; `customNamespaceId`
        // is only a legacy console alias accepted by batata. Sending the
        // upstream field works on both sides (batata prefers `namespaceId`).
        let response: ApiResponse<OkOrBool> = self
            .http_client
            .post_form(
                "/v3/admin/core/namespace",
                &Form {
                    namespace_id,
                    namespace_name,
                    namespace_desc,
                },
            )
            .await?;
        Ok(response.data.0)
    }

    /// Update an existing namespace
    pub async fn namespace_update(
        &self,
        namespace_id: &str,
        namespace_name: &str,
        namespace_desc: &str,
    ) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Form<'a> {
            namespace_id: &'a str,
            namespace_name: &'a str,
            namespace_desc: &'a str,
        }

        let response: ApiResponse<OkOrBool> = self
            .http_client
            .put_form(
                "/v3/admin/core/namespace",
                &Form {
                    namespace_id,
                    namespace_name,
                    namespace_desc,
                },
            )
            .await?;
        Ok(response.data.0)
    }

    /// Delete a namespace
    pub async fn namespace_delete(&self, namespace_id: &str) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            namespace_id: &'a str,
        }

        let response: ApiResponse<OkOrBool> = self
            .http_client
            .delete_with_query("/v3/admin/core/namespace", &Query { namespace_id })
            .await?;
        Ok(response.data.0)
    }

    /// Check if namespace exists
    ///
    /// Upstream exposes namespace-existence as the *admin* endpoint
    /// `GET /v3/admin/core/namespace/check?namespaceId=`, which answers with the
    /// number of matching `tenant_info` rows (`Result<Integer>`); the Java
    /// maintainer client turns that into a boolean with `data > 0`. The console
    /// counterpart (`/v3/console/core/namespace/exist`) is a different API with
    /// different semantics — it returns a boolean and treats the default
    /// namespace as existing, because the public namespace has no `tenant_info`
    /// row at all.
    pub async fn namespace_exists(&self, namespace_id: &str) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            namespace_id: &'a str,
        }

        let response: ApiResponse<i64> = self
            .http_client
            .get_with_query("/v3/admin/core/namespace/check", &Query { namespace_id })
            .await?;
        Ok(response.data > 0)
    }

    // ============== Config APIs ==============

    /// Get a single configuration
    pub async fn config_get(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Option<ConfigAllInfo>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            data_id: &'a str,
            group_name: &'a str,
            namespace_id: &'a str,
        }

        let response: ApiResponse<Option<ConfigAllInfo>> = self
            .http_client
            .get_with_query(
                "/v3/admin/cs/config",
                &Query {
                    data_id,
                    group_name,
                    namespace_id,
                },
            )
            .await?;
        Ok(response.data)
    }

    /// Search configurations with pagination
    #[allow(clippy::too_many_arguments)]
    pub async fn config_list(
        &self,
        page_no: u64,
        page_size: u64,
        namespace_id: &str,
        data_id: &str,
        group_name: &str,
        app_name: &str,
        tags: &str,
        types: &str,
        content: &str,
    ) -> anyhow::Result<Page<ConfigBasicInfo>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            page_no: u64,
            page_size: u64,
            namespace_id: &'a str,
            data_id: &'a str,
            group_name: &'a str,
            app_name: &'a str,
            config_tags: &'a str,
            r#type: &'a str,
            content: &'a str,
        }

        let response: ApiResponse<Page<ConfigBasicInfo>> = self
            .http_client
            .get_with_query(
                "/v3/admin/cs/config/list",
                &Query {
                    page_no,
                    page_size,
                    namespace_id,
                    data_id,
                    group_name,
                    app_name,
                    config_tags: tags,
                    r#type: types,
                    content,
                },
            )
            .await?;
        Ok(response.data)
    }

    /// Create or update a configuration
    #[allow(clippy::too_many_arguments)]
    pub async fn config_publish(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
        content: &str,
        app_name: &str,
        config_tags: &str,
        desc: &str,
        r#use: &str,
        effect: &str,
        r#type: &str,
        schema: &str,
        encrypted_data_key: &str,
    ) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Form<'a> {
            data_id: &'a str,
            group_name: &'a str,
            namespace_id: &'a str,
            content: &'a str,
            app_name: &'a str,
            config_tags: &'a str,
            desc: &'a str,
            r#use: &'a str,
            effect: &'a str,
            r#type: &'a str,
            schema: &'a str,
            encrypted_data_key: &'a str,
        }

        let response: ApiResponse<OkOrBool> = self
            .http_client
            .post_form(
                "/v3/admin/cs/config",
                &Form {
                    data_id,
                    group_name,
                    namespace_id,
                    content,
                    app_name,
                    config_tags,
                    desc,
                    r#use,
                    effect,
                    r#type,
                    schema,
                    encrypted_data_key,
                },
            )
            .await?;
        Ok(response.data.0)
    }

    /// Delete a configuration
    pub async fn config_delete(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
    ) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            data_id: &'a str,
            group_name: &'a str,
            tenant: &'a str,
        }

        let response: ApiResponse<OkOrBool> = self
            .http_client
            .delete_with_query(
                "/v3/admin/cs/config",
                &Query {
                    data_id,
                    group_name,
                    tenant: namespace_id,
                },
            )
            .await?;
        Ok(response.data.0)
    }

    /// Get gray/beta configuration
    pub async fn config_gray_get(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Option<ConfigGrayInfo>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            data_id: &'a str,
            group_name: &'a str,
            namespace_id: &'a str,
        }

        let response: ApiResponse<Option<ConfigGrayInfo>> = self
            .http_client
            .get_with_query(
                "/v3/admin/cs/config/beta",
                &Query {
                    data_id,
                    group_name,
                    namespace_id,
                },
            )
            .await?;
        Ok(response.data)
    }

    /// Export configurations as ZIP
    pub async fn config_export(
        &self,
        namespace_id: &str,
        group: Option<&str>,
        data_ids: Option<&str>,
        app_name: Option<&str>,
    ) -> anyhow::Result<Vec<u8>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            namespace_id: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            group: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            data_ids: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            app_name: Option<&'a str>,
        }

        let query = Query {
            namespace_id,
            group,
            data_ids,
            app_name,
        };
        let query_string = serde_urlencoded::to_string(&query)?;
        let path = format!("/v3/admin/cs/config/export?{}", query_string);

        self.http_client.get_bytes(&path).await
    }

    /// Import configuration from a ZIP file
    pub async fn config_import(
        &self,
        file_data: Vec<u8>,
        namespace_id: &str,
        policy: &str,
    ) -> anyhow::Result<ImportResult> {
        // Both batata (`ImportRequest` with `rename_all = "camelCase"`) and
        // upstream (`@RequestParam("namespaceId")`) require camelCase here.
        let query_string =
            serde_urlencoded::to_string([("namespaceId", namespace_id), ("policy", policy)])?;
        let path = format!("/v3/admin/cs/config/import?{}", query_string);

        // Create multipart form
        let part = reqwest::multipart::Part::bytes(file_data)
            .file_name("import.zip")
            .mime_str("application/zip")?;
        let form = reqwest::multipart::Form::new().part("file", part);

        let response: ApiResponse<ImportResult> =
            self.http_client.post_multipart(&path, form).await?;
        Ok(response.data)
    }

    /// Batch delete configurations by IDs
    ///
    /// Upstream `DELETE /v3/admin/cs/config/batch` returns `Result<Boolean>`
    /// (`true` once the request has been processed — it is not a row count),
    /// so the payload is decoded as a boolean.
    pub async fn config_batch_delete(&self, ids: &[i64]) -> anyhow::Result<bool> {
        let ids_str = ids
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(",");

        #[derive(Serialize)]
        struct Query<'a> {
            ids: &'a str,
        }

        let response: ApiResponse<bool> = self
            .http_client
            .delete_with_query("/v3/admin/cs/config/batch", &Query { ids: &ids_str })
            .await?;
        Ok(response.data)
    }

    /// Delete gray/beta configuration
    pub async fn config_gray_delete(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
    ) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            data_id: &'a str,
            group_name: &'a str,
            namespace_id: &'a str,
        }

        let response: ApiResponse<OkOrBool> = self
            .http_client
            .delete_with_query(
                "/v3/admin/cs/config/beta",
                &Query {
                    data_id,
                    group_name,
                    namespace_id,
                },
            )
            .await?;
        Ok(response.data.0)
    }

    /// Publish gray/beta configuration
    #[allow(clippy::too_many_arguments)]
    pub async fn config_gray_publish(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
        content: &str,
        beta_ips: &str,
        app_name: &str,
        encrypted_data_key: &str,
    ) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Form<'a> {
            data_id: &'a str,
            group_name: &'a str,
            namespace_id: &'a str,
            content: &'a str,
            beta_ips: &'a str,
            app_name: &'a str,
            encrypted_data_key: &'a str,
        }

        let response: ApiResponse<OkOrBool> = self
            .http_client
            .post_form(
                "/v3/admin/cs/config/beta",
                &Form {
                    data_id,
                    group_name,
                    namespace_id,
                    content,
                    beta_ips,
                    app_name,
                    encrypted_data_key,
                },
            )
            .await?;
        Ok(response.data.0)
    }

    /// Search gray/beta configurations with pagination
    pub async fn config_gray_list(
        &self,
        page_no: u64,
        page_size: u64,
        namespace_id: &str,
        data_id: &str,
        group_name: &str,
        app_name: &str,
    ) -> anyhow::Result<Page<ConfigGrayInfo>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            page_no: u64,
            page_size: u64,
            namespace_id: &'a str,
            data_id: &'a str,
            group_name: &'a str,
            app_name: &'a str,
        }

        let response: ApiResponse<Page<ConfigGrayInfo>> = self
            .http_client
            .get_with_query(
                "/v3/admin/cs/config/beta/list",
                &Query {
                    page_no,
                    page_size,
                    namespace_id,
                    data_id,
                    group_name,
                    app_name,
                },
            )
            .await?;
        Ok(response.data)
    }

    /// Find all gray configs for a specific config
    pub async fn config_gray_find_list(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Vec<ConfigGrayInfo>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            data_id: &'a str,
            group_name: &'a str,
            namespace_id: &'a str,
        }

        let response: ApiResponse<Vec<ConfigGrayInfo>> = self
            .http_client
            .get_with_query(
                "/v3/admin/cs/config/beta/versions",
                &Query {
                    data_id,
                    group_name,
                    namespace_id,
                },
            )
            .await?;
        Ok(response.data)
    }

    /// Clone configurations to another namespace
    ///
    /// Upstream `POST /v3/admin/cs/config/clone` takes the clone descriptors as
    /// an `@RequestBody List<ConfigCloneInfo>` alongside query parameters, so
    /// the IDs must be sent as a JSON array — not as a query string.
    pub async fn config_clone(
        &self,
        ids: &[i64],
        target_namespace_id: &str,
        policy: &str,
    ) -> anyhow::Result<ImportResult> {
        self.config_clone_from(ids, target_namespace_id, None, policy)
            .await
    }

    /// Clone configs from an explicit source namespace (upstream
    /// `sourceNamespaceId` query parameter). When `source_namespace_id` is
    /// `None`, upstream defaults the source to `target_namespace_id`.
    pub async fn config_clone_from(
        &self,
        ids: &[i64],
        target_namespace_id: &str,
        source_namespace_id: Option<&str>,
        policy: &str,
    ) -> anyhow::Result<ImportResult> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            namespace_id: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            source_namespace_id: Option<&'a str>,
            policy: &'a str,
        }

        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct CloneInfo {
            config_id: i64,
            target_group_name: String,
            target_data_id: String,
        }

        let clone_infos: Vec<CloneInfo> = ids
            .iter()
            .map(|id| CloneInfo {
                config_id: *id,
                target_group_name: String::new(),
                target_data_id: String::new(),
            })
            .collect();

        // Upstream answers with a `Map<String, Object>` produced by
        // `batchInsertOrUpdate`; Batata types the same payload as `ImportResult`.
        let response: ApiResponse<ImportResult> = self
            .http_client
            .post_json_with_query(
                "/v3/admin/cs/config/clone",
                &Query {
                    namespace_id: target_namespace_id,
                    source_namespace_id,
                    policy,
                },
                &clone_infos,
            )
            .await?;
        Ok(response.data)
    }

    // ============== History APIs ==============

    /// Get history entry by ID
    pub async fn history_get(
        &self,
        nid: i64,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
    ) -> anyhow::Result<Option<ConfigHistoryDetailInfo>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            nid: i64,
            data_id: &'a str,
            group_name: &'a str,
            namespace_id: &'a str,
        }

        let response: ApiResponse<Option<ConfigHistoryDetailInfo>> = self
            .http_client
            .get_with_query(
                "/v3/admin/cs/history",
                &Query {
                    nid,
                    data_id,
                    group_name,
                    namespace_id,
                },
            )
            .await?;
        Ok(response.data)
    }

    /// Search history with pagination
    pub async fn history_list(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<ConfigHistoryBasicInfo>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            data_id: &'a str,
            group_name: &'a str,
            namespace_id: &'a str,
            page_no: u64,
            page_size: u64,
        }

        let response: ApiResponse<Page<ConfigHistoryBasicInfo>> = self
            .http_client
            .get_with_query(
                "/v3/admin/cs/history/list",
                &Query {
                    data_id,
                    group_name,
                    namespace_id,
                    page_no,
                    page_size,
                },
            )
            .await?;
        Ok(response.data)
    }

    /// Get configs by namespace ID (from history)
    pub async fn history_configs_by_namespace(
        &self,
        namespace_id: &str,
    ) -> anyhow::Result<Vec<ConfigBasicInfo>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            namespace_id: &'a str,
        }

        let response: ApiResponse<Vec<ConfigBasicInfo>> = self
            .http_client
            .get_with_query("/v3/admin/cs/history/configs", &Query { namespace_id })
            .await?;
        Ok(response.data)
    }

    // ============== Cluster APIs ==============

    /// Get all cluster members
    pub async fn cluster_members(&self) -> anyhow::Result<Vec<Member>> {
        let response: ApiResponse<Vec<Member>> = self
            .http_client
            .get("/v3/admin/core/cluster/node/list")
            .await?;
        Ok(response.data)
    }

    /// Get healthy cluster members
    pub async fn cluster_healthy_members(&self) -> anyhow::Result<Vec<Member>> {
        let response: ApiResponse<Vec<Member>> = self
            .http_client
            .get("/v3/admin/core/cluster/node/list")
            .await?;
        Ok(response.data)
    }

    /// Get cluster health status
    pub async fn cluster_health(&self) -> anyhow::Result<ClusterHealthResponse> {
        let response: ApiResponse<ClusterHealthResponse> = self
            .http_client
            .get("/v3/admin/core/cluster/health")
            .await?;
        Ok(response.data)
    }

    /// Get self member info
    pub async fn cluster_self(&self) -> anyhow::Result<SelfMemberResponse> {
        let response: ApiResponse<SelfMemberResponse> = self
            .http_client
            .get("/v3/admin/core/cluster/node/self")
            .await?;
        Ok(response.data)
    }

    /// Get a specific member by address (filters from member list)
    pub async fn cluster_member(&self, address: &str) -> anyhow::Result<Option<Member>> {
        let members = self.cluster_members().await?;
        Ok(members.into_iter().find(|m| m.address == address))
    }

    /// Get cluster member count
    pub async fn cluster_member_count(&self) -> anyhow::Result<usize> {
        let health = self.cluster_health().await?;
        Ok(health.member_count)
    }

    /// Check if running in standalone mode (derived from cluster health)
    pub async fn cluster_is_standalone(&self) -> anyhow::Result<bool> {
        let health = self.cluster_health().await?;
        Ok(health.standalone)
    }

    /// Check self member health
    pub async fn cluster_refresh_self(&self) -> anyhow::Result<bool> {
        let response: ApiResponse<serde_json::Value> = self
            .http_client
            .get("/v3/admin/core/cluster/node/self/health")
            .await?;
        Ok(response.data.is_object())
    }

    // ============== Service APIs ==============

    /// Create a new service
    ///
    /// `ephemeral` mirrors upstream `ServiceForm.ephemeral`. Upstream applies it
    /// on create only (`ConsoleServiceController.createService`); `updateService`
    /// ignores it, so `service_update` takes no such argument.
    #[allow(clippy::too_many_arguments)]
    pub async fn service_create(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        protect_threshold: f32,
        metadata: &str,
        selector: &str,
        ephemeral: bool,
    ) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Form<'a> {
            namespace_id: &'a str,
            group_name: &'a str,
            service_name: &'a str,
            protect_threshold: f32,
            metadata: &'a str,
            selector: &'a str,
            ephemeral: bool,
        }

        let response: ApiResponse<OkOrBool> = self
            .http_client
            .post_form(
                "/v3/admin/ns/service",
                &Form {
                    namespace_id,
                    group_name,
                    service_name,
                    protect_threshold,
                    metadata,
                    selector,
                    ephemeral,
                },
            )
            .await?;
        Ok(response.data.0)
    }

    /// Delete a service
    pub async fn service_delete(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
    ) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            namespace_id: &'a str,
            group_name: &'a str,
            service_name: &'a str,
        }

        let response: ApiResponse<OkOrBool> = self
            .http_client
            .delete_with_query(
                "/v3/admin/ns/service",
                &Query {
                    namespace_id,
                    group_name,
                    service_name,
                },
            )
            .await?;
        Ok(response.data.0)
    }

    /// Update a service
    #[allow(clippy::too_many_arguments)]
    pub async fn service_update(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        protect_threshold: f32,
        metadata: &str,
        selector: &str,
    ) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Form<'a> {
            namespace_id: &'a str,
            group_name: &'a str,
            service_name: &'a str,
            protect_threshold: f32,
            metadata: &'a str,
            selector: &'a str,
        }

        let response: ApiResponse<OkOrBool> = self
            .http_client
            .put_form(
                "/v3/admin/ns/service",
                &Form {
                    namespace_id,
                    group_name,
                    service_name,
                    protect_threshold,
                    metadata,
                    selector,
                },
            )
            .await?;
        Ok(response.data.0)
    }

    /// Get service detail
    pub async fn service_get(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
    ) -> anyhow::Result<Option<ServiceDetail>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            namespace_id: &'a str,
            group_name: &'a str,
            service_name: &'a str,
        }

        let response: ApiResponse<ServiceDetail> = self
            .http_client
            .get_with_query(
                "/v3/admin/ns/service",
                &Query {
                    namespace_id,
                    group_name,
                    service_name,
                },
            )
            .await?;
        Ok(Some(response.data))
    }

    /// List services with pagination
    #[allow(clippy::too_many_arguments)]
    pub async fn service_list(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name_param: &str,
        page_no: u32,
        page_size: u32,
        with_instances: bool,
    ) -> anyhow::Result<Page<ServiceListItem>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            namespace_id: &'a str,
            group_name: &'a str,
            service_name_param: &'a str,
            page_no: u32,
            page_size: u32,
            with_instances: bool,
        }

        let response: ApiResponse<Page<ServiceListItem>> = self
            .http_client
            .get_with_query(
                "/v3/admin/ns/service/list",
                &Query {
                    namespace_id,
                    group_name,
                    service_name_param,
                    page_no,
                    page_size,
                    with_instances,
                },
            )
            .await?;
        Ok(response.data)
    }

    /// Get service subscribers
    pub async fn service_subscribers(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        page_no: u32,
        page_size: u32,
    ) -> anyhow::Result<Page<SubscriberInfo>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            namespace_id: &'a str,
            group_name: &'a str,
            service_name: &'a str,
            page_no: u32,
            page_size: u32,
        }

        let response: ApiResponse<Page<SubscriberInfo>> = self
            .http_client
            .get_with_query(
                "/v3/admin/ns/service/subscribers",
                &Query {
                    namespace_id,
                    group_name,
                    service_name,
                    page_no,
                    page_size,
                },
            )
            .await?;
        Ok(response.data)
    }

    /// Get selector types
    pub async fn service_selector_types(&self) -> anyhow::Result<Vec<String>> {
        let response: ApiResponse<Vec<String>> = self
            .http_client
            .get("/v3/admin/ns/service/selector/types")
            .await?;
        Ok(response.data)
    }

    /// Update cluster configuration
    #[allow(clippy::too_many_arguments)]
    pub async fn service_cluster_update(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        cluster_name: &str,
        check_port: i32,
        use_instance_port: bool,
        health_check_type: &str,
        metadata: &str,
    ) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Form<'a> {
            namespace_id: &'a str,
            group_name: &'a str,
            service_name: &'a str,
            cluster_name: &'a str,
            check_port: i32,
            use_instance_port: bool,
            health_check_type: &'a str,
            metadata: &'a str,
        }

        let response: ApiResponse<OkOrBool> = self
            .http_client
            .put_form(
                "/v3/admin/ns/service/cluster",
                &Form {
                    namespace_id,
                    group_name,
                    service_name,
                    cluster_name,
                    check_port,
                    use_instance_port,
                    health_check_type,
                    metadata,
                },
            )
            .await?;
        Ok(response.data.0)
    }

    // ============== Instance APIs ==============

    /// List instances of a service
    ///
    /// Upstream `InstanceControllerV3#list` answers with
    /// `Result<List<? extends Instance>>` — a bare array. It is *not* paged:
    /// `pageNo`/`pageSize` are still accepted by the endpoint for compatibility
    /// but the response carries no `Page` wrapper.
    pub async fn instance_list(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        cluster_name: &str,
        page_no: u32,
        page_size: u32,
    ) -> anyhow::Result<Vec<InstanceInfo>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            namespace_id: &'a str,
            group_name: &'a str,
            service_name: &'a str,
            cluster_name: &'a str,
            page_no: u32,
            page_size: u32,
        }

        let response: ApiResponse<Vec<InstanceInfo>> = self
            .http_client
            .get_with_query(
                "/v3/admin/ns/instance/list",
                &Query {
                    namespace_id,
                    group_name,
                    service_name,
                    cluster_name,
                    page_no,
                    page_size,
                },
            )
            .await?;
        Ok(response.data)
    }

    /// Update an instance
    #[allow(clippy::too_many_arguments)]
    pub async fn instance_update(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        cluster_name: &str,
        ip: &str,
        port: i32,
        weight: f64,
        healthy: bool,
        enabled: bool,
        ephemeral: bool,
        metadata: &str,
    ) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Form<'a> {
            namespace_id: &'a str,
            group_name: &'a str,
            service_name: &'a str,
            cluster_name: &'a str,
            ip: &'a str,
            port: i32,
            weight: f64,
            healthy: bool,
            enabled: bool,
            ephemeral: bool,
            metadata: &'a str,
        }

        let response: ApiResponse<OkOrBool> = self
            .http_client
            .put_form(
                "/v3/admin/ns/instance",
                &Form {
                    namespace_id,
                    group_name,
                    service_name,
                    cluster_name,
                    ip,
                    port,
                    weight,
                    healthy,
                    enabled,
                    ephemeral,
                    metadata,
                },
            )
            .await?;
        Ok(response.data.0)
    }

    // ============== Config Listener APIs ==============

    /// Get config listeners
    pub async fn config_listeners(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
    ) -> anyhow::Result<serde_json::Value> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            data_id: &'a str,
            group_name: &'a str,
            namespace_id: &'a str,
        }

        // `/v3/admin/cs/config/listener` is the shared upstream/batata route
        // for config-keyed listener queries. `/v3/admin/cs/listener` means
        // "by ip" on upstream 3.3.x.
        let response: ApiResponse<serde_json::Value> = self
            .http_client
            .get_with_query(
                "/v3/admin/cs/config/listener",
                &Query {
                    data_id,
                    group_name,
                    namespace_id,
                },
            )
            .await?;
        Ok(response.data)
    }

    /// Get config listeners by IP
    pub async fn config_listeners_by_ip(&self, ip: &str) -> anyhow::Result<serde_json::Value> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            ip: &'a str,
        }

        // Batata exposes `/v3/admin/cs/listener/ip`; upstream 3.3.x exposes
        // `/v3/admin/cs/listener?ip=...` for the same query. Try batata first
        // and fall back to the upstream shape on 404.
        let primary: anyhow::Result<ApiResponse<serde_json::Value>> = self
            .http_client
            .get_with_query("/v3/admin/cs/listener/ip", &Query { ip })
            .await;
        match primary {
            Ok(response) => Ok(response.data),
            Err(err) if err.to_string().contains("status 404") => {
                let response: ApiResponse<serde_json::Value> = self
                    .http_client
                    .get_with_query("/v3/admin/cs/listener", &Query { ip })
                    .await?;
                Ok(response.data)
            }
            Err(err) => Err(err),
        }
    }
    // ============== Instance Admin APIs ==============

    /// Register a new instance via HTTP Admin API
    #[allow(clippy::too_many_arguments)]
    pub async fn instance_create(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        ip: &str,
        port: i32,
        cluster_name: &str,
        ephemeral: bool,
    ) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Body<'a> {
            namespace_id: &'a str,
            group_name: &'a str,
            service_name: &'a str,
            ip: &'a str,
            port: i32,
            cluster_name: &'a str,
            ephemeral: bool,
        }
        let response: ApiResponse<OkOrBool> = self
            .http_client
            .post_form(
                "/v3/admin/ns/instance",
                &Body {
                    namespace_id,
                    group_name,
                    service_name,
                    ip,
                    port,
                    cluster_name,
                    ephemeral,
                },
            )
            .await?;
        Ok(response.data.0)
    }

    /// Deregister an instance via HTTP Admin API
    pub async fn instance_delete(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        ip: &str,
        port: i32,
        cluster_name: &str,
    ) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            namespace_id: &'a str,
            group_name: &'a str,
            service_name: &'a str,
            ip: &'a str,
            port: i32,
            cluster_name: &'a str,
        }
        let response: ApiResponse<OkOrBool> = self
            .http_client
            .delete_with_query(
                "/v3/admin/ns/instance",
                &Query {
                    namespace_id,
                    group_name,
                    service_name,
                    ip,
                    port,
                    cluster_name,
                },
            )
            .await?;
        Ok(response.data.0)
    }

    /// Get instance detail
    pub async fn instance_get(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        ip: &str,
        port: i32,
        cluster_name: &str,
    ) -> anyhow::Result<InstanceInfo> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            namespace_id: &'a str,
            group_name: &'a str,
            service_name: &'a str,
            ip: &'a str,
            port: i32,
            cluster_name: &'a str,
        }
        let response: ApiResponse<InstanceInfo> = self
            .http_client
            .get_with_query(
                "/v3/admin/ns/instance",
                &Query {
                    namespace_id,
                    group_name,
                    service_name,
                    ip,
                    port,
                    cluster_name,
                },
            )
            .await?;
        Ok(response.data)
    }

    /// Update instance health status (for persistent instances)
    pub async fn instance_health_update(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
        ip: &str,
        port: i32,
        healthy: bool,
    ) -> anyhow::Result<bool> {
        let path = format!(
            "/v3/admin/ns/health/instance?namespaceId={}&groupName={}&serviceName={}&ip={}&port={}&healthy={}",
            namespace_id, group_name, service_name, ip, port, healthy
        );
        let response: ApiResponse<OkOrBool> = self.http_client.put_form(&path, &()).await?;
        Ok(response.data.0)
    }

    // ============== Client Introspection APIs ==============

    /// List all connected client IDs
    pub async fn client_list(&self) -> anyhow::Result<crate::model::ClientListResponse> {
        let response: ApiResponse<crate::model::ClientListResponse> =
            self.http_client.get("/v3/admin/ns/client/list").await?;
        Ok(response.data)
    }

    /// Get client detail by connection ID
    pub async fn client_detail(&self, client_id: &str) -> anyhow::Result<serde_json::Value> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            client_id: &'a str,
        }
        let response: ApiResponse<serde_json::Value> = self
            .http_client
            .get_with_query("/v3/admin/ns/client", &Query { client_id })
            .await?;
        Ok(response.data)
    }

    /// Get services published by a client
    pub async fn client_published_services(
        &self,
        client_id: &str,
    ) -> anyhow::Result<serde_json::Value> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            client_id: &'a str,
        }
        let response: ApiResponse<serde_json::Value> = self
            .http_client
            .get_with_query("/v3/admin/ns/client/publish/list", &Query { client_id })
            .await?;
        Ok(response.data)
    }

    /// Get services subscribed by a client
    pub async fn client_subscribed_services(
        &self,
        client_id: &str,
    ) -> anyhow::Result<serde_json::Value> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            client_id: &'a str,
        }
        let response: ApiResponse<serde_json::Value> = self
            .http_client
            .get_with_query("/v3/admin/ns/client/subscribe/list", &Query { client_id })
            .await?;
        Ok(response.data)
    }

    /// Get publishers of a service
    pub async fn service_publisher_clients(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
    ) -> anyhow::Result<serde_json::Value> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            namespace_id: &'a str,
            group_name: &'a str,
            service_name: &'a str,
        }
        let response: ApiResponse<serde_json::Value> = self
            .http_client
            .get_with_query(
                "/v3/admin/ns/client/service/publisher/list",
                &Query {
                    namespace_id,
                    group_name,
                    service_name,
                },
            )
            .await?;
        Ok(response.data)
    }

    /// Get subscribers of a service
    pub async fn service_subscriber_clients(
        &self,
        namespace_id: &str,
        group_name: &str,
        service_name: &str,
    ) -> anyhow::Result<Vec<serde_json::Value>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            namespace_id: &'a str,
            group_name: &'a str,
            service_name: &'a str,
        }
        let response: ApiResponse<Vec<serde_json::Value>> = self
            .http_client
            .get_with_query(
                "/v3/admin/ns/client/service/subscriber/list",
                &Query {
                    namespace_id,
                    group_name,
                    service_name,
                },
            )
            .await?;
        Ok(response.data)
    }

    // ============== Core Server Admin APIs ==============

    /// Get server state (key-value map)
    pub async fn server_state(&self) -> anyhow::Result<serde_json::Value> {
        let response: ApiResponse<serde_json::Value> =
            self.http_client.get("/v3/admin/core/state").await?;
        Ok(response.data)
    }

    /// Liveness probe (for K8s)
    pub async fn liveness(&self) -> anyhow::Result<String> {
        let response: ApiResponse<String> = self
            .http_client
            .get("/v3/admin/core/state/liveness")
            .await?;
        Ok(response.data)
    }

    /// Readiness probe (for K8s)
    pub async fn readiness(&self) -> anyhow::Result<String> {
        let response: ApiResponse<String> = self
            .http_client
            .get("/v3/admin/core/state/readiness")
            .await?;
        Ok(response.data)
    }

    /// Get naming metrics
    pub async fn naming_metrics(&self) -> anyhow::Result<serde_json::Value> {
        let response: ApiResponse<serde_json::Value> =
            self.http_client.get("/v3/admin/ns/ops/metrics").await?;
        Ok(response.data)
    }

    /// Get available health checkers
    pub async fn health_checkers(&self) -> anyhow::Result<Vec<serde_json::Value>> {
        // Batata returns an array of `{name, description}` objects, while
        // upstream Nacos 3.3.x returns a map keyed by checker type. Normalize
        // the map into the same array shape so callers work on both sides.
        let response: ApiResponse<serde_json::Value> =
            self.http_client.get("/v3/admin/ns/health/checkers").await?;
        Ok(normalize_health_checkers(response.data))
    }

    // ============== Config Admin Extension APIs ==============

    /// Update config metadata (description, tags) without changing content
    pub async fn config_update_metadata(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
        desc: &str,
        config_tags: &str,
    ) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Form<'a> {
            data_id: &'a str,
            group_name: &'a str,
            namespace_id: &'a str,
            desc: &'a str,
            config_tags: &'a str,
        }
        let response: ApiResponse<OkOrBool> = self
            .http_client
            .put_form(
                "/v3/admin/cs/config/metadata",
                &Form {
                    data_id,
                    group_name,
                    namespace_id,
                    desc,
                    config_tags,
                },
            )
            .await?;
        Ok(response.data.0)
    }

    /// Get previous config history entry
    pub async fn history_previous(
        &self,
        data_id: &str,
        group_name: &str,
        namespace_id: &str,
        id: i64,
    ) -> anyhow::Result<ConfigHistoryDetailInfo> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            data_id: &'a str,
            group_name: &'a str,
            namespace_id: &'a str,
            id: i64,
        }
        let response: ApiResponse<ConfigHistoryDetailInfo> = self
            .http_client
            .get_with_query(
                "/v3/admin/cs/history/previous",
                &Query {
                    data_id,
                    group_name,
                    namespace_id,
                    id,
                },
            )
            .await?;
        Ok(response.data)
    }

    // ============== Server Loader/Connection Management APIs ==============

    /// Get current connected clients with connection info
    pub async fn loader_current(&self) -> anyhow::Result<serde_json::Value> {
        let response: ApiResponse<serde_json::Value> = self
            .http_client
            .get("/v3/admin/core/loader/current")
            .await?;
        Ok(response.data)
    }

    /// Get cluster-wide loader metrics
    pub async fn loader_cluster_metrics(&self) -> anyhow::Result<serde_json::Value> {
        let response: ApiResponse<serde_json::Value> = self
            .http_client
            .get("/v3/admin/core/loader/cluster")
            .await?;
        Ok(response.data)
    }

    /// Reload SDK connections (migrate connections to balance load)
    pub async fn loader_reload_current(
        &self,
        count: i32,
        redirect_address: &str,
    ) -> anyhow::Result<String> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            count: i32,
            redirect_address: &'a str,
        }
        // Both batata and upstream read these parameters from the query string;
        // upstream returns `data: null` while batata returns a status string.
        let response: ApiResponse<Option<String>> = self
            .http_client
            .post_with_query(
                "/v3/admin/core/loader/reloadCurrent",
                &Query {
                    count,
                    redirect_address,
                },
            )
            .await?;
        Ok(response.data.unwrap_or_default())
    }

    /// Smart reload cluster (balance connections across nodes)
    pub async fn loader_smart_reload(&self, loader_factor: &str) -> anyhow::Result<String> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query<'a> {
            loader_factor: &'a str,
        }
        let response: ApiResponse<Option<String>> = self
            .http_client
            .post_with_query(
                "/v3/admin/core/loader/smartReloadCluster",
                &Query { loader_factor },
            )
            .await?;
        Ok(response.data.unwrap_or_default())
    }

    /// Reload a single client connection
    pub async fn loader_reload_client(
        &self,
        connection_id: &str,
        redirect_address: &str,
    ) -> anyhow::Result<String> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Body<'a> {
            connection_id: &'a str,
            redirect_address: &'a str,
        }
        let response: ApiResponse<String> = self
            .http_client
            .post_form(
                "/v3/admin/core/loader/reloadClient",
                &Body {
                    connection_id,
                    redirect_address,
                },
            )
            .await?;
        Ok(response.data)
    }

    /// Update log level dynamically
    pub async fn update_log_level(&self, log_name: &str, log_level: &str) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Params<'a> {
            log_name: &'a str,
            log_level: &'a str,
        }
        // Batata binds `LogUpdateParam` from query params; upstream 3.3.x binds
        // `@RequestBody LogUpdateRequest` from a JSON body and returns `data: null`.
        // Sending both satisfies both servers without changing the public API.
        let params = Params {
            log_name,
            log_level,
        };
        let response: ApiResponse<Option<bool>> = self
            .http_client
            .put_json_with_query("/v3/admin/core/ops/log", &params, &params)
            .await?;
        Ok(response.data.unwrap_or(true))
    }

    // ============== Auth / RBAC APIs ==============

    /// List users with pagination
    pub async fn user_list(
        &self,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<serde_json::Value>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query {
            page_no: u64,
            page_size: u64,
        }
        let response: ApiResponse<Page<serde_json::Value>> = self
            .http_client
            .get_with_query("/v3/auth/user/list", &Query { page_no, page_size })
            .await?;
        Ok(response.data)
    }

    /// Create a user
    pub async fn user_create(&self, username: &str, password: &str) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        struct Form<'a> {
            username: &'a str,
            password: &'a str,
        }
        let response: ApiResponse<OkOrBool> = self
            .http_client
            .post_form("/v3/auth/user", &Form { username, password })
            .await?;
        Ok(response.data.0)
    }

    /// Delete a user
    pub async fn user_delete(&self, username: &str) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        struct Query<'a> {
            username: &'a str,
        }
        let response: ApiResponse<OkOrBool> = self
            .http_client
            .delete_with_query("/v3/auth/user", &Query { username })
            .await?;
        Ok(response.data.0)
    }

    /// List roles with pagination
    pub async fn role_list(
        &self,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<serde_json::Value>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query {
            page_no: u64,
            page_size: u64,
        }
        let response: ApiResponse<Page<serde_json::Value>> = self
            .http_client
            .get_with_query("/v3/auth/role/list", &Query { page_no, page_size })
            .await?;
        Ok(response.data)
    }

    /// Assign a role to a user
    pub async fn role_create(&self, username: &str, role: &str) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        struct Form<'a> {
            username: &'a str,
            role: &'a str,
        }
        let response: ApiResponse<OkOrBool> = self
            .http_client
            .post_form("/v3/auth/role", &Form { username, role })
            .await?;
        Ok(response.data.0)
    }

    /// Remove a role from a user
    pub async fn role_delete(&self, username: &str, role: &str) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        struct Query<'a> {
            username: &'a str,
            role: &'a str,
        }
        let response: ApiResponse<OkOrBool> = self
            .http_client
            .delete_with_query("/v3/auth/role", &Query { username, role })
            .await?;
        Ok(response.data.0)
    }

    /// List permissions with pagination
    pub async fn permission_list(
        &self,
        page_no: u64,
        page_size: u64,
    ) -> anyhow::Result<Page<serde_json::Value>> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Query {
            page_no: u64,
            page_size: u64,
        }
        let response: ApiResponse<Page<serde_json::Value>> = self
            .http_client
            .get_with_query("/v3/auth/permission/list", &Query { page_no, page_size })
            .await?;
        Ok(response.data)
    }

    /// Add a permission
    pub async fn permission_create(
        &self,
        role: &str,
        resource: &str,
        action: &str,
    ) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        struct Form<'a> {
            role: &'a str,
            resource: &'a str,
            action: &'a str,
        }
        let response: ApiResponse<OkOrBool> = self
            .http_client
            .post_form(
                "/v3/auth/permission",
                &Form {
                    role,
                    resource,
                    action,
                },
            )
            .await?;
        Ok(response.data.0)
    }

    /// Remove a permission
    pub async fn permission_delete(
        &self,
        role: &str,
        resource: &str,
        action: &str,
    ) -> anyhow::Result<bool> {
        #[derive(Serialize)]
        struct Query<'a> {
            role: &'a str,
            resource: &'a str,
            action: &'a str,
        }
        let response: ApiResponse<OkOrBool> = self
            .http_client
            .delete_with_query(
                "/v3/auth/permission",
                &Query {
                    role,
                    resource,
                    action,
                },
            )
            .await?;
        Ok(response.data.0)
    }
}

/// Normalize the two `/v3/admin/ns/health/checkers` wire shapes: batata emits
/// an array of `{name, description}` objects, upstream 3.3.x emits a map keyed
/// by checker type with a nested config object.
fn normalize_health_checkers(data: serde_json::Value) -> Vec<serde_json::Value> {
    match data {
        serde_json::Value::Array(items) => items,
        serde_json::Value::Object(map) => map
            .into_iter()
            .map(|(name, config)| {
                let mut entry = serde_json::Map::new();
                entry.insert("name".to_string(), serde_json::Value::String(name));
                match config {
                    serde_json::Value::Object(cfg) => entry.extend(cfg),
                    other => {
                        entry.insert("config".to_string(), other);
                    }
                }
                serde_json::Value::Object(entry)
            })
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::HttpClientConfig;

    #[test]
    fn test_api_client_creation() {
        let config = HttpClientConfig::new("http://localhost:8848");
        let http_client = BatataHttpClient::new_without_auth(config).unwrap();
        let _api_client = BatataApiClient::new(http_client);
    }

    #[test]
    fn health_checkers_normalizes_upstream_map_and_keeps_batata_array() {
        let upstream = serde_json::json!({
            "TCP": {},
            "HTTP": {"expectedResponseCode": 200, "path": ""}
        });
        let normalized = normalize_health_checkers(upstream);
        assert_eq!(normalized.len(), 2);
        assert!(normalized.iter().any(|c| c["name"] == "TCP"));
        assert!(
            normalized
                .iter()
                .any(|c| c["name"] == "HTTP" && c["expectedResponseCode"] == 200)
        );

        let batata = serde_json::json!([{"name": "TCP", "description": "TCP check"}]);
        let normalized = normalize_health_checkers(batata.clone());
        assert_eq!(normalized, batata.as_array().unwrap().clone());
    }
}
