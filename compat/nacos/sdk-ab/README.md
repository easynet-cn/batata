# Nacos SDK cross-language A/B comparison (advisory)

Runs the **unmodified** `sdk-tests` suites (`nacos-java-tests`, `nacos-go-tests`)
against upstream Nacos **3.3.1** and batata through the same recording proxy
used by [`sdk-diff`](../sdk-diff/), then produces three report layers:

1. **Behaviour A/B** — per-case PASS/FAIL between baseline and batata, from
   Surefire XML and `go test -json`. A case that passes on upstream and fails
   on batata (`REGRESSION`) is the actionable signal.
2. **Per-language wire A/B** — field-level diff of recorded HTTP + gRPC
   payloads, reusing `sdk-diff`'s analyzer verbatim.
3. **Cross-language wire shape** — compares the field *names* emitted for the
   same exchange between the Java and Go SDK, on each side. Java serialization
   is more permissive than Go; this shows whether batata's wire face works for
   one SDK but not the other.

This harness is **advisory/report-only**. It is not part of `--full` or any CI
gate, and its scripts always exit 0.

## Why this exists

`docs/compat/` is a hand-maintained inventory and its notes can go stale
(e.g. `NacosConfigTagTest` once said "not supported in batata" while all six
tag cases were already passing). This harness makes the **actual behaviour**
of the two servers the source of truth: same suites, same deployment shape,
same proxy — differences are measured, not asserted from documents.

## Layout

```text
compat/nacos/sdk-ab/
├── README.md
├── .gitignore
├── Containerfile.java       # wraps sdk-tests/nacos-java-tests (Surefire XML -> /results)
├── Containerfile.go         # wraps sdk-tests/nacos-go-tests (go test -json -> /results)
└── scripts/
    ├── build_images.sh      # build both runner images from the unmodified suites
    ├── gen_compose.py       # per (combo, lang) compose: nacos + proxy + sdk-runner
    ├── run_ab.sh            # 4 runs, collect results + captures, generate reports
    ├── compare_behavior.py  # per-case PASS/FAIL A/B
    └── compare_wire.py      # per-language A/B + cross-language shape diff
```

## Isolation from other harnesses

| Dimension | sdk-ab | sdk-diff | yudao |
|---|---|---|---|
| data / reports | `data\|reports/compat-sdk-ab/` | `compat-sdk-diff/` | `compat-yudao/` |
| compose project | `sdkab-<lang>-<combo>-<run>` | `sdkdiff-...` | `ydc_...` |
| network | project-scoped `sdkab-net` | `sdkdiff-...-net` | `ydcompat-net` |
| host ports | 19048–19051 | 18948/18949 | 18848–18855, 48080–48087 |
| runner images | `batata-sdk-ab-{java,go}:local` | `batata-sdk-diff-runner:local` | yudao images |
| proxy / batata image | shared **read-only** `batata-sdk-diff-proxy:local`, `batata-compat:local` | same | same |

Only the immutable proxy and batata images are shared; no volumes, networks or
ports are shared.

## Prerequisites

- `podman` + `podman compose`
- baseline image `docker.io/nacos/nacos-server:v3.3.1` and `batata-compat:local`
  (build the latter via the yudao harness or as documented in `compat/README.md`)
- the recording proxy image `batata-sdk-diff-proxy:local`

## Run

```bash
# one-time: build the two runner images from the unmodified sdk-tests suites
bash compat/nacos/sdk-ab/scripts/build_images.sh

# if the proxy image is missing, build it once via sdk-diff
bash compat/nacos/sdk-diff/scripts/build_images.sh

# full advisory A/B (baseline 3.3.1 vs batata, both SDK languages)
bash compat/nacos/sdk-ab/scripts/run_ab.sh 20261215-130000

# report
cat reports/compat-sdk-ab/20261215-130000/summary.txt
```

The four runs execute sequentially and each tear down its own stack:

| run | server | suite |
|---|---|---|
| java-baseline | upstream 3.3.1 | `nacos-java-tests` (499 cases) |
| java-batata | batata | `nacos-java-tests` |
| go-baseline | upstream 3.3.1 | `nacos-go-tests` (33 cases) |
| go-batata | batata | `nacos-go-tests` |

## Reading the reports

- `behavior-diff.tsv` / `behavior-summary.txt` (per language):
  `REGRESSION = baseline PASS / batata FAIL` is the signal to investigate.
  `BASE_ONLY` / `COMBO_ONLY` include suite-shape differences (batata-only
  cases, SDK-side disabled cases) and need triage before being called defects.
- `response-diff.tsv` / `capture-health.txt` (per language): field-level wire
  verdicts. Pairing is chronological within a gRPC stream and compatible by
  request type; an `ErrorResponse` can therefore be paired to a typed request.
  `RAW_EQUAL` / `SEMANTIC_EQUAL` are normalized matches; `COUNT_MORE` /
  `COUNT_LESS` mean both sides emitted the same payload a different number of
  times; `MISMATCH` compares the same field shape with different values;
  `BASELINE_ONLY` / `COMBO_ONLY` are shape-only differences needing review.
- `latency-summary.tsv` (per language): advisory p50/p90/max from proxy
  monotonic timestamps. It is diagnostic only and never affects a verdict.
- `cross-lang.tsv`: exchanges where the two SDKs emit different field sets.

Baseline deployment: **auth on on both sides**. Auth is part of SDK behaviour
(login, token refresh, gRPC auth headers, auth-failure paths), so disabling it
would remove exactly the coverage this harness exists to compare. Nacos 3.3.x
splits auth into three scopes, so baseline sets `NACOS_AUTH_ENABLE`,
`NACOS_AUTH_ADMIN_ENABLE`, `NACOS_AUTH_CONSOLE_ENABLE` all to `true` plus
`NACOS_CORE_API_COMPATIBILITY_ADMIN_ENABLED=true`; batata uses the matching
`--batata.core.auth.*.enabled=true` flags and a shared JWT secret.

Both runners bootstrap the admin user as `nacos/nacos` through
`/nacos/v3/auth/user/admin` before starting the suite, so the credentials
hard-coded in `sdk-tests` are real on both sides. The bootstrap call goes
straight to the registry (`nacos:8848`), not through the recording proxy;
tokens and passwords are redacted by the analyzer. Using the legacy
`nacos.core.auth.*` env names on 3.3.x leaves admin auth inconsistent — avoid
that. Auth-plugin-specific cases (e.g. AK/SK) remain out of scope for A/B and
are reported as known gaps.
