# Apollo SDK wire + persisted-state A/B (advisory)

Runs the **unmodified** `sdk-tests/apollo-java-tests` suite plus a **curated
deterministic state scenario driver** through the same dumb recording proxy
against upstream Apollo 3.1.0 and batata, then diffs the captured HTTP wire
offline and compares the **persisted terminal state** directly from each
registry with a zero-filter field-level diff and pre/post-restart consistency
check — the same state plane as [`compat/nacos/sdk-diff/`](../../nacos/sdk-diff/README.md)
and [`compat/consul/sdk-diff/`](../../consul/sdk-diff/README.md).

Behaviour A/B (Phase 1) lives in [`../sdk-ab/`](../sdk-ab/). This harness is
advisory/report-only: not part of `--full` or CI, and its scripts exit 0.

## Layout

- `proxy/` — Go HTTP proxy: routes `/openapi/*` to portal, `/apps/*` to
  adminservice, everything else to configservice; records raw C2S/S2C bytes
  into `apollo-http.jsonl` when `CAPTURE_DIR` is set. Long polls stream through
  without buffering.
- `scripts/gen_compose.py` — baseline (MySQL + config/admin/portal + proxy) and
  batata (single-port plugin + proxy) projects. Batata's service registry URI
  is pointed at the proxy so `/configs` traffic is captured too. Both sides
  also publish direct host ports for the state probe (bypassing the proxy).
- `scripts/state_scenarios.py` — fixed-identity (`sdkdiff-`) OpenAPI/admin
  driver executed through the proxy after the Java suite.
- `scripts/state_probe.py` — direct DB-backed admin GET probe of the persisted
  terminal state, with `STATE_HEALTH` diagnostics and scope counters.
- `scripts/state_diff.py` — zero-filter field-level A/B diff plus per-side
  pre/post-restart consistency.
- `scripts/run_ab.sh <run-id>` — fresh project/port/data dir per side, always
  exits 0, writes `reports/compat-apollo-sdk-diff/<run-id>/`.
- `scripts/analyze.py` — Apollo-specific normalization of generated IDs,
  release keys, timestamps, volatile headers and long-poll exchanges.

## Run

```bash
bash compat/apollo/sdk-diff/scripts/build_images.sh
bash compat/apollo/sdk-diff/scripts/run_ab.sh <run-id>
cat reports/compat-apollo-sdk-diff/<run-id>/summary.txt
```

Output: `auth-off/{baseline,batata}/captures/apollo-http.jsonl`,
`auth-off/batata/response-diff.tsv`, `latency-summary.tsv`,
`response-diff-summary.txt`, `auth-off/{baseline,batata}/state/{pre,post}.json`,
`auth-off/batata/state/state-diff.tsv`, `state-diff.jsonl`,
`state-diff-summary.txt`, `state-restart-diff.tsv` and the aggregate
`summary.txt`.

## Wire method and caveats

- `REGRESSION`-style gating does not apply here; this is a report-only wire
  comparison. `RAW_EQUAL` / `SEMANTIC_EQUAL` are normalized matches;
  `MISMATCH` compares equal field shapes with different values;
  `BASELINE_ONLY` / `COMBO_ONLY` are shape-only differences.
- Random app/namespace IDs, release keys and timestamps are normalized; config
  keys/values, HTTP status and semantic error messages are preserved.
- Long polls are tagged by `notificationId` / `messages` query keys so their
  cardinality does not pollute plain exchanges.
- The suite was authored against batata semantics, so `COMBO_ONLY` is not proof
  of upstream compatibility. Use the behaviour A/B verdicts in
  `reports/compat-apollo-sdk-ab/` for per-case semantics.

## Persisted-state plane

`state_probe.py` probes each side directly on dedicated host ports (never
through the proxy and never through the Apollo SDK cache). It reads upstream
adminservice DB-backed GET endpoints (`/apps/sdkdiff-app` — a direct lookup,
because upstream's `/apps` is pageable and truncates the curated app behind the
Java suite's random apps — `/apps/{appId}/appnamespaces`,
`/apps/{appId}/clusters`, and per-namespace `items`, `items/deleted`, `commit`,
`releases/all`, `releases/active`, `releases/latest`, `releases/histories`,
`lock`, `branches`); batata's single-port plugin serves the same admin surface
over its embedded/SQL store. Snapshots are taken before and after restarting
the registry services (MySQL data volume and batata data volume are retained),
so `RESTART_CONSISTENCY_BASELINE` / `RESTART_CONSISTENCY_COMBO` prove the
terminal state was really persisted rather than held in memory.

Because the Java suite generates random `test-app-*` / `test-ns-*` identities,
`state_scenarios.py` writes a fixed set of entities through the proxy on both
sides after the suite:

| # | Scenario | Persisted entity |
|---|---|---|
| 1 | `create-app` | `apps` (`sdkdiff-app`) |
| 2 | `create-namespace` | `appnamespaces` (`sdkdiff-ns`, properties) |
| 3 | `create-cluster` | `clusters` (`sdkdiff-cluster`) |
| 4 | `create-item-k1/k2/k3` | `items` (`sdkdiff.k1..k3`) |
| 5 | `update-item-k1` | `items` + `commits` |
| 6 | `publish-release-1` | `releases`, `active_releases`, `latest_releases`, `release_histories` |
| 7 | `delete-item-k3` | `deleted_items` / deleted item |
| 8 | `publish-release-2` | second release + commit + history |

The curated driver deliberately avoids upstream's portal-side namespace lock
write, which is not reachable through the shared wire proxy (the proxy routes
`/apps/*` to adminservice). Batata's app/cluster creation now instantiates the
default `application` `AppNamespace` and namespaces, matching upstream.

`state_probe.py` scopes rows to the curated `sdkdiff-app`, `default` /
`sdkdiff-cluster` clusters and `application` / `sdkdiff-ns` namespaces, and
records skipped rows plus tolerated empty/404 optional projections
(`commit`, `releases/active`, `releases/latest`, `releases/histories`, `lock`,
`branches`, `items/deleted`) in `STATE_HEALTH.scope` rather than silently
ignoring them. An empty or failing probe is never proof of parity.

`state_diff.py` aligns entities by **business natural keys** (`appId`,
`name`, `clusterName`, `namespaceName`, `key`, `releaseTitle`, plus stable
occurrence where no client-supplied identity exists), never by generated
database IDs or array positions. It emits **every** differing field verbatim —
values, comments, flags, timestamps, generated IDs, one-sided fields and
one-sided entities. Nothing is whitelisted or normalized away at collection or
diff time; `state-diff-summary.txt` only *labels* rows
(`EXPECTED_SCHEMA_SKEW` vs `DEFECT_CANDIDATE`). `EXPECTED_SCHEMA_SKEW` covers
generated `id` / `namespaceId` / `releaseId` / `previousReleaseId`,
`releaseKey`, wall-clock fields, and nested JSON values (e.g.
`commits.changeSets`, `release_histories.content`) whose only differences are
those generated IDs and clocks; any structural or semantic difference inside
those nested values remains a `DEFECT_CANDIDATE`. All evidence rows remain in
`state-diff.tsv` / `.jsonl`.

## Convergence findings

### Initial discovery (`20261230-apollo-state-v2`, advisory)

- Curated state scenarios: baseline 10/10 PASS, batata 10/10 PASS.
- Direct probes report `STATE_HEALTH=OK` on both sides before and after restart
  (baseline 41 endpoints, batata 23 endpoints, 0 errors); aggregate
  `STATE_HEALTH=OK` with `RESTART_CONSISTENCY_BASELINE=OK` and
  `RESTART_CONSISTENCY_COMBO=OK` (`persisted_diff_rows=0` on both).
- Zero-filter A/B diff: `RAW_EQUAL=57`, `FIELD_DIFF=30`,
  `FIELD_ONLY_BASELINE=18`, `FIELD_ONLY_COMBO=7`,
  `ENTITY_ONLY_BASELINE=11`, `ENTITY_ONLY_COMBO=3`;
  `DEFECT_CANDIDATE=37`, `EXPECTED_SCHEMA_SKEW=32`.
- Actionable defects: missing `commits` rows, missing `items.namespaceId`,
  `NamespaceDTO` extra `format` / `isPublic` / `comment`, missing
  `dataChangeLastModifiedBy`, `/releases/active` single latest instead of list,
  missing `release_histories`, `items/deleted` derivation, Gson `changeSets`
  shape, and `configurations` key ordering.

### Final convergence (`20261230-apollo-state-v6`, advisory)

After aligning batata's Apollo server DTOs, audit fields, cluster/app
namespace bootstrapping, commit persistence, release/history semantics and
timestamp granularity with upstream Apollo 3.1.0:

- Curated state scenarios: baseline 10/10 PASS, batata 10/10 PASS.
- Direct probes on the rebuilt `batata-compat:local` image: `STATE_HEALTH=OK`
  on both sides (41 endpoints, 0 errors), `RESTART_CONSISTENCY_BASELINE=OK`
  and `RESTART_CONSISTENCY_COMBO=OK` (`persisted_diff_rows=0` on both).
- Zero-filter A/B diff: `RAW_EQUAL=139`, `FIELD_DIFF=65`,
  `FIELD_ONLY_BASELINE=7`, `FIELD_ONLY_COMBO=5`,
  `DEFECT_CANDIDATE=0`, `EXPECTED_SCHEMA_SKEW=77`.
- All 77 remaining differences are generated database IDs (`id`,
  `namespaceId`, `releaseId`, `previousReleaseId`), generated release keys,
  wall-clock timestamps / timezone formatting, or nested ID/clock-only skew
  inside `commits.changeSets` and `release_histories.content`. Every raw row
  remains in `state-diff.tsv` / `.jsonl`.

Requires `batata-compat:local` rebuilt from the HEAD under test and the shared
`batata-apollo-ab-proxy:local` / `batata-sdk-ab-apollo-java:local` images. See
`../sdk-ab/README.md` for the Podman/DNS requirements.
