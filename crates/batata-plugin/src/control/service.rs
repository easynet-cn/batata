//! Control Plugin Service Implementation
//!
//! Provides:
//! - Control Plugin SPI (PLG-001)
//! - TPS Rate Limiting (PLG-002)
//! - Connection Limiting (PLG-003)

use async_trait::async_trait;
use dashmap::DashMap;
use regex::Regex;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

use super::model::*;
use super::rule_store::{DEFAULT_RULE_FILE, FileRuleStore, RuleStore};
use crate::Plugin;

/// Token bucket for TPS rate limiting (PLG-002)
///
/// Both refill and consumption are lock-free CAS loops: a single atomic
/// timestamp claims each refill window, so concurrent callers can never add
/// the same interval twice and no `.await` is needed on the hot path.
#[derive(Debug)]
pub struct TokenBucket {
    /// Current token count (scaled by 1000 for precision)
    tokens: AtomicU64,
    /// Maximum tokens (scaled by 1000)
    max_tokens: u64,
    /// Tokens per second (scaled by 1000)
    tokens_per_second: u64,
    /// Epoch used to express `last_refill_us` as a compact atomic offset
    start: Instant,
    /// Microseconds since `start` of the last claimed refill window
    last_refill_us: AtomicU64,
}

impl TokenBucket {
    /// Create a new token bucket allowing `max_tps` tokens per second with `burst_size` burst capacity.
    pub fn new(max_tps: u32, burst_size: u32) -> Self {
        let max_tokens = (burst_size as u64) * 1000;
        Self {
            tokens: AtomicU64::new(max_tokens),
            max_tokens,
            tokens_per_second: (max_tps as u64) * 1000,
            start: Instant::now(),
            last_refill_us: AtomicU64::new(0),
        }
    }

    /// Attempt to consume `count` tokens, returning `true` if allowed.
    pub fn try_acquire(&self, count: u32) -> bool {
        self.refill();

        let required = (count as u64) * 1000;
        let mut current = self.tokens.load(Ordering::Relaxed);

        loop {
            if current < required {
                return false;
            }

            match self.tokens.compare_exchange_weak(
                current,
                current - required,
                Ordering::SeqCst,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(new_current) => current = new_current,
            }
        }
    }

    fn refill(&self) {
        let now_us = self.start.elapsed().as_micros().min(u64::MAX as u128) as u64;
        let last = self.last_refill_us.load(Ordering::Relaxed);

        loop {
            let delta_us = now_us.saturating_sub(last);
            if delta_us < 1000 {
                return;
            }

            // Only the winner of this CAS may credit the interval, preventing
            // concurrent refills from adding the same tokens multiple times.
            if self
                .last_refill_us
                .compare_exchange_weak(last, now_us, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
            {
                continue;
            }

            let tokens_to_add = ((delta_us as u128 * self.tokens_per_second as u128) / 1_000_000)
                .min(u64::MAX as u128) as u64;
            if tokens_to_add > 0 {
                let mut current = self.tokens.load(Ordering::Relaxed);
                loop {
                    let next = current.saturating_add(tokens_to_add).min(self.max_tokens);
                    match self.tokens.compare_exchange_weak(
                        current,
                        next,
                        Ordering::AcqRel,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => break,
                        Err(value) => current = value,
                    }
                }
            }
            return;
        }
    }

    /// Returns the number of whole tokens currently remaining in the bucket.
    pub fn remaining(&self) -> u32 {
        (self.tokens.load(Ordering::Relaxed) / 1000) as u32
    }
}

/// Sliding window rate limiter
#[derive(Debug)]
pub struct SlidingWindowLimiter {
    /// Window size in seconds
    window_seconds: u64,
    /// Maximum requests per window
    max_requests: u32,
    /// Request timestamps (ring buffer of windows)
    windows: DashMap<u64, AtomicU32>,
}

impl SlidingWindowLimiter {
    /// Create a new sliding window limiter allowing `max_requests` per `window_seconds`.
    pub fn new(max_requests: u32, window_seconds: u64) -> Self {
        Self {
            window_seconds,
            max_requests,
            windows: DashMap::new(),
        }
    }

    /// Attempt to acquire a single request slot, returning `true` if allowed.
    pub fn try_acquire(&self) -> bool {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let current_window = now / self.window_seconds;
        let prev_window = current_window.saturating_sub(1);

        // Get counts from current and previous window
        let current_count = self
            .windows
            .get(&current_window)
            .map(|v| v.load(Ordering::Relaxed))
            .unwrap_or(0);

        let prev_count = self
            .windows
            .get(&prev_window)
            .map(|v| v.load(Ordering::Relaxed))
            .unwrap_or(0);

        // Calculate weighted count (sliding window approximation)
        let elapsed_in_window = now % self.window_seconds;
        let weight = 1.0 - (elapsed_in_window as f64 / self.window_seconds as f64);
        let weighted_count = current_count + (prev_count as f64 * weight) as u32;

        if weighted_count >= self.max_requests {
            return false;
        }

        // Increment current window
        self.windows
            .entry(current_window)
            .or_insert_with(|| AtomicU32::new(0))
            .fetch_add(1, Ordering::Relaxed);

        // Cleanup old windows
        self.windows
            .retain(|k, _| *k >= prev_window.saturating_sub(1));

        true
    }

    /// Return the estimated number of remaining requests allowed in the current window.
    pub fn remaining(&self) -> u32 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let current_window = now / self.window_seconds;
        let current_count = self
            .windows
            .get(&current_window)
            .map(|v| v.load(Ordering::Relaxed))
            .unwrap_or(0);

        self.max_requests.saturating_sub(current_count)
    }
}

/// Connection limiter for PLG-003
#[derive(Debug)]
pub struct ConnectionLimiter {
    /// Current connection count
    current: AtomicU32,
    /// Maximum connections
    max_connections: u32,
    /// Connections per IP
    per_ip: DashMap<String, AtomicU32>,
    /// Max connections per IP
    max_per_ip: u32,
    /// Connections per client
    per_client: DashMap<String, AtomicU32>,
    /// Max connections per client
    max_per_client: u32,
}

impl ConnectionLimiter {
    /// Create a new connection limiter with global, per-IP, and per-client limits.
    pub fn new(max: u32, max_per_ip: u32, max_per_client: u32) -> Self {
        Self {
            current: AtomicU32::new(0),
            max_connections: max,
            per_ip: DashMap::new(),
            max_per_ip,
            per_client: DashMap::new(),
            max_per_client,
        }
    }

    /// Try to acquire a connection slot
    pub fn try_acquire(&self, ip: Option<&str>, client_id: Option<&str>) -> ConnectionLimitResult {
        // Check global limit
        let current = self.current.load(Ordering::Relaxed);
        if current >= self.max_connections {
            return ConnectionLimitResult {
                allowed: false,
                current,
                limit: self.max_connections,
                action: ExceedAction::Reject,
                ..Default::default()
            };
        }

        // Check per-IP limit
        if let Some(ip) = ip {
            let ip_count = self
                .per_ip
                .entry(ip.to_string())
                .or_insert_with(|| AtomicU32::new(0))
                .load(Ordering::Relaxed);

            if ip_count >= self.max_per_ip {
                return ConnectionLimitResult {
                    allowed: false,
                    current: ip_count,
                    limit: self.max_per_ip,
                    action: ExceedAction::Reject,
                    ..Default::default()
                };
            }
        }

        // Check per-client limit
        if let Some(client_id) = client_id {
            let client_count = self
                .per_client
                .entry(client_id.to_string())
                .or_insert_with(|| AtomicU32::new(0))
                .load(Ordering::Relaxed);

            if client_count >= self.max_per_client {
                return ConnectionLimitResult {
                    allowed: false,
                    current: client_count,
                    limit: self.max_per_client,
                    action: ExceedAction::Reject,
                    ..Default::default()
                };
            }
        }

        // Acquire the connection
        self.current.fetch_add(1, Ordering::Relaxed);

        if let Some(ip) = ip {
            self.per_ip
                .entry(ip.to_string())
                .or_insert_with(|| AtomicU32::new(0))
                .fetch_add(1, Ordering::Relaxed);
        }

        if let Some(client_id) = client_id {
            self.per_client
                .entry(client_id.to_string())
                .or_insert_with(|| AtomicU32::new(0))
                .fetch_add(1, Ordering::Relaxed);
        }

        ConnectionLimitResult {
            allowed: true,
            current: self.current.load(Ordering::Relaxed),
            limit: self.max_connections,
            action: ExceedAction::Reject,
            ..Default::default()
        }
    }

    /// Release a connection slot
    pub fn release(&self, ip: Option<&str>, client_id: Option<&str>) {
        self.current.fetch_sub(1, Ordering::Relaxed);

        if let Some(ip) = ip
            && let Some(counter) = self.per_ip.get(ip)
        {
            let prev = counter.fetch_sub(1, Ordering::Relaxed);
            if prev <= 1 {
                drop(counter);
                self.per_ip.remove(ip);
            }
        }

        if let Some(client_id) = client_id
            && let Some(counter) = self.per_client.get(client_id)
        {
            let prev = counter.fetch_sub(1, Ordering::Relaxed);
            if prev <= 1 {
                drop(counter);
                self.per_client.remove(client_id);
            }
        }
    }

    /// Return the current number of active connections.
    pub fn current_count(&self) -> u32 {
        self.current.load(Ordering::Relaxed)
    }
}

/// Control Plugin SPI (re-exported from batata-common)
pub use batata_common::ControlPlugin;

/// Default control plugin implementation
pub struct DefaultControlPlugin {
    config: ControlPluginConfig,
    rule_store: Arc<dyn RuleStore>,
    /// Rate limiters keyed by rule ID
    rate_limiters: DashMap<String, Arc<TokenBucket>>,
    /// Sliding window limiters keyed by rule ID
    #[allow(dead_code)]
    sliding_limiters: DashMap<String, Arc<SlidingWindowLimiter>>,
    /// Connection limiter
    connection_limiter: ConnectionLimiter,
    /// Default rate limiter
    default_limiter: TokenBucket,
    /// Cached rate rules
    cached_rate_rules: RwLock<Vec<RateLimitRule>>,
    /// Cached connection rules
    #[allow(dead_code)]
    cached_connection_rules: RwLock<Vec<ConnectionLimitRule>>,
    /// Statistics
    #[allow(dead_code)]
    stats: ControlStats,
    #[allow(dead_code)]
    stats_lock: RwLock<()>,
    total_requests: AtomicU64,
    allowed_requests: AtomicU64,
    rate_limited: AtomicU64,
    connection_limited: AtomicU64,
    peak_connections: AtomicU32,
}

impl DefaultControlPlugin {
    /// Create a new default control plugin with the given configuration.
    pub fn new(config: ControlPluginConfig) -> Self {
        // Local disk is the default and only built-in backend (matches Nacos).
        // Callers should inject a store rooted at the configured data
        // directory via `with_rule_store`; this fallback keeps the plugin
        // functional when none is supplied.
        let rule_store: Arc<dyn RuleStore> = Arc::new(FileRuleStore::new(DEFAULT_RULE_FILE));

        Self {
            connection_limiter: ConnectionLimiter::new(config.default_max_connections, 100, 10),
            default_limiter: TokenBucket::new(config.default_tps, config.default_tps),
            config,
            rule_store,
            rate_limiters: DashMap::new(),
            sliding_limiters: DashMap::new(),
            cached_rate_rules: RwLock::new(Vec::new()),
            cached_connection_rules: RwLock::new(Vec::new()),
            stats: ControlStats::default(),
            stats_lock: RwLock::new(()),
            total_requests: AtomicU64::new(0),
            allowed_requests: AtomicU64::new(0),
            rate_limited: AtomicU64::new(0),
            connection_limited: AtomicU64::new(0),
            peak_connections: AtomicU32::new(0),
        }
    }

    /// Replace the rule store used by this plugin and return `self`.
    pub fn with_rule_store(mut self, store: Arc<dyn RuleStore>) -> Self {
        self.rule_store = store;
        self
    }

    fn match_rule_target(
        &self,
        rule_value: &str,
        target_value: &str,
        match_type: &RuleMatchType,
    ) -> bool {
        match match_type {
            RuleMatchType::All => true,
            RuleMatchType::Exact => rule_value == target_value,
            RuleMatchType::Prefix => target_value.starts_with(rule_value),
            RuleMatchType::Regex => Regex::new(rule_value)
                .map(|re| re.is_match(target_value))
                .unwrap_or(false),
        }
    }

    fn find_matching_rate_rule<'a>(
        &self,
        ctx: &ControlContext,
        rules: &'a [RateLimitRule],
    ) -> Option<&'a RateLimitRule> {
        rules.iter().find(|rule| {
            if !rule.enabled {
                return false;
            }

            let target_value = match ctx.get_target_value(&rule.target_type) {
                Some(v) => v,
                None => return false,
            };

            self.match_rule_target(&rule.target_value, target_value, &rule.match_type)
        })
    }

    #[allow(dead_code)]
    fn find_matching_connection_rule<'a>(
        &self,
        ctx: &ControlContext,
        rules: &'a [ConnectionLimitRule],
    ) -> Option<&'a ConnectionLimitRule> {
        rules.iter().find(|rule| {
            if !rule.enabled {
                return false;
            }

            let target_value = match ctx.get_target_value(&rule.target_type) {
                Some(v) => v,
                None => return false,
            };

            self.match_rule_target(&rule.target_value, target_value, &rule.match_type)
        })
    }

    fn get_or_create_rate_limiter(&self, rule: &RateLimitRule) -> Arc<TokenBucket> {
        self.rate_limiters
            .entry(rule.id.clone())
            .or_insert_with(|| Arc::new(TokenBucket::new(rule.max_tps, rule.burst_size)))
            .clone()
    }

    fn update_peak_connections(&self) {
        let current = self.connection_limiter.current_count();
        let mut peak = self.peak_connections.load(Ordering::Relaxed);
        while current > peak {
            match self.peak_connections.compare_exchange_weak(
                peak,
                current,
                Ordering::SeqCst,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(new_peak) => peak = new_peak,
            }
        }
    }
}

#[async_trait]
impl Plugin for DefaultControlPlugin {
    fn name(&self) -> &str {
        "control"
    }

    async fn init(&self) -> anyhow::Result<()> {
        self.reload_rules().await?;
        tracing::info!("Control plugin initialized");
        Ok(())
    }

    async fn shutdown(&self) -> anyhow::Result<()> {
        tracing::info!("Control plugin shutdown");
        Ok(())
    }
}

#[async_trait]
impl ControlPlugin for DefaultControlPlugin {
    async fn check_rate_limit(&self, ctx: &ControlContext) -> RateLimitResult {
        if !self.config.enabled {
            return RateLimitResult {
                allowed: true,
                ..Default::default()
            };
        }

        self.total_requests.fetch_add(1, Ordering::Relaxed);

        // Snapshot rules and release the read guard before awaiting the limiter
        // so rule refreshes cannot be stalled by rate-limit acquisitions.
        let rules = self.cached_rate_rules.read().await.clone();

        if let Some(rule) = self.find_matching_rate_rule(ctx, &rules) {
            let limiter = self.get_or_create_rate_limiter(rule);
            let allowed = limiter.try_acquire(1);

            if allowed {
                self.allowed_requests.fetch_add(1, Ordering::Relaxed);
            } else {
                self.rate_limited.fetch_add(1, Ordering::Relaxed);
            }

            RateLimitResult {
                allowed,
                remaining: limiter.remaining(),
                limit: rule.max_tps,
                reset_seconds: rule.window_seconds,
                matched_rule: Some(rule.id.clone()),
                action: rule.exceed_action.clone(),
                delay_ms: 0,
            }
        } else {
            // Use default limiter
            let allowed = self.default_limiter.try_acquire(1);

            if allowed {
                self.allowed_requests.fetch_add(1, Ordering::Relaxed);
            } else {
                self.rate_limited.fetch_add(1, Ordering::Relaxed);
            }

            RateLimitResult {
                allowed,
                remaining: self.default_limiter.remaining(),
                limit: self.config.default_tps,
                reset_seconds: 1,
                matched_rule: None,
                action: ExceedAction::Reject,
                delay_ms: 0,
            }
        }
    }

    async fn check_connection_limit(&self, ctx: &ControlContext) -> ConnectionLimitResult {
        if !self.config.enabled {
            return ConnectionLimitResult {
                allowed: true,
                ..Default::default()
            };
        }

        let result = self
            .connection_limiter
            .try_acquire(ctx.client_ip.as_deref(), ctx.client_id.as_deref());

        if result.allowed {
            self.update_peak_connections();
        } else {
            self.connection_limited.fetch_add(1, Ordering::Relaxed);
        }

        result
    }

    async fn release_connection(&self, ctx: &ControlContext) {
        self.connection_limiter
            .release(ctx.client_ip.as_deref(), ctx.client_id.as_deref());
    }

    async fn get_stats(&self) -> ControlStats {
        let (rate_count, conn_count) = self.rule_store.get_counts().await.unwrap_or((0, 0));

        ControlStats {
            total_requests: self.total_requests.load(Ordering::Relaxed),
            allowed_requests: self.allowed_requests.load(Ordering::Relaxed),
            rate_limited_requests: self.rate_limited.load(Ordering::Relaxed),
            connection_limited_requests: self.connection_limited.load(Ordering::Relaxed),
            active_connections: self.connection_limiter.current_count(),
            peak_connections: self.peak_connections.load(Ordering::Relaxed),
            active_rate_rules: rate_count as u32,
            active_connection_rules: conn_count as u32,
        }
    }

    async fn reload_rules(&self) -> anyhow::Result<()> {
        // Pull the durable state in first, otherwise a restarted node would
        // serve an empty rule set and overwrite the persisted rules on the
        // next write.
        self.rule_store.reload_from_disk().await?;

        let rate_rules = self.rule_store.list_rate_rules().await?;
        let connection_rules = self.rule_store.list_connection_rules().await?;

        *self.cached_rate_rules.write().await = rate_rules;
        *self.cached_connection_rules.write().await = connection_rules;

        tracing::debug!("Control rules reloaded");
        Ok(())
    }

    async fn save_rate_rule(&self, mut rule: RateLimitRule) -> anyhow::Result<String> {
        // The rule ID is the key of both the store and the per-rule limiter,
        // so it must never be left empty.
        if rule.id.is_empty() {
            rule.id = uuid::Uuid::new_v4().to_string();
        }

        self.rule_store.save_rate_rule(rule.clone()).await?;
        // Refresh the cache so the rule takes effect on the next request
        // instead of waiting for the next reload tick.
        self.reload_rules().await?;

        Ok(rule.id)
    }

    async fn delete_rate_rule(&self, id: &str) -> anyhow::Result<bool> {
        let deleted = self.rule_store.delete_rate_rule(id).await?;

        if deleted {
            // Drop the cached limiter; otherwise a re-created rule with the
            // same ID would inherit the old bucket state.
            self.rate_limiters.remove(id);
            self.reload_rules().await?;
        }

        Ok(deleted)
    }

    async fn list_rate_rules(&self) -> anyhow::Result<Vec<RateLimitRule>> {
        self.rule_store.list_rate_rules().await
    }
}

/// Connection guard that automatically releases connection on drop
pub struct ConnectionGuard {
    plugin: Arc<dyn ControlPlugin>,
    ctx: ControlContext,
}

impl ConnectionGuard {
    /// Create a new connection guard bound to a plugin and its control context.
    pub fn new(plugin: Arc<dyn ControlPlugin>, ctx: ControlContext) -> Self {
        Self { plugin, ctx }
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        let plugin = self.plugin.clone();
        let ctx = self.ctx.clone();
        tokio::spawn(async move {
            plugin.release_connection(&ctx).await;
        });
    }
}

/// Start background rule refresh task
pub fn start_rule_refresh_task(
    plugin: Arc<dyn ControlPlugin>,
    interval_seconds: u64,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(interval_seconds));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            if let Err(e) = plugin.reload_rules().await {
                tracing::error!("Failed to reload control rules: {}", e);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_token_bucket() {
        let bucket = TokenBucket::new(10, 10);

        // Should allow 10 requests
        for _ in 0..10 {
            assert!(bucket.try_acquire(1));
        }

        // 11th should fail
        assert!(!bucket.try_acquire(1));
    }

    /// Concurrent refills must credit the elapsed interval only once.
    #[test]
    fn test_concurrent_refill_credits_interval_once() {
        let mut bucket = TokenBucket::new(1, 10);
        for _ in 0..10 {
            assert!(bucket.try_acquire(1));
        }
        assert!(!bucket.try_acquire(1));

        // Simulate 1 second of elapsed time so exactly one whole token is due.
        bucket.start = Instant::now() - Duration::from_secs(1);
        let bucket = Arc::new(bucket);

        let handles: Vec<_> = (0..16)
            .map(|_| {
                let bucket = bucket.clone();
                std::thread::spawn(move || bucket.try_acquire(1))
            })
            .collect();
        let allowed = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .filter(|allowed| *allowed)
            .count();
        assert_eq!(allowed, 1, "only one refill window may be credited");
    }

    #[tokio::test]
    async fn test_connection_limiter() {
        let limiter = ConnectionLimiter::new(5, 3, 2);

        // Acquire 5 connections
        for i in 0..5 {
            let result = limiter.try_acquire(Some(&format!("ip-{}", i % 2)), None);
            assert!(result.allowed, "Connection {} should be allowed", i);
        }

        // 6th should fail (global limit)
        let result = limiter.try_acquire(Some("new-ip"), None);
        assert!(!result.allowed);

        // Release one
        limiter.release(Some("ip-0"), None);

        // Now it should work
        let result = limiter.try_acquire(Some("new-ip"), None);
        assert!(result.allowed);
    }

    #[tokio::test]
    async fn test_per_ip_limit() {
        let limiter = ConnectionLimiter::new(100, 2, 100);

        // Same IP, should allow 2
        assert!(limiter.try_acquire(Some("192.168.1.1"), None).allowed);
        assert!(limiter.try_acquire(Some("192.168.1.1"), None).allowed);

        // 3rd from same IP should fail
        assert!(!limiter.try_acquire(Some("192.168.1.1"), None).allowed);

        // Different IP should work
        assert!(limiter.try_acquire(Some("192.168.1.2"), None).allowed);
    }

    #[tokio::test]
    async fn test_default_control_plugin() {
        let config = ControlPluginConfig {
            default_tps: 5,
            ..Default::default()
        };

        // Use a throwaway rule file so the test never reads or writes
        // `control_rules.json` in the working directory.
        let rule_file = std::env::temp_dir()
            .join(format!("batata-ctrl-test-{}.json", uuid::Uuid::new_v4()))
            .to_string_lossy()
            .to_string();

        let plugin = DefaultControlPlugin::new(config)
            .with_rule_store(Arc::new(FileRuleStore::new(rule_file.clone())));
        plugin.init().await.unwrap();

        let ctx = ControlContext::new().with_ip("192.168.1.1");

        // Should allow 5 requests
        for _ in 0..5 {
            let result = plugin.check_rate_limit(&ctx).await;
            assert!(result.allowed);
        }

        // 6th should be rate limited
        let result = plugin.check_rate_limit(&ctx).await;
        assert!(!result.allowed);

        let stats = plugin.get_stats().await;
        assert_eq!(stats.total_requests, 6);
        assert_eq!(stats.allowed_requests, 5);
        assert_eq!(stats.rate_limited_requests, 1);
    }

    #[tokio::test]
    async fn test_rate_rule_crud_is_persisted_and_matched() {
        use crate::control::model::{RuleMatchType, RuleTargetType};

        let rule_file = std::env::temp_dir()
            .join(format!("batata-ctrl-crud-{}.json", uuid::Uuid::new_v4()))
            .to_string_lossy()
            .to_string();

        let plugin = DefaultControlPlugin::new(ControlPluginConfig {
            default_tps: 100_000,
            ..Default::default()
        })
        .with_rule_store(Arc::new(FileRuleStore::new(rule_file.clone())));
        plugin.init().await.unwrap();

        assert!(plugin.list_rate_rules().await.unwrap().is_empty());

        // No ID supplied: the plugin must assign one instead of storing the
        // rule under an empty key.
        let id = plugin
            .save_rate_rule(RateLimitRule {
                name: "limit-ip".to_string(),
                target_type: RuleTargetType::Ip,
                match_type: RuleMatchType::Exact,
                target_value: "10.0.0.5".to_string(),
                max_tps: 3,
                burst_size: 3,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(!id.is_empty());

        let rules = plugin.list_rate_rules().await.unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].id, id);

        // The rule must reach the cache used by the request path, not just
        // the backing store.
        let ctx = ControlContext::new().with_ip("10.0.0.5");
        let result = plugin.check_rate_limit(&ctx).await;
        assert_eq!(result.matched_rule, Some(id.clone()));
        assert_eq!(result.limit, 3);

        assert!(plugin.delete_rate_rule(&id).await.unwrap());
        assert!(plugin.list_rate_rules().await.unwrap().is_empty());
        assert!(!plugin.delete_rate_rule(&id).await.unwrap());

        let result = plugin.check_rate_limit(&ctx).await;
        assert_eq!(result.matched_rule, None);

        let _ = tokio::fs::remove_file(rule_file).await;
    }

    #[test]
    fn test_sliding_window() {
        let limiter = SlidingWindowLimiter::new(5, 1);

        // Should allow 5 requests
        for _ in 0..5 {
            assert!(limiter.try_acquire());
        }

        // 6th should fail
        assert!(!limiter.try_acquire());
    }
}
