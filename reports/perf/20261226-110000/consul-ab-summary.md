# Consul Plugin Large-Scale A/B Summary (20261226-110000)

Upstream anchor: **HashiCorp Consul 2.1.1** (`docker.io/hashicorp/consul:2.1.1`),
client SDK: `github.com/hashicorp/consul/api` v1.35.1 (unmodified).
Harness: `tools/consul-scale/`; plan: `docs/perf/consul-scale-plan.md`.
Both sides run identical manifests and phases with no proxy in the server data path.

## Tier c1 / acl-off

| Phase | upstream 2.1.1 | batata |
| --- | --- | --- |
| preflight | PASS | PASS |
| ramp | PASS (4.73s, svc=2000, kv=5000, reg p99=2151ms) | PASS (0.25s, svc=2000, kv=5000, reg p99=37ms) |
| steady | query p99=1.39ms, ttl/s=458.00, cpu≤60.15%, mem≤164.90MB | query p99=1.11ms, ttl/s=16.00, cpu≤14.94%, mem≤194.40MB |
| churn | PASS | PASS |
| watch-probe | p50/p95/p99=10/12/13ms, events=300 | p50/p95/p99=18/19/19ms, events=300 |
| n5-matrix | PASS | PASS |
| n6-membership | PASS | PASS |
| teardown | PASS | PASS |

N5 fault matrix (upstream vs batata):

| Case | upstream critical/recovery (s) | batata critical/recovery (s) |
| --- | --- | --- |
| 503 | True/True (12.19s) | True/True (28.45s) |
| 500 | True/True (20.25s) | True/True (30.43s) |
| slow | True/True (22.27s) | True/True (32.54s) |
| down | True/True (20.24s) | True/True (26.40s) |
| ttl_fail | True/True (0.65s) | True/True (0.06s) |

## Tier c1 / acl-on

| Phase | upstream 2.1.1 | batata |
| --- | --- | --- |
| preflight | PASS | PASS |
| ramp | PASS (4.23s, svc=2000, kv=5000, reg p99=1901ms) | PASS (0.26s, svc=2000, kv=5000, reg p99=46ms) |
| steady | query p99=1.12ms, ttl/s=64.00, cpu≤53.94%, mem≤145.60MB | query p99=1.33ms, ttl/s=0.00, cpu≤14.39%, mem≤179.00MB |
| churn | PASS | PASS |
| watch-probe | p50/p95/p99=14/15/16ms, events=300 | p50/p95/p99=14/15/15ms, events=300 |
| n5-matrix | PASS | PASS |
| n6-membership | PASS | PASS |
| teardown | PASS | PASS |

N5 fault matrix (upstream vs batata):

| Case | upstream critical/recovery (s) | batata critical/recovery (s) |
| --- | --- | --- |
| 503 | True/True (18.24s) | True/True (28.46s) |
| 500 | True/True (30.36s) | True/True (30.47s) |
| slow | True/True (32.43s) | True/True (32.53s) |
| down | True/True (24.30s) | True/True (26.43s) |
| ttl_fail | True/True (0.68s) | True/True (0.06s) |

## Tier c2 / acl-off

| Phase | upstream 2.1.1 | batata |
| --- | --- | --- |
| preflight | PASS | PASS |
| ramp | PASS (877.97s, svc=50000, kv=100000, reg p99=10169ms) | PASS (4.63s, svc=50000, kv=100000, reg p99=11ms) |
| steady | query p99=120.43ms, ttl/s=336.30, cpu≤243.41%, mem≤2252.80MB | query p99=71.75ms, ttl/s=160.00, cpu≤131.36%, mem≤3584.00MB |
| churn | PASS | PASS |
| watch-probe | p50/p95/p99=5/7/8ms, events=300 | p50/p95/p99=3/4/4ms, events=300 |
| n5-matrix | PASS | PASS |
| n6-membership | PASS | PASS |
| teardown | PASS | PASS |

N5 fault matrix (upstream vs batata):

| Case | upstream critical/recovery (s) | batata critical/recovery (s) |
| --- | --- | --- |
| 503 | True/True (26.38s) | True/True (28.79s) |
| 500 | True/True (30.47s) | True/True (28.71s) |
| slow | True/True (32.48s) | True/True (32.72s) |
| down | True/True (26.37s) | True/True (20.46s) |
| ttl_fail | True/True (47.80s) | True/True (0.41s) |

## Tier c2 / acl-on

| Phase | upstream 2.1.1 | batata |
| --- | --- | --- |
| preflight | PASS | PASS |
| ramp | PASS (845.74s, svc=50000, kv=100000, reg p99=9872ms) | PASS (4.53s, svc=50000, kv=100000, reg p99=12ms) |
| steady | query p99=93.63ms, ttl/s=338.00, cpu≤246.97%, mem≤2252.80MB | query p99=85.63ms, ttl/s=160.00, cpu≤132.52%, mem≤3584.00MB |
| churn | PASS | PASS |
| watch-probe | p50/p95/p99=11/15/15ms, events=300 | p50/p95/p99=18/19/19ms, events=300 |
| n5-matrix | PASS | PASS |
| n6-membership | PASS | PASS |
| teardown | PASS | PASS |

N5 fault matrix (upstream vs batata):

| Case | upstream critical/recovery (s) | batata critical/recovery (s) |
| --- | --- | --- |
| 503 | True/True (26.43s) | True/True (26.81s) |
| 500 | True/True (28.46s) | True/True (31.09s) |
| slow | True/True (32.48s) | True/True (30.95s) |
| down | True/True (20.35s) | True/True (22.66s) |
| ttl_fail | True/True (35.34s) | True/True (0.48s) |

## Raw logs

- `/tmp/consul-scale/logs-*/consul-*-*.log`
- `/tmp/consul-scale/logs-*/{upstream,batata}-compose.log`
