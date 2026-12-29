//! Gray release rule model and matching logic
//!
//! Supports multiple gray rule types:
//! - Beta (IP-based): Match clients by IP address
//! - Tag (Label-based): Match clients by label/tag
//! - Percentage (Traffic-based): Match a percentage of traffic
//! - IpRange (Range-based): Match clients by IP CIDR ranges

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::net::IpAddr;

use serde::{Deserialize, Serialize};

/// Gray rule type constants
pub mod rule_type {
    /// Beta (IP-based) rule type.
    pub const BETA: &str = "beta";
    /// Tag (label-based) rule type.
    pub const TAG: &str = "tag";
    /// Tag v2 (expression-based) rule type.
    pub const TAG_V2: &str = "tagv2";
    /// Percentage (traffic-based) rule type.
    pub const PERCENTAGE: &str = "percentage";
    /// IP range (CIDR-based) rule type.
    pub const IP_RANGE: &str = "ip_range";
}

/// Gray rule version
pub const GRAY_RULE_VERSION: &str = "1.0.0";
/// Multi-tag (tagv2) rule version.
pub const TAG_V2_MULTI_VERSION: &str = "1.1.0";

/// Label keys for client matching
pub mod labels {
    /// Label key for the client IP address.
    pub const CLIENT_IP: &str = "ClientIp";
    /// Label key for the VIP server tag (upstream `Constants.VIPSERVER_TAG`).
    pub const VIP_SERVER_TAG: &str = "Vipserver-Tag";
    /// Label key for the application name.
    pub const APP_NAME: &str = "appName";
    /// Label key for the cluster name.
    pub const CLUSTER_NAME: &str = "clusterName";
}

/// Persisted gray rule information (JSON serialized)
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GrayRulePersistInfo {
    /// Rule type: "beta", "tag", "percentage", "ip_range"
    #[serde(rename = "type")]
    pub rule_type: String,
    /// Rule version
    pub version: String,
    /// Rule expression (format depends on type)
    pub expr: String,
    /// Priority for matching (higher = checked first)
    pub priority: i32,
}

impl GrayRulePersistInfo {
    /// Create a new beta (IP-based) rule
    pub fn new_beta(ips: &str, priority: i32) -> Self {
        Self {
            rule_type: rule_type::BETA.to_string(),
            version: GRAY_RULE_VERSION.to_string(),
            expr: ips.to_string(),
            priority,
        }
    }

    /// Create a new tag-based rule
    pub fn new_tag(tag: &str, priority: i32) -> Self {
        Self {
            rule_type: rule_type::TAG.to_string(),
            version: GRAY_RULE_VERSION.to_string(),
            expr: tag.to_string(),
            priority,
        }
    }

    /// Create a new percentage-based rule
    pub fn new_percentage(percentage: u8, priority: i32) -> Self {
        Self {
            rule_type: rule_type::PERCENTAGE.to_string(),
            version: GRAY_RULE_VERSION.to_string(),
            expr: percentage.to_string(),
            priority,
        }
    }

    /// Create a new IP range rule (CIDR notation)
    pub fn new_ip_range(cidr_ranges: &str, priority: i32) -> Self {
        Self {
            rule_type: rule_type::IP_RANGE.to_string(),
            version: GRAY_RULE_VERSION.to_string(),
            expr: cidr_ranges.to_string(),
            priority,
        }
    }

    /// Parse from JSON string
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// Serialize to JSON string
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}

/// Gray rule trait for matching
pub trait GrayRule: Send + Sync {
    /// Check if the rule matches the given labels
    fn matches(&self, labels: &HashMap<String, String>) -> bool;

    /// Validate the rule expression
    fn is_valid(&self) -> bool;

    /// Get rule type
    fn rule_type(&self) -> &str;

    /// Get rule priority
    fn priority(&self) -> i32;
}

/// Beta (IP-based) gray rule
#[derive(Clone, Debug)]
pub struct BetaGrayRule {
    ips: HashSet<String>,
    priority: i32,
    valid: bool,
}

impl BetaGrayRule {
    /// Default priority for beta rules (checked first).
    pub const PRIORITY: i32 = i32::MAX;

    /// Creates a new gray rule from an expression and a priority.
    ///
    /// Mirrors upstream `BetaGrayRule#parse`: split on `,` without trimming or
    /// dropping entries, and never report a parse failure.
    pub fn new(expr: &str, priority: i32) -> Self {
        let ips: HashSet<String> = expr.split(',').map(str::to_string).collect();
        Self {
            ips,
            priority,
            valid: true,
        }
    }
}

impl GrayRule for BetaGrayRule {
    fn matches(&self, labels: &HashMap<String, String>) -> bool {
        if let Some(client_ip) = labels.get(labels::CLIENT_IP) {
            return self.ips.contains(client_ip);
        }
        false
    }

    fn is_valid(&self) -> bool {
        self.valid
    }

    fn rule_type(&self) -> &str {
        rule_type::BETA
    }

    fn priority(&self) -> i32 {
        self.priority
    }
}

/// Tag (Label-based) gray rule
#[derive(Clone, Debug)]
pub struct TagGrayRule {
    tag: String,
    priority: i32,
    valid: bool,
}

impl TagGrayRule {
    /// Default priority for tag rules.
    pub const PRIORITY: i32 = i32::MAX - 1;

    /// Creates a new gray rule from an expression and a priority.
    ///
    /// Mirrors upstream `TagGrayRule#parse`: the raw expression is stored
    /// verbatim (no trimming).
    pub fn new(expr: &str, priority: i32) -> Self {
        Self {
            tag: expr.to_string(),
            priority,
            valid: !expr.trim().is_empty(),
        }
    }
}

impl GrayRule for TagGrayRule {
    fn matches(&self, labels: &HashMap<String, String>) -> bool {
        if let Some(server_tag) = labels.get(labels::VIP_SERVER_TAG) {
            return self.tag == *server_tag;
        }
        false
    }

    fn is_valid(&self) -> bool {
        self.valid
    }

    fn rule_type(&self) -> &str {
        rule_type::TAG
    }

    fn priority(&self) -> i32 {
        self.priority
    }
}

/// Percentage-based gray rule
#[derive(Clone, Debug)]
pub struct PercentageGrayRule {
    percentage: u8,
    priority: i32,
    valid: bool,
}

impl PercentageGrayRule {
    /// Default priority for percentage rules.
    pub const PRIORITY: i32 = i32::MAX - 2;

    /// Creates a new gray rule from an expression and a priority.
    ///
    /// Batata extension: `0` is accepted (matches no clients) while any
    /// unparsable value or value above 100 is invalid.
    pub fn new(expr: &str, priority: i32) -> Self {
        let parsed = expr.trim().parse::<u8>().ok();
        let valid = parsed.is_some_and(|percentage| percentage <= 100);
        Self {
            percentage: parsed.unwrap_or(0),
            priority,
            valid,
        }
    }

    /// Hash-based percentage matching using client identifier
    fn hash_matches(&self, identifier: &str) -> bool {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        identifier.hash(&mut hasher);
        let hash = hasher.finish();
        (hash % 100) < self.percentage as u64
    }
}

impl GrayRule for PercentageGrayRule {
    fn matches(&self, labels: &HashMap<String, String>) -> bool {
        // Use client IP or any unique identifier for consistent hashing
        if let Some(client_ip) = labels.get(labels::CLIENT_IP) {
            return self.hash_matches(client_ip);
        }
        // Fallback to random matching if no identifier
        false
    }

    fn is_valid(&self) -> bool {
        self.valid
    }

    fn rule_type(&self) -> &str {
        rule_type::PERCENTAGE
    }

    fn priority(&self) -> i32 {
        self.priority
    }
}

/// IP range (CIDR-based) gray rule
#[derive(Clone, Debug)]
pub struct IpRangeGrayRule {
    ranges: Vec<IpRange>,
    priority: i32,
    valid: bool,
}

#[derive(Clone, Debug)]
struct IpRange {
    network: u32,
    mask: u32,
}

impl IpRangeGrayRule {
    /// Default priority for IP range rules.
    pub const PRIORITY: i32 = i32::MAX - 3;

    /// Creates a new gray rule from an expression and a priority.
    pub fn new(expr: &str, priority: i32) -> Self {
        let mut ranges = Vec::new();
        let mut valid = true;

        for cidr in expr.split(',') {
            let cidr = cidr.trim();
            if cidr.is_empty() {
                continue;
            }

            if let Some(range) = Self::parse_cidr(cidr) {
                ranges.push(range);
            } else {
                valid = false;
                break;
            }
        }

        if ranges.is_empty() {
            valid = false;
        }

        Self {
            ranges,
            priority,
            valid,
        }
    }

    fn parse_cidr(cidr: &str) -> Option<IpRange> {
        let parts: Vec<&str> = cidr.split('/').collect();
        if parts.is_empty() || parts.len() > 2 {
            return None;
        }

        let ip: IpAddr = parts[0].parse().ok()?;
        let prefix_len: u8 = if parts.len() == 2 {
            parts[1].parse().ok()?
        } else {
            32
        };

        if prefix_len > 32 {
            return None;
        }

        if let IpAddr::V4(ipv4) = ip {
            let network = u32::from(ipv4);
            let mask = if prefix_len == 0 {
                0
            } else {
                !0u32 << (32 - prefix_len)
            };
            Some(IpRange {
                network: network & mask,
                mask,
            })
        } else {
            // IPv6 not supported yet
            None
        }
    }

    fn ip_in_ranges(&self, ip_str: &str) -> bool {
        let ip: IpAddr = match ip_str.parse() {
            Ok(ip) => ip,
            Err(_) => return false,
        };

        if let IpAddr::V4(ipv4) = ip {
            let ip_num = u32::from(ipv4);
            for range in &self.ranges {
                if (ip_num & range.mask) == range.network {
                    return true;
                }
            }
        }
        false
    }
}

impl GrayRule for IpRangeGrayRule {
    fn matches(&self, labels: &HashMap<String, String>) -> bool {
        if let Some(client_ip) = labels.get(labels::CLIENT_IP) {
            return self.ip_in_ranges(client_ip);
        }
        false
    }

    fn is_valid(&self) -> bool {
        self.valid
    }

    fn rule_type(&self) -> &str {
        rule_type::IP_RANGE
    }

    fn priority(&self) -> i32 {
        self.priority
    }
}

/// Validation error for a persisted gray rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GrayRuleValidationError {
    /// Unknown `(type, version)` pair — upstream `CONFIG_GRAY_VERSION_INVALID` (20012).
    UnknownTypeOrVersion,
    /// Parsed `(type, version)` but the expression is malformed — upstream
    /// `CONFIG_GRAY_RULE_FORMAT_INVALID` (20011).
    InvalidFormat,
}

/// Upstream `AbstractTagMatchGrayRule.KEY_PATTERN`: `[a-zA-Z0-9-_:\.]+`.
fn is_valid_tag_token(token: &str) -> bool {
    !token.is_empty()
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
}

/// Parse `key=value1,value2`; returns `(key, values)` or `None` when malformed.
fn parse_tag_item(item: &str) -> Option<(String, HashSet<String>)> {
    let parts: Vec<&str> = item.split('=').collect();
    if parts.len() != 2 {
        return None;
    }
    let key = parts[0].trim();
    let raw_values = parts[1].trim();
    if !is_valid_tag_token(key) || raw_values.is_empty() {
        return None;
    }
    let mut values = HashSet::new();
    for value in raw_values.split(',') {
        let value = value.trim();
        if !is_valid_tag_token(value) {
            return None;
        }
        values.insert(value.to_string());
    }
    if values.is_empty() {
        return None;
    }
    Some((key.to_string(), values))
}

/// tagv2 single-tag match rule (`key=value1,value2`, version 1.0.0).
#[derive(Clone, Debug)]
pub struct SingleTagMatchGrayRule {
    tag_key: String,
    tag_values: HashSet<String>,
    priority: i32,
    valid: bool,
}

impl SingleTagMatchGrayRule {
    /// Creates a tagv2 single-tag rule from an expression and priority.
    pub fn new(expr: &str, priority: i32) -> Self {
        match parse_tag_item(expr.trim()) {
            Some((tag_key, tag_values)) => Self {
                tag_key,
                tag_values,
                priority,
                valid: true,
            },
            None => Self {
                tag_key: String::new(),
                tag_values: HashSet::new(),
                priority,
                valid: false,
            },
        }
    }
}

impl GrayRule for SingleTagMatchGrayRule {
    fn matches(&self, labels: &HashMap<String, String>) -> bool {
        if !self.valid {
            return false;
        }
        labels
            .get(&self.tag_key)
            .is_some_and(|value| self.tag_values.contains(value))
    }

    fn is_valid(&self) -> bool {
        self.valid
    }

    fn rule_type(&self) -> &str {
        rule_type::TAG_V2
    }

    fn priority(&self) -> i32 {
        self.priority
    }
}

/// tagv2 multi-tag match rule (`a=x && b=y || c=z`, version 1.1.0).
#[derive(Clone, Debug)]
pub struct MultiTagMatchGrayRule {
    /// DNF groups: OR of AND-ed item groups.
    groups: Vec<Vec<(String, HashSet<String>)>>,
    priority: i32,
    valid: bool,
}

impl MultiTagMatchGrayRule {
    /// Creates a tagv2 multi-tag rule from an expression and priority.
    pub fn new(expr: &str, priority: i32) -> Self {
        let invalid = Self {
            groups: Vec::new(),
            priority,
            valid: false,
        };
        let expr = expr.trim();
        if expr.is_empty() {
            return invalid;
        }
        let mut groups = Vec::new();
        for or_group in expr.split("||") {
            let or_group = or_group.trim();
            if or_group.is_empty() {
                return invalid;
            }
            let mut items = Vec::new();
            let mut keys = HashSet::new();
            for and_item in or_group.split("&&") {
                let and_item = and_item.trim();
                if and_item.is_empty() {
                    return invalid;
                }
                let Some((key, values)) = parse_tag_item(and_item) else {
                    return invalid;
                };
                // Duplicate key within one AND group is a syntax error upstream.
                if !keys.insert(key.clone()) {
                    return invalid;
                }
                items.push((key, values));
            }
            groups.push(items);
        }
        Self {
            groups,
            priority,
            valid: true,
        }
    }
}

impl GrayRule for MultiTagMatchGrayRule {
    fn matches(&self, labels: &HashMap<String, String>) -> bool {
        if !self.valid {
            return false;
        }
        self.groups.iter().any(|group| {
            group
                .iter()
                .all(|(key, values)| labels.get(key).is_some_and(|value| values.contains(value)))
        })
    }

    fn is_valid(&self) -> bool {
        self.valid
    }

    fn rule_type(&self) -> &str {
        rule_type::TAG_V2
    }

    fn priority(&self) -> i32 {
        self.priority
    }
}

/// Validate a persisted rule using upstream's type/version dispatch rules.
///
/// Mirrors `GrayRuleManager.constructGrayRule` + `GrayRule.isValid()`: an
/// unknown `(type, version)` pair maps to `CONFIG_GRAY_VERSION_INVALID` and a
/// known pair with a malformed expression maps to
/// `CONFIG_GRAY_RULE_FORMAT_INVALID`.
pub fn validate_gray_rule_info(
    info: &GrayRulePersistInfo,
) -> Result<Box<dyn GrayRule>, GrayRuleValidationError> {
    let rule: Box<dyn GrayRule> = match (info.rule_type.as_str(), info.version.as_str()) {
        (rule_type::BETA, GRAY_RULE_VERSION) => {
            Box::new(BetaGrayRule::new(&info.expr, info.priority))
        }
        (rule_type::TAG, GRAY_RULE_VERSION) => {
            Box::new(TagGrayRule::new(&info.expr, info.priority))
        }
        (rule_type::TAG_V2, GRAY_RULE_VERSION) => {
            Box::new(SingleTagMatchGrayRule::new(&info.expr, info.priority))
        }
        (rule_type::TAG_V2, TAG_V2_MULTI_VERSION) => {
            Box::new(MultiTagMatchGrayRule::new(&info.expr, info.priority))
        }
        // Batata extensions. They only activate when explicitly created via
        // extension fields/endpoints and never change upstream rule results.
        (rule_type::PERCENTAGE, GRAY_RULE_VERSION) => {
            Box::new(PercentageGrayRule::new(&info.expr, info.priority))
        }
        (rule_type::IP_RANGE, GRAY_RULE_VERSION) => {
            Box::new(IpRangeGrayRule::new(&info.expr, info.priority))
        }
        _ => return Err(GrayRuleValidationError::UnknownTypeOrVersion),
    };
    if rule.is_valid() {
        Ok(rule)
    } else {
        Err(GrayRuleValidationError::InvalidFormat)
    }
}

/// Create a gray rule from persist info
pub fn create_gray_rule(info: &GrayRulePersistInfo) -> Option<Box<dyn GrayRule>> {
    validate_gray_rule_info(info).ok()
}

/// Parse and create a gray rule from JSON string
pub fn parse_gray_rule(json: &str) -> Option<Box<dyn GrayRule>> {
    let info = GrayRulePersistInfo::from_json(json).ok()?;
    create_gray_rule(&info)
}

/// Match labels against a gray rule JSON string
pub fn matches_gray_rule(gray_rule_json: &str, labels: &HashMap<String, String>) -> bool {
    if let Some(rule) = parse_gray_rule(gray_rule_json) {
        return rule.matches(labels);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_beta_gray_rule() {
        let rule = BetaGrayRule::new("192.168.1.1, 192.168.1.2", 100);
        assert!(rule.is_valid());

        let mut labels = HashMap::new();
        labels.insert(labels::CLIENT_IP.to_string(), "192.168.1.1".to_string());
        assert!(rule.matches(&labels));

        labels.insert(labels::CLIENT_IP.to_string(), "192.168.1.3".to_string());
        assert!(!rule.matches(&labels));
    }

    #[test]
    fn test_tag_gray_rule() {
        let rule = TagGrayRule::new("v2.0-testing", 100);
        assert!(rule.is_valid());

        let mut labels = HashMap::new();
        labels.insert(
            labels::VIP_SERVER_TAG.to_string(),
            "v2.0-testing".to_string(),
        );
        assert!(rule.matches(&labels));

        labels.insert(labels::VIP_SERVER_TAG.to_string(), "v1.0".to_string());
        assert!(!rule.matches(&labels));
    }

    #[test]
    fn test_percentage_gray_rule() {
        let rule = PercentageGrayRule::new("50", 100);
        assert!(rule.is_valid());

        // Test deterministic hashing
        let mut labels = HashMap::new();
        labels.insert(labels::CLIENT_IP.to_string(), "192.168.1.1".to_string());
        let result1 = rule.matches(&labels);

        // Same IP should always get same result
        let result2 = rule.matches(&labels);
        assert_eq!(result1, result2);

        // Invalid percentage
        let invalid_rule = PercentageGrayRule::new("101", 100);
        assert!(!invalid_rule.is_valid());
    }

    #[test]
    fn test_ip_range_gray_rule() {
        let rule = IpRangeGrayRule::new("192.168.1.0/24, 10.0.0.0/8", 100);
        assert!(rule.is_valid());

        let mut labels = HashMap::new();
        labels.insert(labels::CLIENT_IP.to_string(), "192.168.1.100".to_string());
        assert!(rule.matches(&labels));

        labels.insert(labels::CLIENT_IP.to_string(), "10.1.2.3".to_string());
        assert!(rule.matches(&labels));

        labels.insert(labels::CLIENT_IP.to_string(), "172.16.0.1".to_string());
        assert!(!rule.matches(&labels));
    }

    #[test]
    fn test_gray_rule_persist_info() {
        let info = GrayRulePersistInfo::new_beta("192.168.1.1,192.168.1.2", 100);
        let json = info.to_json().unwrap();
        assert!(json.contains("beta"));
        assert!(json.contains("192.168.1.1"));

        let parsed = GrayRulePersistInfo::from_json(&json).unwrap();
        assert_eq!(parsed.rule_type, rule_type::BETA);
        assert_eq!(parsed.priority, 100);
    }

    #[test]
    fn test_parse_gray_rule() {
        let json = r#"{"type":"beta","version":"1.0.0","expr":"192.168.1.1","priority":100}"#;
        let rule = parse_gray_rule(json);
        assert!(rule.is_some());

        let mut labels = HashMap::new();
        labels.insert(labels::CLIENT_IP.to_string(), "192.168.1.1".to_string());
        assert!(rule.unwrap().matches(&labels));
    }

    #[test]
    fn test_matches_gray_rule() {
        let json = r#"{"type":"tag","version":"1.0.0","expr":"canary","priority":100}"#;
        let mut labels = HashMap::new();
        labels.insert(labels::VIP_SERVER_TAG.to_string(), "canary".to_string());
        assert!(matches_gray_rule(json, &labels));
    }

    #[test]
    fn test_percentage_zero_is_valid_and_matches_nothing() {
        let rule = PercentageGrayRule::new("0", 100);
        assert!(rule.is_valid(), "extension percentage=0 must be accepted");
        let mut labels = HashMap::new();
        labels.insert(labels::CLIENT_IP.to_string(), "192.168.1.1".to_string());
        assert!(!rule.matches(&labels));
        assert!(!PercentageGrayRule::new("abc", 100).is_valid());
    }

    #[test]
    fn test_beta_rule_keeps_upstream_split_semantics() {
        // Upstream BetaGrayRule#parse splits on ',' without trimming.
        let rule = BetaGrayRule::new("10.0.0.1, 10.0.0.2", BetaGrayRule::PRIORITY);
        assert!(rule.is_valid());
        let mut labels = HashMap::new();
        labels.insert(labels::CLIENT_IP.to_string(), "10.0.0.1".to_string());
        assert!(rule.matches(&labels));
        labels.insert(labels::CLIENT_IP.to_string(), "10.0.0.2".to_string());
        assert!(!rule.matches(&labels));
    }

    #[test]
    fn test_single_tag_rule_validates_and_matches() {
        let rule = SingleTagMatchGrayRule::new("region=hz,sh", 0);
        assert!(rule.is_valid());
        assert_eq!(rule.rule_type(), rule_type::TAG_V2);
        let mut labels = HashMap::new();
        labels.insert("region".to_string(), "sh".to_string());
        assert!(rule.matches(&labels));
        labels.insert("region".to_string(), "bj".to_string());
        assert!(!rule.matches(&labels));

        for invalid in [
            "region",
            "region=hz,",
            ",region=hz",
            "region/zone=hz",
            "region=",
            "=hz",
            "region=a b",
        ] {
            assert!(
                !SingleTagMatchGrayRule::new(invalid, 0).is_valid(),
                "{invalid} must be rejected"
            );
        }
        // Whitespace around key/value/separators is accepted upstream.
        assert!(SingleTagMatchGrayRule::new("  region = hz , sh  ", 0).is_valid());
    }

    #[test]
    fn test_multi_tag_rule_dnf_and_duplicate_key() {
        let rule = MultiTagMatchGrayRule::new("env=prod && region=hz || env=gray", 0);
        assert!(rule.is_valid());
        let mut labels = HashMap::new();
        labels.insert("env".to_string(), "gray".to_string());
        assert!(rule.matches(&labels));
        labels.insert("env".to_string(), "prod".to_string());
        assert!(!rule.matches(&labels));
        labels.insert("region".to_string(), "hz".to_string());
        assert!(rule.matches(&labels));

        assert!(
            !MultiTagMatchGrayRule::new("env=prod && env=gray", 0).is_valid(),
            "duplicate key in one AND group is invalid upstream"
        );
        assert!(!MultiTagMatchGrayRule::new("env=prod || ", 0).is_valid());
        assert!(!MultiTagMatchGrayRule::new("env=prod & region=hz", 0).is_valid());
    }

    #[test]
    fn test_rule_version_dispatch_matches_upstream_error_classes() {
        let invalid_versions = [
            ("unknown", "1.0.0", "x"),
            ("tagv2", "9.9.9", "region=hz"),
            ("tagv2", "1.0", "region=hz"),
            ("tag", "1.1.0", "canary"),
            ("beta", "2.0.0", "10.0.0.1"),
        ];
        for (ty, version, expr) in invalid_versions {
            let info = GrayRulePersistInfo {
                rule_type: ty.to_string(),
                version: version.to_string(),
                expr: expr.to_string(),
                priority: 0,
            };
            let error = match validate_gray_rule_info(&info) {
                Ok(_) => panic!("{ty}/{version} must be rejected"),
                Err(error) => error,
            };
            assert_eq!(
                error,
                GrayRuleValidationError::UnknownTypeOrVersion,
                "{ty}/{version}"
            );
        }

        let invalid_formats = [
            ("tagv2", "1.0.0", "region"),
            ("tagv2", "1.0.0", "region/zone=hz"),
            ("tagv2", "1.1.0", "env=prod && env=gray"),
            ("tag", "1.0.0", "   "),
            ("percentage", "1.0.0", "101"),
            ("ip_range", "1.0.0", "not-a-cidr"),
        ];
        for (ty, version, expr) in invalid_formats {
            let info = GrayRulePersistInfo {
                rule_type: ty.to_string(),
                version: version.to_string(),
                expr: expr.to_string(),
                priority: 0,
            };
            let error = match validate_gray_rule_info(&info) {
                Ok(_) => panic!("{ty}/{version}/{expr} must be rejected"),
                Err(error) => error,
            };
            assert_eq!(
                error,
                GrayRuleValidationError::InvalidFormat,
                "{ty}/{version}/{expr}"
            );
        }
    }

    #[test]
    fn test_exported_upstream_gray_contract_golden_vectors() {
        let contract: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../compat/nacos/gray-contract/contract.json"
        ))
        .expect("gray contract JSON must parse");
        assert_eq!(contract["upstream"]["version"], "3.3.1");

        let vectors = contract["goldenVectors"]
            .as_array()
            .expect("goldenVectors must be an array");
        assert!(!vectors.is_empty());
        for vector in vectors {
            let name = vector["name"].as_str().unwrap();
            let rule_value = &vector["rule"];
            let info = GrayRulePersistInfo {
                rule_type: rule_value["type"].as_str().unwrap().to_string(),
                version: rule_value["version"].as_str().unwrap().to_string(),
                expr: rule_value["expr"].as_str().unwrap().to_string(),
                priority: rule_value["priority"].as_i64().unwrap() as i32,
            };
            let rule = validate_gray_rule_info(&info)
                .unwrap_or_else(|e| panic!("{name}: rule must validate, got {e:?}"));
            let labels: HashMap<String, String> = vector["labels"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
                .collect();
            assert_eq!(
                rule.matches(&labels),
                vector["expectedMatch"].as_bool().unwrap(),
                "golden vector {name}"
            );
        }

        let invalid = contract["invalidVectors"]
            .as_array()
            .expect("invalidVectors must be an array");
        assert!(!invalid.is_empty());
        for vector in invalid {
            let name = vector["name"].as_str().unwrap();
            let rule_value = &vector["rule"];
            let info = GrayRulePersistInfo {
                rule_type: rule_value["type"].as_str().unwrap().to_string(),
                version: rule_value["version"].as_str().unwrap().to_string(),
                expr: rule_value["expr"].as_str().unwrap().to_string(),
                priority: rule_value["priority"].as_i64().unwrap() as i32,
            };
            let expected_error = vector["expectedError"].as_str().unwrap();
            let error = match validate_gray_rule_info(&info) {
                Ok(_) => panic!("{name} must be rejected"),
                Err(error) => error,
            };
            match expected_error {
                "CONFIG_GRAY_VERSION_INVALID" => {
                    assert_eq!(
                        error,
                        GrayRuleValidationError::UnknownTypeOrVersion,
                        "{name}"
                    )
                }
                "CONFIG_GRAY_RULE_FORMAT_INVALID" => {
                    assert_eq!(error, GrayRuleValidationError::InvalidFormat, "{name}")
                }
                other => panic!("unknown expectedError {other}"),
            }
        }
    }
}
