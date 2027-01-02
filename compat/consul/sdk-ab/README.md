# Consul SDK behaviour A/B comparison (advisory)

Runs the **unmodified** `sdk-tests/consul-go-tests` suite (`consul/api` v1.35.1,
538 cases) against upstream Consul **2.1.1** and batata, under two ACL profiles,
and produces a per-case behaviour report.

This is **Phase 1** of the Consul compatibility harness. Phase 2 (HTTP wire A/B
via a recording proxy) and Phase 3 (shared-harness extraction) are described in
the plan; this directory currently implements behaviour A/B only.

This harness is **advisory/report-only**. It is not part of `--full` or any CI
gate, and its scripts always exit 0.

## Why this exists

`docs/compat/consul/` is a hand-maintained inventory. This harness makes the
**actual behaviour** of the two servers the source of truth: same suite, same
deployment shape, same SDK — differences are measured, not asserted from
documents.

## ACL profiles

Both profiles configure the two sides equivalently, so a difference is a
server behaviour difference rather than a config difference:

| profile | upstream Consul | batata |
|---|---|---|
| `acl-off` | `acl.enabled=false` (Consul dev default) | `--batata.plugin.consul.acl.enabled=false` (shipped default) |
| `acl-on` | `acl.enabled=true`, `default_policy=deny`, `initial_management=root` | `acl.enabled=true`, `initial_management=root` (`RulePolicy::Deny` default) |

Both matter:

- `acl-off` is the real default deployment and keeps non-ACL cases clean.
- `acl-on` is where the ~34 `t.Skip("ACL not enabled or not supported")` cases
  actually execute, along with token enforcement paths. As with Nacos auth,
  ACL is part of SDK behaviour and cannot be left out of a compatibility check.

Upstream's ACL default policy is explicitly set to `deny` because batata's ACL
service uses `RulePolicy::Deny`; leaving upstream at its `allow` default would
make no-token cases diverge for configuration reasons. Upstream's
`limits.http_max_conns_per_client` is raised from its 2.x default of 200 to 8192
because the suite exceeds it; otherwise upstream emits HTTP 429s that batata
never emits, and the A/B would measure the upstream rate limiter rather than
server behaviour.

Only standalone shape is exercised: `cluster_test.go` skips unless
`CONSUL_CLUSTER_NODE1/2/3` are set, and neither side advertises them.

## Layout

```text
compat/consul/sdk-ab/
├── README.md
├── .gitignore
├── Containerfile.go        # wraps sdk-tests/consul-go-tests (go test -json -> /results)
└── scripts/
    ├── build_images.sh     # build the runner image from the unmodified suite
    ├── gen_compose.py      # per (combo, acl) compose: consul/batata + sdk-runner
    ├── run_ab.sh           # 4 runs, collect results, generate report
    └── compare_behavior.py # per-case PASS/FAIL A/B (go test JSON)
```

## Isolation from other harnesses

| Dimension | consul sdk-ab | nacos sdk-ab | nacos sdk-diff / yudao |
|---|---|---|---|
| data / reports | `data\|reports/compat-consul-sdk-ab/` | `compat-sdk-ab/` | `compat-sdk-diff/`, `compat-yudao/` |
| compose project | `sdkabc-<acl>-<combo>-<run>` | `sdkab-<lang>-<combo>-<run>` | `sdkdiff-*`, `ydc_*` |
| network | project-scoped `sdkabc-...-net` | `sdkab-...-net` | `sdkdiff-*-net`, `ydcompat-net` |
| host ports | 19120–19123 | 19048–19051 | 18848–18855, 18948/18949, 48080–48087 |
| runner image | `batata-sdk-ab-consul-go:local` | `batata-sdk-ab-{java,go}:local` | `batata-sdk-diff-runner:local`, yudao images |
| batata image | `batata-compat:local` (rebuilt from current HEAD) | same | same |

No volumes, networks or ports are shared with the Nacos harnesses.

## Prerequisites

- `podman` + `podman compose`
- upstream image `docker.io/hashicorp/consul:2.1.1`
- batata image `batata-compat:local`, rebuilt from the current HEAD so the
  embedded version constants (`2.1.1`) and `conf/` match the source
- Go runner image built from the unmodified suite (needs Go >= 1.27 because
  `go.mod` now declares `go 1.26.10`)

## Run

```bash
# one-time: rebuild the batata image from current HEAD
podman build -f Containerfile -t batata-compat:local .

# one-time: pull upstream + build the runner image
podman pull docker.io/hashicorp/consul:2.1.1
bash compat/consul/sdk-ab/scripts/build_images.sh

# advisory A/B (upstream 2.1.1 vs batata, both ACL profiles)
bash compat/consul/sdk-ab/scripts/run_ab.sh 20261216-130000

# report
cat reports/compat-consul-sdk-ab/20261216-130000/summary.txt
```

The four runs execute sequentially and each tears down its own stack:

| run | server | ACL |
|---|---|---|
| acl-off-baseline | upstream 2.1.1 | off |
| acl-off-batata | batata | off |
| acl-on-baseline | upstream 2.1.1 | on |
| acl-on-batata | batata | on |

## Reading the reports

`reports/compat-consul-sdk-ab/<run>/<acl>/behavior-diff.tsv` has one row per
case; `behavior-summary.txt` has the counts. Per-case verdicts use the same
vocabulary as `compat/nacos/sdk-ab`:

- `BOTH_PASS` / `BOTH_FAIL` / `BOTH_SKIP` — shared outcome.
- `REGRESSION` — baseline passed, batata failed. **This is the signal.**
- `GAIN` — baseline failed, batata passed.
- `BASE_ONLY` / `COMBO_ONLY` — case present on one side only (suite-shape
  differences, ACL skips, upstream-only enterprise features); triage before
  calling these defects.

Important caveat: `consul-go-tests` was authored against batata's simplified
semantics, not upstream Consul 2.1.1. A first upstream run showed hundreds of
baseline failures in areas where the two servers genuinely differ (e.g. agent
service health defaults to `passing` in batata but `critical` on upstream until
a check passes; config-entry / discovery-chain / filter APIs are not equivalent).
Those surface as `GAIN` (baseline fail, batata pass), not `REGRESSION`. Treat
`REGRESSION` as the primary signal and triage `GAIN` / `BOTH_FAIL` separately —
a large `GAIN` count means the suite encodes batata-specific expectations and
is not a faithful upstream conformance test for that area.

`behavior-summary.txt` also records `suite.rc` per run through the top-level
`summary.txt`; a non-zero rc means the suite aborted early and its case counts
are incomplete.

## Full-suite persisted-state plane (Phase 1)

After each ACL profile's 540-case Go SDK suite, `run_ab.sh` probes the registry
directly with `compat/consul/sdk-diff/scripts/state_probe.py` using full-suite
scope (`--name-prefix "" --key-prefix "" --node-name "" --expect-min-kv 0`), so
no `sdkdiff-` identity filter hides state written by the SDK suite. The two
snapshots are compared verbatim by `compat/_shared/storage_diff.py` into
`<acl>/storage-diff.tsv` and `<acl>/storage-diff-summary.txt`, with headline
counts in `state-analyzer.txt` and `summary.txt`.

With the Phase-2 recording proxy (`compat-proxy`) in front of both registries,
`compat/consul/sdk-diff/scripts/analyze.py` produces the full-suite response/wire
diff in `wire-summary.txt`, alongside the full-suite persisted-state plane.
