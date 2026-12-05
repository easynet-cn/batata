# OpenRaft 0.10.2 Usage Audit and Remediation

> Scope: read-only audit of batata's OpenRaft integration, triggered by the
> leadership-transfer bug fixed in `ed546f50`, followed by implementation of
> every finding. The audit itself found no P0 correctness defect.

## 0. Baseline and correction

- `Cargo.lock`: `openraft 0.10.2` (`checksum 868351338c...`), published
  2026-11-30.
- `Cargo.toml` declares `openraft = { version = "0.10", features = ["serde"] }`;
  the lockfile is authoritative for this build.
- Audited tree: `ed546f50`. All remediations below are in the working tree
  derived from that commit.
- Final full gate after these remediations:
  `reports/regression/20261204-212658/report.md`, `GATE PASSED` in 73m26s,
  header `ed546f50 (dirty)`, 4698 unit tests passed / 0 failed, 6 matrix
  combinations, 0 Raft health anomalies, telemetry active, blockers=0/known=0.
  The earlier gate `20261204-184503` predates these remediations.
- **Correction applied:** earlier notes and `docs/raft-timing.md` said 0.10.1;
  version labels and cited source line numbers now use 0.10.2.

Sources:

- Official 0.10.2 `Config` docs:
  <https://docs.rs/openraft/0.10.2/openraft/struct.Config.html>
- Official 0.10.2 in-crate docs: `src/docs/cluster_control/leadership.md`,
  `src/docs/protocol/read.md`, `src/docs/data/log_pointers.md`
- Local crate source:
  `/Users/terry/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/openraft-0.10.2/src/`
- batata Raft code: `crates/batata-consistency/src/raft/`,
  `crates/batata-plugin-consul/src/operator.rs`

## 1. Conclusion

No P0 correctness defect was found. The transfer bug fixed in `ed546f50` was a
batata application-layer bug (target selection and marker registration), not an
OpenRaft semantic misuse.

All audit findings are now implemented:

| ID | Severity | Status | Remediation |
|---|---|---|---|
| P1-1 | P1 | Fixed | Call `openraft::Config::validate()` at startup through `validated_openraft_config()`; add a call-site guard test. |
| P1-2 | P1 | Fixed | Derive the transfer-election marker window from `RaftConfig::transfer_election_window()` instead of a fixed 5s constant. |
| P2-1 | P2 | Fixed | Generic election RPC now uses `elect(true)` (PreVote); no forced override is exposed. |
| P2-2 | P2 | Fixed | Recovery leader-change wait now uses `RaftNode::leader_change_wait()` = `2 * E_max`. |
| P2-3 | P2 | Fixed | Membership admin response and API docs distinguish config commit from removed-leader step-down. |
| P2-4 | P2 | Fixed | Version labels and source line references updated to openraft 0.10.2. |
| OPT | — | Fixed | Transfer target now prefers the voter with the greatest matched log, with the old deterministic fallback. |
| OK-1 | — | Aligned | PreVote, leader-restore, read policy, persistence and transfer target safety. |

## 2. Fixes in detail

### P1-1: upstream `Config::validate()` at startup

Evidence before the fix:

- `node.rs` built `Arc::new(config.to_openraft_config())` and passed it to
  `Raft::new()`.
- `0.10.2/src/raft/mod.rs:601-603` only runs
  `config.validate_channel_sizes(...)`; the full `Config::validate()` at
  `src/config/config.rs:950` was never called in production.
- Batata's `RaftConfig::validate()` only covers a subset of upstream invariants
  and runs before any directory or RocksDB is opened.

Implemented:

- `RaftConfig::validated_openraft_config()` calls
  `self.to_openraft_config().validate()?` and returns `Arc<Config>`.
- `RaftNode::new_with_full_options()` uses that helper. Batata's own validator
  is intentionally kept for fail-fast diagnostics.
- `validated_openraft_config_rejects_an_invalid_mapping` proves the call site
  rejects `max_payload_entries=0`, which batata's own validator accepts.
- `startup_uses_upstream_validated_openraft_config` guards the constructor
  against bypassing the helper.

### P1-2: derived transfer-election window

Evidence before the fix:

- `TRANSFER_ELECTION_WINDOW` was a fixed 5s constant used by both the network
  transfer RPC and the leader-local transfer path.
- The official 0.10.2 guide gives the source one sampled election timeout
  (at most `E_max`) before it may start a recovery election; convergence can
  take another maximum window, especially with PreVote enabled.
- Production defaults (`E=1000ms`, `E_max=2000ms`) happened to fit in 5s, but
  larger election timeouts would let the marker expire too early.

Implemented:

```rust
pub fn transfer_election_window(&self) -> Duration {
    let timing = self.timing();
    let handover_and_convergence = timing
        .election_timeout_max
        .saturating_mul(2)
        .saturating_add(self.heartbeat_interval());
    handover_and_convergence.max(timing.election_cycle)
}
```

- Production window grows from 5s to 7s (`2 * E_max + H`), never below one
  full election cycle.
- Both transfer registration sites call `transfer_election_window()`; the
  fixed constant is removed.
- The marker remains scoped by node and term with the same two-term allowance,
  so this does not become a blanket election suppression.
- `derived_transfer_and_leader_wait_windows_follow_election_timeout` pins the
  derivation for both production and slow configurations.

### P2-1: generic election RPC uses PreVote

Evidence before the fix:

- `trigger_election` called `trigger().elect(false)`, which raises the term
  even if a healthy leader lease is still valid and can make that leader step
  down.
- The only caller is leaderless recovery (`ensure_leader_elected`), where no
  valid lease suppresses a PreVote round.

Implemented:

- `trigger_election` now calls `trigger().elect(true)`.
- No `force` flag was added: a forced override would expose a way to disrupt a
  healthy leader from an admin RPC, while the recovery path works through
  PreVote. A comment records this reasoning.
- `generic_election_rpc_uses_pre_vote_without_a_forced_override` guards the
  production handler body against regressions to `elect(false)`.

### P2-2: derived leader-change wait

Evidence before the fix:

- `ensure_leader_elected` waited a fixed 2s after nudging a node.
- The official guide waits `2 * election_timeout_max`; with production
  `E_max=2000ms` that is 4s. A 2s wait can give up before a legitimate
  convergence election completes.

Implemented:

- `RaftConfig::leader_change_wait()` returns `2 * E_max` with saturating
  arithmetic; `RaftNode` exposes it to callers.
- `ensure_leader_elected` uses `raft_node.leader_change_wait()`.
- The derivation is pinned by the same timing test as P1-2.

### P2-3: membership commit vs leader step-down

Evidence before the fix:

- `change_membership()` logs "Membership changed successfully" when the config
  commits. In 0.10.2 the response reports the commit; the removed leader's
  step-down (`removed_leader_step_down`, default `After(150ms)`) is a later,
  separately observable event.

Implemented:

- `RaftNode::change_membership()` documents that the call returns on commit,
  not on handover, and that callers needing handover must wait on
  `RaftMetrics::state`.
- The gRPC response now uses `MEMBERSHIP_COMMIT_MESSAGE`:
  "Membership change committed; removed-leader step-down may still be in
  progress".
- `membership_response_distinguishes_commit_from_leader_step_down` pins the
  wording.

### P2-4: version and source-reference drift

Updated to openraft 0.10.2:

- `docs/raft-timing.md`: version labels, docs.rs links, `DEFAULTS` line range
  (`config.rs:60-86`), `Config::validate()` range (`:950-1050`), heartbeat
  hard-TTL paths (`core/heartbeat/heartbeat_send.rs:77,137`,
  `replication/mod.rs:413-414`) and `pre_elect()` (`engine_impl.rs:332-376`).
- `crates/batata-consistency/src/raft/config.rs`, `network.rs`,
  `tests/openraft_storage_conformance.rs`: all 0.10.1 labels and cited paths.

Substantive timing conclusions were re-checked and still hold in 0.10.2.

### Optional: most up-to-date transfer target

Implemented in `pick_transfer_target()`:

- Build a matched-log map from `RaftMetrics::replication` keyed by the
  membership node address.
- Among eligible voters (Up, not the receiver, not the serving leader), prefer
  the greatest matched `LogId`, matching openraft's guidance that the most
  up-to-date voter catches up fastest.
- Metrics are leader-only; a follower receiving the request falls back to the
  deterministic first eligible voter.
- `transfer_target_prefers_the_most_up_to_date_voter` verifies both preference
  and fallback, and the existing self-transfer guard test still passes.

## 3. Areas found aligned (unchanged)

### 3.1 PreVote and leader restore

`enable_pre_vote: Some(true)` and `enable_leader_restore: Some(false)` remain
explicit and deliberate. `RocksLogStore::append` fsyncs before `IOFlushed`, so
the upstream reason for immediate leader restore does not apply.

### 3.2 Read path

`ensure_linearizable(ReadPolicy::ReadIndex)` performs a fresh quorum
confirmation and waits for the state machine to apply the read log id.
`enable_local_lease_read` and `enable_relaxed_read` remain off.

### 3.3 Persistence, recovery, snapshots and runtimes

- Votes and logs use `set_sync(true)`; `append()` fires `IOFlushed` only after
  the durable write.
- `last_applied` is persisted; 0.10.2 promotes `committed` to `last_applied`
  when the saved committed pointer lags.
- Snapshot chunk sizing is shared between the openraft config and the gRPC
  sender; CRC32 and staging checks are unchanged.
- No DashMap guard crosses an `await`; RocksDB work stays on the blocking
  pool.

### 3.4 Defaulted 0.10.2 fields

`heartbeat_min_interval`, `max_append_entries`, channel/batch settings,
relaxed-read toggles, `removed_leader_step_down`, `quorum_loss_probe_interval`,
`backoff`, `reset_backoff_on_transfer_leader`, `allow_log_reversion` and the
tick toggles remain at upstream defaults. Guardrails recorded in the audit
still apply: `allow_log_reversion` stays off, relaxed read needs a two-phase
rollout, reset-backoff-on-transfer stays on, and a future quorum-loss probe
must satisfy `R >= leader_lease + E_max`.

## 4. Verification

- `cargo fmt --all`: PASS.
- `cargo clippy -p batata-consistency -p batata-plugin-consul --all-targets
  -- -D warnings`: PASS.
- `cargo test -p batata-consistency --lib`: 223 passed, 0 failed.
- `cargo test -p batata-plugin-consul --lib operator`: 31 passed, 0 failed.
- `python3 scripts/raft_health_check.py --self-test`: 15/15 passed.
- `git diff --check`: PASS.
- Full regression gate after these changes:
  `reports/regression/20261204-212658/report.md`, `GATE PASSED` in 73m26s
  (fmt, check, unit 4698/0, sim 27+2+4, integration rc=0 for rust/nacos/consul,
  matrix 6 combinations with 0 anomalies and telemetry active; blockers=0,
  known=0). `reports/regression/latest` points to that report.

No health-gate classification was weakened. The only change to
`raft_health_check.py` remains the earlier self-test fixture cleanup.
