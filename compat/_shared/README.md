# Shared compatibility harness pieces

Protocol-agnostic helpers extracted in Phase 3 of the Consul harness work.

- `behavior_verdict.py` — canonical per-case verdict table and `go test -json`
  parser for advisory behaviour A/B harnesses. `compat/consul/sdk-ab` imports it.

The Nacos harnesses (`compat/nacos/sdk-ab`, `compat/nacos/sdk-diff`) intentionally
keep their own copies: they carry recorded evidence and are not refactored as
part of this work. New harnesses should import from here instead.
