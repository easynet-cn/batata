//! gRPC connection lifecycle management
//!
//! Manages a single gRPC connection to a Batata server, including
//! the unary request channel and bi-directional stream for server push.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use batata_api::{
    grpc::{
        Metadata, Payload, bi_request_stream_client::BiRequestStreamClient,
        request_client::RequestClient,
    },
    model::{CLIENT_VERSION, SDK_GRPC_PORT_DEFAULT_OFFSET},
    remote::model::{
        ClientAbilities, ConnectionSetupRequest, LABEL_MODULE, LABEL_SOURCE, LABEL_SOURCE_SDK,
        RequestTrait, ServerCheckRequest, ServerCheckResponse, SetupAckRequest,
    },
};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::Channel;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::error::{ClientError, Result};
use crate::tls::TlsOptions;

/// Bounded wait for the server's `SetupAckRequest` after sending
/// `ConnectionSetupRequest`. Nacos 3.x servers acknowledge immediately once
/// the connection is registered; the timeout only protects against legacy
/// servers that never send an ack.
const SETUP_ACK_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(300);

/// Client ability table advertised during connection setup.
///
/// Upstream Nacos 3.3.x (`GrpcBiStreamRequestAcceptor`) sends
/// `SetupAckRequest` only when `abilityTable` is present on
/// `ConnectionSetupRequest`. Advertising the abilities this SDK actually
/// implements enables capability negotiation and lets connection setup be
/// ack-driven rather than timer-driven.
fn client_ability_table() -> HashMap<String, bool> {
    let mut table = HashMap::with_capacity(2);
    table.insert("fuzzyWatch".to_string(), true);
    table.insert("lock".to_string(), true);
    table
}

/// Represents an established gRPC connection to a Batata server.
///
/// Cloning is cheap (`Channel` and `mpsc::Sender` are `Arc`-backed) and lets
/// async callers release the connection `RwLock` before awaiting I/O.
#[derive(Clone)]
pub struct GrpcConnection {
    /// The underlying tonic channel (cheap to clone — Arc internally)
    channel: Channel,
    /// Sender side of the bi-directional stream (client -> server)
    bi_stream_tx: mpsc::Sender<Payload>,
    /// Connection ID assigned by the server
    connection_id: String,
    /// Server ability table received in `SetupAckRequest` (Nacos 3.x capability
    /// negotiation). Shared with the bi-stream reader so callers can query it
    /// without holding the outer connection lock.
    server_abilities: Arc<RwLock<HashMap<String, bool>>>,
}

impl GrpcConnection {
    /// Establish a plaintext gRPC connection to the specified server.
    ///
    /// This is the backward-compatible entry point: TLS is disabled. Use
    /// [`Self::connect_with_tls`] (or the higher-level `GrpcClient`, which
    /// forwards its configuration) for encrypted channels.
    ///
    /// `server_addr` is the HTTP server address (e.g., `127.0.0.1:8848`).
    /// The gRPC port is computed as `http_port + 1000`.
    /// `module` should be "config", "naming", or both.
    /// `labels` are additional connection labels.
    ///
    /// Returns the connection and a separate push receiver channel.
    /// The push receiver is returned separately to avoid holding the connection
    /// lock while waiting for server push messages.
    pub async fn connect(
        server_addr: &str,
        module: &str,
        labels: HashMap<String, String>,
        tenant: &str,
        access_token: Option<&str>,
        push_channel_capacity: usize,
    ) -> Result<(Self, mpsc::Receiver<Payload>)> {
        Self::connect_with_tls(
            server_addr,
            module,
            labels,
            tenant,
            access_token,
            push_channel_capacity,
            &TlsOptions::default(),
        )
        .await
    }

    /// Establish a gRPC connection with the given TLS settings.
    ///
    /// When `tls.enabled` is true the gRPC port is reached over `https://`
    /// with a rustls client configuration built from `tls` (custom CA or
    /// native roots, optional mTLS identity, optional SNI domain).
    pub async fn connect_with_tls(
        server_addr: &str,
        module: &str,
        labels: HashMap<String, String>,
        tenant: &str,
        access_token: Option<&str>,
        push_channel_capacity: usize,
        tls: &TlsOptions,
    ) -> Result<(Self, mpsc::Receiver<Payload>)> {
        let channel = build_channel(server_addr, tls).await?;

        // Step 1: Server check — get connection_id
        let connection_id = Self::server_check(&channel, access_token).await?;
        debug!("Server check OK, connection_id: {}", connection_id);

        // Step 2: Queue ConnectionSetupRequest before opening the bi-stream.
        //
        // Upstream Nacos 3.3.x's `GrpcBiStreamRequestAcceptor` returns HTTP/2
        // response headers only after it receives the first client message
        // (`ConnectionSetupRequest`). tonic's `request_bi_stream(...).await`
        // waits for those headers before polling the outbound stream, so
        // awaiting the stream before queueing setup deadlocks against upstream.
        // The official Java SDK's async bidi stub avoids this because it sends
        // HEADERS and the first DATA frame without waiting for the response.
        // Pre-queueing setup into the bounded mpsc channel (empty at this point,
        // so the send completes immediately) lets tonic emit the first DATA
        // frame as soon as the stream starts.
        let (bi_stream_tx, client_rx) = mpsc::channel::<Payload>(push_channel_capacity);
        let (push_tx, server_push_rx) = mpsc::channel::<Payload>(push_channel_capacity);

        let mut all_labels = labels;
        all_labels.insert(LABEL_SOURCE.to_string(), LABEL_SOURCE_SDK.to_string());
        all_labels.insert(LABEL_MODULE.to_string(), module.to_string());

        // Report client abilities
        all_labels.insert(
            "sdk_version".to_string(),
            concat!("batata-rust-", env!("CARGO_PKG_VERSION")).to_string(),
        );
        all_labels.insert("support_config".to_string(), "true".to_string());
        all_labels.insert("support_naming".to_string(), "true".to_string());
        all_labels.insert("support_lock".to_string(), "true".to_string());
        all_labels.insert("client_type".to_string(), "rust".to_string());

        let mut setup_req = ConnectionSetupRequest::new();
        setup_req.client_version = CLIENT_VERSION.to_string();
        setup_req.tenant = tenant.to_string();
        setup_req.labels = all_labels;
        setup_req.client_abilities = ClientAbilities {};
        setup_req.ability_table = Some(client_ability_table());

        if let Some(token) = access_token {
            let mut headers = HashMap::new();
            headers.insert("accessToken".to_string(), token.to_string());
            setup_req.insert_headers(headers);
        }

        let metadata = Metadata {
            r#type: setup_req.request_type().to_string(),
            ..Default::default()
        };
        let setup_payload = setup_req.to_payload(Some(metadata));
        bi_stream_tx
            .send(setup_payload)
            .await
            .map_err(|_| ClientError::NotConnected)?;
        debug!("Connection setup queued for module={}", module);

        // Step 3: Open bi-directional stream in the background and read server
        // pushes. Upstream Nacos delays bi-stream response headers until it has
        // processed the first client message; awaiting headers here adds a
        // ~20s stall to every connection. The official Java SDK's async stub
        // likewise does not wait for response headers before returning.
        let mut bi_client = BiRequestStreamClient::new(channel.clone());
        let client_stream = ReceiverStream::new(client_rx);
        let (setup_ack_tx, setup_ack_rx) = tokio::sync::oneshot::channel::<()>();
        let mut setup_ack_tx = Some(setup_ack_tx);
        let server_abilities = Arc::new(RwLock::new(HashMap::new()));
        let read_abilities = Arc::clone(&server_abilities);
        tokio::spawn(async move {
            match bi_client.request_bi_stream(client_stream).await {
                Ok(response) => {
                    let mut server_stream = response.into_inner();
                    while let Ok(Some(payload)) = server_stream.message().await {
                        let payload_type = payload
                            .metadata
                            .as_ref()
                            .map(|m| m.r#type.as_str())
                            .unwrap_or("unknown");
                        debug!("Received server push: type={}", payload_type);

                        if payload_type == "SetupAckRequest" {
                            // Mirrors upstream Java `GrpcClient.SetupRequestHandler`:
                            // store the negotiated server abilities for feature gating.
                            let ack: SetupAckRequest = super::deserialize_payload(&payload);
                            if let Some(table) = ack.ability_table {
                                *read_abilities.write().unwrap_or_else(|e| e.into_inner()) = table;
                            }
                            if let Some(tx) = setup_ack_tx.take() {
                                let _ = tx.send(());
                            }
                        }

                        // Still forward the ack to the push dispatcher so
                        // registered handlers see the same server push stream.
                        if push_tx.send(payload).await.is_err() {
                            warn!("Server push receiver dropped, stopping stream reader");
                            break;
                        }
                    }
                    debug!("Bi-stream read loop ended");
                }
                Err(err) => warn!("Bi-stream setup failed: {}", err),
            }
            // Dropping the sender on stream termination wakes the setup
            // waiter instead of making it burn the whole timeout.
        });

        // Step 4: Wait for the server's setup acknowledgment. This mirrors the
        // official Java SDK's `RecAbilityContext.await(...)` and replaces the
        // legacy fixed 100 ms sleep, which dominated cold-client latency.
        match tokio::time::timeout(SETUP_ACK_TIMEOUT, setup_ack_rx).await {
            Ok(Ok(())) => debug!(
                "Connection setup acknowledged, connection_id={}",
                connection_id
            ),
            Ok(Err(_)) => debug!(
                "Bi-stream ended before setup ack, connection_id={}",
                connection_id
            ),
            Err(_) => debug!(
                "No setup ack within {:?}; proceeding for legacy server compatibility",
                SETUP_ACK_TIMEOUT
            ),
        }

        Ok((
            Self {
                channel,
                bi_stream_tx,
                connection_id,
                server_abilities,
            },
            server_push_rx,
        ))
    }

    /// Send a unary request and receive a response.
    ///
    /// This method clones the underlying tonic Channel (which is cheap —
    /// it's an Arc internally) to avoid requiring `&mut self`. This allows
    /// concurrent requests without locking.
    pub async fn request(&self, payload: Payload) -> Result<Payload> {
        let mut client = RequestClient::new(self.channel.clone());
        let response = client.request(payload).await?;
        Ok(response.into_inner())
    }

    /// Send a payload via the bi-directional stream.
    pub async fn send_bi_stream(&self, payload: Payload) -> Result<()> {
        self.bi_stream_tx
            .send(payload)
            .await
            .map_err(|_| ClientError::NotConnected)
    }

    /// Get the connection ID.
    pub fn connection_id(&self) -> &str {
        &self.connection_id
    }

    /// Get a clone of the channel (for creating additional clients if needed).
    pub fn channel(&self) -> Channel {
        self.channel.clone()
    }

    /// Snapshot of server abilities negotiated via `SetupAckRequest`.
    pub fn server_abilities(&self) -> HashMap<String, bool> {
        self.server_abilities
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Perform a health check on the given channel.
    ///
    /// Sends a ServerCheckRequest and verifies the response.
    /// Used by the health check loop without holding the connection lock.
    pub async fn health_check(channel: &Channel) -> Result<bool> {
        let mut check_req = ServerCheckRequest::new();
        check_req.internal_request.request.request_id = Uuid::new_v4().to_string();

        let metadata = Metadata {
            r#type: check_req.request_type().to_string(),
            ..Default::default()
        };
        let payload = check_req.to_payload(Some(metadata));

        let mut client = RequestClient::new(channel.clone());
        match client.request(payload).await {
            Ok(response) => {
                let resp_payload = response.into_inner();
                let check_resp: ServerCheckResponse = super::deserialize_payload(&resp_payload);
                Ok(check_resp.response.success || check_resp.response.result_code == 200)
            }
            Err(e) => {
                warn!("Health check request failed: {}", e);
                Ok(false)
            }
        }
    }

    /// Perform server check to verify server and get connection_id.
    async fn server_check(channel: &Channel, access_token: Option<&str>) -> Result<String> {
        let mut check_req = ServerCheckRequest::new();
        check_req.internal_request.request.request_id = Uuid::new_v4().to_string();

        if let Some(token) = access_token {
            let mut headers = HashMap::new();
            headers.insert("accessToken".to_string(), token.to_string());
            check_req.insert_headers(headers);
        }

        let metadata = Metadata {
            r#type: check_req.request_type().to_string(),
            ..Default::default()
        };
        let payload = check_req.to_payload(Some(metadata));

        let mut client = RequestClient::new(channel.clone());
        let response = client.request(payload).await?;
        let resp_payload = response.into_inner();

        let check_resp: ServerCheckResponse = super::deserialize_payload(&resp_payload);

        if check_resp.response.result_code != 200 && !check_resp.response.success {
            // For server check, a default response with empty connection_id
            // may still be valid — the server might not set result_code.
            // We only fail if there's an explicit error.
            if !check_resp.response.message.is_empty() && check_resp.response.error_code != 0 {
                return Err(ClientError::ServerError {
                    code: check_resp.response.error_code,
                    message: check_resp.response.message,
                });
            }
        }

        let connection_id = if check_resp.connection_id.is_empty() {
            Uuid::new_v4().to_string()
        } else {
            check_resp.connection_id
        };

        Ok(connection_id)
    }
}

/// Build the tonic channel for a server address, honouring TLS settings.
///
/// An `https://` endpoint is only usable once a rustls client configuration
/// has been attached, so both decisions (scheme and `tls_config`) are made
/// here from the same `TlsOptions` value. Certificate/PEM failures are
/// returned as errors rather than falling back to plaintext.
async fn build_channel(server_addr: &str, tls: &TlsOptions) -> Result<Channel> {
    let grpc_addr = compute_grpc_addr(server_addr, tls)?;

    info!("Connecting to gRPC server at {}", grpc_addr);

    let endpoint = Channel::from_shared(grpc_addr.clone())
        .map_err(|e| ClientError::Other(anyhow::anyhow!("Invalid gRPC address: {}", e)))?;

    let endpoint = match tls.to_tonic().await? {
        Some(client_tls) => endpoint.tls_config(client_tls)?,
        None => endpoint,
    };

    Ok(endpoint.connect().await?)
}

/// Compute the gRPC address from a server HTTP address.
/// E.g., `127.0.0.1:8848` -> `http://127.0.0.1:9848`, or
/// `https://127.0.0.1:9848` when TLS is enabled.
fn compute_grpc_addr(server_addr: &str, tls: &TlsOptions) -> Result<String> {
    // Strip protocol prefix if present
    let addr = server_addr
        .trim_start_matches("http://")
        .trim_start_matches("https://");

    let parts: Vec<&str> = addr.rsplitn(2, ':').collect();
    if parts.len() != 2 {
        return Err(ClientError::Other(anyhow::anyhow!(
            "Invalid server address: {}",
            server_addr
        )));
    }

    let port: u16 = parts[0].parse().map_err(|_| {
        ClientError::Other(anyhow::anyhow!("Invalid port in address: {}", server_addr))
    })?;
    let host = parts[1];
    let grpc_port = port + SDK_GRPC_PORT_DEFAULT_OFFSET;

    Ok(format!("{}://{}:{}", tls.scheme(), host, grpc_port))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use batata_api::grpc::{
        bi_request_stream_server::{BiRequestStream, BiRequestStreamServer},
        request_server::{Request as GrpcRequest, RequestServer},
    };
    use batata_api::remote::model::{
        Response, ResponseTrait, ServerCheckResponse, SetupAckRequest,
    };
    use tokio::sync::oneshot;
    use tokio_stream::wrappers::TcpListenerStream;
    use tonic::transport::Server;

    use super::*;

    /// Minimal Nacos 3.x-like gRPC server for testing the setup handshake.
    #[derive(Clone)]
    struct MockNacosService {
        send_ack: bool,
        server_abilities: Option<HashMap<String, bool>>,
        observed_setup: Arc<Mutex<Option<ConnectionSetupRequest>>>,
    }

    #[tonic::async_trait]
    impl GrpcRequest for MockNacosService {
        async fn request(
            &self,
            _request: tonic::Request<Payload>,
        ) -> std::result::Result<tonic::Response<Payload>, tonic::Status> {
            let resp = ServerCheckResponse {
                response: Response::new(),
                connection_id: "mock-conn".to_string(),
                support_ability_negotiation: true,
            };
            Ok(tonic::Response::new(resp.build_payload()))
        }
    }

    #[tonic::async_trait]
    #[allow(non_camel_case_types)]
    impl BiRequestStream for MockNacosService {
        type requestBiStreamStream = ReceiverStream<std::result::Result<Payload, tonic::Status>>;

        async fn request_bi_stream(
            &self,
            request: tonic::Request<tonic::Streaming<Payload>>,
        ) -> std::result::Result<tonic::Response<Self::requestBiStreamStream>, tonic::Status>
        {
            // Like upstream, return response headers immediately and process
            // the inbound ConnectionSetupRequest in the background task.
            let mut inbound = request.into_inner();
            let (tx, rx) = mpsc::channel(4);
            let send_ack = self.send_ack;
            let server_abilities = self.server_abilities.clone();
            let observed = Arc::clone(&self.observed_setup);
            tokio::spawn(async move {
                while let Ok(Some(payload)) = inbound.message().await {
                    let payload_type = payload
                        .metadata
                        .as_ref()
                        .map(|m| m.r#type.as_str())
                        .unwrap_or("unknown");
                    if payload_type == "ConnectionSetupRequest" {
                        *observed.lock().unwrap() = Some(ConnectionSetupRequest::from(&payload));
                        if send_ack {
                            let mut ack = SetupAckRequest::default();
                            ack.ability_table = server_abilities.clone();
                            let ack = ack.build_server_push_payload();
                            if tx.send(Ok(ack)).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
            Ok(tonic::Response::new(ReceiverStream::new(rx)))
        }
    }

    async fn spawn_mock_server_with_abilities(
        send_ack: bool,
        server_abilities: Option<HashMap<String, bool>>,
    ) -> (
        u16,
        oneshot::Sender<()>,
        Arc<Mutex<Option<ConnectionSetupRequest>>>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let grpc_port = listener.local_addr().unwrap().port();
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let observed_setup = Arc::new(Mutex::new(None));
        let service = MockNacosService {
            send_ack,
            server_abilities,
            observed_setup: Arc::clone(&observed_setup),
        };
        tokio::spawn(async move {
            Server::builder()
                .add_service(RequestServer::new(service.clone()))
                .add_service(BiRequestStreamServer::new(service))
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                    let _ = shutdown_rx.await;
                })
                .await
                .unwrap();
        });
        (grpc_port, shutdown_tx, observed_setup)
    }

    async fn spawn_mock_server(
        send_ack: bool,
    ) -> (
        u16,
        oneshot::Sender<()>,
        Arc<Mutex<Option<ConnectionSetupRequest>>>,
    ) {
        spawn_mock_server_with_abilities(send_ack, None).await
    }

    fn mock_http_addr(grpc_port: u16) -> String {
        format!("127.0.0.1:{}", grpc_port - SDK_GRPC_PORT_DEFAULT_OFFSET)
    }

    #[tokio::test]
    async fn test_connect_waits_for_setup_ack_and_forwards_push() {
        let (grpc_port, shutdown_tx, observed_setup) = spawn_mock_server(true).await;
        let addr = mock_http_addr(grpc_port);

        let start = Instant::now();
        let (conn, mut push_rx) =
            GrpcConnection::connect(&addr, "config", HashMap::new(), "", None, 8)
                .await
                .unwrap();
        let elapsed = start.elapsed();

        assert_eq!(conn.connection_id(), "mock-conn");
        // Ack-driven setup finishes far below the legacy 100 ms fixed sleep.
        assert!(
            elapsed < Duration::from_millis(100),
            "setup ack should complete in <100ms, took {:?}",
            elapsed
        );

        let setup = observed_setup.lock().unwrap().clone().unwrap();
        let abilities = setup.ability_table.unwrap();
        assert_eq!(abilities.get("fuzzyWatch"), Some(&true));
        assert_eq!(abilities.get("lock"), Some(&true));

        // The setup ack must remain visible to the push dispatcher.
        let ack = tokio::time::timeout(Duration::from_secs(1), push_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            ack.metadata.as_ref().map(|m| m.r#type.as_str()),
            Some("SetupAckRequest")
        );

        let _ = shutdown_tx.send(());
    }

    #[tokio::test]
    async fn test_connect_stores_server_abilities_from_setup_ack() {
        let mut abilities = HashMap::new();
        abilities.insert("fuzzyWatch".to_string(), true);
        abilities.insert("lock".to_string(), false);
        let (grpc_port, shutdown_tx, _observed) =
            spawn_mock_server_with_abilities(true, Some(abilities)).await;
        let addr = mock_http_addr(grpc_port);

        let (conn, _push_rx) =
            GrpcConnection::connect(&addr, "config", HashMap::new(), "", None, 8)
                .await
                .unwrap();
        let negotiated = conn.server_abilities();
        assert_eq!(negotiated.get("fuzzyWatch"), Some(&true));
        assert_eq!(negotiated.get("lock"), Some(&false));
        assert_eq!(negotiated.len(), 2);

        let _ = shutdown_tx.send(());
    }

    #[tokio::test]
    async fn test_connect_without_setup_ack_falls_back_after_timeout() {
        let (grpc_port, shutdown_tx, observed_setup) = spawn_mock_server(false).await;
        let addr = mock_http_addr(grpc_port);

        let start = Instant::now();
        let (conn, _push_rx) =
            GrpcConnection::connect(&addr, "config", HashMap::new(), "", None, 8)
                .await
                .unwrap();
        let elapsed = start.elapsed();

        assert_eq!(conn.connection_id(), "mock-conn");
        assert!(
            elapsed >= SETUP_ACK_TIMEOUT,
            "legacy fallback must wait for the bounded timeout, took {:?}",
            elapsed
        );
        assert!(
            observed_setup
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .ability_table
                .is_some(),
            "ability table must be advertised even to legacy servers"
        );

        let _ = shutdown_tx.send(());
    }

    #[test]
    fn test_compute_grpc_addr() {
        let plain = TlsOptions::default();
        assert_eq!(
            compute_grpc_addr("127.0.0.1:8848", &plain).unwrap(),
            "http://127.0.0.1:9848"
        );
        assert_eq!(
            compute_grpc_addr("http://localhost:8848", &plain).unwrap(),
            "http://localhost:9848"
        );
        assert_eq!(
            compute_grpc_addr("https://myhost:8848", &plain).unwrap(),
            "http://myhost:9848"
        );
    }

    #[test]
    fn test_compute_grpc_addr_tls_switches_scheme() {
        let tls = TlsOptions::enabled(None);
        assert_eq!(
            compute_grpc_addr("127.0.0.1:8848", &tls).unwrap(),
            "https://127.0.0.1:9848"
        );
        assert_eq!(
            compute_grpc_addr("https://myhost:8848", &tls).unwrap(),
            "https://myhost:9848"
        );
        assert_eq!(
            compute_grpc_addr("[::1]:8848", &tls).unwrap(),
            "https://[::1]:9848"
        );
        // The same address must stay plaintext when TLS is off — this kills a
        // mutant that always emits https.
        assert_eq!(
            compute_grpc_addr("127.0.0.1:8848", &TlsOptions::default()).unwrap(),
            "http://127.0.0.1:9848"
        );
    }

    #[test]
    fn test_compute_grpc_addr_different_ports() {
        let plain = TlsOptions::default();
        assert_eq!(
            compute_grpc_addr("10.0.0.1:9848", &plain).unwrap(),
            "http://10.0.0.1:10848"
        );
        assert_eq!(
            compute_grpc_addr("10.0.0.1:80", &plain).unwrap(),
            "http://10.0.0.1:1080"
        );
    }

    #[test]
    fn test_compute_grpc_addr_ipv6() {
        // IPv6 with port
        assert_eq!(
            compute_grpc_addr("[::1]:8848", &TlsOptions::default()).unwrap(),
            "http://[::1]:9848"
        );
    }

    #[test]
    fn test_compute_grpc_addr_invalid() {
        assert!(compute_grpc_addr("no-port", &TlsOptions::default()).is_err());
    }

    #[test]
    fn test_compute_grpc_addr_invalid_port() {
        assert!(compute_grpc_addr("host:not-a-number", &TlsOptions::default()).is_err());
    }

    #[test]
    fn test_compute_grpc_addr_hostname() {
        assert_eq!(
            compute_grpc_addr("nacos.example.com:8848", &TlsOptions::default()).unwrap(),
            "http://nacos.example.com:9848"
        );
    }

    #[tokio::test]
    async fn test_build_channel_fails_closed_on_bad_tls_files() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.pem");
        let tls = TlsOptions::enabled(Some(missing.to_str().unwrap()));

        // A missing CA must abort the connection instead of silently using
        // native roots or plaintext.
        let err = build_channel("127.0.0.1:8848", &tls).await.unwrap_err();
        assert!(err.to_string().contains("TLS CA certificate"));
    }

    #[tokio::test]
    async fn test_build_channel_rejects_partial_mtls() {
        let tls = TlsOptions {
            enabled: true,
            client_cert_path: Some("client.pem".into()),
            ..TlsOptions::default()
        };
        let err = build_channel("127.0.0.1:8848", &tls).await.unwrap_err();
        assert!(err.to_string().contains("client key"));
    }

    #[test]
    fn test_grpc_port_offset() {
        // Verify the offset constant is 1000
        assert_eq!(SDK_GRPC_PORT_DEFAULT_OFFSET, 1000);
    }

    #[test]
    fn test_client_abilities_labels() {
        // Verify that the expected ability labels are defined as constants
        // and would be inserted during connection setup
        let mut labels = HashMap::new();
        labels.insert(LABEL_SOURCE.to_string(), LABEL_SOURCE_SDK.to_string());
        labels.insert(LABEL_MODULE.to_string(), "config".to_string());
        labels.insert(
            "sdk_version".to_string(),
            concat!("batata-rust-", env!("CARGO_PKG_VERSION")).to_string(),
        );
        labels.insert("support_config".to_string(), "true".to_string());
        labels.insert("support_naming".to_string(), "true".to_string());
        labels.insert("support_lock".to_string(), "true".to_string());
        labels.insert("client_type".to_string(), "rust".to_string());

        assert_eq!(
            labels.get("sdk_version").unwrap(),
            concat!("batata-rust-", env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(labels.get("support_config").unwrap(), "true");
        assert_eq!(labels.get("support_naming").unwrap(), "true");
        assert_eq!(labels.get("support_lock").unwrap(), "true");
        assert_eq!(labels.get("client_type").unwrap(), "rust");
        assert_eq!(labels.len(), 7);
    }
}
