//! Raft network layer for gRPC-based inter-node communication.
//!
//! Implements openraft's network traits using tonic gRPC.

use crate::bincode;
use std::future::Future;
use std::time::Duration;

use openraft::errors::{NetworkError, RPCError, ReplicationClosed, StreamingError, Unreachable};
use openraft::network::{RPCOption, RaftNetworkV2};
use openraft::raft::{
    AppendEntriesRequest, AppendError, AppendResult, SnapshotResponse, TransferLeaderError,
    TransferLeaderRequest, TransferLeaderResponse, VoteRequest, VoteResponse,
};
use openraft::{BasicNode, OptionalSend};
use tonic::transport::{Channel, Endpoint};
use tracing::{debug, error, warn};

use batata_server_api::raft::{
    AppendEntriesRequest as ProtoAppendEntriesRequest,
    AppendEntriesResponse as ProtoAppendEntriesResponse, Entry as ProtoEntry, LogId as ProtoLogId,
    TransferLeaderError as ProtoTransferLeaderError,
    TransferLeaderRequest as ProtoTransferLeaderRequest, Vote as ProtoVote,
    VoteRequest as ProtoVoteRequest, raft_service_client::RaftServiceClient,
};

use super::types::{CommittedLeaderId, Entry, LogId, NodeId, Snapshot, TypeConfig, Vote};

/// Network timeout configuration for Raft gRPC connections
#[derive(Clone, Debug)]
pub struct RaftNetworkConfig {
    /// Timeout for regular RPCs (AppendEntries, Vote)
    ///
    /// Channel-level ceiling, NOT the per-request deadline: openraft 0.10.2
    /// supplies `RPCOption` for each RPC and the transport must enforce
    /// `soft_ttl()`. This value is also the fallback when openraft supplies a
    /// zero TTL. See `rpc_deadline` and `docs/raft-timing.md`.
    pub rpc_timeout: Duration,
    /// Timeout for snapshot transfer (larger due to data volume)
    pub snapshot_timeout: Duration,
    /// Connection establishment timeout
    pub connect_timeout: Duration,
    /// TCP keep-alive interval
    pub tcp_keepalive: Duration,
    /// Enable TCP_NODELAY
    pub tcp_nodelay: bool,
    /// HTTP/2 keep-alive interval
    pub http2_keepalive_interval: Duration,
    /// HTTP/2 keep-alive timeout
    pub http2_keepalive_timeout: Duration,
    /// Size of one snapshot chunk pushed to a follower
    pub snapshot_chunk_size: usize,
    /// Cap for a single Raft gRPC message, in both directions
    pub max_message_size: usize,
    /// HTTP/2 flow-control window. Must exceed `snapshot_chunk_size`, otherwise
    /// every chunk stalls waiting for WINDOW_UPDATE.
    pub http2_initial_stream_window_size: u32,
    /// HTTP/2 frame size
    pub http2_max_frame_size: u32,
}

impl Default for RaftNetworkConfig {
    fn default() -> Self {
        Self {
            rpc_timeout: Duration::from_secs(10),
            snapshot_timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(5),
            tcp_keepalive: Duration::from_secs(10),
            tcp_nodelay: true,
            http2_keepalive_interval: Duration::from_secs(10),
            http2_keepalive_timeout: Duration::from_secs(5),
            snapshot_chunk_size: super::config::DEFAULT_SNAPSHOT_CHUNK_SIZE,
            max_message_size: 4 * 1024 * 1024,
            http2_initial_stream_window_size: super::config::DEFAULT_RAFT_STREAM_WINDOW_SIZE,
            http2_max_frame_size: super::config::DEFAULT_RAFT_MAX_FRAME_SIZE,
        }
    }
}

impl RaftNetworkConfig {
    /// Create from RaftConfig
    pub fn from_raft_config(config: &super::config::RaftConfig) -> Self {
        Self {
            rpc_timeout: config.rpc_timeout(),
            snapshot_timeout: config.snapshot_transfer_timeout(),
            connect_timeout: Duration::from_secs(5),
            tcp_keepalive: Duration::from_secs(config.grpc_tcp_keepalive_secs),
            tcp_nodelay: config.grpc_tcp_nodelay,
            http2_keepalive_interval: Duration::from_secs(
                config.grpc_http2_keepalive_interval_secs,
            ),
            http2_keepalive_timeout: Duration::from_secs(config.grpc_http2_keepalive_timeout_secs),
            snapshot_chunk_size: config.effective_snapshot_chunk_size(),
            max_message_size: config.snapshot_max_message_size(),
            http2_initial_stream_window_size: super::config::DEFAULT_RAFT_STREAM_WINDOW_SIZE,
            http2_max_frame_size: super::config::DEFAULT_RAFT_MAX_FRAME_SIZE,
        }
    }
}

/// Factory for creating Raft network connections
pub struct BatataRaftNetworkFactory {
    network_config: RaftNetworkConfig,
}

impl BatataRaftNetworkFactory {
    /// Create a factory using default network timeout configuration.
    pub fn new() -> Self {
        Self {
            network_config: RaftNetworkConfig::default(),
        }
    }

    /// Create a factory with custom network timeouts
    pub fn with_config(network_config: RaftNetworkConfig) -> Self {
        Self { network_config }
    }
}

impl Default for BatataRaftNetworkFactory {
    fn default() -> Self {
        Self::new()
    }
}

impl openraft::network::RaftNetworkFactory<TypeConfig> for BatataRaftNetworkFactory {
    type Network = RaftNetworkConnection;

    async fn new_client(&mut self, _target: NodeId, node: &BasicNode) -> Self::Network {
        RaftNetworkConnection::with_config(node.addr.clone(), self.network_config.clone())
    }

    // These overrides make the V2 role separation explicit. Every call builds
    // a fresh connection handle with its own lazily-created tonic channel; no
    // client is shared with replication. HTTP/2 multiplexes streams, but a
    // stalled snapshot or heartbeat still cannot occupy a separate HTTP/1
    // connection here. Keeping the hooks overridden also makes a future move
    // to a shared channel pool a deliberate change instead of a silent one.
    async fn new_heartbeat_client(&mut self, target: NodeId, node: &BasicNode) -> Self::Network {
        self.new_client(target, node).await
    }

    async fn new_snapshot_client(&mut self, target: NodeId, node: &BasicNode) -> Self::Network {
        self.new_client(target, node).await
    }
}

/// A network connection to a remote Raft node
pub struct RaftNetworkConnection {
    addr: String,
    client: Option<RaftServiceClient<Channel>>,
    /// Dedicated client for snapshot transfer: it needs a far longer per
    /// request timeout than the regular RPCs share.
    snapshot_client: Option<RaftServiceClient<Channel>>,
    network_config: RaftNetworkConfig,
}

impl RaftNetworkConnection {
    /// Create a new connection handle for the given remote address using default network timeouts.
    pub fn new(addr: String) -> Self {
        Self {
            addr,
            client: None,
            snapshot_client: None,
            network_config: RaftNetworkConfig::default(),
        }
    }

    /// Create with custom network configuration
    pub fn with_config(addr: String, network_config: RaftNetworkConfig) -> Self {
        Self {
            addr,
            client: None,
            snapshot_client: None,
            network_config,
        }
    }

    /// Build an endpoint with the transport settings every Raft RPC wants.
    ///
    /// The caller picks the timeout, because a snapshot transfer needs a much
    /// longer one than an ordinary AppendEntries.
    fn endpoint(&self, timeout: Duration) -> Result<Endpoint, NetworkError<TypeConfig>> {
        let endpoint = format!("http://{}", self.addr);
        debug!("Connecting to Raft node at {}", endpoint);

        Ok(Channel::from_shared(endpoint)
            .map_err(|e| NetworkError::new(&e))?
            .connect_timeout(self.network_config.connect_timeout)
            .timeout(timeout)
            .tcp_keepalive(Some(self.network_config.tcp_keepalive))
            .tcp_nodelay(self.network_config.tcp_nodelay)
            .http2_keep_alive_interval(self.network_config.http2_keepalive_interval)
            .keep_alive_timeout(self.network_config.http2_keepalive_timeout)
            // Without an explicit window the HTTP/2 default (64 KiB) applies,
            // which is smaller than one snapshot chunk and stalls the transfer.
            .initial_stream_window_size(self.network_config.http2_initial_stream_window_size)
            .initial_connection_window_size(
                self.network_config.http2_initial_stream_window_size * 2,
            )
            .max_frame_size(self.network_config.http2_max_frame_size))
    }

    /// Wrap a channel so a whole snapshot chunk fits in a single gRPC message.
    fn wrap_client(channel: Channel, max_message_size: usize) -> RaftServiceClient<Channel> {
        RaftServiceClient::new(channel)
            .max_decoding_message_size(max_message_size)
            .max_encoding_message_size(max_message_size)
    }

    /// Ensure we have a connected client for ordinary RPCs
    async fn ensure_client(
        &mut self,
    ) -> Result<&mut RaftServiceClient<Channel>, NetworkError<TypeConfig>> {
        if self.client.is_none() {
            let channel = self
                .endpoint(self.network_config.rpc_timeout)?
                .connect()
                .await
                .map_err(|e| {
                    warn!("Failed to connect to {}: {}", self.addr, e);
                    NetworkError::new(&e)
                })?;

            self.client = Some(Self::wrap_client(
                channel,
                self.network_config.max_message_size,
            ));
        }

        // Safe: client is guaranteed to be Some after the above block
        self.client.as_mut().ok_or_else(|| {
            NetworkError::new(&std::io::Error::other(
                "Client connection failed unexpectedly",
            ))
        })
    }

    /// Ensure we have a client whose timeout covers a full snapshot transfer.
    ///
    /// Reusing the ordinary client would cap the whole stream at the regular
    /// RPC timeout, which any sizeable snapshot exceeds.
    async fn ensure_snapshot_client(
        &mut self,
    ) -> Result<&mut RaftServiceClient<Channel>, NetworkError<TypeConfig>> {
        if self.snapshot_client.is_none() {
            let channel = self
                .endpoint(self.network_config.snapshot_timeout)?
                .connect()
                .await
                .map_err(|e| {
                    warn!("Failed to connect to Raft node {}: {}", self.addr, e);
                    NetworkError::new(&e)
                })?;

            self.snapshot_client = Some(Self::wrap_client(
                channel,
                self.network_config.max_message_size,
            ));
        }

        self.snapshot_client.as_mut().ok_or_else(|| {
            NetworkError::new(&std::io::Error::other(
                "Snapshot client connection failed unexpectedly",
            ))
        })
    }

    /// Convert openraft LogId to proto LogId.
    ///
    /// Keep in sync with `proto_convert::to_proto_log_id`: the proposing
    /// leader's node id must cross the wire so advanced leader ids keep their
    /// ordering after a round trip.
    fn to_proto_log_id(log_id: Option<LogId>) -> Option<ProtoLogId> {
        log_id.map(|l| ProtoLogId {
            term: l.leader_id.term,
            index: l.index,
            leader_id: l.leader_id.node_id,
        })
    }

    /// Convert proto LogId to openraft LogId.
    fn from_proto_log_id(log_id: Option<ProtoLogId>) -> Option<LogId> {
        log_id.map(|l| {
            LogId::new(
                CommittedLeaderId {
                    term: l.term,
                    node_id: l.leader_id,
                },
                l.index,
            )
        })
    }

    /// Convert openraft Vote to proto Vote
    fn to_proto_vote(vote: &Vote) -> ProtoVote {
        ProtoVote {
            leader_id: vote.leader_id().node_id,
            term: vote.leader_id().term,
            committed: vote.is_committed(),
        }
    }

    /// Convert proto Vote to openraft Vote
    fn from_proto_vote(vote: Option<ProtoVote>) -> Option<Vote> {
        vote.map(|v| {
            let leader_id = CommittedLeaderId {
                term: v.term,
                node_id: v.leader_id,
            };
            if v.committed {
                Vote::new_committed(leader_id.term, leader_id.node_id)
            } else {
                Vote::new(leader_id.term, leader_id.node_id)
            }
        })
    }

    /// Convert openraft Entry to proto Entry
    ///
    /// Serializes just the inner payload data using bincode (not the EntryPayload enum wrapper),
    /// matching the deserialization in grpc_service.rs which deserializes by payload_type.
    /// A serialization failure aborts the RPC: emitting an empty payload with
    /// `payload_type=1/2` would make the follower reject the whole batch while
    /// the leader has already committed it locally, stalling replication.
    fn to_proto_entry(entry: &Entry) -> Result<ProtoEntry, String> {
        let (payload_type, payload) = match &entry.payload {
            openraft::EntryPayload::Blank => (0u32, Vec::new()),
            openraft::EntryPayload::Normal(req) => serialize_entry_payload(1, req, &entry.log_id)?,
            openraft::EntryPayload::Membership(membership) => {
                serialize_entry_payload(2, membership, &entry.log_id)?
            }
        };

        Ok(ProtoEntry {
            log_id: Self::to_proto_log_id(Some(entry.log_id)),
            payload_type,
            payload,
        })
    }
}

/// Serialize a non-blank Raft entry payload, propagating failures to the caller.
fn serialize_entry_payload<T: serde::Serialize>(
    payload_type: u32,
    value: &T,
    log_id: &LogId,
) -> Result<(u32, Vec<u8>), String> {
    bincode::serialize(value)
        .map(|data| (payload_type, data))
        .map_err(|e| {
            error!(
                error = %e,
                log_id = ?log_id,
                "Failed to serialize Raft entry payload"
            );
            format!("failed to serialize Raft entry payload {log_id:?}: {e}")
        })
}

/// Convert the wire reply into the native openraft `AppendResult`.
///
/// openraft 0.10.2 removed the v1 `AppendEntriesResponse` enum from the core
/// crate; a `RaftNetworkV2` transport uses `AppendResult`/`AppendError`
/// directly, so no legacy compatibility crate is needed.
///
/// A conflict must name the request's `prev_log_id`. Replicating from the very
/// beginning of the log has no `prev_log_id`, so a conflict reply in that
/// position (only reachable from a malformed or mixed-version peer) is a
/// transport failure instead of a fabricated conflict.
fn append_result_from_wire(
    response: ProtoAppendEntriesResponse,
    prev_log_id: Option<LogId>,
    last_log_id: Option<LogId>,
) -> Result<AppendResult<TypeConfig>, RPCError<TypeConfig>> {
    if response.success {
        // A peer may name the log it actually matched; otherwise the old
        // `Success` variant meant the whole batch was acknowledged.
        let matched =
            RaftNetworkConnection::from_proto_log_id(response.match_log_id).or(last_log_id);
        return Ok(Ok(matched));
    }

    if let Some(vote) = RaftNetworkConnection::from_proto_vote(response.higher_vote) {
        return Ok(Err(AppendError::HigherVote(vote)));
    }

    let Some(prev) = prev_log_id else {
        warn!("Rejecting conflict reply without prev_log_id: inconsistent peer response");
        return Err(RPCError::Unreachable(Unreachable::new(
            &std::io::Error::other("conflict reply without prev_log_id"),
        )));
    };

    // The wire carries no conflict hint; the request's prev_log_id is the
    // rejected probe, matching the old `into_append_result()` behavior.
    Ok(Err(AppendError::Conflict {
        log_id: prev,
        hint: None,
    }))
}

/// Decode a non-fatal transfer rejection into openraft's native error.
///
/// An unknown kind or a missing vote is a malformed peer reply: callers turn
/// that into a transport error instead of silently accepting the transfer.
fn transfer_error_from_wire(
    error: ProtoTransferLeaderError,
) -> Result<TransferLeaderError<TypeConfig>, String> {
    match error.kind {
        1 => {
            let expected = RaftNetworkConnection::from_proto_vote(error.expected_vote)
                .ok_or("VoteChanged reply is missing expected vote")?;
            let actual = RaftNetworkConnection::from_proto_vote(error.actual_vote)
                .ok_or("VoteChanged reply is missing actual vote")?;
            Ok(TransferLeaderError::VoteChanged { expected, actual })
        }
        2 => Ok(TransferLeaderError::LogNotFlushed {
            expected: RaftNetworkConnection::from_proto_log_id(error.expected_log_id),
            actual: RaftNetworkConnection::from_proto_log_id(error.actual_log_id),
        }),
        other => Err(format!("unknown TransferLeaderError kind {other}")),
    }
}

/// Map local snapshot cancellation to openraft's dedicated terminal error.
fn snapshot_cancelled(closed: ReplicationClosed) -> StreamingError<TypeConfig> {
    StreamingError::Closed(closed)
}

/// Derive the transport deadline for one request-response Raft RPC.
///
/// openraft 0.10.2 requires the network implementation to enforce
/// `RPCOption::soft_ttl()`, not `hard_ttl()`: the framework may cancel an
/// in-flight RPC at the hard limit, so the transport must return a timeout
/// error before that. For heartbeat and streaming replication the hard TTL is
/// `heartbeat_interval` (`core/heartbeat/heartbeat_send.rs:77,137`,
/// `replication/mod.rs:413-414`), therefore `rpc_request_timeout_ms` does NOT bound
/// those RPCs. It remains the channel-level ceiling and the fallback used only
/// when openraft supplies a zero TTL.
fn rpc_deadline(option: &RPCOption, fallback: Duration) -> Duration {
    let hard = option.hard_ttl();
    if hard.is_zero() {
        return fallback;
    }

    // `soft_ttl()` is currently `hard * 3 / 4`, but that ratio is explicitly
    // not part of the API contract. Clamp to `hard` so a future upstream
    // change can never make the transport wait past openraft's cancellation
    // point, and keep the deadline positive for sub-millisecond hard TTLs
    // where integer division rounds `soft_ttl()` down to zero.
    option
        .soft_ttl()
        .min(hard)
        .max(Duration::from_nanos(1))
        .min(hard)
}

/// Resolve the snapshot chunk size for one transfer.
///
/// openraft passes its configured size through `RPCOption`. The transport
/// still clamps it to half the gRPC message limit so metadata and framing can
/// never push a chunk over the wire cap, even if an upstream default changes.
fn snapshot_chunk_size(recommended: Option<usize>, fallback: usize, wire_limit: usize) -> usize {
    let cap = (wire_limit / 2).max(1);
    recommended
        .filter(|size| *size > 0)
        .unwrap_or(fallback)
        .min(cap)
        .max(1)
}

impl RaftNetworkConnection {
    /// Effective per-RPC deadline. The configured `rpc_timeout` is only a
    /// fallback/ceiling; the authority for an individual RPC is `RPCOption`.
    fn effective_timeout(&self, option: &RPCOption) -> Duration {
        rpc_deadline(option, self.network_config.rpc_timeout)
    }
}

// `RaftNetworkV2::stream_append()` is intentionally left at openraft's
// sequential adapter. The unary `append_entries()` below carries the full
// `AppendResult` semantics, and pipelining is a throughput optimization that
// needs its own bidi transport, FIFO correlation and cancellation tests. See
// docs/deployment.md for the explicit non-goal rationale.
impl RaftNetworkV2<TypeConfig> for RaftNetworkConnection {
    type SnapshotData = super::snapshot_file::SnapshotFile;

    async fn append_entries(
        &mut self,
        req: AppendEntriesRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<AppendResult<TypeConfig>, RPCError<TypeConfig>> {
        // The wire enum carries neither the acknowledged log id nor a conflict
        // hint, so remember the ids of this request for the conversion back.
        let prev_log_id = req.prev_log_id;
        let last_log_id = req.last_log_id();
        let timeout = self.effective_timeout(&option);
        let client = self
            .ensure_client()
            .await
            .map_err(|e| RPCError::Unreachable(Unreachable::new(&e)))?;

        let entries = req
            .entries
            .iter()
            .map(Self::to_proto_entry)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| {
                RPCError::Network(NetworkError::new(&std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    e,
                )))
            })?;

        let proto_req = ProtoAppendEntriesRequest {
            term: req.vote.leader_id().term,
            leader_id: req.vote.leader_id().node_id,
            prev_log_id: Self::to_proto_log_id(req.prev_log_id),
            entries,
            leader_commit: Self::to_proto_log_id(req.leader_commit),
            vote: Some(Self::to_proto_vote(&req.vote)),
        };

        let response = tokio::time::timeout(timeout, client.append_entries(proto_req))
            .await
            .map_err(|_| {
                warn!("AppendEntries RPC timed out after {:?}", timeout);
                RPCError::Unreachable(Unreachable::new(&std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "AppendEntries RPC timed out",
                )))
            })?
            .map_err(|e| {
                error!("AppendEntries RPC failed: {}", e);
                RPCError::Unreachable(Unreachable::new(&e))
            })?
            .into_inner();

        // Translate the unchanged wire format into the native `AppendResult`.
        append_result_from_wire(response, prev_log_id, last_log_id)
    }

    async fn full_snapshot(
        &mut self,
        vote: Vote,
        snapshot: Snapshot,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse<TypeConfig>, StreamingError<TypeConfig>> {
        use futures::stream;
        use tokio::io::{AsyncReadExt, BufReader};
        use tokio::select;

        // Read it up front: `client` below holds a mutable borrow of `self`.
        // The framework's hint is authoritative; the local value is only the
        // fallback for callers that do not supply one.
        let chunk_size = snapshot_chunk_size(
            option.snapshot_chunk_size(),
            self.network_config.snapshot_chunk_size,
            self.network_config.max_message_size,
        );

        // The membership must ride along: the receiving side calls
        // `save_membership(meta.last_membership)` after installing, so a
        // missing membership would wipe the config on the follower.
        let meta = Some(super::proto_convert::to_proto_snapshot_meta(&snapshot.meta));
        let vote_proto = Self::to_proto_vote(&vote);
        let term = vote.leader_id().term;
        let leader_id = vote.leader_id().node_id;

        let client = match self.ensure_snapshot_client().await {
            Ok(c) => c,
            Err(e) => return Err(StreamingError::Unreachable(Unreachable::new(&e))),
        };

        // Total size is known up front because the body is a file, so the
        // stream can report `done` on the last chunk without buffering.
        let total_bytes = match snapshot.snapshot.len().await {
            Ok(len) => len,
            Err(e) => return Err(StreamingError::Unreachable(Unreachable::new(&e))),
        };

        // Stream the body chunk by chunk. Every chunk reuses one buffer, so
        // sending a snapshot costs chunk_size of memory instead of two copies
        // of the whole body (the old code read it into a Vec and then copied
        // each chunk out of it).
        let body = BufReader::with_capacity(chunk_size, snapshot.snapshot);
        let requests = stream::unfold(
            (
                body,
                vec![0u8; chunk_size],
                0u64,
                true,
                crc32fast::Hasher::new(),
            ),
            move |(mut body, mut buf, mut offset, mut first, mut hasher)| {
                let meta = meta.clone();
                async move {
                    if total_bytes == 0 {
                        if first {
                            first = false;
                            return Some((
                                batata_server_api::raft::InstallSnapshotRequest {
                                    term,
                                    leader_id,
                                    meta,
                                    offset: 0,
                                    data: Vec::new(),
                                    done: true,
                                    vote: Some(vote_proto),
                                    body_size: Some(0),
                                    crc32: Some(hasher.clone().finalize() as u64),
                                },
                                (body, buf, offset, first, hasher),
                            ));
                        }
                        return None;
                    }

                    let mut filled = 0usize;
                    while filled < buf.len() {
                        match body.read(&mut buf[filled..]).await {
                            Ok(0) => break,
                            Ok(n) => filled += n,
                            Err(e) => {
                                error!("Failed to read snapshot body: {}", e);
                                return None;
                            }
                        }
                    }
                    if filled == 0 {
                        return None;
                    }

                    hasher.update(&buf[..filled]);
                    let done = offset + filled as u64 >= total_bytes;
                    let request = batata_server_api::raft::InstallSnapshotRequest {
                        term,
                        leader_id,
                        meta: if first { meta.clone() } else { None },
                        offset,
                        data: buf[..filled].to_vec(),
                        done,
                        vote: Some(vote_proto),
                        // Size is declared on every chunk; the checksum is only
                        // known on the final one and is carried there.
                        body_size: Some(total_bytes),
                        crc32: done.then(|| hasher.clone().finalize() as u64),
                    };
                    first = false;
                    offset += filled as u64;

                    Some((request, (body, buf, offset, first, hasher)))
                }
            },
        );

        // Send snapshot stream with cancellation support
        let response = select! {
            result = client.install_snapshot(requests) => {
                match result {
                    Ok(resp) => resp.into_inner(),
                    Err(e) => {
                        error!("Full snapshot transfer failed: {}", e);
                        return Err(StreamingError::Unreachable(Unreachable::new(&e)));
                    }
                }
            }
            closed = cancel => {
                // Cancellation is a local, expected outcome: openraft uses it
                // to stop a stale replication attempt. Reporting Unreachable
                // instead triggers backoff and health-check noise against a
                // peer that may be perfectly healthy.
                warn!("Snapshot transfer cancelled");
                return Err(snapshot_cancelled(closed));
            }
        };

        // The follower always echoes an explicit vote. Falling back to our own
        // vote here would hide a malformed/older response and could make the
        // leader miss a step-down.
        let response_vote = Self::from_proto_vote(response.vote).ok_or_else(|| {
            StreamingError::Unreachable(Unreachable::new(&std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "InstallSnapshot response is missing vote",
            )))
        })?;

        Ok(SnapshotResponse {
            vote: response_vote,
        })
    }

    async fn pre_vote(
        &mut self,
        req: VoteRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        let timeout = self.effective_timeout(&option);
        let client = self
            .ensure_client()
            .await
            .map_err(|e| RPCError::Unreachable(Unreachable::new(&e)))?;

        // Pre-Vote probes the peer's state; the openraft default grants it
        // locally. Never forward an authorizing leader vote on this RPC.
        let proto_req = ProtoVoteRequest {
            term: req.vote.leader_id().term,
            candidate_id: req.vote.leader_id().node_id,
            last_log_id: Self::to_proto_log_id(req.last_log_id),
            vote: Some(Self::to_proto_vote(&req.vote)),
            leadership_transfer_from: None,
        };

        let response = tokio::time::timeout(timeout, client.pre_vote(proto_req))
            .await
            .map_err(|_| {
                warn!("PreVote RPC timed out after {:?}", timeout);
                RPCError::Unreachable(Unreachable::new(&std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "PreVote RPC timed out",
                )))
            })?
            .map_err(|e| {
                error!("PreVote RPC failed: {}", e);
                RPCError::Unreachable(Unreachable::new(&e))
            })?
            .into_inner();

        Ok(VoteResponse {
            // A missing vote from the peer is a protocol error; using our own
            // would let a peer that never responded grant a pre-vote.
            vote: Self::from_proto_vote(response.vote).ok_or_else(|| {
                RPCError::Unreachable(Unreachable::new(&std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "PreVote response is missing vote",
                )))
            })?,
            vote_granted: response.vote_granted,
            last_log_id: Self::from_proto_log_id(response.last_log_id),
        })
    }

    async fn vote(
        &mut self,
        req: VoteRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        let timeout = self.effective_timeout(&option);
        let client = self
            .ensure_client()
            .await
            .map_err(|e| RPCError::Unreachable(Unreachable::new(&e)))?;

        // `leadership_transfer_from` authorizes the successor to campaign
        // under the serving leader's lease. Dropping it makes 0.10's native
        // transfer indistinguishable from a disruptive ordinary election.
        let proto_req = ProtoVoteRequest {
            term: req.vote.leader_id().term,
            candidate_id: req.vote.leader_id().node_id,
            last_log_id: Self::to_proto_log_id(req.last_log_id),
            vote: Some(Self::to_proto_vote(&req.vote)),
            leadership_transfer_from: req
                .leadership_transfer_from
                .as_ref()
                .map(Self::to_proto_vote),
        };

        let response = tokio::time::timeout(timeout, client.vote(proto_req))
            .await
            .map_err(|_| {
                warn!("Vote RPC timed out after {:?}", timeout);
                RPCError::Unreachable(Unreachable::new(&std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "Vote RPC timed out",
                )))
            })?
            .map_err(|e| {
                error!("Vote RPC failed: {}", e);
                RPCError::Unreachable(Unreachable::new(&e))
            })?
            .into_inner();

        Ok(VoteResponse {
            vote: Self::from_proto_vote(response.vote).unwrap_or(req.vote),
            vote_granted: response.vote_granted,
            last_log_id: Self::from_proto_log_id(response.last_log_id),
        })
    }

    async fn transfer_leader(
        &mut self,
        req: TransferLeaderRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<TransferLeaderResponse<TypeConfig>, RPCError<TypeConfig>> {
        let timeout = self.effective_timeout(&option);
        let client = self
            .ensure_client()
            .await
            .map_err(|e| RPCError::Unreachable(Unreachable::new(&e)))?;

        let proto_req = ProtoTransferLeaderRequest {
            from_leader: Some(Self::to_proto_vote(req.from_leader())),
            to_node_id: *req.to_node_id(),
            last_log_id: Self::to_proto_log_id(req.last_log_id().cloned()),
        };

        let response = tokio::time::timeout(timeout, client.transfer_leader(proto_req))
            .await
            .map_err(|_| {
                warn!("TransferLeader RPC timed out after {:?}", timeout);
                RPCError::Unreachable(Unreachable::new(&std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "TransferLeader RPC timed out",
                )))
            })?
            .map_err(|e| {
                error!("TransferLeader RPC failed: {}", e);
                RPCError::Unreachable(Unreachable::new(&e))
            })?
            .into_inner();

        if response.accepted {
            return Ok(Ok(()));
        }

        let rejection = response.error.ok_or_else(|| {
            RPCError::Unreachable(Unreachable::new(&std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "TransferLeader reply rejected without an error",
            )))
        })?;
        let rejection = transfer_error_from_wire(rejection).map_err(|e| {
            RPCError::Unreachable(Unreachable::new(&std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                e,
            )))
        })?;
        Ok(Err(rejection))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_proto_log_id_conversion() {
        let log_id = LogId::new(
            CommittedLeaderId {
                term: 5,
                node_id: 100,
            },
            42,
        );
        let proto = RaftNetworkConnection::to_proto_log_id(Some(log_id));
        assert!(proto.is_some());
        let proto = proto.unwrap();
        assert_eq!(proto.term, 5);
        assert_eq!(proto.index, 42);
        assert_eq!(proto.leader_id, 100);

        // The network connection has its own conversion helpers; verify the
        // full round trip keeps the proposing leader id, not just the send side.
        let restored = RaftNetworkConnection::from_proto_log_id(Some(proto)).unwrap();
        assert_eq!(restored, log_id);
    }

    #[test]
    fn test_proto_vote_conversion() {
        let vote = Vote::new(3, 100);
        let proto = RaftNetworkConnection::to_proto_vote(&vote);
        assert_eq!(proto.term, 3);
        assert_eq!(proto.leader_id, 100);
        assert!(!proto.committed);
    }

    /// A serializer that always fails, to prove the error is propagated rather
    /// than replaced by an empty payload.
    struct FailingPayload;

    impl serde::Serialize for FailingPayload {
        fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("serialization failed"))
        }
    }

    #[test]
    fn test_entry_payload_serialization_failure_is_propagated() {
        let log_id = LogId::new(
            CommittedLeaderId {
                term: 5,
                node_id: 1,
            },
            42,
        );
        let err = serialize_entry_payload(1, &FailingPayload, &log_id).unwrap_err();
        assert!(
            err.contains("failed to serialize Raft entry payload"),
            "{err}"
        );
    }

    #[test]
    fn test_entry_payload_serializes_to_non_empty_bytes() {
        let log_id = LogId::new(
            CommittedLeaderId {
                term: 5,
                node_id: 1,
            },
            42,
        );
        let (payload_type, payload) =
            serialize_entry_payload(1, &"config-publish", &log_id).unwrap();
        assert_eq!(payload_type, 1);
        assert!(!payload.is_empty());
        assert_eq!(
            bincode::deserialize::<String>(&payload).unwrap(),
            "config-publish"
        );
    }

    fn log_id(term: u64, index: u64) -> LogId {
        LogId::new(CommittedLeaderId { term, node_id: 1 }, index)
    }

    fn proto_log_id(log_id: LogId) -> ProtoLogId {
        ProtoLogId {
            term: log_id.leader_id.term,
            index: log_id.index,
            leader_id: log_id.leader_id.node_id,
        }
    }

    fn proto_ack(
        success: bool,
        match_log_id: Option<ProtoLogId>,
        higher_vote: Option<ProtoVote>,
    ) -> ProtoAppendEntriesResponse {
        ProtoAppendEntriesResponse {
            term: 0,
            success,
            match_log_id,
            conflict: None,
            higher_vote,
        }
    }

    /// Guard test: a conflict without `prev_log_id` cannot be represented as
    /// an `AppendError::Conflict`. Removing the guard in
    /// `append_result_from_wire()` must make this return a fabricated conflict.
    #[test]
    fn conflict_without_prev_log_id_is_a_transport_error() {
        let err = append_result_from_wire(proto_ack(false, None, None), None, None).unwrap_err();
        assert!(
            matches!(err, RPCError::Unreachable(_)),
            "expected a retriable transport error, got {err:?}"
        );
    }

    #[test]
    fn conflict_with_prev_log_id_returns_the_conflict() {
        let prev = log_id(2, 7);
        let result =
            append_result_from_wire(proto_ack(false, None, None), Some(prev), Some(log_id(2, 9)))
                .unwrap();
        match result {
            Err(AppendError::Conflict { log_id, hint }) => {
                assert_eq!(log_id, prev);
                assert!(hint.is_none(), "the wire carries no conflict hint");
            }
            other => panic!("expected Conflict, got {other:?}"),
        }
    }

    #[test]
    fn success_acknowledges_the_last_log_id() {
        let last = log_id(2, 9);
        let result =
            append_result_from_wire(proto_ack(true, None, None), Some(log_id(2, 7)), Some(last))
                .unwrap();
        assert_eq!(result.unwrap(), Some(last));
    }

    #[test]
    fn partial_success_acknowledges_the_matching_log_id() {
        let matched = log_id(2, 8);
        let result = append_result_from_wire(
            proto_ack(true, Some(proto_log_id(matched)), None),
            Some(log_id(2, 7)),
            Some(log_id(2, 9)),
        )
        .unwrap();
        assert_eq!(result.unwrap(), Some(matched));
    }

    #[test]
    fn higher_vote_is_preserved() {
        let vote = Vote::new(3, 42);
        let result = append_result_from_wire(
            proto_ack(
                false,
                None,
                Some(RaftNetworkConnection::to_proto_vote(&vote)),
            ),
            None,
            None,
        )
        .unwrap();
        match result {
            Err(AppendError::HigherVote(v)) => assert_eq!(v, vote),
            other => panic!("expected HigherVote, got {other:?}"),
        }
    }

    /// Source guard: openraft supplies local defaults for both methods. If an
    /// edit removes either override, the cluster silently degrades (every
    /// pre-vote granted, every transfer target unreachable) while compiling.
    #[test]
    fn v2_pre_vote_and_transfer_leader_are_forwarded_not_defaulted() {
        let src = include_str!("network.rs");
        assert!(
            src.contains("async fn pre_vote("),
            "RaftNetworkV2::pre_vote must be overridden"
        );
        assert!(
            src.contains("async fn transfer_leader("),
            "RaftNetworkV2::transfer_leader must be overridden"
        );
        assert!(
            src.contains("client.pre_vote(proto_req)"),
            "pre_vote must reach the remote Raft instance"
        );
        assert!(
            src.contains("client.transfer_leader(proto_req)"),
            "transfer_leader must reach the remote Raft instance"
        );
    }

    /// The sender updates one hasher across chunks and finalizes only on the
    /// last one; this property is what makes the receiver's checksum check
    /// meaningful without buffering the whole snapshot in memory.
    #[test]
    fn snapshot_crc_is_incremental_across_chunks() {
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(b"hello");
        hasher.update(b" world");
        assert_eq!(hasher.finalize(), crc32fast::hash(b"hello world"));
    }

    /// Guard: the sender must declare size and checksum. Without either, the
    /// receiving side cannot distinguish a truncated stream from a valid one.
    #[test]
    fn snapshot_sender_declares_size_and_checksum() {
        let src = include_str!("network.rs");
        assert!(
            src.contains("body_size: Some(total_bytes)"),
            "each snapshot chunk must declare the total body size"
        );
        assert!(
            src.contains("crc32: done.then"),
            "the final snapshot chunk must carry the checksum"
        );
    }

    #[test]
    fn cancelled_snapshot_is_not_reported_as_unreachable() {
        let error = snapshot_cancelled(ReplicationClosed::new("cancelled"));
        assert!(
            matches!(error, StreamingError::Closed(_)),
            "cancellation is terminal, not a transport failure: {error:?}"
        );
        assert!(!matches!(error, StreamingError::Unreachable(_)));
    }

    /// Guard: the select branch must consume the `ReplicationClosed` future's
    /// output. Dropping it and returning `Unreachable` compiles cleanly but
    /// makes every cancelled transfer look like a broken peer.
    #[test]
    fn snapshot_cancel_branch_uses_the_dedicated_error() {
        let src = include_str!("network.rs");
        assert!(
            src.contains("closed = cancel =>"),
            "cancellation must capture the ReplicationClosed value"
        );
        assert!(
            src.contains("Err(snapshot_cancelled(closed))"),
            "cancellation must map to StreamingError::Closed"
        );
    }

    #[test]
    fn transfer_rejection_vote_changed_round_trips() {
        let error = TransferLeaderError::VoteChanged {
            expected: Vote::new_committed(3, 1),
            actual: Vote::new(4, 2),
        };
        let wire = crate::raft::grpc_service::transfer_error_to_proto(error.clone());
        assert_eq!(wire.kind, 1);
        let decoded = transfer_error_from_wire(wire).unwrap();
        assert_eq!(decoded, error);
    }

    #[test]
    fn transfer_rejection_log_not_flushed_round_trips() {
        let error = TransferLeaderError::LogNotFlushed {
            expected: Some(log_id(3, 12)),
            actual: None,
        };
        let wire = crate::raft::grpc_service::transfer_error_to_proto(error.clone());
        assert_eq!(wire.kind, 2);
        let decoded = transfer_error_from_wire(wire).unwrap();
        assert_eq!(decoded, error);
    }

    /// Guard: an unknown rejection kind must not be treated as an accepted
    /// transfer just because the peer answered successfully.
    #[test]
    fn transfer_rejection_rejects_unknown_kind() {
        let wire = ProtoTransferLeaderError {
            kind: 99,
            expected_vote: None,
            actual_vote: None,
            expected_log_id: None,
            actual_log_id: None,
        };
        assert!(transfer_error_from_wire(wire).is_err());
    }

    /// Guard: a VoteChanged rejection without votes cannot be reconstructed
    /// and must become a transport error rather than a fabricated vote.
    #[test]
    fn transfer_rejection_requires_both_votes() {
        let wire = ProtoTransferLeaderError {
            kind: 1,
            expected_vote: Some(RaftNetworkConnection::to_proto_vote(&Vote::new(3, 1))),
            actual_vote: None,
            expected_log_id: None,
            actual_log_id: None,
        };
        assert!(transfer_error_from_wire(wire).is_err());
    }

    /// openraft 0.10.2 requires the transport to enforce `soft_ttl()`. Using
    /// `hard_ttl()` used to make every heartbeat/replication RPC wait until
    /// openraft's own cancellation point, hiding the real timeout error.
    #[test]
    fn rpc_deadline_uses_soft_ttl_not_hard_ttl() {
        let fallback = Duration::from_secs(5);
        let option = RPCOption::new(Duration::from_millis(200));
        let deadline = rpc_deadline(&option, fallback);
        assert_eq!(option.hard_ttl(), Duration::from_millis(200));
        assert_eq!(deadline, Duration::from_millis(150));
        assert!(deadline < option.hard_ttl());
    }

    /// The config-level RPC timeout is only used when openraft gives no TTL.
    /// A non-zero TTL must win, otherwise `rpc_request_timeout_ms` would
    /// silently override the framework's per-RPC budget.
    #[test]
    fn rpc_deadline_falls_back_only_for_zero_hard_ttl() {
        let fallback = Duration::from_secs(5);
        assert_eq!(
            rpc_deadline(&RPCOption::new(Duration::ZERO), fallback),
            fallback
        );
        let deadline = rpc_deadline(&RPCOption::new(Duration::from_millis(200)), fallback);
        assert!(deadline < fallback);
    }

    /// The deadline may never outlive the hard TTL, including the sub-ms case
    /// where `soft_ttl()` rounds down to zero.
    #[test]
    fn rpc_deadline_never_outlives_hard_ttl() {
        let fallback = Duration::from_secs(5);
        let hard_values = [
            Duration::from_nanos(1),
            Duration::from_millis(1),
            Duration::from_millis(200),
            Duration::from_secs(30),
        ];
        for hard in hard_values {
            let option = RPCOption::new(hard);
            let deadline = rpc_deadline(&option, fallback);
            assert!(
                !deadline.is_zero(),
                "hard={hard:?} produced a zero deadline"
            );
            assert!(deadline <= hard, "hard={hard:?}, deadline={deadline:?}");
        }
    }

    #[test]
    fn snapshot_chunk_prefers_the_framework_hint() {
        assert_eq!(snapshot_chunk_size(Some(4096), 8192, 1024 * 1024), 4096);
    }

    #[test]
    fn snapshot_chunk_falls_back_without_a_hint() {
        assert_eq!(snapshot_chunk_size(None, 8192, 1024 * 1024), 8192);
    }

    /// A hint from upstream or a bad fallback must still fit the wire. The
    /// message limit reserves half its capacity for framing and metadata.
    #[test]
    fn snapshot_chunk_is_bounded_by_the_wire_limit() {
        assert_eq!(snapshot_chunk_size(Some(100), 50, 64), 32);
        assert_eq!(snapshot_chunk_size(None, 100, 1), 1);
        assert_eq!(snapshot_chunk_size(Some(0), 16, 64), 16);
    }

    /// Guard: the sender must read openraft's per-transfer hint instead of
    /// silently using its own configuration forever.
    #[test]
    fn full_snapshot_reads_the_rpc_option_chunk_size() {
        let src = include_str!("network.rs");
        assert!(
            src.contains("option.snapshot_chunk_size()"),
            "full_snapshot must consume RPCOption's snapshot chunk hint"
        );
    }

    /// The V2 factory hooks must keep returning independent handles. Sharing
    /// one channel between heartbeat, replication and snapshot would reintroduce
    /// the head-of-line blocking that the dedicated hooks exist to avoid.
    #[tokio::test]
    async fn factory_creates_independent_clients_for_each_role() {
        use openraft::network::RaftNetworkFactory;

        let mut factory = BatataRaftNetworkFactory::new();
        let node = BasicNode {
            addr: "127.0.0.1:7848".to_string(),
        };
        let replication = factory.new_client(1, &node).await;
        let heartbeat = factory.new_heartbeat_client(1, &node).await;
        let snapshot = factory.new_snapshot_client(1, &node).await;

        for connection in [&replication, &heartbeat, &snapshot] {
            assert_eq!(connection.addr, node.addr);
            assert!(
                connection.client.is_none(),
                "a fresh role client must not reuse a channel"
            );
            assert!(
                connection.snapshot_client.is_none(),
                "a fresh role client must not reuse a snapshot channel"
            );
        }
    }

    /// Guard: make role separation explicit so a later shared-pool change has
    /// to edit these overrides rather than happening silently via the default.
    #[test]
    fn v2_factory_overrides_dedicated_clients() {
        let src = include_str!("network.rs");
        assert!(
            src.contains("async fn new_heartbeat_client("),
            "heartbeat client creation must be explicit"
        );
        assert!(
            src.contains("async fn new_snapshot_client("),
            "snapshot client creation must be explicit"
        );
    }
}
