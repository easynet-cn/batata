# Client SDK compatibility review — 2026-11-09 (updated 2026-12-04)

**Scope**: `crates/batata-client` and `crates/batata-maintainer-client`
against the upstream **Nacos Java client SDK** (`api/`, `client/`,
`client-basic/`, `maintainer-client/`) and its test suites. Server-side
controllers, console UI, Consul and Apollo are **out of scope** for sections
1–10; section 12 extends the audit to the **server-side AI ADMIN surface** in
response to a later request.

**Method**: read-only source audit. Every claim below was checked with `Grep`
in both repositories plus `git log -S` in the upstream checkout. The original
audit used upstream `develop` = `1511b5a85` (2026-10-14), `pom.xml:91`
revision `3.3.0-RC`. **Alignment target was later set to Nacos 3.3.0 GA**
(released 2026-10-29); section 1 was updated accordingly. The upstream
checkout was refreshed on 2026-11-10 to HEAD `d1b97bc3e` (`<revision>3.3.0`,
GA release commit `b64bc9118` + 11 post-GA commits); section 8 records that
delta. The audit itself was read-only; the 2026-11-10 runtime re-run did
change production code (section 7), and the follow-up implementation changed
more (section 8).

## 1. Baseline alignment

**Decision (2026-12-31): align with Nacos 3.3.2 GA.** The upstream revision
bump `0663cd1ea` (`Bump revision to 3.3.2`, 2026-12-30) is on Maven Central as
`nacos-client:3.3.2` / `nacos-maintainer-client:3.3.2`, and
`docker.io/nacos/nacos-server:v3.3.2` is published. The earlier decisions to
align with `3.3.0` GA and `3.3.1` GA are retained below as historical evidence;
section 39 records the 3.3.1 delta and what batata changed. The 3.3.2 delta
(`a82b95acd..0663cd1ea`) changes no `.proto` files and no SQL DDL; only
`distribution/conf/application.properties` changed among the nine pinned
reference files (see `docs/compat/nacos/config-mapping.md`).

| Where | Version | Meaning |
|-------|---------|---------|
| Alignment target | `3.3.2` GA | Declared in `docs/compat/{README.md,nacos/features.md,nacos/tests.md}` |
| `sdk-tests/nacos-java-tests/pom.xml:19` | `3.3.2` | Java SDK pinned in batata's E2E matrix |
| `sdk-tests/java-protocol-tests/pom.xml:19` | `3.3.2` | Java protocol-suite SDK, pinned together with the E2E matrix |
| `conf/application.yml` + `deploy/k8s/configmap.yaml` | `3.3.2` | Version batata reports as its Nacos compatibility target |
| `~/work/github/easynet-cn/nacos` | `3.3.2` @ `0663cd1ea`; HEAD `f549603e6` (`3.4.0-SNAPSHOT`) is post-release develop | Reference config pin remains at the release revision |

The GA contract was originally verified from the official `-sources.jar` of
`nacos-api`, `nacos-client` and `nacos-maintainer-client` 3.3.0 on Maven
Central, because the local checkout then had no tag and its `origin` was
blocked by the proxy. Byte-level diff GA vs the older RC snapshot: **0 changed
files** in `maintainer-client`; **0** in `ConfigService`, `NamingService`,
`LockService`; `api` has 9 modified + 4 added files, all under `api/ai` (RAD
discovery capability via `getAgentDiscoveryCapability()`, `AgentConverter`
SPI, `AgentPublishRequest.autoSubmit`, synchronous `Watch` admission in
`AgentDiscoveryService`). The refreshed checkout still has **zero local tags**,
but `git show b64bc9118` confirms the GA release commit; HEAD is 11 commits
past it, 4 of which touch client SDK sources (section 8). Therefore the
comparison tables below are valid for 3.3.0 GA, while post-GA drift is
tracked separately rather than folded into the declared baseline.

The full matrix has since been re-run with the 3.3.0-pinned Java SDK
(2026-11-10): `reports/sdk/20261110-073645/results.tsv` and
`reports/regression/20261110-072516/report.md`. All six `nacos-java` runtime
logs resolve `nacos-client-3.3.0.jar`, so sections 3 and 7 quote 3.3.0 GA
coverage; the earlier 3.2.4-pinned run is historical only.

Representative capability-introducing commits (`git log -S` on upstream):

| Capability | Commit | Date |
|------------|--------|------|
| config 304 conditional GET / `GetConfigRequest.localMd5` | `e2f806777` | 2026-09-09 |
| MCP maintainer version lifecycle (`submitMcpServerVersion` …) | `33f416768` | 2026-08-28 |
| `configSnapshotEnabled` property switch | `0004ea910` | 2026-10-11 |
| OIDC client-side auth | `c87f888fc` | 2026-03-23 |
| `NamingSelector` subscribe overloads | `cc34b6ca0` | 2023-08-17 |

`NamingSelector` predates 3.2.4 and is present unchanged in the 3.3.0 GA
sources, so it is a **true gap** at any alignment target, not a version
difference. `LockService.renew` carries `@Since("3.3.0")` in
`api/src/main/java/com/alibaba/nacos/api/lock/LockService.java`.

## 2. Feature comparison

### 2.1 `batata-client` ↔ upstream Java client

| Upstream capability | Upstream evidence | batata evidence | Verdict |
|---------------------|-------------------|-----------------|---------|
| Config get/publish/remove/listen, `getConfigWithResult`, `publishConfigCas` | `api/.../config/ConfigService.java` | `crates/batata-client/src/traits.rs`, `config/*` | ✅ aligned |
| Batch register/deregister, fuzzy watch, config filter, change parser | `client/.../config/impl/` | `crates/batata-client/src/config/*` | ✅ aligned |
| Failover snapshot, redo, protect mode, service info cache | `client/.../{config,naming}/` | `crates/batata-client/src/config/*`, `naming/*` | ✅ aligned |
| gRPC connection / reconnect / auth / heartbeat / labels / TLS | `client/.../remote/` | `crates/batata-client/src/grpc/*`, `src/tls.rs` | ✅ aligned (TLS wired in 1.0.0) |
| RAM signature, address server, gRPC port offset | `client/.../security/`, `.../address/` | `src/signing.rs`, `src/grpc/connection.rs` | ✅ aligned |
| `NamingService.subscribe(..., NamingSelector, ...)` | `api/.../naming/NamingService.java:576,589` | `src/traits.rs:239` only `(service, group, clusters, listener)` | ❌ true gap |
| `LockService.renew(LockInstance)` + watchdog | `api/.../lock/LockService.java` (`@Since 3.3.0`) | `src/lock.rs` only `lock/lock_with_params/unlock/try_lock/lock_guard/release/key` | ❌ 3.3.0 gap |
| `AiService.mcp()/skill()/prompt()/agentSpec()/agent()` + `AgentDiscoveryService`; GA also adds `getAgentDiscoveryCapability()` (RAD) and `AgentConverter` SPI | `api/.../ai/AiService.java`, `api/.../ai/converter/` (3.3.0 GA sources) | `src/ai.rs` = `BatataAiService` with 10 methods (MCP/A2A query + cache) | ❌ 3.3.0 gap |
| config 304 conditional GET (`localMd5`) | `e2f806777` | `batata-api/src` has no `local_md5` field | ❌ 3.3.0 gap |
| OIDC client auth, `configSnapshotEnabled` | `c87f888fc`, `0004ea910` | no `oidc` module; snapshot is an internal switch | ❌ 3.3.0 gap |
| HTTP `requestId` correlation header | upstream client HTTP proxy | gRPC has a UUID `request_id`; `src/http.rs` has no request-id header | ❌ 3.3.0 gap |

Note on `F-NAC-LOCK-009` (`🟢`): that row is the **server-side** gRPC renewal
contract (`RENEW` op + owner field), implemented in
`crates/batata-core/src/handler/lock.rs`. It is correctly `🟢`; the missing piece is the
Rust **client API** wrapper, not the wire contract.

### 2.2 `batata-maintainer-client` ↔ upstream maintainer client

`crates/batata-maintainer-client/src/client.rs` has **106 public methods**
(98 before batch 1 added the eight MCP version-lifecycle methods);
`src/model/ai.rs` has **12 public DTOs** (11 + `McpServerVersionInfo`).

| Upstream capability | Upstream evidence | batata evidence | Verdict |
|---------------------|-------------------|-----------------|---------|
| Config / Naming / Core maintainer services, import+export | `maintainer-client/.../{config,naming,core}/` | `src/client.rs` | ✅ aligned (import/export is an extra vs upstream SDK) |
| `overrideExisting`, `registrationType`, plugin `localOnly` params | `.../ai/AiMaintainerService.java`, `.../core/` | `src/client.rs:3350/3448/3770` | ✅ aligned |
| MCP CRUD (`list/search/detail/create/update/delete`) | `.../ai/McpMaintainerService.java` | `src/client.rs:3153-3437` | ✅ aligned |
| A2A agent register/get/update/delete/list/list_versions/search | `.../ai/A2aMaintainerService.java` | `src/client.rs:3444-3730` | ✅ aligned (basic CRUD only) |
| MCP version lifecycle: `listMcpServerVersions`, `getMcpServerVersion`, submit/publish/forcePublish/redraft/online/offline | `.../ai/McpMaintainerService.java`, `AiMaintainerService.java:172-249` | eight `mcp_server_*` wrappers added in batch 1 (section 8.5) | ✅ closed (`F-NAC-MAINT-006`); `deleteMcpServerDraft` + labels/scope/status are still in `F-NAC-MAINT-007` |
| AI delegates `skill()`, `prompt()`, `agentSpec()`, `pipeline()`, `a2a()`, `mcp()` | `AiMaintainerService.java:47-73` | no delegate API; `model/ai.rs` holds only DTOs | ❌ gap |
| Skill/Prompt/AgentSpec ZIP uploads, precheck, batch upload, version detail | `.../ai/{Skill,Prompt,AgentSpec}MaintainerService.java` | none | ❌ gap |
| `AgentMaintainerService` draft lifecycle (`createDraft/updateDraft/submit/publish/forcePublish/redraft/online/offline/updateLabels`) | `.../ai/AgentMaintainerService.java:281-498` | none | ❌ gap |
| `agent_get(version)` / `getAgentVersion` / runtime endpoints | `AgentMaintainerService.java:227,256` | `src/client.rs:3478` has no `version` param | ❌ small gap |
| cross-namespace `cloneConfig` overload | `ConfigMaintainerService.java:548-560` | `src/client.rs:1137` takes a single `namespace_id` | ❎ **not a gap**: upstream's 6-arg overload is a `default` method that throws `CLIENT_INVALID_PARAM ("Cross-namespace clone is not supported by this implementation.")` whenever the two namespaces differ, and otherwise delegates to the 4-arg form batata already wraps |

**Key finding**: these are **pure SDK wrapping gaps**. The batata server and
console already expose the routes — `crates/batata-console/src/v3/ai_mcp.rs`
(`/versions`, `/draft`, submit/publish/redraft/online/offline), plus
`ai_skill.rs`, `ai_prompt.rs`, `ai_agent.rs`, `ai_agentspec.rs`,
`ai_pipeline.rs`, `ai_a2a.rs`, `ai_import.rs`. No wire-protocol change is
needed to close them.

## 3. Test comparison

| Upstream suite | Cases | batata counterpart | Cases | Verdict |
|----------------|-------|--------------------|-------|---------|
| `client/src/test/java` | 1479 `@Test` | `batata-client/src` unit tests | 359 | quantitative gap, but different granularity |
| `client-basic/src/test/java` | 286 `@Test` | `batata-client/tests/` | 50 | same |
| `api/src/test/java` | 1322 `@Test` | — | — | mostly Java DTO/serialization tests, not portable |
| `maintainer-client/src/test/java` | 342 `@Test` | maintainer crate: 37 `src` + 115 `tests/` | 152 | same |
| `test/java-sdk-test` | 123 `@Test` (120 at GA release) | `sdk-tests/nacos-java-tests` | **539 `@Test`** methods | ✅ batata suite is larger (the old `588` was annotation tokens) |
| `test/maintainer-sdk-test` | 46 `@Test` | `sdk-tests/batata-maintainer-tests` | 77 Rust cases | ✅ |
| `test/lock-test` | 62 `@Test` | lock coverage inside Rust suites | — | partial |

Matrix evidence (**3.3.0 GA-pinned run**;
`reports/sdk/20261110-073645/results.tsv`, 6 combos, 36 rows): `nacos-java`
3210 total / 3162 passed / 0 errors, `batata-client` 750/750,
`batata-maintainer` 462/462; grand total **8748 / 8556 passed / 0 failed /
0 errors / 192 skipped**. Full gate
`reports/regression/20261110-072516/report.md`: all stages PASS, blockers=0,
3155 unit tests passed, 65m44s. Case-count anchors are unchanged from the
3.2.4 run — the GA bump added no new cases. The first GA-pinned pass had 7
errors per `nacos-java` combo (42 across the matrix); the fix in section 7
brought all of them back to green without changing any case count.

**But**: every one of the ❌ feature gaps above has **no client test**, because
the API does not exist yet. Upstream scenario families
`BinaryCompatibility`, `UpgradeMigration`, `RadRouting`, `JsonAdapter` and
`AgentDiscovery` have **0 matches** in `sdk-tests/nacos-java-tests`. Test
coverage is therefore complete only for the API surface batata already has.

## 4. Documentation drift found (fixed in this pass)

| Drift | Evidence | Fix |
|-------|----------|-----|
| `F-NAC-MAINT-004` / `F-NAC-MAINT-005` marked `🟢` while only part of the upstream contract is wrapped | `features.md:341-342` vs `src/client.rs` | downgraded to `🟡` with explicit missing-method notes |
| Nacos feature Summary (`B.5`, `B.8`, `Total`) did not match the F-ID rows | Summary table vs recomputed rows | recomputed: `176/2/0/0/3 = 181`, 97% |
| `tests.md` claimed 304 mapped T-IDs / 283 to port; actual rows are 401 / 380 / 21 | recomputed from data rows (18 table-header rows had been counted as data) | Summary rewritten; ⬜ semantics clarified |
| 21 `⏭️` rows said "skip because F-ID is ⚪"; all five referenced F-IDs are `🟢` and there are zero `⚪` Nacos rows | `F-NAC-ADM-AUTH-001`, `F-NAC-ADM-AI-008`, `F-NAC-CLIENT-010/011`, `F-NAC-AISDK-008` | redefined `⏭️` as deferred scenario |
| README global summary frozen at 2025-08-08 (541 / 89%) while inventories hold 561 F-IDs and 1040 T-IDs | `README.md` | recomputed to 561 / 93% / 1040 |
| README referenced `review-report.md`, `bugs.md`, `_index.md`, `scripts/compat_check.sh`; none existed | filesystem check | this report created; others removed; enforcement moved to `compat_check.py` |
| README convention #4 told maintainers to refresh a non-existent "Latest result" column | `tests.md` has 6 columns only | replaced with the Coverage-evidence workflow |
| Heading claimed "three contract surfaces" and listed four | `nacos/features.md:6-12` | corrected to four |
| Apollo Summary impl rate `86%` vs computed `169/199 = 85%` | `apollo/features.md` | corrected to 85% |
| 5 `T-APO-SDK-001-*` rows use a synthetic `APO-SDK-001` anchor that is not registered as a feature | `apollo/tests.md:696-700` | **not changed** (outside this audit's scope); the `Feature` column already points at real F-IDs |
| Nacos version baseline was split: E2E pom `3.2.4`, server config `3.2.3`, inventory headings `3.3.0-SNAPSHOT` / `3.3.0-RC` | `pom.xml`, `conf/application.yml`, `deploy/k8s/configmap.yaml`, `docs/compat/nacos/*.md` | unified on **3.3.0 GA** (official release 2026-10-29); GA contract verified from Maven Central `-sources.jar`; `compat_check.py` guard #10 now enforces it |

`scripts/compat_check.py` was extended to make the numeric drift, missing
source anchors and version-baseline drift fail the check instead of silently
passing. The version guard was mutant-checked together with the earlier guards
(25/25 mutants killed).

## 5. Gap register (implementation backlog, not done)

| Priority | Gap | Classification |
|----------|-----|----------------|
| ✅ | maintainer-client: MCP version lifecycle (8 methods) | **done** in batch 1, `F-NAC-MAINT-006` now `🟢`; see section 8.5 |
| P1 | maintainer-client: `AiMaintainerService` delegates (skill/prompt/agentSpec/pipeline) + ZIP uploads | SDK wrapping only |
| P1 | maintainer-client: `AgentMaintainerService` draft/publish lifecycle | SDK wrapping only |
| P2 | batata-client: `NamingSelector` subscribe overload | true baseline gap (present in GA too) |
| P2 | batata-client: `AiService` sub-services + `AgentDiscoveryService` + GA RAD capability | 3.3.0; server routes exist |
| P2 | batata-client: `LockService::renew` public API | 3.3.0; server contract already `🟢` |
| P2 | server `SetupAckRequest.ability_table` missing GA keys `agentCardV1`, `mcpDraftRelease`, `radV1`, `radWatchV1` | **new GA wire gap**: 3.2.4 declares 6 server keys, GA declares 9; batata's `SERVER_ABILITIES` (`crates/batata-core/src/handler/rpc.rs:838-851`) has 5 (`fuzzyWatch`, `lock`, `mcp`, `agent`, `supportPersistentInstanceByGrpc`). GA clients gate RAD routing / MCP draft release on these keys, so they fall back to the legacy path. `F-NAC-CONN-004` is still `🟢` because the `SetupAckRequest` message itself exists |
| P3 | config 304 conditional GET, OIDC, `configSnapshotEnabled`, HTTP `requestId` | 3.3.0 client-side wire work |
| P3 | E2E tests for the five missing upstream scenario families | test gap |
| P3 | GA cluster query parameters carrying nested `healthChecker` / `metadata` JSON | residual ADMIN wire gap found by the 3.3.0 re-run: `serde_urlencoded` cannot decode nested structures, and the Java suite does not exercise them (section 7) |
| ✅ | re-run the full matrix with the 3.3.0-pinned Java SDK | **done** (2026-11-10): all 6 combos green, 8748 / 8556 passed / 0 errors |
| ✅ | refresh the debug server binary in the regression gate | **done**: `ensure_server_binary()` now always runs `cargo build -p batata-server` |
| ✅ | declare one alignment target | **done**: Nacos 3.3.0 GA; pom/config/docs unified |

Per project convention, new guards/tests must pass mutant checking
(removing the guard must turn the test red) and success paths must be tested.

## 6. Conclusion

**Version baseline aligned and runtime-verified; feature/test coverage not yet
complete.** The shortfall is well-bounded: the Nacos wire protocol, the batata
server and the console are ahead of the Rust SDKs, and the compatibility
tracking documents had drifted from both. After this pass the declared target
is a single, verified **Nacos 3.3.0 GA**, the E2E pom and server compat version
match it, the inventories are internally consistent and machine-validated, and
the full gate has been re-run against 3.3.0 GA with all stages PASS. That re-run
also closed one real ADMIN wire incompatibility (section 7). The remaining work
is SDK API wrapping plus tests, not protocol rework, plus the GA ability keys
and the nested cluster query decode noted in section 5.

## 7. Nacos 3.3.0 GA runtime re-run (2026-11-10)

**Preflight**: MySQL/PostgreSQL containers healthy, all 22 SDK ports free,
`conf/cluster.conf` backed up, pom / server config / k8s configmap all `3.3.0`.

**First pass (red)**: `reports/regression/20261109-225713` — fmt/check/unit
green (3144 passed), integration FAIL, all 6 matrix combos FAIL. Only
`nacos-java` was red: 7 errors per combo (42 total), 0 failures, case counts
unchanged (8748 total / 8514 passed / 42 errors / 192 skipped). Errors were
`Parse error: missing field serviceName` from `NacosMaintainServiceTest` and
`NacosNamingMaintainerServiceTest`, both on the `createService` setup call.

**Root cause (source-verified with official `-sources.jar`, 3.2.4 vs 3.3.0
GA)**: upstream `NacosNamingMaintainerServiceImpl` replaced 9
`.setParamValue(params)` calls (form body) with `appendQuery(path, params)`
(URL query). `instance.rs` already had a dual-channel `merge_form` helper;
`service.rs` (create / update / update_service_cluster) and `cluster.rs`
(create / update) still used `web::Form` only, so an empty body produced
`missing field serviceName` → a plain-text 400 that the Java client could not
parse. `ClientHttpProxy` also switched Jackson → `JsonUtils` for error parsing.
`Service` DTO and `RequestUtil.toParameters` are unchanged between 3.2.4 and
3.3.0; `AbstractCoreMaintainerService` also moved readiness from
`/ops/readiness` to `/state/readiness` (not exercised by this suite).

**Fix**: shared helper
`crates/batata-naming/src/api/v3/admin/form.rs::merge_form` (query first, body
fallback) extracted from `instance.rs`; the five ADMIN handlers now take
`Option<Query<T>> + Option<Form<T>>` and return a structured 400 when both are
absent. New tests: one unit test pinning the GA query wire shape
(`ga_330_admin_service_query_shape_deserializes`, covering metadata/selector
as JSON text) and `crates/batata-server/tests/admin_naming_form_encoding.rs`
(5 route-level cases: GA query create, legacy body create, GA query update,
query precedence, empty-form structured 400). Mutant check: replacing the three
`merge_form(query, body)` calls with `merge_form(None, body)` makes 3 of the 5
route tests fail; restored version is 5/5 green.

**Gate defect found and fixed**: `scripts/regression.sh::ensure_server_binary()`
returned early whenever either release or debug binary existed, but
`test.sh sdk --quick` uses the **debug** binary. `cargo check` does not relink,
so after any source change the integration stage silently ran the stale
pre-fix executable. It now always runs `cargo build -p batata-server`
(incremental, near-zero cost when unchanged). The matrix stage builds its own
release binary, which is why its first combo was already green.

**Final pass (green)**: `reports/regression/20261110-072516/report.md` —
fmt PASS, check PASS (0 errors / 0 warnings), unit PASS (3155 passed,
0 failed), integration PASS, matrix PASS (6 combos), total 65m44s,
blockers=0. `reports/sdk/20261110-073645/results.tsv`: 36 rows,
**8748 total / 8556 passed / 0 failed / 0 errors / 192 skipped**, with
`nacos-java` 3210 / 3162 passed / 0 errors / 48 skipped and every per-combo
anchor from `scripts/regression_matrix_baseline.txt` met (531 standalone /
539 cluster, 552 consul-go, 125 client, 129 consul-client, 77 maintainer,
40 apollo-java). All six runtime logs resolve `nacos-client-3.3.0.jar`,
confirming GA at execution time, not just in the pom.

**Residual limitation**: `CreateClusterForm` / `UpdateClusterForm` carry nested
`healthChecker` / `metadata` structures. GA sends them as JSON text inside a
URL query parameter, which `serde_urlencoded` cannot decode; the Java suite
does not exercise that path. Both form-body callers and the flat query field
set work. Tracked as P3 in section 5.

## 8. Upstream refresh and gap register (2026-11-10)

**Decision**: keep **Nacos 3.3.0 GA** as the declared alignment target (guard
#10 stays unchanged). Post-GA develop drift is registered separately so it is
visible but does not silently redefine the release baseline.

### 8.1 What actually changed upstream

| Repo | HEAD | Client-facing delta |
|------|------|---------------------|
| nacos | `d1b97bc3e` (2026-11-09), `<revision>3.3.0</revision>` | GA release commit `b64bc9118` is now in local history; **11 post-GA commits**, still zero local tags |
| consul | `8439acc468` (2026-11-10) | HEAD only touches `ui/pnpm-lock.yaml` / `pnpm-workspace.yaml`; no wire change |
| apollo | `5b663c5f` (2026-11-07) | CI / Portal fixes; `apollo-java` `2f4b4a4` adds OpenAPI `extendInfo` / `parentAppId` (affects `batata-plugin-apollo`, **not** the two SDK crates) |

`grep -rilE 'consul|apollo'` over `crates/batata-client/src` and
`crates/batata-maintainer-client/src` returns zero files — both crates are pure
Nacos SDKs, so the Consul/Apollo updates create no gap here.

Four of the 11 post-GA commits touch client SDK sources:

| Commit | Subject | Client-facing change |
|--------|---------|----------------------|
| `4a11bd06b` | #15914 Add publish operation messages to config history | `publishConfig(..., changeMessage)` + `ConfigHistoryDetailInfo.changeMessage` |
| `ff1bcc2e9` | #15976 Support standard AgentCard security requirements JSON | A2A 1.0 `AgentCard.securityRequirements` |
| `7c546cfda` | #15982 Preserve A2A 1.0 AgentSkill security requirements | `AgentSkill.securityRequirements` |
| `a55137012` | #15984 Add offline Agent request builders | `AgentRequestBuilder` / `A2aRequestUtils` |

`#16014` (Simplify ARD protocol specifications, HEAD) changed **markdown/spec
files only, zero Java files**. `getAgentDiscoveryCapability()`,
`AgentConverter`, `AgentWatch*` and `AgentPublishRequest.autoSubmit` already
exist at `b64bc9118`, i.e. they are GA features, not new drift. Upstream
`test/java-sdk-test` grew from 120 to **123 `@Test`**; `maintainer-sdk-test`
(46) and `lock-test` (62) are unchanged.

### 8.2 Corrections to this report and the inventories

| Earlier claim | Verified value | Evidence |
|---------------|----------------|----------|
| `nacos-java-tests` has 588 `@Test` methods | **539** `@Test` methods | annotation breakdown: 539 `@Test` + 48 `@TestMethodOrder` + 1 `@TestInstance`; 588 was all annotation tokens |
| upstream `test/java-sdk-test` has 120 `@Test` | **123** at HEAD, 120 at GA release | `grep -rhoE '@Test([[:space:]]\|$)'` |
| local upstream is a `3.3.0-RC` pre-release snapshot | `3.3.0` @ `d1b97bc3e`, post-GA develop | `pom.xml:91`, `git log b64bc9118..HEAD` |
| `configSnapshotEnabled` is missing upstream | Exists in `PropertyKeyConst.java:96` | commit `0004ea910`; the gap is batata's client-side switch |
| cross-namespace `cloneConfig` is a gap | Not a gap | the 6-arg overload is a `default` method that rejects differing namespaces |
| 14 `#[ignore]` cases count as tests | They do **not** (project convention) | `crates/batata-client/tests/integration_test.rs` |
| `F-NAC-CONN-004` ability keys are a simple missing-map-entry gap | Deliberately deferred | declaring `radV1`/`radWatchV1` routes GA clients to unimplemented gRPC handlers (`AgentPublishRpcRequest`, watch); batata only handles AgentSearch/AgentDiscovery/Endpoint(De)Register |
| `F-NAC-LOCK-009` "Watchdog auto-renew" is `🟢` | **False green**, downgraded to `⚪` | `crates/batata-core/src/handler/lock.rs:94-139` has only `ACQUIRE`/`RELEASE` branches; `grep -rn 'RENEW' crates/batata-core/src` returns nothing. Upstream GA has `LockOperationEnum.RENEW` and `LockGrpcClient.java:279`. Both the server op and the client wrapper are missing; a correct fix also needs a Raft renew variant and must not reuse `acquire()` (it increments the reentrant count) |
| A2A `securityRequirements` is one post-GA drift item | Two different wire contracts | At GA release `b64bc9118`, `AgentCard.securityRequirements` is `List<Map<String,List<String>>>` (matching `crates/batata-common/src/model/ai/a2a.rs:112`) and `AgentSkill` has no security field. Post-GA `ff1bcc2e9` changes it to `List<SecurityRequirement>` with a `schemes` / `StringList.list` wrapper, and `7c546cfda` adds `AgentSkill.securityRequirements`. Implementing the develop shape would be a breaking wire change on both client and server |

### 8.3 Registered feature gaps

The 12 rows below were added as `⚪ planned` F-IDs in
`docs/compat/nacos/features.md` (B.8 `F-NAC-MAINT-006..009`, new B.9
`F-NAC-CSDK-001..008`). The README global Summary was recomputed to
193 Nacos / 573 total features / 91% at that point. Batch 2 later added a
13th row, `F-NAC-MAINT-010` (GA-vs-batata agent draft form wire), and
promoted `F-NAC-MAINT-008` to `🟡`; the recomputed totals are now
194 Nacos / 574 total / 91%.

| F-ID | Gap | Priority | Classification |
|------|-----|----------|----------------|
| F-NAC-MAINT-006 | MCP server version lifecycle (list/get/submit/publish/forcePublish/redraft/online/offline) | P1 | Pure SDK wrapping; ADMIN routes exist in `crates/batata-ai/src/api/mcp.rs` |
| F-NAC-MAINT-007 | `AiMaintainerService` delegates + Skill/Prompt/AgentSpec ZIP uploads | P1 | Pure SDK wrapping |
| F-NAC-MAINT-008 | `AgentMaintainerService` draft lifecycle + `agent_get(version)` | P1 | Pure SDK wrapping |
| F-NAC-MAINT-009 | `publishConfig(changeMessage)` + history DTO | P3 | **develop drift**, not GA |
| F-NAC-CSDK-001 | `NamingSelector` subscribe overload | P2 | True GA gap |
| F-NAC-CSDK-002 | `LockService::renew` / watchdog | P2 | GA; **both sides missing** — the server `RENEW` branch claimed by `F-NAC-LOCK-009` does not exist (see 8.2) |
| F-NAC-CSDK-003 | `AiService` sub-services + `AgentDiscoveryService` + RAD capability | P2 | GA |
| F-NAC-CSDK-004 | config 304 conditional GET (`localMd5`) | P3 | Client-side wire work |
| F-NAC-CSDK-005 | OIDC auth + `configSnapshotEnabled` | P3 | Client-side wire work |
| F-NAC-CSDK-006 | HTTP `requestId` correlation header | P3 | Client-side wire work |
| F-NAC-CSDK-007 | GA `SetupAckRequest.ability_table` RAD keys | **deferred** | Needs RAD gRPC handlers first |
| F-NAC-CSDK-008 | A2A 1.0 `securityRequirements` client DTOs | P3 | **develop drift**, not GA; server DTOs already carry the fields |

### 8.4 Registered test gaps

| ID | Gap | Evidence |
|----|-----|----------|
| TG-01 | Five upstream scenario families unported: `BinaryCompatibility`, `UpgradeMigration`, `RadRouting`, `JsonAdapter`, `AgentDiscovery` | 0 matching files in `sdk-tests/nacos-java-tests`; upstream post-GA adds `A2aRadRoutingJavaSdkITCase` (179 lines) and `AgentRequestBuilderJavaSdkITCase` (240 lines) |
| TG-02 | Three `batata-maintainer-client` traits (`CoreMaintainerService`, `ConfigMaintainerService`, `NamingMaintainerService`) have **no `impl ... for MaintainerClient`** anywhere | `crates/batata-maintainer-client/src/traits.rs:26,155,236`; only 3 object-safety tests at `:393-405` |
| TG-03 | ~~9 of 10 `BatataAiService` public methods have no direct test call~~ **CLOSED in batch 2**; ~42 other `batata-client` public methods still have no direct test call | New `crates/batata-client/tests/ai_service_test.rs` calls all 10 public methods (4 reads, 4 cache accessors, `clear_cache`, sizes) on both success and non-zero-code paths; the 6 inline AI tests still only cover DTO serialization |
| TG-04 | 14 `#[ignore]` cases in `crates/batata-client/tests/integration_test.rs` are not executable tests | project convention: ignored = does not exist |
| TG-05 | `apollo-java` OpenAPI `extendInfo` / `parentAppId` not represented in `batata-plugin-apollo` | separate crate, out of scope for these two SDKs; follow up independently |

Per project convention, any new guard or test must be mutant-checked
(removing it must turn the assertion red) and success paths must be tested.

### 8.5 Implementation batch 1 (2026-11-10)

Two registered gaps were closed in this pass; both are pure client-side
changes with **no wire-protocol change**:

| F-ID | Status change | What landed |
|------|---------------|-------------|
| F-NAC-MAINT-006 | `⚪` → `🟢` | `MaintainerClient::mcp_server_list_versions`, `mcp_server_get_version`, `mcp_server_submit_version`, `mcp_server_publish_version`, `mcp_server_force_publish_version`, `mcp_server_redraft_version`, `mcp_server_online_version`, `mcp_server_offline_version`; new `McpServerVersionInfo` DTO (typed common fields + `flatten` for the optional spec sections); 10 ADMIN path constants. Server routes in `crates/batata-ai/src/api/mcp.rs` were already present. |
| F-NAC-CSDK-008 | `⚪` → `🟡` | `AgentCardInfo.security_schemes` / `security` / `security_requirements` added with the **GA** map shape and `skip_serializing_if` emptiness rules, matching `crates/batata-common/src/model/ai/a2a.rs`. The post-GA `SecurityRequirement` wrapper and `AgentSkill.securityRequirements` remain unimplemented, so the row stays partial. |

Also corrected: `F-NAC-LOCK-009` `🟢` → `⚪` (false green, section 8.2), and
`F-NAC-CSDK-002`'s note now records that the server `RENEW` branch is missing
too. Recomputed totals: Nacos **193 F-IDs / 176 🟢 / 3 🟡 / 11 ⚪ / 3 ⛔ /
91%**, global **573 / 1040 T-ID rows / 91%**.

Tests: `crates/batata-maintainer-client/tests/client_test.rs` 111 → **115**
cases (list versions with query shape, empty-status omission, get version, and
a table-driven case covering all six transition paths);
`crates/batata-client/src/ai.rs` 359 → **361** inline cases (GA security wire
shape round-trip + empty-section omission). Both new guards were
mutant-checked: skipping the `version` query parameter in
`mcp_server_transition` turns the transition case red with a 404 (RC=101), and
`#[serde(skip)]` on `security_requirements` turns the wire-shape case red
(RC=101). Restored versions are green; `cargo check --workspace
--all-targets` and `cargo clippy -p batata-client -p
batata-maintainer-client --all-targets -- -D warnings` both pass.

**Deliberately not implemented in this batch**: the four GA `ability_table`
keys (`F-NAC-CSDK-007`, needs RAD gRPC handlers first), `LockService::renew`
and the server `RENEW` branch (`F-NAC-CSDK-002` / `F-NAC-LOCK-009`, needs a
Raft variant), `F-NAC-MAINT-007/008` delegates and draft lifecycle,
`F-NAC-CSDK-001/003/004/005/006`, `F-NAC-MAINT-009`, and test gaps TG-01..TG-05.
These are the next batches.

## 9. Implementation batch 2 (2026-11-10)

### 9.1 Source verification before changing anything

The target was the protocol-neutral GA `AgentMaintainerService`
(`F-NAC-MAINT-008`). Upstream `Constants.java:67` declares
`/v3/admin/ai/agents`; `AgentMaintainerServiceImpl.java` builds the six
version commands, `deleteDraft`, `getAgentVersion` and `listAgentVersions`
with `setParamValue`, and `AgentDraftCreateRequest` /
`AgentLabelsUpdateRequest` with the same form parameter map.
`crates/batata-ai/src/api/agent.rs::admin_routes()` registers all 19 of those
handlers and `crates/batata-server/src/api/v3/admin/ai/route.rs:15` mounts
them, so no new server route was needed.

A **real wire divergence** was found and registered rather than papered over.
Decompiling the GA jar
`~/.m2/repository/com/alibaba/nacos/nacos-maintainer-client/3.3.0/nacos-maintainer-client-3.3.0.jar`
shows `ClientHttpProxy.executeSync` routing POST to
`NacosRestTemplate.postForm` and PUT to `putForm` (GET/DELETE use `Query`);
`AgentMaintainerServiceImpl` and `McpMaintainerServiceImpl` both call
`setParamValue`. Batata's AI ADMIN handlers take `web::Query` only —
e.g. `crates/batata-ai/src/api/mcp.rs:701` (`submit_version`) and
`agent.rs:512` (`submit_agent`) — and `agent.rs:432,459,668` additionally
require `web::Json<AgentCard>` / `web::Json<AgentLabelsForm>` bodies. A GA
Java maintainer client therefore gets 400/415 on those POST/PUT endpoints.
This is `F-NAC-MAINT-010`, a **server-side** gap. It is not caught by the GA
runtime matrix because `maintainer-sdk-test` covers config/naming only.

The new Rust SDK methods deliberately follow the batata server wire (query
for transitions, JSON bodies for draft/labels). Spring `@RequestParam`
accepts query parameters as well, so the same methods also work against a
real Nacos server. That is why the SDK can land while the server-side
divergence stays registered as a separate `⚪` row.

### 9.2 What landed

| F-ID / TG | Change | Files |
|-----------|--------|-------|
| `F-NAC-MAINT-008` `⚪` → `🟡` | 15 `agents_*` methods: `agents_get` (with optional `version`), `agents_list`, `agents_list_versions`, `agents_get_version`, create/update/delete draft, six version transitions via one shared helper, `agents_update_labels`, `agents_update_scope` | `crates/batata-maintainer-client/src/client.rs` |
| `F-NAC-MAINT-008` | 13 ADMIN `/v3/admin/ai/agents*` path constants; `AgentVersionInfo` DTO (typed shared fields + `#[serde(flatten)] extra`) | `src/constants.rs`, `src/model/ai.rs`, `src/model/mod.rs` |
| support | `BatataHttpClient::put_json_with_query` — the AI admin endpoints combine `@RequestParam`s with an `@RequestBody`, which neither `put_form` nor `put_json` can express | `crates/batata-client/src/http.rs` |
| `F-NAC-MAINT-010` | new `⚪` row for the AI ADMIN POST/PUT form-vs-query channel divergence (GA bytecode evidence) | `docs/compat/nacos/features.md` |
| TG-03 **CLOSED** | all 10 `BatataAiService` public methods covered by direct wiremock tests (constructor, 4 reads, 2 cache getters, `clear_cache`, 2 size accessors), success paths and non-zero-code error paths | `crates/batata-client/tests/ai_service_test.rs` |
| tests | 7 wiremock cases for the agent facade; `client_test.rs` 115 → **122** | `crates/batata-maintainer-client/tests/client_test.rs` |

`F-NAC-MAINT-008` stayed `🟡`, not `🟢`, at that point: `createDraft`/
`updateDraft`/`updateLabels` used batata's JSON wire, `listAgentVersions`
(the 3.3.0 `/agents/versions` endpoint) returned a plain array on batata
instead of GA's `Page`, and the GA facade's `updateAgent`/`deleteAgent`/
`getRuntimeEndpoints` were not wrapped. Batch 12 later changed that endpoint
to the GA `Page` shape; §29 records the two distinct version-list contracts
that the change initially collapsed into one.

Also corrected a stale claim in §8.3: `F-NAC-CSDK-002` said the server
`RENEW` contract was implemented, contradicting §8.2's verified false-green
finding. It now says both sides are missing.

### 9.3 Mutant evidence

Four guards were removed one at a time and each turned its test red; all were
restored and re-run green:

| Mutant | Result |
|--------|--------|
| `agent_version_transition` uses `post_form` instead of `post_with_query` | `test_agents_version_transitions` 404, FAILED |
| `agents_update_labels` sends `{}` instead of `LabelsBody` | `test_agents_update_labels_and_scope` 404, FAILED |
| `get_mcp_server` no longer inserts into `mcp_cache` | `test_ai_service_read_paths_and_cache` `0 != 1`, FAILED |
| `get_mcp_server` ignores `resp.code == 0` | `test_ai_service_error_paths` `expect_err` FAILED |

A fifth docs guard was checked by reverting `F-NAC-MAINT-008` to `⚪`:
`scripts/compat_check.py` reports three mismatches —
`features.md` Summary **Total**, README Nacos row and README global Total
row (RC=1). Restored version is RC=0. The checker enforces the **Total**
row, not the per-module rows, so B.8 must still be updated by hand.

### 9.4 Validation

`python3 scripts/compat_check.py` RC=0 — **574 feature rows / 1040 T-ID
rows**, Nacos **194 F-IDs / 176 🟢 / 4 🟡 / 11 ⚪ / 3 ⛔ / 91%**, global
**574 / 91%**, `nacos 176/176 anchored`, alignment target 3.3.0 GA.
`cargo fmt --all -- --check`, `py_compile`, `git diff --check`,
`cargo check --workspace --all-targets`,
`cargo clippy -p batata-client -p batata-maintainer-client --all-targets --
-D warnings`, `cargo test -p batata-client --lib` (**361**),
`--test ai_service_test` (**2**), `cargo test -p batata-maintainer-client
--test client_test` (**122**) and `cargo check --tests` in all three Rust
`sdk-tests` workspaces are green.

Release-prep impact: `batata-client` gained `wiremock` as a dev-dependency and
one test file, so `cargo package -p batata-client --no-verify` now packs
**58 files** (was 57); `batata-maintainer-client` stays at 26. The packaged
client source tree was extracted and `cargo check --all-targets` passed with a
local `batata-api` patch, so the published tree still builds. Re-run the full
release recipe in `docs/development.md` before publishing.

No full `--full` regression gate was run: this batch changes only the two
client SDK crates and documentation, not server behaviour or any wire
contract. No commit, push, publish, yank, archive or tag was performed.

### 9.5 Remaining backlog

`F-NAC-MAINT-007` (`AiMaintainerService` delegates + ZIP uploads),
`F-NAC-MAINT-009`, `F-NAC-MAINT-010` (server form wire),
`F-NAC-CSDK-001/002/003/004/005/006/007`, `F-NAC-LOCK-009` (server `RENEW`
+ Raft variant + client watchdog), and test gaps TG-01, TG-02, TG-04, TG-05.

## 10. Implementation batch 3 (2026-11-10) — `F-NAC-MAINT-007`

### 10.1 Source verification before changing anything

The GA baseline was taken from `~/.m2/repository/com/alibaba/nacos/nacos-maintainer-client/3.3.0/nacos-maintainer-client-3.3.0.jar`
(bytecode, not the post-GA local develop snapshot). `javap` confirms
`AiMaintainerService` declares `skill()`, `agentSpec()`, `agent()`, `mcp()`,
`a2a()`, `prompt()` and `pipeline()`; the four sub-service interfaces expose
roughly 90 methods once default overloads are counted. Extracting the path
constants from `SkillMaintainerServiceImpl`, `PromptMaintainerServiceImpl`,
`AgentSpecMaintainerServiceImpl` and `PipelineMaintainerServiceImpl` yields
`/v3/admin/ai/skills*`, `/v3/admin/ai/prompt*`,
`/v3/admin/ai/agentspecs*` and `/v3/admin/ai/pipelines*`.

`crates/batata-server/src/api/v3/admin/ai/route.rs:13-20` already mounts all
four `*_admin_routes()` scopes; the route tables in
`crates/batata-ai/src/api/{skill,prompt,agentspec,pipeline}.rs` cover every
path used below. No new server route was added.

Three wire facts determined the scope:

1. **GET/DELETE are query-only on both sides.** Batata handlers use
   `web::Query<SkillForm>` / `PromptQueryForm` / `AgentSpecForm` /
   `PipelineListForm`; GA `ClientHttpProxy` builds a `Query` for GET/DELETE.
   Field names (`namespaceId`, `skillName`, `promptKey`, `agentSpecName`,
   `version`, `pageNo`, `pageSize`, ...) agree.
2. **ZIP endpoints are multipart on both sides.** GA
   `ClientHttpProxy.executeMultipartPost` writes a part named `file`
   (`SkillMaintainerServiceImpl` bytecode: `// String file`); batata's
   `read_zip_field` reads exactly that part and keeps `namespaceId` /
   `overwrite` in the query. Batata's download endpoints return raw ZIP bytes,
   not a JSON envelope.
3. **POST/PUT lifecycle endpoints are still divergent** (`F-NAC-MAINT-010`):
   GA sends form bodies, batata reads query parameters. They were deliberately
   left out of this batch rather than wrapped against a wire that a GA Java
   client cannot use.

### 10.2 What landed

| Item | Change | Files |
|------|--------|-------|
| `F-NAC-MAINT-007` `⚪` → `🟡` | 25 flat methods: 8 `skill_*`, 8 `prompt_*`, 7 `agentspec_*`, 2 `pipeline_*`. Java delegate objects are represented as flat methods, consistent with the batch 1 `mcp_server_*` and batch 2 `agents_*` facades. | `crates/batata-maintainer-client/src/client.rs` |
| paths | 23 ADMIN constants for skills / prompt / agentspecs / pipelines | `crates/batata-maintainer-client/src/constants.rs` |
| HTTP helpers | `get_bytes_with_query` (raw ZIP + identity query) and `post_multipart_with_query` (multipart `file` part + query), both with the existing auth/failover behaviour | `crates/batata-client/src/http.rs` |
| tests | 6 wiremock cases; `client_test.rs` 122 → **128**. `ZipFilePart` is a custom `Match` that inspects the raw body for `name="file"` and the exact ZIP bytes. | `crates/batata-maintainer-client/tests/client_test.rs` |
| docs | status + summary (`🟡` 4→5, `⚪` 11→10 in Nacos; global `🟡` 9→10, `⚪` 38→37), `F-NAC-MAINT-004` note refreshed, batch 3 paragraph, this section | `docs/compat/nacos/features.md`, `docs/compat/README.md` |

Return values are `serde_json::Value` / `Page<Value>` / `Vec<u8>` / `String` /
`bool`. That is why the row stays `🟡`: typed `SkillMeta`, `PromptMetaInfo`,
`AgentSpec`, `PipelineExecution` DTOs are not modelled yet. Also still open:
the POST/PUT lifecycle, `getAgentSpecAdminDetail`,
`listAgentSpecAdminItems`, prompt label bind/unbind, `publishPrompt`,
`updatePromptMetadata`, GA-shaped sub-service objects, and the MCP
`deleteMcpServerDraft` / labels / status / scope wrappers noted in §8.

### 10.3 Mutant evidence

Six guards were removed one at a time; each turned its test red and all were
restored:

| Mutant | Result |
|--------|--------|
| multipart part renamed `file` → `archive` | `test_skill_zip_uploads` FAILED |
| `post_multipart_with_query` drops `.query(query)` | `test_skill_zip_uploads` FAILED (404) |
| `get_bytes_with_query` drops `.query(query)` | `test_skill_reads_and_download` FAILED (404) |
| `SkillIdentityQuery.version` becomes `#[serde(skip)]` | `test_skill_reads_and_download` FAILED |
| `pipeline_get_detail` uses the list path | `test_skill_delete_and_pipeline_reads` FAILED |
| shared `prompt_get` ignores its `path` argument | `test_prompt_reads_and_delete` FAILED |

`test_ai_resource_error_paths` independently asserts that a 500 becomes an
`Err` for JSON reads, byte downloads and multipart uploads.

### 10.4 Validation and release impact

Validation commands: `python3 scripts/compat_check.py`, `cargo fmt --all --
--check`, `python3 -m py_compile scripts/compat_check.py`, `git diff --check`,
`cargo check --workspace --all-targets`, `cargo clippy -p batata-client -p
batata-maintainer-client --all-targets -- -D warnings`, `cargo test -p
batata-client --lib`, `cargo test -p batata-client --test ai_service_test`,
`cargo test -p batata-maintainer-client --test client_test`, `cargo check
--tests` in all Rust `sdk-tests` workspaces, and `cargo package
--no-verify` for both SDK crates with local registry patches. No `--full`
regression gate was run: this batch changes only the two client SDK crates and
documentation, with no server behaviour or wire-contract change. No commit,
push, publish, yank, archive or tag was performed in this batch.

All checks passed: `compat_check.py` RC=0 (**574 F-ID / 1040 T-ID rows**,
Nacos **194 = 176 🟢 / 5 🟡 / 10 ⚪ / 3 ⛔ / 91%**, global **574 / 91%**,
`nacos 176/176 anchored`, target 3.3.0 GA); `cargo test -p batata-client
--lib` (**361**), `--test ai_service_test` (**2**),
`-p batata-maintainer-client --test client_test` (**128**); clippy
`-D warnings`, `cargo check --workspace --all-targets` and `cargo check
--tests` in all three Rust `sdk-tests` workspaces are green. Both packaged
source trees were extracted and `cargo check --all-targets` passed with local
registry patches.

The package file counts stay **20 / 58 / 26**: batch 3 only edits existing
files in `batata-client` and `batata-maintainer-client`. The full release
recipe in `docs/development.md` still has to be re-run before publishing.

### 10.5 Remaining backlog

`F-NAC-MAINT-009`, `F-NAC-MAINT-010` (server form wire), the unfinished half
of `F-NAC-MAINT-007`, `F-NAC-CSDK-001/002/003/004/005/006/007`,
`F-NAC-LOCK-009` (server `RENEW` + Raft variant + client watchdog), and test
gaps TG-01, TG-02, TG-04, TG-05.

## 11. Implementation batch 4 (2026-11-10) — `F-NAC-MAINT-010`

### 11.1 Source verification and scope correction

GA evidence is the released bytecode in
`~/.m2/repository/com/alibaba/nacos/nacos-maintainer-client/3.3.0/nacos-maintainer-client-3.3.0.jar`.
`javap -c -p` on `ClientHttpProxy.executeSync` shows POST → `postForm`, PUT →
`putForm`, GET/DELETE → query. `AgentMaintainerServiceImpl.executeFormRequest`
and the equivalent MCP service fill a `setParamValue` map, so every
`namespaceId` / `mcpName` / `agentName` / `version` / `scope` / `labels`
arrives in an `application/x-www-form-urlencoded` body. The GA `-sources.jar`
was not present locally, so GA field names were cross-checked against the
local upstream `develop` snapshot (the declared 3.3.0 GA target is unchanged).
Spring `@RequestParam` binds query and form bodies alike, which is why
batata's Rust SDK (query) and the GA Java client (form) both work upstream.

Re-reading batata's handlers **narrowed** the batch 2 registration, which had
been too broad:

| Surface | Pre-batch-4 batata extractor | Affected by the gap? |
|---------|------------------------------|----------------------|
| `crates/batata-ai/src/api/skill.rs`, `prompt.rs`, `agentspec.rs` POST/PUT | `web::Form<T>` | No — already GA-compatible |
| ZIP upload endpoints | query identity + `Multipart` `file` part | No — multipart is a separate contract |
| MCP create/draft specifications | `parse_registration` (form JSON string or JSON body) | No |
| 8 MCP + 7 Agent POST/PUT handlers | `web::Query<T>` only | **Yes** — 400 "is required" for GA |
| MCP `create_draft`, MCP/Agent `labels` | query-only params, JSON-only labels | **Yes** |
| Agent `create_agent` / `update_agent` / `create_draft` / `update_draft` | `web::Json<AgentCard>` | **Yes, but a model gap, not a channel gap** |

### 11.2 What landed

- New `crates/batata-ai/src/api/admin_form.rs`:
  - `AdminParams::from_request(req, body)` parses an urlencoded form or a JSON
    object body (nested values flattened to their JSON text), then the query
    string; **query wins** on duplicate keys, matching
    `crates/batata-naming/src/api/v3/admin/form.rs::merge_form`.
    `multipart/form-data` text fields are merged by field name while file parts
    (`filename=`) are skipped so binary ZIP payloads can never inject
    parameters (extended in §51 for Nacos 3.3.2's multipart skill draft wire).
    Malformed bodies are ignored rather than rejected, leaving the handler's
    own structured 400 in place.
  - `decode<T>()` re-encodes the flat map through `serde_urlencoded`, keeping
    `Option<bool>`, `Option<u64>` and JSON-string fields working exactly as
    with `web::Query<T>`.
  - `labels(body)` accepts the GA `labels` JSON-string form parameter, the
    console's `{"labels": {...}}` object and a bare JSON map.
  - `AdminForm<T>` is a drop-in `FromRequest` replacement with `Deref` and
    `into_inner()`, so handler bodies are unchanged. It consumes the payload
    once and must not be combined with another body extractor.
- `crates/batata-ai/src/api/mcp.rs`: 8 handlers switched from `web::Query` to
  `AdminForm`; `create_draft` and `labels` now resolve `web::Bytes` through
  `AdminParams`. The dead `parse_labels` helper and `McpLabelsQuery.labels`
  were removed; their three unit tests were migrated to `AdminParams`.
- `crates/batata-ai/src/api/agent.rs`: 7 handlers switched to `AdminForm`;
  `labels` now resolves `web::Bytes` through `AdminParams`; the local
  `AgentLabelsForm` was removed.
- `crates/batata-ai/src/api/mod.rs`: registers `pub(crate) mod admin_form`.
- New `crates/batata-server/tests/ai_admin_form_encoding.rs`: mounts the real
  MCP and agent admin scopes under `/v3/admin/ai` (same as the production
  route table) on the embedded `TestStore`, and asserts form-body and
  query-string responses are byte-identical per endpoint. Real success paths
  (draft creation, submit/publish, status, scope, labels, scope) prove the
  equivalence is not two identical failures. A never-existing
  `MISSING_VERSION = "9.9.9"` makes the remaining transitions deterministic
  without state mutation between the two calls.

The four `AgentCard` handlers are deliberately untouched: GA sends flat draft
metadata form fields while batata requires a nested `AgentCard` JSON body.
That is a DTO/semantic difference, so `F-NAC-MAINT-010` stays `🟡`.

### 11.3 Mutant evidence

A throwaway harness backed up and restored each source file in a `finally`
block. A mutant counts as **KILLED** only when the code still compiles and a
test assertion turns red; a compile break is rejected as an invalid mutant.
Final result: **11 / 11 KILLED**.

| Mutant | Guard it attacks | Result |
|--------|------------------|--------|
| M1 drop urlencoded/JSON body params | GA form channel | unit + route FAILED |
| M2 drop query params | batata SDK channel | unit + route FAILED |
| M3 query precedence reversed (body wins) | `merge_form` parity | unit + route FAILED |
| M4 ignore JSON object bodies | console channel | unit + route FAILED |
| M5 ignore the GA `labels` form parameter | labels resolver | unit + route FAILED |
| M6 remove the multipart exclusion | multipart injection guard | unit FAILED |
| M7 MCP `submit_version` back to `web::Query` | MCP wiring | route FAILED |
| M8 Agent `submit_agent` back to `web::Query` | agent wiring | route FAILED |
| M9 ignore the form body in MCP `create_draft` | draft parameter wiring | route FAILED |
| M10 drop resolved labels in the MCP handler | MCP labels wiring | route FAILED |
| M11 drop resolved labels in the Agent handler | agent labels wiring | route FAILED |

The first pass killed only 7/11. The four survivors exposed real guard
weaknesses and were fixed rather than suppressed:

- **M3**: `query_wins_and_body_fills_the_gaps` had no duplicate key, so it
  tested merging, not precedence. A body-side `agentName=from-body` was added.
- **M9**: `create_draft`'s `namespaceId` defaulted to the same value as the
  specification, so dropping the body was unobservable. New route test
  `mcp_create_draft_reads_ga_form_parameters` asserts `overwrite=false` is
  rejected with the domain error and `overwrite=true` succeeds with the draft
  still persisted.
- **M10/M11**: the original mutations were *equivalent* — `labels()` reads
  the merged `labels` parameter first, so passing an empty body changes
  nothing. They were redesigned to drop the resolved labels entirely; the
  agent labels test now asserts the `stable` label is echoed, not just 200.
- The multipart unit test gained a realistic body containing
  `namespaceId=attacker` so removing the exclusion cannot survive by parsing
  binary bytes as an unparseable form.

**Documentation guard (D1–D7)**: reverting the `F-NAC-MAINT-010` status, the
B.8 Summary row, the `features.md` Total row or either README global row must
make `scripts/compat_check.py` return 1. The first pass killed only 4/5: D2 (a
stale per-module Summary row) survived because check 5 recomputed just the
`**Total**` row from F-ID rows. `scripts/compat_check.py` now has **check 5b**
— per-module Summary rows must add up to the Total row — verified clean on all
three inventories. Two extra mutants (a stale Consul `Agent` row and a stale
Apollo `13 legacy webapi` row) confirm the guard is generic, not Nacos-specific.
Final docs result: **7 / 7 KILLED**, restored baseline RC=0. The checker's
docstring and `docs/compat/README.md` were updated to describe check 5b.

### 11.4 Validation

`python3 scripts/compat_check.py` RC=0 (**574 F-ID / 1040 T-ID rows**, Nacos
**194 = 176 🟢 / 6 🟡 / 9 ⚪ / 3 ⛔ / 91%**, global **574 / 91%**,
`nacos 176/176 anchored`, target 3.3.0 GA); `cargo fmt --all -- --check`,
`python3 -m py_compile scripts/compat_check.py` and `git diff --check` RC=0;
`cargo check --workspace --all-targets` RC=0; `cargo clippy -p batata-ai -p
batata-server -p batata-client -p batata-maintainer-client --all-targets --
-D warnings` RC=0.

Targeted tests: `cargo test -p batata-ai --lib` **181**; `cargo test -p
batata-ai --tests` (11 targets, all green); `cargo test -p batata-server
--test ai_admin_form_encoding --test mcp_admin_routes --test
agent_admin_routes --test admin_naming_form_encoding` **7 / 7 / 3 / 5**;
`cargo test -p batata-maintainer-client --tests` **37 + 128**;
`cargo test -p batata-client --tests` **361 + 2 + 11 + 25** (14 upstream E2E
cases remain `#[ignore]`). `cargo check --tests` in all three independent
`sdk-tests` workspaces returned RC=0.

No `--full` regression gate was run: the standing rule is to run it only on
explicit request, and batch 4 changes only AI ADMIN request extraction. The
3.3.0 GA runtime matrix does not exercise AI ADMIN writes at all
(`maintainer-sdk-test` covers config/naming), so the new route-level guards
are the only coverage for this channel. No commit, push, publish, yank,
archive or tag was performed in this batch.

### 11.5 Remaining backlog

The flat-GA-form ↔ nested `AgentCard` **parameter** mapping was completed in
batch 5 (section 12), closing `F-NAC-MAINT-010`; the remaining ARD **model**
semantics moved to `F-NAC-AISRV-001`. Also open: `F-NAC-MAINT-009`, the
unfinished half of `F-NAC-MAINT-007` (POST/PUT lifecycle, typed AI resource
DTOs, GA-shaped sub-service objects, `getAgentSpecAdminDetail` /
`listAgentSpecAdminItems`, prompt label bind/unbind, `publishPrompt`,
`updatePromptMetadata`), `F-NAC-CSDK-001/002/003/004/005/006/007`,
`F-NAC-LOCK-009` (server `RENEW` + Raft variant + client watchdog), the RAD
ability keys and their gRPC handlers, and test gaps TG-01, TG-02, TG-04,
TG-05.

## 12. Server AI ADMIN alignment audit + implementation batch 5 (2026-11-10)

### 12.1 Question: does the **server** also need alignment?

**Yes — but far less than the client SDK backlog suggested.** Batches 1–4 were
mostly SDK work, so the GA AI ADMIN controller surface was re-audited
endpoint-by-endpoint. Source of truth is the GA release commit `b64bc9118`
(`ai/src/main/java/com/alibaba/nacos/ai/controller/`);
`git diff --stat b64bc9118 HEAD -- ai/src/main/java/com/alibaba/nacos/ai/controller/`
is **empty**, so the local post-GA `develop` snapshot `d1b97bc3e` has no AI
controller drift. Batata counts come from each `admin_routes()` scope.

| GA ADMIN controller | Path | GA | batata | Verdict |
|---------------------|------|----|--------|---------|
| `McpAdminController` | `/v3/admin/ai/mcp` | 19 | 19 | paths aligned; batch 4 fixed the parameter channel |
| `AgentAdminController` | `/v3/admin/ai/agents` | 18 | 19 | paths aligned (batata adds `POST ""`), **model diverges** |
| `SkillAdminController` | `/v3/admin/ai/skills` | 20 | 20 | aligned; already uses `web::Form` |
| `PromptAdminController` | `/v3/admin/ai/prompt` | 24 | 24 | aligned; already uses `web::Form` |
| `AgentSpecAdminController` | `/v3/admin/ai/agentspecs` | 18 | 19 | aligned (batata adds `/version/download`) |
| `A2aAdminController` | `/v3/admin/ai/a2a` | 6 | 8 | legacy facade exists in `crates/batata-server/src/api/v3/admin/ai/a2a.rs` |
| `PipelineAdminController` | `/v3/admin/ai/pipelines` | 4 | 2 (+2 deprecated) | **corrected in batch 6**: the two missing reads are 410-gated deprecated endpoints |
| `AiResourceImportAdminController` | `/v3/admin/ai/import` | 4 | 4 | **corrected in batch 6**: implemented in `batata-console`, not `batata-ai` |

**Consequence**: the "remaining half of `F-NAC-MAINT-007`" (POST/PUT resource
lifecycle, labels, biz-tags, scope, online/offline) is a **client SDK facade**
gap, not a server gap — all of those endpoints are already mounted and accept
`web::Form`. Three genuine server gaps are registered as
`F-NAC-AISRV-001..003` in the new `features.md` section B.10.

> **Correction (batch 6, 2026-11-10)**: the counts above for the import and
> pipeline controllers were wrong. The batch 5 grep was limited to
> `crates/batata-ai`, while the importer lives in `crates/batata-console/src/v3/
> ai_import.rs` (4/4 endpoints, 18 route tests, mounted from
> `crates/batata-server/src/api/v3/admin/ai/route.rs`). The two pipeline
> reads are deprecated and disabled by default upstream. Consequently only
> `F-NAC-AISRV-001` is a genuine server gap; see §13.

### 12.2 Source evidence for the Agent model divergence

- GA `AgentMaintainerServiceImpl` (`b64bc9118`) sends `createDraft` as a form
  with `namespaceId`, `agentName`, `version`, `displayName`, `description`,
  `iconUrl`, JSON-encoded `provider` / `tags` / `extensions` /
  `callInterfaces`, `author`, `changeDescription`, `basedOnVersion`;
  `updateAgent` additionally sends `status` and **no** `version`.
- GA `AbstractAgentDraftForm.fillRequest` parses the JSON-valued fields;
  `AgentAdminForm.validate` requires `agentName`, `AgentVersionForm.validate`
  adds `version` for the draft endpoints.
- GA `AgentProvider` is `{name, url}` while batata's A2A
  `AgentCard.provider` is `{organization, url}`. GA `AgentCallInterface`
  carries `protocol`, `protocolVersion`, `descriptorMediaType`,
  `nativeDescriptor`, `endpointSourceOrder` and `endpointSets` — none of which
  has an `AgentCard` counterpart.
- GA `AgentAdminController.createDraft` documents that it "may initialize
  Agent metadata when the Agent is absent". Batata's
  `crates/batata-ai/src/service/a2a_service.rs:884` (`create_agent_draft`)
  calls `existing_resource` and fails with "agent not found"; the new route
  test reproduced this as HTTP 500 before the fixture was changed to register
  the Agent first. This is now part of `F-NAC-AISRV-001`, not a batch-5 fix.

### 12.3 What landed (server-side, batch 5)

`crates/batata-ai/src/api/agent.rs`:

- `AgentWriteForm` models the GA flat admin parameters, `GaAgentProvider`
  handles the `name`/`url` shape, and `AgentWrite` is wire-independent.
- `resolve_agent_write(req, body, require_version)` uses the batch-4
  `AdminParams` merge (urlencoded form / JSON object / query, query wins) and
  chooses between batata's nested `AgentCard` JSON body (`is_json_card`) and
  the flat GA form. All four write handlers (`POST`/`PUT /agents`,
  `POST`/`PUT /agents/draft`) now take `web::Bytes` instead of
  `web::Json<AgentCard>`, so a GA Java client no longer gets 415.
- `agent_card_from_form` maps `agentName` → `name`, `version`,
  `displayName`, `description`, `iconUrl`, JSON `provider` →
  `AgentProvider.organization/url`, JSON `tags` → `Vec<String>`, JSON
  `extensions` → `AgentCard.metadata` (non-string values JSON-encoded), and
  preserves `author` / `changeDescription` / `basedOnVersion` / `status` as
  batata-internal `ga.*` metadata keys. Draft endpoints require `version`;
  `PUT /agents` deliberately does not.
- ARD `callInterfaces` is **rejected fail-closed** with a structured 400
  rather than silently dropped; accepting it would register an agent with no
  usable endpoint. `[]` / `null` are accepted.
- `crates/batata-ai/src/api/admin_form.rs` doc comment now points at the
  separate ARD model gap `F-NAC-AISRV-001`.

`crates/batata-server/tests/ai_admin_form_encoding.rs`: 7 new route tests
(7 → 14) with a real MCP + Agent admin scope and embedded `TestStore`:
mapped-field persistence, nested JSON wire preserved, `PUT /draft` update,
`PUT /agents` without version, `callInterfaces` fail-closed (and not
persisted), identity/version validation + query precedence, and form
`overwrite=false`/`true`. Six unit tests were added to `agent.rs`.

### 12.4 Mutant evidence

`/tmp/batata_mutants_b5.py` — **16/16 KILLED**, all sources restored and both
suites green afterwards. A "kill" requires the mutation to still compile and
make an assertion fail; compile failures are reported separately.

| Mutant | Guard killed |
|--------|--------------|
| M1/M2 `is_json_card` always false / true | dual-wire detection (unit) |
| M3 ignore the form body in `resolve_agent_write` | GA form parameters (unit) |
| M4/M5/M6 drop `displayName` / `provider.name` / `tags` | field mapping (unit) |
| M7/M8 drop `extensions` / `ga.*` metadata | preservation (unit) |
| M9 remove `callInterfaces` fail-closed guard | ARD rejection (unit) |
| M10 remove the version requirement | draft validation (unit) |
| M11 drop `iconUrl` | optional mapping (unit) |
| M12 ignore `overwrite` | route `agent_flat_form_overwrite_is_honoured` |
| M13/M14 draft handlers stop requiring a version | route validation tests |
| M15 query stops winning over the form body | shared `AdminParams` precedence (unit) |
| M16 `json_field` always returns `None` | all JSON-valued fields (unit) |

`/tmp/batata_docs_mutants_b5.py` — **10/10 KILLED**: reverting the
`F-NAC-MAINT-010` status, B.8/B.10 Summary rows, features Total, either README
global row, the README Layout F-ID count, or falsely promoting `AISRV-001` to
`🟢` / `AISRV-003` to `⛔` all make `scripts/compat_check.py` return 1. A
checker-on-checker mutant (disabling check 11's regex) also turns the baseline
red. The first docs run exposed a **new false-green class**: the README Layout
block is prose, so checks 5/6 never saw its `(NNN F-IDs)` annotation. Check 11
now compares those counts with the recomputed inventories; `README.md` and the
checker docstring were updated accordingly.

### 12.5 Validation

`python3 scripts/compat_check.py` RC=0: **577 F-ID / 1040 T-ID rows**, Nacos
**197 = 177 🟢 / 5 🟡 / 12 ⚪ / 3 ⛔ / 90%**, global **577 / 91%**,
`nacos 177/177 anchored`, target 3.3.0 GA. `cargo fmt --all -- --check`,
`python3 -m py_compile scripts/compat_check.py`, `git diff --check`,
`cargo check --workspace --all-targets` and clippy (`-D warnings` on
`batata-ai`, `batata-server`, `batata-client`, `batata-maintainer-client`) all
RC=0. One clippy lint (`useless use of format!` in the new route test) was
fixed before the final run.

Tests: `cargo test -p batata-ai --lib` **187**; `cargo test -p batata-ai
--tests` 7 targets green; `cargo test -p batata-server --test
ai_admin_form_encoding --test mcp_admin_routes --test agent_admin_routes
--test admin_naming_form_encoding` **14 / 7 / 3 / 5**; `cargo test -p
batata-maintainer-client --tests` **37 + 128**; `cargo test -p batata-client
--tests` **361 + 2 + 11 + 25** (14 upstream E2E cases remain `#[ignore]`);
`cargo check --tests` in all three independent `sdk-tests` workspaces RC=0.

No `--full` regression gate was run (standing rule: explicit request only).
The 3.3.0 GA runtime matrix does not exercise AI ADMIN writes, so these
route-level guards are the only coverage of the new channel. No commit, push,
publish, yank, archive or tag was performed.

### 12.6 Remaining backlog

`F-NAC-AISRV-001` (typed ARD DTOs/storage, draft-created metadata, `Page`
responses, RAD runtime endpoints), `F-NAC-AISRV-002` (import controller),
`F-NAC-AISRV-003` (two pipeline reads), the client-side
`F-NAC-MAINT-007` write facade + typed AI resource DTOs,
`F-NAC-MAINT-009`, `F-NAC-CSDK-001/002/003/004/005/006/007`,
`F-NAC-LOCK-009` (server `RENEW` + Raft variant + client watchdog), the RAD
ability keys/handlers, and test gaps TG-01, TG-02, TG-04, TG-05.

## 13. Batch 6 — server audit correction + first-draft Agent initialization (2026-11-10)

### 13.1 The batch 5 server audit was too narrow

Re-reading the whole workspace (not just `crates/batata-ai`) showed two of the
three `F-NAC-AISRV-*` rows were false gaps:

| Row | Batch 5 claim | Source-verified reality |
|-----|---------------|-------------------------|
| `F-NAC-AISRV-002` | `/v3/admin/ai/import` absent (0/4) | `crates/batata-console/src/v3/ai_import.rs::admin_routes()` mounts all four GA endpoints (`/sources`, `/search`, `/validate`, `/execute`); `crates/batata-server/src/api/v3/admin/ai/route.rs` registers it under `/v3/admin/ai`, and `console_routes()` mounts `/v3/console/ai/import`. `crates/batata-server/tests/ai_import_routes.rs` has **18** route tests. The capability was already `F-NAC-ADM-AI-008` (B.7.5). → `⚪` → `🟢` |
| `F-NAC-AISRV-003` | two pipeline reads missing (2/4) | GA `PipelineAdminController.java` marks `GET /{pipelineId}` and the parameterless `GET` `@Deprecated(since = "3.2.1", forRemoval = true)`. Both call `CompatibilityHelper.check`, which throws HTTP **410** with `ErrorCode.API_DEPRECATED` (40000) unless `nacos.core.api.compatibility.enabled=true`; `EnvUtil.getProperty(..., false)` makes that **off by default** (`core/.../CompatibilityHelper.java:29-46`). The two canonical reads are already 🟢 and batata's `pipeline.rs` header documents the deliberate omission. → `⚪` → `⛔` (won't support) |

GA `AiResourceImportProperties` defaults `enabled=true` but the GA distribution
ships **no** `AiResourceImportServiceBuilder` implementations, and the GA
maintainer-client has **no** import methods — this is a console/plugin-facing
surface, which batata already covers. Implementing either false gap would have
duplicated an existing controller or added endpoints upstream refuses to serve.

`F-NAC-AISRV-001` is therefore the only genuine server-side AI gap. The GA
source also refined one of its sub-gaps: `createValidatedDraft`
(`b64bc9118:368-378`) calls `createInitialDraft(toInitialAgent(...), draft)`
when `findMeta` returns null, but `requireInitialDraftContent`
(`b64bc9118:1171-1177`) requires a non-null `callInterfaces` for that first
draft. Batch 5 rejects non-empty `callInterfaces` fail-closed, so full GA Java
first-draft compatibility still needs typed ARD DTOs.

### 13.2 What landed (server-side)

`crates/batata-ai/src/service/a2a_service.rs`:

- `resource_parts` factors the existing resource-row splitting so both the
  existing and the newly created row go through the same decoder.
- `create_initial_draft_resource(namespace, card, "manual")` inserts the
  `ai_resource` metadata row with `meta_status::ENABLE`, `scope::PRIVATE`, the
  card description, a UUID agent id and `manual` registration type in `ext`,
  and a dual-readable `version_info` (`AgentCardVersionInfo` for the legacy A2A
  reader, empty `ResourceVersionInfo` for the lifecycle reader). It re-reads the
  row so the CAS uses the persisted `meta_version`.
- `create_agent_draft` now does find-or-create instead of
  `existing_resource(...)` (which failed with "Agent not found"). This mirrors
  both GA `createValidatedDraft` and the existing
  `mcp_service.rs::create_initial_draft_resource`.

`crates/batata-server/tests/ai_admin_form_encoding.rs` gained 3 route tests
(14 → **17**): first GA flat-form draft with no pre-registered Agent (asserts
the metadata row, `ext`, editing-version index, stored card id and
registration type), first nested-JSON draft, and `overwrite=false`/`true` on an
initialized Agent. The stale macro comment about "batata requires an existing
Agent" was corrected.

### 13.3 Mutant evidence

`/tmp/batata_mutants_b6.py` — **9/9 KILLED**, all sources restored and the
suite green afterwards. A kill requires the mutation to still compile and make
an assertion fail; compile failures are reported separately.

| Mutant | Guard that failed |
|--------|-------------------|
| M1 first draft no longer initializes metadata | all three new route tests |
| M2 initialized resource has no `ext` | id / registration-type assertions |
| M3 initialized resource is `disable` | resource status assertion |
| M4 initialized resource is `PUBLIC` | resource scope assertion |
| M5 initialized resource drops the description | resource description assertion |
| M6 first draft uses an empty registration type | `ext` / stored-card assertions |
| M7 initial version index claims an editing version | first draft returns a domain error |
| M8 initialized resource has an empty agent id | stored card `id` assertion |
| M9 existing-resource branch stops reading the persisted index | batch 5 existing-resource tests |

Documentation mutants (`/tmp/batata_docs_mutants_b6.py`) — **9/9 KILLED**:
reverting either B.10 status, falsely promoting `AISRV-001` to `🟢`, reverting
the B.10 / features Total / README global / README Layout rows, or reverting
the checker's new status-cell parsing all make `scripts/compat_check.py` return
1. The checker fix matters: `row_status` used to scan the whole line, so the
`🟢` quoted inside the `⛔` row's Notes reclassified it as implemented. Check 4
now reads the status from its own table cell (allowing suffixes such as
`🟢 [D]`); all 577 rows still parse. This is the third false-green class closed
in the compat checker (after check 5b and check 11).

### 13.4 Validation

`python3 scripts/compat_check.py` RC=0: **577 F-ID / 1040 T-ID rows**, Nacos
**197 = 178 🟢 / 5 🟡 / 10 ⚪ / 4 ⛔ / 90%**, global
**526 🟢 / 10 🟡 / 37 ⚪ / 4 ⛔ / 91%**, target 3.3.0 GA.
`cargo fmt --all -- --check`, `python3 -m py_compile scripts/compat_check.py`,
`git diff --check`, `cargo check --workspace --all-targets` and clippy
(`-D warnings` on `batata-ai`, `batata-server`, `batata-client`,
`batata-maintainer-client`) all RC=0. Targeted suites: `batata-ai --lib`,
`ai_admin_form_encoding` **17**, `mcp_admin_routes` **7**,
`agent_admin_routes` **3**, `admin_naming_form_encoding` **5**,
`ai_import_routes` **18**, `batata-maintainer-client --tests` and
`batata-client --tests`; all three independent `sdk-tests` workspaces
`cargo check --tests` RC=0.

No `--full` regression gate was run (standing rule: explicit request only).
No commit, push, publish, yank, archive or tag was performed.

### 13.5 Remaining backlog

`F-NAC-AISRV-001` (typed ARD DTOs/storage, GA first-draft `callInterfaces`,
`Page` responses, RAD runtime endpoints), the client-side `F-NAC-MAINT-007`
write facade + typed AI resource DTOs, `F-NAC-MAINT-009`,
`F-NAC-CSDK-001/002/003/004/005/006/007`, `F-NAC-LOCK-009` (server `RENEW` +
Raft variant + client watchdog), RAD ability keys/handlers, and test gaps
TG-01, TG-02, TG-04, TG-05.

## 14. Implementation batch 7 (2026-11-10) — `F-NAC-MAINT-007` write facade

### 14.1 Source verification before changing anything

The GA baseline is `~/.m2/repository/com/alibaba/nacos/nacos-maintainer-client/3.3.0/nacos-maintainer-client-3.3.0.jar`
(by bytecode via `javap`), cross-checked against the local develop checkout.
`git diff --stat b64bc9118..HEAD -- maintainer-client/src/main/java/com/alibaba/nacos/maintainer/client/ai/`
shows **exactly one** changed AI client file, `A2aMaintainerServiceImpl.java`
(plus two config files); `SkillMaintainerServiceImpl`,
`PromptMaintainerServiceImpl`, `AgentSpecMaintainerServiceImpl`,
`PipelineMaintainerServiceImpl`, `McpMaintainerServiceImpl` and their
interfaces are GA-identical in the local snapshot. MCP method names were
re-verified against the released jar (`javap
com.alibaba.nacos.maintainer.client.ai.McpMaintainerService`), which declares
`deleteMcpServerDraft`, `updateMcpServerLabels`, `updateMcpServerStatus` and
`updateMcpServerScope`.

Three wire facts determined the scope:

1. **The batch-3 comment was stale.** `crates/batata-maintainer-client/src/client.rs`
   still said the AI POST/PUT lifecycle was unwrappable because "GA sends them
   as form bodies while batata reads query parameters". Reading
   `crates/batata-ai/src/api/{skill,prompt,agentspec}.rs` shows every write
   handler uses `web::Form<...>`; `mcp.rs` uses `AdminForm<T>` /
   `AdminParams`. Those handlers have always accepted GA's `postForm` /
   `putForm`. `F-NAC-MAINT-010` (batches 4 + 5) removed the last query-only
   MCP/Agent handlers, so the wire is now aligned end-to-end.
2. **DELETE is query, POST/PUT is form.** GA `ClientHttpProxy.executeSync`
   builds a `Query` for GET/DELETE and a form body for POST/PUT. Batata's
   `delete_draft` / `unbind_label` handlers use `web::Query`, matching it.
   The new `ai_write_ok` helper therefore dispatches on `AiWriteVerb`.
3. **Two backlog items were not what they seemed.** GA
   `getAgentSpecAdminDetail` is `GET /v3/admin/ai/agentspecs` with
   `namespaceId` + `agentSpecName` — batch 3's `agentspec_get_detail` is
   exactly that call, so it was a **false gap**. `listAgentSpecAdminItems`
   reuses `GET /v3/admin/ai/agentspecs/list` but adds `orderBy`, `owner` and
   `scope`; `agentspec_list` did not forward them, so that one is real.

GA-only optional parameters (`commitMsg`, `updateLatestLabel`, prompt
`basedOnVersion` / `targetVersion` / `bizTags`) are forwarded on the wire but
are not honoured by batata's handlers (some are absent from the form structs,
others are declared but never consumed). Serde ignores unknown fields, so the
calls still work; the semantic divergence is recorded in the
`F-NAC-MAINT-007` row rather than claimed as parity. For the prompt first
draft the client sends **both** `targetVersion` (GA) and `version` (batata),
so one call works against either server.

> **Batch 9 correction (§16)**: this paragraph was too broad. GA itself
> ignores `updateLatestLabel` on ADMIN, Skill/AgentSpec `basedOnVersion` and
> the dedicated `bizTags` endpoints are already consumed by batata, and
> `targetVersion` is covered by the dual alias above. Only Skill `commitMsg`
> and Prompt draft `basedOnVersion`/`bizTags` remain real server-side gaps.

### 14.2 What landed

| Item | Change | Files |
|------|--------|-------|
| paths | 35 ADMIN constants: 10 skill, 11 prompt, 10 agentspec, 4 MCP (draft, submit/publish/force-publish/redraft, labels, biz-tags, scope, online/offline, legacy `/label`, `/labels`, `/description`, `/status`) | `crates/batata-maintainer-client/src/constants.rs` |
| write facade | 42 flat methods: 11 `skill_*`, 15 `prompt_*`, 12 `agentspec_*`, 4 `mcp_server_*`; four shared write-form structs with `skip_serializing_if = "Option::is_none"`, plus `ai_write_ok` / `ai_write_version` helpers | `crates/batata-maintainer-client/src/client.rs` |
| stale comment | the AI facade header now documents the four wire shapes (query / form / multipart / raw bytes) instead of claiming POST/PUT divergence | `crates/batata-maintainer-client/src/client.rs` |
| tests | 6 new wiremock cases (128 → **134**): four lifecycle suites with exact `FormFields` equality on every urlencoded body, a failure-code case and a POST/PUT/DELETE error-path case; `FormFields` decodes percent-encoded fields into a `HashMap` and compares the whole map, so a missing, extra or renamed field fails the match | `crates/batata-maintainer-client/tests/client_test.rs` |
| docs | `F-NAC-MAINT-004/007` notes, Summary note, README gap row + batch 7 paragraph, this section | `docs/compat/nacos/features.md`, `docs/compat/README.md` |

`F-NAC-MAINT-007` stays `🟡`: the only remaining client-side item is typed
AI resource DTOs (`SkillMeta`, `SkillSummary`, `PromptMetaInfo`,
`PromptVersionInfo`, `AgentSpec*`, `PipelineExecution`). GA delegate objects
remain represented by flat methods, consistent with batches 1–3. No F-ID or
status total changed. No server code was touched in this batch.

### 14.3 Mutant evidence

Fifteen single-point code mutants were applied one at a time; each had to
compile and turn the wiremock suite red, then was restored:

| Mutant | Result |
|--------|--------|
| `AiWriteVerb::Post` uses `put_form` / `Put` uses `post_form` / `Delete` uses `get_with_query` | 3 × FAILED |
| `ai_write_ok` returns `true` regardless of the envelope code | `test_ai_write_failure_code_is_false` FAILED |
| `ai_write_version` uses `post_json` instead of `post_form` | FAILED |
| prompt first draft drops the batata `version` alias | FAILED |
| skill / prompt / agentspec online↔offline paths swapped | 3 × FAILED |
| `SkillWriteForm` / `McpWriteForm` / `AgentSpecAdminListQuery` switch to `snake_case` | 3 × FAILED |
| `AI_SKILLS_FORCE_PUBLISH` points at `/publish` | FAILED |
| MCP labels use `put_json` | FAILED |
| MCP status drops `enabled` | FAILED |

Two first-round survivors exposed weak guards and were fixed rather than
suppressed: the prompt online/offline mocks had **identical** expected form
fields, so a path swap was unobservable (the two cases now use distinct
versions `1.1.0` / `1.0.0`); and removing `skip_serializing_if` from an
`Option` is an equivalent mutant because `serde_urlencoded` already omits
`None` (replaced with a mutant that drops the MCP `enabled` parameter).
Final result: **15/15 KILLED**. Eight documentation mutants were also applied
(the Summary Total row, the B.10 module row, a false `🟡` → `🟢` promotion of
`F-NAC-MAINT-007`, the README global Nacos row, the README Layout F-ID count,
a dangling F-ID reference, the alignment target, and a dead path link); all
were caught by `scripts/compat_check.py` (**8/8 KILLED**).

### 14.4 Validation and release impact

Validation commands: `cargo fmt --all`, `python3 scripts/compat_check.py`,
`python3 -m py_compile scripts/compat_check.py`, `git diff --check`,
`cargo check --workspace --all-targets`, clippy `-D warnings` on
`batata-client` / `batata-maintainer-client`, the full
`batata-maintainer-client --test client_test` suite (**134**), and
`cargo check --tests` in all three independent Rust `sdk-tests` workspaces.
No `--full` regression gate was run: this batch changes only the maintainer
client crate and compatibility documentation, with no server behaviour or
wire-contract change. Baseline `compat_check.py` output: **577 F-ID / 1040
T-ID rows**, Nacos **178/178 anchored**, target **3.3.0 GA**, RC=0 — no
Summary, global table or Layout count changed in this batch. No commit, push,
publish, yank, archive or tag was performed.

Package file counts stay **20 / 58 / 26**: batch 7 edits existing files in
`batata-maintainer-client` and `docs/compat` only. The full release recipe in
`docs/development.md` still has to be re-run before publishing.

### 14.5 Remaining backlog

`F-NAC-MAINT-007` GA `/skills/upload` `targetVersion` / `uploadAction` /
`autoPublishIfNew` only — the Skill ADMIN `commitMsg` and Prompt draft
`basedOnVersion` / `bizTags` items were closed by batch 10 (see §17),
`F-NAC-AISRV-001` (typed ARD DTOs /
storage, GA first-draft `callInterfaces`, `Page` responses, RAD runtime
endpoints), `F-NAC-MAINT-008` (legacy A2A facade + GA-only agent methods),
`F-NAC-MAINT-009`, `F-NAC-CSDK-001/002/003/004/005/006/007`,
`F-NAC-LOCK-009` (server `RENEW` + Raft variant + client watchdog), RAD
ability keys/handlers, and test gaps TG-01, TG-02, TG-04, TG-05.

## 15. Implementation batch 8 — typed AI resource DTOs (`F-NAC-MAINT-007`)

### 15.1 GA source verification

`b64bc9118..HEAD` in the local Nacos checkout changes only four files under
`api/src/main/java/com/alibaba/nacos/api/ai/model/` (`a2a/AgentCard`,
`a2a/AgentSkill`, `a2a/SecurityRequirement`, `a2a/StringList`) and one
maintainer-client file (`ai/A2aMaintainerServiceImpl`). The Skill, Prompt,
AgentSpec and Pipeline models — and all four maintainer-client AI service
implementations — are **GA-stable**, so the local snapshot is a valid 3.3.0 GA
reference for the DTO shapes.

The GA read methods map one-to-one onto batata's flat facades:
`getSkillMeta` → `SkillMeta`, `getSkillVersionDetail` → `Skill`,
`listSkills` → `Page<SkillSummary>`, `precheckUploadSkillFromZip` →
`List<SkillUploadPrecheckResult>`, `batchUploadSkillsFromZip` →
`BatchUploadResult`, `listPrompts` → `Page<PromptMetaSummary>`,
`listPromptVersions` → `Page<PromptVersionSummary>`, `getPromptMeta` /
`getPromptGovernanceDetail` → `PromptMetaInfo`, `getVersionDetail` /
`queryPromptDetail` → `PromptVersionInfo`, `getAgentSpecAdminDetail` →
`AgentSpecMeta`, `getAgentSpecVersionDetail` / `getAgentSpecVersionMeta` →
`AgentSpec`, `listAgentSpecs` → `Page<AgentSpecBasicInfo>`,
`listAgentSpecAdminItems` → `Page<AgentSpecSummary>`, and
`getPipelineDetail` / `listPipelineExecutions` → `PipelineExecution` /
`Page<PipelineExecution>`. `PipelineMaintainerService` exposes `JsonNode` to
callers, but its implementation already decodes typed
`Result<PipelineExecution>` / `Result<Page<PipelineExecution>>`.

Batch 7's false-gap correction is confirmed: GA `getAgentSpecDetail` is a
client-side composite (`getAgentSpecAdminDetail` then a version lookup), while
`getAgentSpecAdminDetail` is the single `GET /v3/admin/ai/agentspecs` already
wrapped by `agentspec_get_detail`.

### 15.2 Implementation (client crate only, zero server changes)

- New `crates/batata-maintainer-client/src/model/ai_resource.rs`: **24**
  public DTOs covering Skill, Prompt, AgentSpec and Pipeline reads plus ZIP
  upload results, re-exported from `model/mod.rs`. Each DTO declares
  `#[serde(rename_all = "camelCase", default)]`, types the fields shared by GA
  and batata, and keeps every other wire field in
  `#[serde(flatten)] extra: AiExtra`. GA-only and batata-only fields are both
  typed (for example `commitMsg` plus `description` on version summaries,
  `title` plus `name` on pipeline checkpoints), so either response decodes.
- Collection fields use a `null_to_default` deserializer: Jackson may emit a
  `null` list/map where batata omits it, and both now decode to an empty
  collection.
- `client.rs`: **18** public read facades and **2** shared helpers (20
  signatures) retyped from
  `serde_json::Value` / `Page<Value>` / `Vec<Value>` to the GA DTOs. The shared
  `prompt_get` / `agentspec_get` helpers are now generic over
  `T: DeserializeOwned`, with an explicit turbofish at each of the 7 call
  sites so metadata and version endpoints keep their distinct DTOs.
- No server endpoint, route, form or constant changed. Package layout gains
  one source file; the published crate's file count changes from 26 to 27.

### 15.3 Guards

- **7** serde unit tests cover GA-shaped and batata-shaped payloads, camelCase
  keys, the `type` alias on resource DTOs, null/absent collections, both
  prompt version shapes, nested version/resource/checkpoint DTOs and `extra`
  preservation.
- The existing **134** wiremock cases were updated to assert typed fields plus
  `extra`. Type-discriminating assertions check that a typed wire key must not
  leak into `extra`, which catches a wrong DTO being chosen by a facade.
- **15/15 code mutants KILLED, all with a red assertion (none merely fails to
  compile)**: camelCase removal, both `flatten` removals, `type` alias removal,
  null-tolerance removal/weakening, five wire-key renames, two DTO swaps on
  shared helpers and two `Page<T>` swaps. Two first-round mutants were compile
  only (return type changed without the helper turbofish) and were redesigned
  to compile and fail an assertion.

### 15.4 Status

`F-NAC-MAINT-007` **stays 🟡**. The client-side typed DTO gap is closed, but
some GA-only optional fields are still not consumed by batata's `web::Form`
handlers — a server-side semantic divergence, deliberately not claimed as
parity. **Batch 9 narrowed this claim**: `updateLatestLabel` is GA-ignored and
`basedOnVersion` / `bizTags` are consumed where GA binds them; the open items
are Skill `commitMsg` and Prompt draft `basedOnVersion` / `bizTags` (§16).
No F-ID row was added or promoted, so the global totals
(577 / 526🟢 / 10🟡 / 37⚪ / 4⛔ / 91%) and the Nacos split
(197 = 178🟢 / 5🟡 / 10⚪ / 4⛔ / 90%) are unchanged.

### 15.5 Validation and no-ops

`cargo fmt --all`, `cargo test -p batata-maintainer-client` (lib 44 +
134 wiremock), `cargo check --workspace --all-targets`, clippy `-D warnings`,
`scripts/compat_check.py`, `git diff --check` and `python3 -m py_compile`
are green, as are `cargo check --tests` in all three independent
`sdk-tests/*` workspaces. `cargo package --list` now reports **20 / 58 / 27**
files (the new `model/ai_resource.rs` adds one file to
`batata-maintainer-client`). **No** `--full` matrix, commit, push, publish,
yank, archive or tag was performed.

## 16. Implementation batch 9 — source audit of the batch 8 residual claim (`F-NAC-MAINT-007`)

### 16.1 Method

Batch 8 closed the client-side typed DTO gap but recorded the remaining
divergence as "GA-only optional fields (`commitMsg` / `updateLatestLabel` /
`basedOnVersion` / `bizTags`) are forwarded but ignored by batata's form
handlers". Batch 9 re-read the GA sources instead of trusting that summary.

The local Nacos checkout (`d1b97bc3e`) has **zero** post-GA drift in
`ai/src/main/java/com/alibaba/nacos/ai/controller/` and `.../form/`
(`git diff --stat b64bc9118..HEAD`); the only AI drift in
`maintainer-client/.../ai/` is `A2aMaintainerServiceImpl.java`. Those trees
are therefore valid GA truth here. Both GA **form binding** and GA **service
consumption** were checked, because a bound-but-ignored parameter is not a
gap.

### 16.2 Field-by-field verdict

| Field | GA ADMIN binding + consumption | batata | Verdict |
|---|---|---|---|
| `updateLatestLabel` | Bound on `SkillPublishForm.java:45`, `PromptVersionPublishForm.java:45`, `AgentSpecPublishForm.java:45` but documented as an "ignored update latest label flag"; `SkillOperationService.java:264`, `PromptOperationService.java:107`, `AgentSpecOperationService.java:262` say "retained for compatibility and ignored; latest is server-managed". Maintainer-client javadocs (`SkillMaintainerService.java:476`, `PromptMaintainerService.java:214`, `AgentSpecMaintainerService.java:332`) say "ignored by server" | Not bound, not acted on | **False gap** — ignoring it is correct alignment |
| `basedOnVersion` | Bound on `SkillDraftCreateForm.java:39`, `AgentSpecDraftCreateForm.java:36`, `PromptDraftCreateForm.java:39`; drives the fork path | Skill/AgentSpec bound in `crates/batata-common/src/model/ai/skill.rs:334` / `agentspec.rs:304` and consumed by `skill_service.rs:752-758` / `agentspec_service.rs:573-583`. **Absent** from `crates/batata-ai/src/api/prompt.rs::PromptDraftCreateForm` (744-762) | **Aligned for Skill/AgentSpec; real gap for Prompt `POST /prompt/draft`** |
| `bizTags` | Bound on `PromptDraftCreateForm.java:51`, `PromptPublishForm.java:60`, `PromptMetadataForm.java:41`, `PromptListForm.java:54` and the dedicated `SkillBizTagsUpdateForm` / `AgentSpecBizTagsUpdateForm`; **not** bound on Skill/AgentSpec draft forms | Prompt bound + consumed (`api/prompt.rs:38,42,829`; `service/prompt/mod.rs:282-288`), except on `PromptDraftCreateForm`. Dedicated update endpoints exist for all three resources (`api/skill.rs:831`, `api/agentspec.rs:818`, `api/prompt.rs:1205`) | **Aligned except Prompt `POST /prompt/draft`** |
| `commitMsg` | Bound and stored as the version description (`versionDesc`) on `SkillDraftCreateForm.java:43`, `SkillUpdateForm.java:36`, `SkillAdminController.java:201` (ZIP upload), `PromptDraftCreateForm.java:47`, `PromptDraftUpdateForm.java:40`, `PromptPublishForm.java:50`; consumed by `SkillOperationServiceImpl.java:1246,1306` and `PromptOperationServiceImpl.java:160,261`. GA AgentSpec has no `commitMsg` at all | Prompt bound + consumed (`api/prompt.rs:38,759,777`). Skill **absent** from `SkillDraftCreateForm` / `SkillUpdateForm` (`crates/batata-common/src/model/ai/skill.rs:327-362`) and `SkillUploadQuery` (`crates/batata-ai/src/api/skill.rs:1069-1076`) | **Real gap for Skill ADMIN `POST/PUT /skills/draft` and `POST /skills/upload`** |

**Batch 10 correction**: the `commitMsg` row above says "Prompt bound +
consumed (`api/prompt.rs:38,759,777`)", but those were *declarations*, not
call sites. `PromptDraftCreateForm.commit_msg` (line 759) was never forwarded
by `POST /prompt/draft`; only `PromptDraftUpdateForm` (777) and
`PromptPublishForm` (38) were consumed. Batch 10 wired create-draft's
`commitMsg` into both `AiResourceVersionInfo.description` and `PromptStorage`
and added a route assertion for it. The declaration-vs-consumption check is
the mirror image of the batch 5 lesson (an unchecked box is not proof of a
missing feature): a checked box is not proof of a wired field.

### 16.3 Corrected residual gap

`F-NAC-MAINT-007` stays 🟡, but the open items are now exactly:

1. **Skill ADMIN `commitMsg`** — `POST /v3/admin/ai/skills/draft`,
   `PUT /v3/admin/ai/skills/draft`, `POST /v3/admin/ai/skills/upload`. GA
   writes it into the version record description; batata's three form structs
   have no `commit_msg`, so serde silently drops it.
2. **Prompt ADMIN draft fork metadata** — `POST /v3/admin/ai/prompt/draft`
   ignores `basedOnVersion` (fork from an existing version) and `bizTags`.
   `targetVersion` is **not** a gap: batch 7 sends both GA's `targetVersion`
   and batata's `version` for the first draft.

Everything else in the batch 8 claim was over-registered. `F-NAC-MAINT-007`
is now a **server-side consumption** item; no client SDK work remains. It was
not moved into B.10 in this batch because that would change the
machine-checked F-ID / Summary totals without any implementation evidence.

### 16.4 Docs changes and status

Corrected `docs/compat/nacos/features.md` (MAINT-007 row + batch 8 Summary
note), `docs/compat/README.md` (gap row, batch 7/8 narratives, new batch 9
paragraph) and this report (§14 note, §14.5 backlog, §15.4 status). **No row
status, F-ID count, T-ID count or Summary total changed**: 577 F / 1040 T-ID,
Nacos 197 = 178🟢 / 5🟡 / 10⚪ / 4⛔, global 526🟢 / 10🟡 / 37⚪ / 4⛔.
`scripts/compat_check.py` stays green.

### 16.5 Proposed implementation (not executed — needs confirmation)

Closing the two gaps is a **server-side semantic change**, not a client fix:

1. Add `commit_msg: Option<String>` to `SkillDraftCreateForm`,
   `SkillUpdateForm` and `SkillUploadQuery`; thread it through
   `SkillService::create_draft` / `update_draft` (trait in
   `crates/batata-common/src/traits/ai.rs`, impl in
   `crates/batata-ai/src/service/skill_service.rs`) and the ZIP upload path;
   write it to `AiResourceVersionInfo.description`, mirroring GA
   `versionDesc`. Behaviour when the field is absent must stay unchanged.
2. Add `based_on_version` / `biz_tags` to `PromptDraftCreateForm` and thread
   them into `PromptOperationService::create_draft` — fork storage from the
   base version and call `ai_resource_update_biz_tags` when tags are present.
3. Route-level tests for the form and query/multipart channels, exact wire
   keys, success and error paths; mutant-check every new guard; re-run the
   baseline gates.

Because step 1 changes a public trait signature and the meaning of the version
`description` column, it is held for explicit confirmation. No `--full`
matrix, commit, push, publish, yank, archive or tag was performed in batch 9.

## 17. Implementation batch 10 — GA ADMIN field consumption (`F-NAC-MAINT-007`)

### 17.1 Method and GA sources

Batch 9 registered exactly two server-side gaps. Batch 10 re-read the GA
sources before implementing, including both **form binding** and **service
consumption**, because §16.2 had made the opposite mistake for `commitMsg`
(a declaration counted as a call site).

* `SkillAdminController.java:196-217,277-295` binds `commitMsg` on
  `POST /skills/upload`, `POST /skills/draft` and `PUT /skills/draft`.
* `AiResourceManager.insertVersionRow(..., String description, ...)`
  (line 647-666) and `SkillOperationServiceImpl.java:1246,1668` write it into
  the version row's `desc` column (`versionDesc`).
* `PromptAdminController.java:185-191` forwards `basedOnVersion`,
  `targetVersion`, `template`, `variables`, `commitMsg`, `description` and
  `bizTags`; `PromptOperationServiceImpl.java:131-232` forks the base
  template/variables, bumps the base patch version and initializes a brand-new
  prompt's metadata; `updateDraft` (235-261) writes `commitMsg` as the version
  description.
* `ClientHttpProxy.executeMultipartPost` (line 264) puts every scalar upload
  parameter in the **query string** and only the file in the multipart body, so
  `commitMsg` belongs in `SkillUploadQuery`, not in a multipart text field.
* `git diff --stat b64bc9118..HEAD` still shows zero post-GA drift in
  `ai/.../controller/`, `ai/.../form/` and the AI maintainer client except
  `A2aMaintainerServiceImpl.java`.

### 17.2 Implementation

| Area | Change |
|---|---|
| Skill forms | `SkillDraftCreateForm` / `SkillUpdateForm` (`crates/batata-common/src/model/ai/skill.rs`) gain `commit_msg`; `SkillUploadQuery` (`crates/batata-ai/src/api/skill.rs`) gains `commit_msg`. All use camelCase → `commitMsg`. |
| Skill service | `SkillService::{upload_skill,create_draft,update_draft}` (`crates/batata-common/src/traits/ai.rs`) take `commit_msg: Option<&str>`; `SkillOperationService` forwards it to `AiResourceVersionInfo.description` via `version_description()` and to `ai_resource_version_update_storage`. `batch_upload_from_zip` passes `None`; the console handlers pass their own form value. Absent field → skill-card / ZIP description, exactly as before. |
| Skill handlers | `POST/PUT /skills/draft` move from `web::Form` to `AdminForm<T>` (query + form + JSON object, query precedence); the ZIP upload reads `commitMsg` from the query. |
| Prompt ADMIN | `PromptDraftCreateForm` gains `targetVersion`, `basedOnVersion`, `bizTags`; `create_draft` moves to `AdminForm` and calls the new `PromptOperationService::create_draft_with_options`. `targetVersion` wins over batata's `version`; `basedOnVersion` forks the stored template/variables and bumps the patch; `bizTags` initializes brand-new metadata via `ai_resource_update_biz_tags`; `commitMsg` reaches both the version description and `PromptStorage.commit_msg`. |
| Prompt facade | The historical `create_draft` and the `PromptService` trait are unchanged: they delegate with `None` GA-only fields, so the console route and `tests/prompt_persistence.rs` keep their contract. |

This closes a **third, previously unregistered gap**: §16.2 counted
`api/prompt.rs:759` as "Prompt bound + consumed", but `PromptDraftCreateForm`
only declared `commit_msg`; the create-draft handler never forwarded it. The
§16.2 correction note records that.

### 17.3 Guards

13 new route tests on the real mounted `/v3/admin/ai` scope:

* `crates/batata-server/tests/skill_admin_routes.rs` (7) — form channel,
  query channel, absent-field baseline, update form + query channels, ZIP
  upload query channel and its absent-field baseline. Each asserts the stored
  `ai_resource_version.description`, not just the HTTP status.
* `crates/batata-server/tests/prompt_admin_routes.rs` (+6, now 12) — GA form
  and query channels, `targetVersion` alias precedence, fork copies the base
  template and creates `1.0.1`, unknown base version 400 naming the missing
  version, and the absent-field baseline.

`/tmp/b10_mutants.py` **19/19 KILLED**, all compile-safe and assertion-red:
`version_description`, all three handler forwards, the `commitMsg` wire key,
both dual-channel extractors, the version-row description override, all four
Prompt handler forwards, `targetVersion` precedence, the fork template and
patch bump, `bizTags` serialization, the missing-base guard,
`PromptStorage.commit_msg` and the Prompt version description. Two initially
weak designs were fixed rather than accepted: an ambiguous anchor (three
`form.commit_msg` call sites) and a mutant whose fallback error message still
satisfied a generic 400 assertion — the test now asserts the error names the
missing base version.

### 17.4 Status and newly registered residual

`F-NAC-MAINT-007` **stays 🟡**; no row status, F-ID, T-ID or Summary total
changed (577 F / 1040 T-ID, Nacos 197 = 178🟢 / 5🟡 / 10⚪ / 4⛔, global
526🟢 / 10🟡 / 37⚪ / 4⛔). Promoting it would be a false green: a further GA
re-read of `SkillAdminController.java:196-205` and
`SkillOperationServiceImpl.java:200-211,399-435` found three upload parameters
that GA binds **and consumes** but batata's `SkillUploadQuery` does not expose:

* `targetVersion` — explicit upload version override;
* `uploadAction` — selects create-draft / overwrite-draft / delete-and-create;
* `autoPublishIfNew` — force-publishes the first uploaded version.

These are registered as the remaining `F-NAC-MAINT-007` item, not silently
dropped. `setAsLatest` was checked and is **not** a gap: GA binds it on
`SkillUpdateForm.java` but never passes it to `updateDraft`.

### 17.5 Validation and no-ops

`cargo fmt --all -- --check`, `git diff --check`, `py_compile`,
`scripts/compat_check.py`, `cargo check --workspace --all-targets`, workspace
clippy `-D warnings` and `cargo test --workspace --exclude
batata-integration-tests` (**130 green result lines**) all pass; three separate
`sdk-tests/*` workspaces `cargo check --tests` pass; `cargo package --list`
still reports **20 / 58 / 27** files. The one red crate in an unfiltered
`cargo test --workspace` is `batata-integration-tests`, which requires a live
server on `127.0.0.1:8081` (all 145 failures are `error sending request`); it
is an environmental gate, not a regression, and is intentionally excluded from
the unit tier. `/tmp/b10_docs_mutants.py` guards the docs evidence. No
`--full` matrix, commit, push, publish, yank, archive or tag was performed.

## 18. Implementation batch 11 — GA `/skills/upload` action + auto-publish (`F-NAC-MAINT-007` → 🟢)

### 18.1 Method and GA sources

Batch 10 (§17.4) registered three upload params as the final `F-NAC-MAINT-007`
residual. Batch 11 re-read the GA sources to pin the exact contract before
implementing:

* `SkillAdminController.java:192-219` `POST /upload` binds `@RequestParam`
  `namespaceId`, `overwrite` (default false), `targetVersion`, `commitMsg` (done
  in batch 10), `uploadAction`, `autoPublishIfNew` (default false), `file`.
  `POST /upload/batch` (lines 250-275) binds only `namespaceId` / `overwrite` /
  `file` — so the batch path does **not** accept the three new params, and
  batata's `skill_batch_upload` / `agentspec_upload_from_zip` are intentionally
  left untouched.
* `SkillOperationServiceImpl.uploadSkillFromZip` (lines 200-211) forwards the
  params to `doUploadSingleSkill` (lines 399-435).
* `doUploadSingleSkill` semantics: blank `uploadAction` →
  `overwrite ? overwriteUploadedSkill(requireEditingDraft=false) :
  createUploadedSkillDraft`; `CREATE_DRAFT` → `createUploadedSkillDraft`;
  `OVERWRITE_DRAFT` / `DELETE_DRAFT_AND_CREATE` →
  `overwriteUploadedSkill(requireEditingDraft=true)`; any other value →
  `PARAMETER_VALIDATE_ERROR` "Unsupported uploadAction: ..."; `autoPublishIfNew`
  → `forcePublish(namespaceId, name, targetVersion, true)` **only when
  `meta == null`** (brand-new skill).
* `SkillUploadPrecheckResult.java:40-44` defines the action constants:
  `ACTION_CREATE_DRAFT="CREATE_DRAFT"`,
  `ACTION_OVERWRITE_DRAFT="OVERWRITE_DRAFT"`,
  `ACTION_DELETE_DRAFT_AND_CREATE="DELETE_DRAFT_AND_CREATE"`.
* `overwriteUploadedSkill(requireEditingDraft)` (lines 537-575): with
  `requireEditingDraft=true` and no editing draft, GA throws `RESOURCE_CONFLICT`
  "No editing draft to overwrite" (covers both `meta == null` and `meta exists
  but no editing version`).

### 18.2 Implementation

| Area | Change |
|---|---|
| ADMIN query | `SkillUploadQuery` (`crates/batata-ai/src/api/skill.rs`) gains `target_version`, `upload_action`, `auto_publish_if_new` (camelCase). |
| Console query | `ConsoleSkillUploadQuery` (`crates/batata-console/src/v3/ai_skill.rs`) gains the same three fields. |
| Trait | `SkillService::upload_skill` (`crates/batata-common/src/traits/ai.rs`) gains `target_version: Option<&str>`, `upload_action: Option<&str>`, `auto_publish_if_new: bool`; `#[allow(clippy::too_many_arguments)]`. |
| Service | `SkillOperationService::upload_skill` (`crates/batata-ai/src/service/skill_service.rs`) implements the GA branch table verbatim; `target_version` overrides auto-bump; `batch_upload_from_zip` forwards `None/None/false` (GA batch semantics). |
| SDK | `AiUploadQuery` (`crates/batata-maintainer-client/src/client.rs`) gains the three fields + `commit_msg` with `skip_serializing_if`; `skill_upload_from_zip` exposes them; `skill_batch_upload` / `agentspec_upload_from_zip` keep the faithful 3-arg wire. |
| Callers | `api/skill.rs`, `console/ai_skill.rs` handlers and `tests/client_test.rs` (lines 3047, 3375) updated; wiremock query matchers unaffected (skipped params emit nothing). |

### 18.3 Guards

6 new route tests in `crates/batata-server/tests/skill_admin_routes.rs`:

* `upload_target_version_override` — explicit `targetVersion=2.3.4` pins the
  draft version and suppresses the auto-bumped `0.0.1`.
* `upload_action_overwrite_draft` — `OVERWRITE_DRAFT` on an existing editing
  draft deletes it and creates the next patch.
* `upload_action_create_draft_rejects_existing` — `CREATE_DRAFT` with a working
  version present returns 400 naming the conflict.
* `upload_action_unsupported_is_rejected` — `BOGUS_ACTION` → 400
  "Unsupported uploadAction".
* `upload_auto_publish_if_new_publishes` — `autoPublishIfNew=true` on a
  brand-new skill moves the version to `online`.
* `upload_auto_publish_if_new_keeps_draft` — `autoPublishIfNew=false` leaves it
  as `draft`.

`/tmp/b11_mutants.py` **4/4 KILLED**, all compile-safe and assertion-red:
dropping the `target_version` branch, treating an unsupported action as blank,
inverting the `autoPublishIfNew` guard, and dropping the editing-version check
in the `CREATE_DRAFT` guard — each turns its targeted test red.

### 18.4 Status and promotion

`F-NAC-MAINT-007` is now `🟢` with crate anchors. Summary moves Nacos
178🟢/5🟡 → 179🟢/4🟡 (Total 197, rate 90%→91%) and global 526🟢/10🟡 →
527🟢/9🟡; the F-ID count (577) is unchanged. `features.md` B.8 5🟢/4🟡 →
6🟢/3🟡 (60%), Total 178🟢/5🟡 → 179🟢/4🟡, 90%→91%. README global table and the
§17.4 residual note updated. No row status, F-ID or T-ID count changed beyond
the 🟡→🟢 flip.

### 18.5 Validation and no-ops

`cargo fmt --all -- --check`, `git diff --check`, `py_compile`,
`scripts/compat_check.py`, `cargo check --workspace --all-targets`, clippy
`-D warnings` and `cargo test -p batata-server --test skill_admin_routes`
(13 passed) all pass. No `--full` matrix, commit, push, publish, yank, archive
or tag was performed.

## 19. Implementation batch 12 — GA ARD Agent model Phase A (`F-NAC-AISRV-001` → 🟡)

### 19.1 GA sources and gap

`F-NAC-AISRV-001` is the only genuine server-side AI gap (§13). GA
`AgentAdminController` (18 endpoints) and batata `admin_routes()` (19) agree on
paths but not on model: GA stores an ARD `AgentVersionDetail` with
`callInterfaces` (`protocol`, `protocolVersion`, `endpointSets`,
`nativeDescriptor`) and a `name`/`url` provider, whereas batata stores the A2A
`AgentCard`. Batches 5–6 closed the form-field mapping and the draft-created
metadata sub-gap; the remaining Phase A items were: typed ARD DTOs + storage,
`Page`-shaped `listAgents` / `listVersions`, `AgentSummary` /
`AgentVersionSummary` status semantics, and GA first-draft `callInterfaces`
support (GA `requireInitialDraftContent` `b64bc9118:1171-1177` needs a
non-null `callInterfaces`).

### 19.2 Implementation

| Area | Change |
|---|---|
| Model | `crates/batata-common/src/model/ai/a2a.rs`: added `AgentVersionDetail`, `AgentCallInterface`, `AgentProviderInfo`, `AgentVersionSummary`, `AgentSummary`, `AgentVersionInfo`, `Endpoint`, `EndpointSet`, `EndpointSource`, `RuntimeVersionBinding`, `RuntimeCallInterface`; `Default` on `AgentCardDetailInfo`, `PartialEq` on the ARD value types. |
| Storage | `AgentCardDetailInfo.call_interfaces: Option<Vec<AgentCallInterface>>`; `build_detail` writes it; `version_row` reads it back for `AgentVersionDetail`. |
| First-draft `callInterfaces` | `parse_call_interfaces` (form body) → `resolve_agent_write` → `create_agent_draft(ns, &card, false, Some(cis))` / `update_agent_draft(ns, &card, Some(cis))`; no longer fail-closed. |
| List responses | `list_agents` → `Page<AgentSummary>`, `list_versions` → `Page<AgentVersionSummary>` (GA `Page.total_count` / `page_number` / `pages_available` / `page_items`). |
| Catalog `latestVersion` | `to_agent_summary` surfaces the legacy `AgentCardVersionInfo.latest_published_version` as `AgentSummary.online_versions` (single `AgentVersionSummary`, `labels: ["latest"]`, `status: online`). |
| Status semantics | `AgentVersionSummary.status` resolves `online` / `draft` / `reviewing` via `Page.page_items` (`status == "online"` then highest version), replacing the removed `is_latest` flag. |
| Callers | `ai_handler.rs` (gRPC search/discovery/deregister), `agent_client.rs` (HTTP search/discover/deregister), `agent_watch.rs` (`resolve_version`), `ai_agent.rs` (console), `registry/a2a.rs` migrated to `.page_items` and the new summary shapes. |

### 19.3 Guards

`batata-ai` lib + `a2a_persistence` integration: `ga_call_interfaces_are_accepted_and_parsed` (protocol round-trip, `[]` / `null` / malformed), `ga_call_interfaces_round_trip_through_write`, `draft_stores_call_interfaces_and_round_trips` (create with `Some(cis)` → stored `call_interfaces == Some(cis)`; second draft `None` → `None`). `batata-server` route: `ga_call_interfaces_are_accepted_and_persisted_at_the_route` (200 + `callInterfaces` / `JSONRPC` echoed + stored card present). All new asserts are mutant-checked (compile-safe + assertion-red).

### 19.4 Status and promotion

`F-NAC-AISRV-001` → 🟡 (partial). The `GET /runtime-endpoints` GA response
shape was still outstanding (**corrected 2026-11-12, §28**: the Naming
publication backend already existed; the RAD gRPC handlers landed in
`F-NAC-CSDK-007`, now 🟢 per §20), so
the row is partial, not 🟢. Counts: B.10 `1🟢/1🟡/0⚪/1⛔` (rate
33%→67%); Nacos Total `179🟢/4🟡/10⚪/4⛔/197` → `179🟢/5🟡/9⚪/4⛔/197` (rate 91%
unchanged). `features.md` B.10 and Summary Total, `README.md` global table and
F-ID narrative updated.

### 19.5 Validation and no-ops

`cargo fmt --all -- --check`, `git diff --check`, `scripts/compat_check.py`,
`cargo check -p batata-ai --tests` and the `batata-ai` + `batata-server` route
suites all pass. No `--full` matrix, commit, push, publish, yank, archive or tag
was performed (commit/push handled separately).

## 20. Implementation batch 13 — GA RAD v1 ability keys + gRPC handlers (`F-NAC-CSDK-007` → 🟢)

### 20.1 GA contract and gap

Nacos 3.3.0 GA declares nine server ability keys in
`AbilityKey.java` (62, 76, 86, 92). batata advertised only five
(`fuzzyWatch`, `lock`, `mcp`, `supportPersistentInstanceByGrpc`, plus one
other), so GA 3.4.0 Java clients never negotiated the RAD v1 / RAD watch
contract. `F-NAC-CSDK-007` was registered `⚪` on purpose: advertising
`radV1` / `radWatchV1` makes GA clients switch to RAD gRPC request types
(`AgentPublishRpcRequest`, `AgentSubscribeRpcRequest`, `AgentUnsubscribeRpcRequest`)
that `batata-ai` did not handle — an unhandled request fails the GA client's
handshake-fast-path and breaks the SDK. The fix is two-sided: advertise the
keys **and** implement the handlers they enable.

### 20.2 Implementation

- **Ability keys** (`crates/batata-core/src/handler/rpc.rs`, `SERVER_ABILITIES`):
  added `mcpDraftRelease`, `agentCardV1`, `radV1`, `radWatchV1` (all `true`);
  `HashMap` capacity raised 5 → 9.
- **Model structs** (`crates/batata-api/src/remote/model.rs`): new
  `AgentPublishRequest` / `AgentPublishRpcRequest` / `AgentPublishRpcResponse`,
  `AgentSubscribeRpcRequest` / `AgentSubscribeRpcResponse`,
  `AgentUnsubscribeRpcRequest` / `AgentUnsubscribeRpcResponse`, all carrying the
  `RequestTrait` / `ResponseTrait` impls so they round-trip through
  `Payload{metadata.type, Any.body}` with the exact GA `type` strings.
- **RAD handlers** (`crates/batata-ai/src/handler/ai_handler.rs`, mirroring the
  existing `AgentSearchRpcHandler` / `AgentDiscoveryRpcHandler` patterns):
  - `AgentPublishRpcHandler` — `can_handle()` → `"AgentPublishRpcRequest"`,
    `auth_requirement()` → `Write`; builds an `AgentCard` from
    `AgentPublishRequest` (mapping `provider` → `AgentProvider`), calls
    `A2aAgentService::publish_agent_from_code`, returns
    `AgentPublishRpcResponse { version_detail: Some(detail) }`.
  - `AgentSubscribeRpcHandler` — `can_handle()` → `"AgentSubscribeRpcRequest"`,
    `auth_requirement()` → `Read`; reads `connection_id` from
    `connection.meta_info`, calls
    `AgentRadWatchService::subscribe`, returns
    `AgentSubscribeRpcResponse { watch_key, observed_fingerprint, refresh_required: false }`.
  - `AgentUnsubscribeRpcHandler` — `can_handle()` →
    `"AgentUnsubscribeRpcRequest"`, `auth_requirement()` → `Read`,
    `resource_from_payload` → `None`; calls
    `AgentRadWatchService::unsubscribe` and returns an empty
    `AgentUnsubscribeRpcResponse`.
- **RAD watch service** (`crates/batata-ai/src/service/agent_rad_watch.rs`, new):
  `AgentRadWatchService` with a `WatchPusher` trait (blanket impl for
  `ConnectionManager`, plus a test stub) so server-push is decoupled from the
  connection map; `subscribe` / `unsubscribe` / `unsubscribe_all` / `size` /
  `valid_client_watch_id` and a broadcast channel
  (`publish_agent_change` / `subscribe_agent_changes`) that fans out a watch
  notification only when the recomputed `DiscoveryProjector` fingerprint
  differs from the observed one.
- **Wiring** (`crates/batata-server/src/startup/grpc.rs`): `register_ai_handlers`
  now takes `&mut AIServices`, constructs
  `AgentRadWatchService::new(a2a_service.clone(), connection_manager.clone())`
  when the A2A service is present, stores it on `AIServices.agent_rad_watch`
  (new field, `None` in both `AIServices` constructors) and registers the three
  handlers; `start_grpc_servers` likewise takes `&mut AIServices`.
  `app_builder.rs` passes `as_mut()`.

### 20.3 Guards

`batata-ai` lib unit tests: three `can_handle()` assertions (one per RAD
handler) plus three `#[tokio::test]` handler tests —
`rad_publish_handler_returns_version_detail` (publish → `version_detail`),
`rad_subscribe_handler_returns_watch_key_and_fingerprint` (subscribe →
`watch_key` + `observed_fingerprint`), `rad_unsubscribe_handler_succeeds` —
driven by `RadTestA2a` / `TestPusher` doubles. `agent_rad_watch.rs` adds five
module tests: `client_watch_id_validation_matches_ga_constraint`,
`subscribe_generates_watch_key_and_stores_registration`,
`unsubscribe_all_clears_connection_watches`,
`change_notifies_only_on_fingerprint_diff`,
`change_via_global_broadcast_is_fanned_out`. All `AgentVersionDetail` /
`AgentRegistryStats` / `BatchRegistrationResponse` gained `#[derive(Default)]`
to support the doubles.

### 20.4 Status and promotion

`F-NAC-CSDK-007` → 🟢. Counts: B.9 `1🟢/1🟡/6⚪/0⛔` (rate 0%→13%); Nacos Total
`179🟢/5🟡/9⚪/4⛔/197` → `180🟢/5🟡/8⚪/4⛔/197` (rate 91% unchanged). `features.md`
B.9 row + Summary Total, `README.md` global table and F-ID narrative updated.
The `GET /runtime-endpoints` GA response shape stayed outstanding (**corrected
2026-11-12, §28**: the Naming publication backend already existed) and is
tracked outside this row.

### 20.5 Validation and no-ops

`cargo fmt --all -- --check`, `git diff --check`, `scripts/compat_check.py`,
`cargo check -p batata-ai --tests -p batata-server --tests` and the `batata-ai`
lib suite (`199` tests) all pass. No `--full` matrix, commit, push, publish,
yank, archive or tag was performed (commit/push handled separately).

## 21. Implementation batch 14 — `AiService` facade + `AgentDiscoveryService` (`F-NAC-CSDK-003` → 🟢)

### 21.1 GA contract and gap

Nacos 3.3.0 GA exposes the `AiService` facade (`mcp()` / `skill()` / `prompt()`
/ `agentSpec()` / `agent()`) and the `AgentDiscoveryService` interface
(`searchAgents`, `discoverAgent`, `subscribeAgent` / `unsubscribeAgent`,
`registerAgentEndpoints`, `deregisterAgentEndpoints`, `publishAgent`), all
`@Since("3.3.0")`). `batata-client` only had 10 flat console query methods in
`crates/batata-client/src/ai.rs`; the facade, the typed sub-services and the RAD
surface were unimplemented. `F-NAC-CSDK-003` was registered `⚪` on
2026-11-10.

### 21.2 Source-verified wire contract

Every client DTO and path was read from the server handlers (not guessed):

| Client facade method | Server route | Server handler |
|---------------------|-------------|---------------|
| `McpAiService.get` / `list_mcp_servers` (legacy flat) | `/v3/console/ai/mcp`, `/v3/console/ai/mcp/list` | `crates/batata-ai/src/api/mcp_client.rs::query_server` / `search` |
| `McpAiService.search` (client) | `/v3/client/ai/mcp/search` | `mcp_client.rs` (client scope) |
| `SkillAiService.get` | `/v3/client/ai/skills` → ZIP bytes | `skill.rs::client_query_skill` (returns `application/zip`) |
| `SkillAiService.search` | `/v3/client/ai/skills/search` | `skill.rs::client_search_skills` → `Page<SkillSummary>` |
| `AgentSpecAiService.get` / `search` | `/v3/client/ai/agentspecs`, `/…/search` | `agentspec.rs::client_query_agentspec` / `client_search_agentspecs` |
| `PromptAiService.get` / `search` | `/v3/client/ai/prompt`, `/…/search` | `prompt.rs::client_query_prompt` / `client_search_prompts` |
| `AgentDiscoveryService.search_agents` | `GET /v3/client/ai/agents/search` | `agent_client.rs::search` → `Page<AgentCatalogEntry>` |
| `AgentDiscoveryService.discover_agent` | `GET /v3/client/ai/agents` | `agent_client.rs::discover` → `AgentDiscoveryResult` |
| `subscribe_agent` (watch) | `POST /v3/client/ai/agents/watch` | `agent_client.rs::watch` (reads `clientId` header) |
| `register_agent_endpoints` | `POST /v3/client/ai/agents/endpoints` | `agent_client.rs::register_endpoints` (reads `clientId` header) |
| `deregister_agent_endpoints` | `DELETE /v3/client/ai/agents/endpoints` | `agent_client.rs::deregister_endpoints` (reads `clientId` header) |
| `publish_agent` | `POST /v3/client/ai/agents` | `agent_client.rs::publish` (body = `AgentCard`) |

Key wire facts confirmed by reading the handlers:

- The response envelope is `Result<T>{code,message,data}` (identical shape to the
  client `ApiResponse<T>`), and `Page<T>` serializes as
  `{totalCount,pageNumber,pagesAvailable,pageItems}` (camelCase). `code == 0` is
  success; the client decode helper surfaces a non-zero `code` as an error.
- `AgentCatalogEntry` (the client `AgentSummary`) carries
  `agentName` / `displayName?` / `description?` / `latestVersion` / `versions[]`;
  this is **not** the GA `AgentSummary` POJO (which adds `status` / `owner` /
  `scope`), so the client models the server projection exactly.
- The watch body is `AgentWatchBatchForm` whose `watches` field is a **JSON
  string** of `[{clientWatchId, discoveryRequest:{namespaceId?, reference:{
  agentName, version?, label?}}, materializedFingerprint}]`; the response is
  `{generation, changed, changedClientWatchIds?}`.
- `POST /endpoints` accepts either a JSON body or a form whose `endpoints` is a
  JSON string; it reads the `clientId` header (absent ⇒ admitted
  unconditionally). The `version` field is the GA `runtimeVersion` alias.
- `DELETE /endpoints` consumes `namespaceId` / `agentName` / `protocol` from the
  query and drops whatever the client published; the concrete endpoint list is
  not part of the wire (GA parity).

Because `batata-client` does **not** depend on `batata-common`, all AI response
DTOs are defined locally in `ai.rs` (`AgentSummary`, `AgentVersionSummary`,
`AgentDiscoveryResult`, `Endpoint`, `AgentReference`, `AgentSearchRequest`,
`AgentDiscoveryFilter`, `AgentEndpointRegistrationBatch`, `ClientLivenessInfo`,
`SkillSummary`, `AgentSpec`, `AgentSpecSummary`, `Prompt`, `PromptMetaSummary`,
`AgentVersionDetail`, `ClientAgentCard`). `AgentPublishRequest::from_agent_card_info`
maps the legacy console `AgentCardInfo` onto the server `AgentCard` shape
(supplying the required `protocolVersion`, `capabilities`, `skills`,
`defaultInputModes` / `defaultOutputModes`, `metadata`).

### 21.3 Implementation

- `BatataAiService` keeps the two shared caches (`mcp_cache`, `agent_cache`) as
  `Arc<DashMap<…>>` and lazily constructs the five sub-services via `OnceLock`
  accessors returning `Arc<…>`, all cloning the same `Arc<BatataHttpClient>`.
- The 10 legacy flat methods (`get_mcp_server`, `list_mcp_servers`,
  `get_agent_card`, `list_agent_cards`, `get_cached_*`, `clear_cache`,
  `*_cache_size`) are preserved; `get_mcp_server` / `list_mcp_servers` delegate
  to `mcp()` and keep the **console** paths (`/v3/console/ai/mcp*`,
  TG-03), while `mcp().search()` exercises the client path.
- `AgentAiService` implements the `AgentDiscoveryService` trait (via
  `async_trait` so it is usable as `dyn AgentDiscoveryService`); `BatataAiService`
  also implements the trait by delegating to `agent()`. `subscribe_agent`
  spawns a tokio task that loops the watch long-poll: on a
  `changedClientWatchIds` hit it re-discovers, recomputes a
  `sha256-canonical-json-v1:` fingerprint of the result, and invokes the
  `AgentDiscoveryListener`; `AgentSubscription` exposes `unsubscribe()`
  (`AtomicBool`) and `is_active()`.
- A small `BatataHttpClient::post_json_with_headers` forwards an extra header
  map (used for the `clientId` header) on top of the auth header.
- RAD capability: `enum AgentDiscoveryCapability { Supported, NotSupported,
  Unknown }` mirrors GA `AbilityStatus`; `get_agent_discovery_capability()`
  returns `Supported` for the HTTP discovery transport and explicitly does
  **not** claim the gRPC `radV1` / `radWatchV1` negotiation (that is
  `F-NAC-CSDK-007`, now 🟢 via the gRPC handlers).

### 21.4 Guards

16 `ai.rs` unit tests cover camelCase serde round-trips and the exact on-wire
field names for every new DTO (`AgentSummary`, `AgentDiscoveryResult`,
`AgentSearchRequest`, `AgentEndpointRegistrationBatch` (`runtimeVersion` alias),
`ClientAgentCard` from `AgentCardInfo`, `AgentVersionDetail`, `Endpoint`, the
watch-body `watches`-as-JSON-string shape, fingerprint determinism). Two are
mutant-checked: `decode` must reject a non-zero `code` (deleting the `code == 0`
guard fails the test), and the capability mapping is asserted. The existing 10
console-DTO tests and the TG-03 `tests/ai_service_test.rs` (2 cases) remain green.

### 21.5 Status and promotion

`F-NAC-CSDK-003` → 🟢. Counts: B.9 `2🟢/1🟡/5⚪/0⛔` (rate 13%→25%); Nacos Total
`180🟢/5🟡/8⚪/4⛔/197` → `181🟢/5🟡/7⚪/4⛔/197` (rate 91%→92%). `features.md` B.9
row + Summary Total, `README.md` global table and F-ID narrative updated.

### 21.6 Validation and no-ops

`cargo fmt --all -- --check`, `git diff --check`, `scripts/compat_check.py`,
`cargo check -p batata-client --tests`, `cargo test -p batata-client --lib ai`
(58 tests) and `cargo test -p batata-client --test ai_service_test` (2 tests)
all pass. No `--full` matrix, commit, push, publish, yank, archive or tag was
performed (commit/push handled separately).

## 22. F-NAC-CSDK-006 — HTTP request-id correlation header (2026-11-11)

### 22.1 Summary

Nacos 3.3.0 GA adds a `Nacos-Request-Id` correlation header (a fresh UUID) to
every outgoing client HTTP request through `RequestIdHttpClientRequestInterceptor`
(`client-basic`), registered in both `ConfigHttpClientManager` and
`NamingHttpClientManager`. The batata client set a UUID `request_id` only on the
gRPC path; the HTTP layer (`crates/batata-client/src/http.rs`) sent no such
header. This closes the HTTP-side gap so upstream/Grafana-style correlation
matches GA.

### 22.2 Implementation

`crates/batata-client/src/http.rs`:
- A module const `NACOS_REQUEST_ID = "Nacos-Request-Id"` and a free helper
  `with_request_id(builder)` that appends `.header(NACOS_REQUEST_ID,
  uuid::Uuid::new_v4().to_string())`.
- `request_with_retry` now generates a fresh `request_id` per loop iteration
  (i.e. per physical request, matching the per-request GA interceptor) and
  passes it into each closure, which applies it alongside the auth header.
- The retry-bypassing paths also attach the header: `authenticate()` (JWT
  login), `post_json_with_headers()`, `get_bytes` / `get_bytes_with_query`,
  `post_bytes`, and `post_multipart` / `post_multipart_with_query` /
  `post_multipart_bytes`.

### 22.3 Scope

Client-only, no server change: the batata tracing middleware reads `x-request-id`
on the server side, which is independent of this client egress header (the
header is emitted for upstream/log-correlation parity). The standalone
transports in `auth.rs` (`JwtAuthProvider::login`) and `server_list.rs`
(`build_refresh_client`) are out of scope for this F-ID (they sit outside the
registered gap file `src/http.rs`) and are noted as optional follow-ups.

### 22.4 Guards

3 wiremock cases in `crates/batata-client/tests/request_id_test.rs`:
`get_carries_nacos_request_id` (GET), `post_json_carries_nacos_request_id`
(POST) and `authenticate_carries_nacos_request_id` (JWT login). Each asserts the
recorded request carries `Nacos-Request-Id` and that its value parses as a v4
UUID and is not nil. All 3 are mutant-checked: removing the `.header(...)` from
the GET closure makes `get_carries_nacos_request_id` panic with
`missing Nacos-Request-Id`, confirming the tests bind to the guard rather than
to incidental traffic.

### 22.5 Status and promotion

`F-NAC-CSDK-006` → 🟢. Counts: B.9 `3🟢/1🟡/4⚪/0⛔` (rate 25%→38%); Nacos Total
`181🟢/5🟡/7⚪/4⛔/197` → `182🟢/5🟡/6⚪/4⛔/197` (rate 92% unchanged). `features.md`
B.9 row + Summary Total, `README.md` global table and F-ID narrative updated.

### 22.6 Validation and no-ops

`cargo fmt -p batata-client -- --check`, `git diff --check`,
`scripts/compat_check.py`, `cargo check -p batata-client --tests` and
`cargo test -p batata-client` (372 lib + 2 ai + 11 tls + 25 unit + 3 request_id
+ 2 doctests) all pass. No `--full` matrix, commit, push, publish, yank, archive
or tag was performed (commit/push handled separately).

## 23. F-NAC-CSDK-001 — NamingSelector subscribe overloads (2026-11-11)

### 23.1 Summary

The registered gap was that `crates/batata-client/src/traits.rs:239` exposed
only the 4-argument `subscribe(serviceName, groupName, clusters, listener)`,
while Nacos 3.3.0 GA additionally declares two `NamingSelector` overloads. GA
`b64bc9118` was re-read (not inferred): `NamingService.java:524,530`.

### 23.2 GA contract (source-verified)

- `NamingSelector` extends `api/selector/client/Selector<NamingContext,
  NamingResult>`: one method `select(NamingContext)` returning a result whose
  `getResult()` is `List<Instance>`.
- `NamingContext` carries `serviceName`, `groupName`, `clusters`, `instances`.
- `DefaultNamingSelector` filters with a `Predicate<Instance>` and returns an
  empty list for a null input.
- `NamingSelectorFactory` supplies `EMPTY_SELECTOR`, `HEALTHY_SELECTOR`,
  `newClusterSelector(Collection<String>)` (empty collection → empty selector),
  `newIpSelector(regex)` (`Pattern.matches`, i.e. whole-string),
  `newMetadataSelector(map[, isAny])` and `getUniqueClusterString` (TreeSet,
  comma-joined). For `isAny = true` GA ORs each entry match into the initial
  `metadata.size() >= requested.size()` predicate — a quirk that is preserved
  deliberately, not "corrected".
- `NacosNamingService` shows the selector is **client-side only**: the 4-arg
  overload builds a cluster selector and delegates to `doSubscribe`, which
  merely registers a `NamingSelectorWrapper` with the local change notifier and
  calls `clientProxy.subscribe(...)` with `Constants.NULL` clusters. The wrapper
  filters the current list and each of the added/removed/modified diff buckets
  before invoking the user listener.

### 23.3 Implementation

`crates/batata-client/src/naming/selector.rs` (new): `NamingContext<'a>`
(borrowed instance slice), the `NamingSelector` trait,
`DefaultNamingSelector<F>`, `NamingSelectorFactory` with all five constructors,
and `SelectorEventListener` — the Rust equivalent of `NamingSelectorWrapper`,
whose `filter_event` mirrors `buildListenerEvent`.

`crates/batata-client/src/naming/mod.rs`: `subscribe_with_selector` and
`subscribe_with_selector_default_group`. Both call `SelectorEventListener::wrap`
and then reuse the *same* wrapper's `filter_event` on the initial snapshot, so
the returned list is filtered exactly like GA's `notifyIfSubscribed` path. The
existing 4-arg `subscribe` (redo, cache, gRPC request) is unchanged.

`crates/batata-client/src/traits.rs`: the two contract methods added to
`NamingService` with default implementations, so any implementor inherits
selector support. Rust has no overloads, so the two GA signatures become named
methods; `subscribe_with_selector_default_group` fixes `DEFAULT_GROUP` and an
empty cluster string.

`crates/batata-client/src/lib.rs` re-exports the selector types plus
`EventListener` / `NamingEvent`. `regex = { workspace = true }` was added to the
crate's `[dependencies]` for the IP selector.

### 23.4 Scope

Client-only. No server, wire, gRPC or T-ID change: selectors run locally on the
push-dispatch task. `NamingSelector` requires `Send + Sync` because the filter
executes there. No new F-ID row was registered — this closes an existing ⚪ row.

### 23.5 Guards

12 tests: 11 in `selector.rs` (empty / healthy / cluster / empty-cluster /
IP whole-match / invalid-regex error / metadata all / metadata any /
unique-cluster-string / wrapper diff buckets / wrapper listener invocation) and
1 in `naming/mod.rs` that registers `SelectorEventListener::wrap(...)` into
`subscriptions` and triggers the real `handle_notify_subscriber`, asserting both
the current instance list and the added bucket are filtered.

**4/4 compile-safe mutants killed** (no compile errors, real assertion
failures), each red in both the unit suite and the real-dispatch test:

| Mutant | Change |
|--------|--------|
| M1 | `DefaultNamingSelector::select` drops the predicate (returns all) |
| M2 | `filter_event` leaves diff buckets unfiltered (`event.diff.clone()`) |
| M3 | `on_event` passes the raw event through |
| M4 | `filter_instances` returns all instances |

### 23.6 Status and promotion

`F-NAC-CSDK-001` → 🟢. Counts: B.9 `4🟢/1🟡/3⚪/0⛔` (rate 38%→50%); Nacos Total
`182🟢/5🟡/6⚪/4⛔/197` → `183🟢/5🟡/5⚪/4⛔/197` (rate 92%→93%). `features.md`
B.9 row + Summary Total, `README.md` global table and F-ID narrative updated.

### 23.7 Validation and no-ops

`cargo fmt -p batata-client -- --check`, `scripts/compat_check.py` and
`cargo test -p batata-client` (384 lib + 2 ai + 3 request_id + 11 tls + 25 unit
+ 2 doctests, 0 failed) all pass. No `--full` matrix, commit, push, publish,
yank, archive or tag was performed (commit/push handled separately).

## 24. Batch 17 — `F-NAC-CSDK-004` config 304 conditional GET

### 24.1 GA baseline and scope

Source-verified at release commit `b64bc9118` (Nacos 3.3.0 GA), using `git
show` against the tagged baseline rather than the local post-GA develop head:

| GA source | Contract |
|-----------|----------|
| `api/.../config/GetConfigRequest.java:61` | optional `localMd5` on the extensible request |
| `api/.../remote/request/ConfigQueryRequest.java:40` | optional `localMd5` on the gRPC wire |
| `api/.../remote/response/ConfigQueryResponse.java:38` | `CONFIG_NOT_MODIFIED = 304` |
| `config/.../ConfigQueryRequestHandler.java:121-136,229-239` | md5 match → `buildNotModifiedResponse` (`setErrorInfo(304, ...)`, md5 / contentType / lastModified retained, no content) |
| `config/.../service/query/handler/FormalHandler.java:58-68` | short-circuits the content read on an md5 match (post-read comparison is declared equivalent) |
| `config/.../service/query/handler/GrayRuleMatchHandler.java:66-74` | same 304 status for gray/tag configs |
| `config/.../DefaultChainRequestExtractor.java:71-74` | "HTTP conditional GET (304) is not part of this change" — **gRPC only** |
| `client/.../NacosConfigService.java:115-135,210-222` | `getConfig(GetConfigRequest)` → `ConfigQueryResult`; explicit MD5 that cannot be paired with local content degrades to an unconditional query |
| `client/.../ClientWorker.java:1529-1585` | sends `localMd5`, and on 304 reuses the `LocalConfigContent` captured before the request; retries unconditionally when none is available |

BATATA's config transport is gRPC (`batata-api` `ConfigQueryRequest` /
`ConfigQueryResponse` over `Payload`), so the GA gRPC-only scope maps directly.
The HTTP `/v3/client/config` API is deliberately left unchanged.

### 24.2 Wire contract (`batata-api`)

`crates/batata-api/src/config/model.rs` adds
`ConfigQueryRequest.local_md5: String` with `#[serde(default,
skip_serializing_if = "String::is_empty")]`, serialized as `localMd5` by the
existing container-level `rename_all = "camelCase"`. Omitting empty values keeps
the payload byte-identical for older servers and older clients; a missing field
deserializes to an empty string. `ConfigQueryResponse::CONFIG_NOT_MODIFIED =
304` joins the existing `CONFIG_NOT_FOUND = 300` / `CONFIG_QUERY_CONFLICT =
400` constants.

### 24.3 Server (`batata-config`)

`crates/batata-config/src/handler/config_handler.rs` reads
`request.local_md5` once at the top of `ConfigQueryHandler::handle` and routes
**both** successful branches (gray and formal) through the single exit point
`finalize_config_query_response`. `apply_conditional_get` returns false for a
blank local MD5, a blank server MD5 or a mismatch; otherwise it reproduces
`Response.setErrorInfo`: `resultCode = FAIL`, `errorCode = 304`,
`success = false`, `message = "config not modified, use local cache"`, while
clearing `content` / `encrypted_data_key` and keeping `md5`, `content_type`,
`last_modified` and `request_id`. Keeping the FAIL result code matters for
cross-language interop: a GA Java client checks `response.isSuccess()` and
would otherwise treat a content-less 200 as an empty config.

### 24.4 Client (`batata-client`)

`crates/batata-client/src/config/mod.rs`:
- `GetConfigRequest` (in `traits.rs`, re-exported at the crate root) is the
  Rust equivalent of GA's extensible request; `get_config_with_request()` is
  the named overload of GA `getConfig(GetConfigRequest)`.
- `CacheData.server_md5` stores the authoritative server MD5 separately from
  the locally computed `md5` (the latter hashes post-filter content and is not
  valid on the wire).
- `resolve_local_content` captures a `(content, server_md5, config_type, key)`
  pair before the request, refusing encrypted configs (content/key pairing
  cannot be proven, matching GA's conservative rule), empty content, an empty
  server MD5, and an explicit MD5 that does not match the local pair.
- `query_config` sends `local_md5` only when such a pair exists, and on 304
  calls `restore_not_modified` to reuse the retained content with the response
  metadata. A 304 with no retained content triggers one bounded unconditional
  retry (`allow_304_retry`), matching GA's fallback.
- `ConfigQueryResult.md5` now returns the server MD5 rather than a hash of the
  post-filter content, so it is valid both for CAS publish and as the next
  `local_md5`.
- `GrpcClient::request_typed_allowing(req, 304)` (`grpc/mod.rs`) delegates from
  the unchanged `request_typed` with an allow-list of `0`. Only 304 is
  allowed to reach the caller as a decoded response; the 403 reLogin retry and
  every other application error keep their original behavior.

### 24.5 Mutants

13 compile-safe mutants across the three crates were all killed by real
assertion failures (no compile-error false positives):

| Mutant | Change |
|--------|--------|
| A1 | `localMd5` serialized even when empty (backward compatibility lost) |
| A2 | `CONFIG_NOT_MODIFIED` set to 300 |
| S1 | md5 equality guard deleted |
| S2 | 304 still carries content |
| S3 | 304 error code not set |
| S4 | gray branch bypasses `finalize_config_query_response` |
| S5 | `request.local_md5` bound but ignored |
| G1 | allowed error code ignored by `is_fatal_response` |
| C1 | explicit-MD5 mismatch check deleted |
| C2 | empty server MD5 accepted as a valid local pair |
| C3 | 304 restores response content instead of retained content |
| C4 | `local_md5` never put on the wire |
| C5 | server MD5 not persisted in one cache branch |

Because there is no lightweight `AppState` fixture (the existing real-handler
integration test is `#[ignore = "requires running gRPC server"]`), the server
tests use a pure single-exit function plus an `include_str!` wiring assertion
that counts both `finalize_config_query_response(response, &local_md5)` call
sites and the `request.local_md5` read. The client has an equivalent wiring
assertion over `request_typed_allowing`, the `localMd5` assignment, the
`restore_not_modified` call and both `server_md5` writes. This satisfies the
"declaration != call site" rule: deleting a call site turns a test red.

### 24.6 Status and promotion

`F-NAC-CSDK-004` → 🟢. Counts: B.9 `4🟢/1🟡/3⚪/0⛔` → `5🟢/1🟡/2⚪/0⛔`
(rate 50%→63%); Nacos Total `183🟢/5🟡/5⚪/4⛔/197` →
`184🟢/5🟡/4⚪/4⛔/197` (rate 93% unchanged). `features.md` B.9 row +
Summary Total + Batch 17 prose, `README.md` global table + F-ID narrative
updated.

### 24.7 Validation and no-ops

`cargo fmt --all`, `git diff --check`, `scripts/compat_check.py`,
`cargo check --workspace --exclude batata-integration-tests --tests`,
`cargo test -p batata-api -p batata-client -p batata-config` (56 / 389 lib +
2 ai + 3 request_id + 11 tls + 25 unit / 117, 0 failed), the integration gRPC
config suite (4 passed, 1 ignored) and clippy on all changed files (0 new
warnings) pass. No `--full` matrix, commit, push, publish, yank, archive or tag
was performed (commit/push handled separately).

---

## 25. Batch 18 — Consul agent reload / token closeout (`F-CON-AGNT-024/025` → 🟢)

### 25.1 Source verification

The two remaining Consul 🟡 rows were both already routed
(`crates/batata-plugin-consul/src/api/v1/agent.rs:119` `#[put("/reload")]` and
`:191` `#[put("/token/{token_type}")]`, registered at `:455` and `:460`), but
their notes did not match the code:

- `F-CON-AGNT-024` said "no-op: batata has no config file to reload".
  `src/agent.rs:1511` `agent_reload` performs three steps: ACL authorization,
  `reload_active_checks(&health_service)` (re-schedules every owned active
  health check), `reload_log_level()`, and
  `warn_non_reloadable_config(&dc_config)`. Not a no-op.
- `F-CON-AGNT-025` said "stored, not applied to gossip". `src/agent.rs:2087`
  bound only `web::Path<String>` — no request body, no storage at all — and
  returned 200 for every target. Less than the note claimed.

Upstream Consul 2.1.0-dev (`~/work/github/easynet-cn/consul`) was read
directly: `api/agent.go:540` defines `api.AgentToken{Token string}` and
`:1591` sends it as a JSON object to `PUT /v1/agent/token/{target}`;
`agent/agent_endpoint.go:1568` `AgentToken` decodes the body (400 on decode
failure), maps six target groups (`default`/`acl_token`,
`agent`/`acl_agent_token`, `agent_recovery`/`agent_master`/`acl_agent_master_token`,
`replication`/`acl_replication_token`, `config_file_service_registration`,
`dns`/`dns_token`), returns 404 `Token %q is unknown` otherwise, and routes
`default` to `UpdateUserToken` — the identity used when a request carries no
explicit token. `authorize_request` in `src/acl.rs` previously denied any
request without an explicit token.

### 25.2 Implementation

`src/acl.rs` gains `AGENT_TOKEN_TARGETS`,
`canonical_agent_token_target()`, an `agent_tokens:
Arc<RwLock<HashMap<String, String>>>` field (initialized in all four struct
literals so clones share state), `set_agent_token()` / `agent_token()`, and a
fallback in `authorize_request`: when `extract_token()` returns `None` and a
`default` token was explicitly configured, that value is used as the secret
id. The value is still resolved through `get_token()` against the ACL store,
so the endpoint cannot mint privileges; explicit `X-Consul-Token` / Bearer /
`?token=` still wins. Without a configured default, behavior is byte-for-byte
the legacy "no token → deny".

`src/model.rs` adds `AgentTokenUpdate` with the single PascalCase `Token`
wire key. `src/agent.rs` `update_agent_token` now binds `web::Bytes`, decodes
it with `serde_json::from_slice` (400 with the upstream message on failure),
validates the target (404), stores the canonical value and keeps the existing
200 + `X-Consul-Default-ACL-Policy` response. The route shim in
`api/v1/agent.rs` forwards the body. `reload` needed no code change.

### 25.3 Tests and mutants

`route/tests.rs`: the two pre-existing token tests now send a real body; new
cases cover the legacy `acl_token` alias (200), an unknown target (404) and a
missing body (400). `agent.rs` tests: `reload_active_checks` re-schedules
exactly the owned active check (foreign and TTL checks excluded), the
no-scheduler path is a safe no-op, and two `include_str!` wiring assertions
cover the three `agent_reload` steps and the decode/validate/store call sites
— "declaration != call site" is enforced. `acl.rs` tests: target whitelist,
clone-shared storage + empty-token clearing, and the default-token
authorization fallback including explicit-token precedence and clearing.

**11/11 compile-safe mutants killed** by real assertion failures: legacy
alias dropped, empty token not clearing, non-canonical storage key, default
fallback removed, explicit token overridden, body ignored, unknown target
accepted, token not persisted, active-check guard removed, ownership guard
removed, reload call site removed.

### 25.4 Status and promotion

`F-CON-AGNT-024` → 🟢 (note corrected with source-verified behavior and a
crate anchor), `F-CON-AGNT-025` → 🟢. Consul Agent module
`24🟢/2🟡/26` (96%) → `26🟢/0🟡/26` (100%); Consul Total
`179🟢/2🟡/181` (99%) → `181🟢/0🟡/181` (**100%**); global
`532🟢/10🟡/31⚪/577` (92%) → `534🟢/8🟡/31⚪/577` (93%). T-ID counts
unchanged (401 Nacos / 251 Consul / 388 Apollo = 1040).

### 25.5 Validation and no-ops

`cargo fmt --all`, `cargo check --workspace --exclude
batata-integration-tests --tests`, `cargo test -p batata-plugin-consul --lib`
(708 passed, 0 failed), all agent HTTP route tests (38 passed),
`scripts/compat_check.py` and clippy on changed files pass. No `--full`
matrix, commit, push, publish, yank, archive or tag was performed
(commit/push handled separately).

## 26. Implementation batch 19 — GA OIDC client auth + `configSnapshotEnabled` (`F-NAC-CSDK-005` → 🟢)

### 26.1 Source verification and the doc-first correction

Before touching code, the inventory note was re-verified against the GA
release commit `b64bc9118` (the local `develop` snapshot `d1b97bc3e6` is 11
commits past GA and was not used for the wire contract):

- `client-basic/src/main/resources/META-INF/services/com.alibaba.nacos.plugin.auth.spi.client.AbstractClientAuthService`
  registers `com.alibaba.nacos.client.auth.oidc.OidcClientAuthServiceImpl` as
  the **third** client auth provider, alongside the JWT and RAM providers.
- `OidcClientConstants` defines `nacos.client.auth.oidc.issuer-uri`,
  `client-id`, `client-secret`, `scope` (default `openid`) and
  `token-endpoint` (an override that skips Discovery). `OidcClientContext.init`
  requires client id/secret plus an issuer or token endpoint; `discover()` GETs
  `{issuer}/.well-known/openid-configuration` and reads `token_endpoint`.
- `OidcTokenHolder.fetchToken()` POSTs
  `grant_type=client_credentials&client_id=…&client_secret=…&scope=…`,
  accepts only HTTP 200, parses `access_token` and `expires_in` (default 300s),
  and refreshes inside a random `[ttl/15, ttl/10)` window before expiry.
- `OidcClientAuthServiceImpl.getLoginIdentityContext()` emits **both**
  `Authorization: Bearer <token>` and `accessToken` (`OidcProtocolConstants`),
  i.e. a request can carry more than one identity header.
- `api/.../PropertyKeyConst.java:96` declares `configSnapshotEnabled`;
  `client/.../config/utils/SnapShotSwitch.java` reads it once (default `true`),
  cleans all snapshots when disabled, and both `LocalConfigInfoProcessor` and
  `LocalEncryptedDataKeyProcessor` gate every read/write on the switch.

**Doc correction (done first, per project convention)**: the previous note
claimed batata had an internal `SnapShotSwitch` boolean. The actual type is
`crates/batata-client/src/local_config.rs::SnapshotSwitch`; it was hard-coded
to `new(true)` in both processors and was completely unreachable from
`ClientConfig`. Also, `BatataClient::config_service()` constructed
`BatataConfigService::new(grpc)` with `local_processor: None`, so the unified
client never persisted snapshots at all.

### 26.2 Implementation

`crates/batata-client/src/oidc.rs` (new) ports the GA contract: `OidcConfig`
(five GA property keys via `from_properties`, `is_configured`, `discovery_url`,
`token_form`), a pure `refresh_window(ttl)`, and `OidcAuthProvider` implementing
`ClientAuthService`. Discovery, token fetch, `access_token`/`expires_in`
parsing, the 300s default, the 5s/10s HTTP timeouts, the refresh window and
the dual identity headers are all GA-shaped. A `tokio::sync::Mutex` replaces
GA's `synchronized (refreshLock)` double-check; `parking_lot::RwLock` holds the
token state. Failures are fail-closed (`login`/`refresh` return false, identity
stays empty) and an unconfigured provider is a no-op success, as in GA.

Wiring (declaration != call site): `ClientConfig` gains `oidc`, `with_oidc()`,
`has_oidc_auth()` and `with_client_properties()`; `BatataHttpClient::from_config`
builds the provider, skips the Nacos password login when OIDC is active, and
`ensure_identity_headers()` now returns a **vector** of identity headers
applied by the new `with_auth_headers()` helper at all 17 identity-bearing
HTTP request sites (the 18th egress method is the JWT login itself, which
carries no identity headers; the previous closure signature carried only one
`(name, value)` tuple). 401
re-auth goes through `reauthenticate()` → `OidcAuthProvider::refresh()`.
`GrpcClient::from_config` prefers `AuthProvider::with_oidc()`, whose
`get_token`, `refresh` and `start_token_refresh_task` delegate to the provider;
`request()` adds `Authorization: Bearer …` to metadata when OIDC is active.

For the second half of the row, `ClientConfig::config_snapshot_enabled`
(default `true`) is settable by builder or by the GA
`configSnapshotEnabled` property (plus the `BATATA_CONFIG_SNAPSHOT_ENABLED`
environment alias) through `parse_client_property_bool`, which keeps the
current value on an unparsable value. `SnapshotSwitch::from_property` + the
pure `resolve_snapshot_enabled` helper give both snapshot processors the same
one-time property resolution, and `BatataClient::config_service()` now creates
a `LocalConfigInfoProcessor` with the explicit per-client switch, attaches it
to `BatataConfigService::with_local_processor`, and best-effort cleans existing
snapshots when disabled (GA `cleanAllSnapshot`). No server code changed.

### 26.3 Tests and mutants

8 wiremock integration cases (`crates/batata-client/tests/oidc_test.rs`)
cover Discovery → token POST → dual identity headers, the exact urlencoded
form and content type, cached-token reuse, direct-endpoint-skips-Discovery,
Discovery failure and missing `access_token` fail-closed, the 300s default,
zero-TTL refresh, explicit `refresh()` replacement, and a real
`BatataHttpClient` GET carrying both GA headers. 17 unit/wiring cases cover
property parsing, `is_configured`, Discovery URL, form shape, refresh-window
bounds, unconfigured no-op, `resolve_snapshot_enabled` precedence,
`include_str!` assertions that both processors and `config_service()` consume
the switch, and that the HTTP/gRPC transports consume `has_oidc_auth()` and
`uses_oidc()`. The TTL assertion compares against the literal `300` so a
mutant changing the constant cannot hide.

**20/20 compile-safe mutants killed** by real assertion failures: Bearer
prefix removed, `accessToken` header removed, wrong `grant_type`, scope
dropped, wrong well-known path, wrong default TTL, `is_configured` endpoint
requirement dropped, `from_properties` key guard dropped, refresh window
ignored, unconfigured no-op removed, `with_auth_headers` emptied, HTTP
`has_oidc_auth` ignored, gRPC `get_token` ignoring OIDC, gRPC Bearer header
removed, snapshot default flipped, property parsing ignored, OIDC properties
ignored, `config_service` switch hard-coded, GA property precedence dropped,
and `LocalConfigInfoProcessor` switch hard-coded. Every mutant was restored
before the next run; the final tree is clean of mutations.

### 26.4 Status and promotion

`F-NAC-CSDK-005` → 🟢 with a crate anchor. B.9 `5🟢/1🟡/2⚪/0⛔` (63%) →
`6🟢/1🟡/1⚪/0⛔` (75%); Nacos Total `184🟢/5🟡/4⚪/4⛔/197` (93%) →
`185🟢/5🟡/3⚪/4⛔/197` (**94%**); global `534🟢/8🟡/31⚪/577` (93%) →
`535🟢/8🟡/30⚪/577` (93% unchanged). T-ID counts unchanged (401 Nacos /
251 Consul / 388 Apollo = 1040). `features.md` B.9 + Summary Total + Batch 19
prose, `README.md` global table, F-ID row and narrative updated. Nacos
`185/185 anchored`.

### 26.5 Validation and no-ops

`cargo fmt --all`, `cargo check --workspace --exclude
batata-integration-tests --tests`, `cargo test -p batata-client` (406 lib +
2 ai + 14 ignored + 8 oidc + 3 request_id + 11 tls + 25 unit + 2 doctests,
all green), `scripts/compat_check.py` (OK: 577 F-ID rows, 1040 T-ID rows,
Nacos 3.3.0 GA baseline still aligned) and `git diff --check` pass. Clippy on
all changed files is clean; a crate-wide `clippy -D warnings` is still blocked
by 13 **pre-existing** warnings in `src/ai.rs` (12 undocumented struct fields
+ an unused `watch_once`), unrelated to this batch. No `--full` matrix,
commit, push, publish, yank, archive or tag was performed (commit/push handled
separately).

## 27. Implementation batch 20 — all remaining GA-baseline client gaps

### 27.1 Scope and source verification

The user asked to close **all remaining client-side gaps**. Before touching
code, a full read-only audit re-checked every non-🟢 client row against GA
`b64bc9118` (`git show b64bc9118:<path>`), never the local `develop` snapshot.
Conclusion: the GA-baseline work is `F-NAC-CSDK-002` / `F-NAC-LOCK-009` and
`F-NAC-MAINT-004/005/008`; `F-NAC-CSDK-008` and `F-NAC-MAINT-009` are
post-GA develop drift. The user chose "GA baseline full closure", i.e. drift
is documented as baseline-out and no GA wire is changed.

Two audit corrections mattered:

* **`RaftRequest::LockRenew` was bound-but-unreachable, not absent.**
  `crates/batata-consistency/src/raft/request.rs:472` defines it,
  `state_machine/mod.rs:1297` dispatches it and `apply_lock.rs:244-301`
  implements owner/expiry checks + `expires_at = now + ttl` without touching
  `lock_count` — but there was **zero producer**. `features.md` `A.5` had
  marked `F-NAC-LOCK-004` 🟢 on that anchor while `A.5`/`B.9` notes claimed
  "no Raft renew request". Doc corrected first; implementation only adds the
  producer.
* **Three maintainer residuals were mis-registered.** GA
  `A2aMaintainerService` has exactly seven methods, all already wrapped by
  `agent_*`; the eight draft-lifecycle methods belong to
  `AgentMaintainerService` (batch 2's `agents_*`); the 24 typed AI resource
  DTOs already landed in batch 8. Also the `F-NAC-MAINT-008` note had the
  `Page` direction **reversed**: the batata server has returned
  `Page<AgentVersionSummary>` since batch 12, while the client still decoded
  `Vec`, i.e. the client could not decode its own server.

GA sources read: `api/lock/LockService.java:77-85`,
`api/lock/remote/LockOperationEnum.java:42`,
`client/lock/remote/grpc/LockGrpcClient.java:260-287`,
`client/lock/NacosLockWatchdog.java:39-144`, `client/lock/NacosLock.java:108-110,154-156,304-307`,
`lock/remote/rpc/handler/LockRequestHandler.java:70-108`,
`lock/service/impl/LockOperationServiceImpl.java:479-510`,
`lock/core/reentrant/AbstractAtomicLock.java:346-361`;
`maintainer-client/.../ai/A2aMaintainerService.java` + `A2aMaintainerServiceImpl.java`,
`AiMaintainerService.java:67,254-301`, `AgentMaintainerService.java:73,96,119,147,183,213,241`,
`AgentMaintainerServiceImpl.java:65-283`, `remote/ClientHttpProxy.java:236-251`,
`constants/Constants.java`, and `A2aAdminController.java:96-101` (where
`getVersion()` is bound **and** consumed, so the bound-but-ignored exemption
does not apply).

### 27.2 `F-NAC-CSDK-002` / `F-NAC-LOCK-009` → 🟢

* `crates/batata-api/src/remote/model.rs`: `LockInstance.owner: Option<String>`
  under the existing `#[serde(default)]`; GA payloads with `owner` decode,
  older payloads decode to `None`. `lockOperationEnum` alias is unchanged.
* `crates/batata-core/src/handler/lock.rs`: `LOCK_OP_RENEW` + renew metric,
  `resolve_owner()` (payload owner → connectionId fallback) shared by all three
  ops, `lock_renew_ttl_ms()` (positive clamped to `MAX_LOCK_EXPIRE_MS`,
  non-positive keeps the stored TTL), pure `lock_renew_request()` builder,
  `raft_renew()` writing the **existing** `RaftRequest::LockRenew` with the
  leader `now_ms`, and the `RENEW` arm. `expiredTime == 0` is rejected
  fail-closed as GA does; Raft write errors return `false`, never a heartbeat
  success.
* `crates/batata-core/src/service/lock.rs`: standalone `renew()` under one
  `get_mut` guard — missing / wrong owner / expired → `false`; otherwise
  refresh `acquired_at` + TTL, **never** `lock_count` and never call
  `acquire()`.
* `crates/batata-client/src/lock.rs`: `renew()` / `renew_default()` /
  `renew_with_params()`, one `build_lock_request()` shared by lock/unlock/renew
  with a cached stable `clientId:threadId` owner (tokio work-stealing makes
  per-call thread ids unsafe), and `LockWatchdog` — idempotent register,
  `max(1000, min(ttl/3, 10000))` fixed delay, `false`/error self-unregister,
  generation-guarded `remove_if`, explicit cancel on `unregister`,
  `shutdown()` on `Drop`, and unregister **before** RELEASE so a late RENEW
  cannot resurrect a released lock.
* No new Raft variant, no new ability key (`rpc.rs:843` already advertises
  `"lock"`), and the parallel `batata-consistency/src/lock/` `MemoryLockService`
  (with its GA-less `max_renewals`) was deliberately not wired in.
* Known limitation, unchanged: a reentrant `lock()` increments the server
  `lock_count`, but the thin client has no local reentrancy counter, so one
  `unlock()` unregisters the watchdog while the server still holds a count.
  This is a pre-existing thin-client behaviour, not a regression.

### 27.3 `F-NAC-MAINT-004/005/008` → 🟢

Pure client work; **no server GA wire change** (`F-NAC-MAINT-010`'s
`AdminParams` / `resolve_agent_write` already accept both channels).

* `agent_get_with_version()` forwards GA's `version` query; `agent_get()`
  keeps its old signature and delegates with `None`.
* `agents_create_draft` / `agents_update_draft` / `agents_update_labels` now
  use `post_form` / `put_form` with GA's exact form field sets; `labels` is one
  JSON string form value (`putJsonIfNotNull`). `*_json` aliases preserve the
  legacy JSON-body channel and its wiremock coverage.
* `agents_list_versions` returns `Page<AgentVersionInfo>` (was `Vec`), with
  the wiremock fixture switched to `page_json(...)`.
* New `agents_update_agent` (`PUT /v3/admin/ai/agents`, GA form, no `version`),
  `agents_delete_agent` (`DELETE`, query) and
  `agents_get_runtime_endpoints` (`GET` new `AI_AGENTS_RUNTIME_ENDPOINTS`,
  `protocol`/`version` optional), backed by tolerant camelCase DTOs
  (`AgentSummary`, `RuntimeEndpointSnapshot` with `#[serde(flatten)] extra`).
* `crates/batata-server/src/api/v3/admin/ai/a2a.rs`: the already-declared
  `AgentDetailQuery.version` is now passed as `q.version.as_deref()` instead
  of hard-coded `None` — a one-line "declaration ≠ call site" fix, guarded by
  `crates/batata-server/tests/a2a_admin_version.rs`.
* Remaining (not a facade gap): `GET /runtime-endpoints` still requires
  `version`, returns batata's `ConsoleRuntimeEndpointView` rather than GA's
  `RuntimeEndpointSnapshot`, and answers 400 when no backend is wired. That
  is the existing server-side `F-NAC-AISRV-001` (🟡). **Correction 2026-11-12**:
  the "no live Naming publication backend" phrasing used in §§13/19/20/27 was
  wrong — `AiEndpointService` already reads Naming instances and is injected by
  `AIServices::with_persistence`; see §28 for the source-verified chain. The
  legacy A2A registry
  fallback branch also ignores `version`; it lives outside the config-backed
  path and is recorded here rather than silently claimed as fixed.

### 27.4 Drift ruling: `F-NAC-CSDK-008` 🟡→⚪, `F-NAC-MAINT-009` stays ⚪

`git merge-base --is-ancestor` confirms `4a11bd06b` (#15914),
`ff1bcc2e9` (#15976), `7c546cfda` (#15982) and `a55137012` (#15984) are **not**
ancestors of `b64bc9118`. `F-NAC-MAINT-009` is additive but absent from GA
(`publishConfig` has 9 parameters at GA; the 10th `changeMessage` overload is
develop-only). `F-NAC-CSDK-008`'s GA half was delivered in batch 1
(`Vec<HashMap<String, Vec<String>>>` in `crates/batata-client/src/ai.rs`); its
develop half changes the JSON shape to `List<SecurityRequirement>` with a
`schemes`/`list` wrapper and adds `AgentSkill.securityRequirements`, which is a
**breaking wire change** on both client and server. Porting it would regress
3.3.0 GA interoperability, so both rows are explicitly baseline-out; `⚪`
here means "not tracked against this baseline", not a GA gap.

### 27.5 Tests and mutants

* Lock: serde owner round-trip / absence, standalone renew (success,
  `lock_count` unchanged, wrong owner, expired, TTL clamp, negative TTL),
  handler RENEW (success, owner fallback, shared owner flow, `expiredTime==0`
  fail-closed, wrong owner, unknown op, Raft request builder, clamp), client
  RENEW wire, interval calculation, watchdog register/dedupe/unregister/
  false-unregister/error-unregister/shutdown and unlock-unregisters-first.
  `/tmp/batata_csdk002_mutants.py`: **16/16 compile-safe mutants killed**,
  0 survived, 0 invalid (each restored byte-for-byte).
* Maintainer: 11 new wiremock cases asserting exact urlencoded form maps,
  verbs, paths, query, `Page` decode, `version` query, three wrappers and
  non-zero error codes; 7 serde DTO tests; 1 server route test.
  `/tmp/batata_maint_mutants.py`: **13/13 compile-safe mutants killed**
  (wrong verb ×5, wrong path ×2, dropped `version` ×2, `Page`→`Vec`,
  labels not JSON-ified, missing `author`, camelCase→snake_case), plus a
  separately verified server-side `None` revert mutant (200 vs 404).
* Combined: `cargo fmt --all --check`, `cargo check --workspace --exclude
  batata-integration-tests --tests` and
  `cargo test --workspace --exclude batata-integration-tests` =
  **4023 passed / 0 failed / 34 ignored**; `git diff --check` clean;
  `scripts/compat_check.py` OK. Clippy on changed files has no new warnings;
  crate-wide `-D warnings` is still blocked by the 13 historical `src/ai.rs`
  warnings.

### 27.6 Status, counts and no-ops

`F-NAC-LOCK-009` + `F-NAC-CSDK-002` ⚪→🟢, `F-NAC-MAINT-004/005/008` 🟡→🟢,
`F-NAC-CSDK-008` 🟡→⚪ (documentation-only). A.5 `10🟢/1⚪` (91%) → `11🟢`
(100%); B.8 `6🟢/3🟡/1⚪` (60%) → `9🟢/1⚪` (90%); B.9 `6🟢/1🟡/1⚪` (75%)
→ `7🟢/1⚪` (88%); Nacos Total `185🟢/5🟡/3⚪/4⛔/197` (94%) →
`190🟢/1🟡/2⚪/4⛔/197` (**96%**); global `535🟢/8🟡/30⚪/577` (93%) →
`540🟢/4🟡/29⚪/577` (**94%**). T-ID counts unchanged (401 / 251 / 388 =
1040). The only Nacos 🟡 left is the server-side `F-NAC-AISRV-001`; the two
⚪ rows are both baseline-out develop drift. Docs updated: `features.md`
(seven F-ID rows, Summary, Batch 20 prose), `README.md` (global table, backlog
rows, Batch 20 narrative, drift ruling), and this section.

No `--full` matrix, commit, push, publish, yank, archive or tag was performed.

## 28. Implementation batch 21 — GA admin runtime-endpoint snapshot (`F-NAC-AISRV-001` → 🟢)

### 28.1 GA contract re-verified at `b64bc9118`

All claims below come from `git -C ~/work/github/easynet-cn/nacos show b64bc9118:<path>`,
not from develop or from the GA repo's own `doc/` / `Codex/design/` design drafts
(those describe a discarded `items[]` / `state` shape that GA code, JSON Schema
and tests explicitly reject).

* `ai/.../controller/AgentAdminController.java:181-193` — `GET /runtime-endpoints`,
  `@Since 3.3.0`, `@Secured(READ, AI, ADMIN_API)`, no `@Deprecated`, no
  `CompatibilityHelper.check` (so no 410/40000). Returns `Result<RuntimeEndpointSnapshot>`
  with `code/message/data`.
* `ai/.../form/agent/admin/AgentRuntimeEndpointForm.java:27-42` +
  `AgentAdminForm.java:36-45` — `namespaceId` optional (blank → `public`),
  `agentName` required, `protocol` required, `version` optional and only
  validated when present. Parameter errors → HTTP 400 / `code 20002`.
* `api/.../model/agent/RuntimeEndpointSnapshot.java:26-69` — **four** fields:
  `namespaceId`, `agentName`, `version` (nullable), `callInterface`; no `items`,
  no `state`. `AgentCallInterface.endpointSets` has exactly one `EndpointSet`
  (`source=RUNTIME`, `lastUpdatedTime` epoch millis, `endpoints`); `Endpoint`
  is `{uri, transport, priority, weight, metadata, healthy, bindings, enabled}`.
  `AgentContractModelTest.java:274-280` asserts `items`, `endpoint` and
  `lastUpdatedTime` are absent from the endpoint object.
* `ai/.../service/agent/runtime/AgentRuntimeRegistryService.java:154-174` +
  `naming/.../ServiceStorage.java:78-106` — the live source is Naming
  `ServiceStorage` (group `agent-endpoints`, service `rad-<encoded>-<protocol>`).
  `lastUpdatedTime` is the node-local `ServiceInfo.lastRefTime`. An unknown
  service returns an **empty ServiceInfo**, hence a successful 200 empty
  snapshot (`AgentRuntimeEndpointAdminApiOpenApiITCase#testMissingDefinitionReturnsDefaultNamespaceEmptySnapshot`).
* `maintainer-client/.../AgentMaintainerService.java:230-257` — 4-arg
  `getRuntimeEndpoints(ns, agentName, protocol, version)` is abstract; the
  3-arg default uses `public`. The GA client reuses the `api` module DTO.

`git merge-base --is-ancestor` confirms all 11 post-GA commits are outside the
GA baseline, and the 14 contract files listed in the audit are byte-identical
between `b64bc9118` and develop `d1b97bc3e` — no runtime-endpoint drift.

### 28.2 Documentation correction before implementation

The inventory, README and §§13/19/20/27 repeatedly claimed "no live Naming
publication backend" and "live support deferred to `F-NAC-CSDK-007`". That is
**false**: `crates/batata-ai/src/service/endpoint_service.rs:351-377` already
reads Naming instances, `get_agent_endpoints_for_version` (:195-230) already
does range-aware aggregation, and
`crates/batata-server/src/startup/http.rs:365-388` injects the backend in the
real production path. The true residual was the **GA response/admission shape**:
`crates/batata-ai/src/api/agent.rs:547-594` returned
`ConsoleRuntimeEndpointView`, required `version`, left `protocol` optional, and
answered 400 when no backend was wired. Those statements were corrected in
`features.md`, `README.md` and §27 before any code changed, then the gap was
registered with its GA shape.

### 28.3 Implementation

* `crates/batata-common/src/model/ai/a2a.rs` — new `GaRuntimeEndpointSnapshot`
  (flat GA `data`, optional `version`) with `with_endpoints()` / `empty()`
  builders. Both emit exactly one `EndpointSet` with `source=RUNTIME` and a
  node-local `lastUpdatedTime`; the reserved `sourceRevision` stays absent.
* `crates/batata-common/src/traits/ai.rs` — new
  `get_runtime_endpoint_snapshot(ns, agentName, protocol, version: Option<&str>)`
  with a **default empty snapshot**. Keeping it as a separate method means the
  console endpoint keeps its `ConsoleRuntimeEndpointView` contract and the
  three existing trait implementations/mocks need no changes.
* `crates/batata-ai/src/service/endpoint_service.rs` — `EndpointInfo` now
  carries `enabled` / `weight`; new `get_agent_endpoints_for_snapshot()` uses
  the existing range-aware reader when a version is given and enumerates the
  `<agent>::` Naming service prefix when it is absent (GA's unfiltered case).
* `crates/batata-ai/src/service/a2a_service.rs` — overrides the new trait
  method: no backend → 200 empty snapshot; otherwise maps each live instance
  to a GA `Endpoint` (`uri`, `transport`, `weight`, public metadata with
  `__nacos.` keys stripped, `healthy`, `enabled`, one `RuntimeVersionBinding`).
* `crates/batata-ai/src/api/agent.rs` — `version` optional, `protocol` required
  (400 / `PARAMETER_VALIDATE_ERROR` naming the field), `agentName` errors now
  use the same GA error code, and the response is the flat GA snapshot.
* `crates/batata-maintainer-client/src/model/ai.rs` + `model/mod.rs` —
  `RuntimeEndpointSnapshot.callInterface` is now a typed `RuntimeCallInterface`
  with `RuntimeEndpointSet` / `RuntimeEndpoint` / `RuntimeVersionBinding`,
  still tolerant (`default` + `flatten extra`) so legacy batata payloads decode.

### 28.4 Tests, mutants and residual caveats

* `batata-common`: 3 serde/shape tests (flat `data`, RUNTIME set, epoch-millis
  timestamp, version omission, no `state`).
* `batata-ai`: `endpoint_service::snapshot_tests` proves optional version
  returns all three registered runtime versions, a concrete version returns the
  exact batch plus range-covered batches, and `healthy`/`enabled`/`weight`
  survive the Naming mapping. The new `registry/a2a.rs` test
  `default_runtime_endpoint_snapshot_echoes_request_fields` exercises the trait
  **default** through `AgentRegistry` (a real implementor that deliberately
  does not override it) and asserts the namespace / agent / version echo, the
  flat GA JSON with one empty `RUNTIME` set, the absence of the console
  wrapper, and version omission when the request has no version.
* `batata-server/tests/agent_admin_routes.rs`: the old "fail loudly without a
  backend" case is replaced by a GA-shaped **200 empty snapshot** case
  (default namespace, version omitted, one RUNTIME set); new cases cover live
  endpoints and the missing-protocol 400. `agent_console_routes.rs` and
  `agent_client_routes.rs` (29 cases) still pass unchanged.
* `batata-maintainer-client`: 2 serde tests + 3 wiremock cases including a full
  GA `endpointSets` decode.
* Mutants: `/tmp/batata_aisrv001_mutants.py` — **21/21 compile-safe mutants
  killed**, 0 survived, 0 invalid targets; each source file was restored
  byte-for-byte before the next run. Coverage: GA snapshot shape (`RUNTIME`
  source, `lastUpdatedTime`, requested version, `callInterface`), the trait
  default's four echoes and its RUNTIME set, live endpoint mapping (URI port,
  `healthy`, `enabled`, `weight`, version binding), optional-version routing
  (advertised ranges, all-versions service prefix), admin admission
  (missing-protocol 400, version not required), and the maintainer-client DTO
  (`endpointSets` decode, camelCase).

**Validation-debt correction (2026-11-12, after the batch-21 commit).** The
first harness run at commit time was **15/17**, not 21/21. The original mutant
bullet claimed that every guard was compile-safe mutant-checked and pointed
readers to a validation-summary section that does not exist in this report —
an over-claim with a dangling reference. The two unresolved cases were:

1. `SURVIVED: trait default loses the namespace echo` — no test called the
   trait default at all. Route tests use the `A2aServerOperationService`
   override and the model tests call `GaRuntimeEndpointSnapshot::empty`
   directly, so replacing the `namespace` echo with `""` stayed green.
2. `INVALID TARGET (2 matches): all-versions scan loses its service prefix` —
   `let prefix = a2a_service_name(name, "")` appears in both the
   version-filtered and all-versions readers, and the harness requires a unique
   match, so that guard was never actually mutated.

Both were closed by adding the `registry/a2a.rs` test above, disambiguating
the prefix target with its enclosing function signature, and adding four
mutants for the new assertions (17 → 21). A pre-existing flaky test also had
to be stabilised before the rerun: `agent_change_broadcast_round_trips` in
`agent_watch.rs` read the first event from the process-global
`AGENT_CHANGE_TX` broadcast, which `change_via_global_broadcast_is_fanned_out`
in `agent_rad_watch.rs` also publishes to, so it intermittently received
`"agent-z"` instead of its own `"some-agent"`. It now drains until its own
marker arrives and panics if it never does. A flaky baseline would make every
mutant appear killed, so the 21/21 result is only meaningful after that fix.
Final gates: `cargo fmt --all --check`, `cargo clippy --workspace
--all-targets -- -D warnings` (0 warnings), `scripts/compat_check.py`, the five
targeted suites, and `cargo test --workspace --exclude
batata-integration-tests` = **4032 passed / 0 failed / 34 ignored**.

Known, deliberately out-of-scope residuals: (1) batata's advertised
`versionRange` grammar is `1.x` / `^1.2.3`, not GA's Maven-style
`[1.0.0,2.0.0)` — a pre-existing RAD discovery property, not a wire break
(the value is just a string in `bindings`); (2) the console endpoint keeps its
own wrapper and fail-loud behaviour because the console UI contract depends on
it; (3) `T-NAC-ADM-AI-003-06` stays `⬜` because that inventory tracks
**literal ports of upstream IT cases**, and the equivalent behaviour is covered
by a batata route test, not by a copied Java ITCase.

### 28.5 Counts and no-ops

`F-NAC-AISRV-001` 🟡→🟢. B.10 `1🟢/1🟡/1⛔` → `2🟢/1⛔` (67%); Nacos Total
`190🟢/1🟡/2⚪/4⛔/197` (96%) → `191🟢/0🟡/2⚪/4⛔/197` (**97%**); global
`540🟢/4🟡/29⚪/4⛔/577` (94%) → `541🟢/3🟡/29⚪/4⛔/577` (94% unchanged).
Nacos now has **no 🟡 rows**; the two `⚪` rows are baseline-out develop drift
and `⛔` rows are GA-deprecated endpoints. T-ID counts unchanged (401 / 1040).
No GA wire was changed, no new ability key was declared, and no commit, push,
`--full` gate, publish, yank, archive or tag was performed.

## 29. Full-gate regression fix — the two distinct Agent version-list contracts

### 29.1 Trigger

`./scripts/regression.sh --full` (`reports/regression/20261112-195251`)
finished **GATE FAILED, blockers=7, known=0**: `integration|nacos` plus all six
matrix combinations. All seven shared one cause:
`NacosAiA2aTest.testAgentVersionManagement` threw
`NacosDeserializationException` because GA 3.3.0's
`A2aMaintainerServiceImpl.listAllVersionOfAgent` decodes
`Result<List<a2a.AgentVersionDetail>>`, while batata answered with
`Result.data` = `START_OBJECT` (an ARD `Page`). The nacos suite reported
531 tests / 0 failures / **1 error**; the previous full gate
(`20261110-072516`) had 0 errors. Everything else in that gate passed
(fmt, check, unit 3330/0, rust and consul integration, matrix coverage).

### 29.2 GA 3.3.0 evidence (baseline `b64bc9118`)

| Endpoint | GA controller | `Result.data` shape |
|----------|---------------|---------------------|
| `/v3/admin/ai/a2a/version/list` | `A2aAdminController.listAgentVersions` (`@GetMapping("/version/list")`) | `List<a2a.AgentVersionDetail>` |
| `/v3/console/ai/a2a/version/list` | `ConsoleA2aController.listAgentVersions` (`@GetMapping("/version/list")`) | `List<a2a.AgentVersionDetail>` |
| `/v3/admin/ai/agents/versions` | `AgentAdminController.listVersions` (`@GetMapping("/versions")`) | `Page<agent.AgentVersionSummary>` |
| `/v3/console/ai/agents/versions` | `ConsoleAgentController.listVersions` (`@GetMapping("/versions")`) | `Page<agent.AgentVersionSummary>` |

The two families coexist in GA and are not aliases. Client-side evidence:
`A2aMaintainerServiceImpl.listAllVersionOfAgent` decodes
`Result<List<AgentVersionDetail>>` from the a2a path, while
`AgentMaintainerServiceImpl.listAgentVersions` decodes
`Result<Page<AgentVersionSummary>>` from the agents path. The array element
`a2a.AgentVersionDetail` carries `version`, `createdAt`, `updatedAt` and a
boolean `isLatest()` getter (Jackson spells it `latest`); the Rust
`batata-maintainer-client` DTO spells the same flag `isLatest`. Both spellings
are emitted: GA's `Jackson2JsonAdapterDelegate.createObjectMapper()` disables
`FAIL_ON_UNKNOWN_PROPERTIES` (and `Jackson3JsonAdapterDelegate` does the same),
so Java ignores the extra field while the Rust client consumes it. The failing
case also predates the regression — `testAgentVersionManagement` entered the
suite in `0f527a4c` (2026-03-30), and the 2026-11-10 full gate ran it with
0 errors while batata still answered with an array.

### 29.3 Root cause

`02e7cc4b` (batch 12, 2026-11-11) changed
`A2aAgentService::list_versions` from `Vec<VersionDetail>` to
`Page<AgentVersionSummary>` to align the new ARD `/agents/versions`
endpoints. The legacy A2A handlers
(`batata-server/src/api/v3/admin/ai/a2a.rs::list_versions`,
`batata-console/src/v3/ai_a2a.rs::list_versions`) call the same trait method;
their bodies were not changed and are byte-identical to the pre-batch-12
versions, so they started serialising the Page too. The older green gate
predates that commit. The `serde_with` removal in the same working tree is
unrelated (it only touches `batata-config`'s config model).

### 29.4 Fix

* `batata-common/src/model/ai/a2a.rs`: new `A2aAgentVersionDetail` DTO — GA
  camelCase `version`/`createdAt`/`updatedAt` plus both `isLatest` (Rust
  client) and `latest` (GA Jackson) spellings of the flag — with
  `from_page(Page<AgentVersionSummary>)` and `from_registered_agent()`.
  `from_page` preserves the service's newest-first order and marks the first
  `online` row as latest, matching GA's `latestVersion(agent)`.
* `/v3/admin/ai/a2a/version/list` and `/v3/console/ai/a2a/version/list`
  project `list_versions`' Page back into `Result<List<...>>`. The admin
  in-memory-registry fallback is projected too, so both branches answer with
  the same GA array envelope.
* `/v3/{admin,console}/ai/agents/versions`, the Rust
  `agents_list_versions` Page decoder and every internal `.page_items` caller
  are **unchanged**: that Page shape is the correct GA contract.
* §9.2's historical claim that batata returned a plain array where GA wanted
  a `Page` is re-worded with its batch-12 follow-up instead of being left as
  a present-tense statement.

### 29.5 Validation

* Mutants (`/tmp/batata_a2a_version_mutants.py`): **12/12 killed**, all
  compile-safe, every replacement target unique, all three source files
  byte-restored. The mutants cover both handlers leaking the Page, the
  fallback leaking raw `RegisteredAgent` entries, empty arrays,
  latest-version selection, both flag spellings, camelCase field names, and
  timestamp / version projection.
* Targeted suites: 5 DTO unit tests, 3 admin route tests (including the
  no-service fallback), 6 console agent route tests (including the new
  console A2A case).
* Gates: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets
  -- -D warnings` (0 warnings), `scripts/compat_check.py` (577 F / 1040
  T-ID, nacos 191/191 anchored), `git diff --check`, and
  `cargo test --workspace --exclude batata-integration-tests` = **4042 passed
  / 0 failed / 34 ignored** (+10 cases, no case-count regression).

### 29.6 Harness false red and the final full gate

A second `--full` (`20261112-231036`) still reported
`integration|nacos: suite failed (rc=1)` with the same `START_OBJECT` error,
although the A2A projection was already in the tree. `logs/startup.log` showed
`CMD: .../target/release/batata-server`: the standalone branch of
`scripts/startup.sh` ignored the `BINARY` override that `scripts/test.sh`
passes for `sdk --quick` (debug) and preferred any existing release binary.
`regression.sh::ensure_server_binary()` relinks only the debug executable, so
the integration suites ran a pre-fix release build. The cluster branch of
`startup.sh` already honoured `BINARY`. The matrix stage rebuilt release itself
and all six combinations passed, which independently confirmed the wire fix.

Fix: the standalone lookup now takes an explicit `BINARY` first, resolves it to
an absolute path, and fails with `error_exit` when the override is not
executable instead of silently falling back. `bash -n` and a selection probe
both pass; this also makes `RELEASE=1` behave as documented.

Final `--full` (`reports/regression/20261113-005222`): **GATE PASSED,
blockers=0, known=0**. fmt clean; check 0 errors / 0 warnings; unit
3333 passed / 0 failed; integration rust, nacos and consul all rc=0, with the
Nacos Java suite at 531 tests / 0 failures / 0 errors / 8 skipped; matrix 6
combinations with every coverage anchor at its full case count. The archived
`startup.log` now records the debug binary. Generated `sdk-tests/*/TEST_REPORT.md`
and `conf/cluster.conf` were restored after the run.

## 30. Apollo user-management and PAT runtime alignment (2026-11-17, committed `1162f975`)

This batch closes the audit gaps found in `batata-plugin-apollo`'s Portal user-management surface. It is an implementation + validation round, **not an inventory recount**: no F-ID status marker or T-ID status changed (577 F / 1040 T-ID, Apollo 199 / 85%).

### 30.1 User-management alignment

* The DDL-only `apollo_authorities`, `apollo_user_token_audit`, `apollo_audit_log`, `apollo_audit_log_data_influence` and `apollo_consumer_audit` tables now have entities, persistence traits, RocksDB and SQL implementations, and services on both backends.
* `PortalBootstrapService` idempotently seeds the `apollo` admin, the `superAdmin` server config, and system authorities / roles / permissions. OpenAPI permission, role, user, token and audit handlers now read and write real rows instead of fixed values or no-ops.
* `POST /openapi/v1/user/login` exchanges username/password for an upstream-shaped PAT (`apollo_pat_{prefix}_{secret}`). `X-Apollo-Token`, Bearer PAT and legacy user-token aliases are validated whenever presented, including when global OpenAPI auth is off; every PAT scope is ANDed with RBAC (superadmins included). `/user-tokens/current`, `/current/capabilities` and `/whoami` are now registered, and PAT requests plus management writes are audited.

### 30.2 PAT runtime parity

* `TokenScope` mirrors upstream `Env.transformEnv` normalization (`PROD`→`PRO`, `FWS`→`FAT`, trim + uppercase, unknown unchanged) and enforces `envs` / `namespaces` in the middleware data-path guard (upstream `shouldHideConfigToCurrentUser` equivalent) and in `request_has_permission` targets. Scope checks run before the superadmin short-circuit so a scoped PAT cannot bypass RBAC constraints.
* `rateLimit` is persisted from token-create requests and enforced by a bounded per-prefix token bucket (20,000 entries / 1h idle expiry) returning 429 — the upstream Guava `RateLimiter` equivalent. Successful authentication writes `lastUsedTime` / `lastUsedIp` / `lastUsedUserAgent` on both backends.

### 30.3 Validation

* Mutants: 15/15 killed across the round and its post-gate fixes — 6 for user-management guards (explicit-token validation with auth off, password verification, PAT scope fail-closed, scope ANDed with RBAC, consumer-role permission resolution, login audit), 6 for runtime guards (env alias, namespace matching, request-path guard, permission target, rate limit, last-used write), and 3 for the post-gate regressions (bare SHA-256 password format, 64-char seed width, placeholder consumer-token compatibility). All mutated files were byte-restored.
* Tests: Apollo suite green (`user_auth_test` 10 cases); `cargo test --workspace --exclude batata-integration-tests` = **4115 passed / 0 failed / 33 ignored** (+52 over the pre-round 4063 baseline).
* Gates: `cargo fmt --all -- --check`, `cargo check --workspace --all-targets`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` (577 F / 1040 T-ID, Nacos 191/191 anchored) — all clean.

### 30.4 Documentation sync and pending gate

* `docs/compat/apollo/features.md` records both round summaries; the 08-31 orphan-migration note now points to the 11-17 superseding round. The stale `always true` / `no role store populated` comments in `openapi.rs` were removed. The root `README.md` Apollo figure was corrected from `~81%` to `~85%` to match `docs/compat/README.md` (which `compat_check.py` verifies). `docs/compat/apollo/tests.md` stays unchanged: the new cases are batata-native guards, so the 401 / 1040 T-ID mapping is unaffected.
* The round was committed as `1162f975` and pushed to gitee. The origin push was blocked at that moment by the local proxy (`CONNECT tunnel failed, response 502`, direct connect also times out) — a network issue, not a code failure; the proxy condition later cleared and both remotes were dual-pushed through `3874d341` (see §37.11). A clean `--full` was launched on that commit and exposed two regressions, fixed in §31.

## 31. Full-gate regressions from the Apollo user-management round

`reports/regression/20261117-173135/report.md` (commit `1162f975`, clean tree) recorded **GATE FAILED, blockers=30**: fmt, check, unit (3401/0) and all three integration suites passed, but all six matrix combinations failed. Two independent causes were found in the new Apollo code; neither was a harness artifact.

### 31.1 SQL startup failed on the seeded password

`seed Apollo portal user management: Query Error: value too long for type character varying(64)`. `PortalBootstrapService` wrote `sha256:<64 hex>` (71 chars) into `apollo_users.password`, which is `varchar(64)` upstream. Every SQL-backed combination therefore died at startup, so all six SDK suites were reported as "missing from the run".

Fix: seed the bare 64-char hex digest (upstream Apollo's SHA-256 representation, already accepted by `ApolloPasswordEncoderFactory`); `UserService::verify_password` now accepts both the bare digest and the legacy prefixed form. Guards: a unit test for bare-hex verification and a persistence test asserting the seeded password is exactly 64 hex chars.

### 31.2 Apollo Java SDK got 401 on a placeholder consumer token

With `APOLLO_OPENAPI_AUTH_ENABLED=false`, the SDK still sends `Authorization: admin` (no matching `apollo_consumer_token` row). The historical middleware short-circuited when auth was disabled; the user-management rewrite instead validated every presented token as a consumer token and returned 401. Fix: on data paths, an unrecognized non-explicit token falls back to the compat admin identity when global auth is off; explicit `X-Apollo-Token` / `user-token` / `token` values remain fail-closed, and auth-enabled deployments still require a real consumer token. Guard: a new HTTP-level test with auth disabled and a placeholder Authorization header.

### 31.3 Validation and follow-up

* 3/3 new mutants killed (bare-hex verification, 64-char seed width, placeholder-token fallback); every mutated file byte-restored.
* `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` (577 F / 1040 T-ID), Apollo suites and `cargo test --workspace --exclude batata-integration-tests` = **4115 passed / 0 failed / 33 ignored** — all clean.
* Generated `sdk-tests/*/TEST_REPORT.md` from the failed run were restored with `git restore`.
* Fixes were committed as `8e428e76` and pushed to both remotes. Follow-up full runs are recorded in §32.

## 32. Bootstrap idempotency follow-up: SQL dialect and no-op semantics

The clean full on `8e428e76` (`reports/regression/20261117-182706`, blockers=19) still failed because concurrent cluster nodes raced while seeding RBAC rows: PostgreSQL aborted nodes 2/3 with `duplicate key value violates unique constraint "uk_apollo_role_permission_roleid_permissionid_deletedat"`. Missing nodes surfaced downstream as watch failures and missing SDK case counts. Commit `27583a13` made the seeds conflict-tolerant and added repeat/concurrent bootstrap tests, but the next clean full (`reports/regression/20261117-194216`, blockers=25) exposed two defects in that first implementation:

* `OnConflict::columns(...).do_nothing()` emits the invalid MySQL clause `ON DUPLICATE KEY IGNORE` (error 1064 near `IGNORE`), so standalone/cluster MySQL never became ready.
* SeaORM 2 reports a no-op conflict insert as `DbErr::RecordNotInserted`. Calling plain `exec()` made nodes 2/3 exit with `seed Apollo portal user management: None of the records are inserted` on PostgreSQL, collapsing cluster formation, watch tests and Nacos Java coverage.

Fix: a single `insert_if_absent` helper in `persistence/sql/portal.rs` now uses SeaORM 2's `on_conflict_do_nothing_on`, which emits `ON DUPLICATE KEY UPDATE id = id` on MySQL and `ON CONFLICT (...) DO NOTHING` on PostgreSQL, and dispatches through `TryInsert` so a conflict is a normal outcome. All six seeded-entity upserts go through the helper. A backend SQL-shape unit test covers both dialects; the invalid-SQL mutant is killed.

Validation: Apollo unit/integration suites green; `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` (577 F / 1040 T-ID) and `cargo test --workspace --exclude batata-integration-tests` = **4117 passed / 0 failed / 33 ignored** all clean. A clean `--full` on the fix commit is required before closing this item.

## 33. Consul ACL control-plane parity hardening (2026-11-18, committed `3874d341`)

Backend-only follow-up to the Apollo-style audit. `batata-ui` was running its own e2e suite and was **not touched**. Upstream Consul was re-read at `7574cf237e`: `agent/consul/acl_endpoint.go` gates ACL admin RPCs with `ACLReadAllowed`/`ACLWriteAllowed`, calls `validator.ValidateLogin` before minting a login token (`agent/consul/acl_endpoint.go:2144`), redacts `SecretID` unless the caller has `ACLWrite` (`agent/structs/aclfilter/filter.go:648,679`), and checks token expiry on use. The earlier route-surface claim that the UI was missing `/v1/peering/token/generate` or plural `/v1/acl/binding-rules/{id}` was corrected: those mismatches were on the UI side, while the plugin matched upstream `/v1/peering/token` and singular `/v1/acl/binding-rule/{id}`.

### 33.1 Fixes

* `crates/batata-plugin-consul/src/acl.rs`: `ParsedRules` gained `acl_rules` and `ResourceType::Acl`; the built-in `global-management` policy now carries bare `acl = "write"`. Bare ACL scalars are parsed before the HCL block scanner and stripped from that scanner — otherwise the quote around `"write"` made the scanner swallow every following block, a regression caught and fixed during validation.
* `authorize_acl_admin()` / `can_reveal_acl_secrets()` resolve the request token (including the configured default agent token), reject missing/unknown/expired tokens, and require `acl:read` for reads / `acl:write` for writes. `get_token()` and `resolve_request_token()` now fail closed for expired or unparseable `expiration_time`. All of this is a no-op when ACL is disabled, preserving the SDK matrix posture.
* `POST /v1/acl/login` no longer mints a token for an arbitrary bearer string when ACLs are enabled. `oidc::validate_login_jwt()` verifies RS/PS/ES/EdDSA signatures against exactly one upstream key source (`JWTValidationPubKeys`, `JWKSURL` or `OIDCDiscoveryURL`), enforces `JWTSupportedAlgs` / `BoundIssuer` / `BoundAudiences`, applies the leeway defaults, and maps claims for binding-rule selectors. Login mints through `create_token()` so Raft replication and `max_token_ttl` apply uniformly. Unsupported auth-method types fail closed with 400; invalid credentials return 401.
* Token list/read/self and auth-method reads redact `SecretID` / `OIDCClientSecret` to `<hidden>` without `acl:write`. `AclService::list_tokens()` now returns stored secrets and leaves redaction to the HTTP layer, matching upstream. Writes (create/clone/bootstrap/login/callback) still return secrets to the caller.
* `crates/batata-plugin-consul/src/api/v1/acl.rs`: `/v1/acl` is wrapped in an Actix `from_fn` guard. Bootstrap, login/logout, OIDC auth-url/callback, token/self and authorize remain public to the guard; every other ACL route is authorization-gated.

### 33.2 Validation

* Targeted mutants (`/tmp/batata_acl_mutants.py`): **6/6 killed** — ACL admin authorization always-allowed, JWT validation no-op, token redaction no-op, expiry check always-false, ACL scalar left in block scanner, and global-management policy without `acl:write`. All mutated files were byte-restored and rebuilt after touching, so no mutant binary was reused.
* Tests: `cargo test -p batata-plugin-consul --lib` = **719 passed / 0 failed / 0 ignored** (+11 cases: 5 JWT validation, 5 ACL HTTP security, 1 parser regression). Existing ACL-disabled SDK-posture tests remain green.
* Gates: `cargo fmt --all`, `cargo clippy -p batata-plugin-consul --all-targets -- -D warnings`, `cargo check --workspace --all-targets`, `python3 scripts/compat_check.py` (577 F / 1040 T-ID; Nacos 191/191 anchored), and `git diff --check` clean. `cargo test --workspace --exclude batata-integration-tests` = **4131 passed / 0 failed / 33 ignored** (+16 over the 4115 baseline).
* No full/matrix/SDK run was launched: the frontend task is using the ports for its own e2e suite, and this round deliberately stayed backend-only. No F-ID/T-ID status or compat count changed (577 F / 1040 T-ID).
* The round was committed as `3874d341` and pushed to `gitee/main`. The `origin` push was initially blocked by the proxy (`CONNECT tunnel failed, response 502`, direct GitHub connect also timed out — a network issue, not a code failure), but it later succeeded: `git ls-remote origin refs/heads/main`, `git ls-remote gitee refs/heads/main` and the `origin/main` reflog (`2026-11-18 22:02:26 +0800: update by push`) all confirm `origin/main` = `gitee/main` = `3874d341`. The earlier "origin pending / 502" notes in this report and the 2026-11-18 work log are therefore obsolete; §37.10 was corrected and §37.11 records the evidence. Per the explicit instruction to commit first and only run `--full` after the frontend task is fully complete, no clean full has been launched on this commit yet.

## 34. P2 data plane: real ADS gRPC server and Envoy protobuf resources (2026-11-18)

Backend-only continuation of the Consul mechanism-level audit (§33). The audit classified batata as a high-fidelity Consul **HTTP/protocol compatibility layer** over a single shared Raft group, not a mechanism-level clone of Consul's distributed kernel. The user selected P2 first ("启动P2内容的支持数据面要补齐") from the recommended P0→P3 priority list. This round takes the "support the data plane" branch: make a real Envoy able to connect to batata over ADS and receive **decodable protobuf resources**, instead of documenting xDS as a simulation. `batata-ui` was not touched.

### 34.1 What was actually broken

`batata-mesh` exposed an HTTP/2 placeholder that returned an empty `200` body with `grpc-status: 0` — no gRPC service was registered, so no Envoy could ever connect. Independently, `DiscoveryResponse.resources` was built by serializing native Rust structs to **JSON** and placing those bytes in `google.protobuf.Any.value`. Envoy expects protobuf-encoded `envoy.config.cluster.v3.Cluster` / `envoy.config.endpoint.v3.ClusterLoadAssignment` there, so even a working transport would have been unusable. `build.rs` had proto compilation disabled and `proto/eds.proto` was missing the `google/protobuf/struct.proto` and `google/protobuf/any.proto` imports required by `Metadata.filter_metadata`.

### 34.2 Fixes

* `crates/batata-mesh/build.rs`: `tonic_prost_build::configure()` now compiles `xds.proto`, `eds.proto`, `cds.proto` into the ADS service plus Envoy v3 `discovery` / `cluster` / `endpoint` modules. `crates/batata-mesh/src/xds/generated.rs` includes them through `tonic::include_proto!` with **scoped** `#![allow(missing_docs)]` / `#![allow(clippy::all)]` (prost generates a nested `cluster` module that trips `clippy::module_inception` under `-D warnings`). `tonic-prost` and `prost-types` were added as runtime dependencies.
* `crates/batata-mesh/src/ads.rs` (new): `BatataAdsService` implements the generated `AggregatedDiscoveryService` trait. `to_wire_response()` wraps each encoded resource in `prost_types::Any { type_url, value }`; `stream_aggregated_resources()` registers a server-side push channel via `xds_server.register_stream(&id)`, sends request-driven responses, forwards snapshot pushes on the **same stream**, and unregisters on close. `delta_aggregated_resources()` maps delta requests and wraps delta `Resource` payloads the same way.
* `crates/batata-mesh/src/grpc.rs`: the empty HTTP/2 placeholder (`XdsGrpcServer`, `handle_connection`, `handle_request`) was deleted. `start_xds_grpc_server()` now runs a real tonic `Server::builder().add_service(...).serve_with_shutdown(...)`. The legacy handwritten delta path also uses the protobuf encoder and skips unsupported resource types.
* `crates/batata-mesh/src/xds/encode.rs` (new): `encode_resource(resource_type, NativeResource)` produces real Envoy protobuf bytes. CDS sets `name`, `DiscoveryType::Eds`, `LbPolicy`, `connect_timeout` and an `eds_cluster_config` pointing at ADS with `resource_api_version = V3`. EDS builds `ClusterLoadAssignment` → `LocalityLbEndpoints` → `LbEndpoint` → `SocketAddress` / `PortValue`. `encode_cluster` / `encode_endpoints` have prost decode round-trip helpers. `ResourceData.data` is now documented and used as encoded `Any.value`, not JSON.
* LDS/RDS/SDS are **intentionally skipped** (`encode_resource` returns `None`) rather than emitting invalid JSON into `Any.value`. Emitting a wrong-typed `Any` is worse than omitting the resource, because Envoy rejects the whole discovery response.

### 34.3 Validation

* `crates/batata-mesh/tests/ads_e2e.rs` (new): starts a real tonic ADS server on an ephemeral port, connects with the **generated ADS client**, sends CDS/EDS `DiscoveryRequest`s and decodes `Any.value` with prost. Verifies `Cluster.name == "payments"`, `DiscoveryType::Eds`, `connect_timeout.seconds == 3`, the ADS EDS config source, `ClusterLoadAssignment.cluster_name`, endpoint count / locality / weight, and that snapshot updates arrive as pushes without a new request. 3/3 passed.
* Targeted mutants (`/tmp/batata_p2_mutants.py`): **6/6 killed** — `encode_resource` returning `None` for clusters, CDS regressing to JSON, `to_wire_response` dropping `Any.value`, server using JSON again for CDS, EDS encoder dropping endpoints, and ADS stream not registering for pushes. Every mutated file was byte-restored and touched before the next run so no stale mutant binary was reused. A negative test (`test_json_is_not_a_valid_cluster_payload`) asserts JSON cannot be decoded as a `Cluster`.
* Gates: `cargo fmt --all`; `cargo test -p batata-mesh` = **80 lib + 3 integration passed**; `cargo clippy -p batata-mesh --all-targets -- -D warnings` clean; `cargo check --workspace --all-targets` clean; `cargo test --workspace --exclude batata-integration-tests` = **4140 passed / 0 failed / 33 ignored** (+9 over the 4131 baseline); `python3 scripts/compat_check.py` OK (577 F / 1040 T-ID, Nacos 191/191 anchored); `git diff --check` clean. No compat F-ID/T-ID status or count changed.

### 34.4 Wire-fidelity check against upstream Envoy

The three checked-in `.proto` files are **hand-written minimal subsets**, not vendored upstream Envoy protos; they import only `google/protobuf/*` well-known types and define helper messages locally. Protobuf `Any.value` is interpreted by the receiver's own descriptor, so a real Envoy can only decode these bytes if the **field numbers** match upstream. This was verified field-by-field against `envoyproxy/envoy@main` (`api/envoy/config/cluster/v3/cluster.proto`, `.../endpoint/v3/endpoint.proto`, `.../endpoint/v3/endpoint_components.proto`, `.../core/v3/config_source.proto`, `.../core/v3/address.proto`) for exactly the fields `encode_cluster` / `encode_endpoints` emit:

| Message | Local / upstream field numbers | Verdict |
| --- | --- | --- |
| `Cluster` | `name=1`, `type=2`, `eds_cluster_config=3`, `connect_timeout=4`, `lb_policy=6` | match |
| `EdsClusterConfig` | `eds_config=1`, `service_name=2` | match |
| `ConfigSource` | `path=1`, `api_config_source=2`, `ads=3`, `initial_fetch_timeout=4`, `self=5`, `resource_api_version=6` | match |
| `ApiVersion` | `AUTO=0`, `V2=1`, `V3=2` | match |
| `ClusterLoadAssignment` | `cluster_name=1`, `endpoints=2`, `policy=4` | match |
| `LocalityLbEndpoints` | `locality=1`, `lb_endpoints=2`, `load_balancing_weight=3`, `priority=5`, `proximity=6` | match |
| `LbEndpoint` | `endpoint=1`, `health_status=2`, `metadata=3`, `load_balancing_weight=4`, `endpoint_name=5` | match |
| `SocketAddress` | `protocol=1`, `address=2`, `port_value=3`, `named_port=4`, `resolver_name=5`, `ipv4_compat=6` | match |

An initial suspicion that local `LocalityLbEndpoints.priority=5` was wrong was checked and **dismissed** — upstream also uses `5` (field `4` is not used there). Caveats: comparison is against upstream `main`, not a pinned Envoy release; no real Envoy binary has been run; and because the local protos are subsets, any field not defined locally simply cannot be emitted. So CDS/EDS wire fidelity is evidence-backed for the emitted subset, not a blanket claim of full Envoy proto compatibility.

### 34.5 Deliberate boundary and pending work

This is a **transport + wire-format** milestone, not a full Connect data plane. Still out of scope: LDS/RDS/SDS proto definitions and their encoders; config-entry / intentions / discovery-chain → LDS/RDS/RBAC wiring (P2-C), so L7 splitter/router/resolver and intentions do **not** yet influence Envoy; Connect CA lifecycle and SDS-delivered mTLS; and an end-to-end run with a real Envoy binary (verification here uses the generated tonic client). No commit, push, `--full`, matrix, SDK or perf run has been performed for this batch — the frontend task still owns the ports and the user explicitly deferred the clean full until it is fully complete.

## 35. P2-C read-only source audit: why config entries / intentions never reach Envoy (2026-11-18)

A read-only pass mapped the gap between Consul config entries / intentions / discovery chains and the xDS data plane. **No files were modified.** The conclusion: the two subsystems exist in parallel and are connected **only** through a naming-store → CDS/EDS bridge. This is the evidence base for the P2-C scope decision.

### 35.1 Dependency direction constrains where the bridge can live

`crates/batata-plugin-consul/Cargo.toml:18` depends on `batata-mesh`; `crates/batata-mesh/Cargo.toml` has **no** Consul/plugin dependency. The arrow is `consul → mesh`, so the mesh crate cannot read Consul state by construction. Any config-entry → xDS bridge therefore has to live in the Consul plugin (where `src/xds_sync.rs` already is), not in `batata-mesh`.

The only live path is `xds_sync.rs::build_snapshot()` (`:239-298`): it scans `ConsulNamingStore` and ends at `ResourceSnapshot::with_resources(clusters, endpoints)` (`:297`), which leaves `listeners` / `routes` empty. `snapshot.rs:71` does have a `with_all_resources(...)` that could fill all four, but nothing calls it. `plugin.rs:969-975` constructs `ConsulSyncBridge::new(naming_store, xds_server)` — the config-entry service, `ConsulConnectService` and the CA/intention service are **never passed** to the bridge.

### 35.2 What exists on the Consul side (all HTTP-only)

| Surface | Implementation | Real persistence | Consumer |
| --- | --- | --- | --- |
| Config entries (14 kinds incl. `service-router` / `service-splitter` / `service-resolver` / `service-intentions`) | `src/config_entry.rs` (`SUPPORTED_KINDS`:33-48, generic `extra: HashMap<String, Value>`:50-74) | Yes — `DashMap` + RocksDB + Raft (`with_rocks`:158, `with_raft`:203, write-through:308-327) | Only `catalog.rs:1611` / `health.rs:1037` for `merge-central-config` |
| Legacy intentions (L4/L7) | `src/connect_ca.rs` (`check_intention`:1055, `authorize`:1195, HTTP/L7 permission helpers:1232-1297) | Yes — `DashMap` + RocksDB + Raft (`:405-432`, `:546-573`) | Only `/v1/intentions/check` & `/match` HTTP handlers |
| Discovery chain | `src/connect.rs::get_discovery_chain()`:575 — real assembly from router/splitter/resolver/defaults, returned at `:811-825` | Derived from config entries | Only `GET/POST /v1/discovery-chain/{service}` handlers |

Two semantic gaps worth noting: `validate_config_entry()` (`:387-399`) structurally validates only 5 kinds, so `service-intentions` is accepted and persisted as opaque JSON with **no validation**, and there is **no** `ConfigEntry → Intention` conversion — `service-intentions` appears in only two lines in the whole plugin. Also `check_intention()` defaults to **allow** when nothing matches (`:1077-1086`), so intentions are an HTTP query API today, not data-plane enforcement. There is no `envoy.config.rbac.v3` proto and no `envoy.filters.*.rbac` config anywhere; the only `rbac` code in the repo is `batata-auth`'s control-plane user/role RBAC.

**Sharpest contradiction:** `src/connect.rs:24-38` / `:76-85` produces an Envoy bootstrap whose `dynamic_resources` asks for `lds_config` over ADS, but §34 established that no LDS resource can currently be encoded or pushed. An Envoy started from that bootstrap cannot complete listener warming.

### 35.3 Every place that yields empty LDS/RDS

1. `xds/encode.rs:24-32` — `encode_resource()` returns `None` for `Listener` / `Route` / `Secret` / `Runtime`.
2. `server.rs:379-404` and `:407-431` — `get_listener_resources` / `get_route_resources` `filter_map` on that `None`, so all entries are dropped.
3. `server.rs:148-160` — `notify_client` pushes **CDS + EDS only**; no `send_listener_response` / `send_route_response` exists.
4. `grpc.rs:1161-1163` — delta xDS returns `Vec::new()` for LDS/RDS/SDS.
5. `snapshot.rs:56-68` — `with_resources()` leaves listeners/routes empty (the constructor the bridge uses).
6. `sync.rs:404-416` — `generate_listeners` / `generate_routes` false → explicit empty vectors (defaults are true, but the generated native structs still cannot be encoded).
7. `server.rs:303-311` — SotW `handle_request` rejects `Secret` / `Runtime` outright.

`ResourceType` lives in `xds/mod.rs:30-43` (not `types.rs`); LDS/RDS/SDS/Runtime type URLs are declared as **string constants only** (`:13-25`), with no proto message behind them. A strict grep for `unimplemented!|todo!|TODO|FIXME|stub` across `batata-mesh` returns **0** — incompleteness is expressed through comments and empty returns, not panic macros.

### 35.4 The real blocker: no vendored Envoy proto tree

`build.rs` compiles exactly three protos with a single include path `&["proto/"]`. Real upstream LDS/RDS/HCM/RBAC protos import `envoy/config/core/v3/*`, `validate/validate.proto` (PGV), `udpa/annotations/*`, `envoy/annotations/*`, `xds/annotations/v3/*` and `google/api/annotations.proto` — **none are vendored** in this repo (the only five `.proto` files are the three mesh ones plus `raft.proto` and `nacos_grpc_service.proto`). Protoc well-known types *are* available (`google/protobuf/any/duration/wrappers/struct` already compile), which is exactly why the existing hand-rolled minimal `cds.proto` / `eds.proto` work. So P2-C has two viable proto strategies: continue the hand-rolled minimal-subset approach (small, consistent with the repo, but every field number must be verified against upstream as in §34.4), or vendor the real Envoy API tree (correct by construction, but adds a large generated dependency surface and PGV/udpa includes).

This section is an audit only: no P2-C code, commit or test run has been started. The scope/strategy decision is pending user confirmation.

**Follow-up:** the user subsequently chose the hand-rolled minimal-proto strategy; the implementation and its verification are recorded in §36 below.

## 36. P2-C: minimal LDS/RDS protos and the discovery-chain → RDS bridge (2026-11-18, uncommitted)

After §35, the user chose **"手写最小 proto（推荐）"**: continue the checked-in hand-written Envoy proto subset instead of vendoring the full upstream Envoy API tree, instead of switching back to P0/P1 kernel correctness, and instead of committing the P2 checkpoint as-is. This round closes the sharpest contradiction from §35 — `connect.rs:24-38` / `:76-85` bootstraps Envoy with `lds_config` over ADS while the server could not encode or push a single LDS/RDS resource, so listener warming could never complete. Scope is backend-only; `batata-ui` was not touched.

### 36.1 Wire numbers verified before writing any proto

As in §34.4, `Any.value` is decoded by the receiver's own descriptor, so **field numbers**, not local Rust names, decide whether Envoy can read the payload. `curl` to `raw.githubusercontent.com` failed with `LibreSSL SSL_connect: SSL_ERROR_SYSCALL` and WebFetch of the large upstream protos truncated the field lists, so the numbers were taken from a locally available vendored Envoy/Istio API proto tree under the **Nacos build directory** (`/Users/terry/work/github/easynet-cn/nacos/istio/target/protoc-dependencies/0051214e9070954ca8484eed76648ce3`, 528 `.proto` files), not from Nacos implementation sources; it was cross-checked against `envoyproxy/envoy@main`. No real Envoy binary had been run at that point; §37.13 and §37.15 later exercised the served subset with Envoy v1.38.

| Message | Emitted field numbers | Verdict |
| --- | --- | --- |
| `Listener` | `name=1`, `address=2`, `filter_chains=3`, `default_filter_chain=25` | match |
| `Filter` / `FilterChain` | `Filter.name=1`, `typed_config=4`; `FilterChain.filter_chain_match=1`, `filters=3`, `name=7` | match |
| `FilterChainMatch` | `destination_port=8`, `prefix_ranges=3`, `transport_protocol=9`, `application_protocols=10`, `server_names=11` | match |
| `RouteConfiguration` | `name=1`, `virtual_hosts=2`, `internal_only_headers=3` | match |
| `VirtualHost` | `name=1`, `domains=2`, `routes=3` | match |
| `Route` | `name=14`, `match=1`, `route=2`, `redirect=3`, `direct_response=7` | match |
| `RouteMatch` | `prefix=1`, `path=2`, `case_sensitive=4`, `headers=6`, `safe_regex=10` | match |
| `RouteAction` | `cluster=1`, `cluster_header=2`, `weighted_clusters=3`, `prefix_rewrite=5`, `host_rewrite_literal=6`, `timeout=8`, `retry_policy=9` | match |
| `WeightedCluster` / `ClusterWeight` | `clusters=1`, `runtime_key_prefix=2`, `total_weight=3`; `name=1`, `weight=2` | match |
| `HttpConnectionManager` | `codec_type=1`, `stat_prefix=2`, `rds=3`, `route_config=4`, `http_filters=5` | match |
| `Rds` / `HttpFilter` | `config_source=1`, `route_config_name=2`; `name=1`, `typed_config=4` | match |
| `CodecType` / `TcpProxy` | `AUTO=0`, `HTTP1=1`, `HTTP2=2`, `HTTP3=3`; `stat_prefix=1`, `cluster=2` | match |

`Route.name = 14` and `WeightedCluster.total_weight = 3` are the two easiest to get wrong; both are copied verbatim from upstream. Caveat is the same as §34.4: comparison is against upstream `main` / that vendored snapshot, not a pinned Envoy release; no real Envoy binary had been run at that point (§37.13 and §37.15 later verified the served subset with Envoy v1.38); and a local subset can only emit the fields it defines.

### 36.2 What was implemented

* Four new checked-in protos — `crates/batata-mesh/proto/lds.proto` (76 lines), `rds.proto` (84), `hcm.proto` (57), `tcp_proxy.proto` (17). All are minimal wire-compatible subsets importing only protobuf well-known types; no PGV / udpa / envoy annotation tree is vendored.
* `build.rs` now compiles **seven** protos; `xds/generated.rs` adds `listener` / `route` / `http_connection_manager` / `tcp_proxy` modules; `xds/mod.rs` adds the HCM, TCP-proxy and router filter type URLs. `eds.proto` keeps the `struct.proto` / `any.proto` imports from §34.
* `xds/encode.rs` adds `encode_listener` / `encode_route` / `encode_http_connection_manager` / `encode_tcp_proxy` plus prost `decode_*` round-trip guards. `encode_resource()` now returns real bytes for `Listener` / `Route` and `None` only when a listener has no encodable filter. HCM points `rds.config_source` at ADS with `resource_api_version = V3` and carries a terminal router filter, so an RDS reference is actually resolvable.
* `src/server.rs`: `notify_client()` pushes **CDS + EDS + LDS + RDS** on the same stream; `send_listener_response()` / `send_route_response()` were added, and `get_listener_resources()` / `get_route_resources()` no longer filter every entry out. `src/grpc.rs` delta xDS gains `Listener` / `Route` arms; SDS and Runtime still skip rather than emit an invalid `Any`.
* `crates/batata-plugin-consul/src/xds_sync.rs`: `ConsulSyncBridge::with_connect_service(...)` plus `build_discovery_route_config()`, `route_config_name()` (`<service>:routes`) and `discovery_chain_to_route_config()`. Router nodes become `RouteMatch` + `RouteAction`, splitter nodes become `WeightedCluster` with Consul relative weights normalized to percentages, resolver nodes become a single cluster. Only `http` / `http2` / `grpc` / `http3` chains are converted; a `tcp` chain returns `None` because an L7 route table would silently change TCP proxy semantics. `build_snapshot()` now uses `with_all_resources(...)`, and `build_proxy_snapshot()` adds HCM/RDS listeners for HTTP upstreams while keeping `tcp_proxy` for TCP ones.
* `crates/batata-plugin-consul/src/plugin.rs` passes `Arc::new(inner.connect.clone())` into the bridge, which is the dependency-direction-correct (`consul → mesh`) place for config-entry state to reach the data plane.

### 36.3 Skip rather than guess

A wrong-typed or JSON `Any.value` makes Envoy NACK the whole discovery response, so unsupported constructs are **omitted**, never approximated: `NetworkFilterType::Generic`, `PathMatch::Regex` / `PathTemplate`, `RouteAction::Redirect` / `DirectResponse`, `HeaderMatchType::Regex` / `Range`, multiple `methods` (which would need an OR matcher), and regex discovery-chain routes. In particular a regex path is not substituted with `prefix("/")`, which would silently match every request. SDS / Runtime protos remain absent. At this point there were still no `envoy.config.rbac.v3` protos, so intentions remained HTTP-only until §37.15.

### 36.4 Validation

* `crates/batata-mesh/src/xds/encode.rs`: 7 unit tests (CDS/EDS protobuf round-trips, LDS with TCP-proxy and HCM/RDS typed configs, RDS preserving prefix and weighted clusters, unsupported matchers skipped, JSON rejected as a `Cluster` payload).
* `crates/batata-mesh/tests/ads_e2e.rs`: 6 integration tests using the **generated tonic ADS client** against a real gRPC server — decodable CDS / EDS / LDS / RDS `Any.value`, snapshot pushes without a new request, and a single snapshot update delivering CDS + EDS + LDS + RDS on the same stream.
* `crates/batata-plugin-consul/src/xds_sync.rs`: 6 new tests — tcp chain has no RDS, http resolver → single cluster, splitter weight normalization, router path/header preservation, regex skipped, and `service-defaults(Protocol=http)` actually publishing RDS through the bridge.
* Semantic mutants (`/tmp/batata_p2c_mutants.py`): **12/12 killed**. The first run was **11/12**: `regex_path_approximated_as_prefix` survived because the guard test used a chain with no resolver node / target, so it returned `None` for the wrong reason. The fixture was fixed to be fully resolvable and a direct `route_match_from_definition(...).is_none()` assertion was added; the clean test passes and the mutant now dies. Every mutated file is byte-restored and touched so Cargo cannot reuse a mutant binary.
* Gates: `cargo fmt --all` and `cargo fmt --all -- --check`; workspace `cargo clippy --workspace --all-targets -- -D warnings`; `python3 scripts/compat_check.py`; `git diff --check`; workspace unit suite `cargo test --workspace --exclude batata-integration-tests` = **4152 passed / 0 failed / 33 ignored** (+12 over the 4140 §34 baseline), `unit_rc=0`, no `FAILED` lines. `compat_check.py` reports `577 feature rows / 1040 T-ID rows`, Nacos `191/191` anchored and `3.3.0 GA` consistent. No compat F-ID / T-ID status or total changed.

### 36.5 Boundary and remaining work

This makes LDS/RDS resources **encodable, pushable and decodable**, and makes HTTP L7 config entries (router / splitter / resolver) reach Envoy for the first time. It is still not a full Connect data plane: intentions → `envoy.config.rbac.v3` / L7 RBAC filter, `service-intentions` config entries → legacy intention store (still no conversion and no structural validation), SDS + Connect CA lifecycle / mTLS, and an end-to-end run with a real Envoy binary are all outstanding. The P0/P1 kernel-correctness items from the Consul mechanism audit (atomic `/v1/txn`, lock mutual exclusion in Raft apply, `LockDelay`, `Behavior=delete`, CAS-delete, catalog writes via Raft, `?consistent` no fallback) have not started. No commit, push, `--full`, matrix, SDK or perf run was performed for this batch — the frontend task still owns the ports and the user explicitly deferred the clean full until it is fully complete.

## 37. Two mesh paths: full source audit, Phase 0 runtime repair (2026-11-18)

### 37.1 Why this section exists

The user challenged whether the mechanism audit had compared against **Consul** at all, since the cited upstream proto tree lives under `nacos/istio/target/...` and both Nacos and Consul support a mesh. A four-domain read-only audit (Nacos/MCP path, Consul Connect path, shared layer, docs + upstream cross-check) was run before any file was changed. Verdict: **the comparison source never switched to Nacos — the implementation carrier did.**

* The mechanism audit and §§33–36 all cite upstream Consul `7574cf237e` (`/Users/terry/work/github/easynet-cn/consul`), whose `agent/xds/` golden files use `type.googleapis.com/envoy.config.cluster.v3.Cluster` and friends. DNS 8600, Serf/memberlist, anti-entropy, WAN federation, Connect CA, intentions, discovery chains, `LockDelay` and atomic txn are Consul-specific; Nacos has no counterparts.
* The tree at `/Users/terry/work/github/easynet-cn/nacos/istio/target/protoc-dependencies/0051214e9070954ca8484eed76648ce3` holds `envoy/ google/ udpa/ validate/ opencensus/ metrics.proto` — **Envoy/Istio official API protos**, not Nacos implementation code. It sits under `nacos/istio/target` only because the Nacos istio module downloads them at build time. Using it to verify field numbers was correct; §36's wording was ambiguous and is corrected here.
* `batata-mesh` was originally built for the **Nacos → Istio MCP** model (`Cargo.toml:9` "xDS protocol, Istio integration"; `lib.rs:5,17`; `conversion.rs` `NacosService` / `NacosInstance` / `istio.*` metadata; `sync.rs::NacosSyncBridge`; `architecture.md:29,72`). It is now also used as the **Consul Connect → Envoy xDS** data plane. Both speak Envoy v3 protobuf, so this is technically coherent, not a runtime bug — but it produced two coexisting bridges and mixed documentation claims.

Three naming collisions are worth recording explicitly: **MCP** = Mesh Configuration Protocol in `nacos.istio.mcp.*`, but Model Context Protocol in `docs/compat/nacos/features.md` AI-MCP rows; **xDS** vs **MCP** are different protocols; and `configuration.md:237` "Compatible with: Envoy Proxy, Istio, and any xDS-compatible service mesh" wrongly treats Istio (a control plane) as an xDS client.

### 37.2 Two paths, end to end

| | Path A: Nacos → xDS | Path B: Consul Connect → xDS |
| --- | --- | --- |
| Startup | `app_builder.rs:1078 → :865 → startup/xds.rs:83` | `spi.rs:852 → plugin.rs:707` (`start_background_tasks`) |
| Bridge | `NacosSyncBridge` (`sync.rs:216`) | `ConsulSyncBridge` (`xds_sync.rs:33`) |
| Data source | internal `HashMap` + mpsc events; `_naming_service` unused | real `ConsulNamingStore` |
| `XdsServer` | independent `Arc` (`startup/xds.rs:110`) | independent `Arc` (`xds_sync.rs:637`) |
| Port / default | 15010, `enabled=false` (`application.yml:757`) | 8502, `enabled=false` (`:652`) |
| MCP branch | `mcp/` is DTO + DashMap + mpsc only; **no gRPC protocol, no `start`/`serve`**; all 8 constructors are `#[cfg(test)]` | n/a |
| End-to-end now | **not working**: `event_sender()` / `sync_now()` have no production caller → HashMap stays empty → `sync_to_xds` returns at `sync.rs:387-389` | **P0 broken before this section**: both shutdown senders were dropped |

Upstream scale for any "full implementation" claim: Nacos `istio/` = **40 Java files / 4,580 lines**, `IstioServer.java:66-72` registers both `NacosMcpService` and `NacosXdsService` on port 18848 gated by `nacos.istio.mcp.server.enabled`, with `ApiGeneratorFactory.java:44-51` registering CDS / EDS / LDS / RDS + ServiceEntry generators. Consul `agent/xds/` = **54 files / 34,424 lines** plus `agent/proxycfg` **27,219 lines**, 38 distinct Envoy type URLs, 10 `*_ce.go` Enterprise stubs, and `agent/connect/ca/` providers (consul / vault / aws). Batata's whole `batata-mesh` crate is 10,091 lines including hand-written protos, of which 1,570 are MCP DTOs with no protocol and 759 are Istio-semantic conversion code.

### 37.3 P0: both shutdown senders were discarded (source-level, fixed in Phase 0)

Before Phase 0, `start_background_tasks()` contained:

```rust
let _shutdown_tx = bridge.start();                               // sender dropped
let (_grpc_shutdown_tx, grpc_shutdown_rx) = oneshot::channel();  // sender dropped
spawn_background(&mut handles, async move { /* uses grpc_shutdown_rx */ });
```

`ConsulPlugin` stored neither sender, and the `async move` closure did not capture them. Both receivers therefore resolved with `RecvError` as soon as `start_background_tasks()` returned:

* `xds_sync.rs::run` `select!` took the shutdown branch immediately → the **5-second sync loop exited and the snapshot was never refreshed**;
* `grpc.rs::start_xds_grpc_server` `serve_with_shutdown` saw its shutdown future complete → the **tonic ADS server stopped right after startup**.

Path A does **not** have this bug: `startup/xds.rs:29` stores `grpc_shutdown_tx` in `XdsServerHandle` and sends it in `shutdown()`. This was a Path-B-only historical defect, which means the P2/P2-C CDS/EDS/LDS/RDS work could not run in a real process.

### 37.4 Other gaps found by the audit

| Severity | Gap | Evidence |
| --- | --- | --- |
| P0 | Default snapshot published `with_all_resources(clusters, endpoints, Vec::new(), routes)` — **LDS always empty**; listeners only existed in `build_proxy_snapshot` when a connect-proxy node was connected | `xds_sync.rs` `build_snapshot`, `:141-157` |
| P1 (closed in §41) | Bootstrap used to emit `api_type: "GRPC"` (SotW) while upstream Consul uses `DELTA_GRPC`; upstream SotW is `not implemented`. Batata now emits `DELTA_GRPC`; the "no incremental diff" half was already closed by the native delta pipeline in §37.20. | `connect.rs:1006`, `bootstrap_tpl.go:319`, `server.go:301-303`, `ads.rs:228-263` |
| P1 | Path A data source disconnected (see §37.2) | `startup/xds.rs:42,47`, `sync.rs:387` |
| P1 | No SDS (`SecretType`), no intentions → `envoy RBAC` filter, no mTLS `TransportSocket` in listeners. **Correction to the verbal audit:** the Connect CA itself is implemented — `connect_ca.rs` is 2,921 lines with `/v1/connect/ca/roots`, `ca/configuration`, `ca/leaf/{id}`, SPIFFE identities and the full intentions HTTP API; `docs/compat/consul/features.md:189-208` scores that surface **16/16 🟢**. What is missing is the *xDS wiring* of CA and intentions, not the CA. | `agent/xds/{secrets.go,rbac.go,resources.go}` vs `connect.rs` |
| P2 | `retry_policy`, `VirtualHost.rate_limits`, `istio.timeout/retries` silently dropped; `server.rs` `filter_map` warns nothing when `encode_resource` returns `None` | `encode.rs:459-493`, `server.rs:182-190` |
| P2 | Dead code: hand-written `grpc.rs::proto` module + `AggregatedDiscoveryServiceImpl` + `create_ads_service` are never registered (the served service is `ads.rs::BatataAdsService`); `include_unhealthy` unused; `grpc_server_handle` never awaited; gRPC start errors only logged | `grpc.rs:921-1256`, `lib.rs:39` |
| P2 | No real Envoy binary e2e; `ads_e2e.rs` injects a hand-written `sample_snapshot()` and bypasses both bridges | `ads_e2e.rs:33-83` |

Also **correcting the previous turn's claim** that Nacos only does MCP/ServiceEntry and never serves Envoy xDS: upstream `NacosXdsService.java:57-58` extends `AggregatedDiscoveryServiceGrpc.AggregatedDiscoveryServiceImplBase`, `:77` implements SotW and `:309` Delta, and `ApiConstants.java:55-62` defines CDS / EDS / LDS / RDS. The stale `TODO Support lds, rds and sds` at `ApiConstants.java:52` is contradicted by `ApiGeneratorFactory.java:44-51`; **upstream Nacos has no SDS generator**. So the `config-mapping.md:89` claim is not a protocol mismatch — the key really gates xDS upstream — but batata's "covers mesh via `batata.mesh.xds.*`" is still unsupported because Path A is not wired.

### 37.5 Runtime conflict verdict: none

The two `Arc<XdsServer>` instances each own their `SnapshotCache` / `active_streams` / `SubscriptionTracker`; ports 15010 vs 8502 do not collide and no snapshot or resource name is shared. The only shared state is library code (`XdsServer`, `encode`, generated protos) and the process-level `VERSION_COUNTER`. Latent (not triggered) risks: `SnapshotCache::set_default_snapshot` is a single-slot full replace with no merge, so handing one instance to two bridges would be last-writer-wins; and the two port keys can be configured to the same value with no validation.

### 37.6 Documentation overclaims (registered in Phase 0, corrected in §37.15)

`architecture.md:29,72` · `configuration.md:229-237` · `roadmap.md:8` (`[x]`) · `compat/nacos/feature-comparison.md:83,100` · `compat/nacos/config-mapping.md:89` · `compat/README.md:666,675,720` · `compat/README.md:679` · `compat/consul/features.md:6`. Phase 0 left them registered; §37.15 rewrites them so 8502 is described as an implemented Consul Connect extension, the Nacos Istio/MCP path is explicitly not ported, and Istio is no longer called an xDS client. §36's proto-tree wording and wire-fidelity caveat are also corrected there: the tree was vendored Envoy/Istio API protos under a Nacos build directory, and its field-number table covers only the emitted field subset.

### 37.7 Phase 0 implementation (this round)

Approved by the user as "先做阶段0". Backend-only; `batata-ui` untouched.

1. **Shutdown lifetime** — `ConsulPlugin` gains `xds_shutdown_txs: Mutex<Vec<oneshot::Sender<()>>>`, initialized in all three constructors. `retain_xds_shutdown_senders()` keeps the bridge and gRPC senders; `shutdown()` sends on both before aborting `JoinHandle`s. New unit test `test_xds_shutdown_senders_survive_startup` asserts the receivers are still `Empty` after retention and resolve after shutdown.
2. **Startup errors** — `grpc.rs` gains `start_xds_grpc_server_on_listener()` using `serve_with_incoming_shutdown(TcpListenerStream, ...)`; `start_background_tasks()` now binds the `TcpListener` synchronously and returns `Err` on an invalid address or port conflict instead of logging from a detached task. This also removes the bind-twice / TOCTOU window. `tokio-stream` gains the `net` feature and `batata-plugin-consul` tokio gains `net`.
3. **Default LDS** — `build_snapshot()` now publishes one listener per backend service on stable synthetic ports from `DEFAULT_LISTENER_BASE_PORT = 15001` (service-name sorted, so no duplicate bind addresses even when registrations omit `port`). HTTP services get an HCM filter referencing their `<service>:routes` RDS table; others get a `tcp_proxy` to their CDS cluster. Per-node connect-proxy snapshots still take precedence.
4. **Runtime smoke test** — `crates/batata-plugin-consul/tests/connect_xds_runtime.rs` runs the real `ConsulSyncBridge` loop plus a real tonic ADS server, waits for the first 5-second tick to push a decodable LDS resource, registers a second service and waits for the **next** tick to push it over CDS, then opens a fresh stream to prove the server is still serving. It directly reproduces the P0 failure mode.

### 37.8 Phase 0 validation

* **Runtime smoke test**: `cargo test -p batata-plugin-consul --test connect_xds_runtime` = **1 passed / 0 failed**, 15.01s. It spans two real 5-second sync ticks, asserts a pushed LDS `Any.value` decodes as an Envoy `Listener`, asserts a second registered service arrives through the timed loop (not a manual `update_snapshot`), and opens a fresh ADS stream afterwards to prove the server is still serving.
* **New unit tests**: `plugin::tests::test_xds_shutdown_senders_survive_startup` and `xds_sync::tests::test_default_snapshot_publishes_encodable_listeners` both green; the 6 `ads_e2e.rs` integration tests still pass.
* **Semantic mutants** (`/tmp/batata_phase0_mutants.py`): **7/7 killed** — drop both senders, shutdown without signalling, empty default LDS again, colliding listener ports, HCM without an RDS table, sync loop exiting on the first tick, gRPC server returning immediately. Every source file is byte-restored and touched after each mutant so Cargo cannot reuse a mutant binary.
* **Gates**: `cargo fmt --all` and `cargo fmt --all -- --check` rc=0; `cargo clippy --workspace --all-targets -- -D warnings` rc=0 with no warnings; `python3 scripts/compat_check.py` rc=0 (577 feature rows / 1040 T-ID rows, Nacos 191/191 anchored, 3.3.0 GA consistent); `git diff --check` rc=0; `cargo test --workspace --exclude batata-integration-tests` = **4155 passed / 0 failed / 33 ignored** (+3 over the §36 baseline of 4152), 137 result lines, zero `FAILED`. No compat F-ID / T-ID status or total changed.
* **Podman runtime** was verified with an existing local image (`podman run --rm docker.io/library/debian:bookworm-slim` → `podman-runtime-ok`, `aarch64`) through the `CONTAINER_HOST=unix://...` workaround. No image pull, install or container-based product test was performed.

### 37.9 Feasibility of a "full" mesh and the remaining roadmap

"Complete" is only meaningful when scoped. Three tiers were measured in §37.2: **L0** = both paths producing decodable CDS/EDS/LDS/RDS (+ Consul SDS/RBAC/CA wiring) and verified by a real Envoy; **L1** = upstream CE parity (38 type URLs, gateways, JWT/ext_authz, access logs, tracing, locality/failover, DNS listeners, real Delta, CA providers) — roughly 6–8× the current mesh code; **L2** = distributed kernel (Serf/anti-entropy, WAN federation, txn atomicity, lock mutual exclusion, `LockDelay`), which is outside mesh proper. Aim at **Consul CE at `7574cf237e`**, excluding the 10 Enterprise stubs and upstream's own unimplemented SDS.

Phased plan: **0** (this section) repair P0 + audit + checkpoint; **1** wire Nacos naming service → `NacosSyncBridge`, align with the 7 upstream generators, add `nacos.istio.mcp.server.enabled` / 18848 and new compat F-ID/T-ID rows (classic MCP is a separate product decision, Istio has deprecated it); **2** Consul Connect closure — `DELTA_GRPC` + real Delta, SDS wired to `connect_ca.rs`, intentions → network/HTTP RBAC filters, TLS `TransportSocket`, full discovery-chain matchers; **3** real Envoy sidecar verification; **4** optional CE breadth; **5** P0/P1 kernel correctness.

**Podman feasibility** (asked by the user in this round): Podman 6.2.0 is installed and `podman-machine-default` (applehv, 9 CPU / 6 GiB) is running. The default `ssh://` connection fails in this sandbox with `open /Users/terry/.ssh/known_hosts: operation not permitted`; setting `CONTAINER_HOST=unix:///var/folders/tg/7m32lh9j11n85tm1tcztyzzc0000gn/T/podman/podman-machine-default-api.sock` connects successfully and lists 9 local images (postgres / rust / redis / debian / mysql / phpmyadmin / kafka / batata-erp-test). **No Envoy image is present.** Phase 0 needs no container (the smoke test uses the generated tonic client); Phase 3 can run a real Envoy sidecar via Podman once an `envoyproxy/envoy` image is available. Per the user's standing preference, image pulls / installs are left as manual steps and were not executed here.

### 37.10 Boundaries of this round

No commit or push was performed for P2, P2-C or Phase 0; HEAD is still `3874d341`. No `--full`, matrix, SDK or perf run — the user explicitly deferred the clean full until the frontend task fully completes. `batata-ui` was not modified. The §37.6 documentation overclaims were **registered but not fixed in Phase 0** (runtime correctness first); §37.15 later corrected them. The `origin` proxy 502 recorded earlier in this round has since been resolved — see §37.11.

### 37.11 Remote state correction (verified 2026-11-18)

A follow-up read-only check after the Phase 0 gates found that the "origin push pending / proxy 502" statement recorded in §33.2, §37.10 and the 2026-11-18 work log was no longer true. Evidence:

* `git ls-remote origin refs/heads/main` → `3874d341d14e33fb2c0417147328947f107bf25b`.
* `git ls-remote gitee refs/heads/main` → the same `3874d341d14e33fb2c0417147328947f107bf25b`.
* `git reflog show origin/main` → `3874d341 ... refs/remotes/origin/main@{2026-11-18 22:02:26 +0800}: update by push`, superseding `7d599869` (`10:29:41`) and `9abeef36` (`2026-11-17 22:58:37`).
* Local `HEAD = main = origin/main = origin/HEAD = gitee/main = 3874d341`.

So the ACL control-plane commit is fully dual-pushed. What remains uncommitted is **only** the P2 / P2-C / Phase 0 mesh work (11 tracked modifications + 9 untracked paths, `+1267/-248` in the tracked diff); it is a local checkpoint, not a remote divergence. This correction changes no product code and no compat F-ID / T-ID count.

### 37.12 Phase 3 real-Envoy host environment (2026-11-19)

The user asked to add the images needed for Podman testing to `~/work/docker/compose.yml` (the local infra base: MySQL / PostgreSQL / phpMyAdmin / Redis / Kafka). Scope was narrowed to "only add the Envoy image", then extended to complete the bootstrap config + ports so a real Envoy can actually attach to batata's ADS. **No product code changed; no batata commit; `batata-ui` untouched.**

Changes are all outside the repo, under `/Users/terry/work/docker/`:

* **`compose.yml`** — new `envoy` service, `docker.io/envoyproxy/envoy:v1.38-latest` (fixed minor, arm64 confirmed, avoids qemu on the aarch64 podman-machine). Isolated under `profiles: [mesh]` so the default `podman-compose up -d` still starts only the original 5 services. Mounts the bootstrap, overrides `command: ["envoy","-c","/etc/envoy/envoy.yaml"]`, maps admin `19901:9901` and placeholder `11000:10000` (19xxx/11xxx chosen to dodge `sdk_port_guard.sh`).
* **`envoy-bootstrap.yaml`** (new) — mirrors batata's own runtime bootstrap shape (`connect.rs::build_envoy_bootstrap_config`): SotW `ads_config` (`api_type: GRPC`, `transport_api_version: V3`), `lds_config`/`cds_config` via `ads: {}`, `local_agent` STRICT_DNS cluster with `http2_protocol_options`. One deliberate difference: the ADS endpoint is `host.containers.internal:8502` instead of `127.0.0.1` (in-container loopback cannot reach the host). `node.id = phase3-envoy-probe` is not a registered connect-proxy id, so `SnapshotCache::get_snapshot` falls back to the default snapshot published by `ConsulSyncBridge` (all CDS/EDS/LDS/RDS).

**Host-to-container contract verified** (read-only, no product code): the ADS server binds `0.0.0.0:8502` (`plugin.rs::start_background_tasks`); `batata-mesh::ads.rs` serves SotW ADS and wraps encoded protobuf in `Any.value`; a real Envoy `DiscoveryRequest` with a node id registers a push stream. `host.containers.internal` resolves to the Podman gateway `192.168.127.254`; a TCP probe from inside a container to `192.168.127.254:8502` with a temporary host listener fired the accept (`HOST_NETWORK_OK`).

**Validation**: `python3 yaml.safe_load` parsed both files (envoy service fields correct, original 5 services have no profile); real Envoy `envoy --mode validate -c envoy-bootstrap.yaml` exited 0; a detached real-Envoy run showed `Starting admin HTTP server at 0.0.0.0:9901` and `cm init: initializing cds` — i.e. the bootstrap is accepted and Envoy enters ADS initialization. Probe containers were removed.

**Prerequisite / boundary**: the host must run batata with `BATATA_PLUGIN_CONSUL_ENABLED=true` so the gRPC ADS server listens on 8502; with no host server, Envoy retries ADS and `/config_dump` shows no dynamic resources (expected). Image pull was done manually by the user. This is a host test harness only — no compat F-ID / T-ID state, no gate, no commit.

### 37.13 Phase 3 real-Envoy end-to-end acceptance (2026-11-19)

Ran the full acceptance chain end to end: start batata (Consul ADS enabled) → start real Envoy v1.38 → verify `/config_dump`. **No product code changed; no commit; `batata-ui` untouched; all probe processes/containers removed afterwards.**

**Setup**: launched the current-worktree debug binary (`target/debug/batata-server`, mtime 22:25:34 > Phase 0 source mtimes, and carrying all three ADS log anchors) with `BATATA_PLUGIN_CONSUL_ENABLED=true` and an isolated `SDK_DATA_DIR=data/phase3-envoy-verify2`. Note: `startup.sh` uses `nohup &`, which the tool harness reaps on command exit — the server had to be held as a direct background task. Real Envoy was started via `podman run` mirroring the compose `envoy` service (podman-compose is not installed locally). `dev` network does not exist, so the default bridge was used (same as the earlier successful TCP probe).

**Result — PASS. Real Envoy pulled all dynamic resources from batata ADS over `host.containers.internal:8502`:**

| Resource | Evidence from real Envoy |
|---|---|
| CDS | `cds: response indicates 1 added/updated cluster(s)`; `/config_dump` → `dynamic_active_clusters: consul` (type=EDS, `eds_cluster_config` → ADS) + static `local_agent` |
| EDS | `consul` cluster resolves endpoints via ADS; `/clusters` → `local_agent::192.168.127.254:8502::health_flags::healthy`, `cx_active=1`, `rq_active=1` (live ADS stream) |
| LDS | `lds: add/update listener 'default_listener:consul'`; `/config_dump` → `dynamic_listeners[].active_state.listener` bound `127.0.0.1:15001`, filter `envoy.filters.network.tcp_proxy` → `cluster: consul`; `/listeners` confirms socket |
| RDS | No HTTP discovery chain registered in this scenario, so LDS correctly uses TCP proxy (no HCM/RDS) — expected, not a defect |

Envoy reached `all dependencies initialized. starting workers` with **no NACK/rejection** — the hand-rolled minimal protobuf (CDS/EDS/LDS/TCP-proxy `Any.value`) is accepted by a real Envoy descriptor. The default LDS shape is exactly what the Phase 0 unit test `test_default_snapshot_publishes_encodable_listeners` asserts (`default_listener:<service>` at 15001+ with `tcp_proxy`), so real-Envoy behavior corroborates the unit contract.

**Cleanup**: Envoy container removed; batata background task stopped; ports 8502/8848/8500/8081/19901/11000 all closed; no leftover probe containers. This is a host harness acceptance only — no compat F-ID / T-ID changes, no gate, no version bump.

### 37.14 Mesh checkpoint committed (2026-11-19)

The full P2 / P2-C / Phase 0 mesh checkpoint was committed on user instruction ("可以A") as `cce6c0d6` (`feat(mesh): real Envoy ADS with protobuf CDS/EDS/LDS/RDS and runtime repair`), 20 files, +3276/-249. This includes the real tonic ADS server, hand-rolled minimal LDS/RDS/HCM/TCP-proxy protos with upstream-verified field numbers, discovery-chain→RDS bridge, the P0 shutdown-sender fix, default LDS, and all ADS/e2e/runtime tests.

**Push state**: after the mesh commit `cce6c0d6`, a docs-only follow-up commit records this state; the final local HEAD was pushed to **both** `origin/main` and `gitee/main` (verified with `ls-remote` on both remotes). The proxy at `127.0.0.1:50818` briefly returned 502 for the first attempts (direct GitHub was also unreachable) — an environment network outage, not a git/config error — then recovered, so the final HTTP/1.1 push to origin succeeded. Working tree is clean (`git status` count 0). No `--full`, no version bump, `batata-ui` untouched.

### 37.15 B round: Delta wire fix and full L4/L7 intentions → Envoy RBAC (2026-11-19)

Continuation of #508 after the user chose "B" and then "L4+L7 完整转换". Backend-only; `batata-ui` untouched; no tag or version bump; no `--full`, matrix, SDK or perf run — the frontend task still owns the ports and the clean full remains explicitly deferred. The code/docs checkpoint was committed as `2b3cee29` and dual-pushed to gitee/origin; see §37.16.

**Audit correction that changed the edit surface.** Three read-only audits (intentions→RBAC, SDS/CA, Delta xDS) were cross-checked against source. The only registered ADS service is `ads.rs::BatataAdsService`; `grpc.rs::AggregatedDiscoveryServiceImpl` and the P2-C delta arms there are dead code, so true Delta work must edit `ads.rs` / `server.rs` / `snapshot.rs` / `connect.rs:1006`, not `grpc.rs`. The Connect CA data layer is already complete (`connect_ca.rs`: intentions, actions, HTTP permissions, `check_intention`, `evaluate_intention_permissions`, SPIFFE identities and CA HTTP handlers). What was missing was the xDS translation, not the HTTP/intention store.

**Delta wire bug fixed (latent, not a current Envoy failure).** Upstream `DeltaDiscoveryResponse` has **no** `control_plane` field: field 7 is `udpa_removed_resources`. The local `proto/xds.proto` declared `ControlPlane control_plane = 7` and `ads.rs::to_wire_delta_response()` populated it; a real Envoy would decode those bytes as `ResourceName` entries and could NACK the response. The field and emission were removed, the SotW `DiscoveryResponse.control_plane = 6` was left intact, and `ads.rs::test_delta_response_does_not_emit_control_plane_on_field_7` asserts both that a sentinel identifier never reaches the wire and that no field-7 tag appears. A mutant reintroducing the field was killed.

**RBAC implementation.** `crates/batata-mesh/proto/rbac.proto` and `rbac_filter.proto` are new minimal wire-compatible Envoy v3 subsets (field numbers verified against upstream; packages unified under `envoy.config.rbac.v3` so prost can share the module). `xds/rbac.rs` ports upstream Consul `agent/xds/rbac.go` precedence reduction: sort by descending precedence, drop lower-precedence intentions sharing a source, and add `NotSources` / `NotPerms` so policies are order-independent. Service names are regex-escaped (`web|admin` cannot broaden a match); the datacenter segment is wildcarded because Envoy RBAC does not verify DC. The mixed-default semantics are explicit:

* L4: network RBAC `DENY` blacklist (`consul-intentions-layer4`) because batata's overall default is allow.
* L7: HTTP RBAC `ALLOW` whitelist (`consul-intentions-layer7-N`) plus `consul-intentions-default-allow` for sources without L7 intentions; method matches use exact `:method` header matchers ORed together.

`xds/types.rs` / `encode.rs` add `NetworkFilterType::Rbac` and `http_connection_manager_with_rbac()`, prepend the network filter ahead of `tcp_proxy` / HCM and insert the HTTP RBAC filter before the terminal router. `xds_sync.rs` adds `with_connect_ca()` and converts CA intentions into the mesh input; `plugin.rs` wires the CA with trust domain `consul` and the configured datacenter. `connect_ca.rs::intentions_revision()` is now part of the sync key, because intention-only changes do not bump the naming-store revision and previously left stale RBAC filters in the snapshot.

**Real Envoy acceptance (host harness, cleaned up).** With Envoy v1.38 attached to ADS on `host.containers.internal:8502`, an L4 `web → api deny` intention produced a network RBAC filter with `action: DENY`, policy `consul-intentions-layer4` and the SPIFFE principal regex for `web`. An L7 intention with permissions produced `http_filters: ['envoy.filters.http.rbac', 'envoy.filters.http.router']`, an `ALLOW` policy set with `consul-intentions-default-allow` and a precedence-derived `deny /admin` rule. Both scenarios had no Envoy NACK and reached worker startup. The probe container and batata background process were removed; no ports remained open.

**Documentation corrections from §37.6.** `architecture.md`, `configuration.md`, `roadmap.md`, `compat/nacos/feature-comparison.md`, `compat/nacos/config-mapping.md`, `compat/README.md` and `compat/consul/features.md` now describe 8502 as an implemented Consul Connect extension, state that the Nacos Istio/MCP / 18848 path is not ported, and stop calling Istio an xDS client. §36's proto-tree wording and its wire-fidelity caveat are corrected above: the tree was vendored Envoy/Istio API protos under a Nacos build directory, and the field-number table covers only the emitted field subset.

**Gates.** `cargo fmt --all`, `cargo fmt --all -- --check`, `git diff --check` rc=0; `cargo clippy --workspace --all-targets -- -D warnings` rc=0 (989 build units, no warnings); `python3 scripts/compat_check.py` rc=0 (577 feature rows / 1040 T-ID rows, Nacos 191/191 anchored, 3.3.0 GA consistent); `cargo test --workspace --exclude batata-integration-tests` = **4167 passed / 0 failed / 33 ignored**, 137 result lines, zero `FAILED` (+12 over the 4155 Phase 0 baseline). `cargo test` still prints `warning: unused dependency serde_json` for `batata-mesh`; that declaration is already present at HEAD `4afcb37e`, all current uses are in `#[cfg(test)]` modules, and no dependency was changed in this round. No compat F-ID / T-ID status or total changed.

**Remaining #508 work.** `service-intentions` config entry → legacy intention store conversion and structural validation; SDS / Connect CA lifecycle wiring (including CA private-key persistence, leaf URI SAN, caching/rotation and TLS `TransportSocket`); true incremental Delta / `DELTA_GRPC` on the live ADS path; Path A Nacos naming→bridge wiring; and the P0/P1 kernel-correctness items from the mechanism audit.

### 37.16 RBAC checkpoint committed and dual-pushed (2026-11-19)

On user confirmation ("先提交检查点"), the B-round work was committed as `2b3cee29` (`feat(mesh): compile Consul intentions into Envoy RBAC`), 21 files, +1403/-33. It includes the RBAC protos/encoder/bridge wiring, the Delta field-7 wire fix, the §37.6 documentation corrections and the §37.15 report entry.

Both remotes were verified via `git ls-remote` after HTTP/1.1 pushes to gitee and origin. A docs-only follow-up commit `d7d73b54` (`docs(compat): record RBAC checkpoint commit and push state`) advanced the final local/remote HEAD to `d7d73b5425d23e62091776b92c87407ea2f3a7d3`; the working tree was clean at that point. No tag, version bump, `--full`, matrix, SDK or perf run; `batata-ui` untouched.

### 37.17 `service-intentions` config entry conversion and legacy intention sync (2026-11-19)

Continuation of #508 after the RBAC checkpoint. Backend-only: `batata-ui` untouched, no tag/version bump, no `--full`/matrix/SDK/perf run. The clean full remains deferred until the frontend task fully completes. On user confirmation ("提交，继续"), this work was committed as `e5b37026` and dual-pushed to gitee/origin; see §37.18.

**Problem addressed.** `service-intentions` was listed in `SUPPORTED_KINDS` and accepted by the generic config-entry store, but it had no structural validation and no bridge into the legacy intention store that feeds Connect CA / intentions→RBAC. An API write could therefore accept shapes that upstream Consul rejects, and an accepted config entry did not change the intentions used by xDS.

**Implementation.** In `crates/batata-plugin-consul/src/config_entry.rs`, added a conservative upstream-shaped validator and converter (`service_intentions_to_intentions`) with explicit allowed-key sets for top-level entries, sources, permissions and HTTP matches. Validation requires a non-empty destination and at least one source, allows only full `*` wildcards (not `web*`), makes `Action` and `Permissions` mutually exclusive, forbids permissions on wildcard destinations, requires an `HTTP` block per permission, accepts at most one of `PathExact` / `PathPrefix` / `PathRegex`, requires `/`-prefixed path matchers, and validates/deduplicates HTTP methods. Unsupported upstream fields are rejected rather than silently ignored: `JWT`, `Peer`, `Partition`, `SamenessGroup`, legacy IDs/meta and legacy timestamps, plus HTTP header permissions. `validate_config_entry()` now dispatches `service-intentions` through this converter. L7 permissions are stored with an explicit `Allow` placeholder action because `evaluate_intention_permissions()` ignores the top-level action when permissions are present.

`connect_ca.rs` exposes `validate_intention_permissions()` inside the crate and adds destination-scoped `delete_intentions_for_destination()` / `replace_intentions_for_destination()`. The latter is delete-then-upsert for one destination, so an applied config entry owns that destination's whole legacy intention set. In `api/v1/config_entry.rs`, successful `service-intentions` PUT/POST synchronizes the legacy rows; successful DELETE removes them. Both paths increment `ConsulTable::ConnectCA` when rows change, waking xDS and blocking-query watchers.

**Tests and mutants.** Added 8 unit tests in `config_entry.rs` (field mapping, L7 placeholder action, action/permission conflict, JWT/Peer rejection, partial-wildcard rejection, malformed permission shapes, validator dispatch, destination replace/remove side effects) and 1 route-level test in `route/tests.rs` (PUT `/v1/config` → GET exact intention → unsupported `JWT` rejected → DELETE → exact lookup 404). Focused run: **9 passed / 0 failed / 0 ignored**. Six mutants were all KILLED: `validation_dispatch_removed`, `jwt_rejection_removed`, `action_permissions_conflict_accepted`, `http_permission_not_required`, `sync_skips_replacement`, `delete_route_skips_intention_cleanup`. Sources were byte-restored afterwards and the focused tests stayed 9/9 green.

**Gates.** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` (577 feature rows / 1040 T-ID rows, Nacos 191/191 anchored, 3.3.0 GA consistent) and `git diff --check` all rc=0. `cargo test --workspace --exclude batata-integration-tests` = **4176 passed / 0 failed / 33 ignored**, 137 result lines, zero `FAILED` (+9 over the 4167 RBAC baseline). No compat F-ID / T-ID status or total changed.

**Current shape.** Four code/test files (`api/v1/config_entry.rs`, `config_entry.rs`, `connect_ca.rs`, `route/tests.rs`), `+670/-5`, plus this report section, committed in `e5b37026`. Remaining #508 items are SDS / Connect CA lifecycle wiring, true incremental Delta on the live ADS path, Path A Nacos naming→bridge wiring, and the P0/P1 kernel-correctness backlog.

### 37.18 `service-intentions` checkpoint committed and dual-pushed (2026-11-19)

On user confirmation ("提交，继续"), the `service-intentions` work was committed as `e5b37026` (`feat(consul): validate and sync service-intentions config entries`), 5 files, +687/-6 including the §37.17 report entry. Pushes to both `gitee/main` and `origin/main` succeeded with HTTP/1.1 (`d7d73b54..e5b37026`). A docs-only follow-up records this state; no tag, version bump, `--full`, matrix, SDK or perf run, and `batata-ui` untouched.

### 37.19 SDS / Connect CA persistence and rotation wired into live ADS (2026-11-19)

Continuation of #508 with the user-selected scope "含持久化与轮换". On user confirmation ("提交，继续"), this slice was committed as `63beb6a6` (`feat(mesh): wire consul connect SDS and CA rotation into ADS`), 16 files, +2131/-152. A docs-only follow-up records the checkpoint state. Backend-only: `batata-ui` untouched; no tag/version bump, no `--full`/matrix/SDK/perf run. The clean full remains deferred until the frontend task fully completes.

**Wire audit before coding.** SDS is served over ADS with type URL `type.googleapis.com/envoy.extensions.transport_sockets.tls.v3.Secret`; the standard names are `connect-leaf` (`TlsCertificate`) and `connect-root` (`CertificateValidationContext`). Downstream listener TLS must reference secrets so certificate rotation changes only SDS bytes, not LDS bytes; upstream Connect-proxy clusters use inline leaf/root material plus an exact URI SAN matcher for the destination SPIFFE identity. Only the live path (`ads.rs` → `server.rs` → `snapshot.rs` → `encode.rs`) was changed; `grpc.rs::AggregatedDiscoveryServiceImpl` remains unregistered dead code and was deliberately left alone. Every declared field number was re-checked against pinned envoyproxy/envoy v1.38 sources (`secret.proto`, `common.proto`, `tls.proto`, `base.proto`, `config_source.proto`, `listener_components.proto`, `cluster.proto`). That review found and fixed a real wire bug: `SubjectAltNameMatcher.SanType.URI` is **3**, not 4 (4 is `IP_ADDRESS`); the local minimal proto had used 4, which would have made Envoy validate the wrong SAN class. A byte-level regression test now pins URI=3 and IP_ADDRESS=4.

**Implementation.** Added a self-contained wire-compatible `crates/batata-mesh/proto/tls.proto` (Secret, SdsSecretConfig, TlsCertificate, CertificateValidationContext, SubjectAltNameMatcher, CommonTlsContext, Downstream/UpstreamTlsContext, TransportSocket) and registered it in `build.rs`/`generated.rs`. `xds/types.rs` gained `SdsSecret`, `SdsSecretKind`, `TransportSocket`, `TransportSocketConfig` and `transport_socket` fields on `Cluster`/`FilterChain`; `encode.rs` gained `encode_secret`/`decode_secret`, downstream SDS and upstream inline TLS encoders; `snapshot.rs` stores/counts/searches secrets; `server.rs` answers SDS subscriptions by requested name (missing names skipped, empty subscription = wildcard) and proactively pushes SDS before CDS.

On the Consul side, `connect_ca.rs` now persists the CA private key under `__ca_key__`, validates it against the recorded key fingerprint, regenerates root/key only when material is missing or mismatched, embeds the SPIFFE ID as a leaf URI SAN, caches leaves until 60% of their configured TTL (or until the CA key changes), exposes `ca_revision()`, `get_connect_material_sync()` and `refresh_from_rocks()`, and tightens leaf endpoints to service-level write authorization with `ConsulTable::ConnectCA` blocking waits. `raft/request.rs` gained `CAKeySet`; `plugin_handler.rs` dispatches `CaChange` for root/config/key/intention changes; `apply_hook.rs` and `plugin.rs` wire followers to `refresh_from_rocks()`. `xds_sync.rs` rebuilds per-proxy snapshots on CA revision changes, attaches `connect-leaf`/`connect-root` secrets and a downstream SDS socket to the inbound listener, and adds an inline mTLS socket with destination SPIFFE URI pinning to upstream clusters; local service clusters and app-facing listeners stay plaintext. The default snapshot is unchanged so Phase 0/3 real-Envoy acceptance is not disturbed.

**Tests and mutants.** Added 19 new tests across `batata-mesh` (secret encode/decode, SDS request filtering, snapshot secret accounting, downstream/upstream transport sockets, SAN wire value) and `batata-plugin-consul` (CA key/root persistence, missing/mismatched key regeneration, URI SAN, leaf soft expiry and key invalidation, refresh, per-proxy SDS/mTLS snapshot shape, CA-revision-driven rebuild, Raft `CAKeySet` roundtrip). 13 targeted mutants were all KILLED: `san_uri_enum_4`, `cds_socket_dropped`, `lds_socket_dropped`, `sds_missing_name_served`, `snapshot_secret_count_ignored`, `proxy_sds_secrets_dropped`, `proxy_downstream_socket_dropped`, `proxy_upstream_socket_dropped`, `ca_revision_ignored`, `ca_key_mismatch_ignored`, `leaf_expiry_ignored`, `leaf_uri_san_dropped`, `refresh_cache_not_cleared`. Sources were byte-restored afterwards.

**Gates.** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` (577 feature rows / 1040 T-ID rows, Nacos 191/191 anchored, 3.3.0 GA consistent) and `git diff --check` all rc=0. `cargo test --workspace --exclude batata-integration-tests` = **4195 passed / 0 failed / 33 ignored**, 137 result lines, zero `FAILED` (+19 over the 4176 `service-intentions` baseline). No compat F-ID / T-ID status or total changed.

**Real Envoy acceptance (host harness, PASS).** Rebuilt the current-worktree `batata-server`, started it with `BATATA_PLUGIN_CONSUL_ENABLED=true` and an isolated embedded data/log directory, registered `web`/`api` plus a `connect-proxy` whose service ID matches the bootstrap node id `phase3-envoy-probe`, and started real `envoyproxy/envoy:v1.38-latest` against ADS `host.containers.internal:8502`. Envoy accepted CDS (3 clusters on the default snapshot, then the proxy-scoped snapshot), added `inbound_listener:20000` with the downstream SDS socket and `outbound_listener:19090`, and reached `all dependencies initialized. starting workers`. `/config_dump` → `SecretsConfigDump.dynamic_active_secrets` contained exactly **2** secrets: `connect-leaf` (`tls_certificate`) and `connect-root` (`validation_context`), both with `trusted_ca`/`private_key` present; `ClustersConfigDump` and `ListenersConfigDump` both carried `envoy.transport_sockets.tls`, and the cluster contained the SPIFFE URI SAN matcher. No NACK or config rejection. One benign warning appeared once — `Ignoring unwatched type URL ...Secret` — caused by the proactive SDS push arriving before Envoy opened its SDS subscription; the subsequent SDS request was answered and accepted. Envoy container, server process and all probe ports (8500/8502/8081/19901/11000) were cleaned up.

**Boundary and next.** Remaining #508 items are true incremental Delta on the live ADS path, Path A Nacos naming→bridge wiring, broader Phase 1–5 roadmap work and the P0/P1 Consul kernel-correctness backlog. This slice is committed as `63beb6a6`; no further commit is implied.

### 37.20 True incremental Delta xDS on the live ADS path (2026-11-19)

Continuation of #508 after the SDS checkpoint. Backend-only: `batata-ui` untouched; no tag/version bump, `--full`/matrix/SDK/perf run. Committed as `c1a4514b` and dual-pushed to gitee/origin; the clean full remains deferred until the frontend task fully completes.

**Audit result.** The registered live service is `ads.rs::BatataAdsService` (installed from `grpc.rs` for both Port A 15010 and Port B 8502); `grpc.rs::AggregatedDiscoveryServiceImpl` remains unregistered dead code. Live `delta_aggregated_resources` was a wrapper around the SotW `XdsServer::handle_request`: it forced `version_info=""`, ignored `initial_resource_versions` and `resource_names_unsubscribe`, re-encoded the full snapshot with one global version per resource, echoed unsubscribes as removals, and never registered a push stream. The existing `DeltaClientState`/`delta_states` cache was dead outside unit tests. Delta-only clients were also absent from `connected_nodes()`, so per-proxy snapshots were never built for them.

**Implementation.** Added a parallel internal delta pipeline without changing SotW `handle_request`/`build_response`: `DeltaDiscoveryRequest`, `DeltaDiscoveryResponse`, `DeltaResourceData` and `XdsServer::handle_delta_request`/`compute_delta_response` in `server.rs`; all seven wire fields are preserved in `ads.rs`. Per-resource versions are SHA-256 digests of the encoded Envoy bytes (`sha256:<hex>`), while `system_version_info` remains the snapshot version for debugging only. Per-client state is keyed by `(node_id, ResourceType)` and now tracks initialized state, explicit and wildcard subscriptions, one-shot forced resends, last-sent nonce, and pre-send versions for NACK rollback. The implementation follows pinned upstream v1.38 semantics: empty subscribe/unsubscribe lists mean "no change"; the first request for a type with both lists empty is legacy wildcard; `*` is an explicit wildcard; explicitly resubscribed names are always re-sent; known versions from `initial_resource_versions` suppress unchanged resources; explicit named subscriptions remain walled off per type. Snapshot deletions are detected from known versions and emitted in field 6 (`removed_resources`); `ControlPlane` is still deliberately never emitted on Delta field 7. NACKs restore pre-send versions so the next request retries the resource. A separate delta stream registry feeds snapshot pushes; pushes never create a subscription that the client has not initialized, and a subscription received before the first snapshot is retained so the later snapshot push answers it. `connected_nodes()` and `notify_all_clients()` now include delta-only clients, while SotW registries and push ordering remain unchanged.

**Early-subscription race found by real Envoy.** The first fresh-data Envoy run subscribed to CDS before the first snapshot was published; dropping that state produced a CDS `initial fetch timed out` while LDS (subscribed later) succeeded. `handle_delta_request` now initializes client state against an empty snapshot when no snapshot exists yet, and a dedicated test plus mutant pins this behavior. The final fresh-data run delivered both dynamic resources with no NACK.

**Tests and mutants.** Added mesh tests for content versions, initial versions, explicit resubscribe, unsubscribe behavior (including wildcard clarification), snapshot removals, NACK retry, per-type state isolation, content-identical snapshot changes, push ordering, pre-subscription pushes, early subscription, and generated-client Delta e2e with per-resource versions and incremental push. 16 targeted mutants were all KILLED: `initial_versions_ignored`, `legacy_wildcard_ignored`, `explicit_resend_ignored`, `unsubscribe_ignored`, `wildcard_unsubscribe_resend_ignored`, `snapshot_removals_ignored`, `nack_rollback_ignored`, `content_version_ignored`, `per_type_state_collapsed`, `early_subscription_dropped`, `uninitialized_push_guard_ignored`, `delta_push_clients_ignored`, `delta_nodes_hidden_from_sync`, `wire_resource_version_ignored`, `wire_removed_resources_ignored`, `delta_stream_registration_ignored`. Sources were byte-restored afterwards.

**Gates.** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` (577 feature rows / 1040 T-ID rows, Nacos 191/191 anchored, 3.3.0 GA consistent) and `git diff --check` all rc=0. `cargo test --workspace --exclude batata-integration-tests` = **4212 passed / 0 failed / 33 ignored**, 137 result lines, zero `FAILED` (+17 over the 4195 SDS baseline). No compat F-ID / T-ID status or total changed.

**Real Envoy acceptance (host harness, PASS).** The final `batata-server` was started with `BATATA_PLUGIN_CONSUL_ENABLED=true` and a fresh isolated data directory; real `envoyproxy/envoy:v1.38-latest` used a host harness bootstrap with `ads_config.api_type: DELTA_GRPC`. `/config_dump` showed `dynamic_active_clusters = [(consul, sha256:d28a95a...)]` and `dynamic_listeners = [(default_listener:consul, sha256:997c99cc...)]`; Envoy reached `all dependencies initialized. starting workers` with no NACK, rejection, or initial-fetch timeout. Container, server process and all probe ports (8500/8502/19903/19904/11002/11003) were cleaned up.

**Boundary and next.** Remaining #508 items are Path A Nacos naming→bridge wiring, broader Phase 1–5 roadmap work and the P0/P1 Consul kernel-correctness backlog. This slice is committed as `c1a4514b`; no further commit is implied.

### 37.21 Path A Nacos naming source wiring (2026-11-19)

Continuation of #508 after the Delta slice. Backend-only: `batata-ui` untouched; no tag/version bump, `--full`/matrix/SDK/perf run. Committed as `c1a4514b` and dual-pushed to gitee/origin; the clean full remains deferred until the frontend task fully completes.

**Audit result.** `startup/xds.rs::start_xds_service` accepted a `NamingServiceProvider` as `_naming_service` and never used it. `NacosSyncBridge` owned the service cache and debounced snapshot builds, but its event channel had no production producer: `event_sender`, `update_service` and `remove_service` were only called from tests. The cache stayed empty, `sync_to_xds` returned at `sync.rs:387-389`, and the 15010 ADS server published no snapshot. Path B's independent `ConsulSyncBridge` was unaffected.

**Implementation.** Added `crates/batata-server/src/startup/xds_nacos_source.rs`, which polls `get_all_service_keys()` (keys shaped `namespace@@group@@service`), reads each service through `get_service()` and `get_instances_snapshot()`, and emits `ServiceChangeEvent::Updated` / `Removed` into the bridge. `NacosServiceData` and `NacosInstanceData` now derive `PartialEq`; unchanged payloads are not republished, avoiding event-channel churn on every tick. `startup/xds.rs` now consumes the provider, stores the source shutdown sender and task handle in `XdsServerHandle`, and stops the source before the bridge and gRPC server during shutdown. `batata-mesh/src/sync.rs` now publishes an empty `ResourceSnapshot` when the service map becomes empty, so deleting the last service no longer leaves stale clusters/endpoints/listeners/routes in xDS.

**Tests and mutants.** Added four source tests (key parsing, update/no-op/change/remove, closed receiver, and a real `NamingService → bridge → XdsServer` path), one startup test using a real naming provider through `start_xds_service`, and one empty-snapshot unit test. Six targeted mutants were all KILLED: `startup_source_not_wired`, `change_detection_removed`, `removals_not_sent`, `provider_keys_ignored`, `key_split_collapsed`, `empty_snapshot_skipped`. Sources were byte-restored afterwards.

**Gates.** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` (577 feature rows / 1040 T-ID rows, Nacos 191/191 anchored, 3.3.0 GA consistent) and `git diff --check` all rc=0. `cargo test --workspace --exclude batata-integration-tests` = **4218 passed / 0 failed / 33 ignored**, 137 result lines, zero `FAILED` (+6 over the 4212 Delta baseline). No compat F-ID / T-ID status or total changed.

**Boundary and next.** Path A has no real Envoy acceptance run yet; upstream `nacos.istio.mcp.server.enabled` / port 18848 remains a separate Phase 1 product decision. Remaining #508 items are the broader Phase 1–5 roadmap and the P0/P1 Consul kernel-correctness backlog. This slice is committed as `c1a4514b`; no further commit is implied.

### 37.22 Consul KV session lock mutual exclusion in the Raft FSM (2026-11-19, committed in `2c6c9de2`)

Continuation of #508 after the `c1a4514b` / `8db04fde` checkpoint. Backend-only: `batata-ui` untouched; no tag/version bump, `--full`/matrix/SDK/perf run. The clean full remains deferred until the frontend task fully completes.

**Audit result.** A read-only audit ranked the seven remaining Consul kernel items. Lock mutual exclusion was the highest-value next slice: `try_put_and_acquire` (`kv.rs:830-870`) checked the holder only against local state before proposing `KVAcquireSession`, while `apply_kv_acquire_session` (`plugin_handler.rs:747-761`) overwrote the key unconditionally. Two concurrent proposers could both observe a free key, both commit, and both receive `true`; last writer won. The general consistency lock domain was already FSM-guarded, so this gap was specific to Consul KV/session locks.

**Implementation.** Added `rewrite_acquire_indexes` in `raft/plugin_handler.rs`. The FSM now reads committed KV state, rejects an acquire when the stored `Session` belongs to a different non-empty session, treats an empty session as free, preserves `CreateIndex`, and derives `LockIndex` from committed state (`+1` on a free-key acquire, unchanged for a reentrant acquire). Corrupt stored JSON or a RocksDB read error fails closed as a business-conflict response; `replicate()` continues to map `success=false` to HTTP `200 false`, not 503. No HTTP or request-shape change was needed.

**Tests and mutants.** Four unit tests pin rejection of a different holder, reentrant acquire, authoritative lock-index bump on a free key, and fail-closed corrupt state. One cluster test drives the real `ConsulRaftRequest::KVAcquireSession` dispatch on all three nodes with a stale second proposer and asserts the first holder survives everywhere. Three targeted mutants were all KILLED: `holder_guard_removed`, `authoritative_lock_index_ignored`, `corrupt_state_allowed`. Sources were byte-restored afterwards.

**Gates.** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` (577 feature rows / 1040 T-ID rows, Nacos 191/191 anchored, 3.3.0 GA consistent) and `git diff --check` all rc=0. `cargo test --workspace --exclude batata-integration-tests` = **4223 passed / 0 failed / 33 ignored**, 137 result lines, zero `FAILED` (+5 over the 4218 checkpoint baseline).

**Boundary and next.** This slice was committed in `2c6c9de2` together with §§37.23–37.24. Remaining Consul kernel items in the audit's order: txn atomicity, catalog writes through Raft, a product decision for `?consistent`, and `LockDelay`. Upstream's session-existence check for `?acquire` and leader-side lock-delay enforcement were intentionally left for their own slices.

### 37.23 Atomic KV CAS-delete in the Raft FSM (2026-11-19, committed in `2c6c9de2`)

Continuation of #508. Backend-only: `batata-ui` untouched; no tag/version bump, no `--full`/matrix/SDK/perf run. This CAS-delete slice and §§37.22/37.24 were committed together in `2c6c9de2`.

**Audit result.** Upstream `agent/kvs_endpoint.go:322-330` maps `?cas` on DELETE to `api.KVDeleteCAS`; `agent/consul/fsm/commands_ce.go:226-231` dispatches to `Store::KVSDeleteCAS`; `agent/consul/state/kvs.go:301-340` reads the key inside the state-store write transaction and only deletes when the committed `ModifyIndex` equals the CAS index. Batata instead checked `kv_service.get()` in `kv.rs` before proposing an unconditional `KVDelete`, so a concurrent write between read and apply could delete a key whose index no longer matched. Upstream also rejects `cas` together with `recurse` with HTTP 400 (`kvs_endpoint.go:301-303,346-361`); batata allowed the combination.

**Implementation.** Added `ConsulRaftRequest::KVCasDelete` and `apply_kv_cas_delete` in `raft/plugin_handler.rs`. The FSM reads committed KV state, compares `ModifyIndex`, deletes the KV entry and its `kidx:<session>:<key>` session index only on a match, preserves upstream's success-no-op for `cas=0` against a missing key, and fails closed on corrupt stored JSON or a read error. `ConsulKVService::try_cas_delete` replicates the conditional request instead of deciding locally. `delete_kv` now rejects `cas`+`recurse` with 400, returns the FSM's boolean for CAS deletes, and increments the local KVS index only when a delete was applied. Non-CAS single-key and recursive deletes are unchanged.

**Tests and mutants.** Added four FSM unit tests (stale index rejected, matching delete removes KV and session index, missing key with CAS=0 is a successful no-op, corrupt state fails closed), two route tests (stale/matching/zero CAS and `cas`+`recurse` rejection), and one three-node cluster test that applies stale then matching CAS deletes on every FSM. Five targeted mutants were all KILLED: `stale_cas_delete_allowed`, `missing_key_zero_rejected`, `session_index_cleanup_ignored`, `corrupt_state_allowed`, `http_conflict_check_removed`. Sources were byte-restored afterwards.

**Gates.** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` (577 feature rows / 1040 T-ID rows, Nacos 191/191 anchored, 3.3.0 GA consistent) and `git diff --check` all rc=0. `cargo test --workspace --exclude batata-integration-tests` = **4230 passed / 0 failed / 33 ignored**, 137 result lines, zero `FAILED` (+7 over the 4223 lock-mutex baseline).

**Boundary and next.** This slice was committed in `2c6c9de2` together with §§37.22/37.24. Transaction `delete-cas` still validates its index in the pre-commit scan and is covered by the separate txn-atomicity item, not this single-key CAS path. `apply_kv_cas` (CAS put) corrupt-state handling was not widened here. Remaining kernel items: txn atomicity, catalog writes through Raft, the `?consistent` product decision, and `LockDelay`.

### 37.24 Session `Behavior=delete` cascaded in the Raft FSM (2026-11-19, committed in `2c6c9de2`)

Continuation of #508. Backend-only: `batata-ui` untouched; no tag/version bump, no `--full`/matrix/SDK/perf run. This slice, §37.22 and §37.23 were committed together in `2c6c9de2`.

**Audit result.** Upstream `agent/consul/state/session.go:239-248` validates session behavior at create time (`""` defaults to `release`; only `release` and `delete` are valid). On session destroy, `deleteSessionTxn` (same file, lines 338-454) reads the session, collects every KV entry indexed by that session, and in one state-store transaction either clears `Session` with `kvsSetTxn` (`release`) or removes the entry with `kvsDeleteTxn` (`delete`). Batata's `SessionDestroy` FSM apply only deleted the session row. The HTTP handler, health-check invalidation and TTL sweep each tried to handle KV separately: HTTP honored `delete`, health invalidation honored `delete` but called a `delete_session_keys()` helper explicitly marked standalone-only, and TTL expiry always called `release_session()`. In cluster mode `Behavior=delete` therefore left held keys alive on every follower, and the session/KV cascade was split across multiple Raft entries rather than one committed decision.

**Implementation.** `raft/plugin_handler.rs::apply_session_destroy` now owns the whole cascade. It reads the committed `StoredSession`, defaults empty behavior to `release`, rejects unknown behavior fail-closed, walks the `kidx:<session>:<key>` index, verifies each key is still held by that session, and applies release (clear `Session`, rewrite `ModifyIndex`/`CreateIndex`) or delete (remove the KV entry) together with the session removal and index cleanup in one RocksDB write batch. Corrupt session/KV JSON and read errors fail closed; stale index entries are dropped without touching a key reacquired by another session. `apply_consul_request` also advances the replicated KVS table index on a successful `SessionDestroy`, so blocking KV watchers wake without a separate client-side write. `ConsulSessionService::destroy_session` uses the same helper in standalone mode, preserving the existing false-return for an unknown session. HTTP destroy, health-check invalidation and TTL cleanup no longer issue their own KV mutations, so all three paths converge on the same FSM behavior. The old standalone-only `ConsulKVService::delete_session_keys` helper was removed.

**Tests and mutants.** Added six FSM unit tests (delete removes key/index/session; release keeps key and clears holder; unknown behavior rejected; corrupt session fails closed; other session's reacquired key untouched; KVS watch index advanced), two standalone service tests (destroy with delete removes held key; destroy with release keeps it), and one three-node cluster test that commits `SessionCreate` → held `KVPut` → `SessionDestroy` and asserts every node removed the key, session and index. Six targeted mutants were all KILLED: `delete_behavior_ignored`, `session_index_cleanup_skipped`, `holder_check_ignored`, `unknown_behavior_allowed`, `standalone_behavior_cascade_removed`, `kvs_watch_index_not_advanced`. Sources were byte-restored afterwards.

**Gates.** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` (577 feature rows / 1040 T-ID rows, Nacos 191/191 anchored, 3.3.0 GA consistent) and `git diff --check` all rc=0. `cargo test --workspace --exclude batata-integration-tests` = **4239 passed / 0 failed / 33 ignored**, 137 result lines, zero `FAILED` (+9 over the 4230 CAS-delete baseline). F-CON-SES-002's note now records that release/delete behavior is applied in the FSM; no F-ID / T-ID status or total changed.

**Boundary and next.** Session behavior validation at create time is still only implicit (`create_session` normalizes an omitted value to `release`; the FSM rejects an unknown value on destroy), and upstream's `LockDelay` application on release/delete remains a separate kernel item. Remaining kernel items: txn atomicity, catalog writes through Raft, the `?consistent` product decision, and `LockDelay`. This slice was committed in `2c6c9de2` together with §§37.22–37.23; the `origin/main` push was still blocked by a transient 502/empty-reply at the time of writing.

### 37.25 Raft-backed atomic KV `/v1/txn` (2026-11-19, committed in `bdf2d5f0`)

Continuation of #508 after `2c6c9de2`. Backend-only: `batata-ui` untouched; no tag/version bump, no `--full`/matrix/SDK/perf run. Clean `--full` remains deferred until the frontend task fully completes.

**Audit result.** Upstream `agent/consul/txn_endpoint.go:410` pre-checks the request before proposing a single Raft entry; FSM `agent/consul/fsm/commands_ce.go:345` calls `Store::TxnRW`; `agent/consul/state/txn.go:434-450` opens one state-store write transaction, dispatches every verb against that same view, returns early on any error, and commits once. Batata's HTTP `transaction()` instead pre-scanned some verbs, then applied `set`/`cas`/`delete` through separate `try_*` Raft writes. A later verb could therefore fail after earlier writes were already committed locally or on followers; read-after-write inside a batch also observed stale state. The max-operation limit is upstream `maxTxnOps = 128` with HTTP 413 (`agent/txn_endpoint.go:20-23,118-128`).

**Implementation.** `ConsulRaftRequest::KVTransaction` now carries ordered `Vec<TxnOp>` instead of precomputed puts/deletes. The FSM calls `kv::apply_kv_transaction_ops()`, which loads committed KV state into an overlay, lets every verb see earlier writes in the same batch, validates all verbs, and commits all KV plus `kidx:<session>:<key>` mutations in one RocksDB `WriteBatch`. Supported KV verbs are `get`, `get-or-empty`, `get-tree`, `set`, `cas`, `delete`, `delete-cas`, `delete-tree`, `check-index`, `check-not-exists`, `check-session`, `lock`, and `unlock`; corrupt state, read errors, invalid sessions, and stale lock/CAS checks fail the whole batch. The serialized `TxnResult` is returned in `ConsulRaftResponse.data`; a rolled-back batch leaves the replicated KVS table index unchanged. Standalone mode calls the same helper, so both modes share validation and commit semantics. HTTP returns 413 for more than 128 ops and validates keys/base64/value size before proposing; it increments the local KVS index only after a successful write transaction.

**Tests and mutants.** Added four KV service tests (all writes rolled back on conflict, read-after-write visibility, missing-key `delete-cas` with index 0 as a no-op, lock/unlock session-index reconciliation), three FSM tests (one log index on every write, full batch rollback, watch index advanced only on success), two route tests (conflict rolls back every op, 129 ops rejected with 413), and one three-node cluster test asserting identical rollback/commit results on all nodes. Seven targeted mutants were all KILLED: `txn_rollback_removed`, `txn_read_own_write_removed`, `txn_delete_cas_missing_zero_rejected`, `txn_session_index_not_reconciled`, `txn_watch_index_advances_on_failure`, `txn_max_ops_check_removed`, `fsm_txn_result_data_dropped`. Sources were restored byte-for-byte afterwards.

**Gates.** Final `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` (577 feature rows / 1040 T-ID rows, Nacos 191/191 anchored, 3.3.0 GA consistent) and `git diff --check` all rc=0. `cargo test --workspace --exclude batata-integration-tests` = **4249 passed / 0 failed / 33 ignored**, 137 result lines, zero `FAILED` (+10 over the committed 4239 baseline). F-CON-OTH-018's note now records that KV operations are atomic in the Raft FSM while node/service/check operations remain response-only; no F-ID / T-ID status or total changed.

**Boundary and next.** This slice was committed in `bdf2d5f0`. Node/service/check transaction verbs remain response-only as before, cross-transaction consistency still relies on the KVS table index, and upstream's full session/catalog transaction dispatch is not cloned. Remaining kernel items: catalog writes through Raft, a product decision for `?consistent`, and `LockDelay`.

### 37.26 Catalog HTTP writes through the Raft FSM (2026-11-19, committed in `bdf2d5f0`)

Continuation of #508 after §37.25. Backend-only: `batata-ui` untouched; no tag/version bump, no `--full`/matrix/SDK/perf run. Both this slice and §37.25 were committed in `bdf2d5f0`.

**Audit result.** Upstream has one durable catalog write path: HTTP `agent/catalog_endpoint.go:134-193` calls `Catalog.Register`/`Deregister`; the RPC forwards to the leader, holds a per-node write lock, and blocks on Raft commit (`agent/consul/catalog_endpoint.go:109-223,478-533`, `rpc.go:665-674,713-730,948-1024`); every FSM applies one memdb transaction (`fsm/commands_ce.go:158-208`). Batata's FSM already stored catalog/check configs in `CF_CONSUL_CATALOG` / `CF_CONSUL_HEALTH_CHECKS` and the apply hook rebuilt the in-memory views, but `/v1/catalog/register`, `/v1/catalog/deregister` and `/v1/agent/check/register|deregister` never proposed a Raft request in cluster mode: they mutated one node's RAM, produced local-only index bumps, and lost the state on restart. The `ConsulCatalogService::raft_node` field existed but was never wired in `build_inner_cluster`.

**Implementation.** Added a small `CatalogRaftSink` seam (implemented by `ConsulRaftWriter`) so catalog writes can be tested without booting openraft, and wired the cluster catalog service to it. `register_replicated()` prepares the entry without touching local state, proposes a stale-key `CatalogDeregister` first on ID rename, then proposes `CatalogRegister`; the FSM hook updates all nodes. `deregister_service_replicated()` and `remove_node_services_replicated()` propose `CatalogDeregister` for the resolved keys; the check branch of catalog deregistration proposes `HealthCheckDeregister`. Raft transport errors and rejected applies return HTTP 503 instead of acknowledging a local-only write. `catalog_index_after_write()` increments the local watch index only in standalone mode; in cluster mode the shared index is stamped by the FSM with the Raft log index. Plugin cluster construction now uses `ConsulCatalogService::with_raft(...)`.

**Tests and mutants.** Added eight catalog service tests: no local pre-write in cluster mode, stale deregister ordering on rename, service deregistration, node deregistration of every owned service, transport failure, rejected FSM apply, check-deregistration request shape, and standalone-versus-cluster index behavior. Eight targeted mutants were all KILLED: `catalog_register_raft_removed`, `catalog_rename_stale_deregister_removed`, `catalog_deregister_raft_removed`, `catalog_node_delete_removed`, `catalog_check_deregister_raft_removed`, `catalog_failure_ignored`, `catalog_index_increment_in_cluster`, `catalog_cluster_local_prewrite_added`. Sources were restored byte-for-byte afterwards.

**Gates.** Final `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` (577 feature rows / 1040 T-ID rows, Nacos 191/191 anchored, 3.3.0 GA consistent) and `git diff --check` all rc=0. `cargo test --workspace --exclude batata-integration-tests` = **4257 passed / 0 failed / 33 ignored**, 137 result lines, zero `FAILED` (+8 over the 4249 txn baseline). F-CON-CAT-001/002 notes now record FSM-authoritative writes; no F-ID / T-ID status or total changed.

**Boundary and next.** This slice was committed in `bdf2d5f0`. Bare-node registration remains derived from services because batata has no first-class node CF. `/v1/agent/check/register|deregister` config writes outside the catalog handler still update local registry state only; their status updates already use `RaftHealthReplicator`, and a separate slice should put check *config* on the same authoritative path. `agent.rs` still pre-writes its local naming store before proposing and still bumps the local catalog index on the origin node; those are read-your-writes/index-drift items for a later slice. Remaining ranked kernel items: `?consistent` product decision and `LockDelay`.

### 37.27 Agent check-config writes through the Raft FSM (2026-11-19, committed in `bdf2d5f0`)

Continuation of #508 after §37.26. Backend-only: `batata-ui` untouched; no tag/version bump, no `--full`/matrix/SDK/perf run. This slice and §§37.25–37.26 were committed in `bdf2d5f0`.

**Audit result.** Upstream has two distinct check channels: check *config* (register/deregister) reaches the leader through `agent/agent_endpoint.go` → `Catalog.Register`/`Deregister` and is applied in one FSM memdb transaction (`fsm/commands_ce.go`), while check *status* (pass/warn/fail/TTL) flows through `Catalog.UpdateCheck`. In batata the status path was already authoritative via `RaftHealthReplicator` + core `RaftRequest::HealthCheckTtlUpdate`, but check-config writes (`/v1/agent/check/register|deregister`, service maintenance, `replace-existing-checks`, catalog bulk check cleanup) only mutated one node's `InstanceCheckRegistry` and `ConsulCheckIndex` with no Raft proposal — so a follower never received the config and the origin lost it on restart, despite the FSM already having `HealthCheckRegister`/`HealthCheckDeregister` variants and `NamingStoreApplyHook` already restoring them on every node.

**Implementation.** Added a `HealthCheckRaftSink` seam (implemented by `ConsulRaftWriter`) so check writes can be tested without booting openraft, and wired the cluster health service to it via `with_raft_sink()`. `register_check()` now serializes the config and proposes `HealthCheckRegister` using the node-qualified `config.registry_key()` (the same key the apply hook uses on restore); `deregister_check()` proposes `HealthCheckDeregister`. A rejected apply or transport failure is surfaced as an error instead of being swallowed, so the leader cannot acknowledge a config that was never committed. Standalone mode has no sink and keeps local-only behaviour. Added `deregister_instance_checks_replicated()` for bulk service/node cleanup and routed `catalog.rs::drop_service_checks` through it. Removed the duplicate embedded-check propose in `agent.rs`, which had used a `"?"` fallback key inconsistent with the FSM restore key. Check status writes were left on the existing core-Raft replicator path.

**Tests and mutants.** Added five health-service tests: register/deregister emit the exact Raft requests with a node-qualified key, register fails closed on reject and transport failure, deregister fails closed on reject, standalone emits no Raft traffic, and bulk cleanup replicates one removal per check. Existing three-node cluster tests already prove `HealthCheckRegister`/`Deregister` apply on every node through the production hook. Four targeted mutants were all KILLED: `register_propose_removed`, `deregister_propose_removed`, `fail_closed_ignored`, `bulk_replication_removed`. Sources were restored byte-for-byte afterwards.

**Boundary and next.** This slice was committed in `bdf2d5f0`. `agent.rs` service registration still pre-writes its local naming store before proposing catalog writes and bumps the local catalog index on the origin node (read-your-writes/index-drift items, addressed in §37.28); the deregister monitor's local `deregister_all_instance_checks` still relies on each node reaping its own copy because critical status replicates. Remaining ranked kernel items: a product decision for `?consistent` and `LockDelay`.

### 37.28 Agent service writes: no local pre-write, FSM-stamped index (2026-11-19, committed in `bdf2d5f0`)

Continuation of #508 after §37.27. Backend-only: `batata-ui` untouched; no tag/version bump, no `--full`/matrix/SDK/perf run. This slice and §§37.25–37.27 were committed in `bdf2d5f0`.

**Audit result.** Upstream `agent/agent_endpoint.go` registers a local service under the agent's own state and lets anti-entropy publish it through the catalog Raft path; batata collapses local and catalog state into one `ConsulNamingStore`. The `/v1/agent/service/register|deregister` handlers wrote that store locally *before* proposing `CatalogRegister`/`CatalogDeregister`, swallowed Raft transport failures and rejected applies (log-only, still HTTP 200), and unconditionally called `index_provider.increment(ConsulTable::Catalog)` on the origin. The FSM already applies catalog writes on every node including the leader (`NamingStoreApplyHook::on_catalog_register/deregister`), so the pre-write was redundant, the swallowed failures acknowledged local-only writes, and the origin-only increment let the leader's blocking-query index drift from followers' FSM-stamped log index.

**Implementation.** Added an `AgentRaftSink` seam (production impl `ConsulRaftWriter`), stored on `ConsulAgentService`, so agent writes are testable without openraft. `upsert_service_entry()` / `remove_service_entry()` now write the local store directly only in standalone mode; in cluster mode they find the replaced key read-only, propose stale-key `CatalogDeregister` before `CatalogRegister` on rename, and fail closed (HTTP 503) on transport error or rejected apply. Both the primary service and the Connect sidecar registration route through the helper. Service deregistration routes check-config cleanup through the already replicated `deregister_instance_checks_replicated()`. `catalog_index_after_write()` increments the local watch index only in standalone; in cluster mode it returns the FSM-stamped shared index. The node bootstrap `register_consul_service`/`deregister_consul_service` were left unchanged: each node registers a node-unique `consul-<node>` id locally and replicates it, so there is no cross-node key collision and the local read-your-writes is intentional.

**Tests and mutants.** Added six agent-service tests: cluster register emits Raft with no local pre-write and no local index bump, rename emits stale deregister before register, register fails closed on reject and transport error, cluster deregister emits Raft without local pre-write, standalone write stays local and bumps the index, and cluster deregister fails closed on rejected apply. Four targeted mutants were all KILLED: `stale_deregister_removed`, `fail_closed_ignored`, `index_gate_removed`, `standalone_local_write_removed`. Sources were restored byte-for-byte afterwards.

**Boundary and next.** This slice was committed in `bdf2d5f0`. The startup self-registration keeps its intentional local pre-write for node-unique keys. Remaining ranked kernel items: a product decision for `?consistent` (whether to forward/redirect follower reads using `ConsulRaftWriter::linearizable_read`/`leader_addr`) and `LockDelay`.

### 37.29 Consistency reads: follower forwarding + leader ReadIndex (2026-11-19, committed in `bdf2d5f0`)

Continuation of #508 after §37.28. Backend-only: `batata-ui` untouched; no tag/version bump, no `--full`/matrix/SDK/perf run. This slice and §§37.25–37.28 were committed in `bdf2d5f0`.

**Audit result.** Upstream `agent/http.go:1145-1203` parses `?stale`, `?consistent`, `?leader`, `?cached`, `?max_stale` and rejects `stale+consistent` / `cached+consistent` with HTTP 400. `agent/consul/rpc.go:700-729,774-777` forwards every non-stale read to the local Raft leader, while `agent/blockingquery/blockingquery.go:117-167` performs `ConsistentRead()` only for `RequireConsistent`. Batata parsed the flags in `consul_meta.rs` but only three read handlers called `ensure_linearizable_read()`, and all of them swallowed `NotLeader` and served the follower's local FSM. Default reads never verified leadership, no parameter conflict was rejected, and the core Raft node only forwards writes, not HTTP reads.

**Implementation.** Added `read_consistency.rs` with a `ConsulReadPolicy` seam and a `ConsulReadConsistency` Actix middleware wrapped around the whole `/v1` scope in `plugin.rs`. Followers proxy non-stale GET/HEAD requests to the leader's Consul HTTP endpoint, preserving method, query string, ACL/auth headers and body, with a single-forward marker (`X-Batata-Consul-Forwarded`) plus a 610 s timeout suitable for blocking queries. The leader HTTP address is derived from the Raft listener address by the repository's `http_port - 1000` convention (`raft_addr_to_http_addr`, IPv4/IPv6/hostname safe); unknown leader, transport failure, or a second forward returns fail-closed HTTP 503 with `X-Consul-Leader-Address`. Standalone nodes are local authorities. `?stale`/`?max_stale` stay local; `?consistent` gets a real leader-side ReadIndex via `RaftReadPolicy::verify_leader()`; default/`?leader` forward without a barrier, matching upstream. Agent-local, status, event, snapshot and coordinate paths stay on the contacted node. The old per-handler consistency blocks in `kv.rs` and `catalog.rs` were removed so each `?consistent` request performs exactly one barrier.

**Tests and mutants.** Added eleven middleware tests: Raft→HTTP address conversion, mode classification, conflict rejection, local-only path exclusion, leader verification, failed verification blocking local reads, stale locality, successful forwarding with header preservation, loop guard, and no forwarding for agent-local paths. Seven targeted mutants were all KILLED: `leader_addr_dropped`, `stale_mode_forwarded`, `conflict_allowed`, `read_index_skipped`, `loop_guard_removed`, `local_path_forwarded`, `forward_marker_not_detected`. Sources were restored byte-for-byte afterwards.

**Gates.** Final `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` (577 feature rows / 1040 T-ID rows, Nacos 191/191 anchored, 3.3.0 GA consistent) and `git diff --check` all rc=0. `cargo test --workspace --exclude batata-integration-tests` = **4279 passed / 0 failed / 33 ignored**, 137 result lines, zero `FAILED` (+11 over the 4268 agent-slice baseline). F-CON-CORE-005 note now records leader forwarding, ReadIndex, and local stale behavior; no F-ID / T-ID status or total changed.

**Boundary and next.** This slice was committed in `bdf2d5f0`. The HTTP address is derived from the fixed Raft-port offset, so deployments using unrelated HTTP/Raft port pairs need an explicit mapping before enabling non-stale forwarding. Cross-DC forwarding is still absent, client-side `?cached` result caching is not implemented, and gossip-backed agent/coordinate/event state is intentionally local. Remaining ranked kernel item: `LockDelay`.

### 37.30 Consul LockDelay: leader pre-commit guard + per-node apply recording (2026-11-19, committed in `bdf2d5f0`)

Continuation of #508 after §37.29. Backend-only: `batata-ui` untouched; no tag/version bump, no `--full`/matrix/SDK/perf run. This slice and §§37.25–37.29 were committed in `bdf2d5f0`.

**Audit result.** Upstream `agent/consul/state/delay_ce.go` stores lock-delay expirations in server-local wall time and deliberately keeps them out of the deterministic FSM, because peers' clocks are not comparable. `agent/consul/kvs_endpoint.go` checks `KVSLockDelay()` on the leader before committing `KVLock`, and `agent/consul/state/session.go::deleteSessionTxn` sets the delay for every key held by an invalidated session, capped by `structs.MaxLockDelay = 60s` (`agent/structs/structs.go`). Batata parsed and returned `Session.LockDelay`, but never stored an expiration, never rejected a reacquire, and never applied the delay on a committed session destroy.

**Implementation.** Added `batata_consistency::raft::write_guard` with a pre-commit `RaftWriteGuard` hook. `write_with_index()` now runs `validate()` and then `on_accepted()` only on the leader, before `client_write`; follower-forwarded writes re-enter the leader through the Raft management gRPC service and hit the same guard. `ConsulLockDelay` is a shared per-node `DashMap<String, Instant>` capped at 60 s; its `set()` is idempotent for an already-active delay so committed-apply replay cannot extend it. `ConsulLockDelayGuard::validate()` rejects `KVAcquireSession` and `/v1/txn` `lock` verbs on delayed keys for Consul plugin writes only. `on_accepted()` records held keys from committed state when a `SessionDestroy` is proposed, closing the window between commit and FSM apply. `session_delay_info()` captures the pre-apply `kidx:` keys and configured delay; `ConsulApplyHook::on_session_lock_delay()` replays the same payload on every node. Standalone mode has no Raft guard, so `ConsulKVService` checks the shared map directly for both direct acquire and txn lock, and `ConsulSessionService::destroy_session()` records the delay after its FSM apply. Plugin startup wires one shared map into KV/session services, the apply hook, and the Raft write guard.

**Tests and mutants.** Added nine `lock_delay` unit tests (cap, expiry, replay idempotency, plugin filtering, active-key filtering, txn lock verbs, accepted-session recording), three core Raft guard-ordering tests (leader validate→accepted ordering, follower skip, rejected validation skips accepted), two standalone session tests (destroy blocks reacquire; expiry allows it), one standalone txn-lock test, and one three-node cluster test proving every node records the committed delay. Thirteen targeted mutants were all KILLED: `lock_delay_cap_removed`, `expired_key_active`, `txn_lock_without_session`, `guard_validate_noop`, `txn_lock_ignored`, `accepted_destroy_not_recorded`, `apply_hook_not_recorded`, `held_keys_dropped`, `standalone_txn_bypass`, `standalone_acquire_bypass`, `standalone_session_not_recorded`, `accepted_hook_skipped`, `follower_runs_guard`. Sources were byte-restored with mtime bumped after every run.

**Gates.** Final `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` (577 feature rows / 1040 T-ID rows, Nacos 191/191 anchored, 3.3.0 GA consistent) and `git diff --check` all rc=0. `cargo test --workspace --exclude batata-integration-tests` = **4296 passed / 0 failed / 33 ignored**, 137 result lines, zero `FAILED` (+17 over the 4279 consistency-read baseline). F-CON-KV-002 and F-CON-SES-002 notes now record leader enforcement and per-node delay recording; no F-ID / T-ID status or total changed.

**Boundary and next.** This slice was committed in `bdf2d5f0`. Lock delay remains leader-local wall time as upstream requires, so a new leader does not inherit expirations recorded by the old leader; unlike upstream there is no RPC that transfers the delay map during leader change. The pre-commit guard slot is single-owner and is currently claimed by Consul only. `LockDelay` from sessions destroyed while batata was stopped is not reconstructed at startup. These are the last ranked Consul kernel item from the earlier audit; broader Serf/anti-entropy/WAN/DNS and full Connect CA lifecycle gaps remain outside this compatibility layer.

### 37.31 Commit checkpoint and Path A real-Envoy acceptance (2026-11-19)

User instruction: "提交。继续". The six uncommitted Consul backend slices in §§37.25–37.30 were committed together as **`bdf2d5f0`** (`fix(consul): complete Raft-authoritative HTTP semantics`, 20 files, +4144/-641, including `write_guard.rs`, `lock_delay.rs`, `read_consistency.rs`). Pre-commit gates were green and workspace unit tests were **4296/0/33**; `batata-ui` was untouched. `gitee/main` was pushed successfully. `origin/main` hit a transient proxy `Empty reply` / `CONNECT 502` even with HTTP/1.1; it remains to be back-filled when the network recovers. No version/tag/publish/yank/archive and no clean `--full` in this round.

**Path A Envoy setup.** Completed the outstanding Path A validation from §37.21. Used the current-commit debug server with `BATATA_MESH_XDS_ENABLED=true`, `BATATA_PLUGIN_CONSUL_ENABLED=true`, `BATATA_CORE_AUTH_ENABLED=false`, and an isolated embedded data dir under `data/path-a-envoy-authoff`. A new bootstrap under that same repo data dir points ADS at `host.containers.internal:15010` (the Path B bootstrap uses 8502); `--mode validate` passed with the already-present Envoy v1.38 image. The image's default entrypoint could not `chown /dev/stdout` in this sandbox, so the probe was run with `--entrypoint envoy`, which changes no product code. One persistent Nacos instance was registered through `/nacos/v2/ns/instance`, then real Envoy v1.38 was attached over Podman.

**Result — PASS.** Envoy accepted the Path A generated resources with no NACK and reached `all dependencies initialized. starting workers`.

| Resource | Evidence from real Envoy |
|---|---|
| CDS | `cds: response indicates 1 added/updated cluster(s)`; `/config_dump` → `dynamic_active_clusters: DEFAULT@@path-a-web` (type EDS, ADS config source) |
| EDS | `/clusters?format=json` → host `127.0.0.1:8080`; after the 15 s heartbeat timeout it became `eds_health_status: UNHEALTHY`, matching the Nacos instance becoming unhealthy. No EDS health bug: the xDS layer faithfully tracked Nacos health. |
| LDS | `lds: add/update listener 'DEFAULT@@path-a-web-listener'`, plus `ingress-listener`; `/config_dump` lists both dynamic listeners |
| RDS | `dynamic_route_configs=1`, `default-routes` with vhost `DEFAULT@@path-a-web-vhost` and route prefix `/` → cluster `DEFAULT@@path-a-web` |

**Live data-source update.** After registering a second Nacos service, the 5 s Path A poll emitted new events without restarting Envoy: logs show `cds: added/updated 1 cluster(s)` and `lds: add/update listener 'DEFAULT@@path-a-api-listener'`; `/config_dump` then reported both `DEFAULT@@path-a-web` and `DEFAULT@@path-a-api` clusters and their listeners. This proves the `startup/xds_nacos_source.rs` → `NacosSyncBridge` → ADS path is live, not only an initial snapshot.

**Cleanup and boundary.** The Envoy container was removed, the batata background process stopped, and ports 15010/8848/8500/19901/11000 are closed. No image pull, no product code change, no compat F-ID/T-ID change, no gate run and no commit for this acceptance slice. Upstream's native `nacos.istio.mcp.server.enabled` / port 18848 remains a separate Phase 1 product decision; Path A here is the batata ADS port 15010 path only.

### 37.32 Phase 1 Nacos Istio MCP ServiceEntry server (2026-11-19, committed in `a26a1798`)

Continuation of #508 after the Phase 1 scope decision. Backend-only: `batata-ui` untouched; no tag/version bump, no `--full`/matrix/SDK/perf run. The previous checkpoints `bdf2d5f0` and `bcf77f4a` are pushed to both `gitee/main` and `origin/main`. This MCP-only checkpoint was committed as `a26a1798 feat(mesh): add Nacos Istio MCP ServiceEntry server` and pushed to both remotes; the config-source ADS and port-override follow-up is recorded in §37.33.

**Scope decision.** Upstream Nacos 3.3.0 port 18848 hosts two gRPC services: Istio MCP `ResourceSource` and Envoy xDS ADS (`IstioServer.java:57-80`). The user initially chose the recommended MCP-only slice because batata already has Path A xDS on 15010 and Consul Connect xDS on 8502. Real Istio sink acceptance later proved that an Istio `configSources: xds://...` client opens the ADS service, so the minimal config-source ADS stream was added in §37.33; full Nacos xDS data-plane ADS and VirtualService/DestinationRule-to-RDS stay deferred. Canonical config keys are `batata.istio.mcp.server.enabled/port`; `nacos.istio.mcp.server.*` is documented as the upstream mapping only.

**Audit result.** Upstream MCP serves one collection, `istio/networking/v1alpha3/serviceentries`, over a bidirectional stream. `NacosMcpService.java:62-200` sends full-state `Mcp.Resources` with a fresh nonce, logs but ignores `incremental`, and never fills `removed_resources`. The payload is an MCP `Resource` wrapper (`metadata=1`, `google.protobuf.Any body=2`) whose body type URL is `type.googleapis.com/istio.networking.v1alpha3.ServiceEntry`. Service data comes from Naming v2 events; healthy/enabled instances are kept, panic mode falls back to all instances, the key is `name.group.namespace`, the host is that key plus `nacos.istio.domain.suffix` (default `nacos` with no leading dot), and ServiceEntry port is 0 with per-endpoint port maps. Upstream has no auth, TLS, or health service on 18848.

**Implementation.** Added four hand-written minimal protos under `crates/batata-mesh/proto/` with upstream-verified field numbers: `mcp.proto`, `mcp_metadata.proto`, `mcp_resource.proto`, `istio_service_entry.proto`. `mcp/encode.rs` converts the existing `ServiceEntry` DTO into protobuf, wraps it in `Any` and MCP `Resource`, and emits a sorted full-state `Resources` response. `mcp/grpc.rs` implements tonic `ResourceSource`, tracks nonce/ACK/NACK, ignores `incremental` like upstream, broadcasts full snapshots from `BatataMcpService::publish_snapshot()`, and serves on a caller-bound listener so port conflicts fail startup synchronously. `McpServerConfig` gained `domain_suffix` (default `nacos`); `nacos_to_service_entry` now uses port 0, panic mode, and `Resolution::Static`. `batata-server/src/startup/istio_mcp.rs` reuses `spawn_nacos_source` with an independent event channel/cache, so a slow MCP sink cannot block Path A xDS. `IstioMcpServerHandle` stops the producer first, awaits the bridge, then signals the gRPC server. Typed config gained `batata.istio.mcp.server.port` (default 18848), validation, accessors, YAML/configmap placeholders, and `nacos.*` mapping docs.

**Tests and mutants.** Added three protobuf encoder tests (including a hardcoded wire-byte anchor for upstream field numbers), two stream-service tests, one panic-mode generator test, one real tonic `istio_mcp_e2e` test (initial full state, ServiceEntry decoding, ACK, live full-state replacement), four startup tests (disabled, naming→ServiceEntry, snapshot publication, port conflict), and three config tests (defaults, overrides, port validation). Ten targeted mutants were all KILLED: collection string, Any type URL, MCP registryType label, upstream domain suffix, panic-mode endpoints, bridge snapshot publish, bind uses configured port, port validation entry, default MCP port, and ServiceEntry hosts field number. Sources were byte-restored with mtime bumped after each run.

**Gates.** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` (581 feature rows / 1044 T-ID rows, Nacos 195/195 anchored, 3.3.0 GA consistent), `git diff --check`, and `cargo test --workspace --exclude batata-integration-tests` = **4310 passed / 0 failed / 33 ignored** all succeeded (+14 over the 4296 baseline). Added `F-NAC-ISTIO-001..004` and four T-IDs; Nacos totals are now 201 F-IDs / 405 T-IDs, global totals 581 / 1044.

**Boundary and next.** This checkpoint implements the MCP collection on 18848 and is committed in `a26a1798`. Deferred at that point: the config-source ADS path on the same port, the `core/v1alpha1/MeshConfig` ignored type, VirtualService/DestinationRule config-to-RDS, upstream's two-level `nacos.extension.naming.istio.enabled` module gate (batata has one canonical enable key), auth/TLS/readiness (upstream has none), transfer of `nacos.istio.domain.suffix` to a flat config key, and a real Istio sink acceptance run. The first two plus the acceptance run are closed in §37.33.

### 37.33 Istio config-source ADS, opt-in ServiceEntry port, and real pilot acceptance (2026-11-19, committed in `6eb4e7ab`)

Continuation of #619 after `a26a1798`. Backend-only: `batata-ui` untouched; no tag/version bump, no `--full`/matrix/SDK/perf run. This slice was committed as `6eb4e7ab feat(mesh): add Istio config-source ADS and port override` (21 files, +677/-42) and pushed to both `gitee/main` and `origin/main`; local/gitee/origin HEADs are aligned.

**Why the scope expanded.** The first real-sink attempt used `docker.io/istio/pilot:1.13.5`, but that image is amd64-only and crashes on this arm64 host. Istio `1.15.5` was pulled with `--platform linux/arm64` and started with `INJECT_ENABLED=false` and an empty validation-webhook config name. Pilot opened an ADS stream to `18848`, not MCP `ResourceSource`: Istio's `configSources: xds://host.containers.internal:18848` path uses `AggregatedDiscoveryService::StreamAggregatedResources`. Upstream Nacos registers both services on the same plaintext gRPC server (`IstioServer.java:57-80`), so this is upstream-compatible rather than a batata-only workaround.

**Upstream wire contract verified.** Pilot's `ConfigInitialRequests()` requests Pilot GVKs: `networking.istio.io/v1alpha3/ServiceEntry`, `core/v1alpha1/MeshConfig`, and the other collections. Upstream Nacos deliberately sends no response for MeshConfig, sends empty full-state responses for other GVKs, and wraps ServiceEntry as outer `Any{type_url=type.googleapis.com/istio.mcp.v1alpha1.Resource}` containing an MCP `Resource` whose body is `type.googleapis.com/istio.networking.v1alpha3.ServiceEntry`. Batata's `mcp/ads.rs` mirrors that subset: per-GVK nonce/ACK/NACK tracking, full-state replacement on `publish_snapshot()`, empty full state for unknown collections, MeshConfig ignored, and Delta `Unimplemented`. The same tonic server on 18848 now registers both `ResourceSourceServer` and `AggregatedDiscoveryServiceServer`.

**Port-0 finding and fix.** Upstream Nacos emits ServiceEntry port `0` with real instance ports only in endpoint port maps. Istio 1.15 rejected that config on ingest with `port number 0 must be in the range 1..65535`. The user chose the opt-in override. `batata.istio.mcp.server.service-entry-port` defaults to `0` for upstream fidelity, accepts hyphen/underscore/env aliases, is validated to `0..=65535`, and is threaded through `Configuration::istio_mcp_service_entry_port()` → `start_istio_mcp_service()` → `McpServerConfig::service_entry_port`. With `18080`, pilot stored the ServiceEntry and the rejection warning disappeared.

**Tests and mutants.** Added six `mcp/ads.rs` unit tests, one ADS encoder test, one generator port-override test, three config tests (default, allocation alias, validation/env alias), and one real tonic ADS e2e test. Seven targeted mutants were all KILLED: ADS ServiceEntry GVK literal, MCP outer `Any` type URL, MeshConfig ignored GVK, ADS service registration on 18848, MCP default ServiceEntry port, port-override propagation, and typed-config default port. Sources were byte-restored with mtime bumped after each run; affected-package tests were rerun green.

**Gates.** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py`, `git diff --check`, and `cargo test --workspace --exclude batata-integration-tests` all succeeded: **4322 passed / 0 failed / 33 ignored** (+12 over the `a26a1798` baseline of 4310). A pre-existing `cargo::unused_dependencies` manifest warning for `serde_json` in `batata-mesh` appears during test compilation; no `Cargo.toml` was changed in this slice. Compat docs gained `F-NAC-ISTIO-005/006` and five T-IDs: Nacos 203 F-IDs / 410 T-IDs, global 583 / 1049; Nacos 🟢 is 197/203 (97%).

**Real Istio 1.15.5 acceptance.** Batata started with `--batata.istio.mcp.server.enabled=true --batata.istio.mcp.server.port=18848 --batata.istio.mcp.server.service-entry-port=18080`; pilot used `--meshConfig=/etc/istio/config/mesh` with `configSources: xds://host.containers.internal:18848`. Pilot logs show `Received host.containers.internal:18848 type networking.istio.io/v1alpha3/ServiceEntry cnt=1` and `Push debounce stable[1] 1 for config ServiceEntry/default/DEFAULT-istio-mcp-webnacos`. After registering a second Nacos service (`istio-mcp-api`, group `DEFAULT`), batata logged `MCP sync complete version=2 service_entries=2` and pilot logged `ServiceEntry cnt=2` plus `Push debounce stable[2] 2 for config ServiceEntry/default/DEFAULT-istio-mcp-apinacos and 1 more configs`. No `port number 0` store rejection remained. Kubernetes watch errors from the absent local API server are unrelated to the config-source path, and pilot debug endpoints were inconclusive; store/ingest evidence comes from the ADS receive and push-debounce logs.

**Cleanup and boundary.** The `istio-mcp-pilot-probe` container was removed, the batata acceptance process stopped, and ports 8848/18848/15010/18080/19876 are closed. Still deferred at that checkpoint: full Nacos xDS data-plane ADS (closed in §37.34), VirtualService/DestinationRule config-to-RDS, a flat `nacos.istio.domain.suffix` key, the upstream two-level module gate, auth/TLS/readiness (upstream has none), and a real Envoy data-plane test driven by Istio-ingested ServiceEntry.

### 37.34 Envoy CDS/EDS/LDS/RDS on 18848 (2026-11-20, committed in `c20aff95`)

Continuation of task `#624` after the Phase 2 scope choice. Backend-only: `batata-ui` untouched; no tag/version bump, no `--full`/matrix/SDK/perf run. Committed on explicit user instruction as `c20aff95` (`feat(mesh): serve Envoy xDS on 18848`, 12 files, +467/-40). `gitee/main` was pushed; `origin/main` was blocked by a transient proxy `CONNECT 502` and still needs a back-filled `git -c http.version=HTTP/1.1 push origin main`.

**Upstream contract.** `ApiConstants.java:55-63` defines the four standard Envoy type URLs served on Nacos 18848. `NacosXdsService.java:121-157,228-263,292-305` builds a discovery response per requested GVK with `Any` resources from the matching generator and `version_info = ResourceSnapshot.version`; `CdsGenerator.java:62-94`, `EdsGenerator.java:62-89`, `LdsGenerator.java:99-124` and `RdsGenerator.java:76-98` generate real protobuf Cluster, ClusterLoadAssignment, Listener and RouteConfiguration resources. MeshConfig is ignored, and unknown GVKs fall through to `EmptyXdsGenerator`.

**Implementation.** `sync.rs::build_resource_snapshot` is now the single naming-to-xDS projection shared by Path A and 18848, so the two ADS ports cannot drift on cluster/endpoint/listener/route generation. `BatataMcpService` carries the latest `ResourceSnapshot` in every published `McpSnapshot`; `publish_snapshot_with_xds()` replaces it and broadcasts one combined full-state update. `mcp/ads.rs` maps the four Envoy type URLs to real protobuf `Any` resources with deterministic name ordering and the xDS snapshot version. ServiceEntry keeps its MCP-wrapper payload and numeric MCP version; MeshConfig remains silent; SDS/Runtime and unknown GVKs remain on the empty full-state generator. `startup/istio_mcp.rs` builds the xDS snapshot from the same service cache as ServiceEntry and publishes both atomically on every naming event.

**Tests and mutants.** Added two `mcp/ads.rs` tests (all four CDS/EDS/LDS/RDS type URLs decode as real protobuf, plus the SDS boundary), one real tonic `istio_mcp_e2e` test covering CDS/EDS/LDS/RDS on 18848, and extended the startup snapshot test to assert clusters, endpoints, listeners and routes. Ten targeted mutants were all KILLED: CDS/EDS/LDS/RDS `Any` type URLs, xDS `version_info`, SDS accepted as an xDS GVK, current snapshot losing its xDS payload, startup publishing without the xDS snapshot, startup disabling listeners, and the shared snapshot builder returning empty for non-empty naming data. Sources were byte-restored with mtime bumped after each run.

**Gates.** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py`, `git diff --check`, and `cargo test --workspace --exclude batata-integration-tests` all succeeded: **4325 passed / 0 failed / 33 ignored** (+3 over the `b0aca4d6` baseline of 4322). Compat checker: 584 feature rows / 1052 T-ID rows, 198/198 Nacos anchors, 3.3.0 GA alignment. Added `F-NAC-ISTIO-007` and three T-IDs: Nacos 204 F-IDs / 413 T-IDs, global 584 / 1052; Nacos 🟢 is 198/204 (97%).

**Boundary and next.** This slice implements real data-plane resources on 18848. A real Envoy v1.38 data-plane run against those four type URLs is recorded in §37.35; the real Istio pilot acceptance remains evidence for ServiceEntry ingestion only. VirtualService/DestinationRule config-to-RDS, the flat `nacos.istio.domain.suffix` key, the upstream two-level module gate, and auth/TLS/readiness remain deferred. The new work in §37.35 is not committed.

### 37.35 Real Envoy xDS acceptance on 18848 and SotW subscription fix (2026-11-20, committed)

Continuation of `#508` after `c20aff95`. Backend-only: `batata-ui` untouched; no tag/version bump, no `--full`/matrix/SDK/perf run. This section records a real-sink acceptance run plus one correctness fix found by that run; it was committed as `33c0560c` and dual-pushed.

**First run against the committed code.** Rebuilt the debug server from `c20aff95` and started it with `BATATA_ISTIO_MCP_SERVER_ENABLED=true`, `BATATA_ISTIO_MCP_SERVER_SERVICE_ENTRY_PORT=18080`, `BATATA_CORE_AUTH_ENABLED=false` and an isolated embedded data dir under `data/istio-mcp-xds-acceptance`. A bootstrap under the same dir pointed Envoy ADS at `host.containers.internal:18848` (admin `19901`, placeholder `11000`); `envoy --mode validate` passed and the probe again used `--entrypoint envoy` because the image's default entrypoint cannot `chown /dev/stdout` in this sandbox. No image pull was needed. After registering `public/DEFAULT/xds-web` (`127.0.0.1:8080`), real Envoy v1.38 accepted all four dynamic types with no NACK and reached `all dependencies initialized. starting workers`: `dynamic_active_clusters = DEFAULT@@xds-web`, `dynamic_listeners = DEFAULT@@xds-web-listener + ingress-listener`, EDS host `127.0.0.1:8080`, and RDS `default-routes` with `DEFAULT@@xds-web-vhost` routing `/` to that cluster.

**Live-update defect found.** Registering a second service `xds-api` (`127.0.0.1:8081`) updated LDS and RDS but did not activate the new cluster. Envoy logged `gRPC config: initial fetch timed out for type.googleapis.com/envoy.config.endpoint.v3.ClusterLoadAssignment`. Root cause in `mcp/ads.rs`: every request carrying a known nonce was treated as an ACK, but Envoy's new EDS subscription for the added cluster carries the previous ACK nonce together with a changed `resource_names` set; the stream returned no response. The same code also emitted full-state resources for every watched type instead of honoring non-wildcard `resource_names`.

**Fix.** The ADS stream now stores the requested name set per type. An ACK only settles the last nonce when that set is unchanged; a changed set is a new subscription and gets a fresh response. `encode_envoy_resources` filters non-wildcard CDS/EDS/LDS/RDS responses by the requested names, while wildcard subscriptions keep full state. ServiceEntry, MeshConfig-ignore, SDS/Runtime and unknown-GVK behavior are unchanged.

**Second run against the fixed code.** Using a fresh data dir under `data/istio-mcp-xds-acceptance-2`, the same Envoy probe received `xds-web` at startup. After registering `xds-api`, logs showed `lds: add/update listener 'DEFAULT@@xds-api-listener'` and a CDS response with two clusters; `/config_dump` then listed both `DEFAULT@@xds-web` and `DEFAULT@@xds-api` in `dynamic_active_clusters`, both service listeners, and both virtual hosts. `/clusters?format=json` returned `127.0.0.1:8080` and `127.0.0.1:8081` with `eds_health_status: HEALTHY`. No NACK and no EDS `timed out` line appeared. This closes the linked real-sink xDS acceptance left open in §37.34.

**Tests, mutants and gates.** Added one `mcp::ads::tests` case for name-filtered versus wildcard EDS responses and one real tonic `istio_mcp_e2e` case proving that an ACK carrying a changed EDS subscription gets a fresh response. Three targeted mutants were all KILLED: the ACK guard accepting changed subscriptions, the resource-name filter removed, and requested names dropped. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` and `git diff --check` passed; `cargo test --workspace --exclude batata-integration-tests` = **4327 passed / 0 failed / 33 ignored** (+2 over `c20aff95`). Compat checker reports 584 feature rows / 1054 T-ID rows and 198/198 Nacos anchors. `F-NAC-ISTIO-007` gained two T-IDs; no feature count changed.

**Cleanup and boundary.** Both Envoy containers were removed, both batata background processes stopped, and ports 8848/18848/19901/11000 are closed. The acceptance harness files live in ignored `data/` directories and are not part of the commit. Real Istio pilot ingestion of these four Envoy resources, the flat domain-suffix key, the upstream two-level module gate, and auth/TLS/readiness remain deferred. Config-tagged VirtualService → RDS was implemented next and is recorded in §37.36; DestinationRule remains validate-only like upstream.

### 37.36 Config-tagged VirtualService → RDS on 18848 (2026-11-20, committed in `9acc1d60`)

Continuation of `#508` after `33c0560c`. Backend-only: `batata-ui` untouched; no tag/version bump, no `--full`/matrix/SDK/perf run. This slice closes the upstream VirtualService-to-RDS gap on port 18848 and was committed as `9acc1d60` (`feat(mesh): compile tagged VirtualService configs to RDS`) then dual-pushed.

**Upstream contract.** `ConfigTagUtil.java:28-34,41-75` enables Istio processing when the comma-separated `config_tags` value contains `virtual-service` or `destination-rule`, normalizing hyphens away and comparing case-insensitively. `ConfigOperationService.java:161-171` publishes an in-process `IstioConfigChangeEvent` carrying raw content; `IstioConfigProcessor.java:90-139` accepts only `networking.istio.io/v1alpha3` with `VirtualService` or `DestinationRule` kind and metadata/spec. `RdsGenerator.java:136-225` compiles each VirtualService into a `RouteConfiguration` named `<metadata.name>_route_config`, using `spec.hosts` as domains, the last URI prefix/exact match as the route match, and the first destination host as the cluster; regex and redirect fields are not part of upstream's checked-in model subset. DestinationRule is parsed and then discarded.

**Implementation.** Added `mcp/virtual_service.rs` with upstream tag normalization, YAML/JSON envelope validation, a config-specific DTO for Istio's map-style `uri: { prefix: ... }` matches, and conversion into the existing native Envoy route types. Tagged configs are loaded from `ConfigStorageData.config_tags` by `startup/istio_mcp_config.rs` on a 5s cadence (upstream uses an in-process event; batata avoids depending on a dead fuzzy-watch broadcast). `start_istio_mcp_service` now consumes both naming and config events in one bridge task; that bridge remains the only snapshot publisher, so a config update cannot race a naming update. Config routes are served as standalone `RouteConfiguration` resources and their virtual hosts are also merged before the catch-all host in `default-routes`, because the current batata LDS listeners reference `default-routes`. Regex and redirect routes are skipped rather than guessed. DestinationRule remains parse-validated only, matching upstream.

**Real Envoy acceptance.** Using ignored harness `data/istio-mcp-vs-rds-acceptance-2`, registered `public/DEFAULT/vs-web` at `127.0.0.1:8080` and published `vs-web.yaml` with `configTags=virtual-service`. Envoy v1.38 received `default-routes` with a new `vs-web` virtual host (`vs-web.nacos`) routing `prefix: /api` to cluster `DEFAULT@@vs-web`. Republishing the same config with `prefix: /v2` produced a live RDS update to `/v2`. No NACK, rejection or xDS timeout appeared. Both Envoy containers and batata processes were stopped and ports 8848/18848/19901/11000 verified closed.

**Tests, mutants and gates.** Added seven `mcp::virtual_service::tests` cases and one `startup::istio_mcp::tests` case covering tag normalization, envelope validation, prefix/exact/regex conversion, standalone and merged routes, untagged config exclusion, and config-to-snapshot wiring. Targeted mutants: 8/8 killed in the converter and 3/3 killed in the startup wiring; sources were byte-restored with mtime bumped. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` and `git diff --check` passed; `cargo test --workspace --exclude batata-integration-tests` = **4335 passed / 0 failed / 33 ignored** (+8 over `33c0560c`). Compat checker reports 585 feature rows / 1057 T-ID rows and 199/199 Nacos anchors. Added `F-NAC-ISTIO-008` plus three T-IDs; Nacos is 199/205 🟢 and the global total is 585 / 1057.

**Boundary and next.** Batata polls persisted configs every 5s instead of receiving upstream's in-process publish event; config deletion is removed from the next poll rather than pushed immediately. DestinationRule, the upstream two-level module gate, the mis-scoped "Pilot ingests Envoy CDS/EDS/LDS/RDS" acceptance target (see §37.40), and auth/TLS/readiness remain deferred. The flat domain-suffix key was implemented next and is recorded in §37.37.

### 37.37 Flat Istio domain-suffix config key (2026-11-20, committed as `13995ce2`)

Continuation of `#508` after `9acc1d60`. Backend-only: `batata-ui` untouched; no tag/version bump, no `--full`/matrix/SDK/perf run. This slice closes the configuration-key gap that was left explicitly deferred in §§37.33–37.36.

**Upstream contract.** `IstioConfig.java:45-46` binds `nacos.istio.domain.suffix` with default `nacos`; `ServiceEntryMcpGenerator.java:69` appends the configured value verbatim to the service-map key. `NacosResourceManagerInitialSnapshotTest.firstStreamAndXdsUseConfiguredSuffix` sets `.example.test` and asserts the generated ServiceEntry host is `orders.example.test`, confirming that a leading dot belongs in the configured value when a DNS-style host is desired.

**Implementation.** `batata-server-common` gains `batata.istio.domain.suffix` under `istio.domain.suffix`, default `nacos`, with `BATATA_ISTIO_DOMAIN_SUFFIX` registered as an explicit env alias. `Configuration::istio_domain_suffix()` feeds `start_istio_mcp_service(..., domain_suffix, ...)`, which now sets `McpServerConfig::domain_suffix` instead of relying on the struct default. Existing callers pass `nacos`, so default wire behavior is unchanged. Config-derived VirtualService RDS domains remain `<host>.nacos`: upstream `RdsGenerator.java:55` hard-codes `.nacos` rather than reading `IstioConfig.domainSuffix`, so changing those domains would move batata away from the audited upstream behavior.

**Tests, mutants and gates.** Added a typed-config default/override assertion set and a startup test proving `.example.test` reaches ServiceEntry hosts as `web.example.test`. Three targeted mutants were all KILLED: changed typed default, accessor ignoring the typed value, and startup wiring ignoring the configured suffix. Sources were byte-restored with mtime bumped. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py`, `git diff --check` and `cargo test --workspace --exclude batata-integration-tests` all passed: **4336 passed / 0 failed / 33 ignored** (+1 over `9acc1d60`). Compat checker reports 585 feature rows / 1058 T-ID rows and 199/199 Nacos anchors. Added `T-NAC-ISTIO-003-02`; no feature count changed.

**Boundary and next.** The key is intentionally scoped to generated MCP ServiceEntry hosts; the config-source RDS suffix, upstream two-level module gate, the mis-scoped "Pilot ingests Envoy CDS/EDS/LDS/RDS" acceptance target (see §37.40), and auth/TLS/readiness remain deferred. The slice was committed as `13995ce2` and dual-pushed; config-publish latency was closed next in §37.38, while config deletion was audited and intentionally left without an Istio push to match upstream.

### 37.38 Immediate tagged-config publish push; delete stays a no-op (2026-11-20, committed in `0a4e17d9`)

Continuation of `#508` after `13995ce2`. Backend-only: `batata-ui` untouched, no tag/version bump, no `--full`/matrix/SDK/perf run. The audit reversed the initial assumption that deletion should be pushed immediately: doing so would move batata away from upstream.

**Upstream contract.** `ConfigOperationService.java:165-171` publishes `IstioConfigChangeEvent` only inside successful `publishConfig` when `ConfigTagUtil.isIstio(configTags)` is true. `IstioConfigProcessor.java:62-77` consumes that event, revalidates content, rebuilds the service snapshot and calls `NacosXdsService.handleConfigEvent`; `NacosXdsService.java:270-290` sends a full RDS response immediately (no MCP push). Delete emits only plain `ConfigDataChangeEvent` at `ConfigOperationService.java:297-317`, never checks Istio tags and has no Istio subscriber, so the old route remains until a later tagged publish replaces the full RDS set or the client reconnects. There is no upstream delete-oriented test. This means the correct fidelity target is **publish → immediate full RDS push; delete → no Istio push**, not deletion propagation.

**Implementation.** `ConfigChangeNotifier` now owns a bounded publish-only broadcast (`ConfigPublishEvent`). `notify_publish()` keeps the existing long-poll wakeup and additionally broadcasts; only successful v2, v3 admin and gRPC publish paths call it. Delete paths still call `notify_change`, so they cannot trigger Istio republishing. `start_istio_mcp_service` receives the shared notifier, subscribes once, and reloads tagged configs through the existing provider when a publish arrives; the resulting snapshot flows through the same single publisher used by naming and poll updates. The 5s provider poll remains as a safety net. A new explicit bridge shutdown channel fixes a lifecycle issue exposed by the long-lived broadcast subscription: shutdown no longer waits for channel closure that can never occur.

**Tests, mutants and gates.** Added two notifier tests (publish broadcasts the exact key; plain change/delete does not) and one startup test (publish pushes `vs-web_route_config` inside 1s, well below the 5s poll; a plain delete notification pushes nothing in 500ms). Targeted mutants: removing the broadcast send, emitting a broadcast from `notify_change`, and ignoring the publish event in the bridge were all **3/3 KILLED**; sources were byte-restored with mtime bumped. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py`, `git diff --check` and `cargo test --workspace --exclude batata-integration-tests` all passed: **4339 passed / 0 failed / 33 ignored** (+3 over `13995ce2`). Compat checker reports 586 feature rows / 1061 T-ID rows and 200/200 Nacos anchors. Added `F-NAC-ISTIO-009` and `T-NAC-ISTIO-009-01/02/03`; the tests summary column drift was also corrected to 422 T-ID rows / 21 ported / 380 not ported / 21 deferred.

**Boundary and next.** Wire shapes are unchanged from §37.36–37.37, so the existing real Envoy v1.38 RDS acceptance still covers the generated route payload; this slice only changes push timing. Deletion intentionally remains without an immediate Istio push. Still deferred: the upstream two-level module gate, DestinationRule conversion (upstream validates only), the mis-scoped "Pilot ingests Envoy CDS/EDS/LDS/RDS" acceptance target (see §37.40), config-derived RDS suffix from the flat domain-suffix key, and auth/TLS/readiness on 18848. This slice was committed as `0a4e17d9` and pushed to `gitee/main`; `origin/main` was temporarily blocked by a proxy 502 and was pushed successfully on retry; all three refs are aligned.

### 37.39 Gate Istio RDS pushes by config tags (2026-11-20, task `#630`)

Following the user's request for atomic, independently testable tasks, this slice is a single closed deliverable rather than another open-ended `#508` continuation.

**Upstream contract.** `ConfigOperationService.java:161-171` always emits `ConfigDataChangeEvent` on publish but emits `IstioConfigChangeEvent` only when `ConfigTagUtil.isIstio(configForm.getConfigTags())` is true. The event carries the published content and Istio type, and `IstioConfigProcessor.java:62-77` turns it into the immediate full RDS push. A publish that removes an Istio tag is therefore an ordinary config change; upstream does not push RDS for it.

**Implementation.** `ConfigPublishEvent` now carries the publish-time `config_tags`, and `ConfigChangeNotifier::notify_publish` takes them explicitly. The v2, v3 admin and gRPC publish paths pass their form tags; the v2 extraction is a named helper so wire-to-event propagation is directly testable. The Istio MCP bridge calls the same hyphen-insensitive `is_istio_config_tag` used by the config provider before reloading and republishing. Untagged publishes, tag removal and a closed publish channel no longer rewrite RDS; a lagged subscriber still reloads as a safety net, and the 5s provider poll remains unchanged.

**Tests, mutants and gates.** The notifier test asserts the exact `virtual-service` tag reaches subscribers. The startup test now proves three cases: an untagged publish does not push a route, a tagged publish pushes `vs-web_route_config` inside 1s, and an untagged tag removal leaves the existing route untouched. A v2 helper test asserts `configTags` from the wire form reaches the event. Targeted mutants — notifier drops tags, bridge ignores the tag filter, v2 helper returns an empty tag — were **3/3 KILLED** and sources were byte-restored with mtime bumped. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py`, `git diff --check` and `cargo test --workspace --exclude batata-integration-tests` all passed: **4340 passed / 0 failed / 33 ignored** (+1 over `e1e64d35`). Compat checker reports 586 feature rows / 1063 T-ID rows and 200/200 Nacos anchors. Added `T-NAC-ISTIO-009-04/05` and refined the `F-NAC-ISTIO-009` evidence without adding a feature row.

**Boundary and next.** No protobuf or route wire shape changed, so the existing real Envoy v1.38 RDS acceptance remains valid; no new Envoy run was needed. The upstream two-level module gate still awaits the separate decision task `#631`; the other previously "deferred" items are classified as explicit non-goals in §37.40. This section is the complete deliverable for task `#630`.

### 37.40 Explicit non-goals for Nacos Istio parity (2026-11-20, task `#632`)

A read-only source audit against upstream Nacos `db1946649` showed that several long-standing "deferred" bullets are not missing work at all: implementing them would move batata away from upstream. They are now explicit non-goals. This is a documentation-only task; no product code or compat count changed.

| Non-goal | Upstream evidence | Why batata must not implement it |
|---|---|---|
| DestinationRule → RDS conversion | `ConfigTagUtil.java:28-30,41-75` accepts both Istio tags; `ConfigOperationService.java:165-171` emits the event for either; `IstioConfigProcessor.java:107-109,126-129` validates/deserializes `DestinationRule`; but `RdsGenerator.java:86-90,136-166` only parses `VirtualService`, and `ApiGeneratorFactory.java:42-56` registers no DestinationRule generator. | Upstream validates DestinationRule and discards it for RDS. Batata already matches this in `mcp/virtual_service.rs`; adding a DestinationRule route generator would be a batata-only extension. |
| Immediate RDS push on tagged-config deletion | `ConfigOperationService.java:297-317` emits only generic `ConfigDataChangeEvent` on delete; the sole `IstioConfigChangeEvent` construction is `:165-171` on publish. `IstioConfigProcessor.java:59,84-86` subscribes only to that type and `:67-77` is the only config→RDS call; `NacosXdsService.java:270-290` handles it. | Upstream keeps the old route until a later tagged publish or reconnect. Batata's delete path deliberately uses plain `notify_change` and pushes nothing. |
| Config-derived RDS suffix from `nacos.istio.domain.suffix` | `RdsGenerator.java:55` hard-codes `DOMAIN_SUFFIX = ".nacos"` and applies it at `:148,:185,:242`. `IstioConfig.java:45-46,56-58` exposes the configurable suffix, but `RdsGenerator` does not consume it; naming/CDS/EDS/MCP generators do. | Batata's flat `batata.istio.domain.suffix` therefore affects MCP ServiceEntry hosts only. Config-derived RDS domains staying `<host>.nacos` is upstream fidelity, not a gap. |
| Auth / TLS / readiness gate on port 18848 | `IstioServer.java:67-71` builds a bare `ServerBuilder.forPort(...)`, registers two intercepted services and starts; no transport credentials or health service. `IstioConfig.java:31-46` has no auth/TLS/readiness setting, `ServerInterceptor.java:34-43` only logs, and `NacosXdsService.java:79` / `NacosMcpService.java:66` still contain `TODO add authN`. | Upstream 18848 is plaintext gRPC with no such gate. Adding one to batata would break wire compatibility unless explicitly requested as a batata-only extension. Deployment-level readiness outside this source tree is not claimed. |
| "Real Istio Pilot ingestion of CDS/EDS/LDS/RDS" | `NacosXdsService.java:57-58` implements Envoy ADS and serves `CLUSTER_TYPE`/`ENDPOINT_TYPE`/`LISTENER_TYPE`/`ROUTE_TYPE` from `ApiConstants.java:55-63` to an Envoy sink. `NacosMcpService.java:47` implements `ResourceSource` and serves only `istio/networking/v1alpha3/serviceentries` (`ApiConstants.java:40-42`, `NacosMcpService.java:115-118,169-185`); the bundled MCP README describes Pilot/Mixer as the config sink (`proto/mcp/Readme.md:57-60,75-77`). | This was a category error, not a pending test: Pilot consumes Istio config resources, while Envoy consumes CDS/EDS/LDS/RDS. Acceptance is already correctly split — real Pilot 1.15.5 for `ServiceEntry` (§37.33) and real Envoy v1.38 for CDS/EDS/LDS/RDS + RDS live update (§§37.34–37.38). |

**Decision recorded.** The upstream enable-gate question is closed in §37.41; batata keeps one canonical enable key. The separate decision task `#631` is complete.

**Verification.** `python3 scripts/compat_check.py` and `git diff --check` pass; inventory counts are unchanged at 586 feature rows / 1063 T-ID rows with Nacos 200/200 anchors. No product code, F-ID or T-ID changed, so no workspace test rerun was needed.

### 37.41 Upstream Istio enable-gate decision (2026-11-20, task `#631`)

**Scope correction.** Upstream has **no** `nacos.istio.enabled` key. A full-tree search at the audit baseline `b64bc9118` and at the current checkout `db1946649` finds no such property; the two real gates are `nacos.extension.naming.istio.enabled` (Java package-scan/module gate) and `nacos.istio.mcp.server.enabled` (the gRPC server gate). The three relevant upstream files are byte-identical between those two commits, so the anchors below apply to both.

**Source anchors.**

- `istio/src/main/java/com/alibaba/nacos/istio/config/IstioEnabledFilter.java:40` declares `ISTIO_ENABLED_KEY = "nacos.extension.naming.istio.enabled"`; `:48-61` excludes the whole `com.alibaba.nacos.istio` package when the key is absent/false; `:64-69` also excludes non-empty function modes other than `naming` / `microservice`.
- `istio/src/main/java/com/alibaba/nacos/istio/misc/IstioConfig.java:31-34` binds `nacos.istio.mcp.server.enabled` (default `false`) and `nacos.istio.mcp.server.port` (default `18848`); `:48-50` exposes the enable flag.
- `istio/src/main/java/com/alibaba/nacos/istio/server/IstioServer.java:57-71` returns before building a server when that flag is false, otherwise registers MCP and xDS services on the configured port.
- `specs/en/integration/integration-adapter-spec.md:121-124` states the same split: module loading, function mode and the dedicated gRPC server are separate conditions.
- Batata's only gate is `batata.istio.mcp.server.enabled`: `typed_config.rs:3833-3862` defines it with default `false` next to the port and ServiceEntry port, `config.rs:1439-1442` exposes it, and `app_builder.rs:1458-1465` returns `None` before any Istio MCP startup when it is false.

**Behavior matrix.**

| Upstream module gate | Upstream function mode | Upstream MCP gate | Upstream 18848 | Batata equivalent (`batata.istio.mcp.server.enabled`) | Batata 18848 |
|---|---|---|---|---|---|
| absent/false | any | any | not started; classes excluded | no upstream alias exists | unchanged |
| true | non-empty other than `naming` / `microservice` | any | not started; classes excluded | no function-mode concept | unchanged |
| true | `naming` / `microservice` (or empty per code) | absent/false | not started; `IstioServer.start` returns early | `false` (default) | not started |
| true | `naming` / `microservice` (or empty per code) | true | started with MCP + xDS services | `true` | started with MCP + xDS services |

**Decision.** Keep batata's single canonical key `batata.istio.mcp.server.enabled`; do **not** add a `nacos.*` alias, do **not** add `nacos.istio.enabled`, and do **not** add a second AND gate.

**Rationale.** The upstream module gate exists to stop Spring from scanning and instantiating a separate `istio` module; batata compiles the Istio MCP/xDS server into the Rust binary and has no package-scan boundary, module class loading, or function-mode switch. Adding a second key would require operators to satisfy a condition with no independent runtime effect, while an alias would imply that the module key alone can start 18848 — which is false upstream because the MCP gate defaults to `false`. The upstream MCP gate maps one-to-one to the existing batata key, so effective enablement is already compatible: an operator who follows upstream and sets only the module-level key would not get 18848 in either system.

**Revisit condition.** If a future batata change introduces optional Istio module packaging/plugin loading, add a truly independent module gate in a separate atomic task. This decision is documentation-only: no product code, F-ID, T-ID or compat count changed.

### 37.42 Apollo canonical item search status closeout (2026-11-20, task `#633`)

**Audit finding.** The canonical route is already implemented; no product-code change was needed. Upstream Apollo at `504e5cd7` defines `GET /items-search/key-and-value` in `ItemController.java:233-239` with optional `key` / `value` and Spring `Pageable` (`page` default 0, `size` default 20), returning `PageDTO<ItemInfoDTO>` (`{total, content, page, size}`). The upstream test is `ItemControllerTest.java:193-211`. Batata registers the same path with `AdminAuthMiddleware` at `crates/batata-plugin-apollo/src/route/admin.rs:3050-3054`; `search_key_and_value` at `:2237-2272` reuses `SearchService` and emits the PageDTO shape. The legacy `/search` path remains a separate bare-array alias.

**Verification.** The existing route test `crates/batata-plugin-apollo/tests/items_semantics_test.rs:140-182` passes. Three mutants were killed: wrong canonical path (404), wrong handler returning the bare array, and wrong default page size. Sources were byte-restored and mtime-bumped after each mutant.

**Docs closeout.** `F-APO-ITEM-011` is now 🟢 with upstream/batata anchors; `T-APO-ITEM-011-01` is `✅ pass`. Apollo feature tallies become 170 🟢 / 2 🟡 / 27 ⚪ of 199 (75% section 5, 85% total), and the global tally becomes 551 🟢 / 2 🟡 of 586. No F-ID/T-ID was added and no product code changed.

### 37.43 Apollo `missing-namespaces` GET/POST alignment (2026-11-20, task `#634`)

**Upstream contract.** Apollo `504e5cd7` exposes `GET/POST /openapi/v1/apps/{appId}/envs/{env}/clusters/{clusterName}/missing-namespaces` in `NamespaceController.java:227-246`. GET calls `requireReadApplicationPermissionForUserToken(appId)` (`:230`, helper `:353-358`), returns `[]` without app-read permission, and otherwise returns the service's sorted string list (`ServerNamespaceManagementOpenApiService.java:216-231`). POST has `@unifiedPermissionValidator.hasCreateNamespacePermission(#appId)` (`:238`), a user-token env/cluster guard (`:243`, helper `:375-382`), resolves the operator (`:245`), and returns an empty 200 (`:246`). The `APP_READ_OPERATIONS` set is in `UserTokenPermissionValidator.java:44-48,143-148`. The three `T-APO-PORT-026-*` labels are derived from upstream patterns; the literal upstream method names are `missingNamespacesShouldReturnPlainStringList` (`ItemControllerTest` counterpart at `NamespaceControllerParamBindLowLevelTest.java:520-532`) and `createMissingNamespacesShouldRejectUserTokenWithoutClusterScope` (`:534-548`).

**Implementation.** `crates/batata-plugin-apollo/src/route/openapi.rs:2723-2900` now applies the PAT metadata-operation check and sorted output on GET, and on POST applies `request_has_permission(CREATE_NAMESPACE, app_id)`, PAT `allows_namespace(app, env, cluster, "")`, upstream-style operator resolution (400 for a missing consumer operator), and `HttpResponse::Ok().finish()` instead of the previous `{"created":…,"count":…}` body. Consumer tokens still rely on RBAC roles; PAT scope is ANDed with RBAC by the existing helper.

**Verification.** New `crates/batata-plugin-apollo/tests/missing_namespaces_test.rs` has three passing route tests: PAT metadata scope, PAT env/cluster scope plus created namespaces and empty body, and consumer role/no-operator/allowed cases. Six mutants were killed: remove GET metadata guard, remove POST permission guard, remove PAT env/cluster guard, restore legacy JSON body, restore default `admin` operator, and remove sorted output. Sources were byte-restored and mtime-bumped after each mutant.

**Docs closeout.** `F-APO-PORT-026` is 🟢; the three T-IDs are `✅ pass` with derived-label notes. Apollo tallies become 171 🟢 / 1 🟡 / 27 ⚪ of 199 (portal apps/ns 100%, total 86%), global 552 🟢 / 1 🟡 of 586; active test-type total becomes 385.

### 37.44 Apollo OpenAPI access-key semantics (2026-11-20, task `#635`)

**Upstream contract.** Apollo `504e5cd7` implements create/list/delete/enable/disable in one `openapi/v1` controller. `AccessKeyController.java:51-106` guards all five operations with `@PreAuthorize isAppAdmin(#appId)` (`PermissionValidator.java:47-49` = superadmin or `AssignRole` on the app) and calls `requireAccessKeyPermissionForUserToken(appId, env)` (`:101-106`) for PATs; that helper requires `hasAssignRolePermission(appId, env, null, null)`, i.e. `APP_MANAGE_ROLE`, app RBAC, and namespace/environment scope (`UserTokenPermissionValidator.java:88-99`). `OpenApiOperatorResolver.java:42-64` ignores the supplied operator for USER/USER_TOKEN and requires an existing user id for CONSUMER. `ServerAccessKeyOpenApiService.java:65-70` defaults a missing activation `mode` to `AccessKeyMode.FILTER = 0` (`AccessKeyMode.java:19-25`) and persists the requested mode. The binding tests are `AccessKeyControllerParamBindLowLevelTest.java:102-145`: portal-user activation uses mode 0, consumer deactivation without `operator` is 400, consumer create reads the `operator` query, and a PAT without env scope gets 403 on list.

**Behavior matrix.**

| Operation | Guard | Operator | Notable wire behavior |
|---|---|---|---|
| POST list path | app admin + PAT env scope | resolved identity; CONSUMER needs `?operator=<existing user>` | `200` + `OpenAccessKeyDTO`; no body/query fallback to `admin` |
| GET list path | same | n/a | bare array |
| DELETE | same | resolved identity | empty `200` |
| PUT activation | same | resolved identity | `mode` accepted as number or query string, default `0`, persisted with `isEnabled=true` |
| PUT deactivation | same | resolved identity | empty `200`, `isEnabled=false` |

**Implementation.** `crates/batata-plugin-apollo/src/route/openapi.rs:859-900` adds shared `require_access_key_permission` (RBAC `AssignRole` plus PAT `allows_namespace(app, env, "", "")`) and `resolve_access_key_operator` (400 on missing/unknown consumer operator). The env-path create/list/delete handlers (`:981-1041`) and activation/deactivation handlers (`:2772-2839`) now use both; the legacy no-env aliases use the same guards without an env selector and keep working with the Java SDK's placeholder token. `crates/batata-plugin-apollo/src/service/access_key_service.rs:66-86` now persists `mode` on enable. The admin-path enable handler also accepts the same optional `mode` query so its status stays consistent.

**Verification.** New `crates/batata-plugin-apollo/tests/access_key_openapi_test.rs` has five passing route tests covering all four upstream binding cases plus a PAT without `app:manage-role`. Five targeted mutants were all **KILLED**: app-admin guard removed, PAT env-scope guard removed, operator resolution hardcoded to `admin`, `mode` parsing replaced with `0`, and `stored.mode = mode` dropped. Sources were byte-restored and mtime-bumped after every mutant. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `python3 scripts/compat_check.py` and `git diff --check` pass; `cargo test --workspace --exclude batata-integration-tests` = **4348 passed / 0 failed / 33 ignored** (+5 over `befde404`). Compat checker reports 586 feature rows / 1063 T-ID rows with Nacos 200/200 anchors.

**Docs closeout.** `F-APO-PMISC-005` and `F-APO-PMISC-006` are both 🟢 with upstream and batata anchors. The four `T-APO-PMISC-005/006-*` HTTP_API labels in section 29 are `✅ pass`; `T-APO-PMISC-005-03` remains a skipped INTERNAL service-layer test. Apollo tallies become 172 🟢 / 0 🟡 / 27 ⚪ of 199 (portal misc 100%, total 86%), and the global tally becomes 553 🟢 / 0 🟡 of 586. No F-ID/T-ID was added.

### 37.45 Apollo adminservice item read endpoints (2026-11-20, task `#636`)

Three adminservice `ItemController` read endpoints were fully implemented in
batata but still tracked as ⚪ with no decision record; one also had a wrong
route path. Source audit against upstream `ItemController.java` (adminservice,
GA baseline) confirmed the contracts:

| F-ID | Upstream method / path | Gap found | Resolution |
|---|---|---|---|
| F-APO-ITEM-006 | `findDeletedItems` `.../items/deleted` (`:207-231`) | none in code; docs-only drift | promoted 🟢; existing service derives deletions from commits at/after latest active release |
| F-APO-ITEM-008 | `getByEncodedKey` `.../encodedItems/{key}` (`:261-267`) | batata route had an extra `/items/` segment | route fixed to canonical path; base64url decode → 400 on invalid, 404 on missing |
| F-APO-ITEM-009 | `findItemsByNamespace` `.../items-with-page` (`:269-279`) | `web::Query<Value>` returns string values, so `as_u64()` ignored explicit `page`/`size` | added `query_usize` accepting string or numeric values; explicit params now slice correctly |

**Implementation.** `crates/batata-plugin-apollo/src/route/admin.rs:3063` now
registers `.../namespaces/{ns}/encodedItems/{key}` (no `/items/`). The new local
`query_usize` helper (`:2445`) is used by `list_items_with_page` (`:2457`) so
`?page=1&size=2` is honored; defaults stay page 0 / size 20 per Spring
`Pageable`. `get_deleted_items` (`:2491`) already delegated to
`ItemService::list_deleted_since_last_release` (`service/item_service.rs:299`),
whose since-release commit filter matches upstream.

**Verification.** `crates/batata-plugin-apollo/tests/items_semantics_test.rs`
gains `item008_encoded_key_read_uses_canonical_path` (canonical path, invalid
base64 → 400, missing → 404) and `item009_items_with_page_returns_page_dto_and_slices`
(page slicing, PageDTO shape, string/numeric query, defaults). Five targeted
mutants were all **KILLED**: wrong `encodedItems` path, base64 decode removed,
string query parse removed, page slicing removed, since-release commit filter
removed. Sources were byte-restored and mtime-bumped after every mutant.

**Docs closeout.** `F-APO-ITEM-006/008/009` are 🟢 with source anchors; three
derived-label HTTP_API T-IDs (`T-APO-ITEM-006-01/008-01/009-01`) are `✅ pass`.
Apollo tallies become 175 🟢 / 0 🟡 / 24 ⚪ of 199 (adminservice items 100%,
total 88%), test cases 391; global 556 🟢 / 0 🟡 of 586, 1066 T-IDs.

### 37.46 Consul Connect mesh docs drift closeout (2026-11-20, task `#637`)

A user question ("mesh 的功能已经全面对齐了？") prompted a source audit of the
gRPC/8502 Connect xDS extension. The audit found **no functional gap** — only
stale documentation.

**Evidence chain (all committed ancestors of HEAD):**
- SDS + Connect CA persistence/rotation + mTLS transport sockets with SPIFFE URI
  SAN: committed in `63beb6a6` (§37.19), 19 tests, 13/13 mutants killed, real
  Envoy v1.38 `/config_dump` showed exactly `connect-leaf` + `connect-root`,
  clusters/listeners carried `envoy.transport_sockets.tls`, no NACK.
- True incremental Delta xDS on the live ADS path: committed in `c1a4514b`
  (§37.20), 16/16 mutants killed, real Envoy `DELTA_GRPC` reached worker startup
  with `sha256:` per-resource versions, no NACK.
- L4/L7 intentions→RBAC: committed in `2b3cee29` (§37.15), real Envoy accepted
  DENY/ALLOW policies and SPIFFE principal regex.
- Runtime wiring verified in source: `plugin.rs:1091` `with_connect_ca(...)` and
  `:1117` `start_xds_grpc_server_on_listener(...)` bind the configured
  `grpc_port` (8502); `ConsulSyncBridge` rebuilds per-proxy snapshots on CA
  revision changes and attaches SDS secrets + downstream/upstream mTLS sockets.

**Doc drift fixed.** Five statements still claimed `SDS/Delta/mTLS not yet` or
`gRPC/8502 out of scope`: `consul/features.md` scope note + §10 footnote,
`consul/tests.md` header, `compat/README.md` scope-exclusions + Consul-surface
note. All now state the 8502 extension is implemented and real-Envoy accepted,
and explicitly separate "upstream Go gRPC cases not ported verbatim" from
"feature missing". No F-ID / T-ID status or tally changed (Connect mesh stays
16 🟢 / 16). No code, test, version, tag, or `batata-ui` change; docs-only.

### 37.47 Apollo STORE-001/002 phantom upstream encryption mechanism retired (2026-11-20, task `#638`)

After the last genuine Apollo 🟡 was closed, the remaining ⚪ items were audited to
select the next atomic slice. Nacos residuals are post-GA develop drift or explicit
⛔ non-goals; Consul is 100%; Apollo's 24 ⚪ are 22 upstream-`@Deprecated` legacy
portal surfaces plus two Section-14 "storage-layer" rows. Those two rows were the
only items labeled a "genuine gap" — and the audit proved the label was false.

**Source audit (upstream Apollo `master 504e5cd7`, full tree + full git history):**
- Zero hits for `EncryptionDecorator`, `StorageDecorator`, `apollo.encrypted`,
  `apollo-biz` config-value encryption, or any AES/Cipher applied to `Item.value`.
- `git log --all -S 'EncryptionDecorator'` and `-S 'apollo.encrypted'` both empty —
  the mechanism never existed in any commit.
- The only crypto symbols are Spring Security `PasswordEncoder` implementations
  (`ApolloPasswordEncoderFactory`, `OidcLocalUserServiceImpl`) — password hashing
  for portal users, unrelated to stored config values.
- Section 14 was introduced 2026-09-02 in `1db870bd` on the false premise that this
  decorator existed upstream; the "genuine gap" note is therefore unsupported.

This is the same class of error corrected in §37.41 (`nacos.istio.enabled` never
existed upstream) and §37.46 ("SDS/Delta/mTLS not yet" was stale). Batata's own
`batata.config.encryption` / `ConfigEncryptionService` (aes-gcm) is a Nacos-side
feature and has no bearing on Apollo parity either way.

**Decision.** `F-APO-STORE-001/002` reclassified ⚪ → ⛔ (upstream has no such
capability), with evidence-backed Notes and a rewritten Section 14 header. The rows
are retained, not deleted, to preserve the 586-F baseline; impl rate stays 88%
because ⛔ is not counted as ported. Apollo tally 175 🟢 / 0 🟡 / 22 ⚪ / 2 ⛔ of
199; global 556 🟢 / 0 🟡 / 24 ⚪ / 6 ⛔ of 586; T-IDs unchanged at 1066 (no STORE
T-IDs exist). Docs-only: no product code, tests, version, tag, or `batata-ui`
change. `python3 scripts/compat_check.py` and `git diff --check` pass.

### 37.48 `ConfigBasicInfo` aligned with upstream Nacos list response (2026-11-26)

Upstream `ConfigBasicInfo.java` (develop `5d7de40a0`) has 11 fields: the nine
already modeled by batata plus `desc` and `configTags` (added upstream in
`ce3b2aceb`, PR #13963). Its `id` is a `Long` annotated with
`@JsonFormat(shape = STRING)` to preserve large ids in JavaScript; upstream's
own `ConfigInfoTest` deserializes `{"id":"1", ...}`. All four batata copies
(`batata-client`, `batata-maintainer-client`, `batata-server-common`,
`batata-config`) had nine fields and a numeric `id`, so list responses omitted
metadata and could not consume a genuine upstream string id.

**Implementation.** All four DTOs now carry `desc`/`configTags` with serde
defaults and share `batata_api::serde_ext::string_i64`: ids are emitted as
decimal strings and accepted from either a string or a number. Upstream
`ConfigDetailInfo`/`ConfigHistoryBasicInfo` inherit `desc`/`configTags` rather
than redeclaring them, so batata's flattened detail types now keep those fields
only on `ConfigBasicInfo`; this prevents duplicate JSON keys and matches
upstream inheritance. Storage-backed conversions populate both fields from
`ConfigStorageData`, history conversions read them from `ext_info`, and SQL
entity conversion maps `c_desc` (tag names are relation-table-only and stay
empty on that path).

**Verification.** New tests assert the exact string `id`, both inherited
fields, single-occurrence flattening, `ext_info` fallback, and numeric-id
backward compatibility. `cargo fmt --check`, `cargo check --workspace
--all-targets`, targeted crate tests and `compat_check.py` pass. F-ID/T-ID
counts unchanged; only the notes of `F-NAC-CFG-011` and `F-NAC-ADM-CS-001`
were updated to record the field set. No version, tag, or `batata-ui` change.

### 37.49 Java numeric/string coercion aligned for remaining config IDs (2026-11-26)

Upstream confirmation: Nacos `ConfigBasicInfo.java:43-44`,
`ConfigInfoBase.java:37-38`, `ConfigHistoryInfo.java:34-35` and
`Capacity.java:34-35` annotate their ids with
`@JsonFormat(shape = JsonFormat.Shape.STRING)`; the v3 API classes
`ConfigDetailInfo`, `ConfigHistoryBasicInfo`, `ConfigHistoryDetailInfo` and
`ConfigGrayInfo` inherit that string id. Conversely `ConfigCloneInfo.java:33`
and `SameNamespaceCloneConfigBean.java:27` are plain Java `Long`s whose values
come from those string ids, so Jackson coerces a numeric string into the
wrapper on input. Rust/serde performs no such coercion without an adapter.

**Implementation.** Added `batata_api::serde_ext::flex_i64` (JSON number on
output, string or number on input) and applied `string_i64` to the remaining
inherited/annotated ids in `batata-client` (`ConfigAllInfo`, `ConfigGrayInfo`,
`ConfigHistoryBasicInfo`, `ConfigHistoryDetailInfo`) and `batata-config`
(`ConfigInfoBase`, `ConfigGrayInfo`, `ConfigHistoryBasicInfo`,
`ConfigHistoryDetailInfo`). Clone descriptors in `batata-api`,
`batata-maintainer-client` and `batata-server-common` now accept both wire
shapes while preserving upstream numeric output. Also corrected the
`pagesAvailable` call sites that passed the already-computed page count as a
page size.

**Verification.** New tests cover exact string output, large-id precision,
numeric backward compatibility, flex clone ids, and the list/history DTO
shapes. `cargo fmt`, `cargo check`, targeted unit tests, clippy
(`-D warnings`) and `compat_check.py` are required gates; no F-ID/T-ID,
version, tag, or `batata-ui` change.

### 37.50 `pagesAvailable` semantics confirmed and test gaps closed (2026-11-27)

Upstream `Page.java:36-51` defines exactly four wire fields: `totalCount`,
`pageNumber`, `pagesAvailable`, `pageItems`. `PageUtil.subPage`
(`core/.../PageUtil.java:40-51`) computes
`pagesAvailable = (totalCount + pageSize - 1) / pageSize`; the upstream config
list OpenAPI IT asserts `pagesAvailable == 2` for 3 items at `pageSize=2`
(`ConfigListAdminApiOpenApiITCase.java:55-61`). Batata mirrors this with two
identical DTOs — `batata_common::model::Page` (persistence) and
`batata_api::model::Page` (wire) — both serializing `pagesAvailable` via
camelCase and both computing it inside `Page::new(total, page, page_size, items)`.

The 2026-11-26 fix was therefore correct: four call sites had passed the
persistence page's already-computed `pagesAvailable` as `page_size`, so
`100/20` became `ceil(100/5) = 20`. The call sites now go through
`history_list_page` and `console_page_from_storage`, which always pass the
requested `page_size`.

**Test gaps closed.** Added five real-assertion tests: admin history page
calculation, console page calculation, console gray-detail inherited metadata,
`batata-api::ConfigCloneInfo` numeric/string id, and entity-to-wrapper
description mapping; the client `ConfigBasicInfo` test now asserts non-empty
`desc`/`configTags` too. Reverting each production behavior makes its test
fail (`20` vs `5`, `String("42")` vs `Number(42)`), so the mutants are killed.
Unit counts: `batata-api` 57→58, `batata-config` 127→129, `batata-console`
60→62; `batata-client` stayed 420 with the existing test extended.

## 39. Nacos 3.3.1 release sync (2026-12-04, uncommitted)

**Scope.** Upstream release range `b64bc9118..a82b95acd` (3.3.0 GA → 3.3.1,
revision bump 2026-11-27), plus the post-bump develop-only range
`a82b95acd..d58e2bf4c` that was explicitly classified as **not** part of the
release. No `.proto` file changed in the release range, so the gRPC wire schema
and SDK-facing generated types stay unchanged.

**Decision on compatibility.** The user allowed dropping A2A legacy support if
upstream had dropped it. Source verification of `A2aSecurityUtils.java` showed
the opposite: `readCard()` retries the old flat `securityRequirements` map and
`normalize()` keeps deprecated `security` synchronized with the canonical
shape. Batata therefore mirrors upstream exactly rather than adding a
batata-specific compatibility layer: canonical output is
`{"schemes":{"oauth":{"list":[...]}}}`, legacy flat input is still readable,
and both are normalized at the serde boundary.

**Changes implemented.**

- A2A: `StringList` / `SecurityRequirement` models, normalized `AgentCard`
  security fields, expanded `AgentSkill`, and matching client / maintainer DTOs.
- Lock: regression test pins the 3.3.1 `WRITE` + `SignType.LOCK` authorization
  on `LockRequestHandler` (`*:*:lock/<key>`); batata already had the behavior.
- Config: per-subscriber tenant on change push (refactored into a helper),
  optional `changeMessage` (512 code points, blank ⇒ absent) through HTTP v2/v3,
  gRPC `additionMap`, history DTOs and all persistence backends under
  `extInfo.change_message`; namespace auth parsing uses only `namespaceId`.
  `config_publish_with_change_message()` adds the maintainer SDK overload
  without breaking the 12-argument form (`F-NAC-MAINT-009` → 🟢).
- MCP Registry: `/v0` remotes are derived from canonical `frontProtocol`
  (`mcp-streamable` → `streamable-http`, `mcp-sse` → `sse`), blank front
  protocol falls back to the raw server protocol, endpoint URLs default to
  `http`, lifecycle status moves to `_meta.official.status` (default `active`),
  and top-level `status` is no longer emitted. Batata's existing flat `_meta`
  envelope is retained as a pre-existing local shape.
- Istio: first registration / initial config snapshot behavior was verified
  against the existing polling bridge; no source change was needed because
  `NacosXdsSource` emits `Updated` on first observation and
  `build_istio_mcp_snapshot` injects `IstioConfigSourceEntry` on the initial
  publish. Concurrent ServiceEntry generation is already safe via `DashMap`.
- Copilot console: masked API key uses the upstream `******` marker with
  three-state semantics (absent/masked keeps, new replaces, empty clears and
  suppresses environment fallback), and the response exposes
  `selectedConnection`, `effectiveSelectedConnection`,
  `selectedConnectionSource`, `activeConnection` and sanitized `connections[]`.
  Batata models only the upstream `legacy` connection; deployment-defined
  connections remain out of scope.
- Client SDK: `NamingEvent.from_push` marks server-push events and selectors
  preserve the flag.

**Version pin.** `conf/application.yml`, `deploy/k8s/configmap.yaml`, both Java
poms and the compatibility headings now declare `3.3.1`.
`docs/compat/nacos/conf/UPSTREAM_PIN.txt` remains at the release revision
`a82b95acd29f0a69c6701b4c7d9e68d423c58458`; local HEAD is post-release, so
`--check-refs` is the authoritative deterministic check.

**Verification.** Targeted `cargo check`/`cargo test` passed for affected crates
(A2A, lock, config, MCP Registry routes, Istio bridge, Copilot, naming events,
maintainer publish). The final static gates now pass: `compat_check.py` reports
586 feature rows / 1066 T-ID rows, 201/201 Nacos anchors and a consistent
`3.3.1` target; `nacos_conf_drift.py --self-test` is 22/22 and `--check-refs`
matches all nine pinned reference files; `cargo fmt --all -- --check`,
`cargo clippy --workspace --all-targets -- -D warnings`, and `git diff --check`
are clean. `cargo test --workspace --exclude batata-integration-tests` completed
in 2m55s with every test binary reporting `ok` and zero failures. The full
regression gate and the 3.3.1-pinned Java matrix have **not** been run;
`--check-upstream` remains expected to flag post-release develop movement.

## 40. Cross-group service list ordering: intentional divergence (2026-12-11)

**Upstream evidence (pin `a82b95acd29f0a69c6701b4c7d9e68d423c58458`, Nacos
3.3.1; local upstream HEAD `d58e2bf4` has no change in these files).**
`naming/.../ServiceListRequestHandler.java:59-70` takes
`ServiceManager.getSingletons(namespace)`, filters with
`Objects.equals(groupName, each.getGroup())`, stores `group@@name` in a
`HashSet`, sets `count` to that set's size, and pages it through
`ServiceUtil.pageServiceName`. `naming/.../ServiceUtil.java:102-124` only slices
`(pageNo - 1) * pageSize` (negative start clamped to 0) and strips the `group@@`
prefix from the selected page; it performs **no lexical sort**, so production
order is `HashSet` iteration order. By contrast the upstream console/admin path
`CatalogServiceV2Impl.java:255-271` treats blank group *and* blank service as
"no filter", i.e. all services in the namespace. Java/Go SDKs normally send an
explicit `DEFAULT_GROUP` (`NacosNamingService.java:686`, `nacos-sdk-go`
`vo/service_param.go`), so blank group is not normal SDK traffic.

**Batata behavior kept deliberately.** `crates/batata-naming/src/service/instance.rs`
`list_services` treats a blank group as every group in the namespace, de-duplicates
by bare service name, orders lexically, and counts distinct bare names. This
matches the upstream console/admin "no filter" surface that
`batata-console/src/datasource/local.rs:608-609` consumes. An omitted gRPC
`group_name` (Rust default empty string) is the one surface where upstream would
match only a literally empty group while batata returns all groups; because SDKs
send `DEFAULT_GROUP`, this does not reach normal SDK traffic. Batata's lexical
order is retained for stable pages and incremental pagination; upstream does not
define lexical order as a wire contract (`ServiceUtilTest.java:90-101` only pins
the order of an input `List`).

**Decision.** Registered as an intentional divergence. Do not change the wire
fields (`count`, `service_names` / `doms`), the blank-group filter, the bare-name
de-duplication or the lexical ordering to chase `HashSet` iteration order. Any
future change to this surface must update this section and rerun the Java and Go
SDK service-list suites plus the full regression gate.

## 41. Consul Connect bootstrap switches to DELTA_GRPC (2026-12-11)

**Upstream evidence (pin `7574cf237e`, Consul 2.1.0-dev; local upstream HEAD
`8132252` has no drift in `command/connect/envoy/bootstrap_tpl.go`,
`agent/xds/server.go` or `agent/xds/delta.go`).** `bootstrap_tpl.go:319` emits
`"api_type": "DELTA_GRPC"`; `agent/xds/server.go:301-303` still returns
`errors.New("not implemented")` from `StreamAggregatedResources`. Native Delta is
the only ADS mode upstream implements.

**Batata state.** §37.20 already put true incremental Delta on the live
`BatataAdsService` path: per-resource `sha256:` versions, ACK/NACK rollback,
removals, pushes, and real Envoy v1.38 acceptance with a host-harness bootstrap.
However `connect.rs::build_envoy_bootstrap` still emitted `"GRPC"`, so proxies
generated by batata selected SotW instead of that pipeline. This round changes
that one field to `"DELTA_GRPC"`; the ADS service, protos and wire fields are
unchanged.

**Decision.** Align the generated bootstrap with upstream so the existing
incremental pipeline is actually used by generated sidecars. No runtime fallback
and no proto change. This closes the stale P1 wording in §37.4 and the
host-harness caveat in §37.20/§37.46 that real Envoy used a manually supplied
`DELTA_GRPC` bootstrap.

**Validation.** `test_bootstrap_uses_delta_grpc_ads` pins the emitted value
directly; `test_http_connect_proxy_config_success` pins the serialized
`/v1/connect/proxy/...` body. A mutant reverting `api_type` to `"GRPC"` kills
both assertions. Local gates: fmt, strict clippy, `cargo test -p
batata-plugin-consul`, `compat_check.py`, `git diff --check`. No `--full`, real
Envoy rerun, perf A/B, commit or push in this round.

**Gate numbers.** `cargo test -p batata-plugin-consul` = 838 unit + 1 runtime +
20 integration passed, 0 failed; `compat_check.py` = 586 feature rows / 1066
T-ID rows, Nacos 201/201 anchored, unchanged tallies. The `GRPC` mutant returns
rc=101 on both pinned tests; source restored and re-verified.

## 42. Apollo audit pagination ties aligned with upstream (2026-12-22)

**Upstream evidence (pin `d2f9ed44`, Apollo 3.1.0, 2026-12-05).**
`apollo-audit/.../ApolloAuditLogService.java:91` changed `pageSortByTime` from
`Sort.by(new Order(DESC, "dataChangeCreatedTime"))` to
`Sort.by(DESC, "dataChangeCreatedTime", "id")`. The upstream test
`ordersLogsWithTheSameTimestampByDescendingIdAcrossPages` seeds the newest row
with the lowest id plus 11 rows sharing one timestamp, then checks that both
pages stay in descending-id order. The id tie-break keeps paging stable when
timestamps collide.

**Batata change.** Both persistence backends now mirror that sort: SQL adds
`.order_by_desc(apollo_audit_log::Column::Id)` after the time key; embedded
sorts by `(data_change_created_time DESC, id DESC)`. No DTO, wire field, or
schema change — this only pins the order of rows that already matched.

**Validation.** `tests/audit_log_pagination_test.rs` seeds equal timestamps via
`JsonStore` (embedded, always runs) and direct SeaORM insert (SQL, self-skips
without `TEST_DATABASE_URL`), asserting the same cross-page id order as
upstream. Both mutants that remove only the id tie-break are killed: embedded
returns `[1, 10, 11, ...]`, SQL returns `[1, 2, ...]`. SQL suite also passed
against a live MySQL instance. No `--full`, perf A/B, commit, or push in this
round.

## 43. Apollo embedded-cluster Raft coverage and shared generation wait (2026-12-22)

**Scope decision.** Only `cluster + RocksDB` had a replication gap: `plugin.rs`
routes `StorageMode::ExternalDb` to `SqlApolloPersistence` (shared DB, no Raft).
Upstream Apollo stores `NamespaceLock`, `Instance` and `ReleaseMessage` in
shared DB tables (`NamespaceLockRepository`, `InstanceRepository`,
`ReleaseMessageRepository`), so those rows must be identical on every batata
replica. Portal/auth column families and the per-node service-registry
heartbeat are deliberately left on the local path and registered here as a
known scope limit, not silently omitted.

**Changes.** `ApolloRaftRequest` gained six append-only variants (namespace
lock set/release, instance upsert/expiry, release-message delete/delete-old);
`ApolloRaftWriter::write_data` returns apply-time row counts through
`RaftResponse::data`; `NamespaceLockEmbedded`, `InstanceEmbedded` and
`ReleaseMessageEmbedded` gained deterministic `*_raw` counterparts used by
both the local path and the Raft apply. Lock ownership conflicts are checked
during apply so all replicas reach the same decision. `id` for new rows is the
Raft log index, preserving the existing numeric contract. Wire fields and
schema are unchanged.

**Shared wait primitive.** Nacos config long-poll and Apollo notifications
were reduced to one shared, generation-safe wait helper in
`batata-plugin/src/wait_generation.rs`. Consul's durable per-table index
(`index_provider.rs`) and Nacos naming's connection push index
(`subscription.rs`) are explicitly out of scope: their key semantics are not
version waits. Upstream evidence remains in the module comments — Apollo
uses `NotificationControllerV2` deferred results over persisted release ids,
Nacos uses MD5 comparison with a generation guard.

**Validation.** Four new `raft/mod.rs` tests cover deterministic ids, lock
conflict rejection, apply-time cleanup counts and snapshot/install for the new
CFs; three mutants (dropping either apply arm or dropping the reply counts) are
killed. Five helper tests cover missed-wakeup, post-start notify, timeout and
multi-key wake; the pre-registration ordering is pinned by a source guard
because the race window is not schedulable deterministically. Config and
Apollo characterization tests were written before the refactor and still pass
after it. No wire, DTO or schema change.

## 44. Nacos persistent active health checks and v3 admin heartbeat parity (2026-12-23)

**Upstream evidence.** `docker.io/nacos/nacos-server:v3.3.1` was probed against
batata with identical v3 admin inputs before any code change:

| Scenario (unreachable target) | Upstream 3.3.1 | batata before |
|---|---|---|
| `ephemeral=false` + TCP `healthChecker.type=TCP` | ~9s → `healthy=false` | 42s+ still `healthy=true` |
| `ephemeral=false` + HTTP `path=/health` | ~9s → `healthy=false` | same inactive path |
| `ephemeral=true` + TCP + heartbeats | 40s always `healthy=true` (no active probe) | — |
| v3 admin register `ephemeral=true`, no heartbeats | ~9s unhealthy / delete window | 27s+ still `healthy=true` |

Source anchors in the local `nacos/develop` checkout (`8253648b0`):
`IpPortBasedClient.init()` (ephemeral → `ClientBeatCheckTaskV2`, persistent →
`HealthCheckTaskV2`), `HealthCheckTaskV2.doHealthCheck()` (reads
`ClusterMetadata` every tick; `DistroMapper.responsible(client.getResponsibleId())`,
`ip:port`), `HealthCheckCommonV2.checkOk/checkFail/checkFailNow`
(`checkTimes=3`, consecutive counters, state-transition-only writes),
`PersistentHealthStatusSynchronizer` → `PersistentClientOperationServiceImpl.updateInstance`
(CP/Raft), `TcpHealthCheckProcessor` (`ConnectException` → `checkFailNow`,
timeout → `checkFail`), `HttpHealthCheckProcessor` (200 → `checkOk`, 503/302 →
`checkFail`, other status / transport error → `checkFailNow`,
`Http.path=""` → `/`), `InstanceControllerV3.register` (client-beat task),
`ClusterControllerV3.update` / `UpdateClusterForm.validate` / `UtilsAndCommons.parseMetadata`
(healthChecker JSON string + metadata JSON string wire encoding).

**Changes (behavior alignment; response DTOs unchanged, cluster write form broadened to upstream wire shape).**

1. `HealthCheckManager` now owns an `ActiveCheckScheduler` started by
   `start_health_checkers` (`active-health-check-scheduler` background task).
   Every 2s it reconciles `NamingService` persistent instances
   (`ephemeral=false`, `enabled=true`, cluster `health_check_type != NONE`)
   into reactor `HealthCheckTask`s and cancels stale ones. Ephemeral instances
   are excluded; they remain governed by heartbeat TTL only.
2. `HealthCheckTask` refreshes `ClusterConfig` before each probe (so checker
   type/path/port edits apply to existing tasks), uses `ip:port` as the Distro
   responsibility key, initializes `healthy` from the instance, tracks both
   failure and recovery consecutive counters (`checkTimes=3`), and publishes
   health transitions for persistent instances via
   `RaftRequest::PersistentInstanceUpdate` — the counterpart of upstream
   `PersistentHealthStatusSynchronizer`, replicated to every node by
   `NamingApplyHookImpl`. `HealthCheckStatusUpdate` / `HealthCheckTtlUpdate`
   remain single-owner (Consul) and are not written by Nacos.
3. `HealthCheckResult` gained `immediate_fail` for upstream `checkFailNow`
   semantics: TCP `ConnectionRefused`, HTTP transport errors and unexpected
   status codes flip unhealthy on the first probe; TCP timeout and HTTP 503/302
   require `checkTimes` consecutive failures.
4. `HttpHealthCheckProcessor` now defaults to `/` and requires HTTP 200;
   `/v3/admin/ns/cluster` (POST and PUT) now parses upstream
   `UpdateClusterForm`'s exact wire shape — `healthChecker` as a JSON-serialized
   `AbstractHealthChecker` string (`{"type":"HTTP","path":"/health"}`),
   `checkPort`, `useInstancePort4Check`, and `metadata` as a JSON object string
   (with `k=v,...` fallback) — while continuing to accept batata's dotted form
   encoding (`healthChecker.type=HTTP`, `metadata.<k>=<v>`). `healthChecker.path`
   is persisted into cluster metadata (`health_check_path`); malformed
   `healthChecker` JSON returns 400 `PARAMETER_VALIDATE_ERROR` as upstream does.
5. `/v3/admin/ns/instance` now calls `record_heartbeat` on ephemeral register
   and `remove_heartbeat` on deregister, matching the v2 OpenAPI path.
6. `HealthCheckTask` now uses upstream `HealthCheckCommonV2.reEvaluateCheckRt`
   (`normalized = clamp(factor * normalized + (1 - factor) * sample, min, max)`)
   instead of ad-hoc success/failure multipliers. Samples follow the upstream
   processors: measured probe RT on success, `params.max` on `checkFailNow`,
   `normalized * 2` on soft `checkFail`. Editing a cluster's checker type now
   preserves `checkRtNormalized` (clamped to the new bounds) instead of
   re-sampling the initial random delay, and `TcpHealthParams.min` is corrected
   from 2000ms to upstream's 1000ms (both `Default` and serde default; upstream
   `SwitchDomain.TcpHealthParams.min = 1000`). The initial check delay also
   follows upstream `HealthCheckTaskV2.initCheckRt()`'s nested random draw
   `2000 + nextInt(0, nextInt(0, tcpHealthParams.max))` (mean ~3250ms vs 4500ms
   for a single uniform draw), which governs fresh-task warm-up to the HTTP
   500ms min interval.
7. Active check task IDs now include namespace/group/service
   (`ns:group:service:ip:port:cluster`) while `responsible_id` remains
   `ip:port`, matching upstream `HealthCheckTaskV2` checking every published
   service of an `ip:port` client with that service's `ClusterMetadata`.
   Previously multiple services sharing one `ip:port` collided onto a single
   task, so only the first service was probed.

**Validation.** New `active_health_check.rs` (3 tests), `admin_instance_heartbeat_ttl.rs`
(2 tests, both mutants killed), `active_scheduler.rs` (3 tests),
`cluster.rs` (4 form tests), `task.rs` (checkTimes + checkFailNow + EMA +
checker-type-change preservation), plus 4 fresh mutants all killed.
Live host-vs-container parity on Nacos 3.3.1 confirmed with identical upstream
wire shape (`healthChecker` JSON string, `checkPort`, `useInstancePort4Check`,
`metadata` JSON string): persistent TCP timeout ~9–10s on both, TCP
connection-refused first-probe unhealthy on both, HTTP `/sick`(503)→`/health`(200)
fail/recover on both (listeners bound inside the Nacos container for
container-loopback reachability), multiple services sharing one `ip:port` all
probed independently, TCP recovery ~10s on both, ephemeral + active checker
stays healthy on both, and v3 admin heartbeat expiry now active. The earlier
HTTP transition wall-time gap (~7–13s on a fresh batata task vs ~2s on an
already-warmed upstream task) was traced to two fresh-task initial-interval
drifts (`TcpHealthParams::default().min` and the initial random draw) and
corrected above. A fresh-task 3-trial HTTP `/sick`→`/health` comparison after
the fix measured Nacos 3.3.1 down=11.3–16.4s / up=13.8–14.5s vs batata
down=6.4–11.8s / up=7.7–12.9s: overlapping distributions governed by upstream's
nested-random initial delay (mean ~3250ms) and EMA convergence to the HTTP
500ms min interval, with remaining variance from random initial delay and
runtime scheduling rather than a semantic drift. Existing `RaftNode` naming
hook remains single-owner by design.

### 44.1 50K cluster-scale findings: Raft health propagation and heartbeat polarity (2026-12-24)

Running the 50K harness (`tools/scale50k/`, 3-node cluster + 10 Go SDK workers,
default auth) exposed two cluster-only divergences from upstream Nacos 3.3.1:

1. **Production reactor dropped the Raft handle.** `HealthCheckManager` receives
   `Option<Arc<RaftNode>>` and `ActiveCheckScheduler` passes it into
   `HealthCheckTask::new`, but `HealthCheckReactor::schedule_instance_checks()`
   constructed tasks with `None`; Raft health propagation therefore never ran
   even though `task.rs` implemented `RaftRequest::PersistentInstanceUpdate`.
   `HealthCheckReactor` now holds a `set_raft_node()` handle wired by
   `HealthCheckManager::new`, so persistent probe transitions replicate on every
   node (`NamingApplyHookImpl::on_update`), matching upstream
   `PersistentHealthStatusSynchronizer`.
2. **Heartbeat TTL checker expired persistent instances.** Upstream
   `IpPortBasedClient.init()` schedules `ClientBeatCheckTaskV2` only for
   `ephemeral=true` clients; persistent clients use `HealthCheckTaskV2`.
   Batata's `UnhealthyInstanceChecker` iterated all `heartbeat_map` entries
   without checking `entry.ephemeral` (whereas `ExpiredInstanceChecker` already
   did), and `POST /nacos/v2/ns/instance` unconditionally called
   `record_heartbeat`. Persistent instances registered via v2 OpenAPI were
   therefore marked unhealthy after 15s without client beats on the responsible
   node, with no Raft replication. Fixed by guarding both the v2 register
   heartbeat call and `collect_timed_out_heartbeats()` with `ephemeral`,
   plus a regression unit test (`test_heartbeat_timeout_ignores_persistent_entries`).

Also confirmed upstream service-level polarity: `EphemeralClientOperationServiceImpl`
rejects batch ephemeral registration on a persistent service, so the 50K manifest
uses disjoint service sets (150 persistent services × 100 = 15K active-probed,
350 ephemeral services × 100 = 35K heartbeat-governed) rather than mixing
ephemeral and persistent instances within one service.

### 44.2 50K cluster-scale findings: client-scoped batch registration (2026-12-24)

The first full 50K Phase-1 run registered 15K persistent + 35K ephemeral with
zero errors, but each node saw only ~15.5K instances. Two independent causes
were isolated:

1. **Batch registration cleared the whole service.** `NamingService::batch_register_instances`
   called `entry.clear()` before inserting the new batch, so every
   `BatchInstanceRequest` wiped all other connections' instances *and* every
   Distro replica already held for that service. Upstream
   `EphemeralClientOperationServiceImpl#batchRegisterInstance` builds a
   `BatchInstancePublishInfo` and calls `client.addServiceInstance(singleton, ...)`,
   which in `AbstractClient` does `publishers.put(service, instancePublishInfo)`:
   only **that client's** previous publication for the service is replaced.
   Fixed by adding `batch_register_instances_for_connection()` +
   `take_connection_service_instance_keys()` (client-scoped replacement using
   the existing `connection_instances` tracking) and routing the gRPC
   `BatchInstanceRequest` handler through it. Regression test:
   `batch_register_for_connection_preserves_other_clients_and_replicas`.
   The legacy service-wide `batch_register_instances` remains for non-connection
   callers/tests only.
2. **Harness clients disconnected before verification.** Upstream Nacos (and
   batata's `NamingDisconnectListener`) remove gRPC-registered ephemeral
   instances when the owning connection closes. The one-shot CLI closed its
   client at process exit, so ephemeral instances were gone before `verify`.
   The harness now runs one long-lived `nacos-scale-cli agent` per worker that
   holds the SDK connection and heartbeats while the external controller drives
   `/register` and `/deregister` over a local control port.

### 44.3 50K A/B parity against Nacos 3.3.1 (2026-12-24)

Ran the identical manifest/controller (`tools/scale50k/`) against
`docker.io/nacos/nacos-server:v3.3.1` (3-node cluster, MySQL 8.4, default auth,
no proxy) and batata `17b0b003-fix3`. Both reached 50,000/50,000 healthy on all
3 nodes, propagated 750 persistent fault transitions and recovered them, and
tore down with zero residue (see `docs/perf/50k-static-scale-plan.md` §12).

Upstream wire constraints observed while aligning the shared harness (no batata
code change was needed):

- `/nacos/v2/ns/instance` is served by batata but **404 on upstream 3.3.1**;
  persistent registration therefore uses `POST/DELETE /nacos/v3/admin/ns/instance`
  with `ephemeral=false`, which both targets serve identically.
- `PUT /nacos/v3/admin/ns/cluster` requires `checkPort` on upstream 3.3.1
  (`UpdateClusterForm.validate()`), and the owning service must already exist
  (`ClusterOperatorV2Impl.updateClusterMetadata` throws "service not found"),
  so the shared controller ramps instances before configuring cluster checkers.
- Upstream `JAVA_OPT_EXT` is appended after `-jar`, so custom node main/console
  ports must be passed as Spring args (`--nacos.server.main.port=8858`), not
  `-D` system properties; upstream derives gRPC/raft ports by ±1000 offsets.

### 44.4 N3 dynamic-churn finding: batch-deregister semantics (2026-12-24)

Ran a deterministic 1%→5%→10% churn stream (`controller.py churn`, Java SDK 3.3.1,
50K manifest, 3-node cluster) against both targets. The first stream mixed
single-instance `deregisterInstance` with `batchRegisterInstance` on ephemeral
services. On batata it converged with 0 missing / 0 extra on all 3 nodes; on
upstream Nacos 3.3.1 it left **1,323 ephemeral instances missing** on all 3
nodes (48,677/50,000, `converged_seconds=91.9`, `extra=0`, `persistent missing=0`).

Root cause, confirmed from Java SDK 3.3.1 bytecode
(`NamingGrpcClientProxy#deregisterServiceForEphemeral` in `nacos-client-3.3.1.jar`):
once the redo data for a service is `BatchInstanceRedoData`, a single-instance
`deregisterInstance` is rewritten into `batchDeregisterService([instance])`, whose
server-side handler clears **the entire client-scoped batch** for that service
(10 instances per `(worker, service)` in this manifest); the subsequent single
`registerInstance` restores only 1. Batata's `BatchInstanceRequestHandler`
(`crates/batata-naming/src/handler/naming_handler.rs:536`) routes both
`DE_REGISTER_INSTANCE` and `BATCH_DE_REGISTER_INSTANCE` through
`batch_deregister_instances` (`service/instance.rs`), which deletes only the
listed instances, so the other 9 survive.

**Status: documented behavioral difference, no batata code change.** The shared
N3 harness (`generate_churn_events`) was aligned to the upstream-safe pattern:
persistent instances use single `dereg`/`reg` (shared `/v3/admin/ns/instance`),
while all ephemeral lifecycle changes go through `batch-replace`
(`batchRegisterInstance` with that worker's target subset). With the aligned
stream both upstream 3.3.1 and batata converge to 50,000/50,000 with
`missing=0 / extra=0` at every tier and after every worker reconnect. Whether to
later align batata's `BATCH_DE_REGISTER_INSTANCE` to upstream's client-scoped
batch-clear semantics is a separate compatibility decision; changing it would
break callers that rely on selective batch deregistration.

### 44.5 Config S1 finding: form extractor 32 KiB cap (2026-12-25)

The shared Config harness (Java SDK 3.3.1 + Go SDK v2.3.6, `/v3/admin/cs/config`
form publishes, 1,000 configs with 1 KB / 10 KB / 64 KB payloads) uncovered a
real compatibility defect in batata: `create_config`
(`crates/batata-config/src/api/v3/admin/config.rs:201`) uses `web::Form<ConfigForm>`,
and actix-web's default `web::FormConfig` cap is **32 KiB**, so the 50 configs
with 64 KiB content failed with `HTTP 413 URL-encoded payload is larger (74689
bytes) than allowed (limit: 32768 bytes)`. Upstream Nacos 3.3.1 accepted all
1,000 configs. Note that `web::PayloadConfig` was already set from
`configuration.max_payload_size()` (default 10 MiB) on all three HTTP servers
in `crates/batata-server/src/startup/http.rs`; only the separate `FormConfig`
was left at its 32 KiB default.

**Status: fixed in batata.** All three HTTP app builders in
`crates/batata-server/src/startup/http.rs` now register
`web::FormConfig::default().limit(max_payload_size)` via `form_config()`, matching
`PayloadConfig`. Regression test
`startup::http::tests::form_config_allows_upstream_64kib_config_publish` posts a
64 KiB URL-encoded config form and asserts 200; reverting `form_config()` to
`web::FormConfig::default()` reproduces 413 and fails the test.

Harness alignment (no upstream constraint on batata itself): batata's auth
middleware (`crates/batata-server-common/src/middleware/auth.rs`) extracts
`accessToken` from the query string or `Authorization` header, not the form
body, so both agents send the token as a query parameter on
`/v3/admin/cs/config` (accepted by upstream as well).

### 44.6 Config S1 Go-SDK finding: cluster-sync push tenant (2026-12-25)

The Go client family (nacos-sdk-go v2.3.6) of Config S1 fanout (C3) passed on
upstream Nacos 3.3.1 but lost 4 of 5 published versions on batata: only the
version caught by the SDK's 5 s periodic full-sync arrived. Go SDK INFO logs
showed `[server-push] config changed ... tenant=public` followed by
`Fail to process server request`, because its local cache key for the public
namespace uses an empty tenant (`dataId@@DEFAULT_GROUP@@`), while the local
publish path already preserved each subscriber's original `client_tenant`
(`config_change_push_payload`, upstream #16051).

**Root cause:** `ConfigChangeClusterSyncHandler::notify_config_change`
(`crates/batata-config/src/handler/config_handler.rs`) built one shared
`ConfigChangeNotifyRequest::for_config(data_id, group, tenant)` using the
normalized `tenant` (`"public"`) and sent it to all regular subscribers on
follower nodes. That bypassed `config_change_push_payload` and broke Go SDK
cache-key matching on cross-node notifications; Java SDK 3.3.1 (cache tenant
`"public"`) was unaffected.

**Status: fixed in batata.** Cluster-sync notification now groups local
subscribers by their original `client_tenant` via
`group_subscriber_ids_by_client_tenant` and sends a tenant-matched payload to
each group, mirroring the local publish path. Regression test
`test_cluster_sync_groups_subscribers_by_original_client_tenant` asserts the
empty and explicit tenant groups and their payload tenants.

Harness note (not a server divergence): `nacos-sdk-go` v2.3.6 seeds a
re-registered `ListenConfig` cache md5 from its on-disk config cache and runs
`executeConfigListen` on a 5 s timer. Re-running C8 with the same fixed payload
is therefore a no-op change for the SDK (no `OnChange`), and baseline
registration needs two timer ticks after a node restart. `controller.py` now
allows 11 s for baseline registration and uses a unique C8 payload per run;
with those harness corrections, C3 and C8 pass 9/9 on both upstream 3.3.1 and
batata for both Java 3.3.1 and Go v2.3.6 (see
`docs/perf/50k-static-scale-plan.md` §16).

### 44.7 Apollo MySQL bootstrap concurrent-seed failure (2026-12-25)

The first `--full` gate on `1fc74335` (`20261225-105009`) failed only in
`cluster-mysql`: node 2 exited during plugin init with
`seed Apollo portal user management: None of the records are inserted`, while
node 1 and node 3 had already seeded `apollo_users`/`apollo_authorities`/
`apollo_permission`. `insert_if_absent()` in
`crates/batata-plugin-apollo/src/persistence/sql/portal.rs` uses
`on_conflict_do_nothing_on` (MySQL polyfill `ON DUPLICATE KEY UPDATE id = id`),
but all five call sites used `TryInsert::exec()`. On MySQL a no-op conflict
returns `rows_affected() == 0`, which SeaORM 2 maps to
`DbErr::RecordNotInserted`. Upstream Apollo portal bootstrap is idempotent on
re-seeding, so this is a batata startup bug, not a harness or upstream
divergence.

**Status: fixed in batata.** All five bootstrap inserts now call
`exec_without_returning(db)` (which returns `Ok(0)` on a no-op conflict), with
source-guard regression test
`source_guard_insert_if_absent_uses_exec_without_returning`.

## 45. Audit-driven runtime hardening and incremental active-check scheduling (2026-12-25, `bcfb4cf7` / `2d98f9e8`)

Two commits addressed findings from the Rust-side audit together with the 50K
measurements. **No upstream-visible wire, DTO, schema or configuration-semantics
parameter changed**; the work is confined to runtime boundaries, security
defaults and active-check wake-up scheduling.

1. **Async/runtime boundaries (`bcfb4cf7`).** Added bounded blocking offload
   (`crates/batata-common/src/blocking.rs`, `run_blocking` with a CPU-scaled
   semaphore, `panic = "unwind"` in the root `Cargo.toml`) and applied it to
   sync RocksDB scans, admin listings, bcrypt/hash operations and embedded
   plugin IO, so neither Tokio nor Actix worker threads stall on synchronous
   work. Replaced duplicated `reqwest::Client` constructions in the Nacos
   health checkers and Consul health/KV paths with a shared verified client;
   `tls_skip_verify` is now propagated with default `false`, matching upstream
   Consul `TLSSkipVerify=false`, and requests use `kill_on_drop(true)`.
2. **Raft gRPC / HTTP hardening (`bcfb4cf7`).** Raft gRPC gained configurable
   `bind_address`, peer IP allowlist (`TcpConnectInfo`) and management token,
   plus bounded connections/streams (128); HTTP gained payload/security headers
   and timeouts; login flood limiting returns `429 + Retry-After` at 300/min/IP
   alongside the existing failed-login lockout. These are local protection
   controls and do not change Nacos 3.3.1 client-visible behavior.
3. **Incremental active-check wake-up (`2d98f9e8`).** Replaced the 100 ms
   coalesced full-scan `Notify` with a bounded (4096) `ActiveCheckEvent`
   channel driven from `NamingApplyHookImpl` on the Raft apply thread:
   registration, enabled/address change and deregistration emit O(1)
   `Register`/`Deregister` deltas; snapshot install and channel overflow
   coalesce into one full reconcile, with the 2 s full reconciliation retained
   as the consistency safety net. Health-only `on_update` emits no event
   (previously 300 fault writes triggered 300 full scans). Added a
   `Slow Raft health update commit` warning diagnostic when
   `raft.write(PersistentInstanceUpdate)` exceeds 1 s.

**Compatibility check.** All upstream-pinned health parameters from §44 remain
unchanged: `initCheckRt()` nested-random initial delay, EMA
`reEvaluateCheckRt`, `checkTimes = 3`, `fail_now` classification, TCP min
1000 ms / HTTP min 500 ms, heartbeat TTL, and the Distro vs CP/Raft
responsibility boundary. Incremental events produce the same task set as the
2 s full reconciliation (pinned by 10 new unit tests; 5/5 mutants killed). No
new compatibility divergence was introduced, and the Consul TLS default was
brought into line with upstream.

**Validation.** `cargo fmt --check` and `clippy -D warnings` clean; full gate
`20261225-184437` **PASS** (4,820 unit tests / 0 failed, 3 simulation suites,
integration rust/nacos/consul, matrix 6/6, 0 anomalies). Fresh-volume S2
revalidation (300 persistent fault instances): unhealthy propagation
3.2–3.6 s Java / 3.1–3.5 s Go (was 3.5–4.8 s / 4.6–4.9 s in §18), node-to-node
spread 1.3 s → 0.4 s, **0** `Slow Raft health update commit` warnings, proving
Raft health commit is not the tail-latency source; the remaining delay is the
upstream-compatible adaptive probe phase plus 1 s controller polling
granularity. Fresh-volume 50K N3 dynamic churn: Java p99 12/21/17 ms, Go
7/7/12 ms at 1%/5%/10% churn, 0 errors, exact set convergence, 0 residue
(`docs/perf/50k-static-scale-plan.md` §19; logs `/tmp/scale50k/delta-*`).

## 46. Phase 0 capacity, beta/gray 404 parity, and 100K/50K-full-persistent A/B verification

**Upstream anchors verified in this round (Nacos 3.3.1, `v3.3.1` image):**

1. **Absent beta/gray GET status code.** `GET /v3/admin/cs/config/beta` and
   `GET /v3/admin/cs/config/gray/info` return HTTP 404 with
   `RESOURCE_NOT_FOUND` when no beta/gray version exists; batata previously
   returned `200 + data:null`. Fixed `get_beta_config` and
   `get_gray_config_info` in `crates/batata-config/src/api/v3/admin/config.rs`
   via `gray_query_response()`, with two unit tests (`gray_query_returns_404_when_absent`,
   `gray_query_returns_200_with_gray_when_present`) and a mutant check
   (reverting to `200` kills the 404 test).
2. **Form vs query parameter semantics.** Upstream Tomcat
   `HttpServletRequest.getParameter()` concatenates query and form values for
   the same key (`namespaceId` echoed in query + form becomes
   `namespaceId 'public,public'`, rejected as an illegal disk path by
   `ConfigRawDiskService` and as an illegal `namespaceId` by
   `ParamUtils.checkTenantV2`). Batata's `ConfigHttpResourceParser` reads
   authorization resource fields from the query string only. Both behaviors
   are intentional; the external harness selects form-only for upstream and
   query-echo for batata (`--target`), with no product-side divergence.
3. **Admin common API paths and permission resources.** Parity uses
   `/v3/admin/cs/history/list`, `/v3/admin/core/namespace`, and
   `/v3/admin/ns/service/list` (not console paths); permission resources are
   `namespace:group:config/name` with `*` wildcard; upstream
   `/v3/admin/cs/config/list` rejects `*` in `dataId` while batata also
   supports fuzzy matching.

**Production change (compatibility-preserving).**
`crates/batata-naming/src/healthcheck/reactor.rs`: production
`MAX_CHECK_TASKS` 16,384 → 65,536, responsibility gate moved before task
spawn, non-responsible schedules stored as lightweight `pending` entries and
promoted by a 2 s `ReconcilePending` ticker after membership changes, with
`Cancel`/`Shutdown` cleanup. Two unit tests pin pending-without-spawn and
promotion-after-membership-change (mutant-checked). Upstream-pinned health
parameters (§44) are unchanged.

**Validation.** `cargo test -p batata-naming --lib` (294 passed),
`cargo test -p batata-config --lib gray_query`, and `clippy -D warnings` clean;
final full gate `20261226-003412` **PASS** (4,824 unit tests / 0 failed,
3 simulation suites, integration rust/nacos/consul, matrix 6/6, 0 Raft health
anomalies, blockers=0);
S3 (100K configs / 10K listeners / 1000 services / 100K instances / 5% churn),
extended C5–C9 / N4–N7 / N5 / N6 (32/32 phase runs), and N2 (50K all-persistent
active probes) all PASS across `{Java 3.3.1, Go v2.3.6} × {upstream 3.3.1,
batata}` with 0 errors, exact convergence, 0 residue, and 0 cap/slow-commit/OOM
warnings. N2 batata delivered 57.4K probes/s, 2.4 ms query p99, 274–299 MB RSS
vs upstream 38.7–39.9K probes/s, 13.5 ms query p99, 1.84–2.04 GB RSS. Full
data and raw logs: `reports/perf/20261226-003303/ab-summary.md` and
`docs/perf/50k-static-scale-plan.md` §20.

## 47. Nacos config gray release parity audit and test-hardening

**Audit against local upstream Nacos 3.3.1 (`develop` `6ba5e325f`).** The admin,
client and gRPC gray surfaces were diffed file by file against
`ConfigControllerV3`, `ConfigOpenApiController`/`ConfigServletInner`,
`ConfigOperationService`, `ParamUtils`, the gray-rule classes and the gRPC
publish/query/remove/batch-listen handlers. The main gaps found and fixed:

1. **Parameter model.** `batata_common::is_valid` now mirrors
   `ParamUtils.isValid` exactly: rejects `.`/`..`, walks Java UTF-16 code
   units (BMP letters/digits incl. CJK accepted, surrogate pairs/emoji
   rejected). Tests cover dot directories, CJK, emoji and property vectors.
2. **Admin routes.** `POST/GET/DELETE /v3/admin/cs/config/gray`,
   `GET/DELETE /v3/admin/cs/config/beta`, `DELETE /v3/admin/cs/config`
   (groupName→dataId 10000, `checkParamV2(tag)`, `tag` passed as grayName),
   `PUT /v3/admin/cs/config/metadata` (ConfigFormV3 order, notify on success)
   and `GET /v3/admin/cs/config/list` (`PageForm.validate` 400 20002
   messages, upstream defaults pageNo=1/pageSize=100) now share one
   query+form binding (`parse_admin_params`) and upstream validation order.
   Gray query/delete validate trimmed `grayName` but look up/delete the raw
   value. `GET /v3/admin/cs/config` returns `ConfigDetailInfo` with `schema`
   added; optional fields are always emitted and empty Rust strings serialize
   as JSON `null` like upstream Jackson's default inclusion (`desc`,
   `configTags`, `type`, `encryptedDataKey`, `createIp`, `createUser`,
   `schema`), while `appName` stays `""` and gray rows leave `schema` null
   because `config_info_gray` has no schema column.
3. **Gray publish/CAS/history.** Beta (header `betaIps`) and tag (form `tag`,
   grayName `tag_<raw>`) branches of `POST /config`, tagv2 override
   (`grayMatchRuleExp`), rule version/format errors (20012/20011), max-count
   (`existing grayName` exempt, 20010), CAS on missing row (insert) vs
   existing row (`md5`/NULL/empty, 500 20005) and gray history
   (`I`/`U`/`D`, `publish_type=gray`, `ext_info` with `gray_name`,
   `src_user`, stringified-priority `gray_rule`) are aligned and pinned by
   persistence embedded tests.
4. **Generic delete dispatch.** Persistence `config_delete` now routes a
   nonblank `grayName` to `config_delete_gray` in SQL, embedded and
   distributed backends, matching upstream `deleteConfig(..., tag, ...)` used
   by both `DELETE /config?tag=` and gRPC remove.
5. **gRPC validation.** Publish/query/remove match upstream `checkParam` /
   `checkTenant` messages and error codes (20002 core params, 400 tag/tenant
   IllegalArgumentException semantics); batch-listen validates the
   `Vipserver-Tag` header with v1 `checkParam` semantics and only then adds
   the tag label. Unit tests pin each handler's validation order and codes.

**Why the existing diff/tests missed gray.** The `compat/nacos/sdk-diff`
driver only ran 7 curated official-SDK scenarios (`ConfigService` /
`NamingService` formal config and naming) — none touched `/config/gray`,
`/config/beta`, the beta/tag branches of `POST /config` or `Vipserver-Tag`.
The harness is also report-only and was not a `regression.sh` stage. Java SDK
gray tests covered only beta via maintainer client (no grayName/tag API exists
in 3.3.1), Go tests only checked formal-unchanged on tag publish/beta publish,
and `NacosConfigGrayAdvancedTest` tested Batata-only extensions rather than
upstream contract details.

**Test layers added.** Raw-HTTP upstream OpenAPI port
`sdk-tests/java-protocol-tests/.../NacosConfigGrayProtocolTest.java` (6 test
methods: gray publish/query/delete, grayName boundaries and required-parameter
order, rule version/format/override, CAS + max-count, beta/tag admin branches
with client `beta`/`tag` flags and `DELETE /config?tag=`, client validation
and 20004 absent response); `sdk-diff` scenario 8 `config-beta-admin` using
official `nacos-maintainer-client` (`publishConfig` → `publishBetaConfig` →
`queryBeta` → `stopBeta` → rejected query) so the analyzer field-diffs
`ConfigGrayInfo`/beta responses; contracts/READMEs in
`compat/nacos/gray-contract/` and `compat/nacos/sdk-diff/` updated.

**sdk-diff A/B findings and fixes.** Running the full container A/B against
upstream Nacos `v3.3.1` surfaced a real wire-shape divergence in
`GET /v3/admin/cs/config/beta`: Jackson's default inclusion emits nullable
`ConfigGrayInfo` fields (`type`, `desc`, `configTags`, `encryptedDataKey`,
`createUser`, `createIp`, `schema`) as explicit `null` and `appName` as `""`,
whereas Batata had omitted empty strings. Added
`batata_api::serde_ext::nullable_string` and applied it to both server and
maintainer-client DTOs; aligned the gray row mapping with upstream
`ConfigInfoGrayWrapperRowMapper` (`createTime=0`, `createIp=null`). The other
difference was an upstream cache-cold timing race in `config-listener`
(upstream `ConfigCacheService` is populated asynchronously after publish);
the scenario now warms both SDK and server caches before registering the
listener. Analyzer normalization treats `id` and `modifyTime` as dynamic per
upstream's `ConfigBasicInfo.id` Javadoc ("Different storage datasource will
have different id", no semantic meaning). Final A/B: 8/8 scenarios pass on
both sides, `CAPTURE_HEALTH=OK`, `MISMATCH=0`, beta admin HTTP exchanges
`RAW_EQUAL`.

**Matrix SQL grayName boundary.** The first `--full` matrix run exposed that
upstream `his_config_info.gray_name` is `varchar(50)` while
`ParamUtils.checkGrayNameV2` allows up to 128 chars; publishing a 128-char or
85-CJK gray name therefore fails with a DB error on MySQL/Postgres in both
upstream and Batata. The raw-HTTP protocol test now uses backend-neutral
50-ASCII/16-CJK valid boundaries plus the 129-char validation rejection, so
SQL and embedded modes agree.

**Client DTO null tolerance and regression follow-up.** The first `--full`
run after the DTO alignment caught 10 `batata-maintainer-tests` failures:
`batata-client`'s `ConfigAllInfo` / `ConfigBasicInfo` / `ConfigGrayInfo` and
related DTOs used `#[serde(default)]` on `String` fields, which fails on
JSON `null` (upstream Jackson default inclusion). Added
`batata_api::serde_ext::null_as_empty_string` as a deserialize-only adapter
for all optional config `String` fields in `batata-client`, plus contract
tests for upstream JSON with nulls in `batata-client` and
`batata-maintainer-client`. The two remaining failures were tests asserting
the old Batata `config_get` after-delete behavior (`Ok(None)`); they now
assert upstream's 404 error as the SDK client sees it. The full Rust
maintainer suite passes after these fixes.

**Validation.** `cargo fmt --check`, `git diff --check`, workspace
`cargo check`, clippy on changed crates, `python3 scripts/compat_check.py`;
unit tests `batata-api` (64), `batata-common` (186), `batata-config` (158),
`batata-persistence` (81), `batata-server-common`, `batata-maintainer-client`
(55), `batata-console` (72), `api_config_model_contract` (3); live standalone
run of `NacosConfigGrayProtocolTest` 6/6 pass against the rebuilt debug
server; container A/B `sdk-diff` 8/8 pass with `MISMATCH=0`.

## 50. Comprehensive Nacos 3.3.1 config field & processing parity

Read-only audit of every upstream config form/model/DTO/controller/service/gRPC
handler/row mapper and SQL schema against batata produced 18 concrete
differences (1 P1, 10 P2, 7 P3), all now resolved in order with layered tests.

**P1 — gray query `contentType`.** `try_find_matching_gray_config` now resolves
the formal config's `config_type` (`CacheItem.getType()` in upstream
`GrayRuleMatchHandler`) and returns it in `MatchedGrayConfig`; both
`GET /v3/client/cs/config` and gRPC `ConfigQueryRequestHandler` set
`response.content_type` on matched gray responses.

**P2 — fields, wire shape and logic.**
- `ConfigGrayStorageData.id` (SQL) / stable synthetic id (embedded), mapped to
  `ConfigGrayInfo.id` instead of the hardcoded `"0"`.
- `ConfigHistoryDetailInfo.schema` added to server-common, `batata-config`,
  `batata-client` and `batata-maintainer-client`, read from `ext_info["c_schema"]`.
- History `ext_info` keys aligned to upstream `ConfigExtInfoUtil` (`c_desc`,
  `c_use`, `c_schema`) for both create (`I`) and update (`U`) rows on SQL,
  embedded and distributed stores; history DTO null/empty serialization aligned
  with `ResponseUtil` (no `type`/`desc`/`configTags` population; explicit `null`
  for `changeMessage`), and both Rust client DTOs tolerate upstream explicit
  `null` fields.
- `search=accurate` wired end-to-end (`ListConfigParam.search` → persistence
  `config_search_page` → SQL `=` / RocksDB exact filter); `search=blur` keeps
  wildcard stripping.
- `PUT /v3/admin/cs/config/metadata`: omitted `desc`/`configTags` no longer
  clear existing values; missing config returns HTTP 404 with code `30000`
  (`SERVER_ERROR`); both SQL and embedded/distributed (via new Raft
  `ConfigMetadataUpdate`) refresh `gmt_modified` without appending history.
- Formal publish resolves omitted `desc` from the existing config so an
  omitted description is preserved (explicit `""` clears it).
- gRPC publish validates `changeMessage` only on the formal branch, matching
  `ConfigOperationService.publishConfig`.
- `DELETE /v3/admin/cs/config/batch` accepts repeated `ids=` and comma lists,
  honours `namespaceId`, deletes by resolved config and notifies listeners;
  `GET /export?ids=` takes precedence over other filters.
- `POST /clone` supports `sourceNamespaceId`, returns HTTP 200 with
  `NAMESPACE_NOT_EXIST` / `DATA_EMPTY` and `{"succCount":0}` on failure;
  `ImportResult` uses upstream `succCount`/`skipCount`/`failData`/`skipData`
  (Consul import keeps its own `ConsulImportResult`); both
  `batata-client::ImportResult` and `batata-maintainer-client::ImportResult`
  accept the upstream wire shape while remaining backwards-compatible with
  legacy `successCount`/`failCount`, `batata-maintainer-client`'s history DTOs
  tolerate upstream explicit `null` fields, and `DELETE /batch` also accepts
  the legacy JSON-array `ids=[1,2]` form sent by the Rust maintainer client.
- `GET /v3/admin/cs/config/listener` registered (`ActionTypes.WRITE`), sharing
  the listener state implementation.
- `ConfigCloneInfo.targetGroupName`/`targetDataId` default when omitted.

**P3 — remaining wire details.**
`ConfigType::Unset("unset")` is valid and persisted verbatim; `srcUser`
`StringUtils.isBlank` fallback to authenticated identity on publish, gray,
import and clone; `config_tags` validation uses Java `split(",")` trailing
empty semantics; gRPC CAS conflicts return upstream's fixed
`"Cas publish fail, server md5 may have changed."` /
`"Cas publish gray config fail, server md5 may have changed."`; export uses
`nacos_config_export_<yyyyMMddHHmmss>.zip` with
`attachment;filename=...` (unquoted); extension `PUT /config` now returns 500
on persistence errors instead of `true`.

**Test layers added.** Unit/contract tests for `ConfigType::unset`,
`java_split_comma`, `parse_batch_delete_ids`, `ImportResult` wire keys,
`cas_publish_error_message`, accurate search embedded filtering, history DTO
`c_schema`/`changeMessage` null, ext_info keys and gray `id`; 9 real-route
integration tests in `crates/batata-server/tests/config_v3_admin_parity.rs`;
9 raw-HTTP live protocol tests in
`sdk-tests/java-protocol-tests/.../NacosConfigFieldParityProtocolTest.java`
asserting upstream 3.3.1 behavior; sdk-diff A/B 8/8 `MISMATCH=0`.

## 51. Nacos 3.3.2 alignment and sdk-diff scenario expansion (2026-12-31)

Upstream `3.3.2` (`0663cd1ea4a89409c8facfc2f28f4b9cbedcb00f`) changes 9
pinned reference files: 8 (including MySQL/PG DDL) are byte-identical to the
3.3.1 pin, only `distribution/conf/application.properties` changed. The
declared alignment target, Java SDK poms, config/k8s version strings, advisory
harness baselines and `docs/compat/nacos/conf/` were re-pinned with the new
deterministic `scripts/nacos_conf_drift.py --sync --commit <rev>` mode; the
static Nacos schema gate and its 52-row ledger are unchanged.

`compat/nacos/sdk-diff` now drives two APIs new in 3.3.2 through the official
`nacos-maintainer-client`: `ConfigMaintainerService.publishConfig(..., casMd5)`
(`config-cas-publish`, asserting both CAS success and stale-md5 rejection) and
`cloneConfigWithResult` (`config-clone-result`, asserting both the empty-selection
business failure `100006` and a real single-config clone). The A/B run
`20261231-332-final` against upstream `v3.3.2` and batata completed **11/11 PASS
on both sides** with `STATE_HEALTH=OK` and `RESTART_CONSISTENCY=OK`.

Those two scenarios uncovered two real 3.3.2 compatibility gaps, both fixed:

1. **Empty-selection clone wire shape.** Upstream `ConfigCloneService` returns
   HTTP 200 with `code=100006`, `data={"succCount":0}` so `cloneConfigWithResult`
   can hand the business failure back to the caller. Batata's
   `/v3/admin/cs/config/clone` and `/v3/console/cs/config/clone` returned HTTP 400
   with a string `data`, making the official SDK throw `NacosException` instead.
   Both handlers now return the upstream 200/business-Result shape, guarded by
   `clone_empty_selection_preserves_upstream_business_failure` and
   `clone_empty_selection_returns_upstream_http_200_business_failure`.
2. **Multipart skill draft form.** 3.3.2's `SkillMaintainerServiceImpl`
   `createDraft` / `updateDraft` set `setMultipartForm(true)` when `skillCard` is
   non-blank. `AdminParams::from_request` previously ignored all multipart
   bodies, so `skillCard` vanished and `NacosAiSkillTest` failed 10/10 with
   `400 skillName or skillCard with name is required`. `admin_form.rs` now
   extracts multipart text fields (byte-safe, case-sensitive boundary, query
   wins on duplicate keys) while continuing to skip `filename=` file parts
   used by ZIP uploads. New unit fixtures cover the exact 3.3.2 draft wire,
   query precedence, and non-UTF-8 binary file parts alongside text fields.

The 3.3.2-pinned full gate `20261231-184516` passed (1h12m56s, unit 4976,
integration rust/nacos/consul, six-combination matrix with every anchored suite
at full case count and 0 failures/errors, Raft health 0 anomalies,
blockers=0/known=0). One earlier full run failed on these two gaps plus stopped
local MySQL/Postgres test containers; both root causes were fixed before the
green run.

## 52. Deployed-database advisory and external-DB upstream profiles (2027-01-01)

Added `scripts/live_schema_diff.py` as the runtime counterpart of the static
`nacos_schema_diff.py` gate, wired into `stage_check` as a non-blocking advisory
(mandatory `--self-test`, 26 cases; `--advisory` always exits 0). Scope follows
protocol support: Nacos MySQL + PostgreSQL (table counts, column/index structure
via the same normalizer and 52-row ledger, seed rows/key sets), Apollo MySQL only
(`apollo_*` kept; mapped column/index structure + seed key sets via explicit
upstream `ApolloConfigDB`+`ApolloPortalDB` mapping), Consul skipped (in-memory).
A follow-up added Apollo table structure comparison via
`scripts/apollo_schema_diff.py` (17 self-test cases + pinned DDL digest guard in
`stage_check`); see `docs/compat/apollo/schema-baseline.md`. Upstream Apollo
MySQL DDL (commit `a8eeeb61`, 19 ConfigDB + 20 PortalDB tables, 34 mapped tables
including 2 expected upstream-only Spring Session tables) is pinned by commit and
SHA-256 in `docs/compat/apollo/conf/UPSTREAM_PIN.txt`. PascalCase table/column
and `IX_*`/`UK_*` index names are mapped to Batata's snake_case `apollo_*` schema;
9 narrow documented equivalence rules accept representation equivalences and
explicitly enumerated additive Batata extensions while every other structural
divergence is surfaced as `UNLEDGERED_ADVISORY`.

Added `compat/nacos/yudao/scripts/gen_baseline_db_compose.py` to generate a
lightweight upstream Nacos 3.3.2 + MySQL 8.4 / PostgreSQL 18 stack seeded from
the pinned DDL in `docs/compat/nacos/conf`. Upstream's image hard-codes
`jdbc:mysql://` in its `MYSQL_SERVICE_*` placeholder, so the PostgreSQL profile
also sets `NACOS_PLUGIN_DATASOURCE_DB_URL_0` for relaxed binding.

End-to-end evidence (reports under `reports/compat/live-db/`):
- `nacos/mysql` (`20270101-041341`): 16 vs 50 total tables (16 Nacos-domain vs
  16; 34 other-plugin/migration tables excluded), `unledgered=0`, 14 accepted
  ledger rows, 8 `EXPECTED_AI_SEED_SKEW` rows, 0 parser/introspection gaps.
- `nacos/postgresql` (`20270101-041651`): 16 vs 50 total (16 vs 16 domain),
  `unledgered=0`, 38 accepted ledger rows, 8 AI seed skew rows, 0 gaps. The live
  structure findings matched the static gate's 38 PG findings **key for key**
  (0 live-only, 0 static-only), confirming SeaORM's rendered schema and upstream
  runtime DDL carry no drift beyond the recorded ledger.
- `apollo/mysql` (`20270101-041704` initial seed-only; `20270101-043342` full
  structure comparison against pinned `ApolloConfigDB+ApolloPortalDB`): 34
  upstream mapped tables vs 50 total / 32 `apollo_*` tables in Batata (18
  other-plugin/migration tables excluded); 222 divergences accepted by the 10
  documented rules, 81 `UNLEDGERED_ADVISORY` findings for review, 4 prefix-index
  introspection gaps, 1 `SEED_SKEW_NEEDS_REVIEW` — upstream
  `ApolloPortalDB.Authorities` seeds `ROLE_user`, while Batata's
  `PortalBootstrapService` seeds `ROLE_ADMIN`/`ROLE_SUPER_ADMIN`/`ROLE_USER`
  (candidate for a future contract decision). Notable review candidates from the
  structural diff: `apollo_release_message.message` narrowed `varchar(1024)`
  → `varchar(256)`, `apollo_users.password` `varchar(512)` → `varchar(64)`,
  missing `apollo_consumer_token.expires`/`rate_limit` and
  `apollo_users.user_display_name`, `apollo_namespace` unique key using 128-char
  prefixes instead of upstream's full 32-char columns, and structural redesigns
  of `apollo_audit`, `apollo_consumer_audit`, `apollo_instance_config` and
  `apollo_namespace_lock`.
- Alignment-first remediation (in-place Apollo migrations, no new migrations;
  entity/DTO/service/route/SQL/RocksDB synced in parallel) re-ran the live
  comparison as `20270101-053252`: **0 `UNLEDGERED_ADVISORY`**, 194 accepted
  divergences across the 9 narrow rules, 3 expected prefix-index introspection
  gaps, 1 `EXPECTED_BATATA_RBAC_SEED_EXTENSION`. All 81 previously reported
  divergences were resolved by aligning columns/indexes/types/defaults to
  upstream (including `apollo_instance_config`, `apollo_namespace_lock`,
  `apollo_audit`, `apollo_consumer_audit`, `apollo_users`,
  `apollo_consumer_token`, `apollo_favorite`, `apollo_permission`,
  `apollo_server_config`, `apollo_release_message`) or ledgered as exact
  zero-wire-impact additive Batata extensions (audit enrichment, namespace
  metadata, role scoping, release id cache, authorities username index, admin
  RBAC authority seed). Revoked rules: `name_widening`,
  `empty_string_default`, `soft_delete_simplification`.

RocksDB / Raft state compatibility was preserved throughout: no `Stored*`
shared struct layout changed (`StoredNamespaceLock` kept its original
postcard/bincode field order), `apollo_permission.permission_type` accepts legacy
numeric ids, `apollo_audit.entity_id` accepts legacy string ids,
`apollo_instance_config` accepts legacy `cluster_name`/`namespace_name`/
nullable `data_change_last_time` rows, `apollo_namespace_lock` defaults
`namespace_id`, and embedded `apollo_server_config` uses cluster-aware keys
with a `"default"` fallback for legacy rows. SQL writes into upstream `NOT NULL`
`data_change_last_time` columns (`AccessKey`, `Instance`) fall back to the
creation timestamp, and PostgreSQL bootstrap `ON CONFLICT` columns match the
aligned unique indexes (`(key, cluster, deleted_at)`,
`(target_id, permission_type, deleted_at)`, etc.).

The AI seed skew reproduces the known upstream image bootstrap from
`/home/nacos/data-seed/{skills-data.zip,agentspec-data.zip}`: ~2,271
`config_info`, ~188 `his_config_info`, ~360 `ai_resource*` rows; Batata reports
its real row counts (0 on a fresh DB) rather than fabricating upstream seed.

### Nacos divergence disposition and takeover preflight (2027-01-01)

Unlike Apollo, Nacos was **not** aligned table-for-table: upstream 3.3.2's own
MySQL and PostgreSQL DDL disagree on index names, `config_info.group_id` width,
`encrypted_data_key` type/default and `tenant_info.gmt_*` types, and Batata's 14
SeaORM migrations are live (recorded in `__seaql_migrations`, so any change
would require a new migration plus a matching ledger edit). The 52 accepted rows
were therefore triaged instead of cleared: 11 unmatchable cross-dialect
conflicts (D3/D4/D5), 27 intentional Batata supersets/beneficial corrections
(D1/D7/D8/D9/D10), and 14 rows with real takeover impact (D2/D6).

P0 landed as `scripts/nacos_takeover_check.py` (22 hermetic self-test cases +
mutants; `--probe` read-only via `podman exec`, `--check-snapshot` for captured
facts; never modifies a database). D2 reports exact NULL counts for all six
`tenant_id`/`tenant_name` columns with transaction-wrapped `UPDATE ... = ''`
SQL and a duplicate-key/ROLLBACK guard — Batata keeps `NOT NULL` because
`uk_tenant_info_kptenantid (kp, tenant_id)` would lose uniqueness under `NULL`.
D6 detects PostgreSQL `tenant_info` timestamp columns and emits the verified
`extract(epoch ...) * 1000` cast rather than a plain rename. `live_schema_diff.py`
now adds `TAKEOVER_CHECK_REQUIRED` rows and proposed SQL to Nacos reports; the
final reports are `reports/compat/live-db/20270101-053252/report-nacos-mysql.md`
and `report-nacos-postgresql.md` (alongside `report-apollo-mysql.md`), all with
0 unledgered findings and 0 parser gaps.

For the AI seed archives, upstream Nacos git at the pinned commit tracks **no**
`.zip` files: `nacos-group/nacos-docker` `build/Dockerfile` downloads them as
prebuilt artifacts from `https://download.nacos.io/nacos-server-data/` (not
packaged from `alibaba/nacos` git directories — zip entries are snapshots of
third-party GitHub repos; git only tracks `skills/nacos-skill-registry/SKILL.md`
and AI spec docs under `specs/`), bakes them into `nacos/nacos-server:v3.3.2`
under `/home/nacos/data-seed/`, and `docker-startup.sh` copies them to
`/home/nacos/data/` before startup bootstrap. Batata does not vendor those
binaries or import them
by default (optional built-in example assets, not a protocol contract).
Provenance is pinned in `docs/compat/nacos/seed/UPSTREAM_SEED_PIN.txt` (image
digest + per-zip SHA-256 + entry counts) and guarded by
`scripts/nacos_seed_extract.py --self-test` (18 cases) and `--check-pin`; on-demand
`--out <dir>` extracts from a locally available image and fails closed on SHA
mismatch. Both new self-tests are wired into `stage_check` with PASS markers.

## 53. AI seed licensing decision and executable AI business A/B diff (2027-01-01)

**Decision Q1 = A (no vendoring).** Batata keeps the provenance pin and
on-demand extraction policy above and does **not** vendor `skills-data.zip` /
`agentspec-data.zip` into git. Reason: `download.nacos.io/nacos-server-data/`
has no public git repo or accompanying LICENSE, and the archive entries are
snapshots of 12 third-party GitHub repositories whose per-entry licenses are
heterogeneous (potentially including no-license / share-alike terms), while
batata ships under Apache-2.0. Vendoring would create redistribution and
NOTICE exposure out of proportion to the value of optional example assets.
Only Apache-2.0-covered upstream git files (`skills/nacos-skill-registry/SKILL.md`,
`specs/{en,zh-cn}/ai/`) or batata-authored fixtures may be committed.

**Executable AI business A/B diff (`compat/nacos/ai-diff/`).** Added an advisory
harness that drives real `/v3/console/ai/*` workflows against pinned upstream
Nacos 3.3.2 and batata through the `sdk-diff` recording HTTP proxy. Scenarios
are derived from upstream controller tests at commit `0663cd1e`
(`ConsoleSkillControllerTest`, `ConsoleAgentSpecControllerTest`,
`ConsoleA2aControllerTest`, `SkillAdminControllerTest`) but execute end-to-end
against live servers instead of mocked proxies. Upstream serves console AI on
its separate 8080 console JVM (`/`), batata on 8848 under `/nacos`; the compose
generator normalizes that deployment topology without hiding any semantic field.
All fixtures use `ab-compat-` so upstream's ~2,271 `config_info` / ~360
`ai_resource*` seed rows are excluded from response and state-delta diffs.
Hermetic self-tests (`scenarios.py` 19 cases, `analyze.py` 13 cases,
`gen_compose.py` 6 cases) are wired into `stage_check`; the A/B run itself stays
advisory (exit 0).

First real run `reports/compat-ai-diff/20270101-ai-diff-final/` (19 steps):
`PASS=1`, `RESPONSE_DIFF=8`, `REGRESSION=9`, `OBSERVATION=1`, `state_diffs=0`.
Root causes surfaced (all on batata console handlers):

1. **Console form vs JSON channel (6× HTTP 415)**: upstream Spring binds
   urlencoded form parameters, but batata uses `web::Json<T>` on
   `ai_skill.rs` (`create_draft`, `force_publish`, `online`, `offline`),
   `ai_agentspec.rs` (`force_publish`) and `ai_a2a.rs` (`register_agent`).
   Batata already has `ConsoleFormOrJson<T>` in `v3/form_body.rs` (used by all
   `ai_prompt.rs` writes and `ai_agentspec.rs::create_draft`); reusing it on the
   remaining handlers is the direct fix. A2A additionally needs upstream's form
   field names (`agentCard`, `agentName`, `registrationType`, `namespaceId`)
   instead of `AgentRegistrationRequest.card` / `.namespace`.
2. **DTO shape drift**: `agentspec` detail/list omit upstream `bizTags`,
   `labels`, `owner`, `reviewingVersion`, `writable` and set `description` from
   the card where upstream leaves it null on first draft; `agentspec_get_detail`
   versions `author` is `""` instead of upstream `"nacos"`.
3. **Delete response shape**: `skills`, `agentspecs`, `a2a` DELETE return
   `data: true` while upstream returns `data: "ok"` (both HTTP 200 / code 0).
4. **Observation (non-gating)**: `/v3/console/ai/import/sources` lists 2
   upstream source ids (`mcp-official`, etc.) vs 4 in batata; names/ids differ.

Downstream `skill_list`, `skill_get_detail`, `a2a_get`, `a2a_list`,
`a2a_version_list` differences are consequences of (1), not independent bugs.

**Fixes authorized by the user and verified by rerunning the live A/B diff:**

* Console handlers in `crates/batata-console/src/v3/{ai_skill,ai_agentspec,ai_a2a}.rs`
  switched from `web::Json<T>` to the existing `ConsoleFormOrJson<T>` dual
  extractor and from `Result::success(true)` to upstream's `Result::success("ok")`.
  `ai_a2a.rs` added a `ConsoleAgentCardForm` wire model that parses upstream's
  `agentCard` JSON string plus `registrationType` (`URL` / `SERVICE`), while
  still accepting batata's legacy `card` JSON; its list/detail projections now
  emit upstream `AgentCardDetailInfo`, `registrationType`,
  `ConsoleA2aCapabilities`, and `versionDetails` with `latest` / `createdAt` /
  `updatedAt` (no `isLatest` on console endpoints).
* DTO alignment in `crates/batata-common/src/model/ai/{skill,agentspec,a2a}.rs`:
  Java Jackson null serialization (no `skip_serializing_if` on governance
  fields), `owner` / `writable` / `frontMatter` / `frontMatterTruncated`,
  `commitMsg` on `SkillVersionSummary`, `Skill.resource` always `{}`, and
  RFC3339 `createdAt` / `updatedAt` via `millis_to_rfc3339`.
* Service alignment in `crates/batata-ai/src/service/{skill_service,agentspec_service,a2a_service}.rs`:
  front-matter parsing and version injection into `SKILL.md`, version author
  fallbacks (`"-"` for skills, `"nacos"` for AgentSpec), empty AgentSpec on
  first draft (upstream ignores `agentSpecCard` there), `gmt_to_millis` for
  version timestamps, and `project_console_card` projecting `versionDetails`
  from the version rows so timestamps are populated on `/list`.
* Analyzer normalization restricted to provably dynamic fields: registration
  wall-clock `createdAt` / `updatedAt` and seed-dependent pagination counts on
  filtered list steps only. A2A console `versionDetails` timestamps are
  additionally covered by `agent_console_routes::console_a2a_list_versions_carry_timestamps`.

A/B progression (19 steps each, `state_diffs=0` throughout):
`20270101-ai-diff-final` (`PASS=1`, `RESPONSE_DIFF=8`, `REGRESSION=9`) →
`20270101-ai-diff-fix1` (`PASS=10`, `RESPONSE_DIFF=8`) →
`20270101-ai-diff-fix2` (`PASS=13`, `RESPONSE_DIFF=5`) →
`20270101-ai-diff-fix3` (`PASS=16`, `RESPONSE_DIFF=2`) →
`20270101-ai-diff-fix4` (`PASS=18`, `OBSERVATION=1`, `RESPONSE_DIFF=0` outside
the intentional observation). The only remaining divergence is the read-only
`/v3/console/ai/import/sources` observation: upstream ships 2 enabled import
sources vs 4 in batata (batata adds `mcp-registry-protocol` and
`skills-well-known`); no business scenario writes or reads those source ids.

## 54. Full real-scenario AI validation (2027-01-01)

Authorized by the user ("按照建议顺序执行。完成所有真实场景AI验证。"), extending
the §53 console business harness into a 51-step, five-surface A/B suite plus 6
post-restart readback steps. All runs remain advisory (exit 0, no CI gate).

**Derived AI seed inventory (Q1 = A preserved).** Added
`compat/nacos/ai-diff/scripts/seed_inventory.py` (15 hermetic self-tests) and
`docs/compat/nacos/seed/SEED_INVENTORY.json`, generated from the pinned upstream
image archives with SHA-256 fail-closed checks. The inventory contains metadata
only (package identity, source repo, entry count, primary-file SHA-256, license
file names, optional front-matter version); no archive body, Markdown, JSON
config or binary asset is committed. Findings: `skills-data.zip` 979 entries /
181 packages / 71 license entries / 164 packages without a package-local
license / 11 source repos; `agentspec-data.zip` 1302 entries / 186 packages /
0 license entries / 186 without a package-local license / 1 source repo.

**Harness expansion.** `scenarios.py` (26 self-tests), `gen_compose.py` (14),
`import_stub.py` (5, new), `analyze.py` (18) cover console CRUD, admin ZIP
precheck/upload/detail/scope/version-download/batch, AgentSpec ZIP,
`/v3/client/ai/*`, `.well-known` v0.1/v0.2 indexes and resource/archive files,
and a hermetic MCP Registry import pipeline plus restart readback. Three
recording proxies per side normalize upstream's 8080 console / 8848 admin /
9080 registry topology onto batata's single 8848 listener. Upstream import
plugin flags are passed as Spring `--` args (not JVM `-D` args after `-jar`).
All five harness self-tests are wired into `stage_check`.

**Real Batata divergences found and fixed:**

1. `crates/batata-ai/src/api/skill.rs`: admin upload/precheck/batch handlers
   ignored multipart form fields (`autoPublishIfNew`, `namespaceId`, ...); added
   `SkillUploadParams::merge()` merging query + multipart form; replaced admin
   boolean success payloads with upstream `"ok"`.
2. `crates/batata-common/src/model/ai/{skill,agentspec,a2a}.rs` and
   `crates/batata-ai/src/service/{skill_service,agentspec_service,a2a_service}.rs`:
   front-matter `description` / `version` projection, `NOT_A_SKILL` vs
   `INVALID_SKILL` precheck error codes, version author `"-"` (skill) /
   `"nacos"` (AgentSpec), AgentSpec resource map keys / `resourceIdentifier` /
   numeric `uniformId`, Java Jackson null serialization and import DTO nullable
   warnings/errorMessage, RFC3339 MCP `release_date`, deterministic UUID v3
   MCP server id and upstream `mcp-streamable` front protocol.
3. `crates/batata-ai/src/api/mcp_detail.rs` (new) + `api/mcp.rs`: admin MCP GET
   now projects upstream `McpServerDetailInfo` instead of the legacy Batata
   `McpServer` shape.
4. `crates/batata-ai/src/api/skills_registry.rs`: fixed app_data type mismatch
   (`Arc<dyn SkillService>`), implemented upstream v0.1/v0.2 indexes, nested
   `{type}/{name}` resource resolution, non-counting
   `query_skill_for_discovery`, and byte-for-byte Java `ZipOutputStream`-compatible
   deterministic archive generation (`stable_archive_bytes`; pinned C zlib
   backend in `crates/batata-ai/Cargo.toml` because `zlib-rs`/`miniz_oxide`
   produce a different deflate stream and digest).
5. `crates/batata-console/src/v3/ai_import.rs`: aligned default enabled import
   source states with upstream (`mcp-official=true`,
   `mcp-registry-protocol=false`, `skills-well-known=false`, `skills-sh=true`).

**Convergence (51 steps + 6 readback):**
`20270101-ai-full3` (`PASS=31`, `RESPONSE_DIFF=13`, `REGRESSION=1`) →
`full4` (`39`, `6`, `0`) → `full5` (`40`, `8`, `1`) →
`full6` (`45`, `2`, `0`) → `full7` (`45`, `1`, `0`) →
`20270101-ai-full8` (`PASS=46`, `OBSERVATION=5`, `RESPONSE_DIFF=0`,
`REGRESSION=0`). The 5 observation steps and 6 state diffs are entirely due to
upstream's built-in seed corpus (Q1 = A no-vendoring) and two upstream-only
restart quirks (async 10s `SkillDownloadCountManager` flush; endpoint cache not
rebuilt on restart), documented inline with `observation_only` /
per-step `dynamic_keys`. Verification: `cargo fmt --all -- --check`,
`cargo clippy --offline -p batata-common -p batata-ai -p batata-console
-p batata-server -- -D warnings`, 189/223/73 unit tests, 69 AI server
integration tests, and all five harness self-test suites passed.
