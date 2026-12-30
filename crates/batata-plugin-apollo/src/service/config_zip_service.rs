//! Upstream Apollo portal ZIP import/export contract.
//!
//! Nacos-independent Apollo portal endpoints (`/configs/import|export`,
//! `/openapi/v1/configs/import|export`, and the legacy single-namespace
//! `.../items/import|export`) exchange a ZIP whose entries follow
//! `ConfigFileUtils` paths:
//!
//! - `<owner>/<appId>/app.metadata` — JSON `App`
//! - `<appId>+<namespaceName>.appnamespace.metadata` — JSON `AppNamespace`
//! - `<owner>/<appId>/<env>/<clusterName>.cluster.metadata` — JSON `Cluster`
//! - `<owner>/<appId>/<env>/<appId>+<cluster>+<namespace>[.properties]`
//!   — JSON `List<ItemDTO>` (properties format) or raw config file content
//!
//! The ZIP handlers are additive to the existing batata JSON `ConfigImportDTO`
//! handlers, so both upstream clients and `batata-ui` keep working.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::sync::Arc;

use anyhow::{anyhow, bail};
use serde_json::Value;
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::api::dto::{AppDTO, ClusterDTO, ItemChangeSets, ItemDTO, NamespaceDTO};
use crate::persistence::traits::{ApolloPersistenceService, ItemPersistence, NamespacePersistence};
use crate::service::app_service::AppService;
use crate::service::cluster_service::ClusterService;
use crate::service::item_set_service::ItemSetService;
use crate::service::namespace_service::NamespaceService;

/// Upstream export ZIP timestamp suffix (`yyyy_MMdd_HH_mm_ss`).
pub fn export_timestamp() -> String {
    use time::macros::format_description;
    let fmt = format_description!("[year]_[month][day]_[hour]_[minute]_[second]");
    time::OffsetDateTime::now_utc()
        .format(fmt)
        .unwrap_or_else(|_| "0000_0000_00_00_00".to_string())
}

/// Upstream `conflictAction`: `ignore` (default) or `cover` (lowercase only).
pub fn parse_conflict_action(raw: Option<&str>) -> anyhow::Result<bool> {
    match raw.unwrap_or("ignore") {
        "ignore" => Ok(true),
        "cover" => Ok(false),
        other => Err(anyhow!(
            "ConflictAction is incorrect: {}. Expected 'ignore' or 'cover'",
            other
        )),
    }
}

/// Split upstream `envs=DEV,FAT` into normalized env names.
pub fn parse_envs(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_uppercase())
        .collect()
}

/// Recognized Apollo config file suffixes (`ConfigFileFormat`).
pub fn is_valid_format_suffix(suffix: &str) -> bool {
    matches!(
        suffix.to_ascii_lowercase().as_str(),
        "properties" | "yaml" | "yml" | "json" | "txt"
    )
}

/// Upstream `ConfigFileUtils.toFilename` + `getAppId/getClusterName/getNamespace/getFormat`.
pub fn parse_namespace_filename(filename: &str) -> Option<(String, String, String, String)> {
    let mut parts = filename.rsplitn(2, '.').collect::<Vec<_>>();
    let (stem, format) = if parts.len() == 2 && is_valid_format_suffix(parts[0]) {
        (parts[1], parts[0].to_ascii_lowercase())
    } else {
        (parts.pop()?, "properties".to_string())
    };
    let mut plus = stem.split('+');
    let app_id = plus.next()?.to_string();
    let cluster_name = plus.next()?.to_string();
    let namespace_name = plus.collect::<Vec<_>>().join("+");
    if app_id.is_empty() || cluster_name.is_empty() || namespace_name.is_empty() {
        return None;
    }
    Some((app_id, cluster_name, namespace_name, format))
}

/// Upstream `ConfigExportController.exportItems` filename derivation.
pub fn export_filename(namespace_name: &str) -> String {
    let suffix = namespace_name.rsplit('.').next().unwrap_or("");
    if is_valid_format_suffix(suffix) {
        namespace_name.to_string()
    } else {
        format!("{}.properties", namespace_name)
    }
}

/// Decode a ZIP namespace entry body: upstream `List<ItemDTO>` JSON for
/// properties, or `key=value` lines from other config formats.
pub fn parse_config_items(content: &str) -> anyhow::Result<Vec<ItemDTO>> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.starts_with('[') {
        let parsed: Vec<Value> = serde_json::from_str(trimmed)?;
        let mut items = Vec::with_capacity(parsed.len());
        for value in parsed {
            let item: ItemDTO = serde_json::from_value(value)?;
            if !item.key.trim().is_empty() {
                items.push(item);
            }
        }
        return Ok(items);
    }
    let items = trimmed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            let sep = line.find('=')?;
            let key = line[..sep].trim();
            if key.is_empty() {
                return None;
            }
            Some(ItemDTO {
                id: None,
                namespace_id: None,
                key: key.to_string(),
                value: line[sep + 1..].trim().to_string(),
                r#type: Some(0),
                comment: None,
                line_num: None,
                data_change_created_by: None,
                data_change_last_modified_by: None,
                data_change_created_time: None,
                data_change_last_time: None,
            })
        })
        .collect();
    Ok(items)
}

/// Upstream `NamespaceBOUtils.convert2configFileContent`: JSON `List<ItemDTO>`
/// with `id`/`namespaceId` zeroed for properties namespaces; raw text otherwise.
pub fn export_namespace_content(items: &[ItemDTO], format: &str) -> String {
    if format.eq_ignore_ascii_case("properties") || format.is_empty() {
        let normalized: Vec<Value> = items
            .iter()
            .map(|item| {
                let mut value = serde_json::to_value(item).unwrap_or(Value::Null);
                if let Value::Object(ref mut map) = value {
                    map.insert("id".to_string(), Value::from(0));
                    map.insert("namespaceId".to_string(), Value::from(0));
                }
                value
            })
            .collect();
        return serde_json::to_string(&normalized).unwrap_or_else(|_| "[]".to_string());
    }
    if items.len() == 1 && items[0].key == "content" {
        return items[0].value.clone();
    }
    items
        .iter()
        .map(|item| format!("{}={}", item.key, item.value))
        .collect::<Vec<_>>()
        .join("\n")
}

/// One parsed namespace file inside an upstream Apollo export ZIP.
#[derive(Debug, Clone, PartialEq)]
pub struct ZipNamespaceEntry {
    /// Application identifier from the ZIP path.
    pub app_id: String,
    /// Environment segment from the ZIP path.
    pub env: String,
    /// Cluster name from the standard namespace filename.
    pub cluster_name: String,
    /// Namespace name from the standard namespace filename.
    pub namespace_name: String,
    /// Config file format suffix (`properties`, `yaml`, ...).
    pub format: String,
    /// Decoded items from the namespace file body.
    pub items: Vec<ItemDTO>,
}

/// One semantic entry of an upstream Apollo export ZIP.
#[derive(Debug, Clone, PartialEq)]
pub enum ZipEntryData {
    /// `<owner>/<appId>/app.metadata` application record.
    App {
        /// Application identifier.
        app_id: String,
        /// Display name.
        name: String,
        /// Owner username.
        owner_name: String,
    },
    /// `<owner>/<appId>/<env>/<cluster>.cluster.metadata` cluster record.
    Cluster {
        /// Application identifier.
        app_id: String,
        /// Cluster name.
        cluster_name: String,
    },
    /// Namespace config file entry.
    Namespace(ZipNamespaceEntry),
}

/// Parse an upstream Apollo export ZIP, keeping only entries whose `env`
/// belongs to `envs` (empty `envs` accepts all envs).
pub fn parse_import_zip(bytes: &[u8], envs: &[String]) -> anyhow::Result<Vec<ZipEntryData>> {
    let mut archive = ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| anyhow!("Invalid ZIP archive: {}", e))?;
    let mut entries = Vec::new();
    for index in 0..archive.len() {
        let mut file = archive.by_index(index)?;
        if file.is_dir() {
            continue;
        }
        let path = file.name()?.replace('\\', "/");
        let parts: Vec<&str> = path.split('/').collect();
        let mut content = String::new();
        file.read_to_string(&mut content)?;
        match parts.as_slice() {
            [file_name] if file_name.ends_with(".appnamespace.metadata") => {
                // AppNamespace metadata is advisory: namespace rows are created
                // on demand from the config file entries.
            }
            [_owner, app_id, "app.metadata"] => {
                let meta: Value = serde_json::from_str(&content).unwrap_or(Value::Null);
                entries.push(ZipEntryData::App {
                    app_id: app_id.to_string(),
                    name: meta
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(app_id)
                        .to_string(),
                    owner_name: meta
                        .get("ownerName")
                        .and_then(Value::as_str)
                        .unwrap_or("admin")
                        .to_string(),
                });
            }
            [_owner, app_id, env, file_name] => {
                if !envs.is_empty() && !envs.iter().any(|allowed| allowed.eq_ignore_ascii_case(env))
                {
                    continue;
                }
                if file_name.ends_with(".cluster.metadata") {
                    let cluster_name = file_name.trim_end_matches(".cluster.metadata").to_string();
                    if !cluster_name.is_empty() {
                        entries.push(ZipEntryData::Cluster {
                            app_id: (*app_id).to_string(),
                            cluster_name,
                        });
                    }
                } else if let Some((file_app, cluster_name, namespace_name, format)) =
                    parse_namespace_filename(file_name)
                {
                    if file_app != *app_id {
                        bail!("ZIP namespace file appId mismatch: {}", path);
                    }
                    entries.push(ZipEntryData::Namespace(ZipNamespaceEntry {
                        app_id: file_app,
                        env: (*env).to_string(),
                        cluster_name,
                        namespace_name,
                        format,
                        items: parse_config_items(&content)?,
                    }));
                }
            }
            _ => {}
        }
    }
    Ok(entries)
}

/// Build an upstream-compatible ZIP from existing apps/namespaces/items.
pub fn build_export_zip(
    apps: &[AppDTO],
    env: &str,
    namespaces: &[(AppDTO, String, String, Vec<ItemDTO>)],
) -> anyhow::Result<Vec<u8>> {
    let mut writer = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default();
    let mut seen_namespaces: HashSet<String> = HashSet::new();
    for app in apps {
        let owner = if app.owner_name.is_empty() {
            "admin"
        } else {
            app.owner_name.as_str()
        };
        writer.start_file(format!("{}/{}/app.metadata", owner, app.app_id), options)?;
        writer.write_all(serde_json::to_vec(app)?.as_slice())?;
    }
    for (app, cluster_name, namespace_name, items) in namespaces {
        let owner = if app.owner_name.is_empty() {
            "admin"
        } else {
            app.owner_name.as_str()
        };
        let meta_key = format!("{}+{}", app.app_id, namespace_name);
        if seen_namespaces.insert(meta_key.clone()) {
            writer.start_file(format!("{}.appnamespace.metadata", meta_key), options)?;
            writer.write_all(b"{}")?;
        }
        let cluster_key = format!(
            "{}/{}/{}/{}.cluster.metadata",
            owner, app.app_id, env, cluster_name
        );
        if seen_namespaces.insert(cluster_key.clone()) {
            writer.start_file(cluster_key, options)?;
            writer.write_all(b"{}")?;
        }
        let filename = export_filename(namespace_name);
        let full_filename = format!("{}+{}+{}", app.app_id, cluster_name, filename);
        if parse_namespace_filename(&full_filename).is_none() {
            bail!("Invalid namespace filename: {}", full_filename);
        }
        writer.start_file(
            format!("{}/{}/{}/{}", owner, app.app_id, env, full_filename),
            options,
        )?;
        writer.write_all(export_namespace_content(items, "properties").as_bytes())?;
    }
    Ok(writer.finish()?.into_inner())
}

/// Apply parsed upstream ZIP entries with `ignore` / `cover` conflict semantics.
pub async fn apply_import_zip(
    persistence: Arc<dyn ApolloPersistenceService>,
    entries: Vec<ZipEntryData>,
    ignore_conflict_namespace: bool,
    operator: &str,
) -> anyhow::Result<usize> {
    let app_service = AppService::new(persistence.clone());
    let cluster_service = ClusterService::new(persistence.clone());
    let namespace_service = NamespaceService::new(persistence.clone());
    let item_set_service = ItemSetService::new(persistence.clone());
    let mut imported = 0usize;

    for entry in entries {
        match entry {
            ZipEntryData::App {
                app_id,
                name,
                owner_name,
            } => {
                if app_service.get(&app_id).await?.is_none() {
                    app_service
                        .create(AppDTO {
                            app_id: app_id.clone(),
                            name,
                            owner_name,
                            data_change_created_by: Some(operator.to_string()),
                            ..Default::default()
                        })
                        .await?;
                }
            }
            ZipEntryData::Cluster {
                app_id,
                cluster_name,
            } => {
                if app_service.get(&app_id).await?.is_none() {
                    app_service
                        .create(AppDTO {
                            app_id: app_id.clone(),
                            data_change_created_by: Some(operator.to_string()),
                            ..Default::default()
                        })
                        .await?;
                }
                if cluster_service.get(&app_id, &cluster_name).await?.is_none() {
                    cluster_service
                        .create(
                            &app_id,
                            ClusterDTO {
                                name: cluster_name,
                                data_change_created_by: Some(operator.to_string()),
                                ..Default::default()
                            },
                        )
                        .await?;
                }
            }
            ZipEntryData::Namespace(ns) => {
                if app_service.get(&ns.app_id).await?.is_none() {
                    app_service
                        .create(AppDTO {
                            app_id: ns.app_id.clone(),
                            data_change_created_by: Some(operator.to_string()),
                            ..Default::default()
                        })
                        .await?;
                }
                if cluster_service
                    .get(&ns.app_id, &ns.cluster_name)
                    .await?
                    .is_none()
                {
                    cluster_service
                        .create(
                            &ns.app_id,
                            ClusterDTO {
                                name: ns.cluster_name.clone(),
                                data_change_created_by: Some(operator.to_string()),
                                ..Default::default()
                            },
                        )
                        .await?;
                }
                let namespace = match namespace_service
                    .get(&ns.app_id, &ns.cluster_name, &ns.namespace_name)
                    .await?
                {
                    Some(existing) => {
                        let stored = <dyn NamespacePersistence>::get_by_app_cluster(
                            &persistence,
                            &ns.app_id,
                            &ns.cluster_name,
                            &ns.namespace_name,
                        )
                        .await?
                        .ok_or_else(|| anyhow!("Namespace disappeared during import"))?;
                        let existing_items =
                            <dyn ItemPersistence>::list_by_namespace(&persistence, stored.id)
                                .await?;
                        if ignore_conflict_namespace && !existing_items.is_empty() {
                            continue;
                        }
                        let existing_keys: HashSet<String> =
                            existing_items.into_iter().map(|item| item.key).collect();
                        let mut creates = Vec::new();
                        let mut updates = Vec::new();
                        for mut item in ns.items {
                            item.data_change_created_by = Some(operator.to_string());
                            item.data_change_last_modified_by = Some(operator.to_string());
                            if existing_keys.contains(&item.key) {
                                if !ignore_conflict_namespace {
                                    updates.push(item);
                                }
                            } else {
                                creates.push(item);
                            }
                        }
                        item_set_service
                            .update_set(
                                &ns.app_id,
                                &ns.cluster_name,
                                &ns.namespace_name,
                                ItemChangeSets {
                                    create_items: creates,
                                    update_items: updates,
                                    delete_items: Vec::new(),
                                },
                            )
                            .await?;
                        existing
                    }
                    None => {
                        namespace_service
                            .create(
                                &ns.app_id,
                                &ns.cluster_name,
                                NamespaceDTO {
                                    namespace_name: ns.namespace_name.clone(),
                                    format: Some(ns.format.clone()),
                                    data_change_created_by: Some(operator.to_string()),
                                    ..Default::default()
                                },
                            )
                            .await?;
                        item_set_service
                            .update_set(
                                &ns.app_id,
                                &ns.cluster_name,
                                &ns.namespace_name,
                                ItemChangeSets {
                                    create_items: ns.items,
                                    update_items: Vec::new(),
                                    delete_items: Vec::new(),
                                },
                            )
                            .await?;
                        NamespaceDTO {
                            namespace_name: ns.namespace_name.clone(),
                            ..Default::default()
                        }
                    }
                };
                let _ = namespace;
                imported += 1;
            }
        }
    }
    Ok(imported)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(key: &str, value: &str) -> ItemDTO {
        ItemDTO {
            id: None,
            namespace_id: None,
            key: key.to_string(),
            value: value.to_string(),
            r#type: Some(0),
            comment: None,
            line_num: None,
            data_change_created_by: None,
            data_change_last_modified_by: None,
            data_change_created_time: None,
            data_change_last_time: None,
        }
    }

    #[test]
    fn conflict_action_only_accepts_upstream_lowercase_values() {
        assert!(parse_conflict_action(None).unwrap());
        assert!(parse_conflict_action(Some("ignore")).unwrap());
        assert!(!parse_conflict_action(Some("cover")).unwrap());
        assert!(parse_conflict_action(Some("IGNORE")).is_err());
        assert!(parse_conflict_action(Some("OVERWRITE")).is_err());
    }

    #[test]
    fn namespace_filename_and_export_filename_match_upstream() {
        assert_eq!(
            parse_namespace_filename("myapp+default+application.properties"),
            Some((
                "myapp".to_string(),
                "default".to_string(),
                "application".to_string(),
                "properties".to_string()
            ))
        );
        assert_eq!(export_filename("application"), "application.properties");
        assert_eq!(export_filename("application.yaml"), "application.yaml");
    }

    #[test]
    fn zip_round_trip_preserves_upstream_entry_paths_and_items() {
        let app = AppDTO {
            app_id: "demo".to_string(),
            name: "Demo".to_string(),
            owner_name: "alice".to_string(),
            ..Default::default()
        };
        let zip = build_export_zip(
            std::slice::from_ref(&app),
            "DEV",
            &[(
                app.clone(),
                "default".to_string(),
                "application".to_string(),
                vec![item("k", "v")],
            )],
        )
        .unwrap();
        let entries = parse_import_zip(&zip, &["DEV".to_string()]).unwrap();
        assert!(entries.iter().any(|e| matches!(e, ZipEntryData::App { app_id, owner_name, .. } if app_id == "demo" && owner_name == "alice")));
        let ns = entries
            .iter()
            .find_map(|e| match e {
                ZipEntryData::Namespace(ns) => Some(ns),
                _ => None,
            })
            .expect("namespace entry");
        assert_eq!(ns.app_id, "demo");
        assert_eq!(ns.cluster_name, "default");
        assert_eq!(ns.namespace_name, "application");
        assert_eq!(ns.format, "properties");
        assert_eq!(ns.items.len(), 1);
        assert_eq!(ns.items[0].key, "k");
        assert_eq!(ns.items[0].value, "v");
        assert_eq!(
            parse_import_zip(&zip, &["PRO".to_string()]).unwrap().len(),
            1,
            "env filter keeps only app metadata"
        );
    }

    #[test]
    fn export_namespace_content_emits_upstream_item_json_array() {
        let content = export_namespace_content(&[item("k", "v")], "properties");
        let parsed: Vec<Value> = serde_json::from_str(&content).unwrap();
        assert_eq!(parsed[0]["key"], "k");
        assert_eq!(parsed[0]["value"], "v");
        assert_eq!(parsed[0]["id"], 0);
        assert_eq!(parsed[0]["namespaceId"], 0);
    }

    #[test]
    fn properties_fallback_parses_key_value_lines() {
        let items = parse_config_items("# comment\na=1\nb=2\n").unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].key, "a");
        assert_eq!(items[1].value, "2");
    }
}
