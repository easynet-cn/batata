# Apollo SDK behavior A/B (advisory)

Compares the **unmodified** `sdk-tests/apollo-java-tests` suite against upstream
Apollo 3.1.0 and batata. Auth profile: **auth-off equivalent** (suite sends
`Authorization: admin`; upstream is seeded with a literal consumer token
`admin`). This harness is advisory and does not participate in `--full`.

## Layout

- `scripts/gen_compose.py` — generates an isolated compose project per side.
  - baseline: MySQL 8.4 + `apollo-configservice:3.1.0` +
    `apollo-adminservice:3.1.0` + `apollo-portal:3.1.0` + routing proxy +
    SDK runner.
  - batata: `batata-compat:local` (standalone/embedded, Apollo plugin on 8080)
    + SDK runner.
- `scripts/build_images.sh` — builds `batata-apollo-ab-proxy:local` and
  `batata-sdk-ab-apollo-java:local`. The runner context is filtered because
  the repo `.containerignore` excludes `sdk-tests/`.
- `scripts/run_ab.sh <run-id>` — runs both sides in fresh projects, copies
  Surefire reports into `reports/compat-apollo-sdk-ab/<run-id>/`, always exits 0.
- `scripts/compare_behavior.py` — canonical verdicts from
  `compat/_shared/behavior_verdict.py`.

## Run

```bash
bash compat/apollo/sdk-ab/scripts/build_images.sh
# batata-compat:local must be rebuilt from the HEAD under test; see
# compat/consul/sdk-ab/README.md for the offline-cache recipe.
bash compat/apollo/sdk-ab/scripts/run_ab.sh <run-id>
cat reports/compat-apollo-sdk-ab/<run-id>/summary.txt
```

Report layout: `auth-off/{baseline,batata}/results/surefire/`,
`auth-off/behavior-diff.tsv`, `auth-off/behavior-summary.txt`, `summary.txt`.

Focused triage (runner image only):

```bash
COMPOSE_PROJECT_NAME=apollo-debug APOLLO_PORT=19240 RESULT_DIR=$PWD/data/apollo-debug/results \
  podman compose -p apollo-debug -f data/apollo-debug/compose.yml run --rm \
  -e SUITE_TEST_FILTER=ApolloAppTest,ApolloConfigPullTest sdk-runner
```

## Environment requirements and gotchas

- Podman Compose here uses the external `docker-compose` provider. Start the
  gateway with `up -d <gateway>` and then run the suite with
  `compose run --rm sdk-runner`; running the suite as a normal `up` service
  starts it before compose DNS aliases are usable and yields
  `UnknownHostException` on both sides.
- The proxy must route `/openapi/*` to portal, `/apps/*` to adminservice and
  everything else to configservice. `APOLLO_ADMIN_URL` must be set.
- `APOLLO_SERVICE_REGISTRY_URI=http://batata:8080` is required on the batata
  side; the default `http://127.0.0.1:8080` is unreachable from the runner and
  makes the Java client return an empty config without an exception.
- SQL seeds must be bind-mounted from a repo-local absolute path; `/tmp` is not
  visible inside the Podman VM.
- Upstream auth equivalence requires seeded `Users` (`test`, `Test Owner`),
  `Consumer`/`ConsumerToken` (`admin`) and a `CreateApplication` role grant.
- `GAIN` is not proof of compatibility: the suite was authored against batata
  semantics. `REGRESSION = 0` is the useful signal. See
  `reports/compat-apollo-sdk-ab/20261217-auth-off-v6/findings.md` for the
  source-backed triage of all six GAIN cases.

## Full-suite persisted-state plane (Phase 1)

`run_ab.sh` now publishes direct config/admin ports (`APOLLO_ADMIN_DIRECT_PORT`,
default `19320`/`19321`) and probes the complete backing store after the 39-case
Java SDK suite, with no curated `sdkdiff-` identity filter
(`state_probe.py --full-suite`). `compat/_shared/storage_diff.py
--align-generated` aligns rows whose test-generated app/namespace/cluster IDs
and wall-clock timestamps differ between the two independent runs, classifies
only those dynamic fields as `EXPECTED_SCHEMA_SKEW`, and emits every other
differing field or unmatched entity as a zero-filter `DEFECT_CANDIDATE` row in
`storage-diff.tsv` / `storage-diff-summary.txt`.

The batata side also runs through a recording proxy (`batata-apollo-ab-proxy:local`)
and direct config/admin ports (`APOLLO_CONFIG_DIRECT_PORT`, `APOLLO_ADMIN_DIRECT_PORT`)
serve the persisted-state probe. `compat/apollo/sdk-diff/scripts/analyze.py`
produces the full-suite response/wire diff in `wire-summary.txt`.
