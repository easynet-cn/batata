//! Skill ZIP parsing and generation utilities
//!
//! Handles parsing skills from ZIP archives and generating ZIP archives from skills.
//! ZIP structure: `skillName/{SKILL.md, resources...}` with multi-level folder support.

use std::collections::HashMap;
use std::io::{Cursor, Read, Write};

use zip::write::SimpleFileOptions;

use super::skill::{Skill, SkillResource};

/// Max decompressed ZIP size: 50 MB
const MAX_TOTAL_UNCOMPRESSED_BYTES: u64 = 50 * 1024 * 1024;

/// Max ZIP entries
const MAX_ZIP_ENTRIES: usize = 500;

/// Max upload ZIP size: 10 MB
pub const MAX_UPLOAD_ZIP_BYTES: usize = 10 * 1024 * 1024;

/// Binary file extensions (stored as base64)
const BINARY_EXTENSIONS: &[&str] = &[
    "ttf", "otf", "woff", "woff2", "eot", "png", "jpg", "jpeg", "gif", "webp", "ico", "cur", "pdf",
    "bin",
];

/// Parse a Skill from ZIP bytes.
/// Read and validate every file in a ZIP archive.
///
/// Shared by the single- and multi-skill parsers so both inherit the same
/// limits: ZIP magic header, upload size, entry count, path traversal and
/// total decompressed size.
fn read_zip_entries(zip_bytes: &[u8]) -> anyhow::Result<HashMap<String, Vec<u8>>> {
    if zip_bytes.len() < 30 {
        anyhow::bail!("Invalid ZIP: too small");
    }

    // Check ZIP magic header: PK\x03\x04
    if zip_bytes[0] != b'P' || zip_bytes[1] != b'K' || zip_bytes[2] != 3 || zip_bytes[3] != 4 {
        anyhow::bail!("Invalid ZIP: bad magic header");
    }

    if zip_bytes.len() > MAX_UPLOAD_ZIP_BYTES {
        anyhow::bail!(
            "ZIP file too large: {} bytes (max {} bytes)",
            zip_bytes.len(),
            MAX_UPLOAD_ZIP_BYTES
        );
    }

    let cursor = Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(cursor)?;

    if archive.len() > MAX_ZIP_ENTRIES {
        anyhow::bail!(
            "ZIP has too many entries: {} (max {})",
            archive.len(),
            MAX_ZIP_ENTRIES
        );
    }

    let mut entries: HashMap<String, Vec<u8>> = HashMap::new();
    let mut total_size: u64 = 0;

    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        // Since zip 9 the entry name is a `Result`: it fails when the raw name
        // cannot be decoded (invalid UTF-8 without the `cp437` feature). Such an
        // entry cannot be validated by name, so reject the archive instead of
        // guessing.
        let name = file.name()?.to_string();

        // Skip directories and macOS metadata
        if file.is_dir() || is_macos_metadata(&name) {
            continue;
        }

        // Path traversal prevention
        validate_path_safety(&name)?;

        let mut content = Vec::new();

        file.read_to_end(&mut content)?;

        total_size += content.len() as u64;

        if total_size > MAX_TOTAL_UNCOMPRESSED_BYTES {
            anyhow::bail!("ZIP decompressed size exceeds limit");
        }

        entries.insert(name, content);
    }

    Ok(entries)
}

/// Parse a Skill from ZIP bytes.
///
/// Returns the first skill found. Use [`parse_skills_from_zip`] when the
/// archive may hold several skills.
pub fn parse_skill_from_zip(zip_bytes: &[u8], namespace_id: &str) -> anyhow::Result<Skill> {
    let entries = read_zip_entries(zip_bytes)?;

    // Find SKILL.md
    let skill_md_key = entries
        .keys()
        .find(|k| k == &"SKILL.md" || k.ends_with("/SKILL.md"))
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("ZIP does not contain SKILL.md"))?;

    // Determine the skill root prefix (e.g., "skillName/" or empty)
    let root_prefix = if skill_md_key.contains('/') {
        let idx = skill_md_key.find('/').unwrap();
        skill_md_key[..=idx].to_string()
    } else {
        String::new()
    };

    skill_from_entries(&entries, &root_prefix, &skill_md_key, namespace_id)
}

/// Build one skill from the entries under `root_prefix`, using `skill_md_key`
/// as its SKILL.md.
///
/// Shared by the single- and multi-skill parsers.
fn skill_from_entries(
    entries: &HashMap<String, Vec<u8>>,
    root_prefix: &str,
    skill_md_key: &str,
    namespace_id: &str,
) -> anyhow::Result<Skill> {
    let skill_md_bytes = entries
        .get(skill_md_key)
        .ok_or_else(|| anyhow::anyhow!("ZIP does not contain SKILL.md"))?;
    let skill_md_content = strip_bom(&String::from_utf8_lossy(skill_md_bytes));

    // Parse YAML front matter
    let (front_matter, _body) = parse_yaml_front_matter(&skill_md_content);

    let name = front_matter
        .get("name")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("SKILL.md missing required 'name' field in front matter"))?
        .trim()
        .to_string();

    let description = front_matter.get("description").cloned();

    // Parse resources belonging to this skill only. Upstream
    // `SkillZipParser.filterEntriesByPrefix` scopes every resource to the
    // SKILL.md directory, so sibling folders never leak into a skill.
    let mut resources = HashMap::new();

    for (path, content) in entries {
        let relative: &str = if !root_prefix.is_empty() {
            if !path.starts_with(root_prefix) {
                continue;
            }
            &path[root_prefix.len()..]
        } else {
            path.as_str()
        };

        if relative.is_empty() || relative == "SKILL.md" {
            continue;
        }

        // Determine type and name from path
        let (res_type, res_name) = if let Some(last_slash) = relative.rfind('/') {
            (
                relative[..last_slash].to_string(),
                relative[last_slash + 1..].to_string(),
            )
        } else {
            (String::new(), relative.to_string())
        };

        let ext = res_name.rsplit('.').next().unwrap_or("");
        let is_binary = BINARY_EXTENSIONS.contains(&ext.to_lowercase().as_str());

        let (content_str, metadata) = if is_binary {
            use base64::Engine;
            let encoded = base64::engine::general_purpose::STANDARD.encode(content);
            let mut meta = HashMap::new();
            meta.insert("encoding".to_string(), "base64".to_string());
            (encoded, meta)
        } else {
            (String::from_utf8_lossy(content).to_string(), HashMap::new())
        };

        let resource = SkillResource {
            name: res_name,
            resource_type: res_type,
            content: Some(content_str),
            metadata,
        };

        resources.insert(resource.resource_identifier(), resource);
    }

    Ok(Skill {
        namespace_id: namespace_id.to_string(),
        name,
        description,
        skill_md: Some(skill_md_content),
        resource: resources,
    })
}

/// One skill candidate found in a multi-skill ZIP.
#[derive(Debug, Clone)]
pub struct SkillZipEntry {
    /// Directory prefix reported upstream as `entryPath` (`""` for a root SKILL.md).
    pub entry_path: String,
    /// Folder name reported upstream in batch failures (`"unknown"` when no SKILL.md exists).
    pub folder: String,
    /// The parsed skill, when the directory held a usable SKILL.md.
    pub skill: Option<Skill>,
    /// Why the directory could not be parsed, when it could not.
    pub error: Option<String>,
    /// Upstream `ParseFailureType.NOT_A_SKILL` (a peer directory without SKILL.md).
    pub not_a_skill: bool,
}

/// Directory prefix of a `SKILL.md` entry, ending with `/` (`""` for root).
fn skill_prefix(skill_md_path: &str) -> String {
    match skill_md_path.rfind('/') {
        Some(idx) => skill_md_path[..=idx].to_string(),
        None => String::new(),
    }
}

/// Final directory name of a trailing-slash prefix.
fn folder_of(prefix: &str) -> String {
    let trimmed = prefix.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(idx) => trimmed[idx + 1..].to_string(),
        None => trimmed.to_string(),
    }
}

/// Upstream `SkillZipParser.isIgnorableDirectory`.
fn is_ignorable_directory(folder: &str) -> bool {
    folder.starts_with('.') || folder == "__MACOSX" || folder == "node_modules"
}

/// Upstream `SkillZipParser.extractPrefixAtDepth`: first `depth` directory
/// segments of `path`, returned as `(prefix, folder)`.
fn extract_prefix_at_depth(path: &str, depth: usize) -> Option<(String, String)> {
    if depth == 0 {
        return None;
    }
    let mut slashes = 0;
    for (idx, ch) in path.char_indices() {
        if ch == '/' {
            slashes += 1;
            if slashes == depth {
                let prefix = path[..=idx].to_string();
                let folder = path[..idx].rsplit('/').next().unwrap_or("").to_string();
                return Some((prefix, folder));
            }
        }
    }
    None
}

/// Parse every skill contained in a ZIP archive, mirroring upstream
/// `SkillZipParser.parseMultipleSkillsFromZip`.
///
/// A root `SKILL.md` marks a single-skill package (nested SKILL.md files are
/// ordinary resources); otherwise one-level skill folders are parsed and peer
/// folders without a SKILL.md are reported as `NOT_A_SKILL` failures.
///
/// Archive-level limits (size, entry count, traversal) are the same as
/// [`parse_skill_from_zip`]; an archive that fails them yields an `Err` rather
/// than a list of failed entries.
pub fn parse_skills_from_zip(
    zip_bytes: &[u8],
    namespace_id: &str,
) -> anyhow::Result<Vec<SkillZipEntry>> {
    let entries = read_zip_entries(zip_bytes)?;

    let mut all_skill_md: Vec<String> = entries
        .keys()
        .filter(|k| *k == "SKILL.md" || k.ends_with("/SKILL.md"))
        .cloned()
        .collect();
    all_skill_md.sort();

    if all_skill_md.is_empty() {
        return Ok(vec![SkillZipEntry {
            entry_path: String::new(),
            folder: "unknown".to_string(),
            skill: None,
            error: Some("SKILL.md file not found in zip".to_string()),
            not_a_skill: true,
        }]);
    }

    // Root SKILL.md wins: the archive is one skill package, not a batch.
    if entries.contains_key("SKILL.md") {
        let skill = skill_from_entries(&entries, "", "SKILL.md", namespace_id)?;
        return Ok(vec![SkillZipEntry {
            entry_path: String::new(),
            folder: String::new(),
            skill: Some(skill),
            error: None,
            not_a_skill: false,
        }]);
    }

    let prefixes: Vec<String> = all_skill_md.iter().map(|k| skill_prefix(k)).collect();
    let skill_md_entries: Vec<String> = all_skill_md
        .iter()
        .filter(|key| {
            let prefix = skill_prefix(key);
            !prefixes.iter().any(|candidate| {
                candidate != &prefix && !candidate.is_empty() && prefix.starts_with(candidate)
            })
        })
        .cloned()
        .collect();

    let skill_depth = skill_md_entries
        .first()
        .map(|key| skill_prefix(key).matches('/').count())
        .unwrap_or(0);

    // Peer directories at the same depth with files but no SKILL.md.
    let mut non_skill_dirs: Vec<(String, String)> = Vec::new();
    for path in entries.keys() {
        let Some((dir, folder)) = extract_prefix_at_depth(path, skill_depth) else {
            continue;
        };
        if prefixes.contains(&dir) || non_skill_dirs.iter().any(|(_, seen)| seen == &dir) {
            continue;
        }
        if is_ignorable_directory(&folder) {
            continue;
        }
        non_skill_dirs.push((folder, dir));
    }
    non_skill_dirs.sort_by(|a, b| a.1.cmp(&b.1));

    let mut out = Vec::with_capacity(non_skill_dirs.len() + skill_md_entries.len());
    for (folder, dir) in non_skill_dirs {
        out.push(SkillZipEntry {
            entry_path: dir,
            folder,
            skill: None,
            error: Some("SKILL.md not found in this folder, skipped".to_string()),
            not_a_skill: true,
        });
    }

    for key in skill_md_entries {
        let prefix = skill_prefix(&key);
        let folder = folder_of(&prefix);
        match skill_from_entries(&entries, &prefix, &key, namespace_id) {
            Ok(skill) => out.push(SkillZipEntry {
                entry_path: prefix,
                folder,
                skill: Some(skill),
                error: None,
                not_a_skill: false,
            }),
            Err(e) => out.push(SkillZipEntry {
                entry_path: prefix,
                folder,
                skill: None,
                error: Some(e.to_string()),
                not_a_skill: false,
            }),
        }
    }

    Ok(out)
}

/// Convert a Skill to ZIP bytes.
pub fn skill_to_zip_bytes(skill: &Skill) -> anyhow::Result<Vec<u8>> {
    let buf = Vec::new();
    let cursor = Cursor::new(buf);
    let mut zip = zip::ZipWriter::new(cursor);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

    let prefix = &skill.name;

    // Write SKILL.md
    if let Some(ref md) = skill.skill_md {
        let path = format!("{}/SKILL.md", prefix);
        zip.start_file(&path, options)?;
        zip.write_all(md.as_bytes())?;
    }

    // Write resources
    for res in skill.resource.values() {
        let path = if res.resource_type.is_empty() {
            format!("{}/{}", prefix, res.name)
        } else {
            format!("{}/{}/{}", prefix, res.resource_type, res.name)
        };

        validate_path_safety(&path)?;

        zip.start_file(&path, options)?;

        if let Some(ref content) = res.content {
            let bytes = resolve_resource_bytes(content, &res.metadata)?;
            zip.write_all(&bytes)?;
        }
    }

    let cursor = zip.finish()?;

    Ok(cursor.into_inner())
}

/// Resolve resource bytes (handles base64 encoded binary resources).
fn resolve_resource_bytes(
    content: &str,
    metadata: &HashMap<String, String>,
) -> anyhow::Result<Vec<u8>> {
    if metadata.get("encoding").map(|s| s.as_str()) == Some("base64") {
        use base64::Engine;
        Ok(base64::engine::general_purpose::STANDARD.decode(content)?)
    } else {
        Ok(content.as_bytes().to_vec())
    }
}

/// Parse YAML front matter from markdown content.
/// Returns (key-value map, body after front matter).
fn parse_yaml_front_matter(content: &str) -> (HashMap<String, String>, &str) {
    let mut map = HashMap::new();

    if !content.starts_with("---") {
        return (map, content);
    }

    // Find closing ---
    let after_first = &content[3..];
    let close_pos = after_first.find("\n---");
    let (yaml_block, body) = match close_pos {
        Some(pos) => {
            let yaml = &after_first[..pos];
            let rest_start = pos + 4; // skip \n---
            let body = if rest_start < after_first.len() {
                &after_first[rest_start..]
            } else {
                ""
            };
            (yaml, body)
        }
        None => return (map, content),
    };

    // Parse simple YAML key: value pairs
    let mut current_parent: Option<String> = None;

    for line in yaml_block.lines() {
        let trimmed = line.trim();

        // Skip empty lines and comments
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        if let Some(colon_pos) = trimmed.find(':') {
            let key = trimmed[..colon_pos].trim();
            let value = trimmed[colon_pos + 1..].trim();

            // Check for nested block (key with no value, next lines indented)
            if value.is_empty() {
                current_parent = Some(key.to_string());
                continue;
            }

            let unquoted = unquote_yaml_value(value);

            if line.starts_with(' ') || line.starts_with('\t') {
                // Indented: child of current parent
                if let Some(ref parent) = current_parent {
                    map.insert(format!("{}.{}", parent, key), unquoted);
                }
            } else {
                current_parent = None;

                map.insert(key.to_string(), unquoted);
            }
        }
    }

    (map, body)
}

/// Unquote a YAML scalar value (handles double and single quotes).
fn unquote_yaml_value(value: &str) -> String {
    if value.starts_with('"') && value.ends_with('"') && value.len() >= 2 {
        let inner = &value[1..value.len() - 1];

        inner.replace("\\\\", "\\").replace("\\\"", "\"")
    } else if value.starts_with('\'') && value.ends_with('\'') && value.len() >= 2 {
        let inner = &value[1..value.len() - 1];

        inner.replace("''", "'")
    } else {
        value.to_string()
    }
}

/// Validate path safety (prevent path traversal).
fn validate_path_safety(path: &str) -> anyhow::Result<()> {
    if path.contains("..") {
        anyhow::bail!("Path traversal detected in ZIP entry: {}", path);
    }
    if path.starts_with('/') || path.starts_with('\\') {
        anyhow::bail!("Absolute path detected in ZIP entry: {}", path);
    }

    Ok(())
}

/// Check if a ZIP entry is macOS metadata.
fn is_macos_metadata(name: &str) -> bool {
    name.starts_with("__MACOSX/")
        || name.contains("/__MACOSX/")
        || name.rsplit('/').next().is_some_and(|f| f.starts_with("._"))
}

/// Strip UTF-8 BOM from string.
fn strip_bom(s: &str) -> String {
    s.strip_prefix('\u{FEFF}').unwrap_or(s).to_string()
}

/// Extract version from SKILL.md front matter.
pub fn extract_version_from_skill_md(skill: &Skill) -> Option<String> {
    let md = skill.skill_md.as_deref()?;
    let (fm, _) = parse_yaml_front_matter(md);

    fm.get("version")
        .or_else(|| fm.get("metadata.version"))
        .cloned()
}

/// Extract `version` from the skill's `_meta.json` resource, mirroring
/// upstream `SkillOperationServiceImpl.resolveVersionFromSkillMetaJson`.
pub fn extract_version_from_skill_meta_json(skill: &Skill) -> Option<String> {
    let meta = skill.resource.values().find(|r| r.name == "_meta.json")?;
    let content = meta.content.as_deref()?;
    let value: serde_json::Value = serde_json::from_str(content).ok()?;
    value
        .get("version")
        .and_then(|v| match v {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Number(_) => Some(v.to_string()),
            _ => None,
        })
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_yaml_front_matter() {
        let content = "---\nname: test-skill\ndescription: A test\nversion: 1.0.0\n---\n# Body";
        let (map, body) = parse_yaml_front_matter(content);

        assert_eq!(map.get("name").unwrap(), "test-skill");
        assert_eq!(map.get("description").unwrap(), "A test");
        assert_eq!(map.get("version").unwrap(), "1.0.0");
        assert!(body.contains("# Body"));
    }

    #[test]
    fn test_parse_yaml_front_matter_quoted() {
        let content = "---\nname: \"my \\\"skill\\\"\"\ndescription: 'it''s great'\n---\n";
        let (map, _) = parse_yaml_front_matter(content);

        assert_eq!(map.get("name").unwrap(), "my \"skill\"");
        assert_eq!(map.get("description").unwrap(), "it's great");
    }

    #[test]
    fn test_validate_path_safety_ok() {
        assert!(validate_path_safety("skill/SKILL.md").is_ok());
        assert!(validate_path_safety("skill/resources/file.txt").is_ok());
    }

    #[test]
    fn test_validate_path_safety_traversal() {
        assert!(validate_path_safety("../etc/passwd").is_err());
        assert!(validate_path_safety("skill/../../etc").is_err());
    }

    #[test]
    fn test_validate_path_safety_absolute() {
        assert!(validate_path_safety("/etc/passwd").is_err());
    }

    #[test]
    fn test_unquote_yaml_value() {
        assert_eq!(unquote_yaml_value("plain"), "plain");
        assert_eq!(unquote_yaml_value("\"double\""), "double");
        assert_eq!(unquote_yaml_value("'single'"), "single");
        assert_eq!(
            unquote_yaml_value("\"has \\\"quotes\\\"\""),
            "has \"quotes\""
        );
        assert_eq!(unquote_yaml_value("'it''s'"), "it's");
    }

    #[test]
    fn test_roundtrip_zip() {
        let mut resources = HashMap::new();
        resources.insert(
            "tool::calc.py".to_string(),
            SkillResource {
                name: "calc.py".to_string(),
                resource_type: "tool".to_string(),
                content: Some("print('hello')".to_string()),
                metadata: HashMap::new(),
            },
        );

        let skill = Skill {
            namespace_id: "public".to_string(),
            name: "test-skill".to_string(),
            description: Some("A test".to_string()),
            skill_md: Some(
                "---\nname: test-skill\ndescription: A test\n---\n# Test Skill".to_string(),
            ),
            resource: resources,
        };

        let zip_bytes = skill_to_zip_bytes(&skill).unwrap();

        assert!(!zip_bytes.is_empty());

        let parsed = parse_skill_from_zip(&zip_bytes, "public").unwrap();
        assert_eq!(parsed.name, "test-skill");
        assert!(parsed.skill_md.is_some());
        assert_eq!(parsed.resource.len(), 1);

        let tool = parsed.resource.values().next().unwrap();

        assert_eq!(tool.name, "calc.py");
        assert_eq!(tool.resource_type, "tool");
        assert_eq!(tool.content.as_deref(), Some("print('hello')"));
    }

    #[test]
    fn test_extract_version_from_skill_md() {
        let skill = Skill {
            skill_md: Some("---\nname: s\nversion: 1.2.3\n---\n".to_string()),
            ..Default::default()
        };
        assert_eq!(
            extract_version_from_skill_md(&skill),
            Some("1.2.3".to_string())
        );
    }

    /// Build a ZIP in memory from (path, content) pairs.
    fn build_zip(files: &[(&str, &str)]) -> Vec<u8> {
        let cursor = Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (path, content) in files {
            writer.start_file(*path, options).unwrap();
            writer.write_all(content.as_bytes()).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    /// A multi-skill archive yields one entry per top-level directory.
    #[test]
    fn parse_skills_from_zip_reads_every_subdirectory() {
        let zip_bytes = build_zip(&[
            ("alpha/SKILL.md", "---\nname: alpha\n---\n"),
            ("beta/SKILL.md", "---\nname: beta\n---\n"),
        ]);

        let entries = parse_skills_from_zip(&zip_bytes, "public").expect("parse");
        assert_eq!(entries.len(), 2, "one entry per top-level directory");

        let names: Vec<&str> = entries
            .iter()
            .filter_map(|e| e.skill.as_ref())
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(names, vec!["alpha", "beta"]);
    }

    /// A directory without a manifest is reported, not silently dropped.
    #[test]
    fn parse_skills_from_zip_reports_directories_without_a_manifest() {
        let zip_bytes = build_zip(&[
            ("alpha/SKILL.md", "---\nname: alpha\n---\n"),
            ("gamma/notes.txt", "no manifest here"),
        ]);

        let entries = parse_skills_from_zip(&zip_bytes, "public").expect("parse");
        assert_eq!(entries.len(), 2);

        let bad = entries
            .iter()
            .find(|e| e.folder == "gamma")
            .expect("gamma must be reported");
        assert!(bad.skill.is_none());
        assert!(bad.not_a_skill);
        assert_eq!(bad.entry_path, "gamma/");
        assert_eq!(
            bad.error.as_deref(),
            Some("SKILL.md not found in this folder, skipped")
        );
    }

    /// A root SKILL.md denotes a single skill package; sibling folders are
    /// resources, not `NOT_A_SKILL` entries.
    #[test]
    fn parse_skills_from_zip_root_manifest_scopes_one_skill() {
        let zip_bytes = build_zip(&[
            ("SKILL.md", "---\nname: root\nversion: 1.0.0\n---\n# Body\n"),
            ("scripts/run.sh", "echo root\n"),
        ]);

        let entries = parse_skills_from_zip(&zip_bytes, "public").expect("parse");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].entry_path, "");
        assert!(!entries[0].not_a_skill);
        let skill = entries[0].skill.as_ref().expect("root skill");
        assert_eq!(skill.name, "root");
        assert_eq!(skill.resource.len(), 1);
    }

    /// The single-skill parser still works after sharing its entry reader.
    #[test]
    fn parse_skill_from_zip_still_reads_one_skill() {
        let zip_bytes = build_zip(&[("alpha/SKILL.md", "---\nname: alpha\n---\n")]);
        let skill = parse_skill_from_zip(&zip_bytes, "public").expect("parse");
        assert_eq!(skill.name, "alpha");
    }
}
