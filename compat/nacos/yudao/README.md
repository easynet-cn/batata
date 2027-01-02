# Nacos ↔ batata real-project compatibility harness (yudao-cloud)

Real-project compatibility test: run the **yudao-cloud `master-jdk25`** stack
(JDK 25 / Spring Boot 4.1.2 / Spring Cloud Alibaba 2025.1.0.0 / Nacos client 3.x)
against upstream **Nacos 3.3.2** (`baseline`; `baseline-330` is a legacy alias
for the same pin) or **batata**, using an identical client configuration.

The target under test is **batata's Nacos-compatible surface**; upstream Nacos
is the A/B baseline, and yudao-cloud is the fixed real-world client used to
exercise registration, config, gateway routing and login. The harness lives at
`compat/nacos/yudao/` inside the batata repo for version control, but is **not**
part of batata's own test gates. It does not touch `crates/`, `conf/`,
`scripts/*.sh`, SDK reports, or CI.

## Test target

- **yudao-cloud**: `/Users/terry/work/github/easynet-cn/yudao-cloud` @ `master-jdk25`
  (HEAD `6baa894a3`). Only `gateway`, `system-server`, `infra-server` are run.
- **batata**: built from this repo's HEAD into `batata-compat:local` (Linux image).
- **Business DB**: MySQL 8.4 (yudao's own SQL, unchanged).
- **batata storage**: embedded RocksDB or external MySQL/PostgreSQL depending on combo.

## Deployment matrix

| combo | registry | batata storage | nodes |
|-------|----------|----------------|-------|
| `baseline` | Nacos 3.3.2 | n/a (embedded Derby) | 1 |
| `baseline-330` (legacy alias) | Nacos 3.3.2 | n/a | 1 |
| `baseline-mysql` | Nacos 3.3.2, external MySQL | n/a (`nacos_<batch>` DB) | 1 |
| `baseline-postgres` | Nacos 3.3.2, external PostgreSQL | n/a (`nacos_<batch>` DB) | 1 |
| `standalone-rock` | batata | embedded RocksDB | 1 |
| `standalone-mysql` | batata | external MySQL | 1 |
| `standalone-postgres` | batata | external PostgreSQL | 1 |
| `cluster-rock` | batata | embedded RocksDB | 3 (Raft) |
| `cluster-mysql` | batata | external MySQL | 3 (Raft) |
| `cluster-postgres` | batata | external PostgreSQL | 3 (Raft) |

Every combo uses fresh, run-scoped named volumes (`ydc_<run>_<vol>`) so
stale Raft votes/logs cannot leak between runs. Cluster nodes restart lockstep,
never rolling. `down` intentionally keeps those volumes so the batch databases
remain inspectable; delete them explicitly when done.

## Version alignment and pinned source evidence

The canonical baseline now uses Nacos 3.3.2, matching batata's declared target.
`baseline-330` remains as a legacy combo name for historical report continuity
and resolves to the same 3.3.2 image. The yudao client is deliberately
unchanged (SCA 2025.1.0.0 → `nacos-client` 3.1.1), so this harness keeps the
real-project dependency chain intact.

Pinned upstream checks (official `alibaba/nacos` tags, not the local `develop`
branch):

- `AbilityKey.java` @ `3.0.3` (`d14ae0c`) declares four `SERVER` keys:
  `supportPersistentInstanceByGrpc`, `fuzzyWatch`, `lock`, `mcp`.
- `AbilityKey.java` @ `3.3.0` (`e61ba82`) declares those four plus
  `mcpDraftRelease`, `agent`, `agentCardV1`, `radV1`, `radWatchV1`. The nine-key
  set matches batata's `F-NAC-CSDK-007` target, so the `abilityTable` difference
  against `baseline` is version skew, not a batata defect.
- `ServiceInfo.java` @ both tags: `allIps` defaults to `false`; `getKey()` calls
  `getGroupedServiceName()`, which prepends `groupName` only when it is non-empty
  and the name has no `@@`. Batata returns a bare `name` together with
  `groupName=DEFAULT_GROUP`, so the Java client still derives
  `DEFAULT_GROUP@@<service>`.
- `Instance.java` @ both tags: `validate()` calls `fillDefaultValue()`, which
  defaults a blank `clusterName` to `DEFAULT`; heartbeat/delete timeout getters
  fall back to constants via metadata. Batata's `DEFAULT` cluster segment is
  therefore compatible with upstream client defaults.

Remaining items are runtime/harness evidence only: `/v3/client/*` strictness,
sub-second config read-back staleness, `-401 connection already disconnect`,
proxy capture gaps, and Raft election gating. They were not re-derived from
pinned server-side source in this step.

## A/B method

The yudao services always use `SPRING_CLOUD_NACOS_SERVER_ADDR=nacos:8848`.
The `nacos` alias now points at `compat-proxy`, which forwards to the registry
service (`nacos-upstream`, either Nacos or batata). The proxy is identical in
every combo; for client-visible traffic the **only server-side difference** is
which registry answers `nacos-upstream`. Namespace/group/Data IDs are
identical. Harness-side seed/probe calls use v2 Admin everywhere except the
opt-in 3.3.0 baseline, which must use v3 Admin after upstream removed v1/v2.

Recording planes: `yudao-http` (gateway login/user HTTP), `nacos-http`
(v2/v3/admin HTTP) and `sdk-grpc` (Nacos `Request` and `BiRequestStream`
services, including `Payload.metadata.type` and JSON body). Server/cluster
gRPC on 9849 is deliberately out of scope: this harness does not aim for
server-to-server parity with Java Nacos.

Phases (per combo):

1. **Phase 1** — service registration (gateway/system/infra present in
   `/nacos/v2/ns/instance/list`), config pulled via `spring.config.import`
   (`compat.marker` visible in `/actuator/env`), login through gateway
   (`/admin-api/system/auth/login`), user list with bearer token. For batata,
   additionally gate on `ready=true` + `raftLeader` from `/v3/admin/core/state`.
2. **Phase 2** — config hot update (new marker published mid-run, asserted in
   registry and after `/actuator/refresh`), gray-routing metadata and
   `version` header routing.
3. **Phase 3** — lockstep registry restart, then re-probe registration/config/
   login. Raft health is checked from captured logs with the repo's
   `scripts/raft_health_check.py` (4 anomaly types + telemetry liveness).

## Layout

- `compose/` — reference overlays (the runner generates a self-contained
  compose per combo via `scripts/gen_compose.py` instead).
- `scripts/gen_baseline_db_compose.py` — lightweight upstream Nacos 3.3.2 +
  external MySQL 8.4 / PostgreSQL 18 profile with pinned DDL from
  `docs/compat/nacos/conf`, for deployed-database comparison via
  `scripts/live_schema_diff.py` (no yudao stack required):

```bash
RUN=<repo>/data/live-db/<run>
python3 scripts/gen_baseline_db_compose.py mysql "$RUN/compose.yml"    # or postgres
RUN_DIR="$RUN" docker-compose -f "$RUN/compose.yml" up -d
```

Generated files must live under `$HOME` (podman does not bind-mount `/tmp`).
- `scripts/` — generator, seed, probe, per-combo runner, matrix driver,
  `db_probe.py` (read-only DB access), `analyze_yudao.py` (post-hoc analyzer),
  `drop_batch_db.sh` (optional batch DB cleanup).
- `config/seed/` — config templates (rendered by `seed.sh`).
- Harness source: `<repo>/compat/nacos/yudao/`.
- Runtime data: `<repo>/data/compat-yudao/<run>/<combo>/` (git-ignored).
- Reports: `<repo>/reports/compat-yudao/<run>/` (git-ignored). The
  `compat-yudao` prefix is retained for continuity with historical evidence;
  it is an output namespace, not the source-tree location.

## Running

```bash
# Prerequisites: podman machine >= 12 GiB RAM; jars built with Maven (JDK 25);
# images: batata-compat:local, yudao-{gateway,system-server,infra-server}:compat,
# mysql:8.4, redis:7.4-alpine, nacos-server:v3.3.2, postgres:18.

bash compat/nacos/yudao/scripts/run_matrix.sh 20261212-180000

# Or a single combo:
bash compat/nacos/yudao/scripts/run_matrix.sh 20261212-180000 standalone-postgres
```

Results: `reports/compat-yudao/<run>/matrix-summary.tsv` plus per-combo
`phase{1,2,3}.txt`, `raft-health.txt`, and `summary.txt`.

## Batch databases, timing metrics and post-hoc analysis

Collection (`run_combo.sh` / `run_matrix.sh`) writes **evidence only** — no
analyzer is invoked inline, so an analyzer bug can never force a test re-run.

- Each combo owns a `BATCH_ID` (matrix default `<run>_<combo>`). External DBs
  are named `batata_<batch>` (batata combos) and `nacos_<batch>`
  (`baseline-mysql` / `baseline-postgres`). Different batches coexist in the
  same MySQL/PostgreSQL server; DBs and volumes are kept by default and can be
  deleted by the owner (`scripts/drop_batch_db.sh <compose.yml> <compose.env>
  <service> <dialect> <db_name> [--yes]`, dry-run without `--yes`).
- Before `down`, external-DB combos export `db/snapshot.json` (normalized rows
  of `users`, `roles`, `permissions`, `tenant_info`, `config_info`,
  `his_config_info`, `config_info_gray`, `config_tags_relation`),
  `db/dump.sql` (`mysqldump` / `pg_dump`) and `db/manifest.json` with sha256.
  Every combo also writes `manifest.json` with `batch_id`, `run_dir`, DB
  identity and capture file list.
- Timing metrics follow the other compat harnesses: the recording proxy stamps
  monotonic `ts_ns` / `elapsed_ns` on every C2S/S2C record (same fields as
  `compat/nacos/sdk-diff/proxy/main.go`), and `probe.sh` emits `TIMING|<case>|
  <ms>|<verdict>` lines. All latency numbers are advisory, never verdicts.
- Run the offline analyzer as many times as needed:

```bash
python3 compat/nacos/yudao/scripts/analyze_yudao.py reports/compat-yudao/<run> \
    [--batch <batch_id>] [--baseline-combo <combo>] [--mode auto|live|file]
python3 compat/nacos/yudao/scripts/analyze_yudao.py --self-test
```

`--baseline-combo` is needed for dialect-matched A/B (e.g.
`--baseline-combo baseline-mysql` when analyzing `standalone-mysql`), because
`analyze_captures.py` also accepts an optional `[baseline_combo]` argument.

`--mode live` reads `batata_<batch>` / `nacos_<batch>` directly via read-only
`SELECT`; `--mode file` reads `db/snapshot.json` (works even after the DBs are
deleted); `auto` prefers files and falls back to live DBs. Outputs:
`response-diff.*` and `capture-health.txt` (from `analyze_captures.py`),
`latency-summary.tsv` / `latency.tsv` (proxy monotonic p50/p90/max, same
columns as `sdk-diff`), `timing-summary.tsv` (paired probe assertion ms),
`db-diff.tsv` / `db-diff-summary.txt` (seed + config table row diff, excluding
upstream AI seed noise), and `root-cause-summary.txt` which triages
`LOGIC_DEFECT_CANDIDATE` (response/storage divergence first) ahead of
`PERF_SUSPECT` (latency ratio > 1.5 on matched exchanges, advisory only).

Seed/config row normalization follows `compat/_shared/storage_diff.py
--align-generated`: generated auto-increment IDs (`id` / `nid` / `tid`),
dynamic timestamps, NULL-vs-empty-string on optional columns and fixed-width
CHAR padding are treated as equivalent; semantic fields (`content`, `md5`,
`data_id`, `group_id`, `tenant_id`, `op_type`, `ext_info`, `publish_type`,
`src_ip`) are never normalized away. Upstream AI seed groups
(`agentspec__enc.*`, `skill_enc.*`, `skill_*`, `nacos_internal`) are excluded
as `EXPECTED_AI_SEED_SKEW`.

Live validation (`20270102-205500`, HEAD `9c2b403f`): `baseline-mysql`,
`standalone-mysql` and `standalone-postgres` PASS all three phases;
`baseline-postgres` hit the documented upstream `-401 connection already
disconnect` proxy limitation (reproduced on retry `20270102-211500`), but its
DB snapshot exports fine. Both dialect pairs report `DB_DIFF=MATCH` in `file`
and `live` modes; MySQL `latency-summary.tsv` shows one `PERF_SUSPECT`
(`POST /admin-api/system/auth/login` p50 33.92 ms vs 52.60 ms, ratio 1.55)
while all 16 paired probe assertions are equal or faster on batata.

## Notes

- batata auth is disabled in the compose flags to isolate data-plane protocol
  compatibility. Admin bootstrap/token channel was verified separately.
- The gateway has no HTTP healthcheck in compose, so the runner polls
  `/actuator/health` directly before probing.
- Time is not a constraint; each combo is sequential and fully isolated.

## Known non-blocking observations (recorded 2026-12-12)

These are deliberately **not** fixed before the matrix run; the probe logic is
unchanged. They are recorded so later results are not over-interpreted.

1. Nacos 3 separates Admin / Console / Client / Server API planes.
   `/nacos/v3/admin/core/state` is a management-plane endpoint; in this harness
   it is used only as a batata health/leader gate, never as a client assertion.
   yudao uses SCA 2025.1.0.0 + nacos-client 3.1.1 and does not call Admin APIs
   from business code.

2. Upstream Nacos 3.0.3 does expose HTTP Client APIs
   (`/nacos/v3/client/cs/config`, `/nacos/v3/client/ns/instance`,
   `/nacos/v3/client/ns/instance/list`), verified against the running baseline
   image. The behavioural probes still exercise the legacy `/nacos/v2/*` HTTP
   surface for config/instance checks; the recording proxy now captures all
   HTTP paths, including `/nacos/v3/client/*`, for field-level A/B diffing.
   The Java client's primary runtime channel is gRPC, now captured by the
   `sdk-grpc` proxy plane.

3. Concrete untested difference: `GET /nacos/v3/client/cs/config` on Nacos 3.0.3
   requires `groupName` and returns 400 when only `group` is supplied; batata's
   `resolved_group()` accepts both (`groupName` canonical, `group` retained for
   v2-era callers). Since the harness seeds/reads via `/v2/cs/config`, this
   strictness difference is masked.

4. Baseline investigation (2026-12-12, run `20261212-201000`): Nacos 3.0.3
   server logs show the config push and gateway `NacosContextRefresher` change
   event arriving normally. A controlled write/read experiment on the same
   baseline showed the first two immediate reads returning the old value and
   the third read (same second) returning the new one. This sub-second stale
   read is a property of the upstream baseline itself, not of batata. The probe
   therefore uses a bounded poll (30 × 2s) and records how long it took; it is
   not an unbounded wait.

5. Spring Boot masks `/actuator/env` values (`******`) by default. The original
   `client_refresh` assertion grepped the raw response for the marker and could
   never pass. The runner now passes
   `-Dmanagement.endpoint.env.show-values=always` through `JAVA_OPTS`, and the
   probe parses the `compat.marker` value from the Nacos-backed property source.

6. `gen_compose.py` previously emitted `JAVA_OPTS` as a literal, so the runner's
   env-file value was ignored. It now interpolates `${JAVA_OPTS:-...}`.

7. MySQL 8.4 removed `--default-authentication-plugin`; the batata image has
   no `mysql-rsa` feature, so a `caching_sha2_password` `batata` user fails
   with `RSA auth backend disabled`. Harness fix: start MySQL 8.4 with
   `--mysql-native-password=ON` and run an init SQL that alters the created
   user to `mysql_native_password`, matching the repo's existing compose test
   intent.

8. `postgres:18` rejects a volume mounted at `/var/lib/postgresql/data` as an
   unused mount; harness now mounts at `/var/lib/postgresql`.

9. External-DB cluster nodes had no `depends_on` on the DB service, causing
   `Name or service not known` during startup. All cluster nodes now wait for
   the DB healthcheck before starting.

Status: items 1-3 remain recorded-only (non-blocking). Items 4-9 were confirmed
by logs/controlled experiments and fixed before continuing. Final behavioural
run `20261212-201700`: all 7 combos PASS, see
`reports/compat-yudao/20261212-201700/matrix-summary.tsv`.

## Recording proxy (added after the behavioural matrix)

Build the proxy image before rerunning:

```bash
bash compat/nacos/yudao/scripts/build_proxy.sh
```

Each combo captures `yudao-http.jsonl`, `nacos-http.jsonl` and
`sdk-grpc.jsonl` under `reports/<run>/<combo>/captures/`. The proxy is a dumb
raw recorder: HTTP stores method/path/raw query/headers/base64 body; gRPC
stores the full marshaled `Payload` as base64. It does **no** JSON decoding,
no field extraction, no redaction, no schema assumptions. All interpretation
lives in the offline analyzer, so it can be re-run without re-running the
containers. `COMBO_RESULT` is unaffected by diff results. 9849
server-to-server traffic is out of scope.

The recording proxy owns the host `GW_PORT`; the gateway container has no host
port (only `expose: 48080` on the compat network). Otherwise proxy and gateway
compete for the same host port and the gateway fails to start.

`analyze_captures.py <report_run_dir> <combo>` is the unified analyzer. It:
- decodes the Nacos `Payload` envelope with a stdlib-only protobuf wire reader
  (no Python protobuf dependency) and JSON-decodes `Any.value` / HTTP bodies;
- redacts secrets and normalizes only provably dynamic fields
  (`requestId`, `connectionId`, `clientIp`, `lastRefTime`, `ts`, `timestamp`,
  `lastModified`);
- matches payloads per exchange by normalized fingerprint (multiset), so the
  two servers' different number of health probes / config reads does not
  create false MISMATCHes;
- writes `decoded/<plane>.jsonl` (evidence), `response-diff.tsv`,
  `response-diff.jsonl`, `response-diff-summary.txt` under the combo report dir.

Verdicts: `RAW_EQUAL` (identical), `SEMANTIC_EQUAL` (equal after normalization),
`BASELINE_ONLY` / `COMBO_ONLY` (shape present on one side only; a candidate
deep-difference for manual review). Dynamic-field normalization is deliberately
tight — semantic fields such as `abilityTable`, `hosts`, `instanceId`, `md5`,
`content` are never normalized away.

Final validation run `20261212-233657` (raw-capture proxy + offline analyzer):
all seven combos PASS behaviourally (`phase1/2/3=0`, `raft_health=0`).
Field-level diff reports `MISMATCH=0` for every batata combo. The analyzer now
also marks `CAPTURE_HEALTH=INCOMPLETE` when the `sdk-grpc` plane has zero raw
records on either side; absence of records is not evidence of protocol parity.
Under this stricter rule all six batata diffs are `INCOMPLETE` because the
canonical baseline capture has zero gRPC records (combo sides have 210-263).
Behavioural PASS is unaffected: the analyzer is report-only. One-sided shapes
were surfaced for review; see `## Root-cause findings` below.

Version A/A run `20261213-092425`: `baseline` (3.0.3) and `baseline-330`
(3.3.0) both PASS (`phase1/2/3=0`, `raft_health=0`). `baseline-330` uses the
v3 Admin plane for seed/probe because Nacos 3.2+ removed v1/v2 Admin APIs;
this produces expected `BASELINE_ONLY=23` / `COMBO_ONLY=22` one-sided shapes.
`CAPTURE_HEALTH=INCOMPLETE` because both `sdk-grpc` planes were empty; the
shared HTTP shapes still show `MISMATCH=0`. Runtime `abilityTable` evidence
therefore comes from `20261212-222720` (3.0.3: four keys) and
`20261212-233657` (batata: nine keys), corroborated by pinned upstream source.

## Root-cause findings (20261212-215500)

1. `SetupAckRequest.abilityTable` — the direction in an earlier note was
   reversed. Upstream Nacos 3.0.3 advertises four keys
   (`fuzzyWatch`, `lock`, `mcp`, `supportPersistentInstanceByGrpc`); batata
   advertises the nine-key GA set (`agent`, `agentCardV1`, `mcpDraftRelease`,
   `radV1`, `radWatchV1` added). This is intentional: `F-NAC-CSDK-007` targets
   Nacos 3.3.0 GA, whose pinned `AbilityKey.java` @ tag `3.3.0` (`e61ba82`)
   declares all nine keys; tag `3.0.3` (`d14ae0c`) declares only four. No fix.
2. `SubscribeServiceResponse.serviceInfo` / `/nacos/v2/ns/instance/list` —
   batata systematically returns a bare `service.name`, `allIps=true` when the
   service has instances, and an `instanceId` whose cluster segment is
   `DEFAULT`; upstream 3.0.3 returns a grouped `name`, `allIps=false`, and
   preserves the empty cluster segment sent by the Java client. The Java
   `ServiceInfo.getKey()` re-groups a bare name, and heartbeat/delete timeout
   getters derive defaults from metadata, so SCA 2025.1.0.0 resolves instances
   correctly. This is a non-blocking wire-shape divergence, not a timing bug.
3. The sparse baseline gRPC capture in `20261212-215500` was a **harness
   defect**: phase 3 restarted only `nacos` for baseline, leaving the proxy's
   long-lived gRPC `ClientConn` dialling the old upstream IP (44
   `Unavailable/dial tcp ... i/o timeout` errors). Restarting the proxy too is
   **not** the fix: yudao ephemeral registrations are bound to the proxy-side
   connection id, so Nacos rejects every re-registration with `-401 connection
   already disconnect` (observed in `20261212-221256`, baseline phase 3). The
   proxy now keeps downstream connections alive, rebuilds only its upstream
   `ClientConn` after the registry is healthy again (SIGHUP + dial-error
   fallback). The analyzer writes `capture-health.txt` and marks
   `CAPTURE_HEALTH=INCOMPLETE` on any dial error, and now also when either
   side's `sdk-grpc` plane has zero raw records. Clean rerun
   `20261212-222720`: baseline and `standalone-rock` both PASS and
   `MISMATCH=0`; the newer stricter rule would mark that run `INCOMPLETE` too
   only if one side's gRPC plane were empty (both were populated there).
   Batata cluster phase 3 uses stop-all-then-start-all instead of `compose
   restart`: sequential restart let one node observe the old leader and emit a
   spurious `steady_state_election` during the restart window
   (`cluster-mysql`, `20261212-223037`). The single-node Nacos baseline no
   longer restarts at all: both `restart` and `stop/start` produced flaky yudao
   ephemeral re-registration through the proxy (some runs recovered, others
   got `-401 connection already disconnect` or left services unregistered).
   Baseline phase 3 still re-probes registration/config/login, but restart
   semantics are gated only on the batata side.
4. `ConfigChangeBatchListenResponse.changedConfigs` still appears once only on
   the batata side in the clean run. This is **not** the same harness defect:
   the baseline client had no pending gRPC `ConfigBatchListen` at hot-update
   time (it pulled config through `/nacos/v2/cs/config`), while the batata side
   had a pending gRPC listen and received the changed-config notification. Both
   clients passed `config.client_refresh` in phase 2. This is a different
   config-channel usage by the same client against the two server versions,
   recorded as `COMBO_ONLY`, not a behavioral failure.
5. Nacos 3.3.0 `baseline-330` required two deployment changes, both verified
   against upstream source: v1/v2 Admin APIs were removed from the main
   distribution after 3.2.0, so seed/probe use `/v3/admin/*`; and 3.3.0 enables
   SDK/admin/console auth by default, so `NACOS_CORE_AUTH_ENABLED`,
   `NACOS_CORE_AUTH_ADMIN_ENABLED` and `NACOS_CORE_AUTH_CONSOLE_ENABLED` are
   explicitly false. The opt-in A/A run PASSes behaviourally, but its gRPC
   plane is empty on both sides, so it cannot replace the earlier runtime
   `abilityTable` evidence.
