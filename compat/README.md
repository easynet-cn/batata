# Executable Compatibility Harnesses

This directory hosts **runnable A/B compatibility harnesses** that exercise
batata against upstream protocol implementations under real client workloads.
It is distinct from [`docs/compat/`](../docs/compat/), which is the
hand-maintained feature/test inventory and the source of truth for compatibility
tracking metrics.

## Layout

```text
compat/
├── README.md          # This file: harness index and conventions
├── apollo/
│   ├── sdk-ab/        # Apollo Java SDK behaviour A/B vs upstream (advisory)
│   └── sdk-diff/      # Apollo HTTP wire + persisted-state A/B (advisory)
├── consul/
│   ├── sdk-ab/        # Consul Go SDK behaviour A/B vs upstream (advisory)
│   └── sdk-diff/      # Consul HTTP wire + persisted-state A/B (advisory)
└── nacos/
    ├── yudao/         # Nacos compatibility via the yudao-cloud client stack
    ├── sdk-diff/      # Nacos SDK A/B wire diff vs upstream (advisory)
    ├── sdk-ab/        # Cross-language SDK behaviour + wire A/B (advisory)
    └── ai-diff/       # Nacos AI console business-workflow A/B (advisory)
```

## Conventions

- Harnesses here are not part of batata's own CI/test gates unless explicitly
  wired into CI; they are reproducible evidence runs.
- The protocol being tested determines the first-level directory (`nacos/`,
  `consul/`, `apollo/`). The real client/project used to drive
  the traffic is the second-level directory.
- Response diffing is report-only: analyzer verdicts never change a combo's
  behavioural PASS/FAIL result.
- Runtime data and reports are written under `<repo>/data/` and
  `<repo>/reports/` and are git-ignored. Historical output prefixes such as
  `compat-yudao` are kept stable even if harness source directories are
  reorganized.

## Current harnesses

- [`compat/nacos/yudao/`](nacos/yudao/) — runs yudao-cloud `master-jdk25`
  against upstream Nacos 3.3.2 and batata across the six deployment
  combos, with raw HTTP/gRPC capture and offline field-level response diffing.
  See its [README](nacos/yudao/README.md) for scope, PASS definition and
  recorded findings.
- [`compat/nacos/sdk-diff/`](nacos/sdk-diff/) — runs a fixed set of curated
  scenarios through the official Nacos Java SDK against upstream Nacos 3.3.x
  and batata, with a recording proxy and offline field-level wire diff.
  Advisory/report-only (not a CI gate). See its
  [README](nacos/sdk-diff/README.md) for the A/B method and recorded findings.
- [`compat/nacos/ai-diff/`](nacos/ai-diff/) — runs 51 deterministic AI business
  steps across five surfaces (console CRUD/lifecycle, admin ZIP upload/download,
  `/v3/client/ai/*`, `.well-known` skills discovery with Java-compatible archive
  digests, and a hermetic import pipeline) plus 6 post-restart readback steps
  against upstream Nacos 3.3.2 and batata through the `sdk-diff` recording
  proxy; compares behaviour, normalized responses and `ab-compat-`-filtered AI
  state deltas so upstream's built-in AI seed rows do not create false
  divergence. Scenarios are derived from upstream controller tests at pinned
  commit `0663cd1e`. Advisory/report-only (latest: 46 PASS / 5 OBSERVATION /
  0 RESPONSE_DIFF). See its [README](nacos/ai-diff/README.md) for details.
- [`compat/nacos/sdk-ab/`](nacos/sdk-ab/) — runs the **unmodified** Java and Go
  `sdk-tests` suites against upstream Nacos 3.3.2 and batata through the
  recording proxy, producing per-case behaviour A/B, per-language wire diff,
  and cross-language wire shape comparison. Advisory/report-only (not a CI
  gate). See its [README](nacos/sdk-ab/README.md) for details.
- [`compat/consul/sdk-ab/`](consul/sdk-ab/) — runs the **unmodified**
  `consul-go-tests` suite against upstream Consul 2.1.1 and batata under both
  ACL-off and ACL-on profiles, producing per-case behaviour A/B. Advisory/
  report-only (not a CI gate). See its [README](consul/sdk-ab/README.md).
- [`compat/consul/sdk-diff/`](consul/sdk-diff/) — runs the same suite plus
  curated deterministic state scenarios through a dumb HTTP 8500 recording
  proxy, diffs the captured wire with a Consul-specific normalization profile,
  and compares persisted terminal state directly (zero-filter field diff +
  pre/post-restart consistency). Advisory/report-only. See its
  [README](consul/sdk-diff/README.md).
- [`compat/apollo/sdk-ab/`](apollo/sdk-ab/) — runs the **unmodified**
  `apollo-java-tests` suite against an upstream Apollo 3.1.0 stack
  (configservice + adminservice + portal + MySQL) and batata under an
  auth-off-equivalent profile, producing per-case behaviour A/B. Advisory/
  report-only (not a CI gate). See its [README](apollo/sdk-ab/README.md).
- [`compat/apollo/sdk-diff/`](apollo/sdk-diff/) — runs the same suite plus
  curated deterministic state scenarios through a dumb HTTP recording proxy,
  diffs the captured wire with an Apollo-specific normalization profile, and
  compares persisted terminal state directly (zero-filter field diff +
  pre/post-restart consistency). Advisory/report-only. See its
  [README](apollo/sdk-diff/README.md).
