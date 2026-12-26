# Consul `X-Consul-Index` header-level A/B (upstream 2.1.1 vs batata `consul-idx7`)

Scope: direct HTTP comparison of `X-Consul-Index` numeric semantics and the
`?index=` blocking-query contract, which `compat/consul/sdk-diff` normalizes
away. Driver: `header-index-check.py` + `verify-header-ab.py` (same scenario
sequence against a fresh upstream Consul 2.1.1 server and a fresh batata
standalone server with `--batata.plugin.consul.enabled=true`). Raw observations:
`header-ab-upstream-idx7.json`, `header-ab-batata-idx7.json`.

Upstream anchor: `agent/consul/kvs_endpoint.go` (`KVS.Get` sets
`reply.Index = ent.ModifyIndex`, `KVS.List` / `KVS.ListKeys` use `KVSList`),
`agent/consul/state/kvs.go` (`kvsListTxn` combines matching entry
`ModifyIndex` with `kvsGraveyard.GetMaxIndexTxn`), `agent/consul/state/kvs_ce.go`
(`kvsMaxIndex`, `kvsDeleteTxn`, `kvsDeleteTreeTxn`), and
`agent/blockingquery/blockingquery.go` (`Query` waits while
`responseMeta.Index <= minQueryIndex`).

## Result: 8/8 relationship checks PASS on both sides

| Check | Upstream 2.1.1 | batata `consul-idx7` |
| --- | --- | --- |
| Exact `GET /v1/kv/{key}` returns `entry.ModifyIndex`, not table high-water | PASS (`a=20`, `b=21`) | PASS (`a=2`, `b=3`) |
| Missing key returns 404 + `kvsMaxIndex` | PASS | PASS |
| `X-Consul-Index` from GET is accepted directly by `?cas=`; stale index fails | PASS | PASS |
| `?recurse` / `?keys` return max matching entry `ModifyIndex` | PASS | PASS |
| Delete tombstone preserves prefix index across unrelated writes | PASS | PASS |
| Empty-prefix `?recurse` returns full table high-water | PASS | PASS |
| Exact-key `?index=` blocking ignores unrelated writes, waits to timeout | PASS (206.9ms, `index==target`, `unrelated>target`) | PASS (202.7ms, `index==target`, `unrelated>target`) |
| Prefix `?recurse&index=` blocking wakes on matching write only | PASS (126.3ms, `index==matching`) | PASS (130.2ms, `index==matching`) |

Absolute index values differ by design (upstream uses the Raft log index;
batata standalone uses the shared durable KVS table counter). The numeric
*relationships*, CAS domain, tombstone behavior and blocking-query contract
are aligned.
