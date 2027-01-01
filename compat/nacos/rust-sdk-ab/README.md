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
   upstream-failure triage (`upstream-failures.tsv`), and `summary.txt`.

### Verdict semantics

| Verdict | Meaning |
|---|---|
| `BOTH_PASS` | compatible on both sides |
| `UPSTREAM_ONLY` | upstream passes, batata fails → server-side compatibility gap |
| `BATATA_ONLY` | upstream fails, batata passes → **triage**: either a batata-only admin endpoint, or a genuine Rust SDK defect against upstream |
| `BOTH_FAIL` | both fail (shared defect or environment constraint) |

`upstream-failures.tsv` lists every case that failed against upstream Nacos with
its panic line, so SDK defects can be separated from batata-specific endpoints
(`/v3/admin/core/state/readiness`, plugin/cluster introspection, etc.).

## Usage

```bash
bash compat/nacos/rust-sdk-ab/scripts/run_ab.sh [run_id]
```

Outputs (git-ignored):
- runtime data: `<repo>/data/compat-rust-sdk-ab/<run>/`
- reports: `<repo>/reports/compat-rust-sdk-ab/<run>/`

The runner always exits 0; verdicts never gate CI.

## Baseline findings (run `20270101-rust-ab-v2`)

First full dual-side run after the initial SDK fixes: **201 cases**, batata
**201/201 PASS**, upstream Nacos 3.3.2 **147/201 PASS**, `UPSTREAM_ONLY=0`,
`BOTH_PASS=147`, `BATATA_ONLY=54`. The 54 upstream failures break down as:

| Category | Count | Diagnosis |
|---|---:|---|
| `ServerError code=300` | 12 | Upstream's known sub-second config read staleness (publish then immediate get); `sdk-diff` uses a bounded poll for the same reason |
| Naming/config semantics or read lag | 14 | Upstream `allIps` / registration visibility / batata-specific admin assertions |
| HTTP decode error | 10 | Admin response DTO shape or error body differences |
| HTTP 400 | 8 | Admin form/param contract differences |
| HTTP 404 / 405 | 6 | Batata-only admin endpoints absent on upstream |
| Naming selection / weight | 3 | Upstream selection semantics |
| fuzzyWatch ability | 1 | Upstream ability negotiation (see `DIAG-002`) |

### SDK defects found and fixed by this harness

1. **Bi-stream connection deadlock (P0, `crates/batata-client/src/grpc/connection.rs`)** —
   `connect_with_tls` awaited `request_bi_stream(...).await` before sending
   `ConnectionSetupRequest`, while upstream Nacos 3.3.x's
   `GrpcBiStreamRequestAcceptor` sends HTTP/2 response headers only after the
   first client message. Result: every gRPC connection stalled (~22s or
   indefinite) against upstream. Setup is now pre-queued into the bounded mpsc
   channel and the bi-stream reader runs in the background, matching the
   official Java async stub. Connection setup dropped from ~22s to ~0.1s.
2. **`ConfigQueryResponse` missing payload fields (P0, `crates/batata-api/src/config/model.rs`)** —
   upstream omits `content`/`md5`/`contentType`/`lastModified`/`beta` on a
   `CONFIG_NOT_FOUND` (300) response; the strict Rust DTO failed to deserialize
   it. Added `#[serde(default)]` on payload fields with a regression test using
   the upstream not-found wire shape.

Remaining upstream admin HTTP 400/decode cases are batata-extension or
admin-contract differences to triage case-by-case; they are tracked in
`reports/compat-rust-sdk-ab/20270101-rust-ab-v2/upstream-failures.tsv`.
