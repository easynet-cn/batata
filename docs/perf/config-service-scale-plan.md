# Core Config & Service large-scale realistic test plan (batata vs Nacos 3.3.1)

Status: **dual-client harness implemented** (`tools/scale50k/` with `--client java|go`),
builds on the completed 50K static service harness
(`docs/perf/50k-static-scale-plan.md` §10–12). Java SDK 3.3.1 and Go SDK v2.3.6
are peer client families: each is compared against upstream Nacos 3.3.1 within
its own family; cross-family latency/RPS numbers are never compared directly.

## 1. Principles and fixed constraints

1. **Upstream is the behavioral anchor.** Nacos 3.3.1 GA (`a82b95acd`) defines
   expected semantics; batata is never changed to accommodate test convenience.
2. **Real SDK clients, external controller.** All registrations, publications,
   subscriptions and teardowns are issued by long-lived SDK worker containers
   driven by a host-side controller. No in-process mock clients, no proxy in the
   scale path (a recording proxy is optional for advisory wire diff only).
3. **A/B parity by construction.** One deterministic manifest, one controller,
   one 3-node topology, one MySQL schema, default auth (`nacos/nacos`), identical
   rate limits and timeouts. Batch A and B in the same session — absolute
   cross-day RPS is not comparable (≈7.8% noise). Two peer client images share
   the exact same probe-echo/ctl binary and control API:
   `--client java` (`nacos-client:3.3.1` long-lived agent) and
   `--client go` (`nacos-sdk-go/v2 v2.3.6` long-lived agent).
4. **Shared API intersection only.**
   - Naming ephemeral: SDK gRPC `InstanceRequest` / `BatchInstanceRequest`.
   - Naming persistent: Java SDK 3.3.1 uses gRPC `InstanceRequest` directly via
     the `supportPersistentInstanceByGrpc` ability (advertised by both batata and
     Nacos 3.3.1). Go SDK v2.3.6 lacks that negotiation and hardcodes
     `/v1/ns/instance`, so the Go family uses `POST/DELETE
     /nacos/v3/admin/ns/instance` with `ephemeral=false` on both targets
     (`/v2/ns/instance` is batata-only).
   - Config: SDK gRPC long-poll + v2/v3 OpenAPI publish/query/history.
5. **Clean-slate phases with explicit barriers.** Every phase has a convergence
   assertion and a zero-residue teardown; never carry state between phases or
   between A/B runs (fresh DB + fresh node volumes).

## 2. Topology and resource envelope

| Layer | Configuration |
|---|---|
| Servers | 3 nodes on `10.90.0.3/4/5` (`8848/8858/8868`, gRPC `9848/9858/9868`, raft `7848/7858/7868`), no proxy |
| Storage | MySQL 8.4 `nacos331_scale` initialized from upstream `conf/mysql-schema.sql`; optional PostgreSQL / embedded-RocksDB comparison axis |
| Workers | 10–20 containers on `10.90.0.11..30`, one long-lived agent holding SDK connections, control ports published to host |
| Auth | default `nacos/nacos`, initialized via `POST /nacos/v3/auth/user/admin` when no global admin exists |
| Host VM | podman macOS VM ≈16 GB RAM / 9 vCPU; JVM heap 1–2 g per node, 3–5 g headroom for workers |

Scale tiers (select per run, always S1 smoke first):

| Tier | Configs | Config subscribers | Services | Instances | Churn |
|---|---|---|---|---|---|
| S1 smoke | 1,000 | 100 | 10 | 1,000 | 0 |
| S2 medium | 20,000 | 2,000 | 200 | 20,000 | 1%/min |
| S3 target | 100,000 | 10,000 | 1,000 | 100,000 | 5%/min |
| S4 stress | 500,000 | 50,000 | 2,000 | 200,000 | 10%/min |

## 3. Config scenario matrix

Real-world access shape is **write-poor, read/watch-heavy**: many long-lived
listeners, comparatively infrequent publishes, occasional batch imports and
pagination queries.

| ID | Scenario | Workload & assertions |
|---|---|---|
| C1 | Static bulk creation (**done at S1 + S2**) | 50 namespaces × 10 groups × dataIds up to tier count; payload 1 KB / 10 KB / 100 KB mix; metadata, tags, encrypt flag. Assert 3-node MD5 equality, DB row count, no publish error. S1: 1,000 configs, 0 error; S2: 20,000 configs (10 namespaces × 10 groups, 1/10/64 KB), 20,000×3 equal, 0 error on all 4 combinations (`docs/perf/50k-static-scale-plan.md` §§16–17). |
| C2 | Subscription scale (**done at S1: 100, S2: 2,000 listeners**) | 10K–50K gRPC long-poll subscriptions (multiple dataIds per client) + HTTP listener subset. Assert stable connections, no premature 30s long-poll timeout/MD5 mismatch, no thread/fd exhaustion. S2: 2,000 gRPC listeners (200/worker), 0 error; S3/S4 tiers remain open. |
| C3 | Hot-key publish fanout (**done at S1 + S2, 9 listeners**) | Repeated publish on keys watched by thousands of clients. Measure push latency P50/P95/P99, delivery completeness, monotonic config version and MD5, no out-of-order notification. S2: 5 versions × 9 listeners, 0 missing on all 4 combinations. |
| C4 | CAS concurrency (**done at S1 + S2, 10 racers × 5 rounds**) | N clients race on the same dataId with `casMd5`; inject stale CAS. Assert exactly one winner per round, complete history chain, identical final content on all nodes. S2: 5 rounds, 1 winner / 0 stale winners per round on all 4 combinations. |
| C5 | Beta / gray / tags | Publish beta with expression/IP tags, stop beta, tag-index query, gray rollback. Assert only targeted clients receive beta and rollback restores stable MD5. |
| C6 | History & pagination | History list/page over thousands of versions; config list with fuzzy dataId/group/tag filters and large pages. Assert `totalCount`/`pagesAvailable` parity and DTO wire fields (known A/B diffs such as `beta` vs `isBeta` logged, not treated as scale blocker). |
| C7 | Multi-tenant isolation | Namespace/group permission boundaries, token rotation, cross-tenant read/write denial. Assert zero leakage. |
| C8 | Persistence & recovery (**done at S1 + S2**) | Graceful/kill restart of one node, Raft leader transfer, DB reconnect. Assert 100% config durability, listener re-establishment, no duplicate/lost history entry. S1: `podman restart` of node 2, 1000/1000 configs durable; S2: 20,000/20,000 durable on all 3 nodes and 9/9 listeners re-established on all 4 combinations. |
| C9 | Import / export & delete | Batch publish/delete at tier scale, empty-service/config cleanup. Assert zero residue and unchanged unrelated keys. |

Config KPIs: publish error rate = 0, lost/stale watch notification = 0, CAS
linearizability = 100%, post-restart durability = 100%; latency budgets
calibrated from the first same-session A/B baseline (publish / watch / query
P99 separately, no hardcoded cross-day threshold).

## 4. Service (naming) scenario matrix

| ID | Scenario | Workload & assertions |
|---|---|---|
| N1 | Static mixed scale (done at 50K) | 15K persistent active-probed (TCP + HTTP) + 35K ephemeral heartbeat-governed, 500 services, 10 workers. Assert 50K/50K healthy on all 3 nodes, cross-node fault propagation and recovery, zero teardown residue. |
| N2 | All-persistent active-probe stress | 50K–100K `ephemeral=false` instances (prerequisite: Phase-0 responsibility gate ahead of task spawn, `MAX_CHECK_TASKS=65536`). Measure ~75K–150K probes/s, task latency, CPU/fd, health transition P99. |
| N3 | Dynamic churn (**done, Java + Go 50K A/B**) | 1%→5%→10% per minute register/deregister + `BatchInstanceRequest` replacement + client disconnect/reconnect. Assert Distro convergence bounded, no stale remote replicas, no client-scoped batch wiping other workers (§44.2). Both client families pass on upstream 3.3.1 and batata: 0 missing/extra at every tier and reconnect, 0 residue; upstream batch-deregister divergence documented in `docs/compat/review-report.md` §44.4; see `docs/perf/50k-static-scale-plan.md` §§14–15. |
| N4 | Subscribe & discovery push | 10K subscriber connections across hot services; instance up/down and health flips. Assert push delivery completeness, SotW/delta monotonicity, push latency P99. |
| N5 | Heartbeat & probe failure matrix | Stop heartbeats (ephemeral TTL), close TCP listener / HTTP 503 & 500 (persistent `checkTimes`/`immediate_fail`), slow probe (EMA), heal. Assert upstream-aligned down/up transitions on every node. |
| N6 | Cluster membership changes | Kill Distro-responsible node, Raft leader transfer, node join/rejoin. Assert no lost persistent health state, ephemeral re-registration by surviving clients, Distro responsibility reassignment. |
| N7 | Large list / metadata queries | Paginated `service/list`, `instance/list`, cluster metadata updates (`PUT /v3/admin/ns/cluster` with `checkPort`, service must exist first). Assert counts/pagination fields and cluster checker refresh on existing tasks. |

Service KPIs: per-node instance count convergence (all 3 identical), health
state agreement across nodes, bounded fault propagation/recovery, zero residue
after teardown, zero lost subscription pushes.

## 5. Harness implementation plan

Extend `tools/scale50k/` rather than creating an unrelated framework:

- `generate_manifest.py`: add `--kind config|service|mixed`, config payload
  size distribution, namespace/group/dataId/tag plan, and churn event stream
  (deterministic seed, replayable).
- `cmd/nacos-scale-cli` (Go) and `java-agent/src/main/java/io/batata/scale/JavaAgent.java`
  (Java): extend both long-lived `agent` implementations with config publish/CAS/
  subscribe hooks; keep one SDK connection per worker (plus a v3 admin HTTP
  client for Go-family persistent naming instances); expose identical control
  endpoints `/register`, `/deregister`, `/publish`, `/cas`, `/subscribe`,
  `/churn`, `/shutdown`.
- `controller.py`: add config phases (`c1-bulk`, `c2-subscribe`, `c3-fanout`,
  `c4-cas`, `c8-restart`, `teardown`) and service churn/fault phases; same
  convergence polling and per-phase JSON result schema; emit a combined A/B
  comparison table.
- `podman-compose.scale.yml` / `podman-compose.upstream.yml`: add the config
  DB schema bootstrap and worker count knobs; keep identical IPs/ports/auth on
  both targets.
- Reports: `reports/perf/<timestamp>/{batata,upstream}/report.md` plus an A/B
  diff summary; upstream source anchors recorded alongside every assertion so
  semantic drift is caught immediately.

## 6. Execution order

1. **Pre-work**: implement Phase-0 naming cap fix (only needed for N2); extend
   manifest + CLI + controller; validate on S1 smoke against both targets.
2. **Baseline S2/S3**: run static config and static service A/B; calibrate
   latency budgets and document any upstream-only constraint. **S2 done**
   (20K configs / 2K listeners / 200 services / 20K instances / 1% churn,
   Java 3.3.1 + Go v2.3.6 × upstream/batata, 0 divergence:
   `docs/perf/50k-static-scale-plan.md` §17); S3 remains open.
3. **Dynamic & fault matrix**: C3/C4/C8 and N3/N5/N6 on S2/S3; every fault is
   injected from the external controller against real worker containers.
4. **S4 stress** (optional, time/resource permitting): 500K config / 200K
   instances, record saturation point and limiting resource.
5. **Deliverable**: `reports/perf/<timestamp>/ab-summary.md` + update
   `docs/compat/review-report.md` with any new divergence and upstream anchor.

## 7. Known constraints carried from the 50K A/B run

- Go SDK v2.3.6 persistent registration is hardwired to `/nacos/v1/ns/instance`
  (`NamingProxyDelegate.getExecuteClientProxy` → `NamingHttpProxy` →
  `constant.SERVICE_PATH = "/v1/ns/instance"`, `BatchRegisterInstance` panics);
  Nacos 3.x removed that endpoint. The Go family therefore uses
  `/v3/admin/ns/instance` in the harness. Java SDK 3.3.1 is a **peer primary
  client family**, not a supplement: `NamingClientProxyDelegate` negotiates
  `supportPersistentInstanceByGrpc` (advertised by both batata and Nacos 3.3.1)
  and drives all registrations over gRPC, also covering 3.3 config/maintainer/
  AI client capabilities. Compare `{Java, Go} × {batata, Nacos 3.3.1}` and only
  compare latency/RPS within the same client family.
- Upstream `PUT /v3/admin/ns/cluster` requires `checkPort` and a pre-existing
  service; configure checkers after initial registration on both targets.
- Upstream `JAVA_OPT_EXT` is appended after `-jar`, so custom node ports must
  be Spring args (`--nacos.server.main.port=8858`).

## 8. Completion status (2026-12-26)

All planned S3 / C5–C9 / N4–N7 / N2 items are complete and passed on both
upstream Nacos 3.3.1 and batata with Java SDK 3.3.1 and Go SDK v2.3.6
(`reports/perf/20261226-003303/ab-summary.md`;
`docs/perf/50k-static-scale-plan.md` §20; full gate
`reports/regression/20261226-003412/report.md` PASS, 4,824 unit tests,
matrix 6/6, blockers=0):

- **S3** (100K configs / 10K listeners / 1000 services / 100K instances / 5% churn):
  4/4 PASS, 0 errors, 0 residue, 0 steady warnings. Batata config publish p99
  81–156 ms vs upstream 1,448–1,553 ms; push p50/p99 11–26 / 52–85 ms vs
  upstream 40–79 / 74–123 ms; query p99 2.2–2.3 ms vs 4.5–5.7 ms.
- **C5 beta/gray/tags**, **C6 history/pagination**, **C7 tenant isolation/403**,
  **C9 import/export/delete**, **N4 subscriptions**, **N7 list/checker refresh**,
  **N6 stop/rejoin**, **N5 probe failure matrix**: 32/32 phase executions PASS.
- **N2** (Phase 0 capacity, 50K all-persistent active probes): 4/4 PASS,
  batata 57.4K probes/s vs upstream 38.7–39.9K, query p99 2.4 ms vs 13.5 ms,
  peak RSS 274–299 MB vs 1.84–2.04 GB, 0 cap hits / slow commits / OOM.
- **S4 stress** (500K config / 200K instances) remains an optional non-goal
  for this round; no limiter was reached at S3/N2 scale.

### Upstream-anchored compatibility findings applied

- Absent beta/gray GET returns 404 `RESOURCE_NOT_FOUND` on Nacos 3.3.1;
  fixed in `crates/batata-config/src/api/v3/admin/config.rs`
  (`gray_query_response`) with unit + mutant coverage.
- Upstream form/query handling: `HttpServletRequest.getParameter()` joins query
  and form values (`dataId=public,public` when echoed), whereas batata's
  `ConfigHttpResourceParser` is query-only; the harness now branches by
  `--target` rather than weakening either side.
- Upstream v3 admin common paths `/v3/admin/cs/history/list`,
  `/v3/admin/core/namespace`, `/v3/admin/ns/service/list` are the parity
  baseline (console paths are not equivalent); permission resources use
  `namespace:group:config/name`; upstream `/v3/admin/cs/config/list` rejects
  `*` in `dataId` while batata also supports fuzzy matching.
- Upstream shares a persistent MySQL DB across scale sessions; harness drivers
  purge only `scale-%` / poisoned comma-joined `namespaceId` rows before
  startup so upstream `dump all executor` cannot be poisoned by prior runs.
