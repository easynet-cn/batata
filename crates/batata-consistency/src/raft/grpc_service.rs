//! Raft gRPC service implementation.
//!
//! Handles incoming Raft RPC requests from other cluster nodes.

use crate::bincode;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use openraft::raft::{AppendError, AppendResult, TransferLeaderError, TransferLeaderRequest};
use tokio::sync::RwLock;
use tonic::{Request, Response, Status, Streaming};
use tracing::{debug, error, info, warn};

use batata_server_api::raft::{
    AddLearnerRequest, AddLearnerResponse, AppendEntriesRequest as ProtoAppendEntriesRequest,
    AppendEntriesResponse as ProtoAppendEntriesResponse, ChangeMembershipRequest,
    ChangeMembershipResponse, ClientWriteRequest, ClientWriteResponse, Entry as ProtoEntry,
    GetMetricsRequest, GetMetricsResponse, InstallSnapshotRequest as ProtoInstallSnapshotRequest,
    InstallSnapshotResponse as ProtoInstallSnapshotResponse, LogId as ProtoLogId,
    RaftNodeInfo as ProtoRaftNodeInfo, TransferLeaderCommandRequest, TransferLeaderCommandResponse,
    TransferLeaderError as ProtoTransferLeaderError,
    TransferLeaderRequest as ProtoTransferLeaderRequest,
    TransferLeaderResponse as ProtoTransferLeaderResponse, TriggerElectionRequest,
    TriggerElectionResponse, Vote as ProtoVote, VoteRequest as ProtoVoteRequest,
    VoteResponse as ProtoVoteResponse, raft_management_service_server::RaftManagementService,
    raft_service_server::RaftService,
};

use super::node::RaftNode;
use super::request::RaftRequest;
use super::types::{Entry, Membership, Snapshot, TypeConfig, Vote};

/// Upper bound on a single received snapshot stream. A buggy or malicious
/// leader must not be able to fill the disk with an unbounded stream; real
/// snapshots stay well under this.
const MAX_SNAPSHOT_STREAM_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// `change_membership()` reports a committed config, not a completed leader
/// handover. Keep the admin response honest about that distinction; see
/// `RaftNode::change_membership` and openraft 0.10.2's leadership guide.
const MEMBERSHIP_COMMIT_MESSAGE: &str =
    "Membership change committed; removed-leader step-down may still be in progress";

/// Remove a staged snapshot, ignoring the normal "already gone" case.
async fn remove_snapshot_staging(path: &Path) {
    match tokio::fs::remove_file(path).await {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            warn!("Failed to remove staged snapshot {}: {}", path.display(), e);
        }
        _ => {}
    }
}

/// Guarantee that a failed or cancelled transfer leaves no staging file.
///
/// A stream can fail while receiving, writing, syncing or installing. Doing
/// cleanup at each `?` was easy to miss; the wrapper keeps the invariant in
/// one place. A successful install removes the file itself after openraft has
/// published the body.
async fn with_snapshot_staging<T, E, F>(path: PathBuf, operation: F) -> Result<T, E>
where
    F: Future<Output = Result<T, E>>,
{
    let result = operation.await;
    if result.is_err() {
        remove_snapshot_staging(&path).await;
    }
    result
}

/// Validate a streamed snapshot before it may be installed.
///
/// `offset` used to be ignored, so a truncated or reordered stream could be
/// flushed, synced and installed as if complete. The sender declares the body
/// size on every chunk and the CRC32 on the final one; both are checked here,
/// after the whole body has been staged but before openraft sees it.
#[derive(Default)]
struct SnapshotStreamValidator {
    declared_size: Option<u64>,
    expected_offset: u64,
    received: u64,
    hasher: crc32fast::Hasher,
    expected_crc: Option<u64>,
    finished_chunk: bool,
}

impl SnapshotStreamValidator {
    fn new() -> Self {
        Self {
            hasher: crc32fast::Hasher::new(),
            ..Default::default()
        }
    }

    /// Returns `true` when this chunk closes the stream.
    fn accept(&mut self, chunk: &ProtoInstallSnapshotRequest) -> Result<bool, String> {
        if self.finished_chunk {
            return Err("snapshot chunk received after the final chunk".to_string());
        }
        let declared = chunk
            .body_size
            .ok_or("snapshot chunk is missing its declared body size")?;
        match self.declared_size {
            Some(previous) if previous != declared => {
                return Err(format!(
                    "snapshot size changed mid-stream: {previous} then {declared}"
                ));
            }
            None => self.declared_size = Some(declared),
            Some(_) => {}
        }
        if chunk.offset != self.expected_offset {
            return Err(format!(
                "snapshot chunk offset {} does not match expected {}",
                chunk.offset, self.expected_offset
            ));
        }
        let len = chunk.data.len() as u64;
        if self.received.saturating_add(len) > declared {
            return Err(format!(
                "snapshot stream exceeds declared size {declared}: {} bytes received",
                self.received.saturating_add(len)
            ));
        }

        self.hasher.update(&chunk.data);
        self.received += len;
        self.expected_offset = self.expected_offset.saturating_add(len);
        if chunk.done {
            self.expected_crc = Some(
                chunk
                    .crc32
                    .ok_or("final snapshot chunk is missing its CRC32")?,
            );
            self.finished_chunk = true;
        }
        Ok(chunk.done)
    }

    fn finish(&self) -> Result<(), String> {
        if !self.finished_chunk {
            return Err("snapshot stream ended without a final chunk".to_string());
        }
        let declared = self
            .declared_size
            .ok_or("snapshot stream has no declared size")?;
        if self.received != declared {
            return Err(format!(
                "snapshot is truncated: received {} of {declared} declared bytes",
                self.received
            ));
        }
        let expected = self.expected_crc.ok_or("snapshot stream has no CRC32")?;
        let actual = self.hasher.clone().finalize() as u64;
        if expected != actual {
            return Err(format!(
                "snapshot CRC32 mismatch: expected {expected:08x}, actual {actual:08x}"
            ));
        }
        Ok(())
    }
}

/// gRPC service for Raft consensus protocol
pub struct RaftGrpcService {
    raft: Arc<RwLock<Option<Arc<RaftNode>>>>,
}

impl RaftGrpcService {
    /// Create a new gRPC service wrapping the given (optionally uninitialized) Raft node slot.
    pub fn new(raft: Arc<RwLock<Option<Arc<RaftNode>>>>) -> Self {
        Self { raft }
    }

    /// Get the raft node, returning error if not initialized
    async fn get_raft(&self) -> Result<Arc<RaftNode>, Status> {
        self.raft
            .read()
            .await
            .clone()
            .ok_or_else(|| Status::unavailable("Raft node not initialized"))
    }

    /// Convert proto Entry to openraft Entry using bincode deserialization.
    fn from_proto_entry(entry: ProtoEntry) -> anyhow::Result<Entry> {
        // Every entry produced by this codebase carries a log_id. Fabricating
        // LogId(0, 0) for a missing one would let openraft append the entry at
        // an index that disagrees with the leader and corrupt the follower log.
        let log_id = super::proto_convert::from_proto_log_id(entry.log_id)
            .ok_or_else(|| anyhow::anyhow!("AppendEntries entry is missing log_id"))?;

        let payload = match entry.payload_type {
            0 => openraft::EntryPayload::Blank,
            1 => {
                let req: RaftRequest = bincode::deserialize(&entry.payload)?;
                openraft::EntryPayload::Normal(req)
            }
            2 => {
                let membership: Membership = bincode::deserialize(&entry.payload)?;
                openraft::EntryPayload::Membership(membership)
            }
            other => anyhow::bail!("unknown Raft entry payload_type {other} for {log_id:?}"),
        };

        Ok(Entry { log_id, payload })
    }
}

/// Require an explicit vote on incoming Raft RPCs.
///
/// Reconstructing a vote from `term`/`leader_id` drops the `committed` flag and
/// can make a node misinterpret a step-down under mixed-version or malformed
/// traffic, so a missing vote is a protocol error instead.
fn required_vote(vote: Option<ProtoVote>, rpc: &str) -> Result<Vote, Status> {
    super::proto_convert::from_proto_vote(vote)
        .ok_or_else(|| Status::invalid_argument(format!("{rpc} request is missing vote")))
}

/// Encode the native `AppendResult` into the unchanged protobuf reply fields.
///
/// Matching every `AppendError` variant explicitly turns a future upstream
/// variant into a compile error instead of silently changing the wire reply.
fn append_result_to_proto(
    response: AppendResult<TypeConfig>,
) -> (bool, Option<ProtoLogId>, Option<ProtoVote>) {
    match response {
        // The old `From<AppendResult>` produced only `Success`, so the wire
        // reply never carried an acknowledged log id.
        Ok(_) => (true, None, None),
        Err(AppendError::Conflict { .. }) => (
            false,
            Some(ProtoLogId {
                term: 0,
                index: 0,
                leader_id: 0,
            }),
            None,
        ),
        Err(AppendError::HigherVote(vote)) => (
            false,
            None,
            Some(super::proto_convert::to_proto_vote(&vote)),
        ),
    }
}

/// Build openraft's VoteRequest from the shared wire message.
///
/// The transfer authorization is only meaningful for a real election. Pre-Vote
/// applies the leader lease to every request and must never inherit it from a
/// stale wire field, so callers opt in explicitly.
fn vote_request_from_proto(
    req: ProtoVoteRequest,
    rpc: &str,
    include_transfer_auth: bool,
) -> Result<openraft::raft::VoteRequest<TypeConfig>, Status> {
    let vote = required_vote(req.vote, rpc)?;
    let mut vote_req = openraft::raft::VoteRequest::new(
        vote,
        super::proto_convert::from_proto_log_id(req.last_log_id),
    );
    if include_transfer_auth {
        vote_req.leadership_transfer_from =
            super::proto_convert::from_proto_vote(req.leadership_transfer_from);
    }
    Ok(vote_req)
}

/// Election terms a transfer-authorized handover may legitimately produce.
///
/// The designated successor campaigns in `from_leader.term + 1`. openraft also
/// resets the lease on the other voters, so a receiver can need one convergence
/// term before the new leader's heartbeat arrives. Anything later is a real
/// steady-state election and must still block the health gate.
pub(super) fn transfer_election_terms(from_leader: &Vote) -> (u64, u64) {
    let successor = from_leader.leader_id().term.saturating_add(1);
    (successor, successor.saturating_add(1))
}

/// Encode a non-fatal transfer rejection without losing its variant.
///
/// Both variants are matched exhaustively, so an upstream addition becomes a
/// compile error rather than a wire reply that the leader cannot interpret.
pub(super) fn transfer_error_to_proto(
    error: TransferLeaderError<TypeConfig>,
) -> ProtoTransferLeaderError {
    match error {
        TransferLeaderError::VoteChanged { expected, actual } => ProtoTransferLeaderError {
            kind: 1,
            expected_vote: Some(super::proto_convert::to_proto_vote(&expected)),
            actual_vote: Some(super::proto_convert::to_proto_vote(&actual)),
            expected_log_id: None,
            actual_log_id: None,
        },
        TransferLeaderError::LogNotFlushed { expected, actual } => ProtoTransferLeaderError {
            kind: 2,
            expected_vote: None,
            actual_vote: None,
            expected_log_id: super::proto_convert::to_proto_log_id(expected),
            actual_log_id: super::proto_convert::to_proto_log_id(actual),
        },
    }
}

#[tonic::async_trait]
impl RaftService for RaftGrpcService {
    async fn append_entries(
        &self,
        request: Request<ProtoAppendEntriesRequest>,
    ) -> Result<Response<ProtoAppendEntriesResponse>, Status> {
        let raft_node = self.get_raft().await?;
        let req = request.into_inner();

        debug!(
            "Received AppendEntries: term={}, leader_id={}, entries={}",
            req.term,
            req.leader_id,
            req.entries.len()
        );

        // Convert proto entries to openraft entries
        let entries: Result<Vec<_>, _> = req
            .entries
            .into_iter()
            .map(Self::from_proto_entry)
            .collect();

        let entries = entries.map_err(|e| {
            error!("Failed to deserialize entries: {}", e);
            Status::invalid_argument(format!("Invalid entry format: {}", e))
        })?;

        // Construct openraft request
        let vote = required_vote(req.vote, "AppendEntries")?;

        let append_req = openraft::raft::AppendEntriesRequest {
            vote,
            prev_log_id: super::proto_convert::from_proto_log_id(req.prev_log_id),
            entries,
            leader_commit: super::proto_convert::from_proto_log_id(req.leader_commit),
        };

        // Call raft node
        let response = raft_node
            .raft()
            .append_entries(append_req)
            .await
            .map_err(|e| {
                error!("AppendEntries failed: {}", e);
                Status::internal(format!("AppendEntries failed: {}", e))
            })?;

        let (success, conflict, higher_vote) = append_result_to_proto(response);

        Ok(Response::new(ProtoAppendEntriesResponse {
            term: vote.leader_id().term,
            success,
            match_log_id: None,
            conflict,
            higher_vote,
        }))
    }

    async fn vote(
        &self,
        request: Request<ProtoVoteRequest>,
    ) -> Result<Response<ProtoVoteResponse>, Status> {
        let raft_node = self.get_raft().await?;
        let req = request.into_inner();

        debug!(
            "Received Vote request: term={}, candidate_id={}",
            req.term, req.candidate_id
        );

        // 0.10 carries the authorizing leader's vote instead of a boolean:
        // without it the successor is rejected by the serving leader's lease
        // and the transfer cannot complete. The vote RPC reaches the *voters*,
        // not the campaigning target, so telemetry expectations are registered
        // in `transfer_leader()` on every node that receives the handover.
        let vote_req = vote_request_from_proto(req, "Vote", true)?;

        let response = raft_node.raft().vote(vote_req).await.map_err(|e| {
            error!("Vote failed: {}", e);
            Status::internal(format!("Vote failed: {}", e))
        })?;

        Ok(Response::new(ProtoVoteResponse {
            term: response.vote.leader_id().term,
            vote_granted: response.vote_granted,
            vote: Some(super::proto_convert::to_proto_vote(&response.vote)),
            last_log_id: super::proto_convert::to_proto_log_id(response.last_log_id),
        }))
    }

    async fn pre_vote(
        &self,
        request: Request<ProtoVoteRequest>,
    ) -> Result<Response<ProtoVoteResponse>, Status> {
        let raft_node = self.get_raft().await?;
        let req = request.into_inner();

        // Pre-Vote deliberately ignores `leadership_transfer_from`: openraft
        // applies the leader lease to every pre-vote and a transfer's successor
        // campaigns without this round.
        let vote_req = vote_request_from_proto(req, "PreVote", false)?;

        let response = raft_node.raft().pre_vote(vote_req).await.map_err(|e| {
            error!("PreVote failed: {}", e);
            Status::internal(format!("PreVote failed: {}", e))
        })?;

        Ok(Response::new(ProtoVoteResponse {
            term: response.vote.leader_id().term,
            vote_granted: response.vote_granted,
            vote: Some(super::proto_convert::to_proto_vote(&response.vote)),
            last_log_id: super::proto_convert::to_proto_log_id(response.last_log_id),
        }))
    }

    async fn transfer_leader(
        &self,
        request: Request<ProtoTransferLeaderRequest>,
    ) -> Result<Response<ProtoTransferLeaderResponse>, Status> {
        let raft_node = self.get_raft().await?;
        let req = request.into_inner();

        let from_leader = required_vote(req.from_leader, "TransferLeader")?;
        let (successor_term, convergence_term) = transfer_election_terms(&from_leader);
        let last_log_id = super::proto_convert::from_proto_log_id(req.last_log_id);
        let transfer = TransferLeaderRequest::new(from_leader, req.to_node_id, last_log_id);

        match raft_node.raft().handle_transfer_leader(transfer).await {
            Ok(Ok(())) => {
                // openraft resets the leader lease on every receiver of this
                // RPC, not only the designated successor, so any receiver may
                // campaign while the handover converges. Derive the terms from
                // the authorizing leader's vote, not from this node's possibly
                // stale metrics, and register both the successor campaign and
                // one bounded convergence term on this node. Later elections
                // still block the health gate.
                for term in [successor_term, convergence_term] {
                    super::telemetry::expect_transfer_election(
                        raft_node.node_id(),
                        term,
                        raft_node.transfer_election_window(),
                    );
                }
                Ok(Response::new(ProtoTransferLeaderResponse {
                    accepted: true,
                    error: None,
                }))
            }
            Ok(Err(rejection)) => Ok(Response::new(ProtoTransferLeaderResponse {
                accepted: false,
                error: Some(transfer_error_to_proto(rejection)),
            })),
            Err(fatal) => {
                error!("TransferLeader failed: {}", fatal);
                Err(Status::internal(format!(
                    "TransferLeader failed: {}",
                    fatal
                )))
            }
        }
    }

    async fn install_snapshot(
        &self,
        request: Request<Streaming<ProtoInstallSnapshotRequest>>,
    ) -> Result<Response<ProtoInstallSnapshotResponse>, Status> {
        use futures::StreamExt;
        use tokio::io::AsyncWriteExt;

        let raft_node = self.get_raft().await?;
        let mut stream = request.into_inner();

        // Write the body to disk as the chunks arrive. Buffering it in memory
        // costs as much RAM as the snapshot is large, which is exactly what
        // made large snapshots dangerous before.
        let staging_dir = raft_node
            .snapshot_dir()
            .join(super::state_machine::SNAPSHOT_INCOMING_DIR);
        tokio::fs::create_dir_all(&staging_dir).await.map_err(|e| {
            error!("Failed to create snapshot staging dir: {}", e);
            Status::internal(format!("Failed to stage snapshot: {}", e))
        })?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        // The process id makes the name unique even if two transfers start in
        // the same clock tick on the same node.
        let staging_path = staging_dir.join(format!("recv-{stamp}-{}", std::process::id()));
        let cleanup_path = staging_path.clone();

        with_snapshot_staging(cleanup_path, async {
            let mut file = tokio::fs::File::create(&staging_path).await.map_err(|e| {
                error!("Failed to create snapshot staging file: {}", e);
                Status::internal(format!("Failed to stage snapshot: {}", e))
            })?;

            let mut chunk_count: usize = 0;
            let mut total_bytes: u64 = 0;
            let mut meta: Option<batata_server_api::raft::SnapshotMeta> = None;
            let mut vote: Option<Vote> = None;
            let mut validator = SnapshotStreamValidator::new();

            while let Some(chunk_result) = stream.next().await {
                let chunk = chunk_result.map_err(|e| {
                    error!("Error receiving snapshot chunk: {}", e);
                    Status::internal(format!("Failed to receive snapshot chunk: {}", e))
                })?;

                // Validate before staging: a gap, duplicate or bad declaration
                // must never be flushed or installed as a complete snapshot.
                let done = validator.accept(&chunk).map_err(|e| {
                    error!("Rejecting snapshot stream: {}", e);
                    Status::invalid_argument(e)
                })?;

                // Metadata and vote are attached to the first chunk; later
                // chunks leave them unset to save bandwidth.
                if meta.is_none() {
                    meta = chunk.meta.clone();
                }
                if vote.is_none() {
                    vote = super::proto_convert::from_proto_vote(chunk.vote);
                }

                file.write_all(&chunk.data).await.map_err(|e| {
                    error!("Error writing snapshot chunk: {}", e);
                    Status::internal(format!("Failed to write snapshot chunk: {}", e))
                })?;
                chunk_count += 1;
                total_bytes += chunk.data.len() as u64;

                // Bound the stream: reject runaway/malicious transfers instead
                // of letting the staging file grow without limit.
                if total_bytes > MAX_SNAPSHOT_STREAM_BYTES {
                    return Err(Status::invalid_argument(format!(
                        "Snapshot stream exceeded {} bytes",
                        MAX_SNAPSHOT_STREAM_BYTES
                    )));
                }

                if done {
                    break;
                }
            }

            validator.finish().map_err(|e| {
                error!("Rejecting incomplete snapshot stream: {}", e);
                Status::invalid_argument(e)
            })?;

            file.flush().await.map_err(|e| {
                error!("Error flushing snapshot: {}", e);
                Status::internal(format!("Failed to flush snapshot: {}", e))
            })?;
            file.sync_all().await.map_err(|e| {
                error!("Error syncing snapshot: {}", e);
                Status::internal(format!("Failed to sync snapshot: {}", e))
            })?;
            drop(file);

            if total_bytes == 0 {
                warn!(
                    "Ignoring empty snapshot stream from leader (chunks={})",
                    chunk_count
                );
                remove_snapshot_staging(&staging_path).await;
                let metrics = raft_node.metrics();
                let fallback_vote = metrics.vote;
                return Ok(Response::new(ProtoInstallSnapshotResponse {
                    term: fallback_vote.leader_id().term,
                    vote: Some(super::proto_convert::to_proto_vote(&fallback_vote)),
                }));
            }

            let Some(meta) = super::proto_convert::from_proto_snapshot_meta(meta) else {
                error!("Snapshot stream without metadata, refusing to install");
                return Err(Status::invalid_argument(
                    "Snapshot metadata missing from stream",
                ));
            };

            // Fall back to the local vote when the leader did not attach one:
            // installing with a stale vote would be rejected by openraft
            // anyway, but replying with our own vote lets the leader step down
            // correctly.
            let vote = vote.unwrap_or_else(|| raft_node.metrics().vote);

            // 0.10 dropped `SnapshotMeta::snapshot_id`; the wire still carries
            // the slot for compatibility, but locally a snapshot is identified
            // by the log position it covers.
            let up_to_index = meta.last_log_id.map(|l| l.index).unwrap_or(0);
            let body = super::snapshot_file::SnapshotFile::open(&staging_path)
                .await
                .map_err(|e| {
                    error!("Failed to reopen staged snapshot: {}", e);
                    Status::internal(format!("Failed to install snapshot: {}", e))
                })?;
            // `Snapshot` no longer boxes its data: the file handle is owned by
            // the state machine once `install_full_snapshot()` takes it.
            let snapshot = Snapshot {
                meta,
                snapshot: body,
            };

            raft_node
                .raft()
                .install_full_snapshot(vote, snapshot)
                .await
                .map_err(|e| {
                    error!("Failed to install snapshot up to {}: {}", up_to_index, e);
                    Status::internal(format!("Failed to install snapshot: {}", e))
                })?;

            // Installing published the body into the snapshot directory, so
            // the staging file is ours to clean up.
            remove_snapshot_staging(&staging_path).await;

            info!(
                "Snapshot installed: up_to_index={}, chunks={}, bytes={}",
                up_to_index, chunk_count, total_bytes
            );

            let metrics = raft_node.metrics();
            let vote = metrics.vote;

            Ok(Response::new(ProtoInstallSnapshotResponse {
                term: vote.leader_id().term,
                vote: Some(super::proto_convert::to_proto_vote(&vote)),
            }))
        })
        .await
    }
}

/// gRPC service for Raft cluster management
pub struct RaftManagementGrpcService {
    raft: Arc<RwLock<Option<Arc<RaftNode>>>>,
}

impl RaftManagementGrpcService {
    /// Create a new Raft management gRPC service wrapping the given (optionally uninitialized) Raft node slot.
    pub fn new(raft: Arc<RwLock<Option<Arc<RaftNode>>>>) -> Self {
        Self { raft }
    }

    async fn get_raft(&self) -> Result<Arc<RaftNode>, Status> {
        self.raft
            .read()
            .await
            .clone()
            .ok_or_else(|| Status::unavailable("Raft node not initialized"))
    }
}

#[tonic::async_trait]
impl RaftManagementService for RaftManagementGrpcService {
    async fn write(
        &self,
        request: Request<ClientWriteRequest>,
    ) -> Result<Response<ClientWriteResponse>, Status> {
        let raft_node = self.get_raft().await?;
        let req = request.into_inner();

        // Deserialize the request
        let raft_request: RaftRequest = serde_json::from_slice(&req.data).map_err(|e| {
            error!("Failed to deserialize write request: {}", e);
            Status::invalid_argument(format!("Invalid request format: {}", e))
        })?;

        debug!("Received write request: {}", raft_request.op_type());

        // Forward to raft and return the log index so followers can wait for local apply
        match raft_node.write_with_index(raft_request).await {
            Ok((response, log_index)) => Ok(Response::new(ClientWriteResponse {
                success: response.success,
                data: response.data.unwrap_or_default(),
                message: response.message.unwrap_or_default(),
                leader_id: None,
                leader_addr: None,
                log_index,
            })),
            Err(e) => {
                // Check if we need to redirect to leader
                if let Some(leader_id) = raft_node.leader_id() {
                    let leader_addr = raft_node.leader_addr();
                    Ok(Response::new(ClientWriteResponse {
                        success: false,
                        data: Vec::new(),
                        message: format!("Not leader, redirect to leader {}", leader_id),
                        leader_id: Some(leader_id),
                        leader_addr,
                        log_index: 0,
                    }))
                } else {
                    Err(Status::unavailable(format!("Write failed: {}", e)))
                }
            }
        }
    }

    async fn add_learner(
        &self,
        request: Request<AddLearnerRequest>,
    ) -> Result<Response<AddLearnerResponse>, Status> {
        let raft_node = self.get_raft().await?;
        let req = request.into_inner();

        info!("Adding learner: node_id={}, addr={}", req.node_id, req.addr);

        match raft_node.add_learner(req.node_id, req.addr.clone()).await {
            Ok(_) => Ok(Response::new(AddLearnerResponse {
                success: true,
                message: format!("Learner {} added successfully", req.node_id),
            })),
            Err(e) => {
                error!("Failed to add learner: {}", e);
                Ok(Response::new(AddLearnerResponse {
                    success: false,
                    message: format!("Failed to add learner: {}", e),
                }))
            }
        }
    }

    async fn change_membership(
        &self,
        request: Request<ChangeMembershipRequest>,
    ) -> Result<Response<ChangeMembershipResponse>, Status> {
        let raft_node = self.get_raft().await?;
        let req = request.into_inner();

        info!("Changing membership to: {:?}", req.members);

        let members: std::collections::BTreeSet<_> = req.members.into_iter().collect();

        match raft_node.change_membership(members).await {
            Ok(_) => Ok(Response::new(ChangeMembershipResponse {
                success: true,
                message: MEMBERSHIP_COMMIT_MESSAGE.to_string(),
            })),
            Err(e) => {
                error!("Failed to change membership: {}", e);
                Ok(Response::new(ChangeMembershipResponse {
                    success: false,
                    message: format!("Failed to change membership: {}", e),
                }))
            }
        }
    }

    async fn get_metrics(
        &self,
        _request: Request<GetMetricsRequest>,
    ) -> Result<Response<GetMetricsResponse>, Status> {
        let raft_node = self.get_raft().await?;

        let metrics = raft_node.metrics();

        let state = match metrics.state {
            openraft::ServerState::Leader => "leader",
            openraft::ServerState::Follower => "follower",
            openraft::ServerState::Candidate => "candidate",
            openraft::ServerState::Learner => "learner",
            openraft::ServerState::Shutdown => "shutdown",
        };

        let membership = metrics.membership_config.membership();
        let members: Vec<ProtoRaftNodeInfo> = membership
            .voter_ids()
            .map(|id| {
                let addr = membership
                    .get_node(&id)
                    .map(|n| n.addr.clone())
                    .unwrap_or_default();
                ProtoRaftNodeInfo { node_id: id, addr }
            })
            .collect();

        // Get leader address if available
        let leader_addr = metrics
            .current_leader
            .and_then(|id| membership.get_node(&id).map(|n| n.addr.clone()));

        Ok(Response::new(GetMetricsResponse {
            node_id: metrics.id,
            state: state.to_string(),
            current_term: metrics.current_term,
            leader_id: metrics.current_leader,
            leader_addr,
            last_log_index: metrics.last_log_index.unwrap_or(0),
            commit_index: metrics.last_applied.map(|l| l.index).unwrap_or(0), // Using last_applied as commit proxy
            applied_index: metrics.last_applied.map(|l| l.index).unwrap_or(0),
            members,
        }))
    }

    async fn transfer_leader_command(
        &self,
        request: Request<TransferLeaderCommandRequest>,
    ) -> Result<Response<TransferLeaderCommandResponse>, Status> {
        let raft_node = self.get_raft().await?;
        let to_node_id = request.into_inner().to_node_id;

        match raft_node.request_transfer_leader(to_node_id).await {
            Ok(()) => Ok(Response::new(TransferLeaderCommandResponse {
                success: true,
                message: format!("Leadership transfer to {to_node_id} queued"),
            })),
            Err(e) => {
                error!("Failed to transfer leadership to {}: {}", to_node_id, e);
                Ok(Response::new(TransferLeaderCommandResponse {
                    success: false,
                    message: e,
                }))
            }
        }
    }

    async fn trigger_election(
        &self,
        request: Request<TriggerElectionRequest>,
    ) -> Result<Response<TriggerElectionResponse>, Status> {
        let raft_node = self.get_raft().await?;
        let _req = request.into_inner();

        // Use PreVote (`elect(true)`), matching openraft 0.10.2's guidance:
        // a forced `elect(false)` raises the term even when a healthy leader
        // lease is still valid and can make that leader step down. This RPC is
        // only used for leaderless recovery, where no lease suppresses the
        // PreVote round, so recovery still works without a forced override.
        match raft_node.raft().trigger().elect(true).await {
            Ok(_) => {
                info!(
                    "Election triggered successfully on node {}",
                    raft_node.node_id()
                );
                Ok(Response::new(TriggerElectionResponse {
                    success: true,
                    message: "Election triggered".to_string(),
                }))
            }
            Err(e) => {
                error!("Failed to trigger election: {}", e);
                Ok(Response::new(TriggerElectionResponse {
                    success: false,
                    message: format!("Failed to trigger election: {}", e),
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raft::types::{CommittedLeaderId, LogId};

    fn proto_entry(payload_type: u32, payload: Vec<u8>, with_log_id: bool) -> ProtoEntry {
        ProtoEntry {
            log_id: with_log_id.then_some(ProtoLogId {
                term: 3,
                index: 7,
                leader_id: 11,
            }),
            payload_type,
            payload,
        }
    }

    #[test]
    fn entry_without_log_id_is_rejected_instead_of_fabricated() {
        let err = RaftGrpcService::from_proto_entry(proto_entry(0, Vec::new(), false))
            .unwrap_err()
            .to_string();
        assert!(err.contains("missing log_id"), "{err}");
    }

    #[test]
    fn unknown_payload_type_is_rejected_instead_of_blanked() {
        let err = RaftGrpcService::from_proto_entry(proto_entry(99, vec![1, 2, 3], true))
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown Raft entry payload_type 99"), "{err}");
    }

    #[test]
    fn blank_entry_with_log_id_is_accepted() {
        let entry = RaftGrpcService::from_proto_entry(proto_entry(0, Vec::new(), true)).unwrap();
        assert_eq!(entry.log_id.index, 7);
        assert!(matches!(entry.payload, openraft::EntryPayload::Blank));
    }

    #[test]
    fn missing_vote_is_a_protocol_error() {
        assert!(required_vote(None, "AppendEntries").is_err());
        assert!(required_vote(None, "Vote").is_err());

        let proto = crate::raft::proto_convert::to_proto_vote(&Vote::new(3, 7));
        let vote = required_vote(Some(proto), "Vote").unwrap();
        assert_eq!(vote.leader_id().term, 3);
        assert_eq!(vote.leader_id().node_id, 7);
    }

    #[test]
    fn transfer_expectations_cover_the_successor_and_one_convergence_term() {
        // Vote::new(term, node_id)
        assert_eq!(transfer_election_terms(&Vote::new(7, 2)), (8, 9));
    }

    #[test]
    fn transfer_handler_registers_the_expected_election_on_every_receiver() {
        let prod = include_str!("grpc_service.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("production section");
        let start = prod
            .find("async fn transfer_leader(")
            .expect("transfer_leader handler is missing");
        let body = &prod[start..start.saturating_add(2600).min(prod.len())];
        for token in [
            "transfer_election_terms(&from_leader)",
            "for term in [successor_term, convergence_term]",
            "telemetry::expect_transfer_election(",
            "raft_node.node_id()",
            "raft_node.transfer_election_window()",
        ] {
            assert!(body.contains(token), "transfer handler lost `{token}`");
        }
        assert!(
            !body.contains("raft_node.metrics().current_term"),
            "transfer expectation must come from the authorizing vote, not stale local metrics"
        );
        assert!(
            !body.contains("TRANSFER_ELECTION_WINDOW"),
            "the window must follow the configured election timeout"
        );
    }

    #[test]
    fn membership_response_distinguishes_commit_from_leader_step_down() {
        assert!(
            MEMBERSHIP_COMMIT_MESSAGE.contains("committed"),
            "membership response must not claim a completed handover"
        );
        assert!(
            !MEMBERSHIP_COMMIT_MESSAGE.contains("successfully"),
            "membership response must not imply the removed leader already stepped down"
        );
    }

    #[test]
    fn generic_election_rpc_uses_pre_vote_without_a_forced_override() {
        let prod = include_str!("grpc_service.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("production section");
        let start = prod
            .find("async fn trigger_election(")
            .expect("trigger_election handler is missing");
        let body = &prod[start..start.saturating_add(1600).min(prod.len())];
        assert!(
            body.contains("trigger().elect(true)"),
            "the generic election RPC must start with PreVote"
        );
        assert!(
            !body.contains("trigger().elect(false)"),
            "a forced election must not be reachable from the generic RPC"
        );
    }

    fn snapshot_chunk(
        offset: u64,
        data: &[u8],
        done: bool,
        body_size: Option<u64>,
        crc32: Option<u64>,
    ) -> ProtoInstallSnapshotRequest {
        ProtoInstallSnapshotRequest {
            term: 1,
            leader_id: 1,
            meta: None,
            offset,
            data: data.to_vec(),
            done,
            vote: None,
            body_size,
            crc32,
        }
    }

    #[test]
    fn complete_snapshot_stream_passes_integrity_checks() {
        let body = b"hello world";
        let mut validator = SnapshotStreamValidator::new();
        assert!(
            !validator
                .accept(&snapshot_chunk(
                    0,
                    b"hello",
                    false,
                    Some(body.len() as u64),
                    None
                ))
                .unwrap()
        );
        assert!(
            validator
                .accept(&snapshot_chunk(
                    5,
                    b" world",
                    true,
                    Some(body.len() as u64),
                    Some(crc32fast::hash(body) as u64),
                ))
                .unwrap()
        );
        validator
            .finish()
            .expect("a complete stream must be installable");
    }

    /// A stream that ends without `done` used to be flushed and installed.
    #[test]
    fn truncated_snapshot_stream_is_rejected() {
        let mut validator = SnapshotStreamValidator::new();
        validator
            .accept(&snapshot_chunk(0, b"hello", false, Some(11), None))
            .unwrap();
        assert!(validator.finish().is_err());
    }

    #[test]
    fn duplicate_or_out_of_order_snapshot_offset_is_rejected() {
        let mut validator = SnapshotStreamValidator::new();
        validator
            .accept(&snapshot_chunk(0, b"hello", false, Some(11), None))
            .unwrap();
        assert!(
            validator
                .accept(&snapshot_chunk(0, b"hello", false, Some(11), None))
                .is_err()
        );
        assert!(
            validator
                .accept(&snapshot_chunk(7, b" world", true, Some(11), Some(0)))
                .is_err()
        );
    }

    #[test]
    fn snapshot_crc_mismatch_is_rejected() {
        let mut validator = SnapshotStreamValidator::new();
        validator
            .accept(&snapshot_chunk(0, b"hello world", true, Some(11), Some(0)))
            .unwrap();
        assert!(
            validator.finish().is_err(),
            "a wrong checksum must not allow installation"
        );
    }

    #[test]
    fn snapshot_declared_size_is_enforced() {
        let mut validator = SnapshotStreamValidator::new();
        assert!(
            validator
                .accept(&snapshot_chunk(0, b"hello", false, None, None))
                .is_err()
        );
        let mut validator = SnapshotStreamValidator::new();
        assert!(
            validator
                .accept(&snapshot_chunk(0, b"hello", false, Some(4), None))
                .is_err()
        );
    }

    #[test]
    fn vote_request_keeps_transfer_authorization_only_for_real_elections() {
        let proto = ProtoVoteRequest {
            term: 3,
            candidate_id: 7,
            last_log_id: None,
            vote: Some(crate::raft::proto_convert::to_proto_vote(&Vote::new(3, 7))),
            leadership_transfer_from: Some(crate::raft::proto_convert::to_proto_vote(
                &Vote::new_committed(2, 1),
            )),
        };

        let real = vote_request_from_proto(proto, "Vote", true).unwrap();
        assert_eq!(
            real.leadership_transfer_from,
            Some(Vote::new_committed(2, 1)),
            "a leadership transfer must authorize the successor under the leader lease"
        );

        let pre = vote_request_from_proto(proto, "PreVote", false).unwrap();
        assert_eq!(
            pre.leadership_transfer_from, None,
            "pre-vote must not inherit the transfer authorization"
        );
    }

    #[test]
    fn normal_entry_round_trips() {
        let request = RaftRequest::ConfigRemove {
            data_id: "a.properties".to_string(),
            group: "DEFAULT_GROUP".to_string(),
            tenant: String::new(),
            history: None,
            now_ms: 1_700_000_000_000,
        };
        let payload = bincode::serialize(&request).unwrap();
        let entry = RaftGrpcService::from_proto_entry(proto_entry(1, payload, true)).unwrap();
        match entry.payload {
            openraft::EntryPayload::Normal(decoded) => {
                assert_eq!(decoded.op_type(), request.op_type());
            }
            other => panic!("expected Normal payload, got {other:?}"),
        }
    }

    fn log_id(term: u64, index: u64) -> LogId {
        LogId::new(CommittedLeaderId { term, node_id: 1 }, index)
    }

    #[test]
    fn append_result_success_keeps_the_wire_shape() {
        let (success, match_log, higher_vote) = append_result_to_proto(Ok(Some(log_id(2, 9))));
        assert!(success);
        assert!(match_log.is_none());
        assert!(higher_vote.is_none());
    }

    #[test]
    fn append_result_conflict_maps_to_wire_conflict() {
        let (success, conflict, higher_vote) = append_result_to_proto(Err(AppendError::Conflict {
            log_id: log_id(2, 7),
            hint: None,
        }));
        assert!(!success);
        let conflict = conflict.unwrap();
        assert_eq!(
            (conflict.term, conflict.index, conflict.leader_id),
            (0, 0, 0)
        );
        assert!(higher_vote.is_none());
    }

    #[test]
    fn append_result_higher_vote_preserves_committed_flag() {
        let (success, conflict, higher_vote) =
            append_result_to_proto(Err(AppendError::HigherVote(Vote::new_committed(3, 7))));
        assert!(!success);
        assert!(conflict.is_none());
        let vote = higher_vote.unwrap();
        assert_eq!((vote.term, vote.leader_id, vote.committed), (3, 7, true));
    }

    #[tokio::test]
    async fn failed_snapshot_transfer_removes_staging_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recv-partial");
        tokio::fs::write(&path, b"partial").await.unwrap();

        let result: Result<(), String> =
            with_snapshot_staging(path.clone(), async { Err("stream failed".to_string()) }).await;
        assert_eq!(result.unwrap_err(), "stream failed");
        assert!(
            !path.exists(),
            "a failed transfer must never leave a partial snapshot behind"
        );
    }

    #[tokio::test]
    async fn successful_snapshot_transfer_keeps_staging_file_for_install() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recv-complete");
        tokio::fs::write(&path, b"complete").await.unwrap();

        let result: Result<(), String> =
            with_snapshot_staging(path.clone(), async { Ok(()) }).await;
        assert!(result.is_ok());
        assert!(
            path.exists(),
            "the inner install path owns cleanup after publishing the body"
        );
    }

    /// Guard: every install failure path, including a dropped stream and a
    /// failed sync, must go through the common staging cleanup wrapper.
    #[test]
    fn install_snapshot_uses_staging_cleanup_wrapper() {
        let src = include_str!("grpc_service.rs");
        assert!(
            src.contains("with_snapshot_staging(cleanup_path, async {"),
            "install_snapshot must wrap staging in the cleanup guard"
        );
    }
}
