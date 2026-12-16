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
└── nacos/
    ├── yudao/         # Nacos compatibility via the yudao-cloud client stack
    ├── sdk-diff/      # Nacos SDK A/B wire diff vs upstream (advisory)
    └── sdk-ab/        # Cross-language SDK behaviour + wire A/B (advisory)
```

## Conventions

- Harnesses here are not part of batata's own CI/test gates unless explicitly
  wired into CI; they are reproducible evidence runs.
- The protocol being tested determines the first-level directory (`nacos/`,
  later `consul/`, `apollo/` as needed). The real client/project used to drive
  the traffic is the second-level directory.
- Response diffing is report-only: analyzer verdicts never change a combo's
  behavioural PASS/FAIL result.
- Runtime data and reports are written under `<repo>/data/` and
  `<repo>/reports/` and are git-ignored. Historical output prefixes such as
  `compat-yudao` are kept stable even if harness source directories are
  reorganized.

## Current harnesses

- [`compat/nacos/yudao/`](nacos/yudao/) — runs yudao-cloud `master-jdk25`
  against upstream Nacos 3.0.3 / 3.3.0 and batata across the six deployment
  combos, with raw HTTP/gRPC capture and offline field-level response diffing.
  See its [README](nacos/yudao/README.md) for scope, PASS definition and
  recorded findings.
- [`compat/nacos/sdk-diff/`](nacos/sdk-diff/) — runs a fixed set of curated
  scenarios through the official Nacos Java SDK against upstream Nacos 3.3.x
  and batata, with a recording proxy and offline field-level wire diff.
  Advisory/report-only (not a CI gate). See its
  [README](nacos/sdk-diff/README.md) for the A/B method and recorded findings.
- [`compat/nacos/sdk-ab/`](nacos/sdk-ab/) — runs the **unmodified** Java and Go
  `sdk-tests` suites against upstream Nacos 3.3.1 and batata through the
  recording proxy, producing per-case behaviour A/B, per-language wire diff,
  and cross-language wire shape comparison. Advisory/report-only (not a CI
  gate). See its [README](nacos/sdk-ab/README.md) for details.
