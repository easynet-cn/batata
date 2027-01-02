# Shared compatibility harness pieces

Protocol-agnostic helpers extracted in Phase 3 of the Consul harness work.

- `behavior_verdict.py` — canonical per-case verdict table and `go test -json`
  parser for advisory behaviour A/B harnesses. `compat/consul/sdk-ab` imports it.
- `defect_ledger.py` + `defect-ledger.json` — fail-closed accounting of upstream
  A/B findings. `defect_ledger.py --check` extracts aggregate `REGRESSION`,
  `MISMATCH`, `DEFECT_CANDIDATE`, `SHARED_CONTRACT_DEFECT`,
  `DISTINCT_SDK_WIRE_DEFECTS` and AI diff signals from the latest report of
  every harness, and requires each positive signal to have a ledger entry with
  an upstream pin, rationale, repository anchor and count cap. Unclassified
  signals, cap overruns and any non-zero hard-fail signal block `stage_check`
  in `scripts/regression.sh`. `--self-test` proves the fail-closed behaviour
  hermetically.
- `storage_diff.py` — zero-filter full-suite persisted-state diff with optional
  `--align-generated` semantic alignment for test-generated IDs/timestamps.
- `protocol-replay.json` + `protocol_replay_check.py` — upstream-replay coverage
  map for every non-SDK protocol/wire test file (harness or explicit
  `NO_UPSTREAM_EQUIVALENT` rationale).
- `golden_regressions.json` + `golden_regression_check.py` — links each
  comparison-discovered defect to its fix commit and an executable
  upstream-anchored test.
- `potential_defects.json` + `potential_defects_check.py` — tracks non-binary
  observations (push counts, latency, upstream staleness, entity-only
  projections) with evidence and status.
- `scripts/regression.sh --compat` runs all five compatibility checks plus
  `scripts/compat_check.py` in under a second, for fast pre-commit validation
  of advisory harness / doc changes.

The Nacos harnesses (`compat/nacos/sdk-ab`, `compat/nacos/sdk-diff`) intentionally
keep their own copies: they carry recorded evidence and are not refactored as
part of this work. New harnesses should import from here instead.
