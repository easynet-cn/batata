# 50K static scale test plan — batata 3-node cluster (Nacos Go SDK CLI)

Status: **Phase-1 PASS + upstream A/B parity PASS + post-hardening revalidation PASS + S3/extended/N2 full A/B PASS**
(`tools/scale50k/`, 3-node cluster + 10 Go SDK workers / Java SDK 3.3.1 peer
clients, default auth, no proxy). Final full regression gate **PASS**
(`reports/regression/20261226-003412/report.md`, 4,824 unit tests, matrix 6/6,
0 Raft health anomalies, blockers=0); §18–§19 S2 fault and 50K N3 churn, and §20
S3 / C5–C9 / N4–N7 / N2 revalidations passed with 0 errors, exact set
convergence and 0 residue.
Baseline commit: `17b0b003` (full gate `20261224-055006` PASS, persistent active-check
parity verified against Nacos 3.3.1 in `docs/compat/review-report.md` §44).
Execution uncovered and fixed one further defect: the production health-check
reactor constructed `HealthCheckTask` with `raft_node = None`, so persistent
health transitions only mutated the local node instead of replicating via
`RaftRequest::PersistentInstanceUpdate`, plus a heartbeat-TTL polarity bug that
expired persistent instances (see `docs/compat/review-report.md` §44.1).

## 1. Goals and fixed constraints

- **Scale**: 50,000 registered instances, static load (no churn during measurement).
- **Health checks**: both TCP and HTTP active probes, exercised against upstream-compatible
  persistent instances (`ephemeral=false`); ephemeral instances (`ephemeral=true`) are
  heartbeat-governed only, matching `IpPortBasedClient.init()` / `ClientBeatCheckTaskV2`.
- **Auth**: default auth left on (`batata.core.auth.enabled=true`, `admin=true`,
  `console=true`; `nacos/nacos`), no auth bypass flags.
- **Deployment**: 3-node batata cluster (`-m cluster`, embedded RocksDB, merged mode),
  using the image built from the root `Containerfile` at `17b0b003`.
- **Client**: image based on official `github.com/nacos-group/nacos-sdk-go/v2 v2.3.6`
  (same version as `sdk-tests/nacos-go-tests/go.mod`), exposing a command-line
  register/deregister interface.
- **Control model**: deterministic manifest + **external controller** drives the worker
  containers; containers themselves never decide when to register/deregister/flip health.
- **Compatibility anchor**: every health-state assertion is checked against Nacos 3.3.1
  semantics; Phase 3 repeats the identical manifest against upstream Nacos 3.3.1
  (3-node + MySQL) with no proxy in between.

## 2. Explicit assumptions (to confirm before execution)

| Parameter | Assumption | Rationale |
|---|---|---|
| Service × instance split | **500 services × 100 instances = 50,000** | Keeps `GetService` responses bounded (100 hosts/service), realistic registry shape |
| Worker containers | **10** (`scale-worker-01..10`), 5,000 instances each | 10 independent gRPC client pools; avoids single-client socket/FD bottleneck |
| Podman network | `scale-net` (`10.90.0.0/24`), worker IPs `10.90.0.11..20` | Stable IPs for deterministic instance identity and distro hashing |
| Probe ports | `20000..20099` (100 ports/worker = 1,000 distinct `ip:port`) | Shared across services (upstream-authentic `IpPortBasedClient` model) |
| Service polarity | **150 persistent services** (75 TCP + 75 HTTP) × 100 = 15,000; **350 ephemeral services** × 100 = 35,000 | Upstream `EphemeralClientOperationServiceImpl#batchRegisterInstance` and batata `naming_handler.rs:515` both forbid mixing persistent and ephemeral instances in one service |
| TCP / HTTP split | 50/50 by persistent service: `svc-0000..0074` TCP, `svc-0075..0149` HTTP | Exercises both processors at equal scale |
| Namespace / group | `public` / `DEFAULT_GROUP` | Default auth `nacos/nacos` has full permissions |

## 3. Critical capacity finding (read before choosing the phase split)

`crates/batata-naming/src/healthcheck/reactor.rs:44` sets
`MAX_CHECK_TASKS = 16384` per node. The comment explicitly targets "16K persistent
instances alongside the 50K ephemeral scale target".

`ActiveCheckScheduler::reconcile_once()` (`active_scheduler.rs:104-160`) submits one
`Schedule` for **every** persistent enabled instance on **every** node (Raft replicates
the naming state), and `schedule_task_loop()` (`reactor.rs:377-385`) checks
`interceptor_chain.should_execute(task.responsible_id())` **after** spawning a sleeping
tokio task. Therefore every node consumes one reactor handle per persistent instance
cluster-wide; beyond 16,384 persistent instances, schedules are dropped with
`"Health check task cap (16384) reached, dropping Schedule(...)"` and those instances
are never actively probed.

Upstream Nacos 3.3.1 has no such cap: `IpPortBasedClient.init()` creates one
`HealthCheckTaskV2` per persistent `ip:port` client on each node, gated inside
`HealthCheckTaskV2.doHealthCheck()` by `distroMapper.responsible(...)`.

**Consequence for 50K**:
- **Phase 1 (no code change, upstream-authentic)**: 50K total = **15,000 persistent
  active-probed** (7,500 TCP + 7,500 HTTP, leaving 1,384 handle headroom for registry
  checks) + **35,000 ephemeral heartbeat instances**. Ephemeral heartbeat checking uses
  two global scan loops (`heartbeat.rs::UnhealthyInstanceChecker` /
  `ExpiredInstanceChecker`), not per-instance reactor tasks, so 35K ephemeral does not
  consume `MAX_CHECK_TASKS`.
- **Phase 2 (full 50K persistent active probes)**: requires a Phase 0 code change —
  push the `HealthCheckInterceptorChain` responsibility gate into
  `ActiveCheckScheduler` before `schedule_check_async`, and raise `MAX_CHECK_TASKS`
  from 16384 to 65536. With responsible-only submission each node holds ~16,667
  active handles (3x fewer idle tasks than upstream's 50K/node), while
  `RaftRequest::PersistentInstanceUpdate` still replicates every health transition to
  all 3 nodes. Reconcile every 2s picks up membership/responsibility changes within 2s.

## 4. Deterministic inventory and instance identity

Manifest is generated once by the external controller (`generate_manifest.py`) as
`instances.jsonl`, one line per instance:

```
service = "svc-{i // 100:04d}"                 # svc-0000 .. svc-0499
instance_index = i % 100                       # 0 .. 99
worker = instance_index % 10                   # scale-worker-{worker+1:02d}
port = 20000 + instance_index // 10            # 20000 .. 20009 on that worker
cluster = "TCP-CLUSTER" if service_idx < 250 else "HTTP-CLUSTER"
ephemeral = (i >= persistent_count)            # phase-dependent
ip = 172.18.0.(11 + worker)
```

- Each service has 100 **distinct** `ip:port` pairs: 10 workers × 10 ports.
- Each `(workerIP, port)` pair is shared by 50 services → 1,000 distinct
  `ip:port` values → Distro responsibility (`ip:port`) distributes ~333 keys
  (~16,650 instances) per node, balanced within ±10%.
- Upstream `IpPortBasedClient` also keys by `ip:port` and iterates all published
  services of that client in one `HealthCheckTaskV2.doHealthCheck()` loop, issuing one
  processor check per service with that service's `ClusterMetadata`. Batata creates one
  task per `(ns, group, service, ip, port, cluster)` (`task.rs`, §44 item 7), so both
  systems issue one probe per instance per tick; the only difference is that batata's
  EMA interval is per-task rather than shared per `ip:port`.

## 5. Topology

```
                  external controller (host / control container)
                  manifest + phase timers + metrics + assertions
                       | podman exec / HTTP control
   +-------------------+-------------------+-------------------+
   | scale-worker-01..10 (Go CLI image)                        |
   |  - nacos-scale-cli register/deregister/beat (v2.3.6 SDK)  |
   |  - probe-echo listener on 20000..20099 (200 / 503)        |
   +-------------------+-------------------+-------------------+
                       | gRPC +1000 (9848/9858/9868) + HTTP 8848
   +-------------------+-------------------+-------------------+
   | batata-node1:8848 | batata-node2:8858 | batata-node3:8868 |
   |  Raft / embedded RocksDB / default auth nacos:nacos       |
   +-----------------------------------------------------------+
```

- Cluster startup derived from `deploy/compose/podman-compose.yml --profile cluster`
  (`--batata.member.list=batata-node1:8848?node_id=1,batata-node2:8858?node_id=2,batata-node3:8868?node_id=3`),
   with Nacos-only plugins enabled (Apollo/Consul/MCP off to reduce noise) and **auth
   defaults untouched**. The compose cluster profile does not seed the initial admin
   user, so run `bash scripts/init-admin.sh nacos nacos http://127.0.0.1:8848` once
   after node1 is live (idempotent; 409 if already created). Admin calls then obtain
   a token from `POST /nacos/v1/auth/users/login` and pass `accessToken`.
- Cluster checker setup (before registration, via `/nacos/v3/admin/ns/cluster` upstream
  wire shape verified in §44):
  - TCP services: `healthChecker={"type":"TCP"}`, `useInstancePort4Check=true`
  - HTTP services: `healthChecker={"type":"HTTP","path":"/health","expectedResponseCode":200}`,
    `useInstancePort4Check=true`
  - `checkTimes=3`, `TcpHealthParams.min=1000`, `HttpHealthParams.min=500`, factor
    0.75 / 0.85, initial nested-random delay (mean ~3250ms).
- Probe echo listener in each worker binds `0.0.0.0:20000..20099`, replies HTTP 200 on
  `/health`, HTTP 503 on `/sick`, and accepts raw TCP connect. Both TCP and HTTP probes
  therefore hit an in-network target that the controller can flip per `(worker, port)`.

## 6. Go CLI image (`batata-scale50k-cli`)

Build context: `tools/scale50k/` (new, outside `scripts/`, never edited during `--full`).
Base: `golang:1.23-bookworm` (matching `sdk-tests/nacos-go-tests/Containerfile`),
`go.mod` requiring `nacos-sdk-go/v2 v2.3.6`, compiled to `/app/nacos-scale-cli`.

SDK client config per worker (mirroring `sdk-tests/nacos-go-tests/helpers_test.go`):
```go
constant.ClientConfig{
    TimeoutMs:           10000,
    NamespaceId:         "public",
    Username:            "nacos",
    Password:            "nacos",
    NotLoadCacheAtStart: true,
    DisableUseSnapShot:  true,
    CacheDir:            "/tmp/scale-cache",
    LogDir:              "/tmp/scale-log",
    LogLevel:            "error",
}
constant.ServerConfig{{IpAddr: "batata-node1", Port: 8848, GrpcPort: 9848,
                       Scheme: "http", ContextPath: "/nacos"}}
```
One `INamingClient` per worker (gRPC connection multiplexing), bounded worker goroutine
pool for registration (`--concurrency`, default 64), retry on transient gRPC errors
with exponential backoff, per-call latency histogram.

Subcommands:
| Command | Purpose |
|---|---|
| `probe-echo --ports 20000-20099 --state healthy` | 100-port TCP+HTTP listener, `/health`→200, `/sick`→503 |
| `register --manifest /data/manifest.jsonl --shard <id> --concurrency 64 --rate <n>` | Persistent instances via `POST /nacos/v2/ns/instance` (`ephemeral=false`, `accessToken` in query); ephemeral instances via Go SDK `BatchRegisterInstance` (100/batch). `nacos-sdk-go v2.3.6` sends `ephemeral=false` over legacy `/v1/ns/instance`, which Nacos 3.x and batata no longer serve; `/v2/ns/instance` is supported by both, keeping A/B parity |
| `deregister --manifest ... --shard <id>` | `DeregisterInstance` (or batched ephemeral deregister) for the same inventory |
| `stop-beats` / `restart-beats` | `INamingClient` has no public `SendHeartBeat`; its internal `BeatReactor` automatically beats ephemeral registrations. Stopping beats = closing/recreating that worker's naming client, driven by the controller for TTL verification |
| `sick --ports 20000-20009` / `heal --ports ...` | Flip echo listener response for fault injection |
| `stats` | JSON: registered/deregistered counts, error counts, latency p50/p95/p99 |

Using `BatchRegisterInstance` for the 35K ephemeral instances reduces those registrations
to ~350 gRPC calls; the 15K persistent instances still require individual
`RegisterInstance` calls (matching upstream `InstanceRequestHandler`).

## 7. External controller (why, and what it does)

Node operations are controlled **outside** the client containers (as agreed):

- **Single source of truth**: controller generates the deterministic manifest, assigns
  shards to workers, tracks expected state (registered / deregistered / sick / healthy).
- **Deterministic phase synchronization**: no worker decides timing on its own; the
  controller issues `podman exec` commands (or HTTP POST to a tiny control port on each
  worker) and waits for all 10 workers to acknowledge a phase barrier before proceeding.
  This prevents thundering herds and makes batata-vs-upstream A/B reproducible.
- **Fault injection**: controller alone flips `sick`/`heal` on a chosen `(worker, port)`
  and measures the resulting health transition on all 3 nodes.
- **Clean teardown / crash recovery**: controller deregisters the exact manifest even if
  a worker process was killed, then stops echo listeners and verifies zero residue.
- **Reusable A/B harness**: same manifest + controller can target upstream Nacos 3.3.1
  by swapping only the server endpoints/credentials, with no proxy layer.

Controller phases:
1. `preflight`: clean ports, 3-node liveness + Raft leader known to every node, auth
   login, workers + echo listeners healthy.
2. `configure-clusters`: set TCP/HTTP `ClusterMetadata` for all 500 services (batched,
   using upstream wire shape and `accessToken`).
3. `ramp`: 1K → 5K → 10K → 50K (Phase 1: 15K persistent + 35K ephemeral), paced at
   200–500 reg/s aggregate initially, raising to ~2K/s only once Raft write latency is
   stable (`client_write_timeout` anomaly must stay 0; `R=5000`, `C=7s`,
   `client_write=14s`).
4. `steady`: hold 5 min; sample CPU/RSS, Raft log growth, registration/query latency,
   probe rate, and verify all 50K instances visible on all 3 nodes.
5. `fault`: flip `/health`→`/sick` (HTTP) and kill TCP accept on selected worker ports;
   assert upstream-aligned flip timings and cross-node health consistency; heal and
   assert recovery.
6. `teardown`: deregister all 50K via controller, verify 0 instances on all nodes, stop
   workers and echo listeners.

## 8. Acceptance criteria / measurements

| Check | Threshold |
|---|---|
| Registration completeness | 50,000 / 50,000 visible on **each** of the 3 nodes; 0 missing, 0 duplicate |
| Persistent health state | All persistent `healthy=true` at steady; selected target flips `healthy=false` on all 3 nodes via `PersistentInstanceUpdate` |
| HTTP fail/recover parity | 503 → unhealthy within 3 consecutive failures (EMA min 500ms; fresh-task band ~6–16s as measured in §44), 200 → healthy after 3 consecutive successes |
| TCP immediate-fail parity | Connection refused → unhealthy on first probe; timeout → 3 consecutive failures; min interval 1000ms |
| Ephemeral TTL parity | Ephemeral instances with active checker remain healthy under heartbeats; stop heartbeats → unhealthy/delete by v3 admin heartbeat TTL |
| Distro balance | Per-node responsible tasks within ±10% of 1/3; **zero** `"Health check task cap reached"` log lines |
| Raft health | 0 anomalies (steady_state_election, apply_wait_timeout, client_write_timeout, leaderless_give_up), telemetry active — same blocker categories as `regression.sh --full` |
| Resource envelope | Record per-node peak RSS/CPU, Raft log + RocksDB disk, p99 register/deregister latency, total probes/s; no OOM or listener exhaustion |
| Cleanup | 0 instances remaining on all nodes; no leftover worker/echo processes or podman port forwards |

Steady-state probe-rate estimate (upstream defaults): HTTP min 500ms, TCP min 1000ms.
For 7,500 HTTP + 7,500 TCP persistent (Phase 1) ≈ **22,500 probes/s** cluster-wide;
for 25K + 25K (Phase 2) ≈ **75,000 probes/s**. All probes are loopback/podman-network
connections to the worker echo listeners, so CPU and ephemeral port availability on the
host are the binding constraints — not the registry write path.

## 9. Phased execution order

- **Phase 0 (only if Phase 2 / 50K persistent is chosen)**: move the
  `HealthCheckInterceptorChain` responsibility gate ahead of task spawn in
  `ActiveCheckScheduler`, raise `MAX_CHECK_TASKS` to 65536, add unit tests + mutant
  check, re-verify small-scale upstream parity, commit.
- **Phase 1 (harness + smoke)**: create `tools/scale50k/` (Go CLI `Containerfile`,
  `main.go`, `go.mod`, `generate_manifest.py`, `controller.py`), build image, smoke
  100 instances on the 3-node cluster.
- **Phase 2 (50K static Phase-1 split)**: 15K persistent (TCP+HTTP) + 35K ephemeral;
  ramp, steady measurement, fault injection, teardown.
- **Phase 3 (optional 50K persistent full stress + upstream A/B)**: after Phase 0,
  run all 50K with active probes, then repeat the identical manifest against
  `docker.io/nacos/nacos-server:v3.3.1` 3-node + MySQL and compare health transition
  semantics and latency distributions (no proxy).

## 10. Confirmed decisions and podman implementation notes

1. Split: **Phase-1 (15K persistent + 35K ephemeral)**; Phase-2 (50K persistent,
   needs Phase 0 cap fix) remains optional follow-up.
2. Worker container count: **10** (`scale-worker-01..10`), 100 probe ports each.
3. Harness location: `tools/scale50k/` in the repository (not `/tmp`).
4. macOS podman runs in a VM: a host `/tmp/...` bind mount is **not** the VM's
   `/tmp`, so workers mount the shared named volume `scale50k-data:/data` and
   `controller.py` copies the active manifest into it via `podman cp`.
5. On the local podman bridge the first gRPC `ServerCheckRequest` takes ~4s;
   the Go SDK's default 3s initial gRPC timeout aborts startup, so workers set
   `nacos.remote.client.grpc.timeout=15000` (SDK-native env var, no batata change).
6. Ephemeral instances are tied to the owning gRPC connection (upstream Nacos
   removes them on disconnect). A one-shot CLI therefore cannot represent a
   steady-state mixed deployment: each worker runs a long-lived
   `nacos-scale-cli agent` holding one `INamingClient`, and the external
   controller drives `/register` and `/deregister` over a host-published control
   port (`127.0.0.1:19998..20007 -> 19998`).
7. `BatchInstanceRequest` must replace only the calling connection's prior
   publication for the service (see `docs/compat/review-report.md` §44.2), not
   clear the whole service; otherwise concurrent workers and Distro replicas
   erase each other.
8. `controller.py` polls Distro convergence after ramp and after teardown
   because syncs are delayed by `sync_delay` plus the verify cycle.
9. For strict upstream A/B parity the shared harness uses only APIs served by
   both targets: `POST/DELETE /nacos/v3/admin/ns/instance` for persistent
   registration (upstream 3.3.1 returns 404 for `/v2/ns/instance`), and
   `PUT /nacos/v3/admin/ns/cluster` with the required `checkPort` field.
   Upstream 3.3.1 requires the owning service to exist before cluster metadata
   can be updated, so `all` runs `ramp` before `configure-clusters` on both
   targets; default TCP checks govern the persistent instances until the TCP/HTTP
   checkers are applied.

## 11. Phase-1 full run result (2026-12-24, `17b0b003-fix3`)

`python3 tools/scale50k/controller.py --rate 2000 all` (log:
`/tmp/scale50k/full50k-fix3.log`):

- `configure-clusters`: 150 persistent services (75 TCP + 75 HTTP), 200 OK.
- `ramp`: 15,000 persistent + 35,000 ephemeral (3,500 batches), 0 errors,
  max p99 latency 21 ms; all 3 nodes converged to **50,000 / 50,000 healthy**.
- `verify`: 50,000 total / 50,000 healthy / 0 unhealthy on `8848`, `8858`, `8868`.
- `fault` (worker 1, TCP+HTTP ports `20000-20004`, 750 persistent instances):
  unhealthy propagation `5.2s / 5.6s / 6.1s`, recovery `0.5s / 0.9s / 1.3s`
  on all 3 nodes.
- `teardown`: 15,000 persistent + 35,000 ephemeral deregistered, 0 errors,
  0 instances remaining on all 3 nodes.

## 12. Upstream A/B parity (2026-12-24, identical manifest/controller)

Baseline: `docker.io/nacos/nacos-server:v3.3.1`, 3-node cluster on `10.90.0.3/4/5`
(`8848/8858/8868`, gRPC `9848/9858/9868`, ports offset via `JAVA_OPT_EXT`
Spring args), external MySQL 8.4 database `nacos331_scale` initialized from
upstream `conf/mysql-schema.sql`, default auth (`nacos/nacos` admin created via
`/nacos/v3/auth/user/admin`), no proxy. Harness:
`tools/scale50k/podman-compose.upstream.yml` + `controller.py --rate 2000 all`.

| Phase | Upstream Nacos 3.3.1 | batata `17b0b003-fix3` |
|---|---|---|
| `ramp` | 15,000 persistent + 35,000 ephemeral, 0 errors, max p99 564 ms | same, 0 errors, max p99 17 ms |
| `ramp converged` | 50,000/50,000 healthy on all 3 nodes | 50,000/50,000 healthy on all 3 nodes |
| `configure-clusters` | 150 services (75 TCP + 75 HTTP), 200 OK | same |
| `verify` | 50,000 total on all 3; 1 transient unhealthy on `8858`/`8868` | 50,000/50,000 healthy on all 3 |
| `fault` unhealthy propagation | `8.5 / 9.8 / 12.1 s` | `4.4 / 5.3 / 6.1 s` |
| `fault` recovery | `1.3 / 2.6 / 3.9 s` | `0.8 / 1.7 / 2.5 s` |
| `teardown` | 0 errors, 0 residue | 0 errors, 0 residue |

Logs: `/tmp/scale50k/full50k-upstream331.log`,
`/tmp/scale50k/full50k-batata-parity.log`. Both targets converge to the same
50K steady state with identical registration, health-transition and cleanup
semantics; batata's active-probe transitions are faster, and upstream showed
one transient unhealthy instance under the 50K checker load. That run used the
Go SDK family (`--client go`).

## 13. Java SDK 3.3.1 peer-client A/B (2026-12-24, same session)

`tools/scale50k/java-agent/` is a **peer primary client**, not a supplement to
the Go harness. It uses `nacos-client:3.3.1` behind a long-lived
`JavaAgent` with the same control HTTP API as the Go agent; the compose override
`podman-compose.java.yml` swaps only the worker image. `controller.py --client
java` selects the family. Java SDK negotiates `supportPersistentInstanceByGrpc`
(advertised by both batata `batata-core/src/handler/rpc.rs` and upstream
`ServerAbilities.java`), so persistent registration uses gRPC `InstanceRequest`
with no `/v3/admin/ns/instance` workaround.

`python3 tools/scale50k/controller.py --client java --rate 2000 all`:

| Phase | Upstream Nacos 3.3.1 | batata `17b0b003-fix3` |
|---|---|---|
| `ramp` | 15,000 persistent + 35,000 ephemeral, 0 errors, max p99 176 ms | same, 0 errors, max p99 43 ms |
| `ramp converged` / `verify` | 50,000/50,000 healthy on all 3 nodes | 50,000/50,000 healthy on all 3 nodes |
| `configure-clusters` | 150 services (75 TCP + 75 HTTP), 200 OK | same |
| `fault` unhealthy propagation | `8.8 / 9.6 / 10.4 s` | `3.6 / 5.0 / 5.4 s` |
| `fault` recovery | `0.8 / 1.6 / 2.4 s` | `0.5 / 0.9 / 1.4 s` |
| `teardown` | 0 errors, 0 residue | 0 errors, 0 residue |

Logs: `/tmp/scale50k/full50k-java-upstream331.log`,
`/tmp/scale50k/full50k-java-batata-final.log`. Compare latency/RPS only within
the same client family; Java and Go differ in thread model, local cache and
heartbeat scheduling.

## 14. N3 dynamic churn A/B (2026-12-24, Java SDK 3.3.1, same event stream)

`controller.py churn` drives a deterministic (fixed seed) 1%→5%→10%/min event
stream through the long-lived Java worker agents, followed by an exact
`(service, ip, port)` comparison across all 3 nodes at every tier and after
one worker disconnect/reconnect per tier. `generate_churn_events` emits
persistent single `dereg`/`reg` and ephemeral client-scoped `batch-replace`
(`batchRegisterInstance` with that worker's target subset), which is safe on
both targets (see `docs/compat/review-report.md` §44.4 for the upstream
batch-deregister difference found in the first round).

| Tier | Events / batches | Upstream Nacos 3.3.1 | batata `19bec67a` |
|---|---|---|---|
| 1% | 502 / 342 | conv 3.5 s, reconv 3.4 s, max p99 13 ms, 0 err | conv 3.3 s, reconv 3.3 s, max p99 20 ms, 0 err |
| 5% | 2,457 / 1,753 | conv 3.5 s, reconv 3.4 s, max p99 9 ms, 0 err | conv 3.3 s, reconv 3.3 s, max p99 62 ms, 0 err |
| 10% | 4,687 / 3,325 | conv 3.4 s, reconv 3.5 s, max p99 6 ms, 0 err | conv 3.3 s, reconv 3.3 s, max p99 96 ms, 0 err |
| Exact convergence | every tier + reconnect | `missing=0 / extra=0` × 3 nodes | `missing=0 / extra=0` × 3 nodes |
| `teardown` | 50,000 deregistered | 0 errors, 0 residue | 0 errors, 0 residue |

Both sides executed identical operation counts (persistent_ok 160 / 704 / 1,362;
ephemeral_ok 3,314 / 16,901 / 31,953). Convergence is comparable (~3.3 s vs
3.4–3.5 s); batata's max SDK p99 under high-rate batch replacement is higher
(62/96 ms vs 9/6 ms) and is recorded as advisory latency debt, not an
accuracy/convergence defect. Logs:
`/tmp/scale50k/full50k-java-n3-upstream331-v2.log`,
`/tmp/scale50k/full50k-java-n3-batata-v2.log`.

## 15. N3 dynamic churn A/B (2026-12-24, Go SDK v2.3.6, same event stream)

`--client go` runs the identical deterministic event stream from §14 through
the Go agent's `/churn` endpoint (persistent `/v3/admin/ns/instance` shared
API + ephemeral gRPC `BatchInstanceRequest`), confirming the Go client family
is covered as well as Java.

| Tier | Events / batches | Upstream Nacos 3.3.1 | batata `23a6ffd6` |
|---|---|---|---|
| 1% | 502 / 342 | conv 3.6 s, reconv 3.5 s, max p99 27 ms, 0 err | conv 3.3 s, reconv 3.3 s, max p99 17 ms, 0 err |
| 5% | 2,457 / 1,753 | conv 3.5 s, reconv 3.5 s, max p99 7 ms, 0 err | conv 3.3 s, reconv 3.2 s, max p99 41 ms, 0 err |
| 10% | 4,687 / 3,325 | conv 3.5 s, reconv 3.5 s, max p99 7 ms, 0 err | conv 3.3 s, reconv 3.2 s, max p99 59 ms, 0 err |
| Exact convergence | every tier + reconnect | `missing=0 / extra=0` × 3 nodes | `missing=0 / extra=0` × 3 nodes |
| `teardown` | 50,000 deregistered | 0 errors, 0 residue | 0 errors, 0 residue |

Identical operation counts on both sides (persistent_ok 160 / 704 / 1,362;
ephemeral_ok 3,314 / 16,901 / 31,953). batata converges ~0.2–0.3 s faster;
upstream shows lower SDK p99 at high churn (7 ms vs 41/59 ms), the same
advisory latency-debt pattern seen in §14. Logs:
`/tmp/scale50k/full50k-go-n3-upstream331.log`,
`/tmp/scale50k/full50k-go-n3-batata.log`.

## 16. Config S1 A/B (2026-12-25, Java 3.3.1 + Go v2.3.6)

`controller.py --manifest /tmp/scale50k/data/config-manifest.jsonl config-all`
adds Config phases C1 bulk (1,000 configs: 1 KB / 10 KB / 64 KB across 10
namespaces × 10 groups), C2 subscriptions (100 listeners), C3 hot-key fanout
(5 versions to 9 listening workers), C4 CAS (5 concurrent rounds, stale
rejection), C8 node restart durability + listener re-establishment, and
teardown. Two real batata defects were uncovered and fixed (see
`docs/compat/review-report.md` §§44.5–44.6): actix `FormConfig` 32 KiB cap and
cluster-sync subscriber tenant normalization.

| Phase | Upstream Java | batata Java | Upstream Go | batata Go |
|---|---|---|---|---|
| C1 bulk + 3-node verify | 1000/0 err, p99 2333 ms, 1000×3 equal | 1000/0 err, p99 315 ms, 1000×3 equal | 1000/0 err, p99 333 ms, 1000×3 equal | 1000/0 err, p99 42 ms, 1000×3 equal |
| C2 listeners | 100, 0 err, 100 events | 100, 0 err, 100 events | 100, 0 err, 100 events | 100, 0 err |
| C3 fanout (5×9) | push p50 48 / p99 125 ms, 0 missing | push p50 25 / p99 35 ms, 0 missing | push p50 40 / p99 95 ms, 0 missing | push p50 16 / p99 55 ms, 0 missing |
| C4 CAS ×5 | 1 winner / 0 stale per round | 1 winner / 0 stale per round | 1 winner / 0 stale per round | 1 winner / 0 stale per round |
| C8 restart | 1000×3 durable, 9/9 listeners | 1000×3 durable, 9/9 listeners | 1000×3 durable, 9/9 listeners | 1000×3 durable, 9/9 listeners |
| teardown | 1000 deleted, 0 residue | 1000 deleted, 0 residue | 1000 deleted, 0 residue | 1000 deleted, 0 residue |

Harness notes: Go SDK v2.3.6 registers `ConfigBatchListenRequest` from a 5 s
executor timer and persists config cache to disk, so C3/C8 allow two timer
ticks (11 s) for baseline registration and use a unique C8 payload per run
(a repeated fixed payload is correctly a no-op against the SDK's cached md5).
Latency is advisory; correctness (0 publish error, 0 lost/stale push, CAS
linearizability, post-restart durability, 0 residue) passes on both targets
for both client families. Logs:
`/tmp/scale50k/config-s1-java-upstream331-v5.log`,
`/tmp/scale50k/config-s1-java-batata-v4.log`,
`/tmp/scale50k/config-s1-go-upstream331-v4.log`,
`/tmp/scale50k/config-s1-go-batata-v7.log`.

## 17. S2 medium baseline A/B (2026-12-25, Java 3.3.1 + Go v2.3.6)

Same-session A/B at tier S2 (`docs/perf/config-service-scale-plan.md` §2):
20,000 configs (10 namespaces × 10 groups, 1 KB / 10 KB / 64 KB mix) +
2,000 config subscribers + 200 services / 20,000 instances (6,000 persistent
active-probed over 30 TCP + 30 HTTP clusters, 14,000 ephemeral heartbeat-governed)
+ 1%/min churn + reconnect. Fresh DB + fresh node volumes per combination;
`--listen-keys 200 --verify-concurrency 64 --churn-levels 1`.

Harness extensions (`tools/scale50k/`): parameterized service/config tiers in
`generate_manifest.py` (public namespace sharded across workers so SDK listeners
always have keys), `--listen-keys`, `--verify-concurrency`, `--churn-levels`,
`s2-service` phase, manifest-sync caching, and tolerant 404 handling for
not-yet-synced services in `verify_once`/`node_instance_set`/`cmd_fault`.

### Config S2 (C1/C2/C3/C4/C8 + teardown)

| Phase | Upstream Java | batata Java | Upstream Go | batata Go |
|---|---|---|---|---|
| C1 20K publish + 3-node verify | 20K/0 err, max p99 1264 ms, 20000×3 equal | 20K/0 err, max p99 177 ms, 20000×3 equal | 20K/0 err, max p99 1909 ms, 20000×3 equal | 20K/0 err, max p99 46 ms, 20000×3 equal |
| C2 listeners | 2000, 0 err, 2000 events | 2000, 0 err, 2000 events | 2000, 0 err, 2000 events | 2000, 0 err, 2000 events |
| C3 fanout (5×9) | p50 92 / p99 115 ms, 0 missing | p50 28 / p99 80 ms, 0 missing | p50 67 / p99 87 ms, 0 missing | p50 14 / p99 58 ms, 0 missing |
| C4 CAS ×5 | 1 winner / 0 stale per round | same | same | same |
| C8 restart | 20000×3 durable, 9/9 listeners | same | same | same |
| teardown | 20K deleted, 0 residue | same | same | same |

Wall time: upstream Java 4m46s, batata Java 2m16s, upstream Go 6m05s,
batata Go 3m21s. Latency is advisory; correctness parity is exact.

### Service S2 (N1 + N3@1% + fault)

| Phase | Upstream Java | batata Java | Upstream Go | batata Go |
|---|---|---|---|---|
| ramp 20K | 6000 persistent + 14000 ephemeral, 0 err, max p99 65 ms | same, max p99 37 ms | same, max p99 558 ms | same, max p99 21 ms |
| 3-node convergence | 20000/20000 healthy on all 3 | same | same | same |
| 60 cluster checkers | 200 OK | 200 OK | 200 OK | 200 OK |
| fault unhealthy (300 persistent) | 2.4 / 2.7 / 3.0 s | 4.6 / 4.7 / 4.9 s | 3.2 / 4.5 / 4.8 s | 4.6 / 4.8 / 4.9 s |
| fault recovery | 0.3 / 0.6 / 0.9 s | 0.2 / 0.3 / 0.5 s | 0.3 / 0.6 / 0.9 s | 0.2 / 0.3 / 0.5 s |
| churn 1% (199 events) + reconnect | 0 err, exact convergence 2.7 / 2.6 s, 0 missing/extra | 0 err, 2.6 / 2.5 s, 0 missing/extra | 0 err, 2.6 / 2.6 s, 0 missing/extra | 0 err, 2.5 / 2.5 s, 0 missing/extra |
| teardown | 20K dereg, 0 residue | same | same | same |

Logs: `/tmp/scale50k/s2-{java,go}-{upstream331,batata}-{config,service}*.log`.
No behavioral divergence found at S2; batata latency remains lower in config
write/fanout and naming write paths, while upstream Java active-probe failure
propagation was faster at this tier (2.4–3.0 s vs 4.6–4.9 s, advisory).

## 18. Post-hardening A/B revalidation (2026-12-25, HEAD `bcfb4cf7`)

Same-session re-run of §17 (S2 fault propagation + 1% churn) and §§14–15
(50K N3 1%→5%→10% churn) after the async/runtime hardening commit
(`bcfb4cf7`: registration-triggered active-check wake-up, bounded
`run_blocking` offload for bcrypt/RocksDB full scans, interval `Skip`,
cross-await lock removal, Raft gRPC hardening). Fresh 3-node volumes and
`nacos/nacos` admin bootstrap per target; identical deterministic manifests
and worker containers for both client families. **0 errors, exact 3-node
convergence and 0 residue on every combination.**

### Service S2 fault propagation + 1% churn

| Phase | Upstream Java | batata Java | Upstream Go | batata Go |
|---|---|---|---|---|
| ramp max SDK p99 | 766 ms | 53 ms | 399 ms | 12 ms |
| fault unhealthy (300 persistent) | 3.2 / 3.7 / 4.1 s | **3.5 / 4.6 / 4.8 s** (was 4.6/4.7/4.9) | 7.6 / 7.9 / 8.2 s | 4.6 / 4.7 / 4.9 s |
| fault recovery | 0.2 / 0.3 / 0.5 s | 0.2 / 0.3 / 0.5 s | 0.2 / 0.3 / 0.5 s | 0.2 / 0.3 / 0.5 s |
| churn 1% max p99 | 9 ms | 11 ms | 9 ms | 5 ms |
| convergence / reconnect | 2.6 / 2.6 s | 2.5 / 2.5 s | 2.6 / 2.6 s | 2.5 / 2.5 s |

Active-probe failure propagation on batata Java improved on the fastest node
(4.6 → 3.5 s; three-node spread 3.5–4.8 s vs upstream's 3.2–4.1 s in this
session). As upstream's own nested-random check interval makes this metric
vary by several seconds across sessions (upstream Java was 2.4–3.0 s in §17
and 3.2–4.1 s here; upstream Go 3.2–4.8 s vs 7.6–8.2 s here), propagation
time remains advisory with exact behavioral parity.

### 50K N3 dynamic churn (max SDK p99 across workers, ms)

| Tier | Upstream Java | batata Java (was §14) | Upstream Go | batata Go (was §15) |
|---|---|---|---|---|
| 1% (502 events) | 11 | **19** (20) | 15 | **5** (17) |
| 5% (2,457 events) | 9 | **28** (62) | 8 | **18** (41) |
| 10% (4,687 events) | 6 | **33** (96) | 6 | **22** (59) |
| convergence / reconnect | 3.6 / 3.4–3.5 s | 3.3 / 3.2–3.3 s | 3.4 / 3.4 s | 3.2–3.3 / 3.3 s |
| exact set + teardown | `missing=0 / extra=0`, 0 residue | same | same | same |

The advisory high-churn SDK p99 debt shrank by ~2.7× on Java (96 → 33 ms)
and Go (59 → 22 ms), while batata still converges ~0.2–0.3 s faster than
upstream and keeps 0 errors / exact set equality at all 50K tiers. Logs:
`/tmp/scale50k/retest-{s2,n3}-{java,go}-{batata,upstream}*.log`.

## 19. Event-driven active-check wake-up revalidation (HEAD `b5aedf05` + delta)

Replaced the 100 ms coalesced full-scan wake-up with a bounded (4096)
incremental `ActiveCheckEvent` channel driven by `NamingApplyHookImpl`:
register/enabled-change/address-change emit O(1) `Register`/`Deregister`
deltas, `on_deregister` cancels immediately, snapshot install and channel
overflow coalesce into one full reconcile, and health-only `on_update` emits
no event (avoiding 300 full scans per fault). The 2 s full reconciliation
remains as a consistency safety net. No upstream-compat parameters changed.

### Service S2 fault propagation + 1% churn (fresh 3-node volumes)

| Phase | batata Java (was §18) | batata Go (was §18) |
|---|---|---|
| ramp max SDK p99 | 53 ms (53 ms) | 12 ms (12 ms) |
| fault unhealthy (300 persistent) | **3.2 / 3.4 / 3.6 s** (3.5 / 4.6 / 4.8 s) | **3.1 / 3.3 / 3.5 s** (4.6 / 4.7 / 4.9 s) |
| fault recovery | 0.2 / 0.3 / 0.5 s | 0.2 / 0.3 / 0.5 s |
| churn 1% max p99 / convergence | 12 ms / 2.5 s (11 ms / 2.5 s) | 5 ms / 2.5 s (5 ms / 2.5 s) |

Node-to-node spread shrank from 1.3 s to 0.4 s. The new `Slow Raft health
update commit` diagnostic (warn if `raft.write(PersistentInstanceUpdate)`
exceeds 1 s) recorded **0 occurrences** on all three nodes during the 300-instance
fault, confirming Raft health commit is not the tail-latency source; the
remaining ~3.2–3.6 s is the upstream-compatible adaptive probe phase plus
1 s controller polling granularity.

### 50K N3 dynamic churn (fresh volumes, 0 errors, exact convergence)

| Tier | batata Java (was §18) | batata Go (was §18) |
|---|---|---|
| 1% / 502 | **12 ms** (19 ms) | **7 ms** (5 ms) |
| 5% / 2,457 | **21 ms** (28 ms) | **7 ms** (18 ms) |
| 10% / 4,687 | **17 ms** (33 ms) | **12 ms** (22 ms) |
| convergence / reconnect | 3.2 / 3.2–3.3 s | 3.3 / 3.3 s |

Reusing volumes across S2 and N3 caused a stale service-polarity conflict
(`persistent_err=7040`, `ErrCode:21004`) on the first attempt, matching the
§18 upstream observation; `podman compose ... down -v` before S2/N3 avoids it.
Logs: `/tmp/scale50k/delta-{s2,n3}-{java,go}-*.log`.

## 20. Phase 0 capacity fix + S3 / extended / N2 full A/B matrix

Three compatibility-preserving changes were made before this measurement round:

1. **Phase 0 naming capacity (`crates/batata-naming/src/healthcheck/reactor.rs`).**
   `MAX_CHECK_TASKS` was raised 16,384 → 65,536 for production (test cap stays 8).
   The `HealthCheckReactor` responsibility gate now runs *before* spawning a
   long-lived task: non-responsible `ip:port` keys are stored as lightweight
   `pending` entries, and a 2 s `ReconcilePending` ticker promotes them after a
   Raft/Distro membership change. `Cancel` / `Shutdown` clear `pending` too.
   Previously the cap silently dropped ~33K of 50K persistent active probes.
   Two new unit tests and mutant checks pin the gate and promotion filter.
2. **Beta/gray absent GET parity (`crates/batata-config/src/api/v3/admin/config.rs`).**
   `GET /v3/admin/cs/config/beta` and `GET /v3/admin/cs/config/gray/info` now
   return HTTP 404 `RESOURCE_NOT_FOUND` when absent, matching Nacos 3.3.1
   (previously `200 + data:null`). Covered by two unit tests + mutant check.
3. **Target-aware scale harness** (`tools/scale50k/`): `--target {batata,upstream}`
   so upstream receives form-only POSTs (Tomcat `getParameter` concatenates
   query+form values), while batata echoes `namespaceId`/`groupName`/`dataId`
   into the query for its query-only `ConfigHttpResourceParser`; run-scoped
   `scale-*` config IDs; upstream MySQL cleanup of only scale-created rows
   (poisoned comma-joined `namespaceId`s otherwise kill `dump all executor`);
   Go retry accounting fix; Java `/service-subscribe` endpoint; `/mode` worker
   probe endpoint; `_numeric_peak` for podman stats.

Full report: `reports/perf/20261226-003303/ab-summary.md`. All four
`{Java SDK 3.3.1, Go SDK v2.3.6} × {upstream 3.3.1, batata}` combinations
passed every S3, C5–C9, N4–N7, and N2 phase.

### S3 tier (100K configs / 10K listeners / 1000 services / 100K instances / 5% churn)

| Tier | Upstream Java | batata Java | Upstream Go | batata Go |
|---|---|---|---|---|
| steady probes/s | 26,259.2 | 17,296.0 | 26,746.9 | 17,303.5 |
| query p99 ms | 5.74 | **2.24** | 4.49 | **2.28** |
| peak CPU (3 nodes) | 89–94% | 18.5–23.4% | 143–189% | 11.2–21.0% |
| peak RSS (3 nodes) | 1.81–1.88 GB | 235–340 MB | 1.90–2.02 GB | 236–254 MB |
| config publish p99 ms | 1,553 | **156** | 1,448 | **81** |
| config push p50/p99 ms | 79 / 123 | **26 / 85** | 40 / 74 | **11 / 52** |
| 5% churn max SDK p99 ms | 12 | 28 | 10 | 16 |
| 5% churn convergence s | 5.2 | 4.7 | 5.3 | 4.8 |

100K config publish/verify, 10K listeners, CAS 0 stale winners, node-restart
durability 100K/100K, listener re-establishment on all surviving workers, and
100K config deletion with 0 residue passed on both targets. Steady sampling
recorded 0 cap-hit / slow-commit / OOM warnings on all nodes. Lower batata
probe rate in the mixed S3 tier is an intentional consequence of the
upstream-pinned adaptive probe interval (§44), while CPU, RSS, query p99 and
config publish/push latency are materially better.

### Extended scenario matrix (C5–C9, N4, N7, N5, N6)

32/32 phase executions passed (4 combos × 8 phases):
- **C5 beta/gray/tags**: `beta_isolated=true`, `tag_index=1`, `rollback=stable-v1`,
  absent beta GET → 404 on both targets.
- **C6 history/pagination**: 12 versions, `totalCount=12`, `pagesAvailable=3`,
  identical 15 history wire keys; upstream `/v3/admin/cs/config/list` rejects
  `*` in `dataId` (400), so the harness uses blank `dataId` on upstream and
  fuzzy `scale-history*` on batata.
- **C7 tenant isolation**: namespace/user/role/permission creation, cross-tenant
  GET → 403, tenant `namespace:DEFAULT_GROUP:config/*` rw → 200.
- **C9 import/export/delete**: 50-key batch, 3-node identical export, 0 residue,
  unrelated key unchanged.
- **N4 subscriptions** (314–389 events, 0 err), **N7** large list/checker refresh,
  **N6** stop/rejoin node2 (20K exact convergence before/during/after),
  **N5** `tcp_down`, `http_503`, `http_500`, `http_slow`, `ephemeral_disconnect`
  (all 240 probe targets recover; 1,400 ephemeral instances removed on all nodes).
  Upstream TCP recovery was 8.4–10.8 s vs batata 0.0–4.5 s in this session;
  propagation timing remains advisory under the upstream-pinned probe parameters.

### N2 — 50K all-persistent active probes (Phase 0 capacity proof)

Manifest: 50,000 persistent TCP/HTTP instances + 100 ephemeral; 4,000 persistent
fault targets. Phases: `ramp`, `steady`, `fault`, `teardown` — all PASS on all
four combos.

| Tier | Upstream Java | batata Java | Upstream Go | batata Go |
|---|---|---|---|---|
| steady probes/s | 38,658.7 | **57,444.0** | 39,913.5 | **57,453.4** |
| query p99 ms | 13.70 | **2.37** | 13.46 | **2.42** |
| peak CPU (3 nodes) | 134–175% | 29–40% | 150–219% | 23–39% |
| peak RSS (3 nodes) | 1.84–1.89 GB | 276–288 MB | 1.85–2.04 GB | 274–299 MB |
| cap-hit / slow-commit / OOM warnings | 0 | 0 | 0 | 0 |

With the responsibility gate before spawn, each node holds only its ~1/3
`ip:port` owner set as long-lived tasks, so the 65,536 cap is never approached;
non-owner schedules stay as lightweight pending entries and promote on
membership change.
