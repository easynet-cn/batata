# AI / MCP Compatibility Plan (Batata vs Nacos)

Tracking document for aligning Batata's AI module with upstream Nacos.

- **Baseline**: upstream Nacos `master` @ `1b6309f5086c163a1ff9c0469fabd4494ec09093`
  (2026-09-24). Local checkout: `~/work/github/easynet-cn/nacos`. The commit is
  pinned so that future diffs are reproducible.
- **Endpoint-level mapping**: see [`api-mapping.md`](api-mapping.md)
- **Data-model mapping**: see [`model-mapping.md`](model-mapping.md)
- **Upstream architecture**: see [`architecture.md`](architecture.md)
- **Goal**: full capability parity, not just endpoint parity
- **Order**: architecture and core first; HTTP API is the surface, not the starting point
- **Rule**: mirror the upstream implementation logic. Adding a route that returns the
  right status code is not "done" — behaviour, validation, versioning and lifecycle
  semantics must match upstream.

---

## 1. Reference locations

| Concern | Upstream Nacos | Batata |
|---|---|---|
| AI module root | `nacos/ai/src/main/java/com/alibaba/nacos/ai/` | `crates/batata-ai/` |
| HTTP controllers | `ai/.../ai/controller/` (15 controllers) | `crates/batata-ai/src/api/`, `crates/batata-server/src/api/v3/admin/ai/`, `crates/batata-console/src/v3/ai_*` |
| Request/response forms | `ai/.../ai/form/` (91 files) | `crates/batata-ai/src/model/`, per-module structs |
| Service layer | `ai/.../ai/service/` (199 files) | `crates/batata-ai/src/service/` |
| Index / search | `ai/.../ai/index/`, `ai/.../ai/service/search/` | `crates/batata-ai/src/service/mcp_index.rs` |
| Importers | `ai/.../ai/form/importer/`, `service/McpServerImportService.java` | `crates/batata-console/src/v3/ai_import.rs` |
| Prompt / copilot | `ai/.../ai/service/prompt/` | `crates/batata-ai/src/service/prompt/`, `crates/batata-copilot/` |

---

## 2. Architecture comparison

### Upstream Nacos AI layering

```
controller  (Admin* / *Client* split: management vs. runtime/SDK access)
    |
service     a2a/  agent/  agentspecs/  mcp/  pipeline/  prompt/  skills/
            repository/  resource/  runtime/  search/  trace/  visibility/
    |
index / storage   (config-module reuse + search index)
```

Distinguishing traits:

- **Admin vs Client controllers** are separate: `McpAdminController` (management)
  and `McpClientController` (runtime discovery) expose different contracts.
- **Draft lifecycle** is a first-class concept:
  `draft (POST/PUT/DELETE) -> submit -> publish -> force-publish / redraft ->
  online / offline`, with `versions`, `version`, `version/meta`, `labels`,
  `biz-tags`, `scope` and `status`.
- **Cross-cutting layers** that Batata does not yet have as distinct modules:
  `repository/`, `runtime/`, `search/`, `trace/`, `visibility/`.
- **External resource import** is a built-in capability
  (`AiResourceImportAdminController`, importer forms, `McpServerImportService`)
  covering sources such as the official MCP registry, `skills.sh` and
  well-known endpoints.

### Batata layering (current)

```
api/         a2a.rs  agent_client.rs  agentspec.rs  mcp.rs  pipeline.rs
             prompt.rs  skill.rs  skills_registry.rs
service/     a2a_service  agentspec_service  endpoint_service  mcp_client
             mcp_index  mcp_service  pipeline_service  skill_service
             prompt/  traits  constants
registry/    a2a.rs  mcp.rs  mcp_registry.rs
model/       mod.rs
```

**Storage per domain** (verified 2026-09-26):

| Domain | Storage in Batata | On the upstream `ai_resource*` path? |
|---|---|---|
| Skill | `ai_resource` + `ai_resource_version` (`skill_service.rs`) | ✅ yes |
| AgentSpec | `ai_resource` + `ai_resource_version` (`agentspec_service.rs`) | ✅ yes |
| MCP | `ai_resource` + `ai_resource_version` (`mcp_service.rs`) | ✅ migrated 2026-09-27 |
| A2A | `ai_resource` + `ai_resource_version` (`a2a_service.rs`) | ✅ migrated 2026-09-27 |

All four AI domains now use the `ai_resource*` path; the config-backed storage
is gone.

**Resource row layout** (aligned with upstream `AiResource` + MCP specifics):

| Column | Payload |
|---|---|
| `version_info` | shared `ResourceVersionInfo` — `editingVersion`, `reviewingVersion`, `onlineCnt`, `labels`. The latest published version is the server-managed `latest` label, not a dedicated field. |
| `ext` | `McpResourceExt` for MCP — `schemaVersion`, `mcpId` (upstream keeps the MCP id here, not in `version_info`). |

`McpServerVersionInfo` is **not** the storage format; upstream only uses it as a
response/compat model. Batata previously stored it, which made `labels`,
`editingVersion`, `reviewingVersion` and `onlineCount` unrepresentable — this has
been corrected. Latest selection follows upstream
`chooseLatest(onlineVersions, preferredLatest, currentLatest)`: the version being
published wins, else the existing label while still online, else the highest
remaining online version.

> Caution (bitten twice, keep it): rewriting a service file wholesale silently
> drops things that `cargo check -p batata-ai` does **not** catch.
> - A2A: lost `impl A2aAgentService for A2aServerOperationService` + unit tests
>   — only surfaced when compiling `batata-server`.
> - MCP: lost the module-level `fn default_mcp_protocol()` (a plain top-level
>   `fn`, invisible to greps for `impl`/`pub fn`).
>
> Before replacing a service file, diff it for: trait impls, `#[cfg(test)]`
> blocks, and **plain module-level helper functions**. Always finish with
> `cargo check -p batata-server`.

Batata already implements the draft lifecycle for **Skill** and **AgentSpec**
(`draft` POST/PUT/DELETE, `submit`, `publish`, `labels`, `biz-tags`, `online`,
`offline`, `scope`, `upload`, `search`, `version`, `version/download`).

Batata also has capabilities that are easy to overlook:

- Well-known registry endpoints (`.well-known/skills/index.json`, `SKILL.md`,
  `agent-skills/...`) in `api/skills_registry.rs`
- Agent client endpoints (`search`, `endpoints` POST/DELETE,
  `endpoints/heartbeat`) in `api/agent_client.rs`
- AI resource import routed via `crates/batata-console/src/v3/ai_import.rs`
- `batata-copilot` for prompt debugging/optimisation and skill generation

---

## 3. Domain / API matrix

Legend: ✅ implemented · ⚠️ partial · ❌ missing · ➕ Batata-only

Counts are admin / client / console endpoints; the per-endpoint tables live in
[`api-mapping.md`](api-mapping.md#10-summary-counts), which is the source of
truth for this section.

| Domain | Upstream controllers | Batata | Status |
|---|---|---|---|
| MCP management | `McpAdminController` (19) | `batata-ai/src/api/mcp.rs` (19/19) | ✅ |
| MCP console | `ConsoleMcpController` (22) | `console/src/v3/ai_mcp.rs` (22/22 + 2 extras) | ✅ |
| **MCP runtime / client** | `McpClientController` (6) | — | ❌ **largest remaining gap** |
| A2A | `A2aAdminController` (6), `ConsoleA2aController` (6) | `admin/ai/a2a.rs` (6 + 2), `console/v3/ai_a2a.rs` (6 + 3) | ✅ |
| Agent (entity) | `AgentAdminController` (18), `AgentClientController` (7), `ConsoleAgentController` (18) | `api/agent.rs` (16), `api/agent_client.rs` (5), `console/v3/ai_agent.rs` (10) | ⚠️ client closest; admin 2 and console 8 missing |
| AgentSpec | `AgentSpecAdminController` (18), Client (2), `ConsoleAgentSpecController` (17) | `api/agentspec.rs` + console (18 / 2 / 17 + 1 download) | ✅ |
| Skill | `SkillAdminController` (20), Client (2), `ConsoleSkillController` (20) | `api/skill.rs` + console (20 / 2 / 20) | ✅ |
| Prompt | `PromptAdminController` (24), Client (2), `ConsolePromptController` (18) | `api/prompt.rs` + console (23 / 2 / 18) | ⚠️ admin `/version` missing |
| Pipeline | `PipelineAdminController` (4), `ConsolePipelineController` (4) | `api/pipeline.rs` + console (2 / — / 2) | ⚠️ `/{pipelineId}` and bare `GET` |
| Resource import | `AiResourceImportAdminController` (4), `ConsoleAiResourceImportController` (4) | `console/src/v3/ai_import.rs`, mounted twice | ✅ (skill-source fetchers ❌) |
| Resource search | `AiResourceSearchClientController` (1) | `api/search.rs` | ✅ |
| Capability discovery | `AiCapabilityClientController` (1) | `api/capability.rs` | ✅ |
| Copilot | `ConsoleCopilotController` (4) + `ConsoleCopilotConfigController` (2) | `batata-copilot` (6) | ✅ |
| Trace | `service/trace/` | `batata_common::ai_trace` (JSON-line events) | ✅ as logging, not a table |
| Visibility | `service/visibility/`, `VisibilityHelper` | `batata_visibility` over `ai_resource.scope`/`owner` | ✅ |
| Repository abstraction | `service/repository/` | `batata-ai/src/repository/` | ✅ |
| Search index | `service/search/` | `search/` (projection, scheduling, consumer) + `service/mcp_index.rs` | ✅ |
| RAD runtime | `service/runtime/` | `endpoint_service.rs`, `version_range.rs`, `publication_gate.rs` | ⚠️ different shape |
| MCP Registry OpenAPI | — | `registry/mcp_registry.rs` (`/v0/servers`, own port) | ➕ |
| Skills registry | — | `api/skills_registry.rs` (`.well-known/skills`, `agent-skills`) | ➕ |

Two things earlier revisions of this table got wrong, both now corrected in the
mapping as well:

- `/v3/ai/mcp/servers` was listed as a live Batata surface. It is implemented in
  `registry/mcp.rs` but **never mounted** — see
  [api-mapping §11](api-mapping.md#11-implemented-but-not-served).
- Capability discovery, resource search, visibility, trace and the repository
  abstraction were marked "not found". They exist; only the *directory names*
  differ from upstream's.

---

## 4. Phased task list

### Phase 0 — Baseline and inventory (read-only)

- [x] Locate upstream AI module and Batata AI crates
- [x] Extract upstream controller/method inventory
- [x] Extract Batata AI route inventory
- [x] Confirm upstream Nacos commit/tag used as the baseline
- [x] Produce a per-endpoint diff table → [`api-mapping.md`](api-mapping.md)
- [x] Produce a data-model field diff → [`model-mapping.md`](model-mapping.md)
- [x] Record current test coverage for AI in Batata — see
      [§ Test coverage](#test-coverage)

### Phase 1 — Core architecture

Goal: introduce the upstream layering before adding endpoints.

- [x] Add the three missing upstream tables (`ai_resource_search_document`,
      `ai_resource_search_chunk`, `ai_resource_task`) — migration `m20260412_000014`
- [x] SeaORM entities for the three new tables in
      `batata-persistence/src/entity/` (registered in `entity/mod.rs` and
      `entity/prelude.rs`)
- [x] `repository/` facade in `batata-ai/src/repository/` — wraps
      `PersistenceService` and holds the upstream value vocabularies
      (resource types, meta/version status, scope, search and task constants)
      > Note: `AiResourcePersistence` with SQL, embedded and distributed
      implementations **already existed** but had no callers. The facade is the
      intended entry point for AI services, so they stop scattering raw strings.
- [x] Persistence operations for the three new tables in `batata-persistence`
      (`search_document_*`, `search_chunk_*`, `task_*`) — behaviour-tested on
      live MySQL 8.4 and PostgreSQL 18.
      Implemented for **all three** backends: SQL (behaviour-tested on live
      MySQL 8.4 and PostgreSQL 18), embedded and distributed (RocksDB column
      families `batata_ai_resource_search_document` / `_search_chunk` /
      `_task`; covered by an embedded unit test).
      > The trait default still returns an explicit "not supported by this
      storage backend" error, as a safety net for any backend added later that
      forgets to implement the index.
- [x] `runtime/` layer — **the dependency is not the blocker; the work simply
      was not done.** Correction to an earlier note that called this blocked:
      Batata does have the foundation it was said to lack —
      `EphemeralClientOperationService` (DashMap + Distro) for Naming ephemeral
      registrations, and `batata-ai`'s `AiEndpointService`, which already
      registers MCP and A2A endpoints in Naming and is constructed in
      `AIServices::with_persistence`.
      **Now implemented.** The client-facing RAD contract was already partly
      there — `POST/DELETE /endpoints` and `PUT /endpoints/heartbeat` register
      agent runtime endpoints as Naming ephemeral instances through
      `AiEndpointService`. What was missing was `RuntimeVersionRangeSupport`:
      `GET /v3/client/ai/agents` (discover) accepted only an *exact* version.
      It now resolves constraints — `latest`, `1.2.x`, `1.x` and `^1.2.0` —
      against the published versions, via
      `batata-ai/src/service/version_range.rs` (9 unit tests).
      The capability declaration now reports `radV1: true`.
      Coverage note: the range resolution used to be unit-tested only, because
      `AiEndpointService` wants a `NamingServiceProvider` and that trait has 47
      methods. It turned out no stub is needed — `batata_naming::NamingService`
      is a plain in-memory structure, so
      `crates/batata-server/tests/agent_client_routes.rs` drives all five
      client endpoints end to end (9 tests).
- [x] `AgentRuntimePublicationCapacityGate` — upstream caps how many endpoints
      one publisher may register. Implemented in
      `batata-ai/src/service/publication_gate.rs` and wired into
      `POST/DELETE /v3/client/ai/agents/endpoints`, admitted under the
      `clientId` header (upstream's `HTTP_CLIENT_ID_HEADER`). A client at the
      cap is rejected with HTTP 503 carrying business code 50103, matching
      upstream's `NacosException.OVER_THRESHOLD` +
      `ErrorCode.AGENT_ENDPOINT_PUBLICATION_OVER_LIMIT`.
      **Two deliberate deltas, both from Batata having no client-lifecycle
      store:**
      - Upstream counts the *physical* entries its Naming `Client` owns plus a
        logical reservation map. Batata's
        `NamingServiceProvider::register_instance` carries no publisher
        identity, so only the logical reservation half is tracked
        (`registerLogical`/`deregisterLogical` semantics). The count is
        therefore per-process and resets on restart.
      - Upstream's `validateStatefulHeaders` makes `clientId` mandatory on
        register; Batata keeps it optional, admitting an unattributable batch
        the same way upstream's `client == null` branch does.
      Config: `batata.ai.rad.max_publications_per_client` (upstream spells it
      `nacos.ai.rad.capacity.publication.max-publications-per-client`), default
      100 — the same default as upstream.
- [x] **`AgentClientController` deviations found while route-testing it —
      closed.** Three were listed; all three are now ports rather than
      deltas, each pinned by a test.
      - *`DELETE /endpoints` could not reach an unpublished runtime version.*
        Upstream's `AgentHttpClientLifecycleService#deregister` drops whatever
        **that client** published, keyed by `clientId`. Batata's Naming path
        carries no publisher identity, so the client's own *reservations* are
        now consulted alongside the catalog: `deregister_agent_publication`
        unions `list_versions` with
        `AgentRuntimePublicationCapacityGate::owned_versions`, which is the
        only record of a version registered through `POST /endpoints` that was
        never published. The catalog half is still needed because the
        reservation map is in-process and does not survive a restart.
        (`deregister_reaches_a_runtime_version_that_was_never_published`.)
      - *`GET /` required `version`.* It now resolves the `latest` label and
        404s only when the agent carries none, which is what
        `AgentDiscoveryApplicationService#resolveVersion` does and what the
        gRPC discovery path in `handler/ai_handler.rs` already did.
        (`discover_without_a_version_resolves_the_latest_label`, plus the
        404 counterpart.)
      - *Wire format.* `POST /endpoints` now reads upstream's form
        (`namespaceId`, `agentName`, `runtimeVersion`, `versionRange`,
        `protocol`, `endpoints` as a JSON string) as well as Batata's JSON
        body, decided by content type the way `api/mcp.rs` already does. An
        upstream `Endpoint` is a `uri`, so a host and port are parsed out of
        it; `address` + `port` are still accepted.
      `versionRange` is also applied rather than merely accepted: it is stored
      as instance metadata and `get_agent_endpoints_for_version` serves a
      batch whose advertised range covers the requested version — upstream's
      `RuntimeVersionBinding` filtering
      (`AgentRuntimeRegistryService#loadSnapshotItems`). The range grammar is
      Batata's own (`1.x`, `^1.2.0`), not upstream's Maven-style `[1.0,2.0)`.
      (`a_registered_version_range_serves_a_concrete_version_in_it`.)
- [x] **MCP admin moved onto the `ai_resource` service.** `api/v3/admin/ai/route.rs`
      mounted a legacy shim backed by the in-memory `McpServerRegistry`, which
      exposed ~5 endpoints; it now mounts `batata_ai::mcp_admin_routes()`, which
      exposes all 19 upstream endpoints backed by the same service the console
      uses. The SDK encoding is preserved: create and update still take
      `serverSpecification` / `toolSpecification` as JSON *strings* in a form
      body (upstream `McpDetailForm`). The legacy shim file was deleted.
      Covered by `tests/mcp_admin_routes.rs` (7 tests, both engines): the SDK
      form encoding, a malformed specification, the draft → submit → publish
      walk, force-publish proving the review gate is what separates it from
      publish, redraft, labels/status/scope, and the version endpoints.
      The tests create the server first, but that is not a prerequisite:
      upstream `McpLifecycleOperationService.createMcpServerDraft` inserts the
      resource directory when `findMeta` returns null, and Batata now does the
      same (see the 2026-11-06 note below).
- [x] **Agent console `GET /runtime-endpoints`.** nacos pins this one: its
      `console-ui-next/src/api/__tests__/agent-console-source-contract.test.ts`
      asserts the next console exposes `getRuntimeEndpoints` against
      `${BASE}/runtime-endpoints`, and that `/v3/console/ai/a2a` appears only in
      the **legacy** console. Batata was missing it.
      Runtime endpoints live in Naming, so `A2aServerOperationService` gained an
      injectable `AiEndpointService` (`with_endpoint_service`, keeping `new()`
      intact). With no endpoint backend the read **fails** rather than returning
      an empty snapshot, which would be indistinguishable from an agent with no
      endpoints.
- [~] **`batata-ui` is aligned to the legacy console, not the next one.** The
      backend follows `console-ui-next`; the UI was written against
      `console-ui`. Known deviations, all on the UI side:
      - Agent uses `/v3/console/ai/a2a` (legacy) instead of `/ai/agents`.
      - `POST /ai/mcp/openapi/import` and `/openapi/validate` — present in
        neither nacos UI nor Batata; the real endpoints are
        `/ai/mcp/import/execute` and `/import/validate`.
      - `GET/PUT /ai/prompt/metadata`, `GET /ai/prompt/detail`,
        `PUT /ai/prompt/label` — present in neither; the real ones are
        `/ai/prompt/governance` (or base GET), `/ai/prompt/version` and
        `/ai/prompt/labels`. A PUT of prompt metadata is `/description` plus
        `/biz-tags` upstream.
      The UI's axios instance has only `/v3/console` and `/v3/auth`, so those
      five calls currently 404. They are live: `McpListView`,
      `PromptDetailView` and `PromptEditorView` use them. Per the 2026-12-28
      decision, batata keeps parity with Nacos 3.3.1 GA (which exposes these
      five only under `/v3/admin/ai/prompt`), so the server does **not** add
      forward-looking console aliases; the UI side owns the cleanup.
- [~] **Known contract deltas kept as-is (2026-12-28 review).**
      - `POST /v3/console/core/cluster/server/leave`: called by
        `ClusterListView.vue` and upstream `console-ui-next`, but absent in
        Nacos 3.3.1 GA and batata; tracked as 🟡 `F-NAC-CORE-005`.
      - `/register`: initializes the `batata` admin user via
        `/v3/auth/user/admin` instead of upstream's `nacos` user (UI aliases
        it).
      - Agent `callInterfaces`: parsed and stored in the version definition
        rather than `AgentCard`; `runtime-endpoints` is aligned.
      - `GET /v3/console/cs/config/export2` is implemented with numeric `ids`
        filtering on all backends. RocksDB/embedded persists stable numeric
        config IDs in `CF_CONFIG_ID` (reversible index written atomically with
        each config publish, backfilled on startup), so `export2?ids=`,
        `DELETE .../batch?ids=` and `clone.cfgId` no longer require SQL.
- [x] **Fixed: Skill, AgentSpec and Pipeline routes never worked at runtime.**
      `AIServices::with_persistence` left `skill_service`, `agentspec_service`
      and `pipeline_service` as `None`, so their `web::Data` was never
      registered and actix failed every request before it reached a handler.
      Route tests missed it because they construct their own services — a
      reminder that a passing route test says nothing about wiring.
- [x] **Ported upstream pipeline invariants.** From
      `PipelineExecutionStatusTest` and
      `PipelineExecutionStatusConsistencyTest`: an execution is `APPROVED`
      exactly when every node passed. The port walks all node combinations up
      to three nodes rather than the few upstream enumerates by hand.
      Also from `PipelineNodeResultRoundTripTest`: a node result survives JSON
      with its optional fields intact — including the ones upstream sends as
      null, which must stay absent rather than be invented on the way back.
- [x] Prompt admin `governance` and `version/download` are covered by
      `tests/prompt_admin_routes.rs`: both are reachable, the download body
      carries the template, and both 404 for an unknown prompt instead of
      returning a document that looks like a match.
- [x] `visibility/` layer via `ai_resource.scope` / `owner` — **done for all
      four domains** (MCP 14, Skill 32, AgentSpec 32, A2A 13 `batata_visibility`
      call sites). MCP is the documented reference case:
      `list_mcp_servers` and `get_mcp_server_detail` now take a `user`
      identity and consult `batata_visibility`; a resource the caller may not
      read is excluded from the list (and from `total_count`) or rejected on
      detail reads. `McpServerIndexData` carries `scope` / `owner`, populated
      on `refresh()`, on create (private) and on `PUT /scope`.

      Two real bugs were found and fixed while implementing this:
      1. `McpServerIndex::search_by_name` returned early from the name filter,
         which **skipped the visibility predicate entirely** whenever a name
         was supplied.
      2. `update_mcp_server_scope` updated the database but not the cached
         index, so a scope change had no effect until the next full refresh.

      Covered by `crates/batata-ai/tests/mcp_visibility.rs` (3 tests on both
      engines). That file is a **separate test binary** on purpose:
      `VisibilityPluginManager` is a process-global singleton and
      `with_visibility` only registers when none exists, so a shared binary
      would leave auth disabled and nothing would be filtered.

      gRPC (`ai_handler.rs`) passes `None` — no end-user identity is available
      there, so visibility is not enforced on that internal path.
- [x] **A2A** visibility — `list_agents` and `get_agent_card` now take a `user`
      identity. A2A's list already queried persistence through
      `AiResourceListFilter`, so the scope/owner predicate is applied **by the
      query** and shrinks `total_count` correctly — unlike MCP it has no
      in-memory index to keep in sync. Covered by
      `crates/batata-ai/tests/a2a_visibility.rs` (2 tests on both engines).

All four AI domains (MCP, A2A, Skill, AgentSpec) now enforce `ai_resource`
visibility. gRPC (`ai_handler.rs`) and the internal agent client pass `None`,
so visibility is **not** enforced on those internal paths — deliberate, since
they carry no end-user identity.
- [x] `trace/` layer — **JSON-line trace events, not a table** (`architecture.md`
      §6). `batata_common::ai_trace` mirrors upstream `AiResourceTraceService`
      (`@since 3.2.1`): 27 `OP_*` constants, `SUCCESS`/`FAILURE`/`SKIPPED`, and
      a JSON line per event logged at INFO under
      `com.alibaba.nacos.ai.resource.trace` so existing ELK/Loki pipelines keep
      working. Blank fields become `-`; blank `version` / `ext` are omitted.

      Wired into all twelve MCP write endpoints (draft create/update/delete,
      submit, publish, force-publish, redraft, online, offline, labels, status
      → `ENABLE`/`DISABLE`, scope). Emission happens in the **console
      handlers**, not inside `batata-ai`, because the operator and client IP
      are only known at the HTTP layer — and `batata-console` does not depend
      on `batata-ai`, hence the module lives in `batata-common`.

      Resource type per domain, taken from upstream (not invented):
      `skill`, `mcp`, `agentspec`, `prompt`, and **`a2a`** — note upstream
      `LegacyA2aOperationService` emits `"a2a"` on trace records even though the
      stored resource type is `agent`. Both constants exist; tracing uses
      `RESOURCE_TYPE_A2A`.

      Wiring status:

      | Domain | Resource type | Traced |
      |---|---|---|
      | MCP | `mcp` | 12/12 write endpoints |
      | Skill | `skill` | 12/12 |
      | AgentSpec | `agentspec` | 12/12 |
      | A2A | `a2a` | register, update, delete |

      Every write endpoint emits one record on success and one on failure
      (error message in `ext`).

      > Not traced: read endpoints (upstream only traces writes), the A2A
      > batch-register endpoint, and gRPC / internal client paths.
- [x] `search/` layer — **projection, scheduling and consumer all done.**

      Implemented (mirrors `AiResourceIndexMaintenanceService` and
      `AiResourceIndexServiceImpl.rebuildAiResource`):
      - `search/mod.rs`: deterministic projection — one document plus chunks
        (`description`, `capability`, `tag`, `metadata_io`, `metadata_risk`,
        `not_for`, and `mcp_content` for source texts).
        `canonical_text` is the lowercased `type + displayName + chunkType +
        text` join; `chunk_hash` covers the resource key, chunk type and
        canonical text; `source_digest` covers every field that would change
        the projection, so an unchanged rebuild is skipped.
      - `search/task.rs`: task key is SHA-256 of
        `search_index \n namespace \n type \n name`, so re-scheduling updates
        the existing row instead of queueing a duplicate. Statuses
        `pending` / `processing` / `completed`.
      - `search/service.rs`: `schedule()` and `rebuild_mcp_version()`, the
        latter returning `false` when the stored digest already matches.
      - Publishing (and force-publishing) an MCP version now schedules a
        `base_index` task. Scheduling failures are logged, not propagated —
        indexing is asynchronous upstream.

      Covered by `crates/batata-ai/tests/mcp_search_index.rs` (both engines)
      plus 15 unit tests.

      > Deviations: digests use SHA-256 rather than upstream MD5 (they are only
      > compared against themselves, and 64 hex chars still fit `varchar(64)`).
      >
      - `search/consumer.rs`: `consume_once()` polls due tasks (batch 100),
        skips completed ones, claims with a 60s lease, runs `base_index`, then
        completes / removes / retries. Retry backoff is
        `min(300, 5 << min(retry_count, 6))` seconds, matching upstream.
        Removal (not retry) is used when the resource is gone.
        `rebuild_latest_mcp` also prunes documents left by superseded
        versions, so only the latest version stays indexed.

        The lease is renewed every 20s while a stage runs (upstream's
        `TaskLease`), and renewed once more before the outcome is recorded: a
        worker whose lease lapsed meanwhile discards its result instead of
        writing over its successor's task.

      Covered by `crates/batata-ai/tests/mcp_search_index.rs` — 5 tests on
      both engines covering schedule→rebuild→skip, publish→consume→complete
      →skip, removal for a missing resource, and two concurrent consumers
      against one task — plus 17 unit tests.

      > The claim is exclusive across nodes: see the note under
      > `ai_resource*` below.
      >
      Wired into server startup: `start_ai_search_index_consumer` in
      `builder/app_builder.rs` spawns a poll loop every
      `DEFAULT_INTERVAL_SECONDS` (5s, matching the upstream default), with
      `MissedTickBehavior::Skip` and errors logged rather than fatal. It is
      skipped when there is no local persistence.

      - `search/query.rs`: keyword search. Mirrors upstream recall → rank →
        paginate, minus the vector channel (with no pgvector, keyword hits are
        the ranking, which is what upstream `recallWithMaxScore` degenerates
        to). `search_chunk_search` uses the upstream CASE scoring: 1.0 for a
        `canonical_text` match, 0.8 for `chunk_text`, 0.4 otherwise, ordered by
        score desc. Hits collapse per resource keeping the best score, ties
        break by name so paging is stable.

        Two dialect details worth remembering: PostgreSQL numbers placeholders
        (`$1`) while MySQL uses `?`, so the SQL builds them per backend; and a
        bare `CASE` yields `DECIMAL` on MySQL, which does not decode into `f64`,
        hence the explicit cast to `DOUBLE` / `DOUBLE PRECISION`.

      Covered by `crates/batata-ai/tests/mcp_search_index.rs` — 4 tests on both
      engines (schedule→rebuild→skip, publish→consume→complete→skip, removal
      for a missing resource, keyword search with ranking and pagination) —
      plus 21 unit tests.

      - **HTTP endpoint**: `GET /v3/console/ai/mcp/search?namespaceId=&query=&pageNo=&pageSize=`.
        Validates that `query` is present and within upstream's 1024-char
        limit, and clamps `pageSize` to upstream's max of 100. Upstream's
        equivalent is `GET /v3/client/ai/resources/search` (`@Since 3.3.0`,
        cursor-based); this console variant is MCP-scoped and page-numbered.

        The hit type (`AiResourceSearchHit`) lives in `batata-common` because
        `batata-console` cannot depend on `batata-ai` — same constraint that
        put `ai_trace` there. It is exposed through the existing
        `McpServerService` trait, so `McpServerRegistry` returns its usual
        explicit "not supported" error.

      Covered by `crates/batata-ai/tests/mcp_search_index.rs` (4 tests) and
      `crates/batata-server/tests/mcp_console_routes.rs` (15 tests), both on
      both engines, plus 21 unit tests.

      > Still missing: the `llm_enhancement` stage and vector/embedding
      > storage. The consumer loop runs on **every** node, which is safe
      > because the claim is exclusive and because the projection is
      > idempotent (keyed by `source_digest`); the most a node can do is
      > pick up work another node has abandoned.

## Backend coverage (standalone vs cluster)

**Upstream and Batata differ fundamentally here, and it changes what
"supported" means.**

Nacos standalone runs on **Derby** — an embedded *SQL* database. So every
JDBC-based feature, including the `ai_resource_search_*` tables, works in
standalone. Batata has no embedded SQL engine; its embedded store is RocksDB
(key/value).

Batata's four combinations:

| Storage backend | Topology | Persistence | AI search index |
|---|---|---|---|
| `ExternalDb` | `Standalone` | SQL (shared DB) | ✅ full |
| `ExternalDb` | `Cluster` | SQL (+ RocksDB for some state) | ✅ full |
| `Embedded` | `Standalone` | RocksDB | ✅ full |
| `Embedded` | `Cluster` | RocksDB + Raft | ✅ full |

All three persistence backends (`sql`, `embedded`, `distributed`) implement the
search document / chunk / task operations. The RocksDB column families
(`CF_AI_RESOURCE_SEARCH_DOCUMENT`, `..._CHUNK`, `..._TASK`) already existed in
`batata-consistency`, so no new CFs were needed.

Keyword search is the one operation with two implementations, because RocksDB
has no `LIKE`:

- `sql/ai_resource.rs` — one SQL statement with a `CASE` for scoring.
- `search_util::keyword_hits` — the same scoring rules applied in memory, used
  by both `embedded` and `distributed` so the two paths cannot drift.

    Verified end to end on RocksDB by
    `crates/batata-ai/tests/mcp_search_embedded.rs` (no external database
    needed — it opens RocksDB in a temp dir with just the five AI column
    families): publish → schedule → consume → keyword search.

> Known gaps per mode:
> - **Embedded/Standalone**: verified working, but keyword search scans and
>   matches in memory, so it is O(chunks in namespace) rather than
>   index-backed. Fine at current scale; it will not scale like the SQL path. A
>   term index would be needed if the chunk count grows.
> - **Embedded/Cluster**: writes are replicated. AI resources, the search index
>   and the index tasks live in column families of the Raft state machine, and
>   every mutation goes through consensus as `RaftRequest::AiWrite` (ID
>   allocation as `AiAllocateIds`, so two nodes cannot hand out the same ID).
>   Two suites cover it: `ai_search_distributed.rs` drives the operations on a
>   one-node cluster, and `ai_resource_replication.rs` runs a real two-node
>   cluster and asserts a resource written through the follower is readable on
>   the leader and vice versa, that deletes travel, that chunk replacement
>   arrives as a whole batch, and that both nodes serve the same resource list.
>   **The index-task claim is exclusive across nodes**: the comparison is
>   evaluated during the Raft apply (`AiWriteOp::PutIfUnchanged`), so two nodes
>   that both see the same due task and both propose a claim are ordered and the
  >   loser writes nothing — `two_nodes_cannot_both_claim_one_index_task` pins it
  >   down. This mirrors upstream, which also relies on the claim's
  >   compare-and-set rather than on electing a consumer leader. Lease renewal
  >   is replicated the same way, so every node compares against the expiry the
  >   owner pushed forward; and a lease that has already lapsed cannot be
  >   renewed back, even by the worker that used to hold it
  >   (`a_renewed_lease_replicates_and_a_lapsed_one_cannot_be_renewed`).
> - **Embedding computation: done.** `search::embedding` ports upstream's
>   default `HashingAiResourceEmbeddingService` — model id
>   `nacos-local-hashing-embedding-v1`, 384 dims, CRC32 bucket hashing with
>   parity sign, L2-normalized. It needs no model, no network and no pgvector,
>   so it is unit-tested outright (14 tests). CRC32 is implemented locally
>   (no new dependency) and pinned to the standard check value
>   `crc32("123456789") == 0xCBF43926`.
>
>   **Embedding storage: still not implemented.** Upstream keeps vectors in the
>   PostgreSQL-only, pgvector-backed `ai_resource_search_embedding_pg` table,
>   loaded as an opt-in plugin by the operator. Batata has no pgvector, so the
>   current behaviour — writing the document as `enabled` directly, which is
>   what upstream does when `vectorIndex.available()` is false — is already the
>   upstream-correct one. The embedder therefore has no consumer yet; adding a
>   non-pgvector vector store would be a divergence from upstream and is left
>   undone deliberately.
- [x] Replaced the config-backed storage for **MCP / Skill / AgentSpec / A2A**
      with the `ai_resource*` path. No compatibility mode: Batata is unreleased
      and has no stored data to migrate.
      **Correction:** an earlier claim here that "zero config calls remain in
      `batata-ai`" was wrong. The check grepped
      `publish_config\|config_info::Entity` and missed the trait-level
      `config_find_one` / `config_create_or_update` calls. **Prompt is still
      config-backed** (`service/prompt/mod.rs`, group `nacos-ai-prompt`,
      3 call sites) and is the only remaining domain on the legacy path.
      The legacy config-group/data-id/tag constants in
      `service/constants.rs` were deleted; only the NamingService endpoint
      constants remain (endpoint resolution is still naming-based upstream too).
- [x] **MCP admin is served by the `ai_resource`-backed service** — an earlier
      note here claimed the opposite ("still mounts `mcp::routes()` from
      `batata-server`, backed by the in-memory `McpServerRegistry`"). That was
      wrong: `api/v3/admin/ai/route.rs` mounts
      `batata_ai::mcp_admin_routes()`, and `batata-ai/src/api/mcp.rs` carries
      all 19 handlers of upstream's `McpAdminController` (base CRUD plus
      `list`, `versions`, `version`, `draft` ×3, `submit`, `publish`,
      `force-publish`, `redraft`, `online`, `offline`, `labels`, `status`,
      `scope`). The surviving `McpServerRegistry` is only the MCP *Registry*
      OpenAPI (`GET /v0/servers`), which upstream keeps in its own
      `ai-registry-adaptor` module.
      The note was also wrong about `McpForm`'s JSON-as-string parameters:
      they are a deliberate Nacos SDK compatibility shim, not an unfinished
      model.
      What *was* genuinely wrong was the request contract of six endpoints,
      which upstream's `McpMaintainerServiceImpl` pins down and the handlers
      did not implement. All are fixed and covered by
      `batata-ai/tests/mcp_admin_request_contract.rs`, which speaks the
      maintainer client's wire format and asserts what the service received:
      - **`PUT /status`** read a `status` string, so the maintainer client's
        `enabled=false` — the only way it can disable a server — was read as
        "no status given" and silently *enabled* it. It now takes upstream's
        required `enabled` Boolean, with the console's `status=enable|disable`
        still understood, and refuses a request that carries neither.
      - **`PUT /labels`** required a JSON body, but upstream sends the map as a
        JSON string in a `labels` *parameter*; the maintainer client got a 400.
        Both encodings are now accepted.
      - **`POST`/`PUT /draft`** required a JSON body, but upstream posts the
        form encoding (`serverSpecification` is required and is a JSON string,
        alongside `toolSpecification` / `resourceSpecification` /
        `endpointSpecification`). Both are accepted; the content type decides.
      - **`GET /versions`** ignored the `status` filter. It is now validated
        against upstream's five statuses, lower-cased and applied before
        pagination.
      - **`GET /list`** defaulted to `blur` where upstream's `McpListForm`
        defaults to `accurate`, and accepted any value; it now defaults and
        validates like upstream.
      - **`PUT` (update)** still ignores upstream's `latest` and
        `overrideExisting`. Left alone deliberately: honouring them is a
        service-level change (`update_mcp_server` takes neither), not a
        request-parsing one.

### Phase 2 — MCP parity (largest gap)

- [x] Draft lifecycle: `draft` POST/PUT/DELETE — implemented as
      `create/update/delete_mcp_server_draft` on `McpServerOperationService`,
      backed by `ai_resource_version.status = draft` and tracked through
      `ResourceVersionInfo.editingVersion`. Covered by the MCP live-database
      test (create / overwrite / update / delete, plus `editingVersion`
      clearing).
- [x] `submit`, `publish`, `force-publish`, `redraft`, `online`, `offline` —
      implemented as `submit/publish/force_publish/redraft/online/offline_
      mcp_server_version`. Transitions mirror upstream statuses
      (`draft → reviewing → online | offline`) and reconcile
      `editingVersion` / `reviewingVersion` / `onlineCnt` / `latest` on each
      change. Covered by the `mcp_version_lifecycle` live-database test on
      MySQL and PostgreSQL.
      > Note: two consecutive meta updates must not reuse a stale
      > `meta_version` snapshot — `refresh_version_meta` re-reads the resource
      > so the optimistic lock cannot fail silently (this was a real bug found
      > by the test).
- [x] `force-publish`, `redraft` — service methods
      `force_publish_mcp_server_version` (bypasses the review gate) and
      `redraft_mcp_server_version` (moves a version back to `draft`)
- [x] `online` / `offline` — service methods `online_mcp_server_version`
      and `offline_mcp_server_version`
- [x] Versioning: `versions`, `version` — service methods
      `list_mcp_server_versions` / `get_mcp_server_version`
- [x] `labels`, `scope`, `status` — service methods
      `update_mcp_server_labels` (custom labels replace; the server-managed
      `latest` label is preserved; every label must point at an online
      version), `update_mcp_server_status` (enable/disable) and
      `update_mcp_server_scope` (`PUBLIC` / `PRIVATE`, validated)
- [x] ~~`version/meta`, `biz-tags`~~ — **not MCP endpoints.** Both live on
      `SkillAdminController` / `AgentSpecAdminController` /
      `PromptAdminController` upstream; `McpAdminController` declares exactly
      the fourteen endpoints listed below. Tracked under those domains instead.
- [x] **HTTP layer** — all fourteen Admin endpoints are wired on the console
      MCP scope, using the upstream paths:

      | Method | Path |
      |---|---|
      | GET | `/versions`, `/version` |
      | POST | `/draft`, `/submit`, `/publish`, `/force-publish`, `/redraft`, `/online`, `/offline` |
      | PUT | `/draft`, `/labels`, `/status`, `/scope` |
      | DELETE | `/draft` |

      The lifecycle and admin methods were added to the `McpServerService`
      trait so the console's `Arc<dyn McpServerService>` can reach them; the
      in-memory `McpServerRegistry` fallback returns an explicit
      "versioning is not supported" error instead of faking one version.

      Covered by `crates/batata-server/tests/mcp_console_routes.rs` — **13
      route tests**, run on live MySQL and PostgreSQL. Each of the fourteen
      endpoints has a success-path test asserting the state it produces
      (`submit` → `reviewing`, `publish` / `force-publish` → `online`,
      `redraft` → `draft`, `offline` → `offline`, `online` → `online`,
      `labels` keeps `latest`, …), plus 400-rejection tests for a missing
      `mcpName` and an unknown `status`.

      The test builds a real `AppState` (stub cluster manager, `Configuration`
      with console auth disabled — console auth defaults to **enabled**) on top
      of the real database and the real MCP service, so it exercises
      path → handler → service rather than the service alone.

      **MCP is endpoint-complete.** Upstream `McpAdminController` declares
      exactly these fourteen (`McpAdminController.java:92-370`) — there is no
      `biz-tags`, `version/meta`, `version/download` or `upload` on MCP; those
      belong to `SkillAdminController`, `AgentSpecAdminController` and
      `PromptAdminController`.

      Batata additionally keeps its own legacy console endpoints (`list`,
      detail, create, update, delete, `stats`, `importToolsFromMcp`,
      `import/validate`).

      > Corrected 2026-10-30: an earlier revision of this note listed an
      > `endpoint` add/remove pair here and called `search` untested. Neither is
      > true. There is no `endpoint` route on the console MCP scope —
      > `git log -S` finds no such route in `v3/ai_mcp.rs` at any point, and the
      > only `/endpoints` surface is the RAD client contract
      > (`/v3/client/ai/agents/endpoints`). And `search` has had two route tests
      > since the `#[ignore]` clean-up; they just were never reflected here.
- [x] ~~`online` / `offline`~~ — done (see above; also wired on
      `POST /ai/mcp/online` and `POST /ai/mcp/offline`)
- [x] ~~Admin/Client controller split (management vs runtime discovery)~~ —
      **the split already exists in a different shape:**
      - management: the console MCP endpoints (`/v3/console/ai/mcp/*`,
        `SignType::Console`)
      - client discovery: a dedicated **MCP Registry server** on its own port
        (default 9080) implementing the official MCP Registry OpenAPI
        (`GET /v0/servers`, `GET /v0/servers/{id}`) —
        `startup/http.rs:259` — plus the Skills `.well-known` registry.

      Upstream's `McpClientController` (added in 3.3.0) additionally exposes
      `GET` (latest serving version), `POST` (release), `POST /endpoints` and
      `GET /search`. Of those, `/endpoints` plus
      `AiHttpClientLifecycleService` are RAD/runtime-endpoint territory and are
      blocked as described under `runtime/` above; query, release and search
      are already reachable through the admin endpoints, the registry and the
      MCP keyword search. Nothing is missing that is not otherwise blocked.
- [x] Validation service equivalent to `McpServerValidationService` —
      `model::ai::mcp_validation`, wired into `POST /ai/mcp/import/validate`.
      The endpoint previously only parsed the JSON and answered `valid: true`
      with a server count; it now applies upstream's rules: name/protocol/
      description required, protocol in `stdio|sse|streamable|http|dubbo`,
      duplicates inside the batch (keyed on name + version), already-exists in
      the namespace, `stdio` needs `localServerConfig` or `packages`, other
      protocols need `remoteServerConfig`, and a supplied `toolSpec` must carry
      at least one tool. Upstream's `valid` is `invalidCount == 0`, so
      duplicates are counted separately and do **not** invalidate the batch —
      that is reproduced deliberately.
      Existence is resolved before the pure rules run, so the rules are
      unit-tested (16) without a database; 3 route tests cover the endpoint.
- [x] Import **execute** — `POST /ai/mcp/import/execute`. Upstream's
      `McpServerImportService` is `@Deprecated` ("use the unified AI resource
      import flow instead, planned for removal in 3.4.0"), so the rules were
      taken from it but the endpoint is Batata's own. Semantics: refuse the
      batch unless it is valid or `skipInvalid` is set; import only the
      selected (or non-invalid) entries; an existing server is `skipped` with
      `conflictType: existing` unless `overwrite` is requested, in which case
      it is updated; `success` is `failedCount == 0`, so skips do not fail the
      batch. `dubbo` is reported as failed rather than silently mapped, since
      Batata has no matching server type.
      The **external sources** half — `AiResourceImportManager` with the
      `mcp-official` / `skills-sh` / well-known / MCP-registry-protocol
      plugins and outbound fetching — **is now implemented** (commit
      `6841d72d`); see [§8](#8-ai-resource-import). `mcp-registry` searches,
      fetches and really imports; the two skill sources are routed but have no
      fetcher, and report it per item instead of fabricating success.
      `AiResourceImportSecurityGuard` remains ❌.
- [x] ~~Cache invalidation equivalent to `McpServerCacheInvalidateService`~~ —
      **not applicable, and already covered.** Upstream's service is a
      `Subscriber<LocalDataChangeEvent>`: it invalidates `McpServerIndex` when a
      **config** in group `mcp-server-versions` changes. That exists only
      because upstream stores MCP servers as configs. Batata stores them in
      `ai_resource` (zero config calls in `batata-ai`), so there is no such
      event to subscribe to.
      Batata instead refreshes the whole index from persistence every 30s
      (`start_mcp_index_refresh`, `builder/app_builder.rs:1185`), which bounds
      cross-node staleness without needing change events. Implementing the
      upstream subscriber here would be dead code.

### Phase 3 — Remaining domains

- [x] Agent admin CRUD + lifecycle (mirror `service/agent/`) — **complete.**
      The admin endpoints and the console layer both exist; the item below
      about them being service-only is superseded.
      `A2aServerOperationService` (which is the `agent` resource type)
      now has `submit` / `publish` / `force_publish` / `redraft` / `online` /
      `offline` / `labels` / `scope`, all delegating to the shared
      `version_lifecycle`, plus `create` / `update` / `delete_agent_draft`.
      Covered by `agent_version_lifecycle` in `tests/a2a_persistence.rs` and
      by 3 route tests in `tests/mcp_console_routes.rs` (both engines).

      **HTTP**: 17 of the 18 upstream admin endpoints are wired at
      `/v3/admin/ai/agents` — `GET` (detail), `/list`, `/versions`,
      `POST`/`PUT`/`DELETE` (create/update/delete), the three `draft` verbs,
      `POST /submit`, `/publish`, `/force-publish`, `/redraft`, `/online`,
      `/offline`, `PUT /labels`, `/scope`.
      Only `GET /runtime-endpoints` is missing: it is RAD (see above).
      `GET /version` is served by `GET` with a `version` parameter, matching
      how `get_agent_card` resolves one.

      Bug found by that test: agent versions never received the server-managed
      `latest` label, because `refresh_version_meta` (which maintains `latest`
      and `online_cnt`) was MCP-only. It has been moved into
      `version_lifecycle::refresh_latest` and is now applied on every
      online/offline transition for **every** resource type, so MCP, agents and
      any future domain stay consistent.
- [x] Prompt admin `governance` and `version/download` — both were missing
      from the admin layer while the console already had them. Added; admin
      `governance` reuses the same `PromptMetaInfo` as metadata, as upstream
      does.
- [x] Prompt config-era leftovers removed — the dead `PROMPT_GROUP` constant,
      the six `*.json` DataId helpers (referenced only by their own unit tests)
      and the module comment claiming prompts are stored as configs are gone.
      Prompts are `ai_resource` backed, like every other domain.
- [x] `AiCapabilityClientController` equivalent — `GET
      /v3/client/ai/capabilities` returns the schema version and the feature
      map. **`radV1` is `false`**: RAD is the Agent runtime registry, which
      Batata has no equivalent of, so declaring it would point clients at
      endpoints that do not exist. Covered by
      `tests/capability_client_routes.rs` (no database needed).
- [x] Prompt client contract parity — client routes already existed at
      `/v3/client/ai/prompt` but exposed only `queryPrompt`; `GET /search` was
      the missing half and is now implemented. Note: upstream answers `/search`
      from its resource search service, while Batata filters the visible list
      by keyword — same request and response shape, narrower matching.
- [x] **Prompt migration to `ai_resource` — done.** Prompts were the last
      config-backed domain (group `nacos-ai-prompt`, four configs per prompt);
      they now live in `ai_resource` / `ai_resource_version` like every other
      domain, which is also what upstream does. `batata-ai` has zero config
      calls left.
      Because the domain had *no tests at all* (599-line service, 597-line API),
      the move was made in two steps: `tests/prompt_persistence.rs` first pinned
      the observable behaviour on the old storage, then the storage was swapped
      underneath — the same 5 tests still pass on both engines, which is the
      evidence that behaviour was preserved rather than assumed.
      Two design notes: the description lives in the `version_info` JSON
      because persistence has no API to update `ai_resource.description` after
      insert; and the version list is derived from the version rows instead of
      being kept in a separate mapping, so the two cannot drift apart.
- [x] Prompt lifecycle endpoints — `draft` (POST/PUT/DELETE), `submit`,
      `publish`, `force-publish`, `redraft`, `online`, `offline`, `labels`,
      `description` and `biz-tags` are all wired on `/v3/admin/ai/prompt`. The
      transitions delegate to the shared `version_lifecycle`; `description` and
      `biz-tags` reuse `update_metadata`. Batata now exposes 22 of upstream's
      24 admin endpoints.
      Still absent on the **admin** scope: `GET /version/download` and
      `GET /governance`.
- [x] **Prompt console layer** — `crates/batata-console/src/v3/ai_prompt.rs`
      mirrors upstream `ConsolePromptController` on `/v3/console/ai/prompt`.
      Reads and deletes take query parameters; **every write is form-encoded**,
      which is how the Nacos console UI calls them (checked against
      `console-ui-next/src/api/prompt.ts`). Governance answers with
      `PromptMetaInfo`, as upstream does, rather than a bespoke governance type.
      This required adding a `PromptService` trait to `batata-common`, because
      `batata-console` cannot depend on `batata-ai`.
      Covered by `tests/prompt_console_routes.rs` (2 tests, both engines).
- [x] **Agent console layer** — `crates/batata-console/src/v3/ai_agent.rs`
      mirrors upstream `ConsoleAgentController` on `/v3/console/ai/agents`,
      which is a **different scope** from the A2A registry endpoints in
      `ai_a2a.rs` (`/ai/a2a`, upstream `ConsoleA2aController`). Reads take query
      parameters and writes are form-encoded. `runtime-endpoints` is omitted: it
      belongs to RAD, which Batata does not have.
      Covered by `tests/agent_console_routes.rs` (2 tests, both engines).
      This surfaced a real bug: `list_versions` for agents read the denormalised
      index in `version_info`, so a draft created through `/draft` — which only
      ever lands in the version table — was invisible. It now derives from the
      version rows, as the other domains already did.
      `AgentCard` gained the A2A fields it was missing: `additionalInterfaces`
      and `supportedInterfaces` (url, transport, protocolBinding,
      protocolVersion, tenant), `securitySchemes`, `security`,
      `securityRequirements` and `signatures`. All are omitted when empty, so
      cards that do not use them serialize exactly as before.
      Correction: an earlier line here called these `extensions` and
      `callInterfaces` — those are not the names upstream uses.
- [x] **Skill console layer** — force-publish, redraft, upload/batch and
      upload/precheck added to `ai_skill.rs`. The three upload endpoints are
      `multipart/form-data` and now share one reader; every other skill write is
      JSON. Covered by `tests/skill_console_routes.rs` (5 tests, both engines).
- [x] **AgentSpec console layer** — force-publish and redraft added to
      `ai_agentspec.rs`. Covered by `tests/agentspec_console_routes.rs`
      (2 tests, both engines).
      The console layer is now complete for MCP, Agent, AgentSpec, Skill and
      Prompt.
      Path fix found by testing: console routes are mounted under
      `/v3/console`, so each module must carry its own `/ai/...` prefix. The
      new prompt and agent modules originally used `/prompt` and `/agents`,
      which would have exposed them at `/v3/console/prompt` — the tests hid it
      by mounting them under `/v3/console/ai` themselves.
- [x] Prompt route tests — `tests/prompt_admin_routes.rs` (3 tests, both
      engines) covers the HTTP layer: the lifecycle endpoints are registered on
      the scope, form parameters reach the service, and the review gate is
      enforced over HTTP (publishing an unsubmitted draft is refused while
      force-publish succeeds). Together with `tests/prompt_persistence.rs`
      (7 service-level tests) the domain now has both layers covered, as MCP
      does.
- [x] Pipeline parity — **complete.** `/list` and `/detail` match upstream's
      `LIST_SUBPATH` / `DETAIL_SUBPATH`. The two endpoints upstream additionally
      exposes — `GET /{pipelineId}` and the base-path `listPipelinesLegacy` —
      are both `@Deprecated(since = "3.2.1", forRemoval = true)` upstream and
      exist only for legacy clients. Batata is unreleased, so it deliberately
      does not carry them (see the module doc in `api/pipeline.rs`).
      ~~Still missing `GET /{pipelineId}` and legacy list~~ — correction: an
      earlier pass listed these as gaps; they are intentional omissions.
- [x] AgentSpec admin parity — **complete (19/19 admin + 2/2 client).**
      `force-publish`, `redraft` and `version/meta` were the missing three;
      the first two delegate to the shared `version_lifecycle`, and
      `version/meta` returns the main content plus a resource list of name +
      type only, skipping file contents (upstream `getAgentSpecVersionMeta`).
- [x] Skill admin parity — **complete (20/20 admin + 2/2 client).** The four
      missing endpoints were `force-publish`, `redraft`, `upload/precheck` and
      `upload/batch`. The first two delegate to the shared `version_lifecycle`
      (`tests/skill_agentspec_lifecycle.rs`); the upload pair needed
      multi-skill ZIP parsing, which did not exist — `parse_skills_from_zip`
      now reads one-level subdirectories, each with its own SKILL.md, and
      `parse_skill_from_zip` shares its entry reader
      (`tests/skill_upload.rs`, plus unit tests in `model/ai/skill_zip.rs`).
      `precheck` persists nothing and also refuses to describe a skill the
      caller cannot read (`NO_PERMISSION`).
      Note: the **console** layer (`batata-console/src/v3/ai_skill.rs`) has no
      force-publish / redraft either. Trace records are only emitted from the
      console layer, so these new admin endpoints are currently **untraced** —
      unlike MCP, whose lifecycle lives in the console.
- [x] AgentSpec admin parity — **complete.** `force-publish`, `redraft` and
      `version/meta` (upstream `getAgentSpecVersionMeta`) are all implemented;
      the entry that called `version/meta` missing is superseded.
- [x] Resource import parity — **implemented.** An earlier pass listed this as a
      gap; `batata-console/src/v3/ai_import.rs` exposes all four upstream
      endpoints (`/sources`, `/search`, `/validate`, `/execute`) and is mounted
      **twice** — `/v3/admin/ai/import` (`AI_RESOURCE_IMPORT_ADMIN_PATH`) and
      `/v3/console/ai/import` (`AI_RESOURCE_IMPORT_CONSOLE_PATH`) — differing
      only in the `ApiType` passed to `secured!`. Before `6841d72d` the console
      mount did not exist: `v3::route::routes()` is itself a
      `scope("/v3/console")` and can never be nested inside another one, so that
      registration was dead code and `/v3/console/ai/import` was not served at
      all. See [§8](#8-ai-resource-import).
- [~] Resource search parity — the **client API is now exposed**:
      `GET /v3/client/ai/resources/search` calls the existing `query::search`
      and is covered by `tests/resource_search_routes.rs`. Two differences from
      upstream are deliberate and documented in `api/search.rs`:
      - Upstream pages with a `cursor` and caps with `limit`; Batata uses
        `pageNo` / `pageSize`, as every other AI list endpoint here does.
      - Upstream can blend a vector channel where pgvector is available.
        Batata has no pgvector equivalent, so keyword hits *are* the ranking.
        Embeddings are computed but not stored, exactly as before.
- [x] Skill download counting — **already implemented** and covered by
      `tests/skill_console_routes.rs::download_counts_the_download`. The
      service counts the download inside `download_skill_version` (resource and
      version level), so handlers must not count again: an earlier pass added a
      handler-level increment and the test caught the resulting double count.

### Phase 4 — Tests and documentation

- [x] Port upstream AI test cases as Batata integration tests — the ports cover
      every Batata-implemented surface upstream's controller and service tests
      exercise: MCP admin/console/import, prompt, skill, agent (A2A), AgentSpec,
      resource search, visibility and pipeline query. **They also now run in
      CI**: they used to be `#[ignore]`d because they needed MySQL/PostgreSQL,
      and the embedded backend implements the same `PersistenceService` trait,
      so the default is a throwaway RocksDB store and `DATABASE_URL` opts into
      the real database (which is how the dialect-specific SQL is still
      exercised). Porting only the Batata-implemented subset: upstream's
      ~300 AI tests also cover RAD/AgentSpec packaging, agent watch
      projections, A2A migration and the vector channel, none of which Batata
      implements.
- [x] Add `docs/compat/nacos/ai/api-mapping.md` (endpoint-level mapping)
- [x] Add `docs/compat/nacos/ai/model-mapping.md` (field-level mapping)
- [x] Update `docs/feature-comparison.md` AI/module rows — added a 13-row AI
      Registry comparison and an AI row to the completeness summary; also
      dropped the incorrect claim that AI integration is Batata-exclusive
      (Nacos has an AI module too).
- [x] `conf/application.yml` has an **AI Module** section covering the keys
      Batata reads (`batata.ai.mcp.registry.*`, `batata.ai.skill.registry.*`,
      `batata.ai.skill.auto_publish_after_review.*`,
      `batata.ai.resource.import.*`, `batata.extension.ai.enabled`,
      `batata.core.auth.default.anonymous.ai.enabled`). AI resource **search**
      has no config knobs — the index runs whenever the tables exist — so the
      upstream `nacos.ai.resource.search.*`, `nacos.ai.ard.*` and
      `nacos.ai.rad.capacity.*` keys have no Batata equivalent and are not
      supported (documented here, not in `conf/application.yml`).

---

## Test coverage

Counts are of test functions, taken from the sources (not from memory).

### Unit (no database)

| Crate | Tests | AI-relevant content |
|---|---|---|
| `batata-ai` | 120 | projection determinism, chunk hashing, task scheduling, **embedding (14)** |
| `batata-common` | 124 | AI models, traits |
| `batata-persistence` | 47 | `ai_resource*` persistence, embedded backend |
| `batata-console` | 24 | MCP console routes |

`cargo test -p <crate> --lib`

### Integration (embedded RocksDB by default, **runs in CI**)

Every binary below runs against a throwaway RocksDB store, so it needs no
containers and no `DATABASE_URL`. Set `DATABASE_URL` to run the exact same
assertions against MySQL or PostgreSQL instead.

| Test binary | Tests | What it pins down |
|---|---|---|
| `batata-server` / `mcp_console_routes` | 26 | the MCP console version lifecycle, `search`, `labels`, `scope`, import batch, A2A agent lifecycle |
| `batata-server` / `mcp_console_crud_routes` | 11 | the rest of the console surface: `list`, detail, create/update/delete, `stats`, `status`, `importToolsFromMcp` |
| `batata-server` / `agent_client_routes` | 29 | the RAD client contract: heartbeat liveness, publish-from-code (first version auto-submits, already-published is a no-op, new version without autoSubmit stays a draft, autoSubmit submits a new version), publish→discover round trip, version-range resolution, 404 on an unsatisfiable range, deregistration, catalog search, default-namespace fallback, the publication capacity gate (reject growth at the cap, allow replacement, per-client budgets, unknown client uncharged, deregistration releases), and the `/watch` long poll (immediate change for a known agent, out-of-range generation/timeout, invalid fingerprint, empty watches, duplicate id, and the subscription capacity gate returning 503/50104) |
| `batata-server` / `mcp_registry_routes` | 2 | `GET /v0/servers` and `/v0/servers/{id}` on the standalone registry server, wired through the same `registry_app_data` helper production uses |
| `batata-server` / `mcp_admin_routes` | 7 | the SDK `serverSpecification` form encoding, labels, status, scope, lifecycle |
| `batata-server` / `prompt_admin_routes` | 5 | prompt lifecycle over the admin scope |
| `batata-server` / `skill_console_routes` | 5 | force-publish, redraft, ZIP precheck and batch upload, download counting |
| `batata-server` / `agent_console_routes` | 3 | A2A agent lifecycle on the console scope |
| `batata-server` / `prompt_console_routes` | 2 | the console prompt scope and its governance view |
| `batata-server` / `agentspec_console_routes` | 2 | AgentSpec force-publish and redraft |
| `batata-server` / `resource_search_routes` | 1 | the client keyword-search endpoint |
| `batata-ai` / `mcp_admin_request_contract` | 10 | what the upstream maintainer wire format makes the service receive |
| `batata-ai` / `prompt_persistence` | 7 | publish/query/label/delete and the draft lifecycle |
| `batata-ai` / `mcp_search_index` | 4 | publish → schedule → consume → keyword search |
| `batata-ai` / `mcp_visibility` | 3 | MCP scope/owner enforcement |
| `batata-ai` / `skill_upload` | 3 | ZIP precheck and batch upload |
| `batata-ai` / `skill_agentspec_lifecycle` | 3 | force-publish and redraft for both domains |
| `batata-ai` / `mcp_persistence` | 2 | `ai_resource` round-trip and the full version lifecycle |
| `batata-ai` / `a2a_persistence` | 2 | A2A `ai_resource` round-trip and lifecycle |
| `batata-ai` / `a2a_visibility` | 2 | A2A scope/owner enforcement |
| `batata-ai` / `mcp_search_embedded` | 1 | the whole search loop on RocksDB, end to end |
| `batata-persistence` / `ai_search_persistence` | 1 | document/chunk/task persistence |
| `batata-persistence` / `ai_search_distributed` | 1 | the same index on the **distributed (Raft)** backend, against a real one-node cluster |
| `batata-persistence` / `ai_resource_replication` | 4 | a real **two-node** cluster: follower write → leader read, delete propagation, distinct IDs under concurrent inserts, whole-batch chunk replacement, both nodes serving the same list |

```bash
# default: embedded RocksDB, no containers
cargo test -p batata-ai --test mcp_search_index

# the same assertions against a real database
DATABASE_URL="mysql://root:devterry@127.0.0.1:3306/batata_ai_test" \
  cargo test -p batata-ai --test mcp_search_index -- --test-threads=1
```

With `DATABASE_URL` set, the same assertions run on **MySQL 8.4** and
**PostgreSQL 18**; both are expected to pass.

Two notes that cost real time and are easy to trip over:

- **The Podman containers stop.** They do not come back after a machine
  restart or a `podman machine stop`, because Podman is daemonless and the
  `unless-stopped` policy is not enforced across a VM restart. The symptom is
  a ~30s-per-test pool timeout, and it only matters when you opt into a real
  database: the default embedded store needs nothing. For that case the
  helpers use a 3s connect timeout and panic with the URL plus a hint, so a
  stopped container costs seconds instead of minutes and says what is wrong.
- **Some binaries must stay separate.** `mcp_visibility` and `a2a_visibility`
  are separate test binaries on purpose: `VisibilityPluginManager` is a
  process-global singleton, so sharing a binary would leave auth disabled and
  nothing would be filtered.

### Not covered

- **Update 2026-10-31: the RAD client routes are covered.** The note below
  used to say a stub was impractical; that was wrong. `AiEndpointService` only
  needs `Arc<dyn NamingServiceProvider>`, and `batata_naming::NamingService` is
  a plain in-memory structure, so
  `crates/batata-server/tests/agent_client_routes.rs` drives all seven client
  endpoints end to end (29 tests). The three deviations it found —
  `DELETE /endpoints`, a missing `version` on `GET /`, and the registration
  wire format — have since been closed; see the phase-1 entry above. The
  `POST ""` publish-from-code route was the sixth client endpoint and is now
  covered, and the `/watch` long poll was the seventh and is now covered too.
- The legacy console `endpoint` add/remove pair this doc used to list — it
  does not exist (see the correction above).
- The upstream AI surfaces Batata does not implement at all (RAD/AgentSpec
  packaging, agent watch projections, A2A migration, the vector channel).

---

## 5. Implementation principles

1. **Read the upstream implementation first.** For each task, identify the
   upstream controller → service → storage path and mirror the logic, including
   validation, error codes and side effects (events, cache invalidation, index updates).
2. **Preserve upstream semantics, not just shapes.** A draft/publish lifecycle
   that accepts the same fields but skips state transitions is not parity.
3. **Respect Batata's conventions**: Rust idioms, `batata.*` configuration keys,
   existing error model, and English-only code and documentation.
4. **Each phase ends with tests**, not just compilation.
5. **Update this document as tasks progress** — it is the single source of truth
   for AI compatibility status.
6. **Deprecation rule** (decided 2026-09-27). Batata is unreleased and carries
   no historical compatibility obligation. Before implementing any AI/MCP
   endpoint or field, check how upstream marks it:
   - `@Deprecated(..., forRemoval = true)` → **do not implement**.
   - `@Deprecated(since = "X")` → do not accept or store the field; implement
     the replacement named in its javadoc.
   - `@Since("X")` records when an API was introduced; prefer the newest
     contract when two exist.

   Upstream gates deprecated endpoints at runtime via `CompatibilityHelper`
   (`nacos.core.api.compatibility.enabled`). Batata needs no such switch because
   it never ships the deprecated paths.

   **Anything Batata already implements that matches the above must be deleted,
   not left in place.** Applied so far:

   - Pipeline `GET /{pipelineId}` and `GET` (base path), on both the admin and
     console sides: removed (`forRemoval = true`, since 3.2.1) and replaced by
     `GET /list` and `GET /detail?pipelineId=`.
   - `updateLatestLabel` on the Skill / AgentSpec publish forms: removed
     (`@Deprecated(since = "3.3.0")`; upstream states the latest label is
     managed by the server). Batata now always sets the `latest` label on
     publish. Legacy clients that still send the field are tolerated — it is
     ignored on parse.
   - MCP bulk import: `McpServerImportRequest` is `@Deprecated`
     ("use the unified AI resource import request models instead, planned for
     removal in Nacos 3.4.0"). Removed the model, the `import_mcp_servers`
     trait method and its implementations, and the
     `POST /v3/ai/mcp/servers/import` and console `POST .../mcp/import`,
     `POST .../mcp/import/execute` endpoints. Batata's implementation was a
     placeholder, which also violates the "no stubs" rule.

   Follow-up: the unified AI resource import (`AiResourceImportAdminController`)
   is a separate feature and was implemented afterwards — see
   [§8 AI resource import](#8-ai-resource-import).

   Scope: this rule applies to the AI/MCP module. Config and naming v1/v2 APIs
   are **not** marked deprecated upstream and remain in scope.

---

## 6. Progress

| Phase | Status | Notes |
|---|---|---|
| 0 — Baseline | **complete** | endpoint diff (`api-mapping.md`) + model diff (`model-mapping.md`) |
| 1 — Architecture | **complete** | 3 upstream tables (`m20260412_000014`); `repository/`, `visibility/`, `trace/`, `runtime/` (RAD), search projection + task queue + consumer all landed |
| 2 — MCP | **complete except the client** | admin 19/19, console 22/22, MCP import real (commit `6841d72d`); `McpClientController`'s 6 endpoints are the only unported MCP surface |
| 3 — Remaining domains | **nearly complete** | Skill / AgentSpec / A2A / import at parity. Open: Agent console lifecycle (8), Agent admin `/version` + `/runtime-endpoints`, Agent client `POST ""` + `/watch`, Prompt admin `/version`, Pipeline `/{pipelineId}` + bare `GET` on both surfaces |
| 4 — Tests & docs | **in progress** | tests ported and running in CI; docs refreshed at `6841d72d` (this file, `api-mapping.md`, `model-mapping.md`) |

Endpoint arithmetic: 249 upstream AI endpoints, 226 matched in Batata, 23
missing, 10 Batata-only extras — see
[api-mapping §10](api-mapping.md#10-summary-counts).

---

## 7. Open questions

1. ~~Which upstream commit/tag is the authoritative baseline for this work?~~
   → resolved: `master` @ `1b6309f5086c163a1ff9c0469fabd4494ec09093` (2026-09-24).
2. ~~Should Batata keep its simplified `McpForm` API as a compatibility shim, or
   replace it with the full upstream contract?~~
   → resolved: upstream keeps **both** MCP paths behind `McpCompatibilityMode`
   (`SYNCING` / `LIFECYCLE_MANAGED`). Mirror that instead of deleting the legacy path.
3. ~~Is AI tracing (`service/trace/`) in scope, or deferred?~~
   → resolved: tracing is **JSON-line event logging** (`@since 3.2.1`), no table.
   In scope as logging, not persistence.
4. ~~Does `batata-copilot` have an upstream counterpart, or is it Batata-specific
   (and therefore excluded from parity work)?~~
   → resolved: upstream ships a `copilot` module with
   `ConsoleCopilotController` (`/v3/console/copilot`, 4 SSE operations:
   `skill/optimize`, `skill/generate`, `prompt/optimize`, `prompt/debug`) and
   `ConsoleCopilotConfigController` (`config` GET/POST). Batata's
   `batata-copilot` covers all 6, so it is **in scope**, not Batata-specific.
   `CopilotConstants` also declares `/chat` and `/chat/history`, but no
   controller registers them upstream.
5. `McpClientController` (6 client endpoints) is the last whole upstream
   controller with no Batata counterpart. Should it be ported onto the existing
   `ai_resource` service, or folded into the RAD Agent client
   (`/v3/client/ai/agents/endpoints`), which already covers the endpoint
   registration half?

---

## 8. AI resource import

Upstream ships a generic importer in the `ai` module: the same four paths are
mounted twice, as `/v3/admin/ai/import` (`AiResourceImportAdminController`,
`ApiType.ADMIN_API`) and `/v3/console/ai/import`
(`ConsoleAiResourceImportController`, `ApiType.CONSOLE_API`), both backed by
`AiResourceImportManager` over pluggable `AiResourceImportServiceBuilder`
plugins.

Batata ports it in `batata-console/src/v3/ai_import.rs` and registers it with
`admin_routes()` / `console_routes()`; the only difference between the two is
the `ApiType` handed to `secured!`.

### Sources

The four default plugins are registered in upstream SPI order. `sourceId` is the
plugin name; `pluginName` in the response is the **importer type**, which is why
`mcp-official` reports `mcp-registry`:

| sourceId | pluginName (importer type) | resourceTypes | endpoint |
|---|---|---|---|
| `mcp-registry-protocol` | `mcp-registry` | `mcp` | configurable, blank by default |
| `mcp-official` | `mcp-registry` | `mcp` | `https://registry.modelcontextprotocol.io/v0/servers` |
| `skills-well-known` | `skills-well-known` | `skill` | configurable, blank by default |
| `skills-sh` | `skills-sh` | `skill` | `https://skills.sh` |

Configurable endpoints come from
`batata.ai.import.sources.<sourceId>.endpoint`; a blank one makes the source
unusable (`PARAMETER_VALIDATE_ERROR`, "endpoint is missing"), matching upstream
`validateEndpoint`. `batata.ai.import.enabled` and the per-source `enabled`
switch mirror `nacos.plugin.ai-resource-import.enabled`.

### Request contract

`resourceType` and `sourceId` are mandatory on search/validate/execute, and
`selectedItems` on validate/execute; a missing one is `PARAMETER_MISSING`, an
unparseable `options`/`selectedItems` is `PARAMETER_VALIDATE_ERROR`, and an empty
`selectedItems` list is rejected after parsing. Unknown source → 404
`RESOURCE_NOT_FOUND`; a source that does not handle the type → 400.

`validationToken` is accepted on the wire but never checked, and the validate
response leaves it `null` — upstream does the same (`AiResourceImportManager`
never populates it).

### Known gap

`mcp-registry` is fully implemented: search and fetch speak the MCP Registry
protocol (`GET …?cursor=&limit=&search=`), and import creates or updates the
server through `McpServerService`. The two **skill** sources are listed and
routed but have no fetcher yet, so their items come back `INVALID` /
`FAILED`/`SKIPPED` with an explicit "not implemented yet" message rather than a
fabricated success. Upstream's `SkillsShImportService` and
`SkillWellKnownImportService` (~1.4k lines of archive/zip handling) are not
ported.

## 2026-11-06 e2e-driven contract round (MCP console)

The `batata-ui` Playwright suite exercised the console MCP editor end to end and
surfaced three real backend defects that route-level tests could not see:

- **`POST`/`PUT /v3/console/ai/mcp/draft` required a JSON body.** Upstream
  `McpServerDraftForm` is a form (`serverSpecification`, `toolSpecification`,
  `resourceSpecification`, `endpointSpecification` are JSON *strings*), and the
  UI posts `application/x-www-form-urlencoded`. The handlers now branch on the
  content type and parse the form into `McpServerRegistration`; JSON callers
  still work. Covered by `tests/mcp_console_routes.rs
  ::draft_endpoint_accepts_the_upstream_form_contract` (mutant-checked).
- **`createMcpServerDraft` refused a brand-new server.** Upstream
  `McpLifecycleOperationService.createMcpServerDraft` calls
  `buildInitialDraftResource` + `insertInitialResource` when `findMeta` is null;
  Batata returned "MCP server ... not found". `create_mcp_server_draft` now
  bootstraps the `ai_resource` row (no `latest`, no `editingVersion` until the
  version row exists) and the in-memory index.
- **`GET /v3/console/ai/mcp` could not read a draft-only server.** It resolved
  the version solely through the published `latest` label. It now falls back to
  `editingVersion` then `reviewingVersion`, so the detail page opened right
  after `POST /draft` renders the working version.

Both service changes are covered by `tests/mcp_persistence.rs
::mcp_first_draft_creates_the_resource`, which was red under two independent
mutants (bootstrap removed, fallback removed).

### 2026-12-29 server anchoring correction
- `GET /v3/console/ai/a2a/list` now emits upstream 3.3.1 `Page<AgentCardVersionInfo>` (`ConsoleAgentCardVersionInfo`) with `name`, `latestPublishedVersion`, `versionDetails`, `capabilities`, `skills`, `registrationType`, and `pageItems` (default `pageSize=100`). Upstream `Page<AgentSummary>` is returned by `/v3/console/ai/agents/list`, not `/a2a/list`; the earlier note claiming `listAgents` returned GA `Page<AgentSummary>` was anchored to the wrong path.
- `POST /v3/console/ai/agentspecs/draft` accepts upstream form-urlencoded/query (`namespaceId`, `agentSpecName`, `basedOnVersion`, `targetVersion`) in addition to batata's JSON + `agentSpecCard` extension. `POST /v3/console/ai/prompt/draft` now forwards `basedOnVersion` / `commitMsg` / `bizTags`; all `/v3/console/ai/prompt/*` write handlers accept query, form-urlencoded, and JSON.
