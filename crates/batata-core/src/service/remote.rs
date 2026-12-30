use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use dashmap::DashMap;
use tonic::{Request, Status};

use crate::model::{Connection, ConnectionMeta, GrpcClient};

/// Listener for connection lifecycle events.
///
/// Implementors are notified when connections are established or closed,
/// enabling custom logic such as logging, metrics collection, or resource cleanup.
#[async_trait::async_trait]
pub trait ConnectionEventListener: Send + Sync {
    /// Called when a new connection is established.
    async fn on_connected(&self, connection_id: &str, meta: &ConnectionMeta);
    /// Called when a connection is closed.
    async fn on_disconnected(&self, connection_id: &str, meta: &ConnectionMeta);
}

/// Context Interceptor.
pub fn context_interceptor<T>(mut request: Request<T>) -> Result<Request<T>, Status> {
    let mut connection = Connection::default();

    let (remote_ip, remote_port) = match request.remote_addr() {
        Some(addr) => (addr.ip().to_string(), addr.port()),
        None => ("unknown".to_string(), 0),
    };

    // Use deterministic connection_id based on remote address only.
    // In gRPC over HTTP/2, both unary RPCs and bidirectional streams share
    // the same TCP connection (same remote IP:port), so this ensures
    // consistent connection_id across all request types from the same client.
    let mut conn_id = String::with_capacity(remote_ip.len() + 6);
    conn_id.push_str(&remote_ip);
    conn_id.push('_');
    conn_id.push_str(&remote_port.to_string());
    connection.meta_info.connection_id = conn_id;
    connection.meta_info.remote_ip = remote_ip;
    connection.meta_info.remote_port = remote_port;

    let local_port = request.local_addr().map(|a| a.port()).unwrap_or(0);

    connection.meta_info.local_port = local_port;

    request.extensions_mut().insert(connection);

    Ok(request)
}

/// Maximum idle time before a connection is considered stale (milliseconds).
const STALE_CONNECTION_THRESHOLD_MS: u64 = 60_000;

/// Default timeout for push_message operations (milliseconds).
const DEFAULT_PUSH_TIMEOUT_MS: u64 = 5_000;
/// Default max consecutive push timeouts before circuit breaker closes the connection.
/// 0 = disabled (never close connections due to timeouts).
const DEFAULT_MAX_PUSH_TIMEOUTS: u32 = 5;

/// Connection limit checker trait for pluggable connection control.
#[async_trait::async_trait]
pub trait ConnectionLimitChecker: Send + Sync {
    /// Check if a new connection should be allowed.
    /// Returns true if allowed, false if the connection should be rejected.
    async fn check_connection(&self, client_ip: &str, client_id: &str) -> bool;

    /// Release a connection slot when a client disconnects.
    async fn release_connection(&self, client_ip: &str, client_id: &str);
}

/// Represents Connection Manager.
pub struct ConnectionManager {
    clients: Arc<DashMap<String, Arc<GrpcClient>>>,
    listeners: Arc<RwLock<Vec<Arc<dyn ConnectionEventListener>>>>,
    connection_limit_checker: std::sync::Mutex<Option<Arc<dyn ConnectionLimitChecker>>>,
    /// Timeout for push_message operations
    push_timeout: std::time::Duration,
    /// Per-connection consecutive timeout counter for circuit breaker
    timeout_counters: Arc<DashMap<String, AtomicU32>>,
    /// Max consecutive push timeouts before closing a connection (0 = disabled)
    max_push_timeouts: u32,
    /// Hard limit on total connections (0 = unlimited)
    max_connections: usize,
    /// Atomic counter for connection count, avoids O(shard_count) DashMap::len()
    connection_count: Arc<AtomicUsize>,
    /// Recent `NotifySubscriberRequest` pushes keyed by `group@@service`,
    /// recording push time and target connection IDs. Upstream Nacos merges
    /// `ServiceChangedEvent` and `ServiceSubscribedEvent` into a single
    /// `PushDelayTask` per service (`PushDelayTask.merge`); tracking recent
    /// pushes lets the delayed subscribe snapshot collapse into an already
    /// delivered change push instead of emitting a duplicate.
    service_snapshot_pushes: Arc<DashMap<String, (Instant, Vec<String>)>>,
}

impl Default for ConnectionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ConnectionManager {
    /// Creates a new instance.
    pub fn new() -> Self {
        Self {
            clients: Arc::new(DashMap::new()),
            listeners: Arc::new(RwLock::new(Vec::new())),
            connection_limit_checker: std::sync::Mutex::new(None),
            push_timeout: std::time::Duration::from_millis(DEFAULT_PUSH_TIMEOUT_MS),
            timeout_counters: Arc::new(DashMap::new()),
            max_push_timeouts: DEFAULT_MAX_PUSH_TIMEOUTS,
            max_connections: 0,
            connection_count: Arc::new(AtomicUsize::new(0)),
            service_snapshot_pushes: Arc::new(DashMap::new()),
        }
    }

    /// Builds an instance from the given arc.
    pub fn from_arc(clients: Arc<DashMap<String, Arc<GrpcClient>>>) -> Self {
        let count = clients.len();
        Self {
            clients,
            listeners: Arc::new(RwLock::new(Vec::new())),
            connection_limit_checker: std::sync::Mutex::new(None),
            push_timeout: std::time::Duration::from_millis(DEFAULT_PUSH_TIMEOUT_MS),
            timeout_counters: Arc::new(DashMap::new()),
            max_push_timeouts: DEFAULT_MAX_PUSH_TIMEOUTS,
            max_connections: 0,
            connection_count: Arc::new(AtomicUsize::new(count)),
            service_snapshot_pushes: Arc::new(DashMap::new()),
        }
    }

    /// Set the max consecutive push timeouts before closing a connection (0 = disabled)
    pub fn set_max_push_timeouts(&mut self, max: u32) {
        self.max_push_timeouts = max;
    }

    /// Set the hard limit on total connections (0 = unlimited)
    pub fn set_max_connections(&mut self, max: usize) {
        self.max_connections = max;
    }

    /// Set the push message timeout
    pub fn set_push_timeout(&mut self, timeout: std::time::Duration) {
        self.push_timeout = timeout;
    }

    /// Set the connection limit checker for controlling max connections.
    pub fn set_connection_limit_checker(&self, checker: Arc<dyn ConnectionLimitChecker>) {
        if let Ok(mut guard) = self.connection_limit_checker.lock() {
            *guard = Some(checker);
        }
    }

    /// Get the connection limit checker (clone of Arc, lock-free after extraction).
    fn get_limit_checker(&self) -> Option<Arc<dyn ConnectionLimitChecker>> {
        self.connection_limit_checker
            .lock()
            .ok()
            .and_then(|g| g.clone())
    }

    /// Register a connection event listener.
    pub fn add_listener(&self, listener: Arc<dyn ConnectionEventListener>) {
        if let Ok(mut listeners) = self.listeners.write() {
            listeners.push(listener);
        }
    }

    /// Collect listener Arc clones (cheap) under a short read-lock, then call outside the lock.
    fn snapshot_listeners(&self) -> Vec<Arc<dyn ConnectionEventListener>> {
        self.listeners.read().map(|l| l.clone()).unwrap_or_default()
    }

    /// Notify all listeners of a new connection.
    async fn fire_connected(&self, connection_id: &str, meta: &ConnectionMeta) {
        for listener in &self.snapshot_listeners() {
            listener.on_connected(connection_id, meta).await;
        }
    }

    /// Notify all listeners of a disconnection.
    async fn fire_disconnected(&self, connection_id: &str, meta: &ConnectionMeta) {
        for listener in &self.snapshot_listeners() {
            listener.on_disconnected(connection_id, meta).await;
        }
    }

    /// Registers the .
    pub async fn register(&self, connection_id: &str, client: GrpcClient) -> bool {
        if self.clients.contains_key(connection_id) {
            tracing::debug!(connection_id, "Connection already registered, skipping");
            return true;
        }

        // Hard limit on total connections (O(1) via atomic counter)
        let current = self.connection_count.load(Ordering::Relaxed);
        if self.max_connections > 0 && current >= self.max_connections {
            tracing::warn!(
                connection_id,
                current,
                max = self.max_connections,
                "Connection rejected: hard connection limit reached"
            );
            return false;
        }

        // Initialize last_active to current time to prevent premature stale ejection
        client.connection.last_active.touch();

        // Check plugin-based connection limit before registering
        let meta = client.connection.meta_info.clone();
        if let Some(checker) = self.get_limit_checker()
            && !checker
                .check_connection(&meta.client_ip, connection_id)
                .await
        {
            tracing::warn!(
                connection_id,
                client_ip = %meta.client_ip,
                "Connection rejected: server is over connection limit"
            );
            return false;
        }

        tracing::info!(
            connection_id,
            client_ip = %meta.client_ip,
            app_name = %meta.app_name,
            "Registered new gRPC client connection"
        );
        self.clients
            .insert(connection_id.to_string(), Arc::new(client));
        let count = self.connection_count.fetch_add(1, Ordering::Relaxed) + 1;
        metrics::counter!("grpc_connections_established_total").increment(1);
        metrics::gauge!("grpc_connections_active").set(count as f64);
        self.fire_connected(connection_id, &meta).await;

        true
    }

    /// Deregisters the unregister.
    pub async fn unregister(&self, connection_id: &str) {
        self.timeout_counters.remove(connection_id);
        if let Some((_, client)) = self.clients.remove(connection_id) {
            let count = self.connection_count.fetch_sub(1, Ordering::Relaxed) - 1;
            metrics::counter!("grpc_connections_closed_total").increment(1);
            metrics::gauge!("grpc_connections_active").set(count as f64);
            // Release connection slot in the limiter
            if let Some(checker) = self.get_limit_checker() {
                checker
                    .release_connection(&client.connection.meta_info.client_ip, connection_id)
                    .await;
            }
            self.fire_disconnected(connection_id, &client.connection.meta_info)
                .await;
        }
    }

    /// Get the current number of connected clients (O(1) via atomic counter)
    pub fn connection_count(&self) -> usize {
        self.connection_count.load(Ordering::Relaxed)
    }

    /// Record a delivered `NotifySubscriberRequest` snapshot for upstream-aligned
    /// subscribe/change push coalescing.
    fn record_service_snapshot_push(
        &self,
        connection_id: &str,
        payload: &batata_api::grpc::Payload,
    ) {
        if payload.metadata.as_ref().map(|m| m.r#type.as_str()) != Some("NotifySubscriberRequest") {
            return;
        }
        let Some(body) = payload.body.as_ref() else {
            return;
        };
        let Ok(json) = serde_json::from_slice::<serde_json::Value>(&body.value) else {
            return;
        };
        let Some(info) = json.get("serviceInfo") else {
            return;
        };
        let group = info.get("groupName").and_then(|v| v.as_str()).unwrap_or("");
        let name = info.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if name.is_empty() {
            return;
        }
        let grouped_name = if name.contains("@@") {
            name.to_string()
        } else {
            format!("{}@@{}", group, name)
        };
        let now = Instant::now();
        let mut entry = self
            .service_snapshot_pushes
            .entry(grouped_name)
            .or_insert_with(|| (now, Vec::new()));
        // Bounded retention: only the most recent push window matters.
        if now.duration_since(entry.0).as_secs() > 5 {
            entry.0 = now;
            entry.1.clear();
        }
        if !entry.1.iter().any(|id| id == connection_id) {
            entry.1.push(connection_id.to_string());
        }
    }

    /// True when a `NotifySubscriberRequest` snapshot was pushed to
    /// `connection_id` for `group@@service` at or after `since`.
    ///
    /// Mirrors upstream `PushDelayTask.merge`: a pending delayed subscribe
    /// push collapses into a service-change push delivered in the same window.
    pub fn had_recent_service_snapshot_push(
        &self,
        grouped_service_name: &str,
        connection_id: &str,
        since: Instant,
    ) -> bool {
        self.service_snapshot_pushes
            .get(grouped_service_name)
            .is_some_and(|entry| entry.0 >= since && entry.1.iter().any(|id| id == connection_id))
    }

    /// Push a message to a specific connection.
    ///
    /// Returns true if the message was sent successfully, false if the connection doesn't exist
    /// or the send failed.
    pub async fn push_message(
        &self,
        connection_id: &str,
        payload: batata_api::grpc::Payload,
    ) -> bool {
        self.record_service_snapshot_push(connection_id, &payload);
        if let Some(client) = self.clients.get(connection_id) {
            match tokio::time::timeout(self.push_timeout, client.tx.send(Ok(payload))).await {
                Ok(Ok(_)) => {
                    tracing::debug!(connection_id, "Message pushed successfully");
                    // Reset timeout counter on success
                    if self.max_push_timeouts > 0
                        && let Some(counter) = self.timeout_counters.get(connection_id)
                    {
                        counter.store(0, Ordering::Relaxed);
                    }
                    true
                }
                Ok(Err(e)) => {
                    tracing::warn!(connection_id, error = %e, "Failed to push message, channel closed");
                    false
                }
                Err(_) => {
                    tracing::warn!(connection_id, "Push message timeout, client may be slow");
                    // Circuit breaker: track consecutive timeouts
                    if self.max_push_timeouts > 0 {
                        let count = self
                            .timeout_counters
                            .entry(connection_id.to_string())
                            .or_insert_with(|| AtomicU32::new(0))
                            .fetch_add(1, Ordering::Relaxed)
                            + 1;
                        if count >= self.max_push_timeouts {
                            tracing::warn!(
                                connection_id,
                                count,
                                max = self.max_push_timeouts,
                                "Circuit breaker: closing slow connection after consecutive timeouts"
                            );
                            // Drop the client ref before unregistering
                            drop(client);
                            self.unregister(connection_id).await;
                        }
                    }
                    false
                }
            }
        } else {
            tracing::debug!(connection_id, "Connection not found for push");
            false
        }
    }

    /// Push a message to multiple connections with bounded concurrency.
    ///
    /// Uses chunked concurrent pushes to limit concurrent operations to 256,
    /// preventing overwhelming the server when a config change affects many subscribers.
    /// Returns the number of successful sends.
    pub async fn push_message_to_many(
        &self,
        connection_ids: &[String],
        payload: batata_api::grpc::Payload,
    ) -> usize {
        if connection_ids.is_empty() {
            return 0;
        }

        // Single recipient: no clone needed
        if connection_ids.len() == 1 {
            return usize::from(self.push_message(&connection_ids[0], payload).await);
        }

        // For small fan-out, use sequential sending to avoid task overhead.
        // Last recipient gets the owned payload to avoid one clone.
        if connection_ids.len() <= 8 {
            let mut success_count = 0;
            let (last, rest) = connection_ids.split_last().unwrap();
            for connection_id in rest {
                if self.push_message(connection_id, payload.clone()).await {
                    success_count += 1;
                }
            }
            if self.push_message(last, payload).await {
                success_count += 1;
            }
            return success_count;
        }

        // For large fan-out, use bounded concurrent pushes via chunking.
        let mut success_count = 0;
        let chunks: Vec<_> = connection_ids.chunks(256).collect();
        let (last_chunk, rest_chunks) = chunks.split_last().unwrap();

        for chunk in rest_chunks {
            let futs: Vec<_> = chunk
                .iter()
                .map(|id| self.push_message(id, payload.clone()))
                .collect();
            for result in futures::future::join_all(futs).await {
                if result {
                    success_count += 1;
                }
            }
        }

        // Last chunk: last connection gets owned payload
        if !last_chunk.is_empty() {
            let (last_id, rest_ids) = last_chunk.split_last().unwrap();
            let mut futs: Vec<_> = rest_ids
                .iter()
                .map(|id| self.push_message(id, payload.clone()))
                .collect();
            futs.push(self.push_message(last_id, payload));
            for result in futures::future::join_all(futs).await {
                if result {
                    success_count += 1;
                }
            }
        }

        success_count
    }

    /// Get a client by connection ID (cheap Arc clone).
    /// Prefer `get_connection_meta()` if you only need metadata.
    pub fn get_client(&self, connection_id: &str) -> Option<Arc<GrpcClient>> {
        self.clients
            .get(connection_id)
            .map(|r| Arc::clone(r.value()))
    }

    /// Get connection metadata without cloning the entire GrpcClient.
    /// Use this when you only need to read meta_info fields (client_ip, app_name, etc.).
    pub fn get_connection_meta(&self, connection_id: &str) -> Option<ConnectionMeta> {
        self.clients
            .get(connection_id)
            .map(|r| r.connection.meta_info.clone())
    }

    /// Check if a connection exists
    pub fn has_connection(&self, connection_id: &str) -> bool {
        self.clients.contains_key(connection_id)
    }

    /// Get all connection IDs
    pub fn get_all_connection_ids(&self) -> Vec<String> {
        self.clients
            .iter()
            .map(|entry| entry.key().clone())
            .collect()
    }

    /// Send a ConnectResetRequest to a specific client, instructing it to reconnect
    /// (optionally to a different server address).
    ///
    /// Returns true if the reset request was sent successfully.
    pub async fn load_single(&self, connection_id: &str, redirect_address: Option<&str>) -> bool {
        use batata_api::remote::model::{ConnectResetRequest, RequestTrait};

        if let Some(client) = self.clients.get(connection_id) {
            let mut reset_request = ConnectResetRequest::new();
            if let Some(addr) = redirect_address
                && let Some((ip, port)) = addr.split_once(':')
            {
                reset_request.server_ip = ip.to_string();
                reset_request.server_port = port.to_string();
            }

            let payload = reset_request.build_server_push_payload();
            match client.tx.send(Ok(payload)).await {
                Ok(_) => {
                    tracing::info!(
                        connection_id,
                        redirect = ?redirect_address,
                        "ConnectResetRequest sent to client"
                    );
                    true
                }
                Err(e) => {
                    tracing::warn!(
                        connection_id,
                        error = %e,
                        "Failed to send ConnectResetRequest"
                    );
                    // Channel closed, remove the stale connection
                    drop(client);
                    self.unregister(connection_id).await;
                    false
                }
            }
        } else {
            tracing::debug!(connection_id, "Connection not found for load_single");
            false
        }
    }

    /// Eject excess connections by sending ConnectResetRequest to clients until
    /// the connection count drops to `target_count`.
    ///
    /// Returns the number of clients that were sent reset requests.
    pub async fn load_count(&self, target_count: usize, redirect_address: Option<&str>) -> usize {
        let current = self.connection_count();
        if current <= target_count {
            tracing::info!(
                current,
                target_count,
                "Connection count already within limit, no ejection needed"
            );
            return 0;
        }

        let ejecting_count = current - target_count;
        // Collect only the IDs we need to eject (avoid cloning all connection IDs)
        let ids_to_eject: Vec<String> = self
            .clients
            .iter()
            .take(ejecting_count)
            .map(|entry| entry.key().clone())
            .collect();
        let mut ejected = 0;

        for id in ids_to_eject {
            if self.load_single(&id, redirect_address).await {
                ejected += 1;
            }
        }

        tracing::info!(
            ejected,
            target_count,
            current,
            "Connection ejection completed"
        );
        ejected
    }

    /// Count the number of active connections from a given IP address.
    pub fn connections_for_ip(&self, ip: &str) -> usize {
        self.clients
            .iter()
            .filter(|entry| entry.value().connection.meta_info.client_ip == ip)
            .count()
    }

    /// Update the last active timestamp for a specific connection.
    pub fn touch_connection(&self, connection_id: &str) {
        if let Some(client) = self.clients.get(connection_id) {
            client.connection.last_active.touch();
        }
    }

    /// Start a background task that periodically checks for stale connections
    /// and ejects them using the default stale threshold.
    pub fn start_default_health_checker(self: &Arc<Self>) {
        self.start_health_checker(STALE_CONNECTION_THRESHOLD_MS);
    }

    /// Start a background task that periodically checks for stale connections
    /// and ejects them. A connection is considered stale if it has been idle
    /// for longer than the specified threshold.
    pub fn start_health_checker(self: &Arc<Self>, stale_threshold_ms: u64) {
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(20));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                manager.check_connections(stale_threshold_ms).await;
            }
        });
    }

    /// Check all connections for staleness.
    ///
    /// Following Nacos NacosRuntimeConnectionEjector logic:
    /// 1. Collect connections idle longer than the threshold
    /// 2. Send ClientDetectionRequest to each (5s timeout)
    /// 3. Only eject connections that did NOT respond successfully
    async fn check_connections(&self, stale_threshold_ms: u64) {
        use batata_api::remote::model::{ClientDetectionRequest, RequestTrait as _};

        // Only clone IDs for stale connections (avoids allocating for healthy ones)
        let outdated_ids: Vec<String> = self
            .clients
            .iter()
            .filter(|entry| entry.value().connection.idle_millis() > stale_threshold_ms)
            .map(|entry| entry.key().clone())
            .collect();

        if outdated_ids.is_empty() {
            return;
        }

        tracing::info!(
            "Connection check: {} outdated connections found, sending detection requests",
            outdated_ids.len()
        );

        // Send ClientDetectionRequest to each outdated connection.
        //
        // Nacos parity: the response arrives on the bi-stream, which refreshes
        // the connection's active time, so the second pass below can tell which
        // clients are still alive.
        let detection_timeout = std::time::Duration::from_secs(5);

        for connection_id in &outdated_ids {
            if let Some(client) = self.clients.get(connection_id) {
                let req = ClientDetectionRequest::default();
                let payload = req.build_server_push_payload();

                match tokio::time::timeout(detection_timeout, client.tx.send(Ok(payload))).await {
                    Ok(Ok(_)) => {
                        tracing::debug!("Sent detection request to {}", connection_id);
                    }
                    _ => {
                        tracing::debug!("Failed to send detection request to {}", connection_id);
                    }
                }
            }
        }

        // Wait for responses (clients respond via bi-stream which touches their last_active)
        tokio::time::sleep(detection_timeout).await;

        // Only eject connections that are STILL outdated: a client that answered
        // the detection request has refreshed its active time in the meantime.
        for id in &outdated_ids {
            if let Some(client) = self.clients.get(id) {
                if client.connection.idle_millis() > stale_threshold_ms {
                    tracing::warn!("Ejecting stale connection (no detection response): {}", id);
                    drop(client);
                    self.unregister(id).await;
                } else {
                    tracing::debug!("Connection {} responded to detection, keeping alive", id);
                }
            }
        }
    }
}

#[async_trait::async_trait]
impl crate::ClientConnectionManager for ConnectionManager {
    fn connection_count(&self) -> usize {
        self.connection_count.load(Ordering::Relaxed)
    }

    fn has_connection(&self, connection_id: &str) -> bool {
        self.clients.contains_key(connection_id)
    }

    fn get_all_connection_ids(&self) -> Vec<String> {
        self.clients
            .iter()
            .map(|entry| entry.key().clone())
            .collect()
    }

    fn get_connection_info(&self, connection_id: &str) -> Option<batata_common::ConnectionInfo> {
        self.clients.get(connection_id).map(|entry| {
            let client = entry.value();
            let meta = &client.connection.meta_info;
            batata_common::ConnectionInfo {
                connection_id: connection_id.to_string(),
                client_ip: meta.client_ip.clone(),
                client_port: meta.remote_port,
                app_name: meta.app_name.clone(),
                sdk: meta.connect_type.clone(),
                version: meta.version.clone(),
                labels: meta.labels.clone(),
                create_time: meta.create_time as u64,
                last_active_time: client.connection.last_active.get() as u64,
            }
        })
    }

    fn get_all_connection_infos(&self) -> Vec<batata_common::ConnectionInfo> {
        self.clients
            .iter()
            .map(|entry| {
                let client = entry.value();
                let meta = &client.connection.meta_info;
                batata_common::ConnectionInfo {
                    connection_id: entry.key().clone(),
                    client_ip: meta.client_ip.clone(),
                    client_port: meta.remote_port,
                    app_name: meta.app_name.clone(),
                    sdk: meta.connect_type.clone(),
                    version: meta.version.clone(),
                    labels: meta.labels.clone(),
                    create_time: meta.create_time as u64,
                    last_active_time: client.connection.last_active.get() as u64,
                }
            })
            .collect()
    }

    fn connections_for_ip(&self, ip: &str) -> usize {
        ConnectionManager::connections_for_ip(self, ip)
    }

    async fn push_message(&self, connection_id: &str, payload: batata_api::grpc::Payload) -> bool {
        ConnectionManager::push_message(self, connection_id, payload).await
    }

    async fn push_message_to_many(
        &self,
        connection_ids: &[String],
        payload: batata_api::grpc::Payload,
    ) -> usize {
        ConnectionManager::push_message_to_many(self, connection_ids, payload).await
    }

    async fn load_single(&self, connection_id: &str, redirect_address: Option<&str>) -> bool {
        ConnectionManager::load_single(self, connection_id, redirect_address).await
    }

    async fn load_count(&self, target_count: usize, redirect_address: Option<&str>) -> usize {
        ConnectionManager::load_count(self, target_count, redirect_address).await
    }

    fn touch_connection(&self, connection_id: &str) {
        ConnectionManager::touch_connection(self, connection_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::AtomicLastActive;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    fn make_test_client() -> GrpcClient {
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        GrpcClient::new(Connection::default(), tx)
    }

    fn make_test_client_with_ip(ip: &str) -> GrpcClient {
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let mut conn = Connection::default();
        conn.meta_info.client_ip = ip.to_string();
        conn.last_active = AtomicLastActive::now();
        GrpcClient::new(conn, tx)
    }

    #[test]
    fn test_connection_manager_new() {
        let mgr = ConnectionManager::new();
        assert_eq!(mgr.connection_count(), 0);
        assert!(mgr.get_all_connection_ids().is_empty());
    }

    #[test]
    fn test_recent_service_snapshot_push_coalescing() {
        let mgr = ConnectionManager::new();
        let payload = batata_api::grpc::Payload {
            metadata: Some(batata_api::grpc::Metadata {
                r#type: "NotifySubscriberRequest".to_string(),
                ..Default::default()
            }),
            body: Some(prost_types::Any {
                type_url: String::new(),
                value:
                    br#"{"serviceInfo":{"name":"my-svc","groupName":"DEFAULT_GROUP","hosts":[]}}"#
                        .to_vec(),
            }),
        };
        let since = Instant::now();
        assert!(!mgr.had_recent_service_snapshot_push(
            "DEFAULT_GROUP@@my-svc",
            "127.0.0.1_1234",
            since
        ));
        mgr.record_service_snapshot_push("127.0.0.1_1234", &payload);
        assert!(mgr.had_recent_service_snapshot_push(
            "DEFAULT_GROUP@@my-svc",
            "127.0.0.1_1234",
            since
        ));
        assert!(!mgr.had_recent_service_snapshot_push(
            "DEFAULT_GROUP@@my-svc",
            "127.0.0.1_9999",
            since
        ));
        assert!(!mgr.had_recent_service_snapshot_push(
            "DEFAULT_GROUP@@other-svc",
            "127.0.0.1_1234",
            since
        ));
    }

    #[test]
    fn test_connection_manager_default() {
        let mgr = ConnectionManager::default();
        assert_eq!(mgr.connection_count(), 0);
    }

    #[tokio::test]
    async fn test_connection_manager_register_unregister() {
        let mgr = ConnectionManager::new();
        let client = make_test_client();

        mgr.register("conn-1", client).await;
        assert_eq!(mgr.connection_count(), 1);
        assert!(mgr.has_connection("conn-1"));

        mgr.unregister("conn-1").await;
        assert_eq!(mgr.connection_count(), 0);
        assert!(!mgr.has_connection("conn-1"));
    }

    #[tokio::test]
    async fn test_connection_manager_duplicate_register() {
        let mgr = ConnectionManager::new();
        let client1 = make_test_client();
        let client2 = make_test_client();

        let result1 = mgr.register("conn-1", client1).await;
        assert!(result1);

        // Second register with same ID returns true (already exists)
        let result2 = mgr.register("conn-1", client2).await;
        assert!(result2);

        // Only one connection exists
        assert_eq!(mgr.connection_count(), 1);
    }

    #[tokio::test]
    async fn test_connection_manager_unregister_nonexistent() {
        let mgr = ConnectionManager::new();
        // Should not panic
        mgr.unregister("nonexistent").await;
        assert_eq!(mgr.connection_count(), 0);
    }

    #[tokio::test]
    async fn test_connection_manager_get_all_connection_ids() {
        let mgr = ConnectionManager::new();
        mgr.register("conn-a", make_test_client()).await;
        mgr.register("conn-b", make_test_client()).await;
        mgr.register("conn-c", make_test_client()).await;

        let mut ids = mgr.get_all_connection_ids();
        ids.sort();
        assert_eq!(ids, vec!["conn-a", "conn-b", "conn-c"]);
    }

    #[tokio::test]
    async fn test_connection_manager_has_connection() {
        let mgr = ConnectionManager::new();
        assert!(!mgr.has_connection("conn-1"));

        mgr.register("conn-1", make_test_client()).await;
        assert!(mgr.has_connection("conn-1"));

        mgr.unregister("conn-1").await;
        assert!(!mgr.has_connection("conn-1"));
    }

    #[tokio::test]
    async fn test_connection_manager_get_client() {
        let mgr = ConnectionManager::new();
        assert!(mgr.get_client("conn-1").is_none());

        mgr.register("conn-1", make_test_client()).await;
        assert!(mgr.get_client("conn-1").is_some());
    }

    // --- New tests for enhanced functionality ---

    #[test]
    fn test_connection_meta_timestamps() {
        let mut meta = ConnectionMeta::default();
        assert_eq!(meta.create_time, 0);
        assert_eq!(meta.last_active_time, 0);

        meta.initialize_timestamps();
        assert!(meta.create_time > 0);
        assert!(meta.last_active_time > 0);
        assert_eq!(meta.create_time, meta.last_active_time);

        let old_active = meta.last_active_time;
        meta.update_last_active();
        assert!(meta.get_last_active() >= old_active);
    }

    #[test]
    fn test_connection_meta_idle_millis() {
        let mut meta = ConnectionMeta::default();
        meta.initialize_timestamps();
        // Just initialized, idle time should be very small
        let idle = meta.idle_millis();
        assert!(
            idle < 1000,
            "idle_millis should be less than 1s, got {idle}"
        );
    }

    #[test]
    fn test_atomic_last_active() {
        let tracker = AtomicLastActive::now();
        assert!(tracker.get() > 0);
        let idle = tracker.idle_millis();
        assert!(idle < 1000);

        tracker.touch();
        assert!(tracker.idle_millis() < 1000);
    }

    #[test]
    fn test_connection_idle_millis() {
        let conn = Connection {
            last_active: AtomicLastActive::now(),
            ..Default::default()
        };
        assert!(conn.idle_millis() < 1000);
    }

    #[tokio::test]
    async fn test_connections_for_ip() {
        let mgr = ConnectionManager::new();
        mgr.register("conn-1", make_test_client_with_ip("10.0.0.1"))
            .await;
        mgr.register("conn-2", make_test_client_with_ip("10.0.0.1"))
            .await;
        mgr.register("conn-3", make_test_client_with_ip("10.0.0.2"))
            .await;

        assert_eq!(mgr.connections_for_ip("10.0.0.1"), 2);
        assert_eq!(mgr.connections_for_ip("10.0.0.2"), 1);
        assert_eq!(mgr.connections_for_ip("10.0.0.3"), 0);
    }

    #[tokio::test]
    async fn test_touch_connection() {
        let mgr = ConnectionManager::new();
        let client = make_test_client_with_ip("10.0.0.1");
        mgr.register("conn-1", client).await;

        mgr.touch_connection("conn-1");

        let client = mgr.get_client("conn-1").unwrap();
        assert!(client.connection.idle_millis() < 1000);
    }

    #[tokio::test]
    async fn test_check_connections_ejects_stale() {
        let mgr = ConnectionManager::new();

        // Create and register a client
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        let conn = Connection::default();
        let client = GrpcClient::new(conn, tx);

        mgr.register("stale-conn", client).await;
        assert_eq!(mgr.connection_count(), 1);

        // After registration, set last_active to epoch-0 to simulate a stale connection.
        // register() calls touch() which sets last_active to now, so we must reset it afterward.
        let client = mgr.get_client("stale-conn").unwrap();
        client.connection.last_active.set(0);

        // Check with a 1ms threshold; the connection with epoch-0 last_active is very stale
        mgr.check_connections(1).await;
        assert_eq!(mgr.connection_count(), 0);
    }

    #[tokio::test]
    async fn test_check_connections_keeps_active() {
        let mgr = ConnectionManager::new();
        let client = make_test_client_with_ip("10.0.0.1");
        mgr.register("active-conn", client).await;
        mgr.touch_connection("active-conn");

        // Check with a large threshold; active connection should remain
        mgr.check_connections(60_000).await;
        assert_eq!(mgr.connection_count(), 1);
    }

    /// Test listener that records events
    struct TestListener {
        connected_count: AtomicUsize,
        disconnected_count: AtomicUsize,
    }

    impl TestListener {
        fn new() -> Self {
            Self {
                connected_count: AtomicUsize::new(0),
                disconnected_count: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait::async_trait]
    impl ConnectionEventListener for TestListener {
        async fn on_connected(&self, _connection_id: &str, _meta: &ConnectionMeta) {
            self.connected_count.fetch_add(1, AtomicOrdering::SeqCst);
        }

        async fn on_disconnected(&self, _connection_id: &str, _meta: &ConnectionMeta) {
            self.disconnected_count.fetch_add(1, AtomicOrdering::SeqCst);
        }
    }

    #[tokio::test]
    async fn test_event_listener_fires_on_register_and_unregister() {
        let mgr = ConnectionManager::new();
        let listener = Arc::new(TestListener::new());
        mgr.add_listener(listener.clone());

        mgr.register("conn-1", make_test_client()).await;
        assert_eq!(listener.connected_count.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(listener.disconnected_count.load(AtomicOrdering::SeqCst), 0);

        mgr.unregister("conn-1").await;
        assert_eq!(listener.connected_count.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(listener.disconnected_count.load(AtomicOrdering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_event_listener_not_fired_on_duplicate_register() {
        let mgr = ConnectionManager::new();
        let listener = Arc::new(TestListener::new());
        mgr.add_listener(listener.clone());

        mgr.register("conn-1", make_test_client()).await;
        mgr.register("conn-1", make_test_client()).await; // duplicate

        // Only one connected event should fire
        assert_eq!(listener.connected_count.load(AtomicOrdering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_event_listener_not_fired_on_unregister_nonexistent() {
        let mgr = ConnectionManager::new();
        let listener = Arc::new(TestListener::new());
        mgr.add_listener(listener.clone());

        mgr.unregister("nonexistent").await;
        assert_eq!(listener.disconnected_count.load(AtomicOrdering::SeqCst), 0);
    }

    #[tokio::test]
    async fn test_multiple_listeners() {
        let mgr = ConnectionManager::new();
        let listener1 = Arc::new(TestListener::new());
        let listener2 = Arc::new(TestListener::new());
        mgr.add_listener(listener1.clone());
        mgr.add_listener(listener2.clone());

        mgr.register("conn-1", make_test_client()).await;
        assert_eq!(listener1.connected_count.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(listener2.connected_count.load(AtomicOrdering::SeqCst), 1);
    }
}
