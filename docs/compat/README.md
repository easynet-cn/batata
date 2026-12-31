# Batata Compatibility Tracking

This directory uses **upstream protocol feature inventories** as a single source of truth to systematically track batata's feature implementation and test porting across **Nacos / Consul / Apollo**, quantifying project maturity and quality.

- Upstream inventory source: official sources at `~/work/github/easynet-cn/{nacos,consul,apollo}` plus official docs.
- All files are Markdown, maintained by hand, but follow **fixed formats** so metrics can be recomputed by `scripts/compat_check.py`.

## Layout

```
docs/compat/
├── README.md           # This file: conventions + metric definitions
├── review-report.md    # Source-code audit report (2026-11-09, client SDK focus)
├── nacos/
│   ├── features.md     # Upstream feature × batata implementation status (206 F-IDs)
│   └── tests.md        # Upstream test inventory (410 T-IDs mapped to F-IDs)
├── consul/
│   ├── features.md     # 181 F-IDs
│   └── tests.md        # 251 T-IDs
└── apollo/
    ├── features.md     # 199 F-IDs
    └── tests.md        # 388 T-IDs
```

Executable A/B harnesses live outside this documentation tree under
[`compat/`](../../compat/). Currently
[`compat/nacos/yudao/`](../../compat/nacos/yudao/) runs yudao-cloud against
upstream Nacos and batata with raw HTTP/gRPC capture and offline response
diffing. `docs/compat/` remains the hand-maintained inventory/tracking source
of truth.

There is **no** `bugs.md`, `_index.md` or shell-based checker; the B-ID
scheme below is reserved for future use, and ID validation is done by
`scripts/compat_check.py`.

## Global summary (2026-11-12)

Recomputed from F-ID / T-ID rows (table header rows excluded) and enforced by
`scripts/compat_check.py`.

| Protocol | Features | 🟢 | 🟡 | ⚡ | ⚪ | ⛔ | Impl rate | Test cases | Test types |
|----------|----------|----|----|---|----|----|-----------|------------|------------|
| Nacos    | 206      | 200 | 1  | 0 | 1 | 4  | 97%       | 424        | HTTP_API, GRPC_API, SDK_CLIENT |
| Consul   | 181      | 181 | 0  | 0 | 0  | 0  | 100%      | 251        | HTTP_API, SDK_CLIENT |
| Apollo   | 199      | 175 | 0  | 0 | 22 | 2  | 88%       | 391        | HTTP_API, SDK_CLIENT, INTERNAL |
| **Total** | **586** | **556** | **1** | **0** | **23** | **6** | **95%** | **1066** | |

`Impl rate = round(100 * 🟢 / Features)`. `Test cases` counts **data T-ID rows**,
not the upstream test methods they were derived from and not batata's own E2E
cases (see below).

### Baseline alignment

**Alignment target: Nacos 3.3.2 GA** (released 2026-12-30; revision bump
`0663cd1ea4a89409c8facfc2f28f4b9cbedcb00f`, release range
`a82b95acd..0663cd1ea`). Keep the source snapshot distinct from the released
version:

| Where | Version | Meaning |
|-------|---------|---------|
| `sdk-tests/nacos-java-tests/pom.xml:19` | `3.3.2` | Java SDK pinned in batata's E2E matrix |
| `sdk-tests/java-protocol-tests/pom.xml:19` | `3.3.2` | Java protocol-suite SDK, pinned with the E2E matrix |
| `conf/application.yml` + `deploy/k8s/configmap.yaml` | `3.3.2` | Nacos version batata reports as its compatibility target |
| `~/work/github/easynet-cn/nacos` | `3.3.2` release @ `0663cd1ea`; HEAD `f549603e6` (`3.4.0-SNAPSHOT`) is post-release develop | Reference config pin stays on the release revision; re-sync with `scripts/nacos_conf_drift.py --sync --commit 0663cd1ea` |

The 3.3.2 release range changes no `.proto` files and no SQL DDL: of the nine
pinned reference files only `distribution/conf/application.properties` changed
(Spring Boot 4 property renames, configurable history cleanup interval, Qdrant
vector store and token fingerprint guard). Externally visible delta commits
include invalid config import validation (#16188), Copilot console config
writes disabled by default (#16205), MCP version rejection (#16221) and ARD 1.0
adaptation (#16245). The 3.3.1 range previously synced the A2A security shape,
lock gRPC authorization, config publish `changeMessage`, tenant isolation on
push, namespace auth parsing, MCP Registry remotes/status, Copilot console
config and `NamingEvent.fromPush`.
`docs/compat/nacos/conf/UPSTREAM_PIN.txt` remains at the release revision;
`--check-refs` is deterministic and passes, while `--check-upstream` against
the post-release local HEAD is expected to request review.

Maven Central publishes `nacos-client:3.3.2` and
`nacos-maintainer-client:3.3.2`, so the two Java SDK poms are now pinned to it.
The authoritative full gate `20261231-184516` (1h12m56s, `GATE PASSED`,
blockers=0/known=0) and the six-combination SDK matrix
(`reports/sdk/20261231-190237/summary.md`) were run with the **3.3.2 pin**;
unit 4976 passed, integration rust/nacos/consul green, every anchored
combination/suite ran its full case count with 0 failures/errors, and Raft
health had 0 anomalies with telemetry active. The 3.3.2 pin exposed two real
gaps that are now fixed (see `docs/compat/review-report.md` §40): empty-selection
clone must answer HTTP 200 with `NO_SELECTED_CONFIG` + `succCount: 0`, and
`SkillMaintainerServiceImpl.createDraft`/`updateDraft` send multipart text
fields when `skillCard` is non-blank. Older gates such as `20261229-151504`
(3.3.1 pin) and `reports/sdk/20261109-163544` (3.2.4 pin) are historical
evidence only. The SDK matrix gained `sdk-tests/nacos-go-tests` (official
`nacos-sdk-go/v2` v2.3.5 at the time, now pinned to v2.3.6, 33 cases per combination) on 2026-11-28 as an
independent wire-contract probe; raw endpoint assertions were then moved from
the SDK suites into `java-protocol-tests` / `consul-protocol-tests`
(55 cases per combination total: 41 Java + 14 Consul) so SDK suites only
exercise public client APIs. JSON/wire DTO contracts are asserted in Rust
(`wire_contract_test.rs`); the protocol suites keep only wire checks that no
SDK public API can express. The SDK-only fuzzyWatch ability test was migrated
back to `NacosConfigFuzzyWatchTest`. The next green full-gate run will replace
the counts above. Older `3.3.0-SNAPSHOT` / `3.2.4` labels
were stale. Dated files such as
`sdk-tests/nacos-java-tests/TEST_REPORT.2026-03-19.md` are historical snapshots
and keep their original version numbers on purpose. `scripts/compat_check.py`
guard #10 enforces that pom, server config, k8s configmap and the inventory
headings all declare the same target. Consul tracks the `2.1.1` stable release,
and Apollo tracks the `3.1.0` stable release; the local upstream worktrees for
those two protocols are newer development revisions, so they are source
evidence only, not the declared compatibility target.

### Registered Rust client SDK gaps (2026-11-11)

The audit in `review-report.md` compares `batata-client` /
`batata-maintainer-client` with the upstream Nacos Java client. `🟢` rows that
were falsely marked full have been downgraded. Every gap is **registered as an
F-ID** in `docs/compat/nacos/features.md` sections B.8/B.9 (client SDK) or
B.10 (server AI ADMIN), so the checker can detect a status that drifts from reality. Rows whose status has since moved to
`🟢`/`🟡` stay in the table as an audit trail, with the remaining work stated:

| Area | F-ID | Missing capability |
|------|------|--------------------|
| maintainer-client | F-NAC-MAINT-006 | MCP server version lifecycle — closed in batch 1 |
| maintainer-client | F-NAC-MAINT-007 | GA `/skills/upload` `targetVersion` / `uploadAction` / `autoPublishIfNew` — **closed in batch 11** (`🟢`): the three params are now consumed by `SkillUploadQuery` / `ConsoleSkillUploadQuery` / `SkillService::upload_skill` and the `skill_upload_from_zip` SDK; typed DTOs, the full read/write facade, Skill ADMIN `commitMsg` and Prompt draft fork metadata landed in batches 3/7/8/10. Batch 9/10 audits corrected two over-registered field lists |
| maintainer-client | F-NAC-MAINT-004 | `AiMaintainerService` facade — **closed in batch 20** (`🟢`): typed DTOs were already delivered in batch 8 and GA's 7-method `a2a()` delegate was already wrapped; the residual `getAgentCard(version)` is now exposed via `agent_get_with_version()` |
| maintainer-client | F-NAC-MAINT-005 | `AgentMaintainerService` facade — **closed in batch 20** (`🟢`): the eight "missing" draft methods were mis-attributed to `A2aMaintainerService` (they belong to the protocol-neutral facade implemented in batch 2); only `version` on the legacy A2A GET was real and is now wired |
| maintainer-client | F-NAC-MAINT-008 | Legacy A2A facade + GA-only agent methods — **closed in batch 20** (`🟢`): GA urlencoded form for draft create/update/labels (with `*_json` aliases), `Page` decode for `listAgentVersions`, and `updateAgent` / `deleteAgent` / `getRuntimeEndpoints` wrappers; server live runtime-endpoint source stays in `F-NAC-AISRV-001` |
| batata-client | F-NAC-CSDK-001 | `NamingSelector` subscribe overload |
| batata-client | F-NAC-CSDK-002 | `LockService::renew` / watchdog — **closed in batch 20** (`🟢`): owner-aware `RENEW` wire, server RENEW branch + Raft producer, standalone renew, and a cancellable client watchdog |
| batata-client | F-NAC-CSDK-003 | `AiService` sub-services + `AgentDiscoveryService` — **closed in batch 14** (`🟢`): the five `Arc<...>` sub-service accessors (`mcp/skill/prompt/agentSpec/agent`) plus the `AgentDiscoveryService` trait (search/discover/subscribe long-poll/register/deregister/publish) over `/v3/client/ai/**`, `AgentDiscoveryCapability::Supported` for the HTTP transport; 16 wire-shape tests + 2 mutants |
| batata-client | F-NAC-CSDK-004 | config 304 conditional GET (`localMd5`) |
| batata-client | F-NAC-CSDK-005 | OIDC auth + `configSnapshotEnabled` — **closed in batch 19** (`🟢`): GA Client Credentials provider (Discovery / token endpoint / `Authorization: Bearer` + `accessToken` dual headers) wired into HTTP + gRPC, and the `configSnapshotEnabled` switch flowing from `ClientConfig` into both snapshot processors |
| batata-client | F-NAC-CSDK-006 | HTTP `requestId` correlation |
| batata-core, batata-ai | F-NAC-CSDK-007 | GA `SetupAckRequest.ability_table` RAD keys — **closed in batch 13** (`🟢`): the four keys (`agentCardV1` / `mcpDraftRelease` / `radV1` / `radWatchV1`) are advertised in `crates/batata-core/src/handler/rpc.rs`, and the GA RAD v1 gRPC handlers (`AgentPublishRpcRequest` / `AgentSubscribeRpcRequest` / `AgentUnsubscribeRpcRequest`) are implemented in `crates/batata-ai/src/handler/ai_handler.rs` backed by `crates/batata-ai/src/service/agent_rad_watch.rs` |
| batata-ai | F-NAC-MAINT-010 | AI ADMIN POST/PUT form-vs-query channel — **closed in batch 5** (`🟢`); the ARD model divergence moved to `F-NAC-AISRV-001` |
| batata-ai (server) | F-NAC-AISRV-001 | GA ARD Agent model — **closed in batch 21** (`🟢`, 2026-11-12): Phase A's typed ARD DTOs / `callInterfaces` storage / `Page` responses, plus the GA admin `GET /runtime-endpoints` contract — flat `RuntimeEndpointSnapshot` with one `RUNTIME` `endpointSets` entry and `lastUpdatedTime`, live Naming instances mapped to GA `Endpoint` values, optional `version`, required `protocol`, and a 200 empty snapshot for unknown agents. Source re-verification corrected the old "no Naming backend" note; the console keeps its own wrapper |
| batata-ai (server) | F-NAC-AISRV-002 | `/v3/admin/ai/import` controller — **false gap, closed in batch 6** (`🟢`, already in `batata-console`, also `F-NAC-ADM-AI-008`) |
| batata-ai (server) | F-NAC-AISRV-003 | `/v3/admin/ai/pipelines` deprecated reads — **⛔ won't support** (GA returns 410 unless an opt-in compatibility flag is set) |

`F-NAC-CSDK-007` was **deferred on purpose** (see above narrative) because GA
Java clients gate RAD gRPC routing on `radV1`/`radWatchV1`: advertising the
keys before the handlers existed would turn a working legacy fallback into a
broken RAD call. **Batch 13 (2026-11-11) closed it** — batata's AI handlers now
cover `AgentPublishRpcRequest`, `AgentSubscribeRpcRequest` and
`AgentUnsubscribeRpcRequest` in addition to `AgentSearchRpcRequest`,
`AgentDiscoveryRpcRequest` and the two endpoint requests, so the four GA keys
are advertised and GA 3.4.0 clients negotiate RAD safely. The only remaining
RAD sub-gap is the GA response shape of `GET /runtime-endpoints` (flat
`RuntimeEndpointSnapshot` with `endpointSets`, optional `version`, required
`protocol`, 200 empty snapshot). The Naming publication backend itself already
exists and is injected in production; the earlier "no backend" note was a
documentation error, corrected on 2026-11-12 in `F-NAC-AISRV-001`.

**Batch 1 implemented (2026-11-10)**: `F-NAC-MAINT-006` is now `🟢` (eight MCP
version-lifecycle methods + `McpServerVersionInfo` DTO in
`crates/batata-maintainer-client`), and `F-NAC-CSDK-008` is `🟡` (GA
`AgentCard` security fields in `crates/batata-client/src/ai.rs`; the post-GA
wrapper is still pending). `F-NAC-LOCK-009` was downgraded from `🟢` to `⚪`
because the claimed server-side `RENEW` branch does not exist. Details and
mutant evidence are in `docs/compat/review-report.md` §8.5. Batch 20 later
implemented both sides and restored `F-NAC-LOCK-009` to `🟢`; it also moved
`F-NAC-CSDK-008` to `⚪` as baseline-out drift.

**Batch 2 implemented (2026-11-10)**: `F-NAC-MAINT-008` is now `🟡` — the
protocol-neutral `agents_*` facade on `/v3/admin/ai/agents` covers
version reads, the six transitions, draft create/update/delete, labels and
scope (7 mutant-checked wiremock cases). GA bytecode inspection found a
broader server-side divergence: the 3.3.0 Java maintainer client sends
POST/PUT admin AI parameters as a **form body**, while batata's MCP/Agent
ADMIN write handlers read them from the query (and the agent draft/labels
handlers additionally require JSON bodies). That is registered separately as
`F-NAC-MAINT-010` rather than being counted as full compatibility; batata's
own Rust SDK follows the batata wire and Spring `@RequestParam` accepts query,
so the new methods work against both servers. TG-03 is closed: all 10
`BatataAiService` public methods now have direct wiremock tests in
`crates/batata-client/tests/ai_service_test.rs`. See
`docs/compat/review-report.md` §9.

**Batch 3 implemented (2026-11-10)**: `F-NAC-MAINT-007` is now `🟡`. The GA
`AiMaintainerService` delegates' **read surface** is exposed as 25 flat
`skill_*` / `prompt_*` / `agentspec_*` / `pipeline_*` methods on
`MaintainerClient`, plus Skill/Prompt/AgentSpec ZIP upload, precheck, download
and delete. GA bytecode (`nacos-maintainer-client-3.3.0.jar`) and batata's
route table agree on these GET/DELETE query endpoints and on the `file`
multipart part, so no server change was needed. Two HTTP helpers
(`get_bytes_with_query`, `post_multipart_with_query`) were added to
`batata-client`. Six wiremock cases (122 → **128**) and six killed mutants
cover paths, query shapes, multipart parts and raw-byte responses. The
POST/PUT lifecycle, typed DTOs and GA-style sub-service objects remain open,
so the row stays `🟡` rather than `🟢`. See `review-report.md` §10.

**Batch 4 implemented (2026-11-10)**: `F-NAC-MAINT-010` is now `🟡`. A source
re-read showed the original registration was too broad: the Skill/Prompt/
AgentSpec write endpoints in `crates/batata-ai/src/api/skill.rs`,
`crates/batata-ai/src/api/prompt.rs` and `crates/batata-ai/src/api/agentspec.rs`
already take `web::Form`, ZIP uploads keep identity fields in the query and the
payload in `Multipart`, and MCP create/draft already parse form-or-JSON
specifications. The real gap was 15 MCP/Agent POST/PUT handlers bound to
`web::Query` only, plus the MCP `create_draft` and MCP/Agent `labels`
parameters. `crates/batata-ai/src/api/admin_form.rs` adds `AdminParams` (query
+ urlencoded form + JSON object, query wins, multipart excluded) and the
`AdminForm<T>` extractor, wired through `crates/batata-ai/src/api/mcp.rs` and
`crates/batata-ai/src/api/agent.rs`. Eight unit tests and seven route-level
form-vs-query equivalence tests in
`crates/batata-server/tests/ai_admin_form_encoding.rs` guard both channels,
including real success paths; 11 mutants were killed. Four initial survivors
exposed weak guards (no duplicate key in the precedence test, no observable
`overwrite` parameter, and agent labels checked only the HTTP status), so those
assertions were strengthened. At the end of batch 4 the row stayed `🟡` because
`create_agent` / `update_agent` / `create_draft` / `update_draft` still required
a nested `AgentCard` JSON body while GA sends flat draft metadata form fields;
batch 5 closed that last channel (see below). See
`docs/compat/review-report.md` §11. No `--full` gate was run: the change is
limited to AI ADMIN request extraction.

**Batch 5 / server alignment audit (2026-11-10)**: the GA AI ADMIN controllers
at release commit `b64bc9118` were compared endpoint-by-endpoint with the
batata route tables. MCP (19/19), Agent (18/19), Skill (20/20), Prompt (24/24),
AgentSpec (18/19) and the legacy `/v3/admin/ai/a2a` facade (6/8) are all
mounted; Skill/Prompt/AgentSpec already use `web::Form`, so the remaining
`F-NAC-MAINT-007` write facade is a **client SDK** gap, not a server gap. Only
three server areas are genuinely missing: the GA ARD Agent model, the
`/v3/admin/ai/import` controller, and two pipeline read endpoints. They are
registered as `F-NAC-AISRV-001..003` in the new `features.md` section B.10.

**Batch 6 audit correction (2026-11-10)**: two of those three rows were false
gaps. The import controller is fully implemented (4/4) in
`crates/batata-console/src/v3/ai_import.rs` with 18 route tests and is already
tracked as `F-NAC-ADM-AI-008` — the batch 5 audit had grepped only
`crates/batata-ai`. The two "missing" pipeline reads are
`@Deprecated(forRemoval=true)` endpoints that GA gates behind
`nacos.core.api.compatibility.enabled` and answers with **410 Gone** by
default; batata deliberately does not ship them. So `F-NAC-AISRV-002` is now
`🟢`, `F-NAC-AISRV-003` is `⛔`, and `F-NAC-AISRV-001` is the only real
server-side gap. See `docs/compat/review-report.md` §13.

**Batch 7 implemented (2026-11-10)**: `F-NAC-MAINT-007` now covers the whole
GA AI ADMIN **write** surface, not just reads. A source re-read showed the
batch-3 note in `crates/batata-maintainer-client/src/client.rs` was stale:
`crates/batata-ai/src/api/{skill,prompt,agentspec}.rs` write handlers already
take `web::Form`, and MCP takes `AdminForm` / `AdminParams`, so GA's
`postForm` / `putForm` connect directly once `F-NAC-MAINT-010` is closed.
`crates/batata-maintainer-client` gained 35 ADMIN path constants and 42 flat
write methods (Skill/Prompt/AgentSpec draft + version transitions + labels /
biz-tags / scope / online-offline, four legacy prompt APIs,
`listAgentSpecAdminItems`, and MCP draft delete / labels / status / scope).
6 new wiremock cases (128 → **134**) assert exact urlencoded form field maps,
verbs and paths; 15 code mutants were killed. `getAgentSpecAdminDetail` was
confirmed to be a **false gap** already covered by `agentspec_get_detail`.
The row stays `🟡` only because typed AI resource DTOs are still unmodelled,
and some GA-only fields are forwarded but not consumed by batata's form
handlers. F-ID and status totals are unchanged. **Batch 9 correction**: the
`updateLatestLabel` half of that claim was false (GA ignores it on ADMIN);
see `docs/compat/review-report.md` §16. See §14 for the batch 7 evidence.

**Batch 8 implemented (2026-11-10)**: the `F-NAC-MAINT-007` read surface now
returns typed AI resource DTOs instead of `serde_json::Value`. Re-reading the
GA 3.3.0 maintainer-client implementations and `nacos-api` model classes found
**zero post-GA drift** in the skill / prompt / agentspec / pipeline models, so
`crates/batata-maintainer-client/src/model/ai_resource.rs` types the shared
wire fields and keeps every other field in `#[serde(flatten)] extra` (the same
convention as `model/ai.rs`). 24 DTOs and 18 typed read facades (plus 2 generic
helpers) cover Skill / Prompt / AgentSpec / Pipeline reads and ZIP upload
results; both
shared read helpers are now generic over the decoded DTO. 7 serde unit tests
and 15 compile-safe mutants guard camelCase keys, `type` aliases,
null-tolerant collections, `extra` preservation and the exact DTO chosen by
each endpoint. The row stays `🟡` because a few GA-only optional fields are
still not consumed by batata's form handlers — a **server-side** semantic
divergence, not a client SDK gap. F-ID and status totals are unchanged. See
`docs/compat/review-report.md` §15. No `--full`, commit, push or publish was
performed.

**Batch 9 audit (2026-11-10)**: a GA-source re-read of the batch 8 residual
claim found three of its four fields were over-registered. GA deliberately
ignores `updateLatestLabel`: the publish forms bind it as an "ignored" flag and
the operation services say "retained for compatibility and ignored; latest is
server-managed". `basedOnVersion` / `bizTags` are already consumed by batata's Skill/AgentSpec
draft forms and the dedicated `update_biz_tags` endpoints wherever GA binds
them. The only open server-side divergences are `commitMsg` on Skill ADMIN
`POST/PUT /skills/draft` + `POST /skills/upload` (stored by GA as
`versionDesc`) and `basedOnVersion` / `bizTags` on Prompt ADMIN
`POST /prompt/draft`. The row stays partial until those are consumed; no F-ID,
status or count changed, and no code changed. See
`docs/compat/review-report.md` §16.

**Batch 10 implemented (2026-11-10)**: both batch 9 gaps are now consumed by
the server. Skill ADMIN `POST/PUT /skills/draft` and `POST /skills/upload`
accept `commitMsg` on the form, query and multipart-query channels and store it
as the version-level description (`version_description` in
`crates/batata-ai/src/service/skill_service.rs`); the public `SkillService`
trait, its single impl, the admin and console handlers and the tests were
threaded through together. Prompt ADMIN `POST /prompt/draft` now uses
`AdminForm<PromptDraftCreateForm>` plus
`PromptOperationService::create_draft_with_options`: `basedOnVersion` forks the
stored template/variables and bumps the patch version, `bizTags` initializes a
brand-new prompt's metadata, `targetVersion` wins over batata's `version`
alias, and `commitMsg` reaches both the version description and
`PromptStorage` — closing a **false claim in §16.2**, where a declared-but-never-
forwarded field was counted as "consumed". Absent fields keep the historical
behaviour. 13 new route tests (7 in `skill_admin_routes.rs`, 6 in
`prompt_admin_routes.rs`) and **19/19 mutants killed** guard both parameter
channels, the ZIP channel, exact wire keys, error paths and the absent-field
baseline. A fresh GA re-read found three further `/skills/upload` parameters
(`targetVersion`, `uploadAction`, `autoPublishIfNew`) that GA binds and consumes
but batata does not expose, so `F-NAC-MAINT-007` **stays 🟡** at the close of
batch 10; those three params are consumed in batch 11 (below), promoting the row
to `🟢`. F-ID, status and count totals are unchanged. See
`docs/compat/review-report.md` §17. No `--full`, commit, push or publish was
performed.

**Batch 11 implemented (2026-11-10)**: `F-NAC-MAINT-007` is now `🟢`. The three
remaining GA `/skills/upload` parameters — `targetVersion`, `uploadAction`,
`autoPublishIfNew` — are consumed end to end. `SkillUploadQuery` (ADMIN) and
`ConsoleSkillUploadQuery` (console) gained the fields; `SkillService::upload_skill`
gained `target_version` / `upload_action` / `auto_publish_if_new` and mirrors GA
`doUploadSingleSkill` exactly: a blank action falls back to
`overwrite ? overwriteUploadedSkill : createUploadedSkillDraft`, an explicit
`CREATE_DRAFT` / `OVERWRITE_DRAFT` / `DELETE_DRAFT_AND_CREATE` selects the
matching branch (any other value → `PARAMETER_VALIDATE_ERROR` "Unsupported
uploadAction"), and `autoPublishIfNew` force-publishes only the first upload of a
brand-new skill (`meta == null`). The maintainer-client SDK `skill_upload_from_zip`
exposes the same wire via `AiUploadQuery` with `skip_serializing_if`, so the GA
`/upload/batch` endpoint (which binds only `namespaceId` / `overwrite` / `file`)
stays faithful and `skill_batch_upload` / `agentspec_upload_from_zip` are
unchanged. Six new route tests in `crates/batata-server/tests/skill_admin_routes.rs`
(target-version override, `OVERWRITE_DRAFT` success, `CREATE_DRAFT` rejection,
unsupported action, `autoPublishIfNew` publish / keep-draft) and **4/4
compile-safe mutants killed** guard the new branches and the absent-field
baseline. `compat_check.py`, `cargo fmt`, `git diff --check`, clippy `-D warnings`
and the route-test suite all pass. No `--full`, commit, push or publish was
performed.

**Batch 12 implemented (2026-11-11)**: `F-NAC-AISRV-001` is now `🟡` (partial). Phase A closes the GA ARD Agent model gap against Nacos 3.3.0 GA (`b64bc9118`): typed ARD DTOs (`AgentVersionDetail` / `AgentCallInterface` / `AgentProviderInfo` / `AgentVersionSummary` / `AgentSummary`) in `crates/batata-common/src/model/ai/a2a.rs`; `callInterfaces` stored in the version detail (`AgentCardDetailInfo.call_interfaces`, written by `build_detail`, read by `version_row`) and accepted on first draft via `parse_call_interfaces` → `resolve_agent_write` → `create_agent_draft(ns, &card, false, Some(cis))` (no longer fail-closed); `listAgents` / `listVersions` return GA-shaped `Page<AgentSummary>` / `Page<AgentVersionSummary>`; `AgentSummary.online_versions` surfaces the legacy `AgentCardVersionInfo.latest_published_version` so the catalog `latestVersion` resolves, and `AgentVersionSummary.status` uses the `online` / `draft` / `reviewing` lifecycle resolved via `Page.page_items`. All `batata-ai` + `batata-server` route-level callers were migrated to the new shapes (`.page_items`, no `is_latest`). `GET /runtime-endpoints` live support stays deferred to `F-NAC-CSDK-007` (needs Naming publication backend + RAD gRPC handlers), so the row is partial. Counts: B.10 `1🟢/1🟡/0⚪/1⛔` (rate 67%), Nacos Total `179🟢/5🟡/9⚪/4⛔/197` (rate 91% unchanged). `compat_check.py`, `cargo fmt` and `cargo check -p batata-ai --tests` pass; `batata-ai` lib + integration and `batata-server` route suites green. No `--full`, commit, push or publish was performed (commit/push handled separately).

**Batch 14 implemented (2026-11-11)**: `F-NAC-CSDK-003` is now `🟢`. The GA `AiService` facade and `AgentDiscoveryService` are implemented in `crates/batata-client/src/ai.rs`: `BatataAiService` exposes `mcp()` / `skill()` / `prompt()` / `agent_spec()` / `agent()` returning `Arc<...>` sub-services that share the `Arc<BatataHttpClient>`, the 10 legacy flat query methods are preserved as delegates (TG-03 `crates/batata-client/tests/ai_service_test.rs` unchanged), and `AgentAiService` implements the `AgentDiscoveryService` trait over the server's `/v3/client/ai/**` endpoints — `search_agents` (`GET /agents/search`), `discover_agent` (`GET /agents`), `subscribe_agent` (HTTP long-poll `POST /agents/watch` with the `clientId` header, fingerprint-diff notification through `AgentDiscoveryListener`, cancellable `AgentSubscription`), `register_agent_endpoints` / `deregister_agent_endpoints` (`POST` / `DELETE /agents/endpoints`, `clientId` header) and `publish_agent` (`POST /agents` with a `ClientAgentCard` mapped from the existing `AgentCardInfo`). All client DTOs are source-verified against `crates/batata-ai` handlers and the GA release commit `b64bc9118`; `AgentDiscoveryCapability` mirrors GA `AbilityStatus` and `get_agent_discovery_capability()` returns `Supported` for the HTTP transport (the BATATA server exposes `/v3/client/ai/agents/*` unconditionally over HTTP), deliberately not claiming the gRPC `radV1`/`radWatchV1` negotiation (covered by `F-NAC-CSDK-007`). 16 wire-shape unit tests + 2 mutants guard the contract; `cargo fmt`, `cargo check -p batata-client --tests` and both the lib + `ai_service_test` suites pass. Counts: B.9 `2🟢/1🟡/5⚪/0⛔` (rate 13%→25%); Nacos Total `180🟢/5🟡/8⚪/4⛔/197` → `181🟢/5🟡/7⚪/4⛔/197` (rate 91%→92%). `features.md` B.9 + Summary Total, `README.md` global table and F-ID narrative updated. See `review-report.md` §21. No `--full`, commit, push or publish was performed (commit/push handled separately).

**Batch 15 implemented (2026-11-11)**: `F-NAC-CSDK-006` is now `🟢`. `crates/batata-client/src/http.rs` now attaches a fresh v4 UUID under the `Nacos-Request-Id` header to every outgoing client HTTP request, mirroring Nacos 3.3.0 GA `RequestIdHttpClientRequestInterceptor` (which adds `HttpHeaderConsts.NACOS_REQUEST_ID` per request via an interceptor). All `request_with_retry` closures receive a per-request `request_id`, and the retry-bypassing paths (`authenticate()`, `post_json_with_headers()`, `get_bytes*` / `post_bytes` / `post_multipart*`) route through the `with_request_id()` helper. gRPC already set a UUID `request_id`, so the HTTP side is now at parity. 3 wiremock cases in `crates/batata-client/tests/request_id_test.rs` (GET / POST / JWT `authenticate()` login) assert the header is present and a valid v4 UUID; all 3 are mutant-checked (removing the header fails the test). `cargo fmt` and `cargo test -p batata-client` pass (372 lib + 2 ai + 11 tls + 25 unit + 3 request_id + 2 doctests). Counts: B.9 `3🟢/1🟡/4⚪/0⛔` (rate 25%→38%); Nacos Total `181🟢/5🟡/7⚪/4⛔/197` → `182🟢/5🟡/6⚪/4⛔/197` (rate 92% unchanged). `features.md` B.9 + Summary Total, `README.md` global table and F-ID narrative updated. See `review-report.md` §22. No `--full`, commit, push or publish was performed (commit/push handled separately).

**Batch 16 implemented (2026-11-11)**: `F-NAC-CSDK-001` is now `🟢`. GA `b64bc9118` source-verified: `NamingService.java:524,530` declare the two `NamingSelector` subscribe overloads, and `NamingSelectorWrapper.buildListenerEvent` applies the selector to the current instance list and the added/removed/modified diff buckets before the listener runs — a purely client-side filter with no server wire change. `crates/batata-client/src/naming/selector.rs` ports `NamingContext`, the `NamingSelector` trait, `DefaultNamingSelector`, `NamingSelectorFactory` (empty / healthy / cluster / IP whole-string regex / metadata all-or-any / `get_unique_cluster_string`) and `SelectorEventListener`. `crates/batata-client/src/naming/mod.rs` adds `subscribe_with_selector` + `subscribe_with_selector_default_group`, which register the wrapper and filter the returned initial snapshot through the same `filter_event` path; `crates/batata-client/src/traits.rs` adds both contract methods with default implementations, and the existing 4-arg `subscribe` is untouched. 12 tests (11 selector unit + 1 real `handle_notify_subscriber` push-dispatch path) with **4/4 compile-safe mutants killed**; `cargo fmt` and `cargo test -p batata-client` pass (384 lib + 2 ai + 3 request_id + 11 tls + 25 unit + 2 doctests). Counts: B.9 `4🟢/1🟡/3⚪/0⛔` (rate 38%→50%); Nacos Total `182🟢/5🟡/6⚪/4⛔/197` → `183🟢/5🟡/5⚪/4⛔/197` (rate 92%→93%). `features.md` B.9 + Summary Total, `README.md` global table and F-ID narrative updated. See `review-report.md` §23. No `--full`, commit, push or publish was performed (commit/push handled separately).

**Batch 17 implemented (2026-11-11)**: `F-NAC-CSDK-004` is now `🟢`. GA `b64bc9118` source-verified: `GetConfigRequest.java:61` and `ConfigQueryRequest.java:40` add the optional `localMd5`; `ConfigQueryRequestHandler.buildNotModifiedResponse()` answers `304 CONFIG_NOT_MODIFIED` with md5/contentType/lastModified but no content when the MD5 matches, `ClientWorker.queryConfigInner()` reuses the local content captured before the request (falling back to an unconditional query when none is restorable), and `DefaultChainRequestExtractor.java:71` **explicitly excludes HTTP** — the contract is gRPC-only. Batata now covers all three sides: `crates/batata-api/src/config/model.rs` adds `ConfigQueryRequest.local_md5` (wire key `localMd5`, omitted when empty so old peers see an unchanged payload) and `ConfigQueryResponse::CONFIG_NOT_MODIFIED = 304`; `crates/batata-config/src/handler/config_handler.rs` routes both the gray and formal success branches through `finalize_config_query_response`, which emits the GA-shaped 304 (`resultCode=FAIL`, `errorCode=304`, `success=false`, content cleared, metadata retained); `crates/batata-client/src/config/mod.rs` adds the `GetConfigRequest` DTO and `get_config_with_request()`, stores the authoritative server MD5 in `CacheData.server_md5`, sends `localMd5` only when `resolve_local_content` finds a restorable (non-encrypted) pair, and rebuilds the result from that retained content on 304 via `restore_not_modified`. A bounded one-shot unconditional retry handles a 304 with no retained content. `GrpcClient::request_typed_allowing` lets exactly 304 reach the caller as a decoded response without weakening the 403 reLogin path; `ConfigQueryResult.md5` now uses the server MD5 (correct for CAS and reusable as the next `local_md5`). HTTP config endpoints are deliberately untouched. 3 API serde/wire tests, 4 server tests (including an `include_str!` wiring assertion over both handler branches), 5 client tests and 1 integration payload round-trip; **13/13 compile-safe mutants killed** across all three crates — covering the MD5 equality guard, content clearing, the 304 error code, both handler call sites, bound-but-ignored `localMd5`, missing `localMd5` on the wire, and unpersisted server MD5. `cargo check --workspace --exclude batata-integration-tests --tests`, `cargo test -p batata-api -p batata-client -p batata-config` (56 / 389 lib + 41 integration / 117, 0 failed), the integration gRPC config suite and clippy on all changed files pass. Counts: B.9 `5🟢/1🟡/2⚪/0⛔` (rate 50%→63%); Nacos Total `183🟢/5🟡/5⚪/4⛔/197` → `184🟢/5🟡/4⚪/4⛔/197` (rate 93% unchanged). `features.md` B.9 + Summary Total, `README.md` global table and F-ID narrative updated. See `review-report.md` §24. No `--full`, commit, push or publish was performed (commit/push handled separately).

**Batch 18 implemented (2026-11-11)**: Consul `F-CON-AGNT-024` and
`F-CON-AGNT-025` are now `🟢`, taking Consul to **181/181 (100%)**. Both
endpoints were already wired (`crates/batata-plugin-consul/src/api/v1/agent.rs`)
but their inventory notes were inaccurate. `agent.rs:1511` (`agent_reload`)
is not a no-op: it re-schedules owned active health checks
(`reload_active_checks`), surfaces log-level reload through core `/ops/log`,
and warns about restart-only settings; a real-dispatch unit test plus a
`include_str!` wiring assertion now guard this. `agent.rs:2085`
(`update_agent_token`) previously acknowledged every request without even
binding the body. Source-verified against Consul
`agent/agent_endpoint.go:1568-1640` and `api/agent.go:540` (`api.AgentToken`),
it now decodes the PascalCase `{"Token": ...}` body (400 on a bad body),
resolves the six canonical targets plus legacy aliases (404 on unknown), and
persists the value in `AclService` via an `Arc<RwLock<HashMap>>` shared by all
clones. `authorize_request` falls back to the `default` token only when the
request carries no explicit `X-Consul-Token` / Bearer / `?token=`, and still
resolves it against the ACL store — so this endpoint cannot grant arbitrary
privileges, and behavior is unchanged until it is called. 3 new HTTP route
cases (legacy alias / unknown target / missing body), 2 reload unit cases, 2
`include_str!` wiring assertions and 4 ACL unit cases; **11/11 compile-safe
mutants killed** (whitelist alias, empty-token clearing, canonical storage
key, default fallback, explicit-token precedence, body decode, target
rejection, persistence, both reload guards, reload call site). Agent module
96%→100%, Consul 99%→100%, global `532🟢/10🟡/31⚪` → `534🟢/8🟡/31⚪`
(92%→93%); T-ID counts unchanged (401 / 1040). `features.md` Consul Agent
rows + Summary Total + Batch 18 prose, `README.md` global table and F-ID
narrative updated. See `review-report.md` §25. No `--full` gate, commit, push
or publish was performed (commit/push handled separately).

**Batch 19 implemented (2026-11-11)**: `F-NAC-CSDK-005` is now `🟢`. GA
`b64bc9118` source-verified: `OidcClientAuthServiceImpl` is the third
`AbstractClientAuthService` SPI provider; `OidcClientContext.discover()`
resolves `token_endpoint` from `/.well-known/openid-configuration`;
`OidcTokenHolder.fetchToken()` POSTs `grant_type=client_credentials` and caches
`access_token`/`expires_in` (default 300s, random `[ttl/15, ttl/10)` refresh
window); `getLoginIdentityContext()` emits **both** `Authorization: Bearer <token>`
and `accessToken`. `crates/batata-client/src/oidc.rs` ports the whole contract
and `ClientConfig` gains `oidc` / `with_oidc()` / `with_client_properties()`;
`BatataHttpClient::from_config` and `GrpcClient::from_config` both consume it,
so the dual headers reach real HTTP requests and gRPC metadata (401/403
re-auth uses `refresh()` instead of the Nacos login endpoint). The second half
of the row — `configSnapshotEnabled` — is now a real switch:
`ClientConfig::config_snapshot_enabled` (default `true`, GA property key plus
`BATATA_CONFIG_SNAPSHOT_ENABLED` env alias) flows through
`SnapshotSwitch::from_property` in both snapshot processors, and
`BatataClient::config_service()` attaches the processor with the explicit
value, cleaning persisted snapshots when disabled. The earlier inventory note
misspelled batata's type as `SnapShotSwitch`; corrected. 8 wiremock integration
cases, 17 unit/wiring cases, **20/20 compile-safe mutants killed**. Counts:
B.9 `5🟢/1🟡/2⚪` → `6🟢/1🟡/1⚪` (63%→75%), Nacos `184🟢/5🟡/4⚪/4⛔` →
`185🟢/5🟡/3⚪/4⛔/197` (93%→94%), global `534🟢/8🟡/31⚪` →
`535🟢/8🟡/30⚪` (93% unchanged); T-ID counts unchanged (401 / 1040).
See `review-report.md` §26. No `--full` gate, commit, push or publish was
performed (commit/push handled separately).

**Batch 20 implemented (2026-11-11)**: all remaining **GA 3.3.0 baseline**
client gaps are closed. (1) `F-NAC-CSDK-002` + `F-NAC-LOCK-009` ⚪→🟢: GA
`LockService.renew` / `NacosLockWatchdog` / `LockRequestHandler.RENEW` /
`AbstractAtomicLock.renew` source-verified at `b64bc9118`; `LockInstance.owner`
added to `crates/batata-api/src/remote/model.rs` with `#[serde(default)]`;
`crates/batata-core/src/handler/lock.rs` gained a `RENEW` arm, one shared
`resolve_owner()` for ACQUIRE/RELEASE/RENEW, and a `raft_renew()` producer for
the **already-existing** `RaftRequest::LockRenew` (the old note claiming "no
Raft renew request" was corrected — it was bound-but-unreachable, not absent);
`crates/batata-core/src/service/lock.rs` `renew()` handles standalone mode
without touching `lock_count`; `crates/batata-client/src/lock.rs` gained
`renew*`, a cached stable `clientId:threadId` owner, and a cancellable
`LockWatchdog` (`max(1000, min(ttl/3, 10000))`, unregister before RELEASE,
shutdown on drop). 16/16 compile-safe mutants killed. (2)
`F-NAC-MAINT-004/005/008` 🟡→🟢: a GA source re-read showed two residuals were
over-registered (24 typed DTOs landed in batch 8; GA's 7-method `a2a()` delegate
was already wrapped) and one was mis-attributed (draft lifecycle belongs to
`AgentMaintainerService`, not `A2aMaintainerService`). The real residuals are
now implemented in `crates/batata-maintainer-client`: `agent_get_with_version()`,
GA urlencoded form for `createDraft` / `updateDraft` / `updateLabels` (with
`*_json` aliases preserving the dual channel), `Page` decoding for
`agents_list_versions` (the server has returned `Page` since batch 12 — the old
note had the direction reversed), and `agents_update_agent` /
`agents_delete_agent` / `agents_get_runtime_endpoints` wrappers plus the new
`AI_AGENTS_RUNTIME_ENDPOINTS` constant. `crates/batata-server/src/api/v3/admin/ai/a2a.rs`
now forwards the already-declared `q.version` to the service, guarded by
`crates/batata-server/tests/a2a_admin_version.rs`. 11 wiremock cases assert
exact form maps/verbs/paths/query/error paths, 7 serde tests, **13/13
compile-safe mutants killed**. The live runtime-endpoint source / GA
`RuntimeEndpointSnapshot` shape remains the separate server-side
`F-NAC-AISRV-001`. (3) Drift: `F-NAC-CSDK-008` 🟡→⚪ and
`F-NAC-MAINT-009` stay baseline-out; no GA wire was changed. Counts: Nacos
`185🟢/5🟡/3⚪/4⛔` → `190🟢/1🟡/2⚪/4⛔/197` (94%→96%), global
`535🟢/8🟡/30⚪` → `540🟢/4🟡/29⚪` (93%→94%); T-ID counts unchanged
(401 / 1040). See `review-report.md` §27. No `--full` gate, commit, push,
publish, yank, archive or tag was performed.

**Batch 21 implemented (2026-11-12)**: `F-NAC-AISRV-001` 🟡→🟢, the last
server-side Nacos gap. A GA source re-read (`b64bc9118`) established the admin
`GET /runtime-endpoints` contract: flat `Result<RuntimeEndpointSnapshot>`,
`namespaceId` optional (default `public`), `agentName` + `protocol` required,
`version` optional, exactly one `RUNTIME` `endpointSets` entry carrying
`lastUpdatedTime` and GA `Endpoint` values, and a **200 empty snapshot** for a
missing agent/service. It also corrected a long-standing documentation error:
batata already has a live Naming-backed reader (`AiEndpointService`), wired in
production by `AIServices::with_persistence`; the old "no backend / deferred to
`F-NAC-CSDK-007`" claim was wrong. Implementation adds
`GaRuntimeEndpointSnapshot` plus a default empty-snapshot trait method in
`batata-common`, a range-aware optional-version reader and GA `Endpoint` mapping
in `batata-ai`, GA parameter handling in the admin handler (console wrapper
unchanged), and a typed `endpointSets` DTO in `batata-maintainer-client`. Route
tests cover the empty snapshot, live endpoints, missing protocol and the
maintainer-client decode. Nacos `190🟢/1🟡/2⚪/4⛔` →
`191🟢/0🟡/2⚪/4⛔/197` (96%→97%), global `540🟢/4🟡/29⚪` →
`541🟢/3🟡/29⚪` (94% unchanged); T-ID counts unchanged (401 / 1040). See
`review-report.md` §28. No `--full` gate, commit, push or publish was performed.

Batch 5 then made the four remaining Agent write handlers dual-wire:
`crates/batata-ai/src/api/agent.rs` (`resolve_agent_write`) decodes either batata's
nested `AgentCard` JSON or the GA flat `AgentDraftCreateForm` /
`AgentUpdateForm` parameters (query still wins), maps the overlapping fields,
preserves GA-only governance values in batata `metadata`, and rejects ARD
`callInterfaces` fail-closed. `F-NAC-MAINT-010` is now `🟢`. Six unit tests and
seven new route tests (14 total in
`crates/batata-server/tests/ai_admin_form_encoding.rs`) guard the mapping,
overwrite, validation and query precedence; **16/16 mutants killed**. These
are batata-native guards, so the 401 / 1040 T-ID counts are unchanged. See
`docs/compat/review-report.md` §12. No `--full` gate, commit, push or publish
was performed.

**Batch 6 implemented (2026-11-10)**: `create_agent_draft` now initializes
the Agent metadata row on a first draft, matching GA
`AgentOperationService.createValidatedDraft` (`b64bc9118:368-378`) and the
existing `mcp_service.rs::create_initial_draft_resource`. Before this, a first
`POST /v3/admin/ai/agents/draft` on a fresh Agent returned an internal
"agent not found" error. Three route tests in
`crates/batata-server/tests/ai_admin_form_encoding.rs` (14 → 17) cover the GA
flat form, the nested JSON wire and the persisted version index;
**9/9 code mutants killed**. `F-NAC-AISRV-001` stays `⚪` because typed ARD
DTOs, `Page` responses, RAD endpoints and GA first-draft `callInterfaces`
remain. See `docs/compat/review-report.md` §13. No `--full`, commit, push or
publish was performed.

Two earlier "gaps" were corrected on re-reading upstream source:
cross-namespace `cloneConfig` is only a `default` interface method that throws
`CLIENT_INVALID_PARAM` (`ConfigMaintainerService.java:548-560`), and
`configSnapshotEnabled` **does** exist upstream in `PropertyKeyConst.java:96`
— it is a real client-side switch gap, not an upstream-only feature.

### Post-GA develop drift (not part of the GA baseline)

The refreshed upstream HEAD `d1b97bc3e` is 11 commits past `b64bc9118`.
Four client-facing commits are recorded in `review-report.md` §8 and as
`F-NAC-MAINT-009` / `F-NAC-CSDK-008`: `publishConfig(changeMessage)` and
`ConfigHistoryDetailInfo.changeMessage` (`4a11bd06b`), A2A 1.0
`securityRequirements` on `AgentCard` / `AgentSkill` (`ff1bcc2e9`,
`7c546cfda`), and offline `AgentRequestBuilder` helpers (`a55137012`).
The ARD protocol change (#16014) touched markdown/spec files only — **zero Java
files** — so `getAgentDiscoveryCapability`, `AgentConverter` and synchronous
`Watch` are GA features, not new drift.

**Batch 20 ruling (2026-11-11)**: the 3.3.0 GA alignment target is the only
in-scope contract. `F-NAC-MAINT-009` (additive, but absent from GA) stays `⚪`;
`F-NAC-CSDK-008` was re-checked from `🟡` to `⚪` because its GA half was
already delivered in batch 1 and its remaining half is a **breaking wire
change** (`List<Map<String,List<String>>>` → `List<SecurityRequirement>` plus
`AgentSkill.securityRequirements`) that would require server DTO changes and
regress GA 3.3.0 interoperability. Both are baseline-out, not GA gaps; no GA
wire was modified. Their commit ancestry was re-verified with
`git merge-base --is-ancestor` against `b64bc9118`.

### Test-coverage debt

Registered in `review-report.md` §8 rather than as F-IDs (they are test gaps,
not feature gaps): five upstream scenario families with no batata counterpart
(`BinaryCompatibility`, `UpgradeMigration`, `RadRouting`, `JsonAdapter`,
`AgentDiscovery`); `crates/batata-maintainer-client/src/traits.rs` declares three
traits with no `impl ... for MaintainerClient` anywhere; and 14 `#[ignore]`
cases in `crates/batata-client/tests/integration_test.rs` do not count as tests
under project convention. **TG-03 is resolved** for `BatataAiService` itself:
all 10 of its public methods are exercised by
`crates/batata-client/tests/ai_service_test.rs`; the ~42 other untested
`batata-client` public methods remain open.

### Nacos 3.3.0 GA runtime validation (2026-11-10)

The GA-pinned full gate is green (see **Baseline alignment** above). It exposed
one **server-side wire change**: the 3.3.0 `nacos-maintainer-client` sends the
naming ADMIN create/update service and cluster parameters as URL query
parameters instead of a form body. batata's ADMIN handlers now accept both, so
the Java E2E suite passes on 3.3.0; the fix, its regression tests and the gate
repair are documented in `review-report.md` §7. One residual limitation is
recorded there too: nested `healthChecker` / `metadata` fields in GA cluster
query parameters are not yet deserializable from `serde_urlencoded`, and the
Java suite does not exercise them.

### Test inventory (`tests.md`)

Each protocol's `tests.md` maps **upstream API contract tests** to batata F-IDs.
A T-ID tracks whether that *specific upstream IT case* was ported; it is **not**
a coverage measurement.

batata's real compatibility evidence is the E2E matrix:
`reports/sdk/<timestamp>/results.tsv` (produced by `scripts/test.sh sdk --matrix`)
and `reports/regression/<timestamp>/report.md`. The Nacos `tests.md` keeps a
**Coverage evidence** section linking those results; neither file stores a
"Latest result" column.

- **T-ID format**: `T-<feature-id>-<NN>` (e.g. `T-NAC-CFG-012-01`)
- **Upstream source**: each T-ID references the upstream test file + method name
- **Test type**: `HTTP_API` (HTTP integration), `GRPC_API` (gRPC integration, Nacos only), `SDK_CLIENT` (SDK client API), `INTERNAL` (Mockito unit test, not portable to Rust)
- **Port status**: `⬜ not ported` (upstream IT case not copied) | `🔄 in progress` | `✅ ported` | `⏳ pending` | `⏭️ deferred` (scenario intentionally deferred; **not** a missing feature)
- **Strategy**: adapt upstream tests to point at batata server; fix batata bugs when tests fail; keep the port-status column and the Summary table in sync
- **Scope exclusions**:
  - Nacos: internal unit tests (`@RunWith(MockitoJUnitRunner.class)`) excluded
  - Consul: internal RPC tests (`agent/consul/*_test.go`) excluded; Go gRPC tests (`agent/grpc-external/*`) not ported verbatim — gRPC/8502 Connect xDS is implemented and verified via real-Envoy acceptance (§37.15/§37.19/§37.20)
  - Apollo: pure Mockito unit tests and AOP aspect tests listed as INTERNAL (not ported)

The per-module Summary tables at the bottom of `consul/tests.md` (255 cases)
and `apollo/tests.md` (382 cases) are **historical upstream estimates**; the
authoritative count is the number of T-ID data rows (251 / 388). Their totals
are not enforced by the checker.

## Status enums (grep-able; use no other markers)

### Feature status (`features.md` "Status" column)

| Enum     | Meaning                                     |
|----------|---------------------------------------------|
| 🟢 full  | Fully implemented and verified in batata    |
| 🟡 partial | Partially implemented / known gaps         |
| ⚡ in-progress | Under active development              |
| ⚪ planned | Planned, not started                       |
| ⛔ missing | Explicitly absent / won't support (with reason) |

### Bug status (reserved; `bugs.md` does not exist)

`open` | `fixing` | `done` | `regressed` — no bug inventory is maintained today.

### Test result (`tests.md` "Status" column)

`✅ pass` | `⏳ pending` | `❌ fail` | `⏭️ deferred` | `⬜ not ported` | `🔄 in progress`

## Metrics (countable via grep)

| Metric      | Definition                                  |
|-------------|---------------------------------------------|
| Total features | Number of `F-` data rows in `features.md` (table header rows excluded) |
| Implemented % | `round(100 * 🟢 / total)`; same formula for the global summary |
| Gap list       | ⚪ + ⛔ rows = todo roadmap                  |
| Test cases     | Number of `T-` **data** rows in `tests.md` (exclude `| T-ID |` headers) |
| Literal port % | Features with a ✅ in `tests.md` / 🟢+🟡 features — measures upstream test porting only, **not** compatibility coverage |
| Source anchors | 🟢 rows whose `batata impl` names an existing crate under `crates/` |

Example — count implemented features in a file:

```bash
grep -c "🟢" docs/compat/nacos/features.md
```

### Automated validation (`scripts/compat_check.py`)

Validates every `features.md` (ID format, global uniqueness, per-module
contiguous numbering, valid status enum), recomputes each file's Summary **Total**
row and the global summary in this README, verifies the per-module Summary rows
add up to that Total, checks that every Nacos `🟢` row has a resolvable
`batata impl` source anchor, rejects dangling F-ID references and dead file
links, and keeps the F-ID counts in the **Layout** block in sync with the
recomputed inventories (check 11). The status of a row is read from its own
cell, so a status marker quoted in a Notes cell cannot reclassify the row
(check 4, hardened in batch 6). Run from repo root:

```bash
python3 scripts/compat_check.py
```

Exit code 1 means the inventory has drifted from the rows — fix the docs, not
the checker.

## Maintenance conventions

1. **Feature ID** is the primary key and the single anchor for all tracking. Every feature and test carries a globally-unique ID; tests reference the feature they belong to (see **ID scheme** below).
2. New feature → add as `⚪ planned` → set `⚡` while developing → set `🟢` only after source-verifying the implementation and filling a resolvable `batata impl` anchor.
3. **Do not infer implementation status from a `⬜` T-ID.** Conversely, do not assume a `🟢` is correct because the checker passed: `Grep` + `git log -S` against upstream and `crates/` before making a claim.
4. After running `scripts/test.sh sdk --matrix`, refresh the **Coverage evidence** section of `nacos/tests.md` and this README's global summary; results live in `reports/`, never in a `tests.md` status column.
5. When a PR touches a module, review must confirm status columns, Summary rows and source anchors match reality, and re-run `scripts/compat_check.py`.
6. Record newly discovered upstream capabilities as `⚪` F-ID rows before implementing them; do not silently widen the scope of an existing `🟢` row.

---

# Global ID scheme (Feature / Test / Bug)

IDs are **globally unique, self-describing, and cross-linkable**. Feature is the master entity; tests and bugs anchor to it.

## 1. Feature ID

```
F-<PROTO>-<MODULE>-<NNN>
```

| Segment | Rule | Example |
|---------|------|---------|
| `F` | fixed prefix = Feature | |
| `PROTO` | `NAC` Nacos / `CON` Consul / `APO` Apollo / `SYS` system-level (console, auth, cluster, mesh...) | `NAC` |
| `MODULE` | module short-name (uppercase letters; shorter preferred, a few exceptions allowed) | `CFG` |
| `NNN` | 3-digit sequence, **increments within the module**, never reused on delete | `012` |

Examples: `F-NAC-CFG-012` · `F-CON-KV-003` · `F-APO-CFGSVC-001`

## 2. Test ID

```
T-<feature-id>-<NN>
```

Anchored to a feature; `NN` counts the feature's tests (01, 02, …). Example: `T-NAC-CFG-012-01`.

## 3. Bug ID

```
B-<feature-id>-<NN>
```

Same anchor; `NN` increments independently of tests. Example: `B-NAC-CFG-012-01`. Reserved for a future bug inventory; `B-...` is the stable in-repo code, the GitHub Issue number would live in the (not yet created) `bugs.md` `Issue` column.

## Relationship

```
F-NAC-CFG-012  ──┬─ T-NAC-CFG-012-01 (smoke)
                 ├─ T-NAC-CFG-012-02 (regression)
                 └─ B-NAC-CFG-012-01 (defect)
```

`grep F-NAC-CFG-012 docs/compat -r` returns implementation + all tests + all bugs for one feature.

## Global registry enforcement

- Uniqueness is defined on the **`PROTO + MODULE`** pair: the same acronym may appear under different protocols/SYS, since the full ID (e.g. `F-NAC-AUTH-001` vs `F-SYS-AUTH-<NNN>`) is always distinct.
- Module short-names are fixed in the **registry below** (one abbreviation per module → no collisions within a protocol).
- `NNN` increments within a module and tags are never reused.
- There is **no separate registration ledger**: `features.md` is the registry, and `scripts/compat_check.py` enforces ID format regex, global uniqueness, contiguous numbering, referenced `F-...` existence and legal status enums. Run it after every inventory edit.

## Module acronym registry

A module = a composable feature domain from the upstream project (not a server process). Acronyms are stable and never clash across protocols.

### Nacos (nacos)

| Acronym | Module | Notes |
|---------|--------|-------|
| `CFG` | Config | publish/query/listen config |
| `NS` | Naming | instance register/discover |
| `CORE` | Core | namespace / cluster state / ops |
| `AUTH` | Auth | users/roles/permissions/login |
| `CLUSTER` | Cluster | raft election / distro / members |
| `CONN` | SDK connection | gRPC connection setup/auth/heartbeat/TLS |
| `LOCK` | Lock | distributed lock (nacos-lock) |
| `AISDK` | AI gRPC SDK | MCP/A2A agent/prompt gRPC client |
| `CLIENT` | Client HTTP API | `v3/client/**` SDK v2 HTTP fallback |
| `CMDB` | CMDB | datacenter/region metadata |
| `ADDR` | Address | address server |
| `ISTIO` | Nacos Istio/MCP | MCP ServiceEntry port on 18848; xDS ADS on 18848 deferred |
| `K8S` | k8s-sync | Kubernetes sync |
| `PROM` | Prometheus | metrics export |
| `COP` | Copilot | Copilot (3.x) |
| `AI` | AI console | AI console surface (`v3/console/ai/**`) |
| `MCP` | AI Registry (ai-registry-adaptor) | AI registry adapter |
| `MAINT` | Maintainer | maintainer client SDK |
| `PLUG` | Plugin SPI | auth/ai/config/control/datasource/encryption/trace/visibility/environment |
| `ADM` | Admin HTTP API | `v3/admin/**` — sub-modules: `ADM-CS` (config), `ADM-NS` (naming), `ADM-CORE` (core), `ADM-AUTH` (auth), `ADM-AI` (AI), `ADM-LEGACY` (legacy/misc) |
| `OTH` | Other/exclusive | istio (DTO only)/cmdb/address/prometheus/k8s-sync/audit |

> **Nacos HTTP path families**: most `console-ui-next` calls use `v3/console/**` (config `v3/console/cs/**`, naming `v3/console/ns/**`, core/namespace/plugin `v3/console/{core,server,plugin}/**`, auth `v3/auth/**`), plus a dedicated AI console surface `v3/console/ai/**` and copilot `v3/console/copilot/**`. Admin API (`v3/admin/**`) is used by the maintainer SDK and open platform. Client API (`v3/client/**`) is the SDK v2 HTTP fallback. All three surfaces are tracked in features.md.

> **Consul surface**: external contract is HTTP `/v1/**` + **blocking queries** (`?index=&wait=` long-poll, `?stale/consistent/cached`) and headers `X-Consul-Index` / `X-Consul-ContentHash`. Agent-local registration (`/v1/agent/service/register`) syncs to catalog (`/v1/catalog/*`) and is aggregated into `/v1/health/*`. gRPC (8502, Connect xDS) is an implemented extension (CDS/EDS/LDS/RDS/ADS + L4/L7 intentions→RBAC + SDS/mTLS + true incremental Delta, all real-Envoy accepted, §37.19/§37.20); gossip remains out of core scope. ACL via `X-Consul-Token`.

### Consul (consul)

| Acronym | Module | Notes |
|---------|--------|-------|
| `AGNT` | Agent | local services/checks/register/reload/token |
| `CAT` | Catalog | service/node directory |
| `HEALTH` | Health | health queries / `passing` / state |
| `KV` | KV | get/put/list/CAS/session lock |
| `SES` | Session | session create/renew + TTL |
| `ACL` | ACL | token/policy/role/bootstrap/oidc |
| `OTH` | Status/Coord/Event/Snap/Query/Txn | misc core endpoints |
| `CFGE` | Config entry | config entries (extension) |
| `OP` | Operator | cluster ops: raft/autopilot/usage (extension) |
| `CONN` | Connect mesh | CA/intentions (extension) |
| `PEER` | Peering/Partition/Namespace | isolation (extension) |
| `CORE` | Blocking query contract | index/hash/consistency/token cross-cutting |

### Apollo (apollo)

> **Apollo surfaces**: three services in one contract — **configservice** (client fetch `/configs/...` + long-poll `/notifications/v2`, optional AccessKey HMAC signature), **adminservice** (write ops, `/apps`, `/items`, `/releases`, `/branches`, admin token whitelist), **portal** (**OpenAPI v1** `/openapi/v1/**` used by the Portal UI itself; `ConsumerToken`/session/user-token + `@PreAuthorize`). Legacy WebAPI is `@Deprecated`.

| Acronym | Module | Notes |
|---------|--------|-------|
| `CFGSVC` | ConfigService | client fetch `/configs` `/configfiles` |
| `LONGPOL` | Long polling | `/notifications/v2` (304 on timeout) |
| `META` | Metaservice | `/services/config`,`/services/admin` |
| `ADM` | AdminService | apps/clusters/namespaces |
| `ITEM` | AdminService items | items CRUD / batch |
| `RELEASE` | AdminService release | publish/rollback/history |
| `BRANCH` | AdminService gray | branches/rules |
| `ADMSVC` | AdminService misc | instances/accesskey/appnamespace/server-config |
| `PORT` | Portal OpenAPI apps | apps/envs/clusters/namespaces |
| `PITEM` | Portal items | items/diff/sync/validation |
| `PREL` | Portal releases | publish/gray/rollback/history |
| `PMISC` | Portal misc | instances/accesskey/perms/users/tokens |
| `LEGACY` | Portal legacy WebAPI | deprecated compat surface |

### System-level (SYS)

SHARED domains implemented independently of a single protocol: `CONSOLE` · `AUTH`(server) · `CLUSTER` · `MESH`(xDS/ADS via the Consul Connect path; Nacos MCP not ported) · `AI`(server) · `ENCRYPT` · `AUDIT`

## 2026-12-29 server-side upstream anchoring correction
- Compatibility baseline is **upstream server implementations**, not upstream console UIs; `batata-ui` is a downstream consumer of the batata server.
- `/v3/console/ai/a2a/list` now returns upstream 3.3.1 `Page<AgentCardVersionInfo>` (`ConsoleAgentCardVersionInfo`: flat `name/description/version/protocolVersion/iconUrl/capabilities/skills`, `latestPublishedVersion`, `versionDetails`, `registrationType`, `Page.pageItems`, default `pageSize=100`). The earlier Batch 12 note below that attributed GA `Page<AgentSummary>` to `listAgents` was anchored to the wrong endpoint: upstream `Page<AgentSummary>` belongs to `/v3/console/ai/agents/list` (`ConsoleAgentController`), while `/v3/console/ai/a2a/list` (`ConsoleA2aController`) returns `Page<AgentCardVersionInfo>`.
- Apollo `/configs/import`, `/openapi/v1/configs/import` now additionally accept upstream `multipart/form-data` ZIP (`envs`, lowercase `conflictAction=ignore|cover`, `file`); `/configs/export`, `/openapi/v1/configs/export` emit upstream ZIP; legacy `/apps/{appId}/envs/{env}/clusters/{cluster}/namespaces/{ns}/items/import|export` implement the portal file contract. Existing batata JSON `ConfigImportDTO` handlers remain on non-multipart requests so `batata-ui` keeps working.
- `POST /v3/console/ai/agentspecs/draft` now binds upstream form-urlencoded/query parameters while retaining the JSON + `agentSpecCard` extension; `/v3/console/ai/prompt/*` handlers bind query/form/JSON and `POST /draft` now forwards upstream `basedOnVersion`, `commitMsg`, `bizTags` to `PromptOperationService::create_draft_with_options`.
