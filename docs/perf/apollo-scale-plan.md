# Apollo upstream-anchored compatibility and scale plan

This document tracks the Apollo validation/optimization program, following the
same upstream-anchored methodology used for Nacos 3.3.1 and Consul 2.1.1:
establish the upstream baseline first, measure actual behaviour with
unmodified SDK tests and direct HTTP checks, add a deterministic large-scale
A/B harness, then fix only differences confirmed against upstream source.

## Upstream anchor

- Upstream images: `docker.io/apolloconfig/apollo-{configservice,adminservice,portal}:3.1.0`
  + `docker.io/library/mysql:8.4`.
- Local source references: `/Users/terry/work/github/easynet-cn/apollo`
  (`NotificationControllerV2.java`, `ReleaseMessageService.java`,
  `OpenAppNamespaceDTO.java`) and `/Users/terry/work/github/easynet-cn/apollo-java`
  (`apollo-openapi` Gson DTOs).
- SDK: `sdk-tests/apollo-java-tests` (official Apollo Java client 2.5.0).
- Batata: `batata-compat:local` built from the HEAD under test, standalone +
  embedded Apollo plugin on port 8080, core auth disabled for equivalence with
  upstream's seeded `admin` consumer token.

## Compatibility harnesses (advisory)

| Harness | Command | Latest result |
|---|---|---|
| SDK behaviour A/B | `bash compat/apollo/sdk-ab/scripts/run_ab.sh <id>` | `20261226-apollo-v1`: `BOTH_PASS=36`, `REGRESSION=0`, `REVIEW=0`, `GAIN=3` (known suite-authoring artifacts) |
| SDK wire diff | `bash compat/apollo/sdk-diff/scripts/run_ab.sh <id>` | `20261226-apollo-wire-v1`: `SEMANTIC_EQUAL=65`, `RAW_EQUAL=5`, `MISMATCH=0`, `COUNT_LESS=2`, `COUNT_MORE=2` |
| Direct numeric A/B | `header-index-check` equivalent (`/tmp/apollo/apollo-numeric-check.py`) | `reports/compat-apollo-sdk-ab/20261226-apollo-v1/apollo-numeric-ab.md`: 10/10 relationship checks PASS |

Numeric semantics checked against upstream 3.1.0: `notificationId` equals
`messages.details[watchKey]`, is a globally monotonic persisted
`ReleaseMessage.id` (independent of `Release.id`), does not wake a poll whose
client id matches the latest id, and advances strictly on publish; `releaseKey`
changes on every active release; `Content-Type: application/json` on
notifications.

## Scale harness

`tools/apollo-scale/` — stdlib-only Go driver (`cmd/apollo-scale-driver`)
plus Python `controller.py`, isolated compose projects `apolloscale-up`
(host port 19310) and `apolloscale-bat` (19311). Phases: `preflight`, `ramp`,
`steady`, `churn`, `watch-probe`, `teardown`. Metrics: ramp latency/errors,
steady config GET p50/p95/p99 and throughput, watch events,
`index_regressions`, publish→notification wake convergence, server CPU/RSS,
and teardown residue. Advisory; not part of `--full`.

A1 tier: 100 apps × 10 namespaces × 10 items (10,000 config items), 1,000
long-poll watchers, 32 HTTP workers, 30 s steady, 50 churn publishes, 20
watch-probe rounds. Results: `reports/perf/20261226-193800/apollo-a1-ab.md`.

## Upstream-anchored product fixes

1. `OpenAppNamespaceDTO` accepts both `isPublic` (Gson field name emitted by
   the official Java OpenAPI client) and `public` (Spring/Jackson bean
   property of upstream 3.1.0), with `#[serde(alias = "public")]`. Without the
   alias, a private namespace created with `"public": false` silently defaulted
   to `is_public = true`, gained an `orgId.` prefix, and broke subsequent env
   item writes. Regression test in
   `crates/batata-plugin-apollo/tests/openapi_contract_test.rs` (mutant-checked).
2. `wait_any_generation` gained a generation pre-check before waiter
   registration while retaining the post-registration re-check, removing the
   immediate-wake registration overhead measured in
   `docs/perf/apollo-ab-20261222.md` without reopening the check/register race.
   Static ordering guard updated; all 5 unit tests pass.

## Validation status

Final image `localhost/batata-compat:apollo-v2` (built from the fixed source
with the offline Linux builder) was revalidated against upstream 3.1.0:

- Direct numeric A/B: 10/10 relationship checks PASS
  (`reports/compat-apollo-sdk-ab/20261226-apollo-v2/apollo-numeric-ab.md`).
- Direct `"public": false` private-namespace parity: upstream and batata both
  return `private-ns` (no `orgId.` prefix) and accept the env item write.
- `sdk-ab`: `BOTH_PASS=36`, `REGRESSION=0`, `REVIEW=0`, `GAIN=3`
  (`reports/compat-apollo-sdk-ab/20261226-apollo-v2/summary.txt`).
- `sdk-diff`: `SEMANTIC_EQUAL=65`, `RAW_EQUAL=5`, `MISMATCH=0`,
  `COUNT_LESS=2`, `COUNT_MORE=2`
  (`reports/compat-apollo-sdk-diff/20261226-apollo-wire-v2/summary.txt`).
- A1 batata-only scale: ramp 1.07 s, steady p50 0.960 ms / p99 2.074 ms,
  churn 2.857 s, wake p50 3.794 ms / p99 4.928 ms, watch-probe
  4.177 / 5.153 / 5.153 ms, `index_regressions=0`, teardown residue 0 —
  matching the pre-fix baseline (`reports/perf/20261226-193800/apollo-a1-v2/`).
- Full regression gate: `reports/regression/20261227-020704/report.md` —
  `GATE PASSED (full) blockers=0 known=0` (4844 unit tests, 3 simulation
  suites, integration rust/nacos/consul, 6/6 matrix combinations, 0 Raft
  health anomalies).
