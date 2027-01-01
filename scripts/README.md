# Console Datasource Test Scripts

Automated test scripts for verifying the Batata console datasource across all deployment modes.

## Prerequisites

- `curl` and `jq` installed
- Batata server built: `cargo build -p batata-server`
- For ExternalDb modes: MySQL or PostgreSQL initialized with schema

## Test Modes

Batata console datasource has 4 deployment combinations:

| Mode | Storage | Nodes | Config Requirement |
|------|---------|-------|--------------------|
| **Standalone + Embedded** | RocksDB | 1 | `batata.sql.init.platform` = empty |
| **Standalone + ExternalDb** | MySQL/PostgreSQL | 1 | `batata.sql.init.platform` = mysql/postgresql |
| **Cluster + ExternalDb** | MySQL/PostgreSQL (shared) | 3 | `batata.sql.init.platform` = mysql/postgresql |
| **Cluster + Embedded** | Raft + RocksDB | 3 | `batata.sql.init.platform` = empty |

The storage mode is determined by `batata.sql.init.platform` in `conf/application.yml`, **independent** of standalone/cluster mode. See [Storage Mode Decision Logic](#storage-mode-decision-logic) for details.

## Quick Start

### 1. Standalone + Embedded (RocksDB)

No external database required. Simplest mode to test.

```bash
# Ensure batata.sql.init.platform is empty in conf/application.yml
# Start server
cargo run -p batata-server -- -m standalone &

# Wait for server to be ready, then run tests
./scripts/test.sh console standalone-embedded
```

### 2. Standalone + ExternalDb (MySQL/PostgreSQL)

```bash
# Create an empty database — Batata creates the schema via SeaORM migrations

# Ensure batata.sql.init.platform: mysql in conf/application.yml
# Start server
cargo run -p batata-server -- -m standalone --db-url "mysql://user:pass@localhost:3306/batata" &

# Run tests
./scripts/test.sh console standalone-externaldb
```

### 3. Cluster + ExternalDb (3-node)

All nodes share the same external database for config storage. Naming service uses distro protocol for ephemeral instance sync.

```bash
# Create an empty database — Batata creates the schema via SeaORM migrations

# Create conf/cluster.conf
echo "127.0.0.1:8848?node_id=1
127.0.0.1:8858?node_id=2
127.0.0.1:8868?node_id=3" > conf/cluster.conf

# Start 3 nodes
cargo run -p batata-server -- -m cluster \
  --db-url "mysql://user:pass@localhost:3306/batata" \
  --main-port 8848 --console-port 8081 &

cargo run -p batata-server -- -m cluster \
  --db-url "mysql://user:pass@localhost:3306/batata" \
  --main-port 8858 --console-port 8082 &

cargo run -p batata-server -- -m cluster \
  --db-url "mysql://user:pass@localhost:3306/batata" \
  --main-port 8868 --console-port 8083 &

# Run tests
./scripts/test.sh console cluster-externaldb
```

### 4. Cluster + Embedded (Raft + RocksDB, 3-node)

No external database. Config storage uses Raft consensus + RocksDB.

```bash
# Create conf/cluster.conf
echo "127.0.0.1:8848?node_id=1
127.0.0.1:8858?node_id=2
127.0.0.1:8868?node_id=3" > conf/cluster.conf

# Ensure batata.sql.init.platform is empty in conf/application.yml
# Start 3 nodes (each needs separate data dir)
cargo run -p batata-server -- -m cluster \
  --main-port 8848 --console-port 8081 &

cargo run -p batata-server -- -m cluster \
  --main-port 8858 --console-port 8082 &

cargo run -p batata-server -- -m cluster \
  --main-port 8868 --console-port 8083 &

# Run tests
./scripts/test.sh console cluster-embedded
```

## File Structure

```
scripts/
├── README.md                       # This file
├── test.sh                         # Unified test entry point (console / separation / apollo / sdk / all)
├── test_utils.sh                   # Shared utilities (login, HTTP, assertions)
├── test_standalone_embedded.sh     # Standalone + RocksDB tests
├── test_standalone_externaldb.sh   # Standalone + MySQL/PostgreSQL tests
├── test_cluster_externaldb.sh      # 3-node Cluster + ExternalDb tests
├── test_cluster_embedded.sh        # 3-node Cluster + Raft+RocksDB tests
├── sdk_run_lib.sh                  # SDK runner helpers (nacos / consul / apollo)
├── gen_sdk_report.sh               # Normalise one SDK suite log -> TEST_REPORT.md
├── gen_sdk_summary.sh              # Aggregate per-suite counts -> suites x combos table
├── cluster_lib.sh                  # Cluster startup/teardown helpers for SDK matrix
├── startup.sh                      # Local multi-node startup helper (used by SDK matrix)
├── init-admin.sh                   # One-time admin bootstrap (nacos/nacos)
├── init-bench-user.sh              # Non-admin user for permission-path benchmarks
├── benchmark.sh                    # wrk/hey throughput benchmark (config / naming / consul)
├── bench_ab.py                     # A/B driver: alternating rounds, median aggregation
├── perf_observability.py           # Host snapshots, per-round log paths, log capping
├── perf_dispersion.py              # Reject medians whose rounds mix distinct populations
├── perf_leader.py                  # Attribute each round to the Raft leader that served it
├── perf_paths.py                   # Split rounds into leader-local / forwarded medians
├── nacos_conf_drift.py             # Pinned Nacos reference config drift guard (check stage)
├── nacos_schema_diff.py            # Per-dialect Nacos schema baseline + ledger (check stage)
├── live_schema_diff.py             # Deployed-DB table/structure/seed advisory (check stage)
├── nacos_takeover_check.py         # Read-only upstream DB takeover preflight (D2/D6)
├── nacos_seed_extract.py           # On-demand extraction of pinned upstream AI seed archives
├── regression.sh                   # Unified regression gate (see "Regression Gate")
├── sim_suites.txt                  # Canonical sim suites read by regression.sh stage_sim
├── regression_whitelist.txt        # Known-failure baseline for the gate
├── regression_perf_baseline.txt    # Performance anchors for `regression.sh --perf`
├── regression_matrix_baseline.txt  # Per-(combo, suite) case counts + passed anchors for `--full`
├── bench_sync_load.py              # Cluster sync load generator (distinct instances)
└── profile.sh                      # CPU profiler harness (perf / sample)
```

### test_utils.sh

Shared library sourced by all test scripts. Provides:

| Category | Functions |
|----------|-----------|
| **Logging** | `log_info`, `log_pass`, `log_fail`, `log_skip`, `log_section` |
| **Auth** | `do_login(url, username, password)` |
| **HTTP** | `console_get`, `console_post_form`, `console_post_json`, `console_put_form`, `console_put_json`, `console_delete`, `main_get`, `main_post_form`, `main_delete` |
| **Assertions** | `assert_http_code`, `assert_success`, `assert_data_equals`, `assert_data_not_empty`, `assert_data_length` |
| **Server** | `wait_for_server`, `start_server`, `stop_server` |
| **ID Gen** | `unique_ns_id`, `unique_data_id`, `unique_service_name` |
| **Summary** | `print_summary` |

## Environment Variables

### Standalone Modes

| Variable | Default | Description |
|----------|---------|-------------|
| `MAIN_PORT` | `8848` | Main HTTP server port |
| `CONSOLE_PORT` | `8081` | Console HTTP server port |
| `USERNAME` | `nacos` | Auth username |
| `PASSWORD` | `nacos` | Auth password |

### Cluster Modes

| Variable | Default | Description |
|----------|---------|-------------|
| `NODE1_MAIN_PORT` | `8848` | Node 1 main port |
| `NODE1_CONSOLE_PORT` | `8081` | Node 1 console port |
| `NODE2_MAIN_PORT` | `8858` | Node 2 main port |
| `NODE2_CONSOLE_PORT` | `8082` | Node 2 console port |
| `NODE3_MAIN_PORT` | `8868` | Node 3 main port |
| `NODE3_CONSOLE_PORT` | `8083` | Node 3 console port |

Example with custom ports:

```bash
MAIN_PORT=9848 CONSOLE_PORT=9081 ./scripts/test.sh console standalone-embedded
```

## Test Coverage

Each test script covers the following areas in order:

| # | Area | Endpoints Tested |
|---|------|-----------------|
| 1 | **Authentication** | `POST /v3/auth/user/login` (both console and main ports) |
| 2 | **Health** | `GET /v3/console/health/liveness`, `/readiness` |
| 3 | **Server State** | `GET /v3/console/server/state` |
| 4 | **Cluster Info** | `/core/cluster/nodes`, `/self`, `/health`, `/count`, `/standalone`, `/leader` |
| 5 | **Namespace CRUD** | `/core/namespace` - list, create, get, update, delete, exist check |
| 6 | **Config CRUD** | `/cs/config` - publish, get, search, update, delete, cross-namespace |
| 7 | **Config Gray/Beta** | `/cs/config/beta` - publish, get, delete |
| 8 | **Config History** | `/cs/history/list`, `/cs/history?nid=` |
| 9 | **Service Discovery** | Register instance (V2 API), list services/instances via console |
| 10 | **Cleanup** | Delete all test resources, verify deletion |

### Cluster-Specific Tests

Cluster scripts additionally test:

| Area | What is Verified |
|------|-----------------|
| **Cluster Formation** | All 3 nodes see each other, state=UP |
| **Raft Leader** | Leader elected, leader address consistent (embedded only) |
| **Data Consistency** | Config written on Node 1 readable on Node 2/3 |
| **Write Forwarding** | Follower writes succeed (forwarded to leader, embedded only) |
| **Distro Sync** | Instances registered on different nodes visible from all nodes |
| **Cross-Node Cleanup** | Resources deleted on one node confirmed gone on others |

## Storage Mode Decision Logic

The storage mode is determined by `batata.sql.init.platform` configuration, with priority **higher** than the standalone/cluster flag:

```
batata.sql.init.platform = "mysql" or "postgresql"
    → ExternalDb (regardless of standalone/cluster)

batata.sql.init.platform = empty + standalone mode
    → StandaloneEmbedded (single-node RocksDB)

batata.sql.init.platform = empty + cluster mode
    → DistributedEmbedded (Raft + RocksDB)
```

This maps to console datasource implementations:

| Storage Mode | Console DataSource | Description |
|-------------|-------------------|-------------|
| ExternalDb | `LocalDataSource` | Direct SeaORM database queries |
| StandaloneEmbedded | `EmbeddedLocalDataSource` | Direct PersistenceService (RocksDB) |
| DistributedEmbedded | `EmbeddedLocalDataSource` | PersistenceService via Raft consensus |

## Port Architecture

Each Batata server node uses 4 ports:

| Port | Offset | Role |
|------|--------|------|
| Main HTTP | base (8848) | V2/V3 API for SDK clients |
| Console HTTP | configurable (8081) | Console admin API |
| SDK gRPC | base + 1000 (9848) | Client SDK communication |
| Cluster gRPC | base + 1001 (9849) | Inter-node cluster communication |

## SDK Compatibility Tests

`scripts/test.sh sdk` runs the **official SDK client test suites** against a real Batata
server with the corresponding compatibility plugin enabled. The suites live under
[`sdk-tests/`](../../sdk-tests) and are executed as Podman (or Docker) Compose test
containers so they do not require a local JVM/Go toolchain to be installed on the host.

| Suite | Language | Batata plugin | Default endpoint |
|-------|----------|---------------|------------------|
| `nacos-java-tests`  | Java (Maven)  | Nacos (`BATATA_PLUGIN_CONSUL_ENABLED` not needed) | `nacos.server=batata:8848` |
| `nacos-go-tests`    | Go (`go test`)| Nacos (`BATATA_PLUGIN_CONSUL_ENABLED` not needed) | `NACOS_SERVER=batata:8848` |
| `consul-go-tests`   | Go (`go test`)| Consul (`BATATA_PLUGIN_CONSUL_ENABLED=true`)       | `CONSUL_HTTP_ADDR=batata:8500` |
| `apollo-java-tests` | Java (Maven)  | Apollo (`BATATA_PLUGIN_APOLLO_ENABLED=true`)       | `apollo.meta=batata:18080` |
| `java-protocol-tests` | Java (Maven) | Nacos + Apollo | `nacos.server=batata:8848`, `apollo.meta=batata:18080` |
| `consul-protocol-tests` | Go (`go test`) | Consul | `CONSUL_HTTP_ADDR=batata:8500` |

> The two `*-protocol-tests` suites are **not** SDK suites. They keep only the
> raw HTTP/gRPC payload assertions that the official SDK public APIs cannot
> express (e.g. protobuf payloads, signed AccessKey headers, OSS-only endpoints).
> JSON/wire DTO contracts belong in the Rust `wire_contract_test.rs` suites;
> behaviour an SDK can exercise belongs in the SDK suite. Protocol suites still
> run in the full matrix so wire drift remains detectable.

> The Apollo plugin does not verify the OpenAPI token by default (`openapi_auth_enabled=false`),
> so the test token `admin` works out of the box. In the `all sdk` stack the batata service
> additionally sets `BATATA_PLUGIN_CONSUL_ENABLED=true` and `BATATA_PLUGIN_APOLLO_ENABLED=true`.

### Prerequisites

- `podman` + `podman-compose` (or `docker` + `docker compose`) available on `PATH`
- Network access to pull base images and (for the Java suites) download Maven dependencies

### Run via test.sh

```bash
# Quick: standalone + embedded, runs nacos + consul + apollo against a local cluster
./scripts/test.sh sdk --quick all

# Matrix: embedded + MySQL + 3-node cluster variants, each with nacos/consul/apollo
./scripts/test.sh sdk --matrix all

# Full: build & run the whole SDK stack with Podman Compose (MySQL + batata + test containers)
./scripts/test.sh all sdk
```

Filter by suite or test class (apollo only shows as a single aggregate here):

```bash
./scripts/test.sh sdk --quick nacos
./scripts/test.sh sdk --matrix apollo
```

### Run a suite manually against a local Batata

Start Batata with the required plugin(s) enabled, then run the suite directly:

```bash
# Nacos (Java)
cd sdk-tests/nacos-java-tests
mvn test -Dnacos.server=127.0.0.1:8848 -Dnacos.username=nacos -Dnacos.password=nacos

# Consul (Go)
cd sdk-tests/consul-go-tests
CONSUL_HTTP_ADDR=http://127.0.0.1:8500 CONSUL_HTTP_TOKEN=root go test ./... -v -count=1

# Apollo (Java)
cd sdk-tests/apollo-java-tests
mvn test -Dapollo.meta=http://127.0.0.1:18080 \
         -Dapollo.openapi.url=http://127.0.0.1:18080 \
         -Dapollo.openapi.token=admin
```

To run only a subset of the Apollo test classes, pass `-Dtest=ApolloConfig*` (or any
prefix of the class name, e.g. `ApolloGray`, `ApolloCluster`).

### Standalone debug (local cluster with Apollo enabled)

Use `startup.sh cluster` to spin up a 3-node local cluster with the Apollo plugin on:

```bash
APOLLO_ENABLED=true ./scripts/startup.sh cluster
```

Each node exposes Apollo on its own port (`18080` / `18090` / `18100` for nodes 1–3 by
default); override with `NODE1_APOLLO_PORT` / `NODE2_APOLLO_PORT` / `NODE3_APOLLO_PORT`.

## Troubleshooting

### Server not ready

If tests fail immediately, the server may not be fully started. Wait for the log message:

```
INFO  Batata server started successfully
```

Or use the liveness endpoint:

```bash
curl -s http://127.0.0.1:8081/v3/console/health/liveness
```

### Authentication failures

Verify the default credentials are correct:

```bash
curl -s -X POST http://127.0.0.1:8081/v3/auth/user/login \
  -d "username=nacos&password=nacos"
```

### Cluster nodes not discovering each other

Ensure `conf/cluster.conf` contains all node addresses with explicit Raft ids, or set `batata.member.list` in `conf/application.yml`:

```yaml
batata.member.list: "127.0.0.1:8848?node_id=1,127.0.0.1:8858?node_id=2,127.0.0.1:8868?node_id=3"
```

### Embedded mode but using external DB

If `batata.sql.init.platform` is set to `mysql` or `postgresql` in `conf/application.yml`, the server will use ExternalDb mode even if started with `-m standalone`. Clear the platform value for embedded mode:

```yaml
batata.sql.init.platform:   # empty = embedded mode
```

## Regression Gate

`scripts/regression.sh` is the single entry point that replaces the handful of
manual commands "run everything" used to mean. It runs the stages, collects
**every** failure, and then decides — a stage failing does not stop the run.

```bash
./scripts/regression.sh                # quick (default): pre-commit self-check
./scripts/regression.sh --standard     # + all core crates + Java/Go SDK suites
./scripts/regression.sh --full         # + 6-combination SDK matrix
./scripts/regression.sh --full --perf  # + performance anchors
./scripts/regression.sh --only unit    # a single stage
```

| Level | Stages |
|-------|--------|
| `quick` | `fmt`, `check`, `unit` (core crates), `sim`, `integration` (standalone + Rust SDK) |
| `standard` | + `unit` (13 crates), `integration` (Java + Go SDK) |
| `full` | + `unit` (24 workspace crates; `batata-integration-tests` excluded), `matrix` (standalone/cluster x rock/mysql/postgres) |

At `full` the unit stage owns every workspace member except the explicit
`UNIT_STAGE_EXCLUSIONS` allowlist. `batata-integration-tests` is excluded
because its tests dial a live server on `127.0.0.1:8081`; it is owned by the
live `integration` stage instead. The `check` stage compares the remaining
members against the union of `CORE_CRATES`/`STANDARD_CRATES`/`FULL_CRATES` and
blocks if a crate falls out of it, if a crate set names a non-member, or if an
exclusion is not itself a workspace member. The extra ten crates are placed at
`full` so quick/standard timings do not change.

### CI coverage

`.github/workflows/ci.yml` keeps the five-feature `cargo check -p
batata-server` matrix (`default`, `consul`, `apollo`, `full`, `no-default`)
and adds a `quality` job with `cargo fmt --all -- --check`,
`cargo clippy --workspace --all-targets -- -D warnings` and `cargo test
--workspace --exclude batata-integration-tests --no-fail-fast`. The workspace
test covers the same 24 crates as the `full` unit stage; the live-server
integration crate stays with the local `integration` stage. Both jobs install `protoc` plus clang/cmake in one apt
transaction and share the cargo/rocksdb cache; the three quality steps run in
one job with `if: always()` so a fmt failure does not hide clippy/test
results. The live-server SDK, matrix and perf stages remain local/gate-only —
CI does not need a running server for these checks.

The three suite names live in `scripts/sim_suites.txt` (one per line;
comments and blank lines ignored), which is the source of truth for
`stage_sim` — they are no longer declared in `regression.sh`. The `check`
stage asserts that file contains exactly these three suites, that each test
binary exists, and that `stage_sim` still reads the file; editing only the
shell script to drop a suite blocks the gate.

`--only sim` runs the protocol-level suites alone. `sim` is a pure-Rust stage:
no server, no SDK, no ports. It runs three `batata-consistency` integration
binaries — `deterministic_raft_simulation` (deterministic in-process Raft with
fault injection and a linearizability checker), `openraft_storage_conformance`
(openraft 0.10's own storage `Suite` against `RocksLogStore`), and
`config_cluster_ordered_pairs` (real three-node gRPC, all nine ordered
write/read pairs). Each writes `logs/sim-<name>.log`; the stage fails closed if
a log is empty, reports zero passed cases, or lacks `test result: ok.`.
The matrix stage remains the authoritative Raft health gate; `sim` validates
the consensus contract, not runtime health.

`deterministic_raft_simulation` is a `required-features` test target:
`stage_sim` passes `--features test-seams`, and CI enables
`batata-consistency/test-seams` for clippy/test. Default builds (including
release) compile without the forwarding/deadline seams, so they cannot be
installed from shipped code.

Exit code is `0` only when nothing outside the whitelist failed.

### Reports

Written to `reports/regression/<timestamp>/report.md` (gitignored), with
`reports/regression/latest` symlinked to the most recent run. Per-stage logs
are under `reports/regression/<timestamp>/logs/`. Gate artifacts never live in
`/tmp`; only the temporary data stores of `bench_ab.py --fresh-store` do.

```
## Stages        | Stage | Status | Detail | Time |
## Blockers      failures that are NOT whitelisted — these fail the gate
## Known failures (whitelisted)  failure -> reason, from regression_whitelist.txt
```

### The whitelist

`scripts/regression_whitelist.txt` holds the known-failure baseline:

```
<stage>|<pattern>|<reason>
```

`<pattern>` is matched as a substring of the failing item (`crate::test::path`
for `unit`, `<suite>: <name>` for `integration`/`matrix`).

Rules:

- Every entry needs a reason **and** the date it was observed. An entry without
  a reason is a suppressed bug, not a baseline.
- Narrow the pattern to the specific test; never whitelist a whole crate.
- **Delete the entry in the same commit that fixes it.** Otherwise the gate
  silently passes a test that no longer runs.

To check the gate actually bites, remove an entry and re-run: the failure must
reappear as a blocker.

### Matrix coverage gate

`--full` runs the 6-combination SDK matrix (standalone/cluster ×
rock/mysql/postgres). A green exit code only means nothing crashed; it cannot
tell that Maven skipped a module and a suite quietly ran 40 cases instead of
531, nor that a runner exited 0 while reporting failed/error cases. So the
matrix stage anchors both coverage and **result status** per
(combination, suite) in `scripts/regression_matrix_baseline.txt`:

```
<combo>|<suite>|<total cases>|<passed>|<failed+errors>
```

The first three fields are required and older three-field baselines remain
valid. The 4th/5th are optional anchors (present in the current file): when
the 4th is present, a run whose `passed` count drops below it blocks the
gate. Independently of the baseline shape, any anchored pair whose current
result row reports `failed + errors > 0` blocks the gate — even if the runner
exited 0. A pair missing from the run, or with fewer total cases than
anchored, still blocks as before.

The parser reads `reports/sdk/latest/results.tsv` with schema:

```
combo|suite|total|passed|failed|errors|skipped
```

and emits a distinct failure for each of: missing pair, shrunk total,
failed/errors, passed below anchor, and malformed result fields. The `check`
stage runs `matrix_result_self_test` against fixtures covering all of these
(and the three-field legacy baseline), and asserts statically that
`stage_matrix` still calls the parser — so removing the result-status check
fails the gate even without a matrix run.

Refresh the anchors after a green run from
`reports/sdk/latest/results.tsv`, in the same commit as the change that moved
them. Totals must never go down; passed anchors come from the same green run.

### Performance gate

`--perf` runs `bench_ab.py` for the `naming` and `config` cases and compares
each median against `scripts/regression_perf_baseline.txt`. Anchors are keyed
by `(machine_id, storage, mode, case)`; a machine with no rows is never
compared against another box's numbers. A scenario fails when its median drops
below `anchor * (1 - tolerance)`, with `tolerance = max(anchor cv_pct,
PERF_TOLERANCE)` and `PERF_TOLERANCE` defaulting to `0.08`. The stage is
**advisory by default** - it is the only stage whose result depends on how busy
the host is - and blocks only when `--perf-gate` is passed.

Before any comparison, `perf_dispersion.py` rejects a median whose recorded
rounds disagree by more than `max(PERF_MAX_SPREAD_PCT, PERF_SPREAD_FACTOR *
anchor cv_pct)` (defaults `20` and `3`). Such a case is reported as
`INCONCLUSIVE`: it is not compared to an anchor, and `--perf-capture` refuses
to write it back as a new anchor; under `--perf-gate` it is a blocker. This is
not a theoretical concern. `bench_ab.py` sends all load to cluster node 1, but
a cold-start Raft election can elect any of the three nodes. When node 1 is
leader the write runs `client_write` locally (~1.8 ms); otherwise the follower
forwards it over gRPC and then waits for its own state machine to catch up
(~7.4 ms). Two rounds of `rocks|cluster|Config Write` were therefore `2701` and
`14631` RPS on 2026-11-21, while both rounds of other runs sat near `2700` -
the 11-15 anchor (`2735`) describes the forwarded population only.
`perf_leader.py` now records the serving leader for every round, so the two
populations are named rather than merely detected; making the leader
deterministic is a separate product-level change. Until then the dispersion
criterion prevents a fake `+217%` verdict.
The `check` stage runs `perf_dispersion.py --self-test`, which also verifies
that the shell wiring in `stage_perf`/`stage_check` has not been dropped.

`perf_leader.py` makes the attribution explicit. After each round's server logs
are capped, it parses the `raft_event="leader_changed"` /
`raft_event="election_settled"` telemetry (ANSI codes included) from the three
node logs and resolves the steady-state leader. Each perf CSV gains a
`# meta build|<sha>|<clean|dirty>|<mode>|<nodes>|batata-server` line and one
`# meta leader|<variant>|r<N>|node<X>|<path>|<term>|<source>|<write_node>` line
per recorded round; `logs/leader-attribution.log` carries the same records as
JSONL. The path is derived from `(leader, write_node)`: load landing on the
leader is `leader-local`, load landing on a follower is `forwarded`, and missing
evidence is `path-unknown` - the parser never guesses from the load target.
`bench_ab.py --write-node N` (also `PERF_WRITE_NODE=N` for the gate) selects the
node that receives all wrk load; the default `1` keeps the existing anchors
valid, and the readiness probe, init scripts and per-node HTTP worker sizing all
follow the same target. Six-field meta lines from older CSVs still parse and
default to `write_node=1`. `regression.sh` prints `logs/perf-<case>.leaders`
next to the verdict and adds the attribution to the advisory of any
`INCONCLUSIVE` scenario. Historical CSVs without meta lines still parse (they
report `NO_LEADER_META`), so this adds observability without changing any gate
or anchor. The `--check-logs` mode can replay an archived round directly;
`--require-meta` is available for a future gate that wants fail-closed
attribution.

`perf_paths.py` completes the dual-path split. It joins the `# meta leader`
lines with the `# raw <variant> Config Write: [..]` samples by round order and
prints one median per write path plus a verdict: `SINGLE_PATH` when all recorded
rounds took one path (the median is a real code path), `MIXED` when both
`leader-local` and `forwarded` appear (the aggregate median describes neither),
and `UNATTRIBUTED` when meta is missing, mismatched or unresolved. On the
2026-11-21 double peak it reports `forwarded n=1 median=2701` and
`leader-local n=1 median=14631` instead of a fake `8666`. The report lands in
`logs/perf-<case>.paths`, is echoed into the perf advisory, and is attached to
any `INCONCLUSIVE` advisory. It is **observability only**: `perf_dispersion.py`
remains the authority on anchor comparison, and no anchor is recaptured.
`--require-single-path` is available for a future fail-closed gate.
The `check` stage runs its self-test against the archived mixed and
forwarded-only CSVs, with mutants guarding the wiring.

The cluster cold-start leader is now **deterministic**: `startup/cluster.rs`
lets only one member (by default the lowest node id) call `Raft::initialize`,
instead of every node doing so and racing three simultaneous elections. The
other members learn the membership from that leader's AppendEntries. This is
controlled by `batata.raft.bootstrap_leader` / `BATATA_RAFT_BOOTSTRAP_LEADER`:
`0` = auto (lowest member id), a positive value pins a member id, a negative
value restores the legacy race as a break-glass option. Because the leader is
then node 1, `PERF_WRITE_NODE` defaults to `0` (auto): standalone uses node 1,
cluster uses node 2 so the measured Config Write still takes the forwarded
path that the `2735` anchor describes. Set `PERF_WRITE_NODE=1` explicitly to
measure the leader-local path. `crates/batata-consistency/tests/config_cluster_ordered_pairs.rs`
runs three cold starts and asserts the designated node wins every time.

`perf_observability.py` makes a slow run explainable afterwards: it appends
JSON-lines host snapshots (load average, CPU count, free disk and memory) to
`logs/perf-host-state.log` before/after each case and each measured round, gives
every `(case, variant, round, node)` its own server log under
`logs/perf-<case>/`, and caps each log at `PERF_SERVER_LOG_MAX_BYTES` (default
4 MiB) while retaining the head, tail and all `raft_event`/WARN/ERROR lines.
Cluster perf also runs those node logs through `raft_health_check.py` with a
`[cluster-rock]` marker so a missing telemetry liveness signal is visible; the
result lands in `logs/perf-<case>-raft-health.log` and in the report's advisory
section. It is **diagnostic, not a gate**: the driver SIGTERMs all three nodes
between rounds, and a peer disappearing during shutdown can emit a
`steady_state_election` WARN just before the shutdown marker. The matrix stage
remains the authoritative Raft health gate. The `check` stage runs twelve script
self-tests (`sdk_port_guard.sh`, `raft_health_check.py`,
`perf_observability.py`, `perf_dispersion.py`, `perf_leader.py`,
`perf_paths.py`, `nacos_conf_drift.py`, `nacos_schema_diff.py`,
`apollo_schema_diff.py`, `live_schema_diff.py`,
`nacos_takeover_check.py`, `nacos_seed_extract.py`) plus four
additional guards: the sim
suite source-of-truth/wiring check (including `--features test-seams`), the
shared `stop_server` SIGTERM→poll→SIGKILL guard, the 24-crate workspace
coverage check with its one explicit live-server exclusion, and the matrix
result-status parser self-test plus its `stage_matrix` wiring check. It asserts
that each artifact exists and contains its PASS marker; the perf helpers also
verify statically that the shell wiring in `stage_perf`/`stage_check` has not
been dropped. The static guards read one function body at a time via
`extract_fn` / `extract_fn_from`, so their own source text cannot satisfy them,
and none greps a `SIM_TESTS` declaration in `regression.sh`.

`nacos_conf_drift.py` keeps `docs/compat/nacos/conf` honest. All nine synced
reference files are pinned by commit and SHA-256 in `UPSTREAM_PIN.txt`;
`--check-refs` is deterministic and runs in the `check` stage, so an accidental
edit to a reference file blocks the gate. `--check-upstream` is a manual
pre-sync review: it fails when the local upstream checkout has moved beyond the
pin (set `NACOS_SRC` to the source checkout, not the stale binary distribution).
`--sync --commit <rev>` performs the re-sync atomically: it copies all nine files
from `git show <rev>:<path>` and rewrites `UPSTREAM_PIN.txt` with the resolved
commit and recomputed digests, so files and pin can never drift apart:

```bash
NACOS_SRC=~/work/github/easynet-cn/nacos \
  python3 scripts/nacos_conf_drift.py --sync --commit 0663cd1ea
```

`nacos_schema_diff.py` is the schema counterpart of that pin. Batata ships no SQL
DDL — its schema lives in `crates/batata-migration/src/m*.rs` and SeaORM renders
it per backend — so there is no second SQL file to diff. The script parses the
migration DSL (resolving each `column_helper` alias through an explicit table),
parses the two pinned upstream DDL files, and compares **each dialect against its
own upstream only**, never MySQL against PostgreSQL. Divergences are recorded in
an in-script ledger keyed `<dialect>:<kind>:<table>.<column>` and the ledger is
bidirectionally honest: an unledgered divergence fails, and a ledger row that no
longer matches anything fails too. Decisions and the normalization rules live in
[`docs/compat/nacos/schema-baseline.md`](../docs/compat/nacos/schema-baseline.md).

`live_schema_diff.py` is the runtime counterpart of that static gate: it
introspects *deployed* MySQL / PostgreSQL containers via `information_schema` /
`pg_catalog`, then compares table counts, column/index structure and system-table
seed rows. Scope follows protocol support, not DB naming:

| Domain | Dialects | Structure | Seed / init data |
|---|---|---|---|
| `nacos` | `mysql`, `postgresql` | Nacos-domain tables, reusing `nacos_schema_diff`'s normalizer and 52-row ledger | `config_info` AI/internal groups, `ai_resource*`, `users`/`roles` key sets |
| `apollo` | `mysql` only | `apollo_*` mapped to upstream PascalCase `ApolloConfigDB`+`ApolloPortalDB` via `apollo_schema_diff.py` (9 documented equivalence rules; other divergences surfaced for review) | upstream `ApolloConfigDB`+`ApolloPortalDB` keys mapped to `apollo_*` keys |
| `consul` | none | skipped (in-memory/embedded store) | skipped |

`apollo_schema_diff.py` pins both upstream MySQL DDL files by commit + SHA-256
in `docs/compat/apollo/conf/UPSTREAM_PIN.txt` (`--check-pinned` in `stage_check`,
`--check-upstream` for manual review, `--sync --commit <rev> --apollo-src <path>`
for re-sync). It normalizes upstream PascalCase tables/columns/index columns to
snake_case `apollo_*`, reuses `nacos_schema_diff`'s canonical type/default rules,
and accepts only explicitly documented representation equivalences (id widening,
timestamp→datetime, bit→bool, additive audit columns, prefix-index equivalence)
plus exact enumerated additive Batata extensions; every other difference is
reported as `UNLEDGERED_ADVISORY`. See
[`docs/compat/apollo/schema-baseline.md`](../docs/compat/apollo/schema-baseline.md).

For **adopting an existing upstream Nacos database**, `live_schema_diff.py`
adds `TAKEOVER_CHECK_REQUIRED` entries (D2 NULL tenant columns, D6 PG timestamp
epoch columns). `scripts/nacos_takeover_check.py` expands those into a
read-only preflight with exact NULL counts and proposed transaction-wrapped SQL:

```bash
python3 scripts/nacos_takeover_check.py --probe \
    --dialect postgresql --container <c> --database nacos
# or analyze a captured JSON: --check-snapshot <file> [--advisory]
```

It never modifies a database, and `--self-test` (22 hermetic cases + mutants)
runs in `stage_check`.

Upstream Nacos git does **not** track `skills-data.zip` / `agentspec-data.zip`;
they are baked into the published image and imported on startup there. Batata
does not vendor those binaries or import them by default — they are optional
built-in AI example assets, not a protocol contract. Their provenance (image
digest, per-zip SHA-256, entry counts) is pinned in
[`docs/compat/nacos/seed/UPSTREAM_SEED_PIN.txt`](../docs/compat/nacos/seed/UPSTREAM_SEED_PIN.txt)
and guarded by `nacos_seed_extract.py --self-test` + `--check-pin` in `stage_check`.
For on-demand A/B reproduction from a locally available image:

```bash
python3 scripts/nacos_seed_extract.py --out /tmp/nacos-seed
# fails closed on SHA-256 mismatch; never pulls an image, never writes into the repo
```

For live AI business-behaviour A/B evidence without vendoring those seed
archives, `compat/nacos/ai-diff/scripts/run_ab.sh` drives 51 deterministic
steps across console CRUD/lifecycle, admin ZIP upload/download, client read,
`.well-known` discovery (including Java-compatible deterministic archive
digests) and a hermetic MCP import pipeline, plus 6 post-restart readback
steps (derived from upstream Nacos 3.3.2 controller tests at `0663cd1e`)
against upstream and batata through the recording proxy, comparing behaviour,
normalized responses and `ab-compat-`-filtered state deltas. Its hermetic
self-tests (`scenarios.py`, `analyze.py`, `gen_compose.py`, `import_stub.py`,
`seed_inventory.py` `--self-test`) run in `stage_check`; the A/B run is
advisory. See [`compat/nacos/ai-diff/README.md`](../compat/nacos/ai-diff/README.md).

The comparison is strictly **advisory**: `--advisory` and `--compare` always
exit 0, and `stage_check` runs the self-tests plus one advisory invocation
without ever failing the gate on a divergence or a missing DB pair. Configure
pairs via `LIVE_DB_PAIRS` (or `data/live-db/pairs.txt`), one per line:

```
domain:dialect:upstream_container:upstream_db:batata_container:batata_db
```

Apollo needs both upstream schemas, joined with `+`:
`apollo:mysql:<container>:ApolloConfigDB+ApolloPortalDB:<batata_container>:<batata_db>`.

To bring up an external-DB upstream baseline (pinned DDL from
`docs/compat/nacos/conf`), use
`compat/nacos/yudao/scripts/gen_baseline_db_compose.py <mysql|postgres> <out.yml>`
and `RUN_DIR=<out dir> docker-compose -f <out.yml> up -d`. Generated files must
live under `$HOME` (not `/tmp`, which podman does not bind-mount).

It needs `target/release/batata-server`; without it the stage is skipped with a
warning rather than failing (a release build can take several minutes and
should not be a surprise side effect of a gate run).

`--perf-capture` records anchors instead of comparing them, overwriting only
the rows for the current `(storage, mode)` pair. After a consensus, storage or
dependency change that can move the hot path, re-capture all four pairs with
the commands in the baseline header; rows with different `captured` dates come
from different binaries and their absolute RPS is not directly comparable.
Commit the refreshed rows in the same commit as the change that moved them.

### Notes

- Unit tests run with `--no-fail-fast`: without it cargo stops at the first
  failing test target and hides every suite behind it.
- `SKIP_FMT=1` / `SKIP_CHECK=1` skip a stage; `SDK_MODE=cluster` changes the
  integration backend; `REGRESSION_KEEP_SERVER=1` leaves the server up.
- `REGRESSION_CRATES="batata-core batata-naming"` overrides the level's crate
  set and runs only those crates in the unit stage — use it to re-check one
  crate without paying for the whole workspace (a cold full-level unit run
  exceeds an hour).
- The integration stage delegates to `test.sh sdk --quick`, which owns server
  startup/teardown — do not start a server by hand for it.
- SDK failure names are parsed from all three runner dialects (go `--- FAIL:`,
  cargo's `failures:` block, maven's `[ERROR] Failures:`), so a red suite
  reports named tests instead of one opaque blocker.

## Benchmark & Profiling

Scripts used to measure throughput and to locate CPU hot spots.

| Script | Purpose |
|--------|---------|
| `benchmark.sh` | wrk/hey throughput for config / naming / consul endpoints |
| `init-admin.sh` | One-time admin bootstrap, required before any authenticated run |
| `init-bench-user.sh` | Creates a **non-admin** user so the authorization path is exercised |
| `bench_sync_load.py` | Registers distinct instances to drive cross-node distro sync |
| `bench_ab.py` | A/B driver: alternating rounds, median aggregation, noise-aware verdict |
| `profile.sh` | Captures CPU profiles (perf on Linux, `sample` on macOS) |

### Running the naming benchmark

```bash
./scripts/startup.sh -m standalone
./scripts/init-admin.sh                 # nacos / nacos
./scripts/init-bench-user.sh            # benchuser / benchpass / BENCH_ROLE
./scripts/benchmark.sh naming
```

Benchmark as a **non-admin** user when measuring authorization cost: the
default `nacos` account is a global admin, so `validate_authority` short-circuits
and never loads role and permission bindings.

```bash
env USERNAME=benchuser PASSWORD=benchpass ./scripts/benchmark.sh naming
```

`env` is required: `USERNAME` is a special variable in zsh, so a plain
`USERNAME=benchuser ./scripts/benchmark.sh` leaves the variable unset in the
script and every request goes out unauthenticated.

### A/B comparisons: use `bench_ab.py`, not two manual runs

A single `benchmark.sh` run is **not** reproducible enough to judge changes of
10-20%. Measured on a 16-core macOS box with the load generator running on the
same machine, the spread between repeated runs of one identical configuration
reached **43%** on Instance Register and **49%** on Service List, and the
numbers drifted downwards over a session (RocksDB compaction, background load).
Two manual runs cannot separate that from a real effect.

`bench_ab.py` controls both dominant error sources:

1. **CPU oversubscription** — the server is started with `-d server` (no console
   server) and `--workers` (default 8), so main + console do not consume 32
   threads on 16 cores, and `wrk` gets cores of its own.
2. **Monotonic drift** — variants are measured in alternating order each round
   (AB, then BA, then AB...), which cancels a linear drift out of the medians.
3. **Store growth — the biggest one.** A 30s `naming` run writes several hundred
   thousand registrations, so RocksDB keeps growing and compacting and
   throughput falls steadily across a session (measured: 13905 -> 7884 RPS for
   an unchanged build). Pass `--fresh-store` to give every run its own empty
   embedded store under `--store-root`; it implies `--init`, because a new store
   has no users. This is what makes runs comparable; AB/BA alone cannot cancel
   it. (It is passed as a `--batata.persistence.embedded.data_dir=...` CLI
   override: the `BATATA_*` env mapping rewrites every underscore to a dot, so
   `data_dir` would arrive as `data.dir` and be silently ignored.)

Each variant is measured once per round after a discarded warmup run, and the
per-case **median** is reported with the observed min/max. A difference is only
called `RESOLVED` when it exceeds the spread of both variants — otherwise it is
reported as `within noise` and must not be quoted as a gain.

```bash
./scripts/bench_ab.py --case naming --rounds 3 --fresh-store \
    --variant off=BATATA_CORE_AUTH_CACHING_ENABLED=false \
    --variant on=
```

Useful flags: `--rounds` (default 3, minimum 2), `--warmup-rounds` (leading rounds
that run but are discarded), `--duration` (30s), `--warmup` (10s, discarded),
`--workers` (8), `--threads` / `--connections` for wrk, `--settle` (idle seconds
between variants), `--fresh-store` / `--store-root` (isolated empty store per
run), `--init` (run the init scripts per variant), `--out` (CSV path). The port
must be free before starting.

Every node in every mode is started with `--batata.server.http.access_log.enabled=false`
(`COMMON_ARGS`): the access log is on by default and costs milliseconds per
request, which is larger than the effects this driver resolves.

Before measuring, the driver logs in and registers one instance and requires the
body to say `code: 0`. Batata answers most failures with **HTTP 200 and an error
code inside the body**, so a variant that rejects everything looks *faster*
(sub-millisecond) rather than broken, and `wrk` reports no non-2xx. A variant
that never passes the probe is skipped instead of producing a fake win.

Concurrency changes the answer: at `-c20` the RBAC cache measured +37% to +54%
and resolved cleanly, while at `-c100` (server saturated) the same comparison was
dominated by queueing and spread up to 90%. Measure below saturation when the
question is "is this path cheaper", and at saturation only when the question is
"what is the ceiling".

Interpreting the output:

```
Instance Register
  off        median      9952   min      9701   max     10240   spread      539 ( 5.4%)
  on         median      9988   min      9810   max     10112   spread      302 ( 3.0%)
  -> on vs off: +36 RPS (+0.4%), noise floor 539 => within noise
```

If every case reports `within noise`, the honest conclusion is that the change
has no *measurable* throughput effect at this load — switch to a CPU profile
(`scripts/profile.sh`) or a lower-concurrency latency test instead of quoting
the median delta.

### Cluster mode

`--mode cluster` starts a real raft cluster instead of a single node. Node 1
(`--base-port`, default 8848) is the one being measured; the peers listen on
`base-port + 10*i` and only absorb raft + distro traffic, so they run with
`--peer-workers` (default 2) HTTP workers to leave cores for `wrk`.

```bash
./scripts/bench_ab.py --mode cluster --nodes 3 --case naming --rounds 3 \
    --fresh-store \
    --variant off=BATATA_CORE_AUTH_CACHING_ENABLED=false \
    --variant on=
```

Notes:

- `--fresh-store` creates one store directory per node (`<store>/node1..nodeN`).
- The driver waits for every node's health probe and then `--cluster-settle`
  seconds (default 10) so raft elects a leader before the first request;
  writing before election fails and would be measured as a fast error.
- The gRPC (+1000) and raft (-1000) sibling ports of every node must be free;
  the driver refuses to start otherwise.
- Cluster throughput is lower than standalone for the same load: every write
  goes through raft and every registration is fanned out by distro. Compare
  variants inside one mode, never across modes.

### Comparing the RBAC cache on and off

```bash
BATATA_CORE_AUTH_CACHING_ENABLED=false ./target/release/batata-server -d merged -m standalone
# equivalent: --batata.core.auth.caching.enabled=false
# or: batata.core.auth.caching.enabled: false in conf/application.yml
```

This is the Batata counterpart of Nacos' `nacos.core.auth.caching.enabled`.
When false every auth lookup reads straight from the storage layer, so the
cache contribution can be measured on a single binary. The same key also
gates the token cache; `batata.core.auth.cache.*` sizes the role and
permission caches.

Turn the cache on and off with the configuration key above and compare with
`bench_ab.py` (see the A/B section):

```bash
./scripts/bench_ab.py --case naming --rounds 3 \
    --variant off=BATATA_CORE_AUTH_CACHING_ENABLED=false \
    --variant on=
```

Do not compare a `sample`/`perf` run against a plain run: a concurrent profiler
distorts throughput, so CPU profiles and throughput runs must be separate.
