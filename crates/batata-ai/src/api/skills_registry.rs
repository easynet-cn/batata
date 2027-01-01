//! Skills Registry HTTP API — .well-known skill discovery for CLI tools
//!
//! Public endpoints (no authentication required) mounted at `/registry`:
//!
//! - `GET /registry/{namespace_id}/.well-known/skills/index.json`
//! - `GET /registry/{namespace_id}/.well-known/agent-skills/index.json`
//! - `GET /registry/{namespace_id}/api/search`
//! - `GET /registry/{namespace_id}/.well-known/skills/{skill_name}/SKILL.md`
//! - `GET /registry/{namespace_id}/.well-known/agent-skills/{skill_name}/SKILL.md`
//! - `GET /registry/{namespace_id}/.well-known/skills/{skill_name}/{path}`
//! - `GET /registry/{namespace_id}/.well-known/agent-skills/{skill_name}/{path}`

use std::sync::Arc;

use actix_web::{HttpRequest, HttpResponse, get, web};
use serde::{Deserialize, Serialize};
use tracing::debug;

use batata_common::DEFAULT_NAMESPACE_ID;

use batata_common::SkillService;
use batata_common::model::ai::skill::Skill;

// ============================================================================
// Response models
// ============================================================================

/// Upstream `NacosSkillsRegistryService.SCHEMA_0_2`.
const SCHEMA_0_2: &str = "https://schemas.agentskills.io/discovery/0.2.0/schema.json";

/// Response for `.well-known/{agent-,}skills/index.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WellKnownSkillsIndex {
    /// Only emitted for v0.2 `.well-known/agent-skills/index.json`.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// All exportable skill entries in the namespace.
    pub skills: Vec<WellKnownSkillEntry>,
}

/// Single skill entry in the index (`WellKnownSkillEntry.java`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WellKnownSkillEntry {
    /// Skill name (identifier).
    pub name: String,
    /// `"skill-md"` or `"archive"` (v0.2 only).
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub entry_type: Option<String>,
    /// Optional human-readable description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Relative URL of the skill markdown or archive (v0.2 only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// `sha256:<hex>` digest of the markdown or archive (v0.2 only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    /// Resolved latest online version (v0.2 only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Names of files exposed by the skill (v0.1 legacy index only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

/// Response for `/api/search`
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillsSearchResponse {
    /// Matching skills.
    pub skills: Vec<SkillsSearchItem>,
}

/// Single skill in search results
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillsSearchItem {
    /// Skill id in `namespace/name` form.
    pub id: String,
    /// Skill name (identifier).
    pub name: String,
    /// Optional human-readable description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Number of installs (currently always `0`).
    pub installs: i64,
    /// Source URL pointing back to this registry.
    pub source: String,
}

// ============================================================================
// Query parameters
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
/// Query parameters for the `/api/search` endpoint.
pub struct SearchQuery {
    /// Optional search keyword.
    #[serde(default)]
    pub q: Option<String>,
    /// Maximum number of results (capped at 100 by the handler).
    #[serde(default = "default_search_limit")]
    pub limit: u64,
}

fn default_search_limit() -> u64 {
    20
}

// ============================================================================
// Helper functions
// ============================================================================

fn normalize_namespace(ns: &str) -> &str {
    if ns.is_empty() {
        DEFAULT_NAMESPACE_ID
    } else {
        ns
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("sha256:{}", const_hex::encode(Sha256::digest(bytes)))
}

/// Extended-timestamp extra field emitted by Java `ZipOutputStream` for
/// `ZipEntry.setTime(0L)`: header id `0x5455`, size 5, flags 1, mtime 0.
const JAVA_ZIP_UT_EXTRA: &[u8] = &[0x55, 0x54, 0x05, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00];

/// Deterministic ZIP bytes byte-for-byte compatible with upstream
/// `NacosSkillsRegistryService.toArchiveBytes` (Java `ZipOutputStream` with
/// `STABLE_ZIP_ENTRY_TIME = 0L`, UTF-8 + data-descriptor flags, zlib deflate).
fn stable_archive_bytes(skill_md: &[u8], resources: &[(&str, &str)]) -> anyhow::Result<Vec<u8>> {
    use std::io::Write;

    let mut entries = vec![("SKILL.md", skill_md)];
    entries.extend(resources.iter().map(|(p, c)| (*p, c.as_bytes())));
    let mut out = Vec::new();
    let mut central = Vec::new();
    for &(path, content) in &entries {
        let name = path.as_bytes();
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(content)?;
        let compressed = encoder.finish()?;
        let crc = crc32fast::hash(content);
        let offset = out.len() as u32;

        // Local file header (crc/sizes zeroed; values go in the data descriptor).
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0x0808u16.to_le_bytes()); // data descriptor + UTF-8
        out.extend_from_slice(&8u16.to_le_bytes()); // DEFLATED
        out.extend_from_slice(&0u16.to_le_bytes()); // time
        out.extend_from_slice(&0x0021u16.to_le_bytes()); // date: 1980-01-01
        out.extend_from_slice(&0u32.to_le_bytes()); // crc
        out.extend_from_slice(&0u32.to_le_bytes()); // compressed size
        out.extend_from_slice(&0u32.to_le_bytes()); // uncompressed size
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&(JAVA_ZIP_UT_EXTRA.len() as u16).to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(JAVA_ZIP_UT_EXTRA);
        out.extend_from_slice(&compressed);
        // Data descriptor.
        out.extend_from_slice(&0x0807_4b50u32.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&(content.len() as u32).to_le_bytes());

        // Central directory header.
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0x0808u16.to_le_bytes());
        central.extend_from_slice(&8u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x0021u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        central.extend_from_slice(&(content.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&(JAVA_ZIP_UT_EXTRA.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk start
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name);
        central.extend_from_slice(JAVA_ZIP_UT_EXTRA);
    }
    let central_offset = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk
    out.extend_from_slice(&0u16.to_le_bytes()); // cd disk
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    Ok(out)
}

fn build_exportable_files(skill: &Skill) -> Option<Vec<(String, String)>> {
    let mut files = vec![("SKILL.md".to_string(), skill.skill_md.clone()?)];
    let mut resources: Vec<(String, String)> = skill
        .resource
        .values()
        .filter_map(|resource| {
            let path = if resource.resource_type.is_empty() {
                resource.name.clone()
            } else {
                format!("{}/{}", resource.resource_type, resource.name)
            };
            let content = resource.content.clone()?;
            let ext = resource
                .name
                .rsplit('.')
                .next()
                .unwrap_or("")
                .to_lowercase();
            if [
                "ttf", "otf", "woff", "woff2", "eot", "png", "jpg", "jpeg", "gif", "webp", "ico",
                "cur", "pdf", "bin",
            ]
            .contains(&ext.as_str())
                || resource.metadata.get("encoding").map(String::as_str) == Some("base64")
            {
                return None;
            }
            Some((path, content))
        })
        .collect();
    resources.sort_by(|a, b| a.0.cmp(&b.0));
    files.extend(resources);
    Some(files)
}

/// Build the deterministic export archive advertised by the v0.2
/// `.well-known/agent-skills/index.json` entry (`{skill_name}.zip`).
async fn resolve_skill_archive(
    skill_service: &dyn SkillService,
    namespace_id: &str,
    skill_name: &str,
) -> Result<Option<Vec<u8>>, actix_web::Error> {
    let page = skill_service
        .list_skills(namespace_id, None, None, None, 1, u64::MAX, None)
        .await
        .map_err(actix_web::error::ErrorInternalServerError)?;
    let Some(summary) = page.page_items.iter().find(|s| {
        s.name == skill_name
            && s.enable
            && s.scope
                .as_deref()
                .is_some_and(|scope| scope.eq_ignore_ascii_case("PUBLIC"))
            && s.online_cnt > 0
            && s.description.as_deref().is_some_and(|d| !d.is_empty())
    }) else {
        return Ok(None);
    };
    let Some(version) = summary.labels.get("latest").filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let Ok(Some(skill)) = skill_service
        .query_skill_for_discovery(
            &summary.namespace_id,
            &summary.name,
            Some(version),
            None,
            None,
        )
        .await
    else {
        return Ok(None);
    };
    let Some(files) = build_exportable_files(&skill) else {
        return Ok(None);
    };
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_str()))
        .collect();
    stable_archive_bytes(files[0].1.as_bytes(), &refs[1..])
        .map(Some)
        .map_err(actix_web::error::ErrorInternalServerError)
}

/// Build the well-known index, mirroring upstream
/// `NacosSkillsRegistryService.buildIndex` for v0.1 (legacy) and v0.2 (CLI).
async fn build_skills_index(
    skill_service: &dyn SkillService,
    namespace_id: &str,
    v0_2: bool,
) -> Result<WellKnownSkillsIndex, actix_web::Error> {
    // List all skills (no limit, get everything for registry index).
    let page = skill_service
        .list_skills(namespace_id, None, None, None, 1, u64::MAX, None)
        .await
        .map_err(actix_web::error::ErrorInternalServerError)?;

    let mut names: Vec<String> = page
        .page_items
        .iter()
        .filter(|s| {
            s.enable
                && s.scope
                    .as_deref()
                    .is_some_and(|scope| scope.eq_ignore_ascii_case("PUBLIC"))
                && s.online_cnt > 0
                && !s.name.is_empty()
                && s.description.as_deref().is_some_and(|d| !d.is_empty())
        })
        .map(|s| s.name.clone())
        .collect();
    names.sort();

    let mut entries = Vec::new();
    for name in names {
        let summary = match page.page_items.iter().find(|s| s.name == name) {
            Some(s) => s,
            None => continue,
        };
        let version = match summary.labels.get("latest") {
            Some(v) if !v.is_empty() => v.clone(),
            _ => continue,
        };
        let skill = match skill_service
            .query_skill_for_discovery(
                &summary.namespace_id,
                &summary.name,
                Some(&version),
                None,
                None,
            )
            .await
        {
            Ok(Some(s)) => s,
            _ => continue,
        };
        let Some(files) = build_exportable_files(&skill) else {
            continue;
        };
        let (description, file_names): (Option<String>, Vec<String>) = (
            skill.description.clone(),
            files.iter().map(|(p, _)| p.clone()).collect(),
        );

        let entry = if v0_2 {
            let (entry_type, url, digest) = if file_names.len() == 1 && file_names[0] == "SKILL.md"
            {
                (
                    "skill-md",
                    format!("{}/SKILL.md", summary.name),
                    sha256_hex(files[0].1.as_bytes()),
                )
            } else {
                let refs: Vec<(&str, &str)> = files
                    .iter()
                    .map(|(p, c)| (p.as_str(), c.as_str()))
                    .collect();
                let bytes = stable_archive_bytes(files[0].1.as_bytes(), &refs[1..])
                    .map_err(actix_web::error::ErrorInternalServerError)?;
                (
                    "archive",
                    format!("{}.zip", summary.name),
                    sha256_hex(&bytes),
                )
            };
            WellKnownSkillEntry {
                name: skill.name.clone(),
                entry_type: Some(entry_type.to_string()),
                description,
                url: Some(url),
                digest: Some(digest),
                version: Some(version),
                files: Vec::new(),
            }
        } else {
            WellKnownSkillEntry {
                name: skill.name.clone(),
                description,
                files: file_names,
                ..Default::default()
            }
        };
        entries.push(entry);
    }

    Ok(WellKnownSkillsIndex {
        schema: v0_2.then(|| SCHEMA_0_2.to_string()),
        skills: entries,
    })
}

/// Resolve a file's content from the latest online version of a skill.
///
/// Returns `None` if the skill or file is not found.
async fn resolve_skill_file(
    skill_service: &dyn SkillService,
    namespace_id: &str,
    skill_name: &str,
    file_name: &str,
) -> Result<Option<String>, actix_web::Error> {
    let skill = skill_service
        .query_skill_for_discovery(namespace_id, skill_name, None, None, None)
        .await
        .map_err(actix_web::error::ErrorInternalServerError)?;

    let skill = match skill {
        Some(s) => s,
        None => return Ok(None),
    };

    // Check SKILL.md first
    if file_name == "SKILL.md" {
        return Ok(skill.skill_md);
    }

    // Upstream `NacosSkillsRegistryService.buildRelativePath`:
    // `{type}/{name}` when type is set, otherwise `{name}`.
    for resource in skill.resource.values() {
        let relative = if resource.resource_type.trim().is_empty() {
            resource.name.clone()
        } else {
            format!("{}/{}", resource.resource_type, resource.name)
        };
        if relative == file_name || resource.name == file_name {
            return Ok(resource.content.clone());
        }
    }

    Ok(None)
}

/// Upstream `SkillsRegistryController.buildSourceBaseUrl`.
fn build_source_url(req: &HttpRequest, namespace_id: &str) -> String {
    let conn_info = req.connection_info();
    format!(
        "{}://{}/registry/{}",
        conn_info.scheme(),
        conn_info.host(),
        namespace_id
    )
}

// ============================================================================
// Handlers — .well-known/skills (primary paths)
// ============================================================================

/// GET /registry/{namespace_id}/.well-known/skills/index.json
#[get("/{namespace_id}/.well-known/skills/index.json")]
async fn skills_index(
    path: web::Path<String>,
    skill_service: web::Data<Arc<dyn SkillService>>,
) -> HttpResponse {
    let raw_ns = path.into_inner();
    let namespace_id = normalize_namespace(&raw_ns);
    debug!(namespace_id, "Skills registry: index.json requested");

    match build_skills_index(skill_service.get_ref().as_ref(), namespace_id, false).await {
        Ok(index) => HttpResponse::Ok().json(index),
        Err(e) => {
            HttpResponse::InternalServerError().body(format!("Failed to build skills index: {}", e))
        }
    }
}

/// GET /registry/{namespace_id}/.well-known/skills/{skill_name}/SKILL.md
#[get("/{namespace_id}/.well-known/skills/{skill_name}/SKILL.md")]
async fn skills_skill_md(
    path: web::Path<(String, String)>,
    skill_service: web::Data<Arc<dyn SkillService>>,
) -> HttpResponse {
    let (namespace_id, skill_name) = path.into_inner();
    let namespace_id = normalize_namespace(&namespace_id);
    debug!(
        namespace_id,
        skill_name, "Skills registry: SKILL.md requested"
    );

    match resolve_skill_file(
        skill_service.get_ref().as_ref(),
        namespace_id,
        &skill_name,
        "SKILL.md",
    )
    .await
    {
        Ok(Some(content)) => HttpResponse::Ok()
            .content_type("text/plain; charset=utf-8")
            .body(content),
        Ok(None) => HttpResponse::NotFound().body("SKILL.md not found"),
        Err(e) => HttpResponse::InternalServerError().body(format!("Error: {}", e)),
    }
}

/// GET /registry/{namespace_id}/.well-known/skills/{skill_name}/{path:.*}
#[get("/{namespace_id}/.well-known/skills/{skill_name}/{path:.*}")]
async fn skills_file(
    path: web::Path<(String, String, String)>,
    skill_service: web::Data<Arc<dyn SkillService>>,
) -> HttpResponse {
    let (namespace_id, skill_name, file_path) = path.into_inner();
    let namespace_id = normalize_namespace(&namespace_id);
    debug!(
        namespace_id,
        skill_name, file_path, "Skills registry: file requested"
    );

    match resolve_skill_file(
        skill_service.get_ref().as_ref(),
        namespace_id,
        &skill_name,
        &file_path,
    )
    .await
    {
        Ok(Some(content)) => HttpResponse::Ok()
            .content_type("text/plain; charset=utf-8")
            .body(content),
        Ok(None) => HttpResponse::NotFound().body(format!("File '{}' not found", file_path)),
        Err(e) => HttpResponse::InternalServerError().body(format!("Error: {}", e)),
    }
}

// ============================================================================
// Handlers — .well-known/agent-skills (alias paths)
// ============================================================================

/// GET /registry/{namespace_id}/.well-known/agent-skills/index.json
#[get("/{namespace_id}/.well-known/agent-skills/index.json")]
async fn agent_skills_index(
    path: web::Path<String>,
    skill_service: web::Data<Arc<dyn SkillService>>,
) -> HttpResponse {
    let raw_ns = path.into_inner();
    let namespace_id = normalize_namespace(&raw_ns);
    debug!(
        namespace_id,
        "Skills registry: agent-skills index.json requested"
    );

    match build_skills_index(skill_service.get_ref().as_ref(), namespace_id, true).await {
        Ok(index) => HttpResponse::Ok().json(index),
        Err(e) => {
            HttpResponse::InternalServerError().body(format!("Failed to build skills index: {}", e))
        }
    }
}

/// GET /registry/{namespace_id}/.well-known/agent-skills/{skill_name}/SKILL.md
#[get("/{namespace_id}/.well-known/agent-skills/{skill_name}/SKILL.md")]
async fn agent_skills_skill_md(
    path: web::Path<(String, String)>,
    skill_service: web::Data<Arc<dyn SkillService>>,
) -> HttpResponse {
    let (namespace_id, skill_name) = path.into_inner();
    let namespace_id = normalize_namespace(&namespace_id);
    debug!(
        namespace_id,
        skill_name, "Skills registry: agent-skills SKILL.md requested"
    );

    match resolve_skill_file(
        skill_service.get_ref().as_ref(),
        namespace_id,
        &skill_name,
        "SKILL.md",
    )
    .await
    {
        Ok(Some(content)) => HttpResponse::Ok()
            .content_type("text/plain; charset=utf-8")
            .body(content),
        Ok(None) => HttpResponse::NotFound().body("SKILL.md not found"),
        Err(e) => HttpResponse::InternalServerError().body(format!("Error: {}", e)),
    }
}

/// GET /registry/{namespace_id}/.well-known/agent-skills/{skill_name}/{path:.*}
#[get("/{namespace_id}/.well-known/agent-skills/{skill_name}/{path:.*}")]
async fn agent_skills_file(
    path: web::Path<(String, String, String)>,
    skill_service: web::Data<Arc<dyn SkillService>>,
) -> HttpResponse {
    let (namespace_id, skill_name, file_path) = path.into_inner();
    let namespace_id = normalize_namespace(&namespace_id);
    debug!(
        namespace_id,
        skill_name, file_path, "Skills registry: agent-skills file requested"
    );

    match resolve_skill_file(
        skill_service.get_ref().as_ref(),
        namespace_id,
        &skill_name,
        &file_path,
    )
    .await
    {
        Ok(Some(content)) => HttpResponse::Ok()
            .content_type("text/plain; charset=utf-8")
            .body(content),
        Ok(None) => HttpResponse::NotFound().body(format!("File '{}' not found", file_path)),
        Err(e) => HttpResponse::InternalServerError().body(format!("Error: {}", e)),
    }
}

// ============================================================================
// Handler — search API
// ============================================================================

/// GET /registry/{namespace_id}/api/search
#[get("/{namespace_id}/api/search")]
async fn search_skills(
    req: HttpRequest,
    path: web::Path<String>,
    query: web::Query<SearchQuery>,
    skill_service: web::Data<Arc<dyn SkillService>>,
) -> HttpResponse {
    let raw_ns = path.into_inner();
    let namespace_id = normalize_namespace(&raw_ns);
    let keyword = query.q.as_deref();
    let limit = query.limit.min(100); // Cap at 100 to prevent abuse
    debug!(
        namespace_id,
        ?keyword,
        limit,
        "Skills registry: search requested"
    );

    let page = match skill_service
        .search_skills(namespace_id, keyword, 1, limit, None)
        .await
    {
        Ok(p) => p,
        Err(e) => {
            return HttpResponse::InternalServerError()
                .body(format!("Failed to search skills: {}", e));
        }
    };

    let skills: Vec<SkillsSearchItem> = page
        .page_items
        .iter()
        .map(|info| {
            let source = build_source_url(&req, namespace_id);
            SkillsSearchItem {
                id: format!("{}:{}", info.namespace_id, info.name),
                name: info.name.clone(),
                description: info.description.clone(),
                installs: 0, // SkillBasicInfo does not carry download_count; default to 0
                source,
            }
        })
        .collect();

    HttpResponse::Ok().json(SkillsSearchResponse { skills })
}

/// GET /registry/{namespace_id}/.well-known/skills/{skill_name}.zip
#[get("/{namespace_id}/.well-known/skills/{skill_name}.zip")]
async fn skills_zip(
    path: web::Path<(String, String)>,
    skill_service: web::Data<Arc<dyn SkillService>>,
) -> HttpResponse {
    zip_response(skill_service.get_ref().as_ref(), &path.0, &path.1).await
}

/// GET /registry/{namespace_id}/.well-known/agent-skills/{skill_name}.zip
#[get("/{namespace_id}/.well-known/agent-skills/{skill_name}.zip")]
async fn agent_skills_zip(
    path: web::Path<(String, String)>,
    skill_service: web::Data<Arc<dyn SkillService>>,
) -> HttpResponse {
    zip_response(skill_service.get_ref().as_ref(), &path.0, &path.1).await
}

async fn zip_response(
    skill_service: &dyn SkillService,
    namespace_id: &str,
    skill_name: &str,
) -> HttpResponse {
    let namespace_id = normalize_namespace(namespace_id);
    match resolve_skill_archive(skill_service, namespace_id, skill_name).await {
        Ok(Some(bytes)) => HttpResponse::Ok()
            .content_type("application/zip")
            .insert_header((
                actix_web::http::header::CONTENT_DISPOSITION,
                format!("attachment;filename={skill_name}.zip"),
            ))
            .body(bytes),
        Ok(None) => HttpResponse::NotFound().body(format!("Archive '{skill_name}.zip' not found")),
        Err(e) => HttpResponse::InternalServerError().body(format!("Error: {}", e)),
    }
}

// ============================================================================
// Route configuration
// ============================================================================

/// Configure skills registry routes mounted at `/registry`.
///
/// These endpoints are public (no authentication) and intended for CLI tools
/// and other automated consumers that need to discover available skills.
pub fn registry_routes() -> actix_web::Scope {
    web::scope("/registry")
        // Primary .well-known/skills paths
        .service(skills_index)
        .service(skills_skill_md)
        .service(skills_zip)
        .service(skills_file)
        // Alias .well-known/agent-skills paths
        .service(agent_skills_index)
        .service(agent_skills_skill_md)
        .service(agent_skills_zip)
        .service(agent_skills_file)
        // Search API
        .service(search_skills)
}

#[cfg(test)]
mod archive_tests {
    use super::*;

    #[test]
    fn stable_archive_matches_upstream_java_zip_digest() {
        let md = b"---\nname: ab-compat-zip-skill\ndescription: A/B deterministic ZIP-uploaded skill\nversion: 1.0.0\n---\n# ZIP Skill\nDeterministic body with a nested resource.\n";
        let resources: &[(&str, &str)] = &[("scripts/run.sh", "#!/bin/sh\necho ab-compat-skill\n")];
        let bytes = stable_archive_bytes(md, resources).unwrap();
        assert_eq!(
            sha256_hex(&bytes),
            "sha256:03296eec62cfd5adc2e55ed538a090e7b976adfe3d721677f7c4878dc69396e9"
        );
    }
}
