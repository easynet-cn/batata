# Consul Feature Inventory

Upstream baseline: **Hashicorp Consul 2.1.1** (released 2026-12-01; local `~/work/github/easynet-cn/consul`, `api/` package).

> Purpose & scope: track batata's Consul **compatibility** implementation status.
> Consul's external contract is **HTTP `/v1/**` + blocking queries (long-poll)**. gRPC/8502 (Connect xDS) is implemented as an extension: CDS/EDS/LDS/RDS/ADS + L4/L7 intentions→RBAC + SDS (Connect leaf/root secrets, CA persistence/rotation, mTLS transport sockets with SPIFFE URI SAN) + true incremental Delta xDS — all accepted by real Envoy v1.38 (§37.19/§37.20). It is **not** required for ordinary SDK / `prometheus_consul_sd` / `consul-template` clients; gossip remains out of core scope. Go gRPC test cases (`agent/grpc-external/`) are not ported verbatim — the 8502 data plane is verified via real-Envoy acceptance instead.
>
> Granularity: each row is one external HTTP contract (method + path + key query semantics). Verified against `api/*.go` request constructors.
>
> Universal contract (applies to nearly all read endpoints): `?index=&wait=` blocking query + `?stale/consistent/cached`, response headers `X-Consul-Index` / `X-Consul-ContentHash` / `X-Consul-LastContact` / `X-Consul-KnownLeader`. ACL via `X-Consul-Token` (or `?token=`).

Status: `🟢 full` | `🟡 partial` | `⚡ in-progress` | `⚪ planned` | `⛔ missing`

---

## 1. Agent — local registry (`F-CON-AGNT-`)

> Service/check registration lands in the **agent-local** registry first, then syncs to catalog. This is the core write path.

| ID | HTTP action (method + path) | batata impl | Status | Tests | Notes |
|----|------------------------------|-------------|--------|-------|-------|
| F-CON-AGNT-001 | GET `/v1/agent/self` | | 🟢 | | agent info (incl. token ack) |
| F-CON-AGNT-002 | GET `/v1/agent/host` | | 🟢 | | host resources |
| F-CON-AGNT-003 | GET `/v1/agent/version` | | 🟢 | | version |
| F-CON-AGNT-004 | GET `/v1/agent/metrics` | | 🟢 | | snapshot metrics |
| F-CON-AGNT-005 | GET `/v1/agent/checks?filter=` | | 🟢 | | local checks (hash-block) |
| F-CON-AGNT-006 | GET `/v1/agent/services?filter=` | | 🟢 | | local services (hash-block) |
| F-CON-AGNT-007 | GET `/v1/agent/service/{serviceID}` | | 🟢 | | single local service |
| F-CON-AGNT-008 | GET `/v1/agent/health/service/name/{service}` | | 🟢 | | aggregated by name |
| F-CON-AGNT-009 | GET `/v1/agent/health/service/id/{serviceID}` | | 🟢 | | aggregated by id |
| F-CON-AGNT-010 | PUT `/v1/agent/service/register` | | 🟢 | | **core**: register (query `?replace-existing-checks=`); cluster writes go through Raft FSM with no local pre-write, fail-closed on rejected apply |
| F-CON-AGNT-011 | PUT `/v1/agent/service/deregister/{serviceID}` | | 🟢 | | deregister; cluster deregistration and check cleanup replicated through Raft, index stamped by FSM |
| F-CON-AGNT-012 | PUT `/v1/agent/check/register` | | 🟢 | | register check; config replicated through Raft FSM in cluster mode, node-qualified key |
| F-CON-AGNT-013 | PUT `/v1/agent/check/deregister/{checkID}` | | 🟢 | | deregister check; config removal replicated through Raft FSM, fail-closed on rejected apply |
| F-CON-AGNT-014 | PUT `/v1/agent/check/pass/{checkID}` | | 🟢 | | TTL pass (legacy) |
| F-CON-AGNT-015 | PUT `/v1/agent/check/warn/{checkID}` | | 🟢 | | TTL warn (legacy) |
| F-CON-AGNT-016 | PUT `/v1/agent/check/fail/{checkID}` | | 🟢 | | TTL fail (legacy) |
| F-CON-AGNT-017 | PUT `/v1/agent/check/update/{checkID}` | | 🟢 | | TTL update (status+output) |
| F-CON-AGNT-018 | GET `/v1/agent/members?wan=&segment=` | | 🟢 | | gossip members |
| F-CON-AGNT-019 | PUT `/v1/agent/join/{addr}?wan=` | | 🟢 | | join |
| F-CON-AGNT-020 | PUT `/v1/agent/leave` | | 🟢 | | graceful leave |
| F-CON-AGNT-021 | PUT `/v1/agent/force-leave/{node}?prune=` | | 🟢 | | force leave |
| F-CON-AGNT-022 | PUT `/v1/agent/service/maintenance/{serviceID}?enable=&reason=` | | 🟢 | | service maintenance |
| F-CON-AGNT-023 | PUT `/v1/agent/maintenance?enable=&reason=` | | 🟢 | | node maintenance |
| F-CON-AGNT-024 | PUT `/v1/agent/reload` | `crates/batata-plugin-consul/src/agent.rs:1511` | 🟢 | | ACL-gated reload: re-schedules owned active health checks, surfaces log-level reload through core `/ops/log`, warns about restart-only settings. No Consul config file to re-read (batata config is server-managed); previously mis-described as a no-op. |
| F-CON-AGNT-025 | PUT `/v1/agent/token/{target}` | `crates/batata-plugin-consul/src/agent.rs:2085`, `crates/batata-plugin-consul/src/acl.rs:47` | 🟢 | | PascalCase `{"Token": ...}` body decoded; 6 canonical targets + legacy aliases; unknown target 404, bad body 400. Tokens stored in `AclService`, and `default` becomes the fallback identity for requests without an explicit token (still resolved against the ACL store). Previously acknowledged-only. |
| F-CON-AGNT-026 | GET `/v1/agent/monitor?loglevel=` | | 🟢 | | continuous log stream via broadcast channel + MonitorLayer |

## 2. Catalog — central directory (`F-CON-CAT-`)

| ID | HTTP action (method + path) | batata impl | Status | Tests | Notes |
|----|------------------------------|-------------|--------|-------|-------|
| F-CON-CAT-001 | PUT `/v1/catalog/register` | | 🟢 | | **core**: catalog write goes through Raft FSM; node-only registration remains derived |
| F-CON-CAT-002 | PUT `/v1/catalog/deregister` | | 🟢 | | service/check/node deregistration goes through Raft FSM |
| F-CON-CAT-003 | GET `/v1/catalog/datacenters` | | 🟢 | | (non-blocking) |
| F-CON-CAT-004 | GET `/v1/catalog/nodes?near=&node-meta=&filter=` | | 🟢 | | blockable; filter expr supported |
| F-CON-CAT-005 | GET `/v1/catalog/services?node-meta=` | | 🟢 | | service→tags |
| F-CON-CAT-006 | GET `/v1/catalog/service/{service}?tag=&filter=` | | 🟢 | | **core**: instances by service |
| F-CON-CAT-007 | GET `/v1/catalog/connect/{service}?tag=` | | 🟢 | | connect-only instances |
| F-CON-CAT-008 | GET `/v1/catalog/node/{node}?filter=` | | 🟢 | | services on node |
| F-CON-CAT-009 | GET `/v1/catalog/node-services/{node}` | | 🟢 | | node services (ns `*`) |
| F-CON-CAT-010 | GET `/v1/catalog/gateway-services/{gateway}` | | 🟢 | | gateway |

## 3. Health (`F-CON-HEALTH-`)

| ID | HTTP action (method + path) | batata impl | Status | Tests | Notes |
|----|------------------------------|-------------|--------|-------|-------|
| F-CON-HEALTH-001 | GET `/v1/health/node/{node}?filter=` | | 🟢 | | blockable; filter expr supported |
| F-CON-HEALTH-002 | GET `/v1/health/checks/{service}?tag=&filter=` | | 🟢 | | checks for service |
| F-CON-HEALTH-003 | GET `/v1/health/service/{service}?tag=&passing=&near=&filter=` | | 🟢 | | **core**: service health |
| F-CON-HEALTH-004 | GET `/v1/health/connect/{service}?tag=&passing=&filter=` | | 🟢 | | connect-only |
| F-CON-HEALTH-005 | GET `/v1/health/ingress/{service}?passing=` | | 🟢 | | ingress gateway |
| F-CON-HEALTH-006 | GET `/v1/health/state/{any\|passing\|warning\|critical}?filter=` | | 🟢 | | by state; filter expr supported |

## 4. KV — key-value store (`F-CON-KV-`)

| ID | HTTP action (method + path) | batata impl | Status | Tests | Notes |
|----|------------------------------|-------------|--------|-------|-------|
| F-CON-KV-001 | GET `/v1/kv/{key}` | | 🟢 | | single; `?recurse` list; `?keys=` names; `?raw` raw; 404=missing; blockable |
| F-CON-KV-002 | PUT `/v1/kv/{key}?flags=&cas=&acquire=&release=` | | 🟢 | | write; returns true/false; session lock; leader lock delay enforced before commit |
| F-CON-KV-003 | DELETE `/v1/kv/{key}?cas=&recurse=` | | 🟢 | | delete; CAS checked in FSM; `cas`+`recurse` rejected |

## 5. Session (`F-CON-SES-`)

| ID | HTTP action (method + path) | batata impl | Status | Tests | Notes |
|----|------------------------------|-------------|--------|-------|-------|
| F-CON-SES-001 | PUT `/v1/session/create` | | 🟢 | | returns id |
| F-CON-SES-002 | PUT `/v1/session/destroy/{id}` | | 🟢 | | release/delete behavior applied in FSM; LockDelay recorded on every node |
| F-CON-SES-003 | PUT `/v1/session/renew/{id}` | | 🟢 | | TTL renew |
| F-CON-SES-004 | GET `/v1/session/info/{id}` | | 🟢 | | blockable |
| F-CON-SES-005 | GET `/v1/session/node/{node}` | | 🟢 | | blockable |
| F-CON-SES-006 | GET `/v1/session/list` | | 🟢 | | blockable |

## 6. Status / Coordinate / Event / Snapshot / Query / Txn (`F-CON-OTH-`)

> misc core endpoints.

| ID | HTTP action (method + path) | batata impl | Status | Tests | Notes |
|----|------------------------------|-------------|--------|-------|-------|
| F-CON-OTH-001 | GET `/v1/status/leader` | | 🟢 | | |
| F-CON-OTH-002 | GET `/v1/status/peers` | | 🟢 | | |
| F-CON-OTH-003 | GET `/v1/coordinate/datacenters` | | 🟢 | | |
| F-CON-OTH-004 | GET `/v1/coordinate/nodes` | | 🟢 | | blockable |
| F-CON-OTH-005 | GET `/v1/coordinate/node/{node}` | | 🟢 | | |
| F-CON-OTH-006 | PUT `/v1/coordinate/update` | | 🟢 | | |
| F-CON-OTH-007 | PUT `/v1/event/fire/{name}?node=&service=&tag=` | | 🟢 | | fire event |
| F-CON-OTH-008 | GET `/v1/event/list?name=` | | 🟢 | | quasi-blocking |
| F-CON-OTH-009 | GET `/v1/snapshot?stale=` | | 🟢 | | snapshot export |
| F-CON-OTH-010 | PUT `/v1/snapshot` | | 🟢 | | snapshot restore |
| F-CON-OTH-011 | POST `/v1/query` | | 🟢 | | create prepared query |
| F-CON-OTH-012 | GET `/v1/query` | | 🟢 | | list |
| F-CON-OTH-013 | GET `/v1/query/{id}` | | 🟢 | | read |
| F-CON-OTH-014 | PUT `/v1/query/{id}` | | 🟢 | | update |
| F-CON-OTH-015 | DELETE `/v1/query/{id}` | | 🟢 | | delete |
| F-CON-OTH-016 | GET `/v1/query/{id-or-name}/execute?near=&connect=` | | 🟢 | | **blockable** |
| F-CON-OTH-017 | GET `/v1/query/{id}/explain` | | 🟢 | | explain prepared query |
| F-CON-OTH-018 | PUT `/v1/txn` | | 🟢 | | atomic KV txn in Raft FSM; node/service/check ops are response-only |

## 7. ACL (`F-CON-ACL-`)

| ID | HTTP action (method + path) | batata impl | Status | Tests | Notes |
|----|------------------------------|-------------|--------|-------|-------|
| F-CON-ACL-001 | PUT `/v1/acl/bootstrap` | | 🟢 | | first token |
| F-CON-ACL-002 | PUT `/v1/acl/token` | | 🟢 | | create token |
| F-CON-ACL-003 | PUT `/v1/acl/token/{accessorID}` | | 🟢 | | update token |
| F-CON-ACL-004 | PUT `/v1/acl/token/{id}/clone` | | 🟢 | | clone |
| F-CON-ACL-005 | GET `/v1/acl/token/{id}` | | 🟢 | | read |
| F-CON-ACL-006 | DELETE `/v1/acl/token/{id}` | | 🟢 | | delete |
| F-CON-ACL-007 | GET `/v1/acl/token/self` | | 🟢 | | own token |
| F-CON-ACL-008 | GET `/v1/acl/tokens?policy=&role=` | | 🟢 | | list |
| F-CON-ACL-009 | PUT `/v1/acl/policy` | | 🟢 | | create policy |
| F-CON-ACL-010 | PUT `/v1/acl/policy/{id}` | | 🟢 | | update |
| F-CON-ACL-011 | GET `/v1/acl/policy/{id}` | | 🟢 | | read |
| F-CON-ACL-012 | DELETE `/v1/acl/policy/{id}` | | 🟢 | | delete |
| F-CON-ACL-013 | GET `/v1/acl/policy/name/{name}` | | 🟢 | | read by name |
| F-CON-ACL-014 | GET `/v1/acl/policies` | | 🟢 | | list |
| F-CON-ACL-015 | PUT `/v1/acl/role` | | 🟢 | | create role |
| F-CON-ACL-016 | PUT `/v1/acl/role/{id}` | | 🟢 | | update |
| F-CON-ACL-017 | GET `/v1/acl/role/{id}` | | 🟢 | | read |
| F-CON-ACL-018 | DELETE `/v1/acl/role/{id}` | | 🟢 | | delete |
| F-CON-ACL-019 | GET `/v1/acl/role/name/{name}` | | 🟢 | | |
| F-CON-ACL-020 | GET `/v1/acl/roles` | | 🟢 | | list |
| F-CON-ACL-021 | POST `/v1/acl/login` | | 🟢 | | login (auth method) |
| F-CON-ACL-022 | POST `/v1/acl/logout` | | 🟢 | | |
| F-CON-ACL-023 | PUT `/v1/acl/auth-method` | | 🟢 | | create |
| F-CON-ACL-024 | PUT `/v1/acl/auth-method/{name}` | | 🟢 | | update |
| F-CON-ACL-025 | GET `/v1/acl/auth-method/{name}` | | 🟢 | | |
| F-CON-ACL-026 | DELETE `/v1/acl/auth-method/{name}` | | 🟢 | | |
| F-CON-ACL-027 | GET `/v1/acl/auth-methods` | | 🟢 | | |
| F-CON-ACL-028 | POST `/v1/acl/authorize` | | 🟢 | | batch ACL authorization check |
| F-CON-ACL-029 | GET `/v1/acl/binding-rules` | | 🟢 | | list binding rules |
| F-CON-ACL-030 | PUT `/v1/acl/binding-rule` | | 🟢 | | create binding rule (Raft-replicated) |
| F-CON-ACL-031 | GET `/v1/acl/binding-rule/{id}` | | 🟢 | | read |
| F-CON-ACL-032 | PUT `/v1/acl/binding-rule/{id}` | | 🟢 | | update (Raft-replicated) |
| F-CON-ACL-033 | DELETE `/v1/acl/binding-rule/{id}` | | 🟢 | | delete (Raft-replicated) |
| F-CON-ACL-034 | GET `/v1/acl/templated-policies` | | 🟢 | | list all 6 built-in templates (service/node/dns/nomad-server/api-gateway/nomad-client) |
| F-CON-ACL-035 | GET `/v1/acl/templated-policy/name/{name}` | | 🟢 | | read built-in template (exact schema/template/description) |
| F-CON-ACL-036 | POST `/v1/acl/templated-policy/preview/{name}` | | 🟢 | | preview rendered template (JSON Schema validation + synthetic policy) |
| F-CON-ACL-037 | POST `/v1/acl/oidc/auth-url` | | 🟢 | | OIDC auth URL |
| F-CON-ACL-038 | POST `/v1/acl/oidc/callback` | | 🟢 | | OIDC callback |
| F-CON-ACL-039 | GET `/v1/acl/replication` | | 🟢 | | |

> Legacy `/v1/acl/create|update|destroy|clone|info|list` (pre-1.4) are dead — do **not** implement.

## 8. Config Entries (`F-CON-CFGE-`) (extension)

| ID | HTTP action (method + path) | batata impl | Status | Tests | Notes |
|----|------------------------------|-------------|--------|-------|-------|
| F-CON-CFGE-001 | GET `/v1/config/{kind}/{name}` | | 🟢 | | read; blockable |
| F-CON-CFGE-002 | GET `/v1/config/{kind}` | | 🟢 | | list kind |
| F-CON-CFGE-003 | PUT `/v1/config?cas=` | | 🟢 | | write/update |
| F-CON-CFGE-004 | DELETE `/v1/config/{kind}/{name}?cas=` | | 🟢 | | delete |

## 9. Operator (`F-CON-OP-`) (ops/extension)

| ID | HTTP action (method + path) | batata impl | Status | Tests | Notes |
|----|------------------------------|-------------|--------|-------|-------|
| F-CON-OP-001 | GET `/v1/operator/raft/configuration?stale=` | | 🟢 | | |
| F-CON-OP-002 | POST `/v1/operator/raft/transfer-leader` | | 🟢 | | real leader transfer via TriggerElection gRPC |
| F-CON-OP-003 | DELETE `/v1/operator/raft/peer?address=&id=` | | 🟢 | | |
| F-CON-OP-004 | GET/POST/DELETE/PUT `/v1/operator/keyring` | | 🟢 | | key format validation, relay-factor/local-only, KeyringResponses |
| F-CON-OP-005 | GET `/v1/operator/autopilot/configuration` | | 🟢 | | |
| F-CON-OP-006 | PUT `/v1/operator/autopilot/configuration?cas=` | | 🟢 | | CAS supported |
| F-CON-OP-007 | GET `/v1/operator/autopilot/health` | | 🟢 | | |
| F-CON-OP-008 | GET `/v1/operator/autopilot/state` | | 🟢 | | |
| F-CON-OP-009 | GET `/v1/operator/usage?global=` | | 🟢 | | real usage stats |
| F-CON-OP-010 | GET `/v1/operator/utilization` | | 🟢 | | returns 501 (matches Consul OSS) |

## 10. Connect mesh (`F-CON-CONN-`) (extension)

| ID | HTTP action (method + path) | batata impl | Status | Tests | Notes |
|----|------------------------------|-------------|--------|-------|-------|
| F-CON-CONN-001 | GET `/v1/connect/ca/roots` | | 🟢 | | blockable; `?format=pem` supported |
| F-CON-CONN-002 | GET `/v1/connect/ca/configuration` | | 🟢 | | |
| F-CON-CONN-003 | PUT `/v1/connect/ca/configuration` | | 🟢 | | persisted to RocksDB |
| F-CON-CONN-004 | GET `/v1/connect/intentions` | | 🟢 | | |
| F-CON-CONN-005 | GET `/v1/connect/intentions/{id}` | | 🟢 | | |
| F-CON-CONN-006 | POST `/v1/connect/intentions` | | 🟢 | | create |
| F-CON-CONN-007 | PUT `/v1/connect/intentions/{id}` | | 🟢 | | update |
| F-CON-CONN-008 | GET `/v1/connect/intentions/exact?source=&destination=` | | 🟢 | | |
| F-CON-CONN-009 | PUT `/v1/connect/intentions/exact` | | 🟢 | | upsert |
| F-CON-CONN-010 | DELETE `/v1/connect/intentions/exact` | | 🟢 | | |
| F-CON-CONN-011 | DELETE `/v1/connect/intentions/{id}` | | 🟢 | | |
| F-CON-CONN-012 | GET `/v1/connect/intentions/match?by=&name=` | | 🟢 | | |
| F-CON-CONN-013 | GET `/v1/connect/intentions/check?source=&destination=` | | 🟢 | | |
| F-CON-CONN-014 | POST `/v1/agent/connect/authorize` | | 🟢 | | |
| F-CON-CONN-015 | GET `/v1/agent/connect/ca/roots` | | 🟢 | | blockable |
| F-CON-CONN-016 | GET `/v1/agent/connect/ca/leaf/{serviceID}` | | 🟢 | | leaf cert; blockable |

## 11. Discovery Chain (`F-CON-DC-`)

> Service mesh discovery chain compilation (Consul 1.6+).

| ID | HTTP action (method + path) | batata impl | Status | Tests | Notes |
|----|------------------------------|-------------|--------|-------|-------|
| F-CON-DC-001 | GET `/v1/discovery-chain/{service}` | | 🟢 | | compiled chain; blockable |
| F-CON-DC-002 | POST `/v1/discovery-chain/{service}` | | 🟢 | | with overrides |

## 12. Peering / Partition / Namespace (`F-CON-PEER-`) (extension, Enterprise/OSS)

| ID | HTTP action (method + path) | batata impl | Status | Tests | Notes |
|----|------------------------------|-------------|--------|-------|-------|
| F-CON-PEER-001 | GET `/v1/peering/{name}` | | 🟢 | | read peering |
| F-CON-PEER-002 | DELETE `/v1/peering/{name}` | | 🟢 | | delete peering |
| F-CON-PEER-003 | POST `/v1/peering/token` | | 🟢 | | generate token |
| F-CON-PEER-004 | POST `/v1/peering/establish` | | 🟢 | | establish |
| F-CON-PEER-005 | GET `/v1/peerings` | | 🟢 | | list |
| F-CON-PEER-006 | GET `/v1/imported-services` | | 🟢 | | |
| F-CON-PEER-007 | GET `/v1/exported-services` | | 🟢 | | |
| F-CON-PEER-008 | PUT `/v1/namespace` | | 🟢 | | create ns |
| F-CON-PEER-009 | PUT `/v1/namespace/{name}` | | 🟢 | | update ns |
| F-CON-PEER-010 | GET `/v1/namespace/{name}` | | 🟢 | | read |
| F-CON-PEER-011 | DELETE `/v1/namespace/{name}` | | 🟢 | | delete |
| F-CON-PEER-012 | GET `/v1/namespaces` | | 🟢 | | list |
| F-CON-PEER-013 | PUT `/v1/partition` | | 🟢 | | create partition, Raft-replicated |
| F-CON-PEER-014 | PUT `/v1/partition/{name}` | | 🟢 | | update, Raft-replicated |
| F-CON-PEER-015 | GET `/v1/partition/{name}` | | 🟢 | | read |
| F-CON-PEER-016 | DELETE `/v1/partition/{name}` | | 🟢 | | soft delete, Raft-replicated |
| F-CON-PEER-017 | GET `/v1/partitions` | | 🟢 | | list |

## 13. Internal API (`F-CON-INT-`)

> Consul internal endpoints used by UI and cross-DC operations. Not part of the public SDK contract but required for UI/CLI compatibility.

| ID | HTTP action (method + path) | batata impl | Status | Tests | Notes |
|----|------------------------------|-------------|--------|-------|-------|
| F-CON-INT-001 | GET `/v1/internal/ui/services` | | 🟢 | | UI service list |
| F-CON-INT-002 | GET `/v1/internal/ui/nodes` | | 🟢 | | UI node dump |
| F-CON-INT-003 | GET `/v1/internal/ui/node/{node}` | | 🟢 | | UI single node info |
| F-CON-INT-004 | GET `/v1/internal/ui/exported-services` | | 🟢 | | |
| F-CON-INT-005 | GET `/v1/internal/ui/catalog-overview` | | 🟢 | | |
| F-CON-INT-006 | GET `/v1/internal/ui/gateway-services-nodes/{gateway}` | | 🟢 | | |
| F-CON-INT-007 | GET `/v1/internal/ui/gateway-intentions/{gateway}` | | 🟢 | | |
| F-CON-INT-008 | GET `/v1/internal/ui/service-topology/{service}` | | 🟢 | | |
| F-CON-INT-009 | GET `/v1/internal/ui/metrics-proxy/{path}` | | 🟢 | | |
| F-CON-INT-010 | GET `/v1/internal/federation-states` | | 🟢 | | |
| F-CON-INT-011 | GET `/v1/internal/federation-states/mesh-gateways` | | 🟢 | | |
| F-CON-INT-012 | GET `/v1/internal/federation-state/{dc}` | | 🟢 | | |
| F-CON-INT-013 | PUT `/v1/internal/service-virtual-ip` | | 🟢 | | assign service VIP |
| F-CON-INT-014 | POST `/v1/internal/acl/authorize` | | 🟢 | | internal ACL authorize |
| F-CON-INT-015 | GET `/v1/internal/rpc-methods` | | 🟢 | | list advertised RPC methods |

**Node identity (2026-11-06 e2e-driven contract round).** Upstream `agent/ui_endpoint.go:UINodes` serves `F-CON-INT-002` from the catalog node dump (`Internal.NodeDump`), not from Serf members; `F-CON-INT-003` and `F-CON-INT-005` are UI projections of the same catalog. batata used to derive node names from member IPs (`node-{ip}`), so cluster members sharing a loopback address collapsed into duplicate `node-127-0-0-1` entries while `/v1/catalog/nodes` exposed canonical names such as `c1`/`c2`/`c3` — node deep links and the UI search therefore could not resolve. All three UI handlers now use `ConsulCatalogService::get_nodes()` / `node_dump()` as the single source of node names, ids and addresses, and group services/checks by that same canonical key. Regression: `route::tests::test_http_internal_ui_nodes_use_canonical_catalog_names` (mutant-checked). "Route registered" is not the same as "handler implements the upstream contract" — this round fixed handler semantics, not route coverage.

## 14. Filter expressions (`F-CON-FILT-`)

> Consul's bexpr filter expression syntax on read endpoints.

| ID | HTTP action (method + path) | batata impl | Status | Tests | Notes |
|----|------------------------------|-------------|--------|-------|-------|
| F-CON-FILT-001 | `?filter=` on health endpoints | | 🟢 | | health/service, health/checks, health/node, health/state |
| F-CON-FILT-002 | `?filter=` on catalog endpoints | | 🟢 | | catalog/nodes, catalog/service, catalog/node |
| F-CON-FILT-003 | `?filter=` on agent endpoints | | 🟢 | | agent/services, agent/checks — bexpr filter via filter.rs |

## 15. Blocking query contract (`F-CON-CORE-`)

> Cross-cutting mechanism: all service-discovery reads must support it.

| ID | HTTP action (method + path) | batata impl | Status | Tests | Notes |
|----|------------------------------|-------------|--------|-------|-------|
| F-CON-CORE-001 | `?index=&wait=` on read endpoints | | 🟢 | | long-poll until change/timeout |
| F-CON-CORE-002 | Response `X-Consul-Index` monotonic index | | 🟢 | | feed back to next `?index=` |
| F-CON-CORE-003 | Hash-based blocking `?hash=` + `X-Consul-ContentHash` (agent-local) | | 🟢 | | for `/v1/agent/*` |
| F-CON-CORE-004 | Response `X-Consul-LastContact` / `X-Consul-KnownLeader` | | 🟢 | | |
| F-CON-CORE-005 | Consistency modes `?stale/consistent/cached` | | 🟢 | | non-stale reads forwarded to Raft leader; `?consistent` adds ReadIndex; `?stale` stays local |
| F-CON-CORE-006 | ACL auth `X-Consul-Token` / `?token=` | | 🟢 | | all endpoints |

---

# Summary (auto-updated)

| Module | 🟢 | 🟡 | ⚡ | ⚪ | ⛔ | Total | Impl rate |
|--------|----|----|----|----|----|-------|-----------|
| Agent | 26 | 0 | 0 | 0 | 0 | 26 | 100% |
| Catalog | 10 | 0 | 0 | 0 | 0 | 10 | 100% |
| Health | 6 | 0 | 0 | 0 | 0 | 6 | 100% |
| KV | 3 | 0 | 0 | 0 | 0 | 3 | 100% |
| Session | 6 | 0 | 0 | 0 | 0 | 6 | 100% |
| OTH (status/coord/event/snap/query/txn) | 18 | 0 | 0 | 0 | 0 | 18 | 100% |
| ACL | 39 | 0 | 0 | 0 | 0 | 39 | 100% |
| Config entries | 4 | 0 | 0 | 0 | 0 | 4 | 100% |
| Operator | 10 | 0 | 0 | 0 | 0 | 10 | 100% |
| Connect mesh | 16 | 0 | 0 | 0 | 0 | 16 | 100% |
| Discovery Chain | 2 | 0 | 0 | 0 | 0 | 2 | 100% |
| Peering/Partition/NS | 17 | 0 | 0 | 0 | 0 | 17 | 100% |
| Internal API | 15 | 0 | 0 | 0 | 0 | 15 | 100% |
| Filter expressions | 3 | 0 | 0 | 0 | 0 | 3 | 100% |
| Blocking contract | 6 | 0 | 0 | 0 | 0 | 6 | 100% |
| **Total** | 181 | 0 | 0 | 0 | 0 | 181 | 100% |

> **Batch 18 (2026-11-11)**: `F-CON-AGNT-024` + `F-CON-AGNT-025` → 🟢. Both
> endpoints were already routed (`api/v1/agent.rs:119` and `:191`), but their notes
> were wrong: reload is not a no-op (it re-schedules active checks), and the
> token handler never bound its `{"Token": ...}` body. Source-verified against
> Consul `agent/agent_endpoint.go:1568-1640` (`api.AgentToken`, six target
> groups with legacy aliases, 404 for unknown targets, `default` →
> `UpdateUserToken`). `AclService` now keeps runtime agent tokens shared across
> clones; `authorize_request` falls back to `default` only when no explicit
> `X-Consul-Token` / Bearer / `?token=` is present, and still resolves the
> value against the ACL store, so the endpoint cannot grant privileges.
> 11/11 compile-safe mutants killed; Agent module 96%→100%, protocol 99%→100%.
>
> HTTP paths verified against `api/*.go`; blocking-query + header contract is the hard interop dependency for Consul SDKs. gRPC/8502 is an implemented Connect xDS extension (CDS/EDS/LDS/RDS/ADS + intentions→RBAC + SDS/mTLS + Delta, §37.15/§37.19/§37.20); only gossip remains out of scope. Update statuses per actual implementation and sync this table.

---

# SDK wire-model audit (2026-11-27)

> Baseline: live upstream `api/` package at `98fd79d318` (local Consul clone,
> `~/work/github/easynet-cn/consul`). The earlier audit at `9225feae6d` only
> differed in `api/api.go` TLS env handling; no DTO definitions changed.
> Verified by re-reading the working tree, not a cached parse.

## Fixed

- **Acronym wire keys**: Go `encoding/json` emits Go field names verbatim when
  no explicit `json:"..."` name is present (e.g. `SDS`, `TLSMinVersion`, `WAN`).
  Serde's `rename_all = "PascalCase"` produces `Sds`, `TlsMinVersion`, `Wan`.
  All affected fields in `config_entry_types.rs`, `model.rs` and
  `discovery_chain.rs` now carry an explicit `rename` to the upstream key plus
  an `alias` accepting the former local spelling. `Intention.SourceNS` /
  `DestinationNS` are also mapped (`SourceNamespace` / `DestinationNamespace`
  kept as aliases). `ExternalSNI`, `H2PING`, `H2PingUseTLS`, `DockerContainerID`,
  `TCPUseTLS`, `TLSServerName`, `AI` were covered by the same rule.
- **Missing fields on high-frequency endpoints**: `AgentService`,
  `AgentServiceRegistration`, `AgentServiceCheck`, `AgentCheck`,
  `AgentCheckRegistration`, `HealthCheck`, `Node`, `CatalogService`,
  `CatalogRegistration` and `IngressService` now carry the upstream fields.
- **Wire tests**: `crates/batata-consul-client/tests/wire_contract_test.rs`
  asserts both upstream spellings on serialization and legacy spellings on
  deserialization, with real value assertions (mutant-checked).

## Deliberate non-goals (SDK model scope)

- Enterprise/AI/Connect extension payloads (`Proxy`, `Connect`, `AI`, `Locality`,
  `Definition`, `ServiceProxy`, `PassiveHealthCheck`, JWT internals) are exposed
  as `serde_json::Value` rather than typed DTOs; they round-trip byte-for-byte.
- `QueryOptions` / `WriteOptions` / `QueryMeta` / `WriteMeta` are local request
  and header helpers, not JSON wire models: upstream fields such as `WaitHash`,
  `NodeMeta`, `RelayFactor`, `UseCache` are URL query options and are not part
  of the SDK's current public API.
- Upstream-only structs for endpoints the SDK does not expose (AI services,
  new gateway config entries, operator extensions) remain out of scope; they
  are server-side features tracked by the endpoint inventory above.
- Integer narrowing (`int` → `u16`/`i32`) is kept for source compatibility with
  1.0.0 and is safe for Consul's documented port/count ranges.

---

# Rust SDK upstream A/B (`batata-consul-client`, 2027-01-02)

> Harness: `compat/consul/rust-sdk-ab/` (advisory, report-only).
> Baseline: live upstream Consul 2.1.1 + official Go SDK `api` v1.35.1.

`batata-consul-client` declares method-level parity with the upstream Go SDK
and is usable against HashiCorp Consul. Like `batata-client`, its correctness
baseline is the upstream server, not batata's simplified semantics. The new
harness runs the 9 curated `sdkdiff-` scenarios with **both** client families
on **8 isolated stacks** (ACL-off/ACL-on × upstream/batata × Go/Rust), then
diffs behaviour, semantic C2S wire, zero-filter persisted state (pre/post
restart) and paired client latency.

Latest run `20270102-rust-consul-v4`:

| Plane | Result |
|---|---|
| Behaviour | Rust 8/8 ACL-off, 9/9 ACL-on; Go 8/8, 9/9 — both upstream and batata |
| Semantic C2S wire (Go vs Rust) | `equal=19/19` ACL-off, `equal=22/22` ACL-on, 0 one-sided payloads |
| Rust wire baseline vs batata | `RAW_EQUAL=61`, `MISMATCH=0` (`BASELINE_ONLY=15`, `COMBO_ONLY=15`, server-shape only) |
| Persisted state | `STATE_HEALTH=OK`, restart consistency `OK` both sides; `DEFECT_CANDIDATE=7/9` (same server-side categories as `sdk-diff` v4) |
| Latency (paired Rust vs Go) | 16/15, 14/10, 17/18, 15/11 ms across the four sides; `client-init` 2–3 ms Rust vs 0 ms Go |
| Root cause | `DISTINCT_SDK_WIRE_DEFECTS=0`, `SHARED_CONTRACT_DEFECT=0` |

**SDK defect found and fixed**: `ACLToken` and `ACLTokenListEntry` lacked
upstream `ACLToken.Name` (`api/acl.go`). The first A/B run exposed
`acl-policy-token` failing on both servers while Go passed, with a `GO_ONLY
PUT /v1/acl/token` payload carrying `"Name":"sdkdiff-token"`. Added
`name: Option<String>` (`#[serde(rename = "Name", default,
skip_serializing_if = "Option::is_none")]`) plus the golden round-trip test
`acl_token_round_trips_upstream_name`; v4 is green with zero semantic wire
differences.

`sdk-tests/batata-consul-client-tests/tests/common.rs` now reads
`BATATA_CONSUL_CLIENT_ADDR` and `BATATA_CONSUL_CLIENT_TOKEN` so the 129-case
E2E suite can also target upstream Consul as a P2 extension (kept separate
because those cases were authored against batata's simplified semantics).
