//! Configuration import/export model types

use serde::{Deserialize, Serialize};
use std::fmt::{Display, Formatter};
use std::str::FromStr;

/// Import / clone operation result summary.
///
/// Upstream Nacos returns `succCount`, `skipCount`, `failData` and `skipData`.
/// The public field names stay backwards-compatible for SDK consumers, while
/// deserialization accepts both the upstream wire shape and the legacy Batata
/// `successCount` / `failCount` shape.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", from = "ImportResultWire")]
pub struct ImportResult {
    /// The `success_count` field.
    pub success_count: u32,
    /// The `skip_count` field.
    pub skip_count: u32,
    /// The `fail_count` field.
    pub fail_count: u32,
    /// The `fail_data` field.
    pub fail_data: Vec<ImportFailItem>,
    /// The `skip_data` field.
    pub skip_data: Vec<ImportFailItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportResultWire {
    #[serde(default, alias = "succCount")]
    success_count: u32,
    #[serde(default)]
    skip_count: u32,
    #[serde(default)]
    fail_count: Option<u32>,
    #[serde(default)]
    fail_data: Vec<ImportFailItem>,
    #[serde(default)]
    skip_data: Vec<ImportFailItem>,
}

impl From<ImportResultWire> for ImportResult {
    fn from(wire: ImportResultWire) -> Self {
        Self {
            success_count: wire.success_count,
            skip_count: wire.skip_count,
            fail_count: wire.fail_count.unwrap_or(wire.fail_data.len() as u32),
            fail_data: wire.fail_data,
            skip_data: wire.skip_data,
        }
    }
}

/// Details of a failed import item
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportFailItem {
    /// The `data_id` field.
    pub data_id: String,
    /// The `group` field.
    pub group: String,
    /// The `reason` field (omitted on upstream `failData` / `skipData` entries).
    #[serde(default)]
    pub reason: String,
}

/// Import conflict resolution policy
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SameConfigPolicy {
    /// Stop import on first conflict
    #[default]
    Abort,
    /// Skip conflicting configs, continue with others
    Skip,
    /// Overwrite existing configs with imported data
    Overwrite,
}

impl Display for SameConfigPolicy {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            SameConfigPolicy::Abort => write!(f, "ABORT"),
            SameConfigPolicy::Skip => write!(f, "SKIP"),
            SameConfigPolicy::Overwrite => write!(f, "OVERWRITE"),
        }
    }
}

impl FromStr for SameConfigPolicy {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_uppercase().as_str() {
            "ABORT" => Ok(SameConfigPolicy::Abort),
            "SKIP" => Ok(SameConfigPolicy::Skip),
            "OVERWRITE" => Ok(SameConfigPolicy::Overwrite),
            _ => Err(format!(
                "Invalid policy: {}. Valid values: ABORT, SKIP, OVERWRITE",
                s
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_import_result_serialization() {
        let result = ImportResult {
            success_count: 5,
            skip_count: 1,
            fail_count: 2,
            fail_data: vec![ImportFailItem {
                data_id: "app.yaml".to_string(),
                group: "DEFAULT_GROUP".to_string(),
                reason: "duplicate".to_string(),
            }],
            skip_data: vec![],
        };

        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("\"successCount\":5"));
        assert!(json.contains("\"failCount\":2"));

        let deserialized: ImportResult = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.success_count, 5);
        assert_eq!(deserialized.fail_data.len(), 1);
    }

    #[test]
    fn test_import_result_upstream_wire_shape() {
        let upstream = serde_json::json!({
            "succCount": 3,
            "skipCount": 1,
            "failData": [{"dataId": "a.yml", "group": "G"}],
            "skipData": [{"dataId": "b.yml", "group": "G"}]
        });
        let result: ImportResult = serde_json::from_value(upstream).unwrap();
        assert_eq!(result.success_count, 3);
        assert_eq!(result.skip_count, 1);
        assert_eq!(result.fail_count, 1);
        assert_eq!(result.fail_data[0].data_id, "a.yml");
        assert_eq!(result.skip_data[0].data_id, "b.yml");
    }

    #[test]
    fn test_same_config_policy_from_str() {
        assert_eq!(
            "ABORT".parse::<SameConfigPolicy>().unwrap(),
            SameConfigPolicy::Abort
        );
        assert_eq!(
            "skip".parse::<SameConfigPolicy>().unwrap(),
            SameConfigPolicy::Skip
        );
        assert_eq!(
            "Overwrite".parse::<SameConfigPolicy>().unwrap(),
            SameConfigPolicy::Overwrite
        );
        assert!("invalid".parse::<SameConfigPolicy>().is_err());
    }

    #[test]
    fn test_same_config_policy_display() {
        assert_eq!(format!("{}", SameConfigPolicy::Abort), "ABORT");
        assert_eq!(format!("{}", SameConfigPolicy::Skip), "SKIP");
        assert_eq!(format!("{}", SameConfigPolicy::Overwrite), "OVERWRITE");
    }
}
