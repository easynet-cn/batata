# yudao-cloud ↔ batata compatibility test harness

Real-project compatibility test: run the **yudao-cloud `master-jdk25`** stack
(JDK 25 / Spring Boot 4.1.2 / Spring Cloud Alibaba 2025.1.0.0 / Nacos client 3.x)
against either upstream **Nacos 3.0.3** (baseline) or **batata**, using an
identical client configuration.

This harness lives inside the batata repo for version control, but is **not**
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
| `baseline` | Nacos 3.0.3 | n/a | 1 |
| `standalone-rock` | batata | embedded RocksDB | 1 |
| `standalone-mysql` | batata | external MySQL | 1 |
| `standalone-postgres` | batata | external PostgreSQL | 1 |
| `cluster-rock` | batata | embedded RocksDB | 3 (Raft) |
| `cluster-mysql` | batata | external MySQL | 3 (Raft) |
| `cluster-postgres` | batata | external PostgreSQL | 3 (Raft) |

Every combo uses fresh, uniquely named volumes (`ydc_<run>_<combo>_<vol>`) so
stale Raft votes/logs cannot leak between runs. Cluster nodes restart lockstep,
never rolling.

## A/B method

The yudao services always use `SPRING_CLOUD_NACOS_SERVER_ADDR=nacos:8848`.
The `nacos` alias now points at `compat-proxy`, which forwards to the registry
service (`nacos-upstream`, either Nacos or batata). The proxy is identical in
every combo; the **only server-side difference** is which registry answers
`nacos-upstream`. Namespace/group/Data IDs are identical.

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
- `scripts/` — generator, seed, probe, per-combo runner, matrix driver.
- `config/seed/` — config templates (rendered by `seed.sh`).
- Runtime data: `<repo>/data/compat-yudao/<run>/<combo>/` (git-ignored).
- Reports: `<repo>/reports/compat-yudao/<run>/` (git-ignored).

## Running

```bash
# Prerequisites: podman machine >= 12 GiB RAM; jars built with Maven (JDK 25);
# images: batata-compat:local, yudao-{gateway,system-server,infra-server}:compat,
# mysql:8.4, redis:7.4-alpine, nacos-server:v3.0.3, postgres:18.

bash compat/yudao/scripts/run_matrix.sh 20261212-180000

# Or a single combo:
bash compat/yudao/scripts/run_matrix.sh 20261212-180000 standalone-postgres
```

Results: `reports/compat-yudao/<run>/matrix-summary.tsv` plus per-combo
`phase{1,2,3}.txt`, `raft-health.txt`, and `summary.txt`.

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
bash compat/yudao/scripts/build_proxy.sh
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

Validation run `20261212-215500` (raw-capture proxy + offline analyzer):
baseline and `standalone-rock` both PASS behaviourally. For
`standalone-rock`, field-level diff reports `MISMATCH=0` across all shared
request/response shapes. One-sided shapes were surfaced for review, notably:
`SetupAckRequest.abilityTable` (Nacos advertises agent/rad ability flags that
batata does not), and `SubscribeServiceResponse.serviceInfo.hosts` snapshots
differing by registration timing. These are recorded, not treated as blockers.
