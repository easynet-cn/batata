# Nacos AI HTTP A/B differential harness (`ai-diff`)

Advisory, report-only harness that drives **real business workflows** against
upstream Nacos 3.3.2 and batata through the same recording HTTP proxy used by
`compat/nacos/sdk-diff/`, then compares behaviour, normalized responses and a
filtered AI state delta offline.

## Why this exists

The existing SDK harnesses (`sdk-ab`, `sdk-diff`, `yudao`) drive config/naming
clients and do not exercise `/v3/console/ai/*` business workflows. Upstream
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
state transitions and downstream effects are compared end to end.

## Console transport normalization

Upstream Nacos 3.3.2 runs a separate Console JVM on `8080` (context `/`), while
batata serves the same console routes on `8848` under `/nacos`. The generated
compose points the recording proxy at `nacos-upstream:8080` for baseline and
`nacos-upstream:8848` for batata, and sets `NACOS_PATH_PREFIX=/nacos` only for
batata, so the scenario driver sends identical relative console paths to both.
This is deployment-topology normalization only; no semantic response field is
normalized away.

## Seed-skew policy (decision Q1 = A)

Batata does **not vendor or default-import** upstream's `skills-data.zip` /
`agentspec-data.zip` (third-party GitHub snapshots with unclear licensing; see
`docs/compat/nacos/seed/UPSTREAM_SEED_PIN.txt`). Upstream's image bootstraps
~2,271 `config_info` / ~360 `ai_resource*` seed rows that batata intentionally
does not fabricate. To keep signal clean without vendoring:

- every fixture uses the `ab-compat-` prefix;
- list responses and state snapshots are filtered to that prefix before diffing;
- dynamic keys are limited to provably per-run fields; semantic fields
  (`status`, `version`, `labels`, `description`, `name`, `code`, `message`) are
  **never** normalized away.

## Usage

```bash
python3 compat/nacos/ai-diff/scripts/scenarios.py --self-test
python3 compat/nacos/ai-diff/scripts/analyze.py --self-test
compat/nacos/ai-diff/scripts/run_ab.sh [run_id]
```

Outputs are written under `data/compat-ai-diff/<run_id>/` and
`reports/compat-ai-diff/<run_id>/` (both git-ignored). `summary.txt`,
`response-diff.tsv`, `response-diff.jsonl` and `state-diff.txt` carry the
verdicts. The runner always exits 0; it never gates CI.
