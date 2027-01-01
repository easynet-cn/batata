# Nacos AI full-scenario HTTP A/B differential harness (`ai-diff`)

Advisory, report-only harness that drives **real AI business workflows** across
five surfaces against upstream Nacos 3.3.2 and batata through the same recording
HTTP proxy used by `compat/nacos/sdk-diff/`, then compares behaviour, normalized
responses, filtered AI state deltas and post-restart readback offline.

## Why this exists

The existing SDK harnesses (`sdk-ab`, `sdk-diff`, `yudao`) drive config/naming
clients and do not exercise `/v3/console/ai/*`, `/v3/admin/ai/*`,
`/v3/client/ai/*` or `/registry/.../.well-known/*` business workflows. Upstream
Nacos AI statuses in `docs/compat/nacos/features.md` were previously backed by
source audits and batata-local route tests rather than live A/B evidence.

## Upstream test provenance

Scenarios are derived from upstream Nacos controller tests at pinned commit
`0663cd1ea4a89409c8facfc2f28f4b9cbedcb00f` (3.3.2):

- `console/src/test/java/com/alibaba/nacos/console/controller/v3/ai/ConsoleSkillControllerTest.java`
- `console/src/test/java/com/alibaba/nacos/console/controller/v3/ai/ConsoleAgentSpecControllerTest.java`
- `console/src/test/java/com/alibaba/nacos/console/controller/v3/ai/ConsoleA2aControllerTest.java`
- `ai/src/test/java/com/alibaba/nacos/ai/controller/SkillAdminControllerTest.java`

Those upstream tests are MockMvc unit tests with mocked proxies (they validate
HTTP binding, not end-to-end state). This harness reuses their paths, form
fields and fixtures but executes them against two live servers so persistence,
state transitions and downstream effects are compared end to end. Extended
scenarios cover upstream `SkillZipParser`, `AgentSpecZipParser`,
`NacosSkillsRegistryService` and `AiResourceImportPluginTypePolicy` semantics.

## Five real surfaces (51 steps + 6 post-restart readback steps)

1. **Console CRUD / lifecycle**: Skill, AgentSpec and A2A draft, force-publish,
   get, list, version list, online/offline, delete via Spring-compatible form
   encoding (`/v3/console/ai/*`).
2. **Admin ZIP upload / download / batch**: precheck, upload, detail, scope,
   version ZIP download, batch upload, AgentSpec ZIP upload/force-publish
   (`/v3/admin/ai/*`), plus canonical `__zip_entries__` SHA-256 digest
   comparison for download bodies.
3. **Client runtime read surface**: `/v3/client/ai/skills` (get/search) and
   `/v3/client/ai/agentspecs`.
4. **`.well-known` skills discovery**: v0.1 `skills/index.json`, v0.2
   `agent-skills/index.json` (including Java `ZipOutputStream`-compatible
   deterministic archive digest), `SKILL.md` and nested resource files on both
   discovery paths, and `/registry/public/api/search`.
5. **Hermetic import pipeline + persistence readback**: local MCP Registry stub
   serving `/v0/servers` on `127.0.0.1:19190`; admin/console import sources,
   search, validate, execute, imported MCP detail, and post-restart readback of
   skill/agentspec/well-known/MCP state.

## Console topology normalization

Upstream Nacos 3.3.2 runs a separate Console JVM on `8080` (context `/`), with
server/admin/registry on `8848` under `/nacos` and the skills registry on
`9080` when enabled. Batata serves all surfaces from `8848` under `/nacos`.
`gen_compose.py` generates three recording proxies per side (`compat-proxy`,
`compat-proxy-admin`, `compat-proxy-registry`) and sets path prefixes per side
so the scenario driver sends identical relative paths to both. This is
deployment-topology normalization only; no semantic response field is
normalized away. Upstream import plugin flags are passed as Spring `--`
arguments before `--spring.config.additional-location` (`-D` args after `-jar`
are ignored by Nacos' launch script).

## Seed-skew policy (decision Q1 = A)

Batata does **not vendor or default-import** upstream's `skills-data.zip` /
`agentspec-data.zip` (third-party GitHub snapshots with unclear licensing; see
`docs/compat/nacos/seed/UPSTREAM_SEED_PIN.txt` and the derived metadata-only
`docs/compat/nacos/seed/SEED_INVENTORY.json`). Upstream's image bootstraps
~2,271 `config_info` / ~360 `ai_resource*` seed rows that batata intentionally
does not fabricate. To keep signal clean without vendoring:

- every fixture uses the `ab-compat-` prefix;
- list responses and state snapshots are filtered to that prefix before diffing;
- dynamic keys are limited to provably per-run fields, plus per-step
  `dynamic_keys` where upstream uses an asynchronous flush (for example
  `downloadCount` on post-restart skill detail, flushed every 10s by upstream's
  `SkillDownloadCountManager`);
- semantic fields (`status`, `version`, `labels`, `description`, `name`, `code`,
  `message`, archive digest, endpoints) are **never** normalized away;
- seed-skewed list/search ranking steps and upstream-only post-restart endpoint
  cache behaviour are explicitly marked `observation_only`.

## Usage

```bash
python3 compat/nacos/ai-diff/scripts/scenarios.py --self-test
python3 compat/nacos/ai-diff/scripts/analyze.py --self-test
python3 compat/nacos/ai-diff/scripts/gen_compose.py --self-test
python3 compat/nacos/ai-diff/scripts/import_stub.py --self-test
python3 compat/nacos/ai-diff/scripts/seed_inventory.py --self-test
compat/nacos/ai-diff/scripts/run_ab.sh [run_id]
```

Outputs are written under `data/compat-ai-diff/<run_id>/` and
`reports/compat-ai-diff/<run_id>/` (both git-ignored). `summary.txt`,
`response-diff.tsv`, `response-diff.jsonl` and `state-diff.txt` carry the
verdicts. The runner always exits 0; it never gates CI. Hermetic self-tests
(`scenarios.py` 26, `analyze.py` 18, `gen_compose.py` 14, `import_stub.py` 5,
`seed_inventory.py` 15 cases) are wired into `scripts/regression.sh`
`stage_check`.

## Latest result (`20270101-ai-full8`)

`steps=51 counts={"OBSERVATION": 5, "PASS": 46}`; `readback_steps=6`;
`response_diffs=4` (all on OBSERVATION steps); `state_diffs=6` (all seed-corpus
skew). **0 `RESPONSE_DIFF` verdicts, 0 regressions.** Progression across
convergence rounds:

| Run | PASS | RESPONSE_DIFF | REGRESSION | OBSERVATION | Key fixes |
| --- | ---: | ---: | ---: | ---: | --- |
| `20270101-ai-full3` | 31 | 13 | 1 | 2 | multipart form/query merge, `"ok"` payloads |
| `20270101-ai-full4` | 39 | 6 | 0 | 2 | AgentSpec resource keys, import DTO nulls/UUID v3, admin MCP detail |
| `20270101-ai-full5` | 40 | 8 | 1 | 2 | front-matter description fallback, `.well-known` path & download count |
| `20270101-ai-full6` | 45 | 2 | 0 | 4 | Java-compatible deterministic v0.2 ZIP bytes (C zlib backend) |
| `20270101-ai-full7` | 45 | 1 | 0 | 5 | upstream 10s async download flush scoped to per-step dynamic key |
| `20270101-ai-full8` | 46 | 0 | 0 | 5 | final converged advisory result |
