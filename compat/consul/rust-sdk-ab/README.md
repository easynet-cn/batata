# Consul Rust SDK ↔ upstream Consul A/B differential harness (`rust-sdk-ab`)

Advisory, report-only harness that runs the **9 deterministic curated scenarios**
from [`compat/consul/sdk-diff/`](../sdk-diff/README.md) with **both**
`batata-consul-client` (Rust) and the official `github.com/hashicorp/consul/api`
(Go v1.35.1) against:

- **baseline** — upstream `docker.io/hashicorp/consul:2.1.1`
- **batata** — this repo's `batata-compat:local`

under both `acl-off` and `acl-on`. Nothing here gates CI (`run_ab.sh` exits 0).

## Why this exists

`crates/batata-consul-client/README.md` declares method-level parity with the
upstream Go Consul SDK and "usable against HashiCorp Consul as well". Like
`batata-client`, its correctness baseline is the **upstream server**, not
batata's simplified semantics. Previously all 129 Rust E2E cases ran only
against batata, while `compat/consul/sdk-ab` and `sdk-diff` only exercised the
official Go SDK. This harness closes that gap for the Rust SDK.

| Harness | Driver | Proves |
|---|---|---|
| `sdk-tests/batata-consul-client-tests` | Rust → batata | single-side regression (matrix gate) |
| `compat/consul/sdk-ab` | official Go → upstream vs batata | Go SDK behaviour A/B |
| `compat/consul/sdk-diff` | official Go → upstream vs batata | Go wire + persisted state |
| **`compat/consul/rust-sdk-ab`** | **Rust + Go → upstream vs batata** | **Rust SDK upstream compatibility, wire, storage, latency** |

## Method

1. `sdk-tests/batata-consul-client-tests/tests/common.rs` reads
   `BATATA_CONSUL_CLIENT_ADDR` / `BATATA_CONSUL_CLIENT_TOKEN` (defaults
   `http://127.0.0.1:8500`, no token), so the same Rust SDK can be driven
   against any side.
2. Both drivers use fixed `sdkdiff-` / `sdkdiff/` identities matching
   `sdk-diff/scenarios/main.go`: `kv-put`, `kv-update`, `kv-delete`,
   `session-create`, `agent-service-register`, `agent-check-register`,
   `config-entry`, `connect-intention`, and `acl-policy-token` (ACL-on only).
   Both emit `SCENARIO|<name>|<PASS|FAIL>|<detail>` and `TIMING|<name>|<ms>`.
3. Each driver gets a **fresh registry + proxy** (8 isolated stacks: 2 ACL
   profiles × 2 servers × 2 client families), so fixed identities such as
   `sdkdiff-policy` never collide across client families. Go requests are
   captured into `captures/go.jsonl` and Rust requests into
   `captures/consul-http.jsonl` by `batata-consul-diff-proxy:local`.
4. Four analysis planes:
   - **Behaviour** — `scripts/analyze.py` → `behavior.tsv`,
     `behavior-summary.txt` (Rust and Go pass/fail per side).
   - **Wire** — `sdk-diff/scripts/analyze.py` diffs Rust baseline vs Rust batata
     (`response-diff.tsv`); `scripts/analyze.py` additionally diffs Go C2S vs
     Rust C2S semantically (`wire-client-diff.tsv`,
     `wire-client-summary.txt`) using the shared Consul normalization profile
     plus zero-value pruning (Go `encoding/json` emits `null` / `""` / `0` /
     zero timestamps that Rust's `skip_serializing_if` omits). A remaining
     `GO_ONLY` / `RUST_ONLY` payload on an upstream route is direct evidence
     of an SDK wire omission.
   - **Persisted state** — `sdk-diff/scripts/state_probe.py` and `state_diff.py`
     run verbatim (zero-filter field-level diff plus pre/post-restart
     consistency) since the identities are shared.
   - **Latency** — `latency.tsv` / `latency-summary.txt` compare paired
     `client-init` and scenario wall times between Rust and Go on the same
     registry side. Only steps succeeding on both clients are paired.
5. `scripts/root_cause.py` classifies each failure and wire mismatch against
   the executable upstream Go SDK route table (`api/*.go` request literals),
   Go SDK behaviour and persisted-state evidence. Unknown failures default to
   `SHARED_CONTRACT_DEFECT`; definitions:
   - `SDK_WIRE_DEFECT` — Rust SDK fails both servers while Go passes both, or
     Go/Rust C2S diverge on an upstream route (requires Rust SDK fix).
   - `BATATA_SERVER_DIFF` — Go SDK passes baseline but fails batata, or Rust
     succeeds upstream and fails batata.
   - `BATATA_ONLY_API` / `UPSTREAM_ONLY_API` — one-sided server capability.
   - `NON_UPSTREAM_EXCHANGE` — route has no upstream Go SDK literal.
   - `SHARED_CONTRACT_DEFECT` — unexplained; fail-closed.

## Isolation

| Dimension | `rust-sdk-ab` | `sdk-diff` |
|---|---|---|
| data / reports | `compat-consul-rust-sdk-ab/`, `reports/compat-consul-rust-sdk-ab/` | `compat-consul-sdk-diff/` |
| compose project | `condrust-<acl>-<combo>-<run>` | `consdiff-...` |
| host ports (proxy / direct) | `19240–19251` / `19244–19255` | `19220–19223` / `19224–19227` |
| images | `batata-consul-rust-sdk-ab:local` + shared proxy/Go state runner | shared proxy/Go state runner |

## Usage

```bash
bash compat/consul/rust-sdk-ab/scripts/build_images.sh
bash compat/consul/rust-sdk-ab/scripts/run_ab.sh [run_id]
cat reports/compat-consul-rust-sdk-ab/<run_id>/summary.txt
```

`build_images.sh` compiles the Linux Rust driver binary offline inside
`rust:1.101.0-bookworm` using the host cargo registry cache and wraps it into
a minimal runtime image, then refreshes the shared Go scenario image (which
now emits `TIMING` lines) and the recording proxy.

P2 extension (not in the default 9-scenario set): the parameterized
`batata-consul-client-tests` suite (129 cases) can be run against both sides
with `BATATA_CONSUL_CLIENT_ADDR` and `BATATA_CONSUL_CLIENT_TOKEN=root`.
Because those cases were authored for batata's simplified semantics, full-suite
A/B produces `GAIN` noise and is kept separate from upstream-contract triage.

## Findings (latest run `20270102-rust-consul-v4`, advisory)

**8 isolated runs** (2 ACL profiles × 2 servers × 2 client families): Rust
**8/8** ACL-off / **9/9** ACL-on, Go **8/8** / **9/9**, on both upstream
Consul 2.1.1 and batata. `root-cause-summary.txt`:
`DISTINCT_SDK_WIRE_DEFECTS=0`, `DISTINCT_SDK_SCENARIO_DEFECTS=0`,
`SHARED_CONTRACT_DEFECT=0`.

- **Semantic Go vs Rust C2S wire**: `equal=19 go_only=0 rust_only=0` (ACL-off)
  and `equal=22 go_only=0 rust_only=0` (ACL-on) on both registry sides.
  Zero-value pruning removes Go's `null` / `""` / `0` / zero-timestamp fields
  that Rust's `skip_serializing_if` omits.
- **Rust wire baseline vs batata**: `RAW_EQUAL=61`, `MISMATCH=0`,
  `BASELINE_ONLY=15`, `COMBO_ONLY=15` (response-shape differences already
  documented in `../sdk-diff/README.md`, not Rust SDK defects).
- **Persisted state** (`state-diff-summary.txt`): `STATE_HEALTH=OK`,
  `RESTART_CONSISTENCY_BASELINE=OK`, `RESTART_CONSISTENCY_COMBO=OK` for both
  ACL profiles; `DEFECT_CANDIDATE=7` (ACL-off) / `9` (ACL-on), matching the
  server-side state categories from `sdk-diff` v4 (node metadata, check
  timing, intention projections, catalog empty service entry).
- **Latency** (`latency-summary.txt`, paired Rust vs Go on the same registry):
  ACL-off baseline 16 vs 15 ms, batata 14 vs 10 ms; ACL-on baseline 17 vs
  18 ms, batata 15 vs 11 ms. `client-init` is 2–3 ms for Rust vs 0 ms for
  Go (Go's `api.NewClient` performs no HTTP setup). No Rust-side latency
  pathology; first-write leader-cache settling is removed by the direct-port
  warm-up.

### SDK defect found and fixed by this harness

- **`ACLToken` / `ACLTokenListEntry` missing upstream `Name`** (`crates/batata-consul-client/src/model.rs`):
  v1's `acl-policy-token` scenario failed on both upstream Consul and batata
  while the official Go SDK passed both, and `wire-client-diff.tsv` showed a
  `GO_ONLY PUT /v1/acl/token` payload containing `"Name":"sdkdiff-token"`
  with no Rust counterpart — a `SDK_WIRE_DEFECT`. Adding `name: Option<String>`
  (rename `Name`, `skip_serializing_if = "Option::is_none"`) and
  `acl_token_round_trips_upstream_name` in `wire_contract_test.rs` made Rust
  pass 9/9 on both servers with semantically identical C2S wire.

## Full 129-case Rust E2E A/B (`scripts/run_full_ab.sh`)

`run_ab.sh` keeps the 9 curated deterministic scenarios (Go/Rust symmetric
wire + storage). For complete `sdk-tests/batata-consul-client-tests` coverage,
`scripts/run_full_ab.sh <run-id>` runs all 129 cases unmodified (using
`BATATA_CONSUL_CLIENT_ADDR` / `BATATA_CONSUL_CLIENT_TOKEN`) against upstream
Consul 2.1.1 and batata on fresh ACL-off registries, then produces per-case
behaviour A/B (`analyze_full.py` → `behavior.tsv`, `behavior-summary.txt`),
captured proxy wire and a zero-filter full-suite persisted-state diff
(`storage-diff.tsv`). It is advisory, report-only and exits 0.

The full-suite run additionally copies proxy captures into the `sdk-diff`
analyzer layout and emits `wire-summary.txt`, so all 129 cases have behaviour,
response/wire and persisted-state A/B planes. `--test-threads=1` is used to
avoid cross-test state interference inside shared binary test processes.
