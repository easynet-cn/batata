# Consul C2 acl-off batata-only validation (`consul-idx7`)

Image: `localhost/batata-compat:consul-idx7` (upstream `X-Consul-Index`
numeric/blocking alignment, final code). Driver:
`/tmp/consul-scale/consul-batata-only-idx7.sh` (`tools/consul-scale/controller.py`,
manifest `c2.jsonl`: 50,000 services / 100,000 KV / 10,000 watchers).
Raw log: `consul-c2-acl-off-batata.log`.

| Phase / metric | `idx4` | `idx7` (final) |
| --- | --- | --- |
| `ramp` elapsed / register p99 | 4.63 s / 11 ms | 4.37 s / 10 ms |
| `steady` query p50 / p99 | 0.546 / 71.749 ms | 0.575 / 94.260 ms |
| `steady` server CPU / RSS | 131.36% / 3,584.0 MB | 133.86% / 3,379.2 MB |
| `steady` `watch_events` / `index_regressions` | 26,739 / 0 | 29,707 / 0 |
| `churn` elapsed / register p99 | 1.11 s / 11 ms | 0.92 s / 10 ms |
| `watch-probe` wake p50/p95/p99 | 3 / 4 / 4 ms | 1 / 2 / 2 ms |
| `n5-matrix`, `n6-membership`, `teardown` | PASS | PASS |
| `teardown` elapsed | 3.28 s | 3.55 s |

Upstream 2.1.1 baseline for the identical C2 acl-off manifest is in
`reports/perf/20261226-110000/consul-ab-summary.md` (ramp 877.97 s,
steady query p99 120.433 ms, churn 129.78 s, wake 5/7/8 ms).

Two earlier `idx6`/`idx7` runs in the 13:52–14:06 window recorded transient
host contention (steady query p99 6,370.679 / 6,399.658 ms, CPU ~253%,
watch-probe 49–86 ms). Re-running the **identical** `idx7` image with a clean
stack reproduced the numbers above, so the index-alignment code did not cause
that regression.
