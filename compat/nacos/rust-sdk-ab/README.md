# Rust SDK ↔ upstream Nacos A/B differential harness (`rust-sdk-ab`)

Advisory, report-only harness that runs the **unmodified** `batata-client-tests`
and `batata-maintainer-tests` suites against:

- **baseline** — upstream `docker.io/nacos/nacos-server:v3.3.2`
- **batata** — this repo's `batata-compat:local`

## Why this exists

`batata-client` and `batata-maintainer-client` are published Rust SDKs for
**Batata/Nacos** (`Cargo.toml` descriptions), not batata-internal test helpers.
Their correctness baseline is therefore the upstream Nacos server, just like
the server's. Previously all 125 + 77 Rust SDK E2E cases ran only against
batata, so a client/server shared wire deviation could keep them green while
the client failed against upstream Nacos.

| Harness | Driver | Proves |
|---|---|---|
| `sdk-tests/batata-client-tests`, `batata-maintainer-tests` | Rust SDKs → batata | single-side regression (matrix gate) |
| `compat/nacos/sdk-diff` | official Java SDK 3.3.2 → upstream vs batata | official SDK wire face |
| `compat/nacos/sdk-ab` | official Java/Go SDK suites → upstream vs batata | official SDK behaviour A/B |
| **`compat/nacos/rust-sdk-ab`** | **Rust SDK suites → upstream vs batata** | **Rust SDK upstream compatibility** |

## Method

1. `sdk-tests/{batata-client-tests,batata-maintainer-tests}/tests/common.rs`
   reads `BATATA_SDK_SERVER`, `BATATA_SDK_USERNAME`, `BATATA_SDK_PASSWORD`,
   `BATATA_SDK_CONTEXT_PATH` (defaults reproduce the existing matrix).
2. Both sides run with auth enabled and the `nacos`/`nacos` admin user (the
   Rust SDK suites always exercise JWT login, so auth-off baselines would fail
   on a missing user rather than on SDK behaviour). Both sides bootstrap the
   `nacos` admin user via `POST /nacos/v3/auth/user/admin` after healthcheck.
3. Registry ports are published on the host: HTTP `19148`/`19149` and gRPC
   `20148`/`20149`. The Rust SDK derives `grpc_port = http_port + 1000`, so
   `BATATA_SDK_SERVER=127.0.0.1:<http_port>` matches the published gRPC port
   without any SDK change. The Java/Go recording proxy from `sdk-diff` is
   deliberately **not** used here: it maps one upstream connection per inbound
   TCP peer, which does not match the Rust SDK's gRPC channel shape (ServerCheck
   succeeds, subsequent requests stall). Wire diffing is covered by `sdk-diff`.
4. `scripts/analyze.py` produces per-case behaviour A/B (`behavior.tsv`),
   upstream-failure triage (`upstream-failures.tsv`), and isolated per-case
   wall time (`timing.tsv`, `timing-summary.txt`). Only `BOTH_PASS` cases enter
   latency comparison — an early upstream failure finishes fast and would
   otherwise masquerade as a batata slowdown.
5. `scripts/storage_probe.py` performs write-then-read checks on both sides and
   dumps persisted config content/md5/type, namespaces, and naming instances to
   `storage-snapshot.json` / `storage-probe.tsv` (convergence latency included).
   `root_cause.py` compares those snapshots into `storage-diff.tsv` — response
   codes alone never establish that the same state was stored.
6. `scripts/run_client_probes.py` runs symmetric 8-operation latency probes for
   `batata-client` (Rust) and the upstream Java SDK 3.3.2 on the same server,
   creating a fresh client per operation. `client-latency.tsv` answers whether
   `batata-client` actually outperforms the native Java client; only steps that
   succeed on both clients are paired (upstream read-after-write staleness can
   make a fresh-read step fail on baseline).
7. `scripts/root_cause.py` classifies every `BATATA_ONLY` failure against the
   *executable* batata Rust route table vs upstream Java controller mappings,
   the persisted storage diff, and upstream's own API tests. Unknown failures
   default to `SHARED_CONTRACT_DEFECT` so stale excuses cannot accumulate.

### Verdict semantics

| Verdict | Meaning |
|---|---|
| `BOTH_PASS` | compatible on both sides |
| `UPSTREAM_ONLY` | upstream passes, batata fails → server-side compatibility gap |
| `BATATA_ONLY` | upstream fails, batata passes → **must be classified** by `root_cause.py` before judging |
| `BOTH_FAIL` | both fail (shared defect or environment constraint) |

`root-cause.tsv` distinguishes `BATATA_ONLY_API` / `BATATA_ONLY_METHOD`
(batata-only endpoints, excluded from upstream-failure counts),
`UPSTREAM_READ_STALENESS` (only when `storage-diff.tsv` confirms identical
persisted state), `SHARED_SEMANTIC_DIFF` (same endpoint, different server
contract), `UPSTREAM_HISTORY_GUARD`, `SHARED_WIRE_FORMAT_DIFF`, and
`SHARED_CONTRACT_DEFECT` (requires SDK fix).

## Usage

```bash
bash compat/nacos/rust-sdk-ab/scripts/run_ab.sh [run_id]
```

Outputs (git-ignored):
- runtime data: `<repo>/data/compat-rust-sdk-ab/<run>/`
- reports: `<repo>/reports/compat-rust-sdk-ab/<run>/`

The runner always exits 0; verdicts never gate CI.

## Findings (latest run `20270102-rust-ab-v13`)

**206 cases**: `BOTH_PASS=169`, batata **206/206 PASS**, upstream
**169/206 PASS**, `UPSTREAM_ONLY=0`, `BATATA_ONLY=37`.

Every `BATATA_ONLY` case is classified by `root_cause.py` against executable
route tables and persisted storage (see `root-cause.tsv`):

| Category | Count | Meaning |
|---|---:|---|
| `BATATA_ONLY_API` | 4 | batata-only `GET /v3/admin/core/cluster/health` / `node/self/health` (upstream 404) — excluded from upstream-failure count |
| `BATATA_ONLY_METHOD` | 2 | `POST /v3/admin/cs/config/beta` exists only on batata (upstream 405) — excluded |
| `UPSTREAM_READ_STALENESS` | 13 | upstream returns `code=300` on immediate read-after-write, while `storage-diff.tsv` confirms identical persisted content + MD5 |
| `SHARED_SEMANTIC_DIFF` | 16 | same endpoint, different server contract (upstream `ServiceForm` defaults `ephemeral=false`, persistent services reject ephemeral registration; async visibility/selection) |
| `SHARED_WIRE_FORMAT_DIFF` | 1 | config import: upstream multipart ZIP vs batata JSON `ConfigImportDTO` (console/admin API; **the Nacos Java SDK itself has no config import/export**, so this is not a `batata-client` parity gap) |
| `UPSTREAM_HISTORY_GUARD` | 1 | upstream deliberately returns 400 `Source must not be null` when previous history is absent (asserted by upstream's own OpenAPI test) |
| `SHARED_CONTRACT_DEFECT` | 0 | no unexplained SDK wire defect remains |

**Persisted storage** (`storage-diff.tsv`): config contents, MD5 (from the read
API), namespace, and all naming instance state (ip/port/weight/healthy/enabled/
ephemeral/cluster/metadata) match across both sides; convergence is 0 ms on
batata vs ~160 ms on upstream for config writes and ~650 ms for naming writes.
One list-DTO note: upstream `/v3/admin/cs/history/configs` reports `md5: null`
even though its read API returns the same MD5 as batata.

**Latency** (`timing-summary.txt`, `client-latency-summary.txt`):
- 169 `BOTH_PASS` cases, isolated per-case wall time: batata **95626 ms** vs
  upstream **101505 ms**, p50 **51 ms** vs **69 ms**, `batata_slower=0`.
  (v8's apparent 1 s batata slowdowns were early upstream failures on
  persistent services; failed cases are now excluded from latency comparison.)
- Symmetric Rust vs Java SDK probes on the same server: Rust now **wins every
  paired step** on both sides — batata **334 ms** vs Java **1130 ms** (7/7,
  init 330 vs 874 ms, op 1 vs 251 ms); upstream **323 ms** vs Java **902 ms**
  (5/5, init 313 vs 650 ms, op 8 vs 250 ms). Replacing the fixed 100 ms
  `connect()` sleep with bounded `SetupAckRequest` negotiation (300 ms
  fallback for legacy servers) cut Rust cold-client setup from ~160 ms to
  ~45-55 ms per client; v11 was 1142 vs 1143 ms on batata.

### SDK defects found and fixed by this harness

1. **Bi-stream connection deadlock (P0, `crates/batata-client/src/grpc/connection.rs`)** —
   setup pre-queued before awaiting bi-stream headers; ~22 s → ~0.1 s.
2. **`ConfigQueryResponse` omitted fields (P0, `crates/batata-api/src/config/model.rs`)** —
   `#[serde(default)]` for upstream `CONFIG_NOT_FOUND` (300) payloads.
3. **18 upstream wire/DTO/admin-contract fixes** — `namespaceId`, `configImport`
   query, listener/loader/log endpoints, `ConfigBasicInfo`/`ServiceSelector`/
   `ClientListResponse`/`Context`/`NamingContext` tolerance, `lockOperationEnum`
   + `NACOS_LOCK` default + RELEASE lockType, FuzzyWatch exposure + push
   handlers +    `groupKeyPattern`/`CANCEL_WATCH`/`receivedGroupKeys`, and
   `PUT /v3/admin/ai/prompt/scope` on server and maintainer client.
4. **Cold-client setup latency (P2, `crates/batata-client/src/grpc/connection.rs`)** —
   advertise `abilityTable` (`fuzzyWatch`, `lock`) so Nacos 3.x emits
   `SetupAckRequest`, wait for that ack with a bounded 300 ms legacy-server
   fallback instead of a fixed 100 ms sleep, and keep forwarding the ack to
   the push dispatcher. Rust cold-client total dropped from ~1142 ms to
   ~329 ms on batata and ~1232 ms to ~323 ms upstream.
5. **Java-SDK push/contract parity (P2, `batata-client`, `batata-api`)** —
   consume `SetupAckRequest.ability_table` (`AbilityStatus` / `is_server_ability_supported`),
   answer `ClientConfigMetricRequest` with requested cache/snapshot metrics,
   and implement `LockNotificationRequest` + `wait_time`/`waiter_retry`
   FIFO wait queue (`lock_with_wait`). The two new lock wait-queue cases pass
   on both upstream Nacos 3.3.2 and batata (v13 `BOTH_PASS=169`).
